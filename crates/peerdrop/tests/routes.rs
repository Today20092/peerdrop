//! Each peer keeps to its route policy from before its endpoint exists (v2 §5).
//! `scripts/route-capture.sh` checks the same from outside, on the wire.

#![allow(clippy::unwrap_used)]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Receiver, SOON, noise, partials, profile, routed, until};
use iroh::endpoint::{RelayMode, presets};
use iroh::{Endpoint, RelayMap, RelayUrl};
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::v2::{PathKind, RoutePolicy};
use peerdrop::{Answer, Error, FolderOptions, Node, SendOptions};
use serde_json::Value;

const POLICIES: [RoutePolicy; 4] = [
    RoutePolicy::Auto,
    RoutePolicy::DirectOnly,
    RoutePolicy::LocalOnly,
    RoutePolicy::PrivateOnly,
];

async fn node(policy: RoutePolicy) -> Node {
    routed(None, policy).await
}

fn memory() -> Arc<State> {
    Arc::new(State::new(Memory::default()))
}

async fn receiver(policy: RoutePolicy) -> Receiver {
    Receiver::routed(policy, true, FolderOptions::default()).await
}

fn fixture() -> Value {
    let at = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/routes-v2.json"
    );
    serde_json::from_slice(&std::fs::read(at).unwrap()).unwrap()
}

#[tokio::test]
async fn all_sixteen_pairs_keep_to_what_both_allow() {
    let fixture = fixture();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
    for one in POLICIES {
        for other in POLICIES {
            let receiver = receiver(one).await;
            let link = receiver.link(Mode::Push, None).await;
            let sender = node(other).await;
            let connect = async || sender.connect_v2(&link, SOON, Some(&profile())).await;
            let session = connect().await.unwrap();
            let negotiated = session.negotiated();
            assert_eq!(negotiated.theirs().route_policy, one);
            assert_eq!(negotiated.ours().route_policy, other);
            let name = |policy: RoutePolicy| serde_json::to_value(policy).unwrap();
            let pairs = fixture["pairs"].as_array().unwrap();
            let pair = pairs
                .iter()
                .find(|p| p["one"] == name(one) && p["other"] == name(other));
            let want = pair.unwrap();
            let routes = negotiated.routes();
            let paths = [
                (PathKind::LanDirect, "lan_direct"),
                (PathKind::OtherDirect, "other_direct"),
                (PathKind::PrivateRelay, "private_relay"),
                (PathKind::PublicRelay, "public_relay"),
            ];
            for (path, key) in paths {
                assert_eq!(routes.control_on(path), want["control_on"][key], "{key}");
                assert_eq!(routes.payload_on(path), want["payload_on"][key], "{key}");
            }
            let items = peerdrop::v2::from_paths(&[dir.path().join("a.txt")]);
            let state = memory();
            let kept = sender.keep_warm(session, &state).unwrap();
            let sent = kept.send(items.unwrap().items, None, SendOptions::default());
            let sent = sent.await.unwrap();
            assert!(sent.error.is_none() && sent.declined.is_none(), "{sent:?}");
            assert_eq!(receiver.files(), [("a.txt".into(), b"hello".to_vec())]);

            // The next transfer reuses the session only on a path that both allow.
            let peer = receiver.node.endpoint().id();
            for (path, key) in paths {
                if sender.warm(&state, &link.peer).await.is_none() {
                    let session = connect().await.unwrap();
                    sender.keep_warm(session, &state).unwrap();
                }
                peerdrop::v2::see_paths_as(peer, Some(path));
                let warm = sender.warm(&state, &link.peer).await;
                peerdrop::v2::see_paths_as(peer, None);
                let both = want["control_on"][key] == true && want["payload_on"][key] == true;
                assert_eq!(warm.is_some(), both, "{one:?} {other:?} {key}");
            }
            assert_eq!(receiver.host.offers.lock().unwrap().len(), 1);
        }
    }
}

/// A server that counts who calls it, and answers nobody.
async fn trap() -> (RelayUrl, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            count.fetch_add(1, Ordering::Relaxed);
        }
    });
    (url.parse().unwrap(), calls)
}

#[tokio::test]
async fn a_peer_without_relays_calls_none_that_a_link_names() {
    let (relay, calls) = trap().await;
    // The trap works: a peer that may use this relay calls it.
    let map = RelayMap::from_iter([relay.clone()]);
    let open = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Custom(map));
    let open = open.bind().await.unwrap();
    until("the trap was called", || calls.load(Ordering::Relaxed) > 0).await;
    open.close().await;

    let (relay, calls) = trap().await;
    for policy in &POLICIES[1..] {
        let receiver = receiver(RoutePolicy::Auto).await;
        let mut link = receiver.link(Mode::Push, None).await;
        link.relays = vec![relay.to_string()];
        let sender = node(*policy).await;
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        // Nor later, when iroh looks for better paths.
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(session);
        // Another node, as this one remembers where the receiver was.
        link.addrs.clear();
        let sender = node(*policy).await;
        let failed = sender.connect_v2(&link, Duration::from_secs(1), None).await;
        assert!(failed.is_err());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn local_only_is_on_the_local_network_and_nowhere_else() {
    let node = node(RoutePolicy::LocalOnly).await;
    let bound = node.endpoint().bound_sockets();
    // Each system names its loopback interface in its own way; every one has it.
    let loopback = std::net::IpAddr::from([127, 0, 0, 1]);
    assert!(bound.iter().any(|at| at.ip() == loopback), "{bound:?}");
    for at in bound {
        let private = match at.ip() {
            std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
            std::net::IpAddr::V6(ip) => {
                let tailscale = ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0];
                (ip.is_unique_local() || ip.is_loopback()) && !tailscale
            }
        };
        assert!(private, "{at}");
    }
    let mut link = Link::new(node.id(), Mode::Push);
    link.relays = vec!["https://relay.example/".into()];
    link.addrs = ["192.0.2.7:1", "100.64.0.1:1", "[fd7a:115c:a1e0::1]:1"]
        .map(|addr| addr.parse::<SocketAddr>().unwrap())
        .to_vec();
    let start = Instant::now();
    let failed = node.connect_v2(&link, SOON, None).await.err().unwrap();
    assert!(matches!(failed, Error::NoRoute(_)), "{failed}");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "before any dialling"
    );
}

/// §5.1: a `local_only` receiver ignores a call from outside its local
/// networks, without an answer. Loopback stands in for the network it left: it
/// stays bound there, but is no longer on it.
#[tokio::test]
async fn local_only_ignores_a_call_from_outside_and_answers_nothing() {
    // Simulating a network change affects the entire process. Isolate it even
    // when cargo test runs the other route tests in parallel.
    if std::env::var_os("PEERDROP_NETWORK_CHANGE_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "local_only_ignores_a_call_from_outside_and_answers_nothing",
            ])
            .env("PEERDROP_NETWORK_CHANGE_CHILD", "1")
            .env("PEERDROP_TEST_NETWORKS", dir.path().join("networks"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let networks = std::env::var_os("PEERDROP_TEST_NETWORKS").unwrap();
    std::fs::File::create_new(&networks).unwrap();
    std::fs::write(&networks, "127.0.0.1/8").unwrap();
    let receiver = receiver(RoutePolicy::LocalOnly).await;
    let link = receiver.link(Mode::Push, None).await;
    let calls = async |within| {
        node(RoutePolicy::Auto)
            .await
            .connect_v2(&link, within, None)
            .await
    };

    std::fs::write(&networks, "::1/128").unwrap();
    let start = Instant::now();
    let failed = calls(Duration::from_secs(3)).await.err().unwrap();
    // A refusal, or a closed connection, would end it before the time is up.
    assert!(matches!(failed, Error::Timeout), "{failed}");
    assert!(start.elapsed() >= Duration::from_secs(3));

    // The same call from the network that it is on gets through.
    std::fs::write(&networks, "127.0.0.1/8").unwrap();
    assert!(calls(SOON).await.is_ok());

    // No warm session outlives the networks that it was opened on, whatever the
    // policy, and also if nobody asks for it.
    let state = memory();
    for policy in POLICIES {
        for asked in [true, false] {
            std::fs::write(&networks, "127.0.0.1/8").unwrap();
            let sender = node(policy).await;
            let session = sender.connect_v2(&link, SOON, None).await.unwrap();
            sender.keep_warm(session, &state).unwrap();
            let open = sender.warm(&state, &link.peer).await.unwrap();
            let sessions = &receiver.host.sessions;
            until("the session", || !sessions.lock().unwrap().is_empty()).await;
            let there = sessions.lock().unwrap().pop().unwrap();
            drop(open);
            std::fs::write(&networks, "127.0.0.1/8\n10.0.0.1/8").unwrap();
            if asked {
                assert!(sender.warm(&state, &link.peer).await.is_none());
            }
            tokio::time::timeout(SOON, there.closed()).await.unwrap();
            std::fs::write(&networks, "127.0.0.1/8").unwrap();
            assert!(sender.warm(&state, &link.peer).await.is_none());
            sender.close().await;
        }
    }
}

/// §5.1: a `local_only` receiver closes a connection that has a path outside,
/// at once, and does not wait the 10 s of §5.2 to decline it.
#[tokio::test]
async fn local_only_closes_a_connection_with_a_path_outside_at_once() {
    let receiver = receiver(RoutePolicy::LocalOnly).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(RoutePolicy::Auto).await;
    let id = sender.endpoint().id();
    peerdrop::v2::see_paths_as(id, Some(PathKind::OtherDirect));
    let start = Instant::now();
    let failed = sender.connect_v2(&link, SOON, None).await.err().unwrap();
    assert!(!matches!(failed, Error::Declined(_)), "{failed}");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );

    peerdrop::v2::see_paths_as(id, None);
    assert!(sender.connect_v2(&link, SOON, None).await.is_ok());
}

#[tokio::test]
async fn direct_only_reports_missing_direct_hints() {
    let sender = node(RoutePolicy::DirectOnly).await;
    let link = Link::new(common::node(None).await.id(), Mode::Push);
    let failed = sender.connect_v2(&link, Duration::from_secs(1), None).await;
    let failed = failed.err().unwrap();
    assert!(matches!(failed, Error::NoRoute(_)), "{failed}");
    assert!(failed.to_string().contains("no direct address"), "{failed}");
}

#[tokio::test]
async fn direct_only_can_use_a_later_hint_when_the_first_is_silent() {
    let receiver = receiver(RoutePolicy::Auto).await;
    let mut link = receiver.link(Mode::Push, None).await;
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    link.addrs.insert(0, silent.local_addr().unwrap());
    let mut link = peerdrop::v2::link::parse(&peerdrop::v2::link::expose(&link)).unwrap();
    // It would answer at once, but `direct_only` may not call it.
    let (relay, calls) = trap().await;
    link.relays = vec![relay.to_string()];
    let (sender, state) = (node(RoutePolicy::DirectOnly).await, memory());
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let warm = sender.keep_warm(session, &state).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("one");
    std::fs::write(&file, b"saved once").unwrap();
    let items = peerdrop::v2::from_paths(&[file]).unwrap().items;
    let report = warm
        .send(items, None, SendOptions::default())
        .await
        .unwrap();
    assert!(report.arrived());
    // A relay still permits a receipt check under direct_only, but no file bytes.
    let peer = warm.negotiated().peer();
    peerdrop::v2::see_paths_as(peer, Some(PathKind::PublicRelay));
    let receipt = warm.check(&report.delivery_id).await;
    peerdrop::v2::see_paths_as(peer, None);
    assert!(matches!(receipt, Ok(Answer::Ended(_))), "{receipt:?}");
    assert_eq!(receiver.host.offers.lock().unwrap().len(), 1);
    assert_eq!(receiver.host.sessions.lock().unwrap().len(), 1);

    // A fresh listener is the same peer, but the old session cannot answer for it.
    let receiver = receiver.restart().await;
    tokio::time::timeout(SOON, warm.closed()).await.unwrap();
    assert!(warm.check(&report.delivery_id).await.is_err());
    assert!(sender.warm(&state, &link.peer).await.is_none(), "stale");
    let mut updated = receiver.link(Mode::Push, None).await;
    updated.addrs.insert(0, silent.local_addr().unwrap());
    updated.relays.clone_from(&link.relays);
    assert_eq!(updated.peer, link.peer);
    let mut fresh = sender.connect_v2(&updated, SOON, None).await.unwrap();
    assert_eq!(
        fresh.negotiated().ours().route_policy,
        RoutePolicy::DirectOnly
    );
    let Answer::Ended(results) = fresh.check(&report.delivery_id).await.unwrap() else {
        panic!("missing receipt on the new connection");
    };
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, peerdrop::wire::Status::Saved);
    assert!(receiver.host.offers.lock().unwrap().is_empty());
    assert_eq!(receiver.files(), [("one".into(), b"saved once".to_vec())]);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    sender.close().await;
    receiver.node.close().await;
}

#[tokio::test]
async fn a_warm_session_rechecks_both_peers_control_policy_before_reuse() {
    let receiver = receiver(RoutePolicy::LocalOnly).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(RoutePolicy::Auto).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let warm = session.keep_outbound().unwrap();
    let peer = warm.negotiated().peer();
    assert_eq!(peer, receiver.node.endpoint().id());
    assert!(matches!(warm.check("d").await, Ok(Answer::Unknown)));
    assert!(matches!(warm.check("e").await, Ok(Answer::Unknown)));
    assert_eq!(receiver.host.sessions.lock().unwrap().len(), 1);

    // Only the wider side sees the move. The receiver still sees a LAN path.
    peerdrop::v2::see_paths_as(peer, Some(PathKind::OtherDirect));
    let result = warm.check("f").await;
    assert!(matches!(result, Err(Error::NoRoute(_))), "{result:?}");
    tokio::time::timeout(SOON, warm.closed()).await.unwrap();
    let later = warm.check("g").await;
    assert!(matches!(later, Err(Error::NoRoute(_))), "{later:?}");
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("one");
    std::fs::write(&file, b"never offered").unwrap();
    let items = peerdrop::v2::from_paths(&[file]).unwrap().items;
    let send = warm.send(items, None, SendOptions::default()).await.err();
    peerdrop::v2::see_paths_as(peer, None);
    assert!(matches!(send, Some(Error::NoRoute(_))), "{send:?}");
    assert!(receiver.host.offers.lock().unwrap().is_empty());
}

/// One operation sees the move and closes the session. One that already waited
/// ends for the same reason.
#[tokio::test]
async fn a_waiting_offer_ends_for_the_route_that_another_operation_lost() {
    let receiver = receiver(RoutePolicy::LocalOnly).await;
    receiver.host.answer.send_replace(None);
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(RoutePolicy::Auto).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let warm = session.keep_outbound().unwrap();
    let peer = warm.negotiated().peer();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("one");
    std::fs::write(&file, b"never accepted").unwrap();
    let items = peerdrop::v2::from_paths(&[file]).unwrap().items;
    let offers = || !receiver.host.offers.lock().unwrap().is_empty();
    let (sent, checked) = tokio::join!(warm.send(items, None, SendOptions::default()), async {
        until("the offer is there", offers).await;
        peerdrop::v2::see_paths_as(peer, Some(PathKind::OtherDirect));
        warm.check("d").await
    });
    peerdrop::v2::see_paths_as(peer, None);
    assert!(matches!(checked, Err(Error::NoRoute(_))), "{checked:?}");
    let error = sent.unwrap().error;
    assert!(matches!(error, Some(Error::NoRoute(_))), "{error:?}");
}

#[tokio::test]
async fn direct_only_says_why_it_found_no_way() {
    let node = node(RoutePolicy::DirectOnly).await;
    let mut link = Link::new(common::node(None).await.id(), Mode::Push);
    link.addrs = vec!["192.0.2.7:1".parse().unwrap()];
    let failed = node.connect_v2(&link, Duration::from_secs(1), None).await;
    let failed = failed.err().unwrap().to_string();
    assert!(failed.contains("`direct_only` uses no relay"), "{failed}");
}

#[tokio::test]
async fn a_lost_connection_leaves_the_unfinished_file() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big");
    std::fs::write(&big, noise(64 << 20)).unwrap();
    let mut receiver = receiver(RoutePolicy::LocalOnly).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(RoutePolicy::DirectOnly).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let items = peerdrop::v2::from_paths(&[big]).unwrap().items;
    let sending = tokio::spawn(session.send(items, None, SendOptions::default()));
    let inbox = receiver.host.inbox.clone();
    let size = || {
        let parts = partials(&inbox).into_iter().map(std::fs::metadata);
        parts.flatten().map(|m| m.len()).sum::<u64>()
    };
    until("some of it arrived", || size() > 0).await;
    sender.close().await;
    assert!(sending.await.unwrap().unwrap().error.is_some());
    receiver.report().await;
    assert!(size() > 0, "the unfinished file stays");
    assert!(receiver.files().is_empty());
}
