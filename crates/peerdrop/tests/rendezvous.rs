//! Two devices that no direct path joins meet by a code (v2 §11.12), and the
//! file goes over the relay that the hint names.

#![cfg(debug_assertions)]
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Receiver, SOON, until};
use iroh::SecretKey;
use peerdrop::link::Mode;
use peerdrop::relay_server::{Access, Config, Limits, Relay, Tls};
use peerdrop::state::{Memory, State};
use peerdrop::v2::relays::{Body, Entry, ROLE_RELAY, ROLE_RENDEZVOUS};
use peerdrop::v2::{self, rendezvous::Volunteers};
use peerdrop::{Node, NodeOptions, Private, SendOptions};
use tokio::net::TcpListener;

async fn relay(tls: Tls, rendezvous: bool) -> (Relay, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("https://localhost:{port}/");
    let mut config = Config::new(url.parse().unwrap(), tls, Access::Open, Limits::default());
    config.rendezvous = rendezvous;
    (config.start(listener).unwrap(), url)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_over_the_relay_of_the_hint() {
    let dir = tempfile::tempdir().unwrap();
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    // SAFETY: this is the only test of this program, and nothing started yet.
    unsafe {
        std::env::set_var("PEERDROP_TEST_LOOPBACK", "relays");
        std::env::set_var("PEERDROP_TEST_RENDEZVOUS_AT_ONCE", "1");
        std::env::set_var("PEERDROP_TEST_VOLUNTEERS", &cert);
    }
    let tls = || Tls::files(&cert, &key).unwrap();
    // One operator for both jobs, and the caller is at home on another relay.
    let (theirs, there) = relay(tls(), true).await;
    let (_own, here) = relay(tls(), false).await;
    let options = |url: &String| NodeOptions {
        internet: true,
        meeting: true,
        volunteers: vec![url.clone()],
        private: Private {
            authorities: made.cert.pem().into_bytes(),
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let secret = SecretKey::generate();
    let body = Body {
        key: secret.public().to_string(),
        url: there.clone(),
        signed: now.as_secs() - 60,
        expires: now.as_secs() + 7200,
        limits: None,
    };
    let entry = Entry::sign_with_roles(&secret, &body, &[ROLE_RELAY, ROLE_RENDEZVOUS]);
    let volunteers = Volunteers::new(&[entry]);

    let mut receiver = Receiver::for_a_meeting(options(&there)).await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    let state = &receiver.host.state;
    let minute = Duration::from_secs(60);
    let shown = receiver.node.show_code(state, &volunteers, minute);
    let shown = shown.await.unwrap();

    let caller = Node::start(options(&here)).await.unwrap();
    let link = caller.find_code(shown.code(), &volunteers).await.unwrap();
    assert_eq!(link.relays, std::slice::from_ref(&there));
    assert!(link.addrs.is_empty());
    let mine = State::new(Memory::default());
    let session = caller.connect_by_code(&link, 2 * SOON, &mine, shown.code());
    let session = session.await.unwrap();
    let content = common::noise(3 << 20);
    let file = dir.path().join("f.bin");
    std::fs::write(&file, &content).unwrap();
    let items = v2::from_paths(&[file]).unwrap().items;
    let report = session.send(items, None, SendOptions::default()).await;
    assert!(report.unwrap().arrived());
    assert!(receiver.report().await.arrived());
    assert_eq!(theirs.devices(), 2);
    // The relay of the hint did not become one of the caller's own.
    assert_eq!(caller.link(Mode::Push, None).await.relays, [here]);
    shown.close().await;
    caller.close().await;
    until("the caller left", || theirs.devices() == 1).await;
}
