//! The relay server: iroh's relay inside an HTTP server of our own, which
//! also answers the routes of §11.8 and §11.12.

use std::convert::Infallible;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::v2::relays;
use bytes::Bytes;
use http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, ORIGIN};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service as _, service_fn};
use hyper_util::rt::TokioIo;
use iroh_relay::server::http_server::{BytesBody, RelayService, RelayServiceWithNotify};
use iroh_relay::server::streams::MaybeTlsStream;
use iroh_relay::tls::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpStream;
use tokio::sync::Notify;

use super::{Admissions, Directory, limits, rendezvous};

/// A connection that is no relay client yet ends after this long.
const ESTABLISH: Duration = Duration::from_secs(30);
const CHALLENGE: &str = "X-Iroh-Challenge";
const CHALLENGE_ANSWER: &str = "X-Iroh-Response";

/// How the server shows who it is.
#[non_exhaustive]
pub enum Tls {
    /// Plain HTTP for isolated tests. Exposes endpoint metadata and relay control traffic.
    None,
    /// With the certificate that the owner gave.
    Files(tokio_rustls::TlsAcceptor),
    /// With a certificate that Let's Encrypt gives for the name.
    /// Keep polling the associated ACME state for issuance and renewal.
    Acme(tokio_rustls_acme::AcmeAcceptor, Arc<rustls::ServerConfig>),
    /// With a certificate for a bare IPv4 address, from
    /// [`AddressCertificate::tls`](super::certificate::AddressCertificate::tls).
    #[cfg(feature = "unstable-relay-certificate")]
    Address(super::certificate::AddressTls),
}

pub(super) fn server_config() -> rustls::ConfigBuilder<rustls::ServerConfig, rustls::WantsVerifier>
{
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

    /// For another server with the same certificate, also once it is renewed.
    pub(super) fn config(&self) -> Option<rustls::ServerConfig> {
        match self {
            Self::None => None,
            Self::Files(acceptor) => Some(acceptor.config().as_ref().clone()),
            Self::Acme(_, config) => Some(config.as_ref().clone()),
            #[cfg(feature = "unstable-relay-certificate")]
            Self::Address(tls) => Some(tls.config()),
        }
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
            #[cfg(feature = "unstable-relay-certificate")]
            Self::Address(tls) => tls.accept(stream).await,
        }
    }
}

pub struct Server {
    pub relay: RelayService,
    pub(super) admissions: Arc<Admissions>,
    pub book: Option<Arc<dyn Directory>>,
    pub(super) rendezvous: Option<Arc<rendezvous::Rendezvous>>,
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
    pub async fn handle(
        self: Arc<Self>,
        stream: TcpStream,
        from: IpAddr,
        incoming: Arc<limits::Incoming>,
    ) {
        let _ = stream.set_nodelay(true);
        let established = Arc::new(Notify::new());
        let serve = self.serve(stream, from, established.clone(), incoming);
        tokio::pin!(serve);
        tokio::select! {
            _ = &mut serve => return,
            _ = established.notified() => {}
            _ = tokio::time::sleep(ESTABLISH) => return,
        }
        serve.await;
    }

    async fn serve(
        self: Arc<Self>,
        stream: TcpStream,
        from: IpAddr,
        established: Arc<Notify>,
        incoming: Arc<limits::Incoming>,
    ) {
        let Some(stream) = self.tls.accept(stream).await else {
            return;
        };
        let socket = self
            .admissions
            .rates
            .as_ref()
            .map(|rates| rates.lock().expect("device rates").identify(&incoming));
        let service = service_fn(move |mut request: Request<Incoming>| {
            if let Some(key) = &socket {
                request.headers_mut().insert(limits::SOCKET, key.clone());
            }
            let (server, established) = (self.clone(), established.clone());
            async move { Ok::<_, Infallible>(server.answer(request, from, established).await) }
        });
        let connection = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
        let _ = connection.with_upgrades().await;
    }

    async fn answer(
        &self,
        request: Request<Incoming>,
        from: IpAddr,
        established: Arc<Notify>,
    ) -> Response<BytesBody> {
        let path = request.uri().path().to_owned();
        let book = self.book.as_deref();
        if path == rendezvous::PATH {
            let mut response = match &self.rendezvous {
                Some(held) => hint(held, from, request).await,
                None => empty(StatusCode::NOT_FOUND),
            };
            response.headers_mut().remove(ACCESS_CONTROL_ALLOW_ORIGIN);
            return response;
        }
        match (request.method().clone(), path.as_str(), book) {
            (Method::GET, "/relay", _) => {
                let relay = RelayServiceWithNotify::with_timeout(
                    self.relay.clone(),
                    established,
                    ESTABLISH,
                );
                let answered = relay.call(request).await;
                answered.unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR))
            }
            (Method::GET, "/ping", _) => empty(StatusCode::OK),
            (Method::GET, "/generate_204", _) => no_content(request.headers()),
            (Method::GET, relays::ENTRY_PATH, Some(book)) => match book.own() {
                Some(entry) => full(StatusCode::OK, JSON, serde_json::json!(entry).to_string()),
                None => empty(StatusCode::NOT_FOUND),
            },
            (Method::GET, relays::LIST_PATH, Some(book)) => {
                full(StatusCode::OK, JSON, relays::write_copy(&book.list()))
            }
            // One that is not on the list checks no relays for strangers.
            (Method::POST, relays::LIST_PATH, Some(book)) if book.announces() => {
                let body = Limited::new(request.into_body(), relays::MAX_COPY_BYTES);
                let Ok(body) = body.collect().await else {
                    return empty(StatusCode::PAYLOAD_TOO_LARGE);
                };
                match book.answer(&body.to_bytes()).await {
                    Some(message) => {
                        let text = serde_json::to_vec(&message).unwrap_or_default();
                        full(StatusCode::OK, JSON, text)
                    }
                    None => empty(StatusCode::BAD_REQUEST),
                }
            }
            (Method::OPTIONS, relays::LIST_PATH, Some(_)) => {
                let mut response = empty(StatusCode::NO_CONTENT);
                let headers = response.headers_mut();
                let allow = http::HeaderValue::from_static("GET, POST");
                headers.insert(http::header::ACCESS_CONTROL_ALLOW_METHODS, allow);
                let allow = http::HeaderValue::from_static("content-type");
                headers.insert(http::header::ACCESS_CONTROL_ALLOW_HEADERS, allow);
                response
            }
            (Method::GET, "/", _) => {
                let page = if book.is_some() {
                    "A PeerDrop volunteer relay. https://github.com/Today20092/peerdrop\n"
                } else {
                    "A PeerDrop relay.\n"
                };
                full(StatusCode::OK, "text/plain; charset=utf-8", page)
            }
            (Method::GET, "/robots.txt", _) => {
                full(StatusCode::OK, "text/plain", "User-agent: *\nDisallow: /\n")
            }
            _ => empty(StatusCode::NOT_FOUND),
        }
    }
}

/// The answer of §11.12. A web page gets none: it could ask with the addresses
/// of its visitors, and so get around the limit for each network.
async fn hint(
    held: &rendezvous::Rendezvous,
    from: IpAddr,
    request: Request<Incoming>,
) -> Response<BytesBody> {
    if request.method() != Method::POST {
        return empty(StatusCode::NOT_FOUND);
    }
    if request.headers().contains_key(ORIGIN) {
        return empty(StatusCode::FORBIDDEN);
    }
    let kinds = request.headers().get_all(CONTENT_TYPE);
    if !kinds.iter().eq([JSON]) {
        return empty(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let body = Limited::new(request.into_body(), rendezvous::MAX_BYTES);
    let Ok(body) = body.collect().await else {
        return empty(StatusCode::PAYLOAD_TOO_LARGE);
    };
    match held.answer(from, &body.to_bytes()) {
        Some(answer) => {
            let text = serde_json::to_vec(&answer).unwrap_or_default();
            full(StatusCode::OK, JSON, text)
        }
        None => empty(StatusCode::BAD_REQUEST),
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
