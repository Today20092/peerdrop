//! A private relay consumer using only the public SDK and real iroh clients.
#![allow(clippy::unwrap_used)]

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock, Weak};
use std::time::Duration;

use iroh::{SecretKey, dns::DnsResolver};
use iroh_relay::client::{Client, ClientBuilder, ConnectError};
use iroh_relay::protos::handshake;
use iroh_relay::protos::relay::{ClientToRelayMsg, Datagrams, RelayToClientMsg};
use iroh_relay::tls::{CaTlsConfig, default_provider};
use n0_future::{SinkExt, StreamExt};
use peerdrop::relay_server::{Access, Config, Limits, Relay, RelayUrl, Tls};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(5);

async fn wait_for_devices(relay: &Relay, count: u64) {
    timeout(SOON, async {
        while relay.devices() != count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("registered connections changed");
}

async fn closed(mut client: Client) {
    timeout(SOON, async {
        while let Some(Ok(_)) = client.next().await {}
    })
    .await
    .expect("relay connection ended");
}

async fn denied(client: ClientBuilder) {
    let result = timeout(SOON, client.connect()).await.unwrap();
    assert!(matches!(result, Err(ConnectError::Handshake {
        source: handshake::Error::ServerDeniedAuth { reason, .. }, ..
    }) if reason == "not authorized"));
}

async fn tls_relay(
    access: Access,
    limits: Limits,
) -> (
    Relay,
    std::net::SocketAddr,
    impl Fn(SecretKey) -> ClientBuilder,
) {
    let dir = tempfile::tempdir().unwrap();
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let cert = dir.path().join("cert.pem");
    let key = dir.path().join("key.pem");
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let tls = Tls::files(&cert, &key).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url: RelayUrl = format!("https://{addr}/").parse().unwrap();
    let relay = Config::new(url.clone(), tls, access, limits)
        .start(listener)
        .unwrap();
    let trust = CaTlsConfig::embedded()
        .with_extra_roots([made.cert.der().clone()])
        .client_config(default_provider())
        .unwrap();
    let dns = DnsResolver::builder().disable_fallback().build();
    let client = move |key| {
        ClientBuilder::new(url.clone(), key, dns.clone()).tls_client_config(trust.clone())
    };
    (relay, addr, client)
}

#[tokio::test]
async fn a_small_device_rate_does_not_delay_tls_admission() {
    let mut limits = Limits::default();
    limits.device_rate = Some(10);
    let (relay, _, client) = tls_relay(Access::Open, limits).await;
    let key = SecretKey::generate();
    for _ in 0..2 {
        let connection = timeout(SOON, client(key.clone()).connect())
            .await
            .expect("admission cannot wait for the TLS bytes")
            .unwrap();
        wait_for_devices(&relay, 1).await;
        drop(connection);
        wait_for_devices(&relay, 0).await;
    }
    relay.stop().await;
}

#[tokio::test]
async fn only_allowed_devices_can_relay_and_revocation_cuts_off_duplicates() {
    let a = SecretKey::generate();
    let b = SecretKey::generate();
    let allowed = Arc::new(RwLock::new(HashSet::from([a.public(), b.public()])));
    let ids = allowed.clone();
    let access = Access::Check(Arc::new(move |id| ids.read().unwrap().contains(&id)));
    let (relay, addr, client) = tls_relay(access, Limits::default()).await;

    let mut sender = client(a.clone()).connect().await.unwrap();
    let mut receiver = client(b.clone()).connect().await.unwrap();
    n0_future::join_all((0..32).map(|_| denied(client(SecretKey::generate())))).await;
    assert_eq!(relay.devices(), 2);
    let packet = Datagrams::from("test");
    sender
        .send(ClientToRelayMsg::Datagrams {
            dst_endpoint_id: b.public(),
            datagrams: packet.clone(),
        })
        .await
        .unwrap();
    let received = timeout(SOON, receiver.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(received, RelayToClientMsg::Datagrams { remote_endpoint_id, datagrams }
        if remote_endpoint_id == a.public() && datagrams == packet)
    );

    let duplicate = client(a.clone()).connect().await.unwrap();
    wait_for_devices(&relay, 3).await;
    drop(sender);
    wait_for_devices(&relay, 2).await;
    let sender = client(a.clone()).connect().await.unwrap();
    wait_for_devices(&relay, 3).await;
    allowed.write().unwrap().remove(&a.public());
    assert!(relay.disconnect(a.public()));
    tokio::join!(closed(sender), closed(duplicate));
    wait_for_devices(&relay, 1).await;
    denied(client(a)).await;

    // Even if a disconnect missed registration, the policy alone ends access.
    allowed.write().unwrap().clear();
    closed(receiver).await;
    wait_for_devices(&relay, 0).await;
    denied(client(b)).await;
    relay.stop().await;
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn two_connections_of_one_device_share_its_rate() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url: RelayUrl = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let mut limits = Limits::default();
    limits.device_rate = Some(64 * 1024);
    limits.total_rate = None;
    let relay = Config::new(url.clone(), Tls::None, Access::Open, limits)
        .start(listener)
        .unwrap();
    let dns = DnsResolver::builder().disable_fallback().build();
    let tls = CaTlsConfig::embedded()
        .client_config(default_provider())
        .unwrap();
    let client =
        |key| ClientBuilder::new(url.clone(), key, dns.clone()).tls_client_config(tls.clone());
    let device = SecretKey::generate();
    let to = SecretKey::generate();
    let mut receiver = client(to.clone()).connect().await.unwrap();
    let mut first = client(device.clone()).connect().await.unwrap();
    let mut second = client(device).connect().await.unwrap();
    wait_for_devices(&relay, 3).await;
    let send = async |client: &mut Client| {
        for _ in 0..24 {
            client
                .send(ClientToRelayMsg::Datagrams {
                    dst_endpoint_id: to.public(),
                    datagrams: Datagrams::from([7; 4096]),
                })
                .await
                .unwrap();
        }
    };
    let receive = async {
        for _ in 0..48 {
            let packet = receiver.next().await.unwrap().unwrap();
            assert!(matches!(packet, RelayToClientMsg::Datagrams { .. }));
        }
    };
    let start = std::time::Instant::now();
    timeout(Duration::from_secs(12), async {
        tokio::join!(send(&mut first), send(&mut second), receive);
    })
    .await
    .unwrap();
    // 192 KiB at 64 KiB/s takes three seconds, less one short burst.
    assert!(
        start.elapsed() >= Duration::from_millis(2700),
        "{:?}",
        start.elapsed()
    );
    relay.stop().await;
}

#[tokio::test]
async fn removal_during_admission_is_rechecked_after_registration() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url: RelayUrl = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let handle = Arc::new(OnceLock::<Weak<Relay>>::new());
    let running = handle.clone();
    let key = SecretKey::generate();
    let allowed = RwLock::new(Some(key.public()));
    let access = Access::Check(Arc::new(move |id| {
        let was_allowed = allowed.write().unwrap().take() == Some(id);
        if was_allowed {
            // The decision is already stale before iroh registers the client.
            assert!(!running.get().unwrap().upgrade().unwrap().disconnect(id));
        }
        was_allowed
    }));
    let relay = Arc::new(
        Config::new(url.clone(), Tls::None, access, Limits::default())
            .start(listener)
            .unwrap(),
    );
    handle.set(Arc::downgrade(&relay)).unwrap();
    let dns = DnsResolver::builder().disable_fallback().build();
    let client = ClientBuilder::new(url, key, dns).tls_client_config(
        CaTlsConfig::embedded()
            .client_config(default_provider())
            .unwrap(),
    );
    closed(client.connect().await.unwrap()).await;
    denied(client).await;
    relay.stop().await;
}

async fn eof(stream: &mut TcpStream) {
    let read = timeout(SOON, stream.read(&mut [0])).await.unwrap();
    assert!(matches!(read, Ok(0) | Err(_)));
}

#[tokio::test]
async fn pending_connections_take_places_and_stop_closes_them() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/").parse().unwrap();
    let mut limits = Limits::default();
    limits.connections = 1;
    let relay = Config::new(url, Tls::None, Access::Open, limits)
        .start(listener)
        .unwrap();
    let mut first = TcpStream::connect(addr).await.unwrap();
    first
        .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut status = [0; 12];
    timeout(SOON, first.read_exact(&mut status))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&status, b"HTTP/1.1 200");
    let mut extra = TcpStream::connect(addr).await.unwrap();
    eof(&mut extra).await;
    assert_eq!(relay.connections(), 1);
    relay.stop().await;
    let _ = timeout(SOON, first.read_to_end(&mut Vec::new()))
        .await
        .unwrap();
    assert_eq!(relay.connections(), 0);
}

#[tokio::test]
async fn the_cap_also_counts_unadmitted_traffic() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/").parse().unwrap();
    let mut limits = Limits::default();
    limits.cap = Some(4);
    let relay = Config::new(url, Tls::None, Access::Open, limits)
        .start(listener)
        .unwrap();
    let mut first = TcpStream::connect(addr).await.unwrap();
    first.write_all(b"GET ").await.unwrap();
    eof(&mut first).await;
    assert_eq!(relay.usage().state().2, Some(0));
    eof(&mut TcpStream::connect(addr).await.unwrap()).await;
    relay.stop().await;
}

/// The status and the body of one request, over plain HTTP.
async fn http(at: std::net::SocketAddr, method: &str, headers: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(at).await.unwrap();
    let request = format!(
        "{method} /.well-known/peerdrop/rendezvous HTTP/1.0\r\n{headers}content-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    timeout(SOON, stream.read_to_string(&mut answer))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(!head.to_lowercase().contains("access-control-"), "{head}");
    (head[9..12].parse().unwrap(), body.to_owned())
}

#[tokio::test]
async fn a_group_directory_requires_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = "https://meet.example/".parse().unwrap();
    let mut config = Config::new(url, Tls::None, Access::Open, Limits::default());
    config.serve_group(&"04".repeat(32)).unwrap();
    let error = config.start(listener).err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn only_a_relay_that_was_told_to_holds_hints() {
    let lookup = format!(
        r#"{{"type":"x-rendezvous_lookup","locator":"417-829-361","caller":"{}"}}"#,
        "02".repeat(32)
    );
    let register = format!(
        r#"{{"type":"x-rendezvous_register","locator":"417-829-361","hint":"peerdrop://v2/","owner":"{}","seconds":600}}"#,
        "01".repeat(32)
    );
    let refused = |why| format!(r#"{{"type":"x-rendezvous_refused","reason":"{why}"}}"#);
    for on in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let url = format!("http://{at}/").parse().unwrap();
        let mut config = Config::new(url, Tls::None, Access::Open, Limits::default());
        assert!(!config.rendezvous);
        config.rendezvous = on;
        let relay = config.start(listener).unwrap();
        assert_eq!(relay.hints(), on.then_some(0));
        for (method, body, wanted) in [
            ("POST", lookup.clone(), (200, refused("unknown"))),
            // It has just started, and may have forgotten this locator.
            ("POST", register.clone(), (200, refused("busy"))),
            ("POST", "{}".into(), (400, String::new())),
            ("POST", " ".repeat(1025), (413, String::new())),
            ("GET", String::new(), (404, String::new())),
        ] {
            let wanted = if on { wanted } else { (404, String::new()) };
            let json = "content-type: application/json\r\n";
            assert_eq!(http(at, method, json, &body).await, wanted, "{on} {method}");
        }
        relay.stop().await;
    }
}

/// A website could ask with the addresses of its visitors.
#[tokio::test]
async fn a_web_page_gets_no_hint_and_uses_up_no_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let url = format!("http://{at}/").parse().unwrap();
    let mut config = Config::new(url, Tls::None, Access::Open, Limits::default());
    config.rendezvous = true;
    let relay = config.start(listener).unwrap();
    let lookup = format!(
        r#"{{"type":"x-rendezvous_lookup","locator":"417-829-361","caller":"{}"}}"#,
        "02".repeat(32)
    );
    let json = "content-type: application/json\r\n";
    for (method, headers, wanted) in [
        ("POST", format!("{json}origin: https://a.example\r\n"), 403),
        ("POST", format!("{json}origin: null\r\n"), 403),
        ("POST", String::new(), 415),
        ("POST", "content-type: text/plain\r\n".into(), 415),
        (
            "POST",
            "content-type: application/json; charset=utf-8\r\n".into(),
            415,
        ),
        ("POST", format!("{json}content-type: text/plain\r\n"), 415),
        ("OPTIONS", "origin: https://a.example\r\n".into(), 404),
    ] {
        // More than the 120 requests that it answers in a minute, all together.
        for _ in 0..20 {
            assert_eq!(
                http(at, method, &headers, &lookup).await.0,
                wanted,
                "{headers}"
            );
        }
    }
    let (status, body) = http(at, "POST", json, &lookup).await;
    assert!(status == 200 && body.contains("unknown"), "{body}");
    relay.stop().await;
}
