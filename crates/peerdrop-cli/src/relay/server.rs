//! The relay server: iroh's relay inside an HTTP server of our own, which
//! also answers the routes of §11.8.

use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service as _, service_fn};
use hyper_util::rt::TokioIo;
use iroh_relay::server::http_server::{BytesBody, RelayService, RelayServiceWithNotify};
use iroh_relay::server::streams::MaybeTlsStream;
use iroh_relay::tls::{CaTlsConfig, default_provider};
use n0_future::StreamExt;
use peerdrop::v2::relays;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio_rustls_acme::caches::DirCache;

use super::list::Book;

/// A connection that is no relay client yet ends after this long.
const ESTABLISH: Duration = Duration::from_secs(30);
const CHALLENGE: &str = "X-Iroh-Challenge";
const CHALLENGE_ANSWER: &str = "X-Iroh-Response";

/// How the server shows who it is.
#[derive(Clone)]
pub enum Tls {
    /// Plain HTTP.
    None,
    /// With the certificate that the owner gave.
    Files(tokio_rustls::TlsAcceptor),
    /// With a certificate that Let's Encrypt gives for the name.
    Acme(tokio_rustls_acme::AcmeAcceptor, Arc<rustls::ServerConfig>),
}

fn server_config() -> rustls::ConfigBuilder<rustls::ServerConfig, rustls::WantsVerifier> {
    rustls::ServerConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .expect("the provider has the default versions")
}

impl Tls {
    /// From a certificate chain and its key, both in PEM.
    pub fn files(cert: &Path, key: &Path) -> std::io::Result<Self> {
        let invalid = |what: &str, path: &Path| {
            let text = format!("{}: no {what} in PEM", path.display());
            std::io::Error::new(std::io::ErrorKind::InvalidData, text)
        };
        let chain: Vec<_> = CertificateDer::pem_file_iter(cert)
            .map_err(|_| invalid("certificate", cert))?
            .collect::<Result<_, _>>()
            .map_err(|_| invalid("certificate", cert))?;
        if chain.is_empty() {
            return Err(invalid("certificate", cert));
        }
        let key = PrivateKeyDer::from_pem_file(key).map_err(|_| invalid("key", key))?;
        let config = server_config()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        Ok(Self::Files(tokio_rustls::TlsAcceptor::from(Arc::new(
            config,
        ))))
    }

    /// Asks Let's Encrypt for a certificate of `name` by TLS-ALPN-01, which
    /// comes in on the name's port 443. Account and certificate are kept in
    /// `cache`.
    pub fn acme(name: &str, cache: &Path, staging: bool) -> std::io::Result<Self> {
        let client = CaTlsConfig::default().client_config(default_provider())?;
        let config =
            tokio_rustls_acme::AcmeConfig::new_with_client_tls_config([name], Arc::new(client))
                .directory_lets_encrypt(!staging)
                .cache(DirCache::new(cache.to_owned()));
        let mut state = config.state();
        let server = server_config()
            .with_no_client_auth()
            .with_cert_resolver(state.resolver());
        let acceptor = state.acceptor();
        tokio::spawn(async move {
            // Orders and renews the certificate for as long as the relay runs.
            while let Some(event) = state.next().await {
                if let Err(error) = event {
                    eprintln!("certificate: {error}");
                }
            }
        });
        Ok(Self::Acme(acceptor, Arc::new(server)))
    }

    async fn accept(&self, stream: TcpStream) -> Option<MaybeTlsStream> {
        match self {
            Self::None => Some(MaybeTlsStream::Plain(stream)),
            Self::Files(acceptor) => {
                let stream = acceptor.accept(stream).await.ok()?;
                Some(MaybeTlsStream::Tls(stream))
            }
            Self::Acme(acceptor, config) => {
                // `None` was the authority's own check of the name.
                let start = acceptor.accept(stream).await.ok()??;
                let stream = start.into_stream(config.clone()).await.ok()?;
                Some(MaybeTlsStream::Tls(stream))
            }
        }
    }
}

pub struct Server {
    pub relay: RelayService,
    pub book: Arc<Book>,
    pub tls: Tls,
}

fn full(status: StatusCode, kind: &'static str, body: impl Into<Bytes>) -> Response<BytesBody> {
    let body: BytesBody = Box::new(Full::new(body.into()));
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        ACCESS_CONTROL_ALLOW_ORIGIN,
        http::HeaderValue::from_static("*"),
    );
    if !kind.is_empty() {
        headers.insert(CONTENT_TYPE, http::HeaderValue::from_static(kind));
    }
    response
}

fn empty(status: StatusCode) -> Response<BytesBody> {
    full(status, "", Bytes::new())
}

const JSON: &str = "application/json";

impl Server {
    /// Serves the connections of `listener` until `stop` says so.
    pub async fn run(self: Arc<Self>, listener: TcpListener, mut stop: watch::Receiver<bool>) {
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = stop.changed() => return,
            };
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            let server = self.clone();
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let established = Arc::new(Notify::new());
                let serve = server.clone().serve(stream, established.clone());
                tokio::pin!(serve);
                // The deadline ends once a relay client is established.
                tokio::select! {
                    _ = &mut serve => return,
                    _ = established.notified() => {}
                    _ = tokio::time::sleep(ESTABLISH) => return,
                }
                serve.await;
            });
        }
    }

    async fn serve(self: Arc<Self>, stream: TcpStream, established: Arc<Notify>) {
        let Some(stream) = self.tls.accept(stream).await else {
            return;
        };
        let service = service_fn(move |request: Request<Incoming>| {
            let (server, established) = (self.clone(), established.clone());
            async move { Ok::<_, Infallible>(server.answer(request, established).await) }
        });
        let connection = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
        let _ = connection.with_upgrades().await;
    }

    async fn answer(
        &self,
        request: Request<Incoming>,
        established: Arc<Notify>,
    ) -> Response<BytesBody> {
        let path = request.uri().path().to_owned();
        match (request.method().clone(), path.as_str()) {
            (Method::GET, "/relay") => {
                let relay = RelayServiceWithNotify::with_timeout(
                    self.relay.clone(),
                    established,
                    ESTABLISH,
                );
                let answered = relay.call(request).await;
                answered.unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR))
            }
            (Method::GET, "/ping") => empty(StatusCode::OK),
            (Method::GET, "/generate_204") => no_content(request.headers()),
            (Method::GET, relays::ENTRY_PATH) => match self.book.own() {
                Some(entry) => full(StatusCode::OK, JSON, serde_json::json!(entry).to_string()),
                None => empty(StatusCode::NOT_FOUND),
            },
            (Method::GET, relays::LIST_PATH) => {
                full(StatusCode::OK, JSON, relays::write_copy(&self.book.list()))
            }
            // One that is not on the list checks no relays for strangers.
            (Method::POST, relays::LIST_PATH) if self.book.announces => {
                let body = Limited::new(request.into_body(), relays::MAX_COPY_BYTES);
                let Ok(body) = body.collect().await else {
                    return empty(StatusCode::PAYLOAD_TOO_LARGE);
                };
                match self.book.answer(&body.to_bytes()).await {
                    Some(message) => {
                        let text = serde_json::to_vec(&message).unwrap_or_default();
                        full(StatusCode::OK, JSON, text)
                    }
                    None => empty(StatusCode::BAD_REQUEST),
                }
            }
            (Method::OPTIONS, relays::LIST_PATH) => {
                let mut response = empty(StatusCode::NO_CONTENT);
                let headers = response.headers_mut();
                let allow = http::HeaderValue::from_static("GET, POST");
                headers.insert(http::header::ACCESS_CONTROL_ALLOW_METHODS, allow);
                let allow = http::HeaderValue::from_static("content-type");
                headers.insert(http::header::ACCESS_CONTROL_ALLOW_HEADERS, allow);
                response
            }
            (Method::GET, "/") => {
                let page = "A PeerDrop volunteer relay. https://github.com/Today20092/peerdrop\n";
                full(StatusCode::OK, "text/plain; charset=utf-8", page)
            }
            (Method::GET, "/robots.txt") => {
                full(StatusCode::OK, "text/plain", "User-agent: *\nDisallow: /\n")
            }
            _ => empty(StatusCode::NOT_FOUND),
        }
    }
}

/// What iroh asks to see whether a captive portal sits in the way.
fn no_content(headers: &HeaderMap) -> Response<BytesBody> {
    let mut response = empty(StatusCode::NO_CONTENT);
    let fine = |c: u8| c.is_ascii_alphanumeric() || b".-_".contains(&c);
    let challenge = headers.get(CHALLENGE).map(|c| c.as_bytes());
    let challenge =
        challenge.filter(|c| !c.is_empty() && c.len() < 64 && c.iter().all(|c| fine(*c)));
    if let Some(challenge) = challenge.and_then(|c| std::str::from_utf8(c).ok())
        && let Ok(value) = http::HeaderValue::from_str(&format!("response {challenge}"))
    {
        response.headers_mut().insert(CHALLENGE_ANSWER, value);
    }
    response
}
