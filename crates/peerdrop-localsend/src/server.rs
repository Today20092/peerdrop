//! The HTTPS server: `/register` and `/info` for discovery, and the upload API
//! (`/prepare-upload`, `/upload`, `/cancel`) for receiving.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use peerdrop::Cancel;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::wire::{API, Info, is_local, param};
use crate::{Host, LocalSend, lock, receive, tls};

/// Caps on what a sender may ask: a JSON body (previews make them big), and
/// connections at once, in all and from one address.
const MAX_JSON: usize = 4 << 20;
const MAX_CONNECTIONS: usize = 32;
/// Room for a sender's four uploads at once and connections it keeps open.
const PER_IP: usize = 8;
/// For the TLS handshake, and between requests for the next one's headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// For the answers that are still owed when it stops.
const LAST_ANSWERS: Duration = Duration::from_secs(1);

type Reply = Response<Full<Bytes>>;

/// Serves until `over`, then ends each connection after the answer it is at.
/// Dropping it closes them all at once.
pub(crate) async fn serve(
    local: LocalSend,
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    host: Arc<dyn Host>,
    over: Cancel,
) {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let per_ip = Arc::new(Mutex::new(HashMap::<IpAddr, usize>::new()));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = over.cancelled() => break,
        };
        let Ok((tcp, remote)) = accepted else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let ip = remote.ip().to_canonical();
        // Not from this network, hidden, or full: drop it rather than queue it.
        if !is_local(ip) || !local.is_open() && !local.in_session(ip) {
            continue;
        }
        let Some(from_ip) = IpSlot::take(&per_ip, ip) else {
            continue;
        };
        // The device whose offer is open or accepted gets in also when
        // strangers hold every connection; its own cap still counts.
        let permit = slots.clone().try_acquire_owned().ok();
        if permit.is_none() && !local.in_session(ip) {
            continue;
        }
        let (acceptor, local, host) = (acceptor.clone(), local.clone(), host.clone());
        let over = over.clone();
        connections.spawn(async move {
            let _slots = (permit, from_ip);
            let handshake = tokio::time::timeout(HEADER_TIMEOUT, acceptor.accept(tcp));
            let Ok(Ok(stream)) = handshake.await else {
                return;
            };
            let client = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|certs| certs.first())
                .map(|cert| tls::fingerprint_of(cert));
            let ours = local.clone();
            let service = hyper::service::service_fn(move |request| {
                let (local, host, client) = (ours.clone(), host.clone(), client.clone());
                async move {
                    let reply = handle(local, host, ip, client, request).await;
                    Ok::<_, std::convert::Infallible>(reply)
                }
            });
            // Kept open between requests: a sender reuses it for the next file.
            let serving = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT)
                .serve_connection(TokioIo::new(stream), service);
            // Unless the session is this address's, a connection lasts one idle
            // period, and one more to finish what it is at. That also ends one
            // whose answers are never read.
            let mut serving = std::pin::pin!(serving);
            let mut closing = false;
            loop {
                tokio::select! {
                    _ = &mut serving => break,
                    () = tokio::time::sleep(local.idle) => {}
                    () = over.cancelled(), if !closing => {}
                }
                if !local.in_session(ip) {
                    if closing {
                        break;
                    }
                    closing = true;
                    serving.as_mut().graceful_shutdown();
                }
            }
        });
    }
    drop(listener);
    let answered = async { while connections.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(LAST_ANSWERS, answered).await;
}

/// A connection counted against its address's cap, freed when dropped.
struct IpSlot {
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip: IpAddr,
}

impl IpSlot {
    fn take(counts: &Arc<Mutex<HashMap<IpAddr, usize>>>, ip: IpAddr) -> Option<Self> {
        let mut map = lock(counts);
        let n = map.entry(ip).or_insert(0);
        if *n >= PER_IP {
            return None;
        }
        *n += 1;
        Some(Self {
            counts: counts.clone(),
            ip,
        })
    }
}

impl Drop for IpSlot {
    fn drop(&mut self) {
        let mut map = lock(&self.counts);
        if let Some(n) = map.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

async fn handle(
    local: LocalSend,
    host: Arc<dyn Host>,
    ip: IpAddr,
    client: Option<String>,
    request: Request<Incoming>,
) -> Reply {
    let path = request.uri().path().strip_prefix(API).unwrap_or_default();
    let (path, method) = (path.to_owned(), request.method().clone());
    let query = request.uri().query().map(str::to_owned);
    let param = |name| param(query.as_deref(), name);
    let me = || {
        Info::of(
            &host.profile(),
            local.shared.identity.fingerprint(),
            local.port(),
        )
    };
    // Hidden: only the accepted receive goes on, and nobody learns more.
    if !local.is_open() && !matches!(path.as_str(), "/upload" | "/cancel") {
        receive::drain(request.into_body(), local.idle).await;
        return status(StatusCode::FORBIDDEN);
    }
    match (method, path.as_str()) {
        (Method::GET, "/info") => json(&me()),
        (Method::POST, "/register") => {
            let Some(info) = read_json::<Info>(request.into_body(), local.idle).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let http = info.is_http();
            let Some(seen) = info.seen(ip, client) else {
                return status(StatusCode::BAD_REQUEST);
            };
            // Nothing can be sent to one that takes plain HTTP only.
            if !http
                && seen.peer.fingerprint != local.shared.identity.fingerprint()
                && local.news(&seen)
            {
                host.seen(seen);
            }
            json(&me())
        }
        (Method::POST, "/prepare-upload") => {
            // Before the offer is read, so nothing of it is kept or asked about.
            if let Some(pin) = host.pin().filter(|pin| !pin.is_empty()) {
                let checked = lock(&local.shared.tries).check(
                    ip,
                    &pin,
                    param("pin").as_deref(),
                    Instant::now(),
                );
                if let Err(code) = checked {
                    receive::drain(request.into_body(), local.idle).await;
                    return status(code);
                }
            }
            let Some(prepare) = read_json(request.into_body(), local.idle).await else {
                return status(StatusCode::BAD_REQUEST);
            };
            match receive::prepare(local, host, ip, client, prepare).await {
                Ok(answer) => json(&answer),
                Err(code) => status(code),
            }
        }
        (Method::POST, "/upload") => {
            let (Some(session), Some(file), Some(token)) =
                (param("sessionId"), param("fileId"), param("token"))
            else {
                return status(StatusCode::BAD_REQUEST);
            };
            let body = request.into_body();
            status(receive::upload(&local, ip, (&session, &file, &token), body).await)
        }
        (Method::POST, "/cancel") => {
            receive::cancel(&local, ip, param("sessionId").as_deref());
            status(StatusCode::OK)
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

async fn read_json<T: serde::de::DeserializeOwned>(body: Incoming, within: Duration) -> Option<T> {
    // shortcut: one deadline for the whole body, not per read; 4 MiB on a LAN
    // takes well under it.
    let collect = Limited::new(body, MAX_JSON).collect();
    let bytes = tokio::time::timeout(within, collect)
        .await
        .ok()?
        .ok()?
        .to_bytes();
    serde_json::from_slice(&bytes).ok()
}

fn json(value: &impl serde::Serialize) -> Reply {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let mut reply = Response::new(Full::new(Bytes::from(body)));
    reply.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    reply
}

fn status(code: StatusCode) -> Reply {
    let mut reply = Response::new(Full::new(Bytes::new()));
    *reply.status_mut() = code;
    reply
}
