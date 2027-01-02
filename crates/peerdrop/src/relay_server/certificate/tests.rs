#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::SocketAddr;

use super::super::{Access, Config, Limits, Relay};
use super::*;

#[path = "../../../tests/acme/mod.rs"]
mod acme;

use acme::{Ca, connect, look, now};

/// An address for documents. Nobody has it.
const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);

struct Place {
    ca: Ca,
    dir: tempfile::TempDir,
    /// Seconds that the clock of the certificate is ahead.
    ahead: Arc<AtomicU64>,
}

impl Place {
    fn new() -> Self {
        Self {
            ca: Ca::start(),
            dir: tempfile::tempdir().unwrap(),
            ahead: Arc::default(),
        }
    }

    fn open(&self, address: Ipv4Addr) -> AddressCertificate {
        let authority = Authority::Other {
            directory: format!("{}/directory", self.ca.url),
            roots: Vec::new(),
        };
        let ahead = self.ahead.clone();
        let clock: Clock = Arc::new(move || now() + ahead.load(Ordering::Relaxed));
        AddressCertificate::with_clock(address, authority, self.dir.path(), clock).unwrap()
    }

    fn later(&self, seconds: u64) {
        self.ahead.fetch_add(seconds, Ordering::Relaxed);
    }

    /// A relay with this certificate. The authority finds it.
    async fn relay(&self, certificate: &AddressCertificate) -> (Relay, SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let url = format!("https://{ADDRESS}/").parse().unwrap();
        let config = Config::new(url, certificate.tls(), Access::Open, Limits::default());
        self.ca.told().target = Some(at);
        (config.start(listener).unwrap(), at)
    }

    fn orders(&self) -> usize {
        self.ca.told().orders.len()
    }

    fn requests(&self) -> usize {
        self.ca.told().asked.len()
    }
}

async fn shown(at: SocketAddr) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || look(at, ADDRESS, None))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_proves_its_address_and_shows_the_certificate() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    assert!(certificate.is_due());
    assert_eq!(certificate.status().expires_in, None);
    let (relay, at) = place.relay(&certificate).await;
    assert_eq!(shown(at).await, None, "no certificate yet");
    certificate.obtain().await.unwrap();
    assert_eq!(place.ca.told().proven, [ADDRESS]);
    let left = certificate.status().expires_in.unwrap();
    assert!((159 * HOUR..=160 * HOUR).contains(&left), "{left}");
    let first = shown(at).await.unwrap();
    // Nobody is shown the proof any more.
    let proof = tokio::task::spawn_blocking(move || look(at, ADDRESS, Some(PROOF)));
    assert_eq!(proof.await.unwrap(), None);

    // Another start uses what is there, and nothing is ordered twice.
    let again = place.open(ADDRESS);
    assert!(again.status().expires_in.is_some());
    again.obtain().await.unwrap();
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 1);
    relay.stop().await;
    let (relay, at) = place.relay(&again).await;
    assert_eq!(shown(at).await.unwrap(), first);
    relay.stop().await;
    // Another address needs its own.
    assert_eq!(
        place.open(Ipv4Addr::new(192, 0, 2, 8)).status().expires_in,
        None
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_checks_the_address_trusts_the_certificate() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, at) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(place.ca.root.clone()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    for (name, trusted) in [(ADDRESS, true), (Ipv4Addr::new(192, 0, 2, 8), false)] {
        let stream = TcpStream::connect(at).await.unwrap();
        let name = std::net::IpAddr::from(name).into();
        assert_eq!(connector.connect(name, stream).await.is_ok(), trusted);
    }
    relay.stop().await;
}

/// One request on a connection that stays open.
fn ping(client: &mut rustls::ClientConnection, stream: &mut std::net::TcpStream) -> String {
    let mut tls = rustls::Stream::new(client, stream);
    tls.write_all(b"GET /ping HTTP/1.1\r\nHost: relay\r\n\r\n")
        .unwrap();
    let mut buffer = [0; 1024];
    let n = tls.read(&mut buffer).unwrap();
    String::from_utf8_lossy(&buffer[..n]).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_leaves_open_connections_alone() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, at) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    let first = shown(at).await.unwrap();
    let (mut client, mut stream) = tokio::task::spawn_blocking(move || {
        let (mut client, mut stream) = connect(at, ADDRESS, None).unwrap();
        assert!(ping(&mut client, &mut stream).starts_with("HTTP/1.1 200"));
        (client, stream)
    })
    .await
    .unwrap();

    let advised = now() + 80 * HOUR;
    place.ca.told().window = Some((advised, advised));
    place.later(79 * HOUR);
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 1);
    place.later(2 * HOUR);
    assert!(certificate.is_due());
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 2);
    let replaces = place.ca.told().orders[1]["replaces"].clone();
    assert!(replaces.as_str().is_some_and(|id| id.contains('.')));
    assert_ne!(shown(at).await.unwrap(), first);
    let answer = tokio::task::spawn_blocking(move || ping(&mut client, &mut stream));
    assert!(answer.await.unwrap().starts_with("HTTP/1.1 200"));
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn it_renews_when_the_authority_advises_it() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, _) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    place.ca.told().window = Some((now() - 10, now() - 5));
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 1, "it asks for advice every six hours");
    place.later(6 * HOUR + 1);
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 2);
    // Without advice: after half of the time.
    place.ca.told().window = None;
    place.later(73 * HOUR);
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 2);
    place.later(2 * HOUR);
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 3);
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_wait_longer_each_time_also_after_a_restart() {
    let place = Place::new();
    let mut certificate = place.open(ADDRESS);
    // The connection of the authority does not arrive.
    for hours in [1, 2, 4, 6, 6] {
        assert_eq!(
            certificate.obtain().await,
            Err(CertificateProblem::NotProven)
        );
        let (orders, requests) = (place.orders(), place.requests());
        // A service that starts again and again sends nothing.
        certificate = place.open(ADDRESS);
        let status = certificate.status();
        assert_eq!(status.problem, Some(CertificateProblem::NotProven));
        let wait = status.retry_in.unwrap();
        assert!((hours * HOUR - 60..=hours * HOUR).contains(&wait), "{wait}");
        place.later(wait - 30);
        assert!(!certificate.is_due());
        assert!(certificate.obtain().await.is_err());
        assert_eq!((place.orders(), place.requests()), (orders, requests));
        place.later(31);
    }
    // It works again at last, and starts from nothing.
    let (relay, _) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    assert_eq!(certificate.status().problem, None);
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_renewal_keeps_the_certificate_and_drops_the_old_name() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, at) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    let first = shown(at).await;
    place.ca.told().window = Some((now(), now()));
    place.later(81 * HOUR);
    place.ca.told().refuses = Some(("malformed", 400, "0"));
    assert_eq!(certificate.obtain().await, Err(CertificateProblem::Refused));
    assert_eq!(shown(at).await, first);
    assert!(certificate.status().expires_in.is_some());
    place.ca.told().refuses = None;
    place.later(HOUR);
    certificate.obtain().await.unwrap();
    assert!(place.ca.told().orders[1].get("replaces").is_some());
    let told = place.ca.told().orders[2].clone();
    assert!(told.get("replaces").is_none(), "{told}");
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn it_waits_as_long_as_the_authority_says() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    place.ca.told().refuses = Some(("rateLimited", 429, "100000"));
    let problem = certificate.obtain().await.unwrap_err();
    assert_eq!(problem, CertificateProblem::RateLimited);
    assert_eq!(problem.to_string(), "rate_limited");
    let wait = certificate.status().retry_in.unwrap();
    assert!((99_900..=100_000).contains(&wait), "{wait}");
    place.later(100_001);
    place.ca.told().refuses = Some(("rateLimited", 429, "Sun, 06 Nov 2095 08:49:37 GMT"));
    assert_eq!(
        certificate.obtain().await,
        Err(CertificateProblem::RateLimited)
    );
    assert!(certificate.status().retry_in.unwrap() >= LONGEST - 60);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_wait_in_the_advice_does_no_harm() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, _) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    place.ca.told().window = Some((now(), now()));
    place.ca.told().again = "18446744073709551615";
    place.later(81 * HOUR);
    certificate.obtain().await.unwrap();
    assert_eq!(place.orders(), 2);
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_from_a_wrong_clock_is_ignored() {
    let place = Place::new();
    place.later(365 * DAY);
    assert!(place.open(ADDRESS).obtain().await.is_err());
    place.ahead.store(0, Ordering::Relaxed);
    let certificate = place.open(ADDRESS);
    assert_eq!(certificate.status().retry_in, Some(0));
    let orders = place.orders();
    assert!(certificate.obtain().await.is_err());
    assert_eq!(place.orders(), orders + 1);
    // The next wait is a usual one.
    assert!((1..=6 * HOUR).contains(&certificate.status().retry_in.unwrap()));
}

#[tokio::test]
async fn lets_encrypt_is_asked_over_https_only() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    for authority in [Authority::LetsEncrypt, Authority::LetsEncryptStaging] {
        let http = Http::new(&authority, Arc::default()).unwrap();
        let request = http::Request::get(&url).body(BodyWrapper::default());
        let asked = http.request(request.unwrap());
        let _ = tokio::time::timeout(Duration::from_secs(2), asked).await;
        assert!(listener.accept().is_err(), "{authority:?}");
    }
}

#[tokio::test]
async fn an_authority_that_is_away_costs_no_attempt() {
    let place = Place::new();
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let directory = format!("http://{}/directory", gone.local_addr().unwrap());
    drop(gone);
    let authority = Authority::Other {
        directory,
        roots: Vec::new(),
    };
    let certificate = AddressCertificate::open(ADDRESS, authority, place.dir.path()).unwrap();
    let problem = certificate.obtain().await;
    assert_eq!(problem, Err(CertificateProblem::Unreachable));
    assert!(certificate.status().retry_in.unwrap() <= UNREACHED);
    assert_eq!(certificate.notes.lock().unwrap().failures, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_the_certificate_was_saved_leads_to_no_second_order() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, _) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    relay.stop().await;
    // What was noted before the order.
    let note = certificate.folder.join(format!("{ADDRESS}.json"));
    let before = serde_json::json!({
        "failures": 1, "next_try": now() + HOUR, "problem": "refused"
    });
    std::fs::write(note, before.to_string()).unwrap();
    let certificate = place.open(ADDRESS);
    let (from, until) = {
        let held = certificate.tls.live.held.read().unwrap();
        let held = held.as_ref().unwrap();
        (held.from, held.until)
    };
    for (at, starts, expires) in [
        (from - 1, Some(1), None),
        (from, None, Some(until - from)),
        (until - 1, None, Some(1)),
        (until, None, None),
    ] {
        let status = certificate.status_at(at);
        assert_eq!((status.starts_in, status.expires_in), (starts, expires));
    }
    assert!(certificate.status().expires_in.is_some());
    let requests = place.requests();
    assert!(certificate.obtain().await.is_err());
    assert_eq!(place.requests(), requests, "it waits for the hour");
    place.later(HOUR + 1);
    certificate.obtain().await.unwrap();
    assert_eq!(certificate.status().problem, None);
    assert_eq!(place.orders(), 1);

    // One of another address, with another key or at its end is none.
    let pem = |ip: Ipv4Addr| certificate.folder.join(format!("{ip}.pem"));
    let good = std::fs::read_to_string(pem(ADDRESS)).unwrap();
    let other = Ipv4Addr::new(192, 0, 2, 8);
    std::fs::write(pem(other), &good).unwrap();
    assert_eq!(place.open(other).status().expires_in, None);
    let chain = &good[good.find("-----BEGIN CERTIFICATE").unwrap()..];
    let key = rcgen::KeyPair::generate().unwrap().serialize_pem();
    std::fs::write(pem(ADDRESS), key + chain).unwrap();
    assert_eq!(place.open(ADDRESS).status().expires_in, None);
    std::fs::write(pem(ADDRESS), &good).unwrap();
    assert!(place.open(ADDRESS).status().expires_in.is_some());
    place.later(160 * HOUR);
    assert_eq!(place.open(ADDRESS).status().expires_in, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_authority_uses_its_own_account_and_certificate() {
    let place = Place::new();
    let first = place.open(ADDRESS);
    let (relay, _) = place.relay(&first).await;
    first.obtain().await.unwrap();
    relay.stop().await;
    let requests = place.requests();
    let second = Place {
        ca: Ca::start(),
        ..place
    };
    let certificate = second.open(ADDRESS);
    assert_eq!(certificate.status().expires_in, None);
    let (relay, _) = second.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    assert_eq!(second.orders(), 1);
    assert_eq!(place.ca.told().asked.len(), requests);
    relay.stop().await;
}

#[test]
fn cleanup_only_removes_old_entries_for_other_addresses() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let folder = &certificate.folder;
    for name in [
        "backup.pem",
        "account.json",
        "192.0.2.7.pem",
        "192.0.2.8.json",
        "192.0.2.8.bak",
    ] {
        std::fs::write(folder.join(name), []).unwrap();
    }
    certificate.forget_others(now() + 2 * LONGEST + 60);
    assert!(!folder.join("192.0.2.8.json").exists());
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_user_can_read_the_files() {
    let place = Place::new();
    let certificate = place.open(ADDRESS);
    let (relay, _) = place.relay(&certificate).await;
    certificate.obtain().await.unwrap();
    let folder = certificate.folder.clone();
    assert!(owner_only::is_private(&folder).unwrap());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        assert!(owner_only::is_private(&path).unwrap(), "{path:?}");
        names.push(path.file_name().unwrap().to_str().unwrap().to_owned());
    }
    names.sort();
    assert_eq!(names, ["192.0.2.7.json", "192.0.2.7.pem", "account.json"]);
    relay.stop().await;
}

/// The same against Pebble, the test server of Let's Encrypt, which checks
/// signatures and proofs on its own. Start it on this computer with `tlsPort`
/// 5001 and name its directory and the file of its root:
/// `PEBBLE_DIRECTORY=https://localhost:14000/dir PEBBLE_ROOT=FILE`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Pebble server on this computer"]
async fn pebble_gives_and_renews_a_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::env::var("PEBBLE_ROOT").unwrap();
    let authority = Authority::Other {
        directory: std::env::var("PEBBLE_DIRECTORY").unwrap(),
        roots: vec![CertificateDer::from_pem_file(root).unwrap()],
    };
    let ahead = Arc::new(AtomicU64::new(0));
    let clock: Clock = {
        let ahead = ahead.clone();
        Arc::new(move || now() + ahead.load(Ordering::Relaxed))
    };
    let here = Ipv4Addr::LOCALHOST;
    let certificate = AddressCertificate::with_clock(here, authority, dir.path(), clock).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:5001")
        .await
        .unwrap();
    let url = "https://127.0.0.1/".parse().unwrap();
    let config = Config::new(url, certificate.tls(), Access::Open, Limits::default());
    let relay = config.start(listener).unwrap();
    certificate.obtain().await.unwrap();
    let show =
        || tokio::task::spawn_blocking(move || look(([127, 0, 0, 1], 5001).into(), here, None));
    let first = show().await.unwrap().unwrap();
    // Close to its end, so that the renewal is due whatever Pebble advises.
    ahead.store(5 * DAY + 12 * HOUR, Ordering::Relaxed);
    certificate.obtain().await.unwrap();
    assert_ne!(show().await.unwrap().unwrap(), first);
    relay.stop().await;
}
