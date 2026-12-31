//! QUIC between two devices on one local network, without an iroh endpoint
//! (`docs/protocol/extensions/lan-bindings.md`). An experiment.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use iroh::{EndpointId, SecretKey, TransportAddr};
use n0_future::{FuturesUnordered, StreamExt};
use noq::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use noq::{PathId, VarInt};
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::version::TLS13;
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, SignatureScheme};

use crate::connection::Path;
use crate::control::Error;
use crate::lan::Lan as Networks;
use crate::serve::{Handshakes, Host, Server, came_from};
use crate::v2::route::Ours;
use crate::v2::{self, RoutePolicy};
use crate::wire::Profile;

/// How long a handshake may take, as over iroh.
pub(crate) const HANDSHAKE: Duration = Duration::from_secs(20);
/// How long an address may stay silent before the next one is tried as well
/// (RFC 8305 §5).
const HEAD_START: Duration = Duration::from_millis(250);
/// Attempts that one connection makes at the same time.
const AT_ONCE: usize = 8;
/// What the system may hold of a burst before this process reads it, as iroh's
/// socket. With the system's own default, a fast transfer loses packets.
const SOCKET_BUFFER: usize = 7 << 20;
/// Before the 32 bytes of an Ed25519 key in a certificate (RFC 8410).
const KEY_HEAD: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
/// Before the 32 bytes of a private one in PKCS #8.
const SECRET_HEAD: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// A peer that listens and dials on the local network, without iroh, relays or
/// lookup services. It keeps to `local_only`.
///
/// An experiment without an outside review. Only peers with this binding can
/// answer it: an iroh endpoint does not.
#[derive(Debug, Clone)]
pub struct LanQuic {
    endpoint: noq::Endpoint,
    client: noq::ClientConfig,
    id: EndpointId,
}

/// A connection, and who proved to be on the other side.
#[derive(Debug, Clone)]
pub(crate) struct Lan {
    pub(crate) conn: noq::Connection,
    pub(crate) peer: EndpointId,
}

#[derive(Debug, Clone)]
pub(crate) struct WeakLan(noq::WeakConnectionHandle, EndpointId);

impl Lan {
    fn of(conn: noq::Connection) -> Option<Self> {
        let shown = conn.peer_identity()?;
        let shown = shown.downcast::<Vec<CertificateDer<'static>>>().ok()?;
        let peer = peer_id(shown.first()?)?;
        Some(Self { conn, peer })
    }

    fn remote(&self) -> Option<SocketAddr> {
        self.conn.path(PathId::ZERO)?.remote_address().ok()
    }

    pub(crate) fn path(&self) -> Option<Path> {
        Some(Path {
            remote: TransportAddr::Ip(self.remote()?),
            selected: true,
            rtt: self.conn.rtt(PathId::ZERO).unwrap_or_default(),
        })
    }

    pub(crate) fn weak(&self) -> WeakLan {
        WeakLan(self.conn.weak_handle(), self.peer)
    }
}

impl WeakLan {
    pub(crate) fn upgrade(&self) -> Option<Lan> {
        let conn = self.0.upgrade()?;
        Some(Lan { conn, peer: self.1 })
    }
}

impl LanQuic {
    /// Listens on `addr`, an address of this device on the local network. Port
    /// 0 takes any. `key` is this peer's identity, as in
    /// [`NodeOptions::key`](crate::NodeOptions).
    pub fn bind(key: &[u8; 32], addr: SocketAddr) -> Result<Self, Error> {
        if !Networks::now().holds(&addr) {
            return Err(Error::NoRoute("this is no address of a local network"));
        }
        let (server, client) = tls(key)?;
        let server = QuicServerConfig::try_from(server).map_err(Error::connection)?;
        let client = QuicClientConfig::try_from(client).map_err(Error::connection)?;
        let mut server = noq::ServerConfig::with_crypto(Arc::new(server));
        let mut client = noq::ClientConfig::new(Arc::new(client));
        let transport = Arc::new(transport());
        // Another address would be another route. Then dial again.
        server.migration(false).transport_config(transport.clone());
        client.transport_config(transport);
        Ok(Self {
            endpoint: socket(addr)
                .and_then(|socket| {
                    let config = noq::EndpointConfig::default();
                    noq::Endpoint::new(config, Some(server), socket, Arc::new(noq::TokioRuntime))
                })
                .map_err(Error::connection)?,
            client,
            id: SecretKey::from_bytes(key).public(),
        })
    }

    #[must_use]
    pub fn id(&self) -> String {
        self.id.to_string()
    }

    /// Where it listens.
    pub fn addr(&self) -> Result<SocketAddr, Error> {
        self.endpoint.local_addr().map_err(Error::connection)
    }

    /// Connects to `peer` at the first of `addrs` that answers, and greets it.
    /// Addresses outside the local networks of this device are left out.
    pub async fn connect(
        &self,
        peer: &str,
        addrs: &[SocketAddr],
        profile: Option<&Profile>,
    ) -> Result<v2::Session, Error> {
        let wanted: EndpointId = peer.parse().map_err(Error::connection)?;
        let lan = race(addrs, |addr| self.dial(wanted, addr)).await?;
        v2::Session::open_on(lan.into(), self.id(), profile, route(), &[]).await
    }

    async fn dial(&self, wanted: EndpointId, addr: SocketAddr) -> Result<Lan, Error> {
        let connecting = self
            .endpoint
            .connect_with(self.client.clone(), addr, &name_of(&wanted))
            .map_err(Error::connection)?;
        let conn = tokio::time::timeout(HANDSHAKE, connecting)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(Error::connection)?;
        match Lan::of(conn.clone()) {
            Some(lan) if lan.peer == wanted => Ok(lan),
            _ => {
                conn.close(VarInt::from_u32(0), b"");
                Err(Error::Connection("another peer answers there".into()))
            }
        }
    }

    /// Answers peers until [`close`](Self::close).
    pub async fn serve(&self, host: Arc<dyn Host>) {
        host.state().clone().recover().await;
        let server = Server::on(route());
        let handshakes = Handshakes::default();
        while let Some(incoming) = self.endpoint.accept().await {
            let from = incoming.remote_address();
            if !Networks::now().holds(&from) {
                incoming.ignore();
                continue;
            }
            let pushed_out = handshakes.begin((came_from(Some(from.ip())), None));
            let (host, server, me) = (host.clone(), server.clone(), self.id());
            tokio::spawn(async move {
                let conn = tokio::select! {
                    conn = tokio::time::timeout(HANDSHAKE, incoming.into_future()) => conn,
                    _ = pushed_out => return,
                };
                if let Ok(Ok(conn)) = conn
                    && let Some(lan) = Lan::of(conn)
                {
                    // A peer that breaks the rules only loses its connection.
                    let _ = server.serve(lan, &me, &*host).await;
                }
            });
        }
    }

    /// Ends every connection, and waits a moment so that the peers hear it.
    pub async fn close(&self) {
        self.endpoint.close(VarInt::from_u32(0), b"");
        let _ = tokio::time::timeout(Duration::from_secs(3), self.endpoint.wait_idle()).await;
    }
}

/// The first connection to an address on the local network. The other attempts
/// end with it, before any of them said more than who this peer is.
pub(crate) async fn race<T, F: Future<Output = Result<T, Error>>>(
    addrs: &[SocketAddr],
    dial: impl Fn(SocketAddr) -> F,
) -> Result<T, Error> {
    let networks = Networks::now();
    let near = addrs.iter().filter(|addr| networks.holds(addr));
    // A list, as an iterator with this closure would keep callers from spawning.
    let mut addrs = near.copied().collect::<Vec<_>>().into_iter().peekable();
    let mut dials = FuturesUnordered::new();
    let mut last = Error::NoRoute("no address on the local network");
    loop {
        if dials.len() < AT_ONCE
            && let Some(addr) = addrs.next()
        {
            dials.push(dial(addr));
        }
        if dials.is_empty() {
            return Err(last);
        }
        let more = dials.len() < AT_ONCE && addrs.peek().is_some();
        let wait = if more { HEAD_START } else { HANDSHAKE };
        match tokio::time::timeout(wait, dials.next()).await {
            Ok(Some(Ok(made))) => return Ok(made),
            Ok(Some(Err(error))) => last = error,
            Ok(None) | Err(_) => {}
        }
    }
}

pub(crate) fn route() -> Ours {
    Ours {
        policy: RoutePolicy::LocalOnly,
        relayless: true,
        ..Ours::default()
    }
}

fn socket(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
    let socket = std::net::UdpSocket::bind(crate::lan::held(addr)?)?;
    // The system may give less, and then it is only slower.
    let options = socket2::SockRef::from(&socket);
    let _ = options.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = options.set_send_buffer_size(SOCKET_BUFFER);
    Ok(socket)
}

/// The limits of [`v2::transport`], which only iroh's endpoint takes.
fn transport() -> noq::TransportConfig {
    let mut config = noq::TransportConfig::default();
    config
        .max_concurrent_bidi_streams(8u32.into())
        .max_concurrent_uni_streams(v2::persistent::WAITING.into())
        .stream_receive_window(v2::persistent::WINDOW.into())
        .receive_window(v2::persistent::ROOM.into())
        .send_window(v2::persistent::ROOM.into())
        .keep_alive_interval(Some(Duration::from_secs(10)))
        .datagram_receive_buffer_size(None)
        .congestion_controller_factory(v2::congestion());
    config
}

/// Both sides of TLS (§1 of the document), for either binding.
pub(crate) fn tls(key: &[u8; 32]) -> Result<(rustls::ServerConfig, rustls::ClientConfig), Error> {
    #[expect(deprecated, reason = "iroh uses the same algorithms")]
    let provider = Arc::new(ring::default_provider());
    let secret = PrivatePkcs8KeyDer::from([&SECRET_HEAD[..], key].concat());
    let pair =
        KeyPair::from_pkcs8_der_and_sign_algo(&secret, &PKCS_ED25519).map_err(Error::connection)?;
    let shown = vec![
        CertificateParams::default()
            .self_signed(&pair)
            .map_err(Error::connection)?
            .der()
            .clone(),
    ];
    let anybody = Arc::new(AnyKey(provider.clone()));

    let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(Error::connection)?
        .with_client_cert_verifier(anybody.clone())
        .with_single_cert(shown.clone(), secret.clone_key().into())
        .map_err(Error::connection)?;
    server.alpn_protocols = vec![v2::ALPN.to_vec()];
    // Each connection proves both keys again.
    server.send_tls13_tickets = 0;
    server.max_early_data_size = 0;

    let mut client = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(Error::connection)?
        .dangerous()
        .with_custom_certificate_verifier(anybody)
        .with_client_auth_cert(shown, secret.into())
        .map_err(Error::connection)?;
    client.alpn_protocols = vec![v2::ALPN.to_vec()];
    client.enable_sni = false;
    client.resumption = rustls::client::Resumption::disabled();

    Ok((server, client))
}

/// Whose certificate it is, or `None` without an Ed25519 key.
pub(crate) fn peer_id(shown: &CertificateDer<'_>) -> Option<EndpointId> {
    let shown = webpki::EndEntityCert::try_from(shown).ok()?;
    let key = shown.subject_public_key_info();
    let key = key.as_ref().strip_prefix(&KEY_HEAD)?;
    EndpointId::from_bytes(key.try_into().ok()?).ok()
}

/// What a dialler calls the peer that it wants, so that TLS ends before this
/// device shows its own certificate to another one. The name is not sent:
/// nobody on the network needs to see it.
pub(crate) fn name_of(peer: &EndpointId) -> String {
    let id = peer.to_string();
    // A label of a name has at most 63 letters.
    let (head, tail) = id.split_at(32);
    format!("{head}.{tail}.invalid")
}

/// Takes the certificate of every Ed25519 key from a client, and only that of
/// [`name_of`] from a server. TLS still checks the signature of the handshake,
/// which proves that the peer holds the key.
#[derive(Debug)]
struct AnyKey(Arc<CryptoProvider>);

impl AnyKey {
    fn check(shown: &CertificateDer<'_>) -> Result<EndpointId, rustls::Error> {
        peer_id(shown).ok_or(CertificateError::BadEncoding.into())
    }

    fn proved(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, shown, signed, known)
    }
}

const NO_TLS12: rustls::Error =
    rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls12NotOffered);

impl ServerCertVerifier for AnyKey {
    fn verify_server_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        wanted: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let peer = Self::check(shown)?;
        if wanted.to_str() != name_of(&peer) {
            return Err(rustls::Error::General("another peer answers there".into()));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(NO_TLS12)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proved(message, shown, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for AnyKey {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Self::check(shown).map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(NO_TLS12)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proved(message, shown, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    type Shown = (
        Vec<CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    );

    fn shows(kind: &'static rcgen::SignatureAlgorithm) -> Shown {
        let pair = KeyPair::generate_for(kind).unwrap();
        let made = CertificateParams::default().self_signed(&pair).unwrap();
        let secret = PrivatePkcs8KeyDer::from(pair.serialize_der());
        (vec![made.der().clone()], secret.into())
    }

    #[test]
    fn the_socket_holds_more_than_the_system_gives_by_itself() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let holds = |socket| socket2::SockRef::from(&socket).recv_buffer_size().unwrap();
        let plain = holds(std::net::UdpSocket::bind(addr).unwrap());
        assert!(holds(socket(addr).unwrap()) > plain);
    }

    /// Whether a client with this certificate and protocol gets a connection.
    async fn gets_in(shown: Option<Shown>, alpn: &[u8]) -> bool {
        #[expect(deprecated, reason = "iroh uses the same algorithms")]
        let provider = Arc::new(ring::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyKey(provider)));
        let mut client = match shown {
            Some((shown, secret)) => client.with_client_auth_cert(shown, secret).unwrap(),
            None => client.with_no_client_auth(),
        };
        client.alpn_protocols = vec![alpn.to_vec()];
        let client = QuicClientConfig::try_from(client).unwrap();

        let there = LanQuic::bind(&[1; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
        let here = noq::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let dialling = here
            .connect_with(
                noq::ClientConfig::new(Arc::new(client)),
                there.addr().unwrap(),
                &name_of(&there.id),
            )
            .unwrap();
        let answer = async { there.endpoint.accept().await.unwrap().await };
        let (_, answered) = tokio::join!(dialling, answer);
        answered.ok().and_then(Lan::of).is_some()
    }

    #[tokio::test]
    async fn only_an_ed25519_key_and_this_protocol_get_in() {
        assert!(gets_in(Some(shows(&PKCS_ED25519)), v2::ALPN).await);
        assert!(!gets_in(None, v2::ALPN).await, "without a key");
        let other = shows(&rcgen::PKCS_ECDSA_P256_SHA256);
        assert!(
            !gets_in(Some(other), v2::ALPN).await,
            "with another kind of key"
        );
        assert!(!gets_in(Some(shows(&PKCS_ED25519)), crate::ALPN).await);
    }

    #[tokio::test]
    async fn another_peer_at_the_address_does_not_learn_who_dials() {
        let bind = |key| LanQuic::bind(&[key; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
        let (here, there, other) = (bind(1), bind(2), bind(3));
        for (wanted, gets_in) in [(&there, true), (&other, false)] {
            let answer = async { there.endpoint.accept().await.unwrap().await };
            let dial = here.dial(wanted.id, there.addr().unwrap());
            let (dialled, answered) = tokio::join!(dial, answer);
            assert_eq!(dialled.is_ok(), gets_in);
            let shown = answered.ok().and_then(Lan::of).map(|lan| lan.peer);
            assert_eq!(shown, gets_in.then_some(here.id));
        }
    }

    /// The addresses come from a link, a paired device or anybody on the network.
    #[tokio::test]
    async fn only_addresses_on_the_local_network_are_dialled() {
        let away = [
            "192.0.2.1:9",
            "8.8.8.8:9",
            "100.64.0.1:9",
            "0.0.0.0:9",
            "255.255.255.255:9",
            "224.0.0.251:9",
            "[2001:db8::1]:9",
            "[fd7a:115c:a1e0::1]:9",
            "[::ffff:8.8.8.8]:9",
        ];
        let named: Vec<SocketAddr> = (away.iter().chain(&["127.0.0.1:9"]))
            .map(|addr| addr.parse().unwrap())
            .collect();
        let dialled = std::sync::Mutex::new(Vec::new());
        let raced = race(&named, async |addr| {
            dialled.lock().unwrap().push(addr);
            Err::<(), _>(Error::Timeout)
        });
        raced.await.unwrap_err();
        assert_eq!(*dialled.lock().unwrap(), named[away.len()..]);
    }

    #[test]
    fn a_certificate_only_carries_a_key() {
        let file = "../../docs/protocol/fixtures/bindings-draft.json";
        let cases: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        for case in cases["certificates"].as_array().unwrap() {
            let shown = case["certificate_hex"].as_str().unwrap().as_bytes();
            let shown = data_encoding::HEXLOWER.decode(shown).unwrap();
            let found = peer_id(&shown.into()).map(|id| id.to_string());
            assert_eq!(found.as_deref(), case["peer_id"].as_str());
        }
    }
}
