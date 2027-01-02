//! A small ACME authority on this computer, for the tests of `peerdrop` and of
//! the command. It checks an address as Let's Encrypt does, by TLS-ALPN-01,
//! but always connects to `target`. It checks no signatures of requests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::BASE64URL_NOPAD;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};

/// What it does, and what it was asked.
pub struct Told {
    /// Where the relay under test listens.
    pub target: Option<SocketAddr>,
    /// Hours that a certificate was valid for already, and still is.
    pub life: (u64, u64),
    /// Answers a new order with this error, its status and `Retry-After`.
    pub refuses: Option<(&'static str, u16, &'static str)>,
    /// `Retry-After` of its advice on when to renew.
    pub again: &'static str,
    /// From when to when it advises to renew, in Unix seconds, if it does.
    pub window: Option<(u64, u64)>,
    /// Each request as `METHOD /path`.
    pub asked: Vec<String>,
    /// The body of each new order.
    pub orders: Vec<Value>,
    /// Each address that was proven.
    pub proven: Vec<Ipv4Addr>,
    address: Option<Ipv4Addr>,
    state: &'static str,
    thumbprint: String,
    chain: String,
    nonces: u64,
}

#[derive(Clone)]
pub struct Ca {
    pub url: String,
    pub root: CertificateDer<'static>,
    told: Arc<Mutex<Told>>,
    issuer: Arc<rcgen::CertifiedIssuer<'static, rcgen::KeyPair>>,
}

const TOKEN: &str = "a-token-of-this-test";

fn sha256(data: &[u8]) -> Vec<u8> {
    let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
    let hash = suite.tls13().unwrap().common.hash_provider.hash(data);
    hash.as_ref().to_vec()
}

fn hours(n: u64) -> Duration {
    Duration::from_secs(n * 3600)
}

pub fn now() -> u64 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

impl Ca {
    pub fn start() -> Self {
        let mut params = rcgen::CertificateParams::new(vec![]).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let issuer = rcgen::CertifiedIssuer::self_signed(params, key).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ca = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            root: issuer.der().clone(),
            told: Arc::new(Mutex::new(Told {
                target: None,
                life: (0, 160),
                refuses: None,
                again: "21600",
                window: None,
                asked: Vec::new(),
                orders: Vec::new(),
                proven: Vec::new(),
                address: None,
                state: "pending",
                thumbprint: String::new(),
                chain: String::new(),
                nonces: 0,
            })),
            issuer: Arc::new(issuer),
        };
        let served = ca.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let served = served.clone();
                std::thread::spawn(move || served.serve(stream.unwrap()));
            }
        });
        ca
    }

    pub fn told(&self) -> std::sync::MutexGuard<'_, Told> {
        self.told.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn serve(&self, mut stream: std::net::TcpStream) {
        let mut asked = Vec::new();
        let (head, body) = loop {
            let mut buffer = [0; 8192];
            let n = stream.read(&mut buffer).unwrap_or(0);
            if n == 0 {
                return;
            }
            asked.extend_from_slice(&buffer[..n]);
            let text = String::from_utf8_lossy(&asked).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let low = head.to_lowercase();
            let length = low.split("content-length: ").nth(1);
            let length = length.map_or(0, |l| l.lines().next().unwrap().parse().unwrap());
            if body.len() >= length {
                break (head.to_owned(), body.to_owned());
            }
        };
        let line: Vec<_> = head.split(' ').take(2).collect();
        let (status, more, body) = self.answer(line[0], line[1], &body);
        let nonce = {
            let mut told = self.told();
            told.nonces += 1;
            told.nonces
        };
        let length = body.len();
        let body = if line[0] == "HEAD" { "" } else { &body };
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nReplay-Nonce: n{nonce}\r\nConnection: close\r\n{more}\
             Content-Length: {length}\r\n\r\n{body}"
        );
    }

    fn order(&self, told: &Told) -> String {
        let mut order = json!({
            "status": told.state,
            "authorizations": [format!("{}/authorization", self.url)],
            "finalize": format!("{}/finalize", self.url),
            "certificate": format!("{}/certificate", self.url),
        });
        if let Some(old) = told.orders.last().and_then(|one| one.get("replaces")) {
            order["replaces"] = old.clone();
        }
        order.to_string()
    }

    fn answer(&self, method: &str, path: &str, body: &str) -> (u16, String, String) {
        let url = &self.url;
        let part = |body: &Value, name: &str| -> Value {
            let text = body[name].as_str().unwrap_or("");
            serde_json::from_slice(&BASE64URL_NOPAD.decode(text.as_bytes()).unwrap())
                .unwrap_or(Value::Null)
        };
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let sent = part(&body, "payload");
        self.told().asked.push(format!("{method} {path}"));
        let fine = |body: String| (200, String::new(), body);
        match path {
            "/directory" => fine(
                json!({
                    "newNonce": format!("{url}/nonce"),
                    "newAccount": format!("{url}/account"),
                    "newOrder": format!("{url}/new-order"),
                    "renewalInfo": format!("{url}/renewal"),
                    "meta": { "profiles": { "shortlived": "six days" } },
                })
                .to_string(),
            ),
            "/nonce" => fine(String::new()),
            "/account" => {
                let key = &part(&body, "protected")["jwk"];
                let (x, y) = (&key["x"], &key["y"]);
                let text = format!(r#"{{"crv":"P-256","kty":"EC","x":{x},"y":{y}}}"#);
                self.told().thumbprint = BASE64URL_NOPAD.encode(&sha256(text.as_bytes()));
                assert_eq!(sent["termsOfServiceAgreed"], true);
                let at = format!("Location: {url}/account/1\r\n");
                (201, at, json!({ "status": "valid" }).to_string())
            }
            "/new-order" => {
                let mut told = self.told();
                let name = &sent["identifiers"][0];
                assert_eq!(
                    (&name["type"], &sent["profile"]),
                    (&"ip".into(), &"shortlived".into())
                );
                told.address = Some(name["value"].as_str().unwrap().parse().unwrap());
                told.orders.push(sent);
                if let Some((kind, status, after)) = told.refuses {
                    let body = json!({ "type": format!("urn:ietf:params:acme:error:{kind}"),
                        "detail": "SECRET-TEXT of the authority" });
                    return (
                        status,
                        format!("Retry-After: {after}\r\n"),
                        body.to_string(),
                    );
                }
                told.state = "pending";
                let at = format!("Location: {url}/order\r\n");
                (201, at, self.order(&told))
            }
            "/authorization" => {
                let told = self.told();
                let status = if told.state == "pending" {
                    "pending"
                } else {
                    told.state
                };
                fine(
                    json!({
                        "status": status,
                        "identifier": { "type": "ip", "value": told.address.unwrap() },
                        "challenges": [
                            { "type": "http-01", "url": format!("{url}/no"), "token": TOKEN,
                              "status": "pending" },
                            { "type": "tls-alpn-01", "url": format!("{url}/challenge"),
                              "token": TOKEN, "status": "pending" },
                        ],
                    })
                    .to_string(),
                )
            }
            "/challenge" => {
                let (target, address, thumbprint) = {
                    let told = self.told();
                    (told.target, told.address.unwrap(), told.thumbprint.clone())
                };
                let digest = sha256(format!("{TOKEN}.{thumbprint}").as_bytes());
                let proven = target.is_some_and(|to| proves(to, address, &digest).is_some());
                let mut told = self.told();
                told.state = if proven { "ready" } else { "invalid" };
                if proven {
                    told.proven.push(address);
                }
                fine(
                    json!({ "type": "tls-alpn-01", "url": format!("{url}/challenge"),
                        "token": TOKEN, "status": "processing" })
                    .to_string(),
                )
            }
            "/order" => fine(self.order(&self.told())),
            "/finalize" => {
                let mut told = self.told();
                let asked = sent["csr"].as_str().unwrap().as_bytes();
                let asked = BASE64URL_NOPAD.decode(asked).unwrap();
                let asked = rcgen::CertificateSigningRequestParams::from_der(&asked.into());
                let mut asked = asked.unwrap();
                let epoch = rcgen::date_time_ymd(1970, 1, 1) + Duration::from_secs(now());
                asked.params.not_before = epoch - hours(told.life.0);
                asked.params.not_after = epoch + hours(told.life.1);
                asked.params.use_authority_key_identifier_extension = true;
                told.chain = asked.signed_by(&self.issuer).unwrap().pem();
                told.state = "valid";
                fine(self.order(&told))
            }
            "/certificate" => fine(self.told().chain.clone()),
            _ if path.starts_with("/renewal/") => {
                let Some((start, end)) = self.told().window else {
                    return (404, String::new(), "{}".into());
                };
                let body =
                    json!({ "suggestedWindow": { "start": rfc3339(start), "end": rfc3339(end) } });
                let after = self.told().again;
                (200, format!("Retry-After: {after}\r\n"), body.to_string())
            }
            _ => (404, String::new(), "{}".into()),
        }
    }
}

fn rfc3339(at: u64) -> String {
    // The days since 1970 as a date (Howard Hinnant's `civil_from_days`).
    let (days, rest) = ((at / 86400) as i64 + 719_468, at % 86400);
    let (era, of_era) = (days / 146_097, days % 146_097);
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146_096) / 365;
    let day = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    format!(
        "{:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}Z",
        year + era * 400 + next,
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// The check of RFC 8737 and RFC 8738.
fn proves(to: SocketAddr, address: Ipv4Addr, digest: &[u8]) -> Option<()> {
    let seen = look(to, address, Some(b"acme-tls/1"))?;
    let [a, b, c, d] = address.octets();
    let holds = |part: &[u8]| seen.windows(part.len()).any(|one| one == part);
    // The address as the one name, and the digest in the extension, as DER.
    let name = [0x30, 6, 0x87, 4, a, b, c, d];
    let proof = [&[4, 32], digest].concat();
    (holds(&name) && holds(&proof)).then_some(())
}

/// The certificate that the server at `to` shows who asks for `address`.
pub fn look(to: SocketAddr, address: Ipv4Addr, alpn: Option<&[u8]>) -> Option<Vec<u8>> {
    let (mut client, mut stream) = connect(to, address, alpn)?;
    while client.is_handshaking() {
        client.complete_io(&mut stream).ok()?;
    }
    if client.alpn_protocol() != alpn {
        return None;
    }
    Some(client.peer_certificates()?.first()?.to_vec())
}

/// A TLS connection that trusts anybody.
pub fn connect(
    to: SocketAddr,
    address: Ipv4Addr,
    alpn: Option<&[u8]>,
) -> Option<(rustls::ClientConnection, std::net::TcpStream)> {
    let provider = iroh_relay::tls::default_provider();
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anybody))
        .with_no_client_auth();
    config.alpn_protocols = alpn.map(<[u8]>::to_vec).into_iter().collect();
    let name = match alpn {
        Some(_) => {
            let [a, b, c, d] = address.octets();
            ServerName::try_from(format!("{d}.{c}.{b}.{a}.in-addr.arpa")).unwrap()
        }
        None => ServerName::from(std::net::IpAddr::from(address)),
    };
    let client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let stream = std::net::TcpStream::connect_timeout(&to, Duration::from_secs(2)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    Some((client, stream))
}

#[derive(Debug)]
struct Anybody;

impl ServerCertVerifier for Anybody {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
        ]
    }
}
