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

#[tokio::test]
async fn only_allowed_devices_can_relay_and_revocation_cuts_off_duplicates() {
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
    let a = SecretKey::generate();
    let b = SecretKey::generate();
    let allowed = Arc::new(RwLock::new(HashSet::from([a.public(), b.public()])));
    let ids = allowed.clone();
    let access = Access::Check(Arc::new(move |id| ids.read().unwrap().contains(&id)));
    let relay = Config::new(url.clone(), tls, access, Limits::default())
        .start(listener)
        .unwrap();
    let trust = CaTlsConfig::embedded()
        .with_extra_roots([made.cert.der().clone()])
        .client_config(default_provider())
        .unwrap();
    let dns = DnsResolver::builder().disable_fallback().build();
    let client =
        |key| ClientBuilder::new(url.clone(), key, dns.clone()).tls_client_config(trust.clone());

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
    allowed.write().unwrap().remove(&a.public());
    assert!(relay.disconnect(a.public()));
    tokio::join!(closed(sender), closed(duplicate));
    denied(client(a)).await;

    // Even if a disconnect missed registration, the policy alone ends access.
    allowed.write().unwrap().clear();
    closed(receiver).await;
    denied(client(b)).await;
    relay.stop().await;
    assert!(TcpStream::connect(addr).await.is_err());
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
