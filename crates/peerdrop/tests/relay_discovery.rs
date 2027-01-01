//! QUIC address discovery of a relay, with iroh's own client and with a
//! stranger who writes any datagram.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::{SecretKey, dns::DnsResolver};
use iroh_relay::client::ClientBuilder;
use iroh_relay::quic::{ALPN_QUIC_ADDR_DISC, QuicClient};
use iroh_relay::tls::default_provider;
use n0_future::StreamExt;
use noq::crypto::rustls::QuicClientConfig;
use peerdrop::relay_server::{
    Access, AddressDiscovery, Config, Limits, Period, Relay, RelayUrl, Tls,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::net::{TcpListener, UdpSocket};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(5);
const HERE: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);

/// Serves the certificate that is in place now, as one that gets renewed.
#[derive(Debug)]
struct Current(Mutex<Arc<CertifiedKey>>);

impl ResolvesServerCert for Current {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.lock().unwrap().clone())
    }
}

fn certificate() -> (Arc<CertifiedKey>, CertificateDer<'static>) {
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let key = default_provider().key_provider.load_private_key(key);
    let root = made.cert.der().clone();
    let certified = CertifiedKey::new(vec![root.clone()], key.unwrap());
    (Arc::new(certified), root)
}

fn trust(root: &CertificateDer<'static>) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    rustls::ClientConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

struct Served {
    relay: Relay,
    url: RelayUrl,
    /// Where it answers address discovery.
    at: SocketAddr,
    root: CertificateDer<'static>,
    current: Arc<Current>,
}

impl Served {
    async fn new(limits: Limits) -> Self {
        let (key, root) = certificate();
        let current = Arc::new(Current(Mutex::new(key)));
        let tls = rustls::ServerConfig::builder_with_provider(default_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(current.clone());
        let tls = Tls::Files(tokio_rustls::TlsAcceptor::from(Arc::new(tls)));
        let listener = TcpListener::bind(HERE).await.unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let url: RelayUrl = url.parse().unwrap();
        let socket = std::net::UdpSocket::bind(HERE).unwrap();
        let at = socket.local_addr().unwrap();
        let mut config = Config::new(url.clone(), tls, Access::Open, limits);
        config.address_discovery = Some(socket);
        Self {
            relay: config.start(listener).unwrap(),
            url,
            at,
            root,
            current,
        }
    }

    fn state(&self) -> AddressDiscovery {
        self.relay.address_discovery().unwrap()
    }

    fn bytes(&self) -> u64 {
        self.relay.usage().state().0
    }

    async fn until(&self, what: &str, is: impl Fn(&Self) -> bool) {
        let done = timeout(SOON, async {
            while !is(self) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let text = format!("{what}: {:?}, {} bytes", self.state(), self.bytes());
        done.await.expect(&text);
    }

    /// Whether a device is still admitted to the relay itself.
    async fn relays(&self) -> bool {
        let dns = DnsResolver::builder().disable_fallback().build();
        let client = ClientBuilder::new(self.url.clone(), SecretKey::generate(), dns);
        let client = client.tls_client_config(trust(&self.root));
        matches!(timeout(SOON, client.connect()).await, Ok(Ok(_)))
    }
}

/// What iroh asks a relay with.
fn device(root: &CertificateDer<'static>) -> QuicClient {
    let endpoint = noq::Endpoint::client(HERE.into()).unwrap();
    QuicClient::new(endpoint, trust(root))
}

async fn ask(device: &QuicClient, at: SocketAddr) -> Option<(noq::Connection, SocketAddr)> {
    let connection = timeout(SOON, device.create_conn(at, "127.0.0.1")).await;
    let connection = connection.ok()?.ok()?;
    let seen = timeout(SOON, connection.observed_external_addr().next()).await;
    Some((connection, seen.ok()??))
}

/// A router between a device and the relay, which keeps what passes and can
/// send on from another address.
struct Router {
    at: SocketAddr,
    outside: Arc<Mutex<Arc<UdpSocket>>>,
    asked: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The bytes that came back, by the address they came to.
    back: Arc<Mutex<HashMap<SocketAddr, u64>>>,
}

impl Router {
    async fn new(relay: SocketAddr) -> Self {
        let inside = UdpSocket::bind(HERE).await.unwrap();
        let at = inside.local_addr().unwrap();
        let first = Arc::new(UdpSocket::bind(HERE).await.unwrap());
        let outside = Arc::new(Mutex::new(first));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let back = Arc::new(Mutex::new(HashMap::new()));
        let router = Self {
            at,
            outside: outside.clone(),
            asked: asked.clone(),
            back: back.clone(),
        };
        tokio::spawn(async move {
            let (mut up, mut down) = ([0; 2048], [0; 2048]);
            let mut device = None;
            loop {
                let out = outside.lock().unwrap().clone();
                tokio::select! {
                    Ok((n, from)) = inside.recv_from(&mut up) => {
                        device = Some(from);
                        asked.lock().unwrap().push(up[..n].to_vec());
                        let out = outside.lock().unwrap().clone();
                        out.send_to(&up[..n], relay).await.unwrap();
                    }
                    Ok((n, _)) = out.recv_from(&mut down) => {
                        let to = out.local_addr().unwrap();
                        *back.lock().unwrap().entry(to).or_insert(0) += n as u64;
                        inside.send_to(&down[..n], device.unwrap()).await.unwrap();
                    }
                    // Looks again which socket is outside.
                    () = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
            }
        });
        router
    }

    /// The bytes of all datagrams, in both directions.
    fn carried(&self) -> u64 {
        let asked = self.asked.lock().unwrap();
        let back: u64 = self.back.lock().unwrap().values().sum();
        asked.iter().map(|one| one.len() as u64).sum::<u64>() + back
    }

    fn outside(&self) -> SocketAddr {
        self.outside.lock().unwrap().local_addr().unwrap()
    }
}

/// Everything that comes back for one datagram of a sender nobody has seen.
async fn answers(at: SocketAddr, datagram: &[u8]) -> Vec<Vec<u8>> {
    let stranger = UdpSocket::bind(HERE).await.unwrap();
    stranger.send_to(datagram, at).await.unwrap();
    let mut answers = Vec::new();
    let mut buffer = [0; 2048];
    let wait = Duration::from_millis(100);
    while let Ok(Ok((n, _))) = timeout(wait, stranger.recv_from(&mut buffer)).await {
        answers.push(buffer[..n].to_vec());
    }
    answers
}

#[tokio::test]
async fn a_device_learns_its_address_and_every_byte_counts() {
    let served = Served::new(Limits::default()).await;
    let router = Router::new(served.at).await;
    let (connection, seen) = ask(&device(&served.root), router.at).await.unwrap();
    assert_eq!(seen, router.outside());
    assert_eq!(served.state().connections, 1);
    assert_eq!(served.relay.connections(), 0, "places of their own");
    connection.close(1_u8.into(), b"finished");
    served.until("closed", |s| s.state().connections == 0).await;
    served
        .until("counted", |s| s.bytes() == router.carried())
        .await;
    assert!(router.carried() < 16 * 1024, "{}", router.carried());
    assert_eq!(served.state().dropped, 0);
    served.relay.stop().await;
    let free = |_: &Served| std::net::UdpSocket::bind(served.at).is_ok();
    served.until("the port is free again", free).await;
}

#[tokio::test]
async fn nobody_gets_more_than_they_sent_before_they_prove_their_address() {
    let served = Served::new(Limits::default()).await;
    let router = Router::new(served.at).await;
    let (connection, _) = ask(&device(&served.root), router.at).await.unwrap();
    connection.close(1_u8.into(), b"finished");
    served.until("closed", |s| s.state().connections == 0).await;

    // All that a real device sent, now from somebody else.
    let mut datagrams = router.asked.lock().unwrap().clone();
    let first = datagrams[0].clone();
    assert!(first.len() >= 1200);
    // A short one, and one that a router damaged.
    datagrams.push(first[..600].to_vec());
    let mut damaged = first.clone();
    damaged[600] ^= 1;
    datagrams.push(damaged);
    // Other versions: none, a draft, and one that asks for the list.
    for version in [0, 0xff00_001d, 0x1a2a_3a4a_u32] {
        for size in [7, 23, 100, 1200] {
            let mut datagram = vec![0; size];
            datagram[0] = 0xc0;
            datagram[1..5].copy_from_slice(&version.to_be_bytes());
            datagrams.push(datagram);
        }
    }
    // Connections that nobody has.
    for size in [1, 21, 22, 23, 40, 1200] {
        datagrams.push(vec![0x47; size]);
    }

    let (mut retries, mut closes) = (0, 0);
    for datagram in &datagrams {
        let answers = answers(served.at, datagram).await;
        let sent: usize = answers.iter().map(Vec::len).sum();
        assert!(sent <= datagram.len(), "{sent} for {}", datagram.len());
        for answer in &answers {
            assert_ne!(answer.get(1..5), Some(&[0; 4][..]), "a list of versions");
            match answer[0] & 0xf0 {
                0xf0 => retries += 1,
                0xc0 => closes += 1,
                _ => {}
            }
        }
    }
    assert!(retries > 0, "a first datagram is asked to prove its sender");
    assert!(closes > 0, "a proof of another address is refused");
    assert_eq!(served.state().connections, 0);
    served.relay.stop().await;
}

#[tokio::test]
async fn a_connection_from_another_address_gets_nothing_there() {
    let served = Served::new(Limits::default()).await;
    let router = Router::new(served.at).await;
    let mut tls = trust(&served.root);
    tls.alpn_protocols = vec![ALPN_QUIC_ADDR_DISC.to_vec()];
    let tls = QuicClientConfig::try_from(tls).unwrap();
    let mut config = noq::ClientConfig::new(Arc::new(tls));
    let mut transport = noq::TransportConfig::default();
    // Large ones, as a server may answer with three times their bytes.
    transport
        .keep_alive_interval(Some(Duration::from_millis(30)))
        .pad_to_mtu(true);
    config.transport_config(Arc::new(transport));
    let endpoint = noq::Endpoint::client(HERE.into()).unwrap();
    let connection = endpoint.connect_with(config, router.at, "127.0.0.1");
    let _connection = connection.unwrap().await.unwrap();

    let first = router.outside();
    let asked = || router.asked.lock().unwrap().len();
    // Only a finished handshake lets a device move.
    let before = asked();
    served.until("settled", |_| asked() >= before + 5).await;
    let moved = Arc::new(UdpSocket::bind(HERE).await.unwrap());
    *router.outside.lock().unwrap() = moved;
    let before = asked();
    served.until("sent more", |_| asked() >= before + 5).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let back = router.back.lock().unwrap().clone();
    assert!(back[&first] > 0);
    assert_eq!(back.get(&router.outside()), None);
    served.relay.stop().await;
}

#[tokio::test]
async fn a_flood_ends_at_the_share_of_the_day_and_the_relay_goes_on() {
    let mut limits = Limits::default();
    // A twentieth is 40 000 bytes.
    (limits.cap, limits.period) = (Some(800_000), Period::Day);
    let served = Served::new(limits).await;
    let router = Router::new(served.at).await;
    let (connection, _) = ask(&device(&served.root), router.at).await.unwrap();
    connection.close(1_u8.into(), b"finished");
    served.until("closed", |s| s.state().connections == 0).await;
    let first = router.asked.lock().unwrap()[0].clone();
    for _ in 0..100 {
        let stranger = UdpSocket::bind(HERE).await.unwrap();
        stranger.send_to(&first, served.at).await.unwrap();
    }
    served.until("paused", |s| s.state().paused).await;
    let bytes = served.bytes();
    // The last one that came in is counted whole.
    assert!((40_000..43_000).contains(&bytes), "{bytes}");
    assert!(answers(served.at, &first).await.is_empty());
    assert_eq!(served.bytes(), bytes);
    assert!(served.state().dropped > 0);
    assert!(served.relays().await);
    served.relay.stop().await;
}

#[tokio::test]
async fn a_flood_ends_at_the_rate_and_devices_are_answered_after_it() {
    let mut limits = Limits::default();
    limits.cap = None;
    let served = Served::new(limits).await;
    let router = Router::new(served.at).await;
    drop(ask(&device(&served.root), router.at).await.unwrap());
    let first = router.asked.lock().unwrap()[0].clone();
    let start = std::time::Instant::now();
    let stranger = UdpSocket::bind(HERE).await.unwrap();
    for n in 0..1000 {
        stranger.send_to(&first, served.at).await.unwrap();
        if n % 20 == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    served.until("limited", |s| s.state().dropped > 0).await;
    let most = (256 << 10) + (start.elapsed().as_secs() + 1) * (16 << 10) + 32 * 1024;
    assert!(served.bytes() < most, "{} of {most}", served.bytes());
    assert!(!served.state().paused);
    assert!(ask(&device(&served.root), served.at).await.is_some());
    served.relay.stop().await;
}

#[tokio::test]
async fn too_many_connections_take_no_place_from_the_relay() {
    let mut limits = Limits::default();
    limits.connections = 1;
    let served = Served::new(limits).await;
    let device = device(&served.root);
    let (connection, _) = ask(&device, served.at).await.unwrap();
    assert!(ask(&device, served.at).await.is_none());
    assert!(served.relays().await);
    connection.close(1_u8.into(), b"finished");
    served.until("closed", |s| s.state().connections == 0).await;
    assert!(ask(&device, served.at).await.is_some());
    served.relay.stop().await;
}

#[tokio::test]
async fn a_renewed_certificate_is_served_without_a_restart() {
    let served = Served::new(Limits::default()).await;
    assert!(ask(&device(&served.root), served.at).await.is_some());
    let (key, root) = certificate();
    *served.current.0.lock().unwrap() = key;
    assert!(ask(&device(&root), served.at).await.is_some());
    assert!(ask(&device(&served.root), served.at).await.is_none());
    served.relay.stop().await;
}

#[tokio::test]
async fn a_socket_that_cannot_be_served_does_not_stop_the_relay() {
    let (key, _) = certificate();
    let tls = rustls::ServerConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Current(Mutex::new(key))));
    let tls = Tls::Files(tokio_rustls::TlsAcceptor::from(Arc::new(tls)));
    let listener = TcpListener::bind(HERE).await.unwrap();
    let at = listener.local_addr().unwrap();
    let url = format!("https://{at}/").parse().unwrap();
    let mut config = Config::new(url, tls, Access::Open, Limits::default());
    // Neither is a UDP socket, so the system refuses it.
    #[cfg(unix)]
    let other = std::os::fd::OwnedFd::from(std::fs::File::open(".").unwrap());
    #[cfg(windows)]
    let other = std::os::windows::io::OwnedSocket::from(std::net::TcpListener::bind(HERE).unwrap());
    config.address_discovery = Some(other.into());
    let relay = config.start(listener).unwrap();
    assert_eq!(relay.address_discovery(), None);
    assert!(tokio::net::TcpStream::connect(at).await.is_ok());
    relay.stop().await;
}

#[tokio::test]
async fn without_tls_it_does_not_start() {
    let listener = TcpListener::bind(HERE).await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let limits = Limits::default();
    let mut config = Config::new(url.parse().unwrap(), Tls::None, Access::Open, limits);
    config.address_discovery = Some(std::net::UdpSocket::bind(HERE).unwrap());
    let error = config.start(listener).err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}
