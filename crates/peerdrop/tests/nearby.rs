//! Peers on one network: who is there, how they are reached without multicast
//! or the internet, and what strangers there can't use up (v2 §9.1, §10).
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Receiver, SOON, node, noise, profile, send, until};
use n0_future::task::AbortOnDropHandle;
use peerdrop::link::{Link, Mode};
use peerdrop::token::Grant;
use peerdrop::wire::DeclineReason;
use peerdrop::{Node, SendOptions, SendReport, v2};
use tokio::net::UdpSocket;

async fn send_v2(node: &Node, link: &Link, paths: &[&Path], delivery: &str) -> SendReport {
    let paths: Vec<_> = paths.iter().map(|p| p.to_path_buf()).collect();
    let items = v2::from_paths(&paths).unwrap().items;
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        ..SendOptions::default()
    };
    let session = node.connect_v2(link, SOON, Some(&profile())).await.unwrap();
    session.send(items, None, options).await.unwrap()
}

#[tokio::test]
async fn a_peer_that_shows_itself_says_who_it_is() {
    for open in [true, false] {
        let receiver = Receiver::start(open).await;
        let link = receiver.link(Mode::Push, None).await;
        let probed = node(None).await.probe_v2(&link, SOON).await.unwrap();
        let name = probed.map(|probed| probed.profile.device_name);
        assert_eq!(name.as_deref(), open.then_some("receiver"));
    }
}

/// As on a hotspot: there is no lookup, no relay, and nobody runs mDNS.
#[tokio::test]
async fn an_address_in_a_link_is_enough() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let text = v2::link::expose(&link);
    assert!(text.contains("&a=") && !text.contains("&r="), "{text}");
    let link = v2::link::parse(&text).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    std::fs::write(&a, "x").unwrap();
    assert!(
        send_v2(&node(None).await, &link, &[&a], "d")
            .await
            .arrived()
    );
    assert_eq!(receiver.names(), ["a"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_open_only_so_many_questions() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::write(&a, "x").unwrap();
    std::fs::write(&b, "y").unwrap();
    // One peer is known: it brought a part of this delivery before.
    let known = node(None).await;
    *receiver.host.takes.lock().unwrap() = Some(vec!["a".into()]);
    send_v2(&known, &link, &[&a, &b], "known").await;
    *receiver.host.takes.lock().unwrap() = None;
    receiver.host.offers.lock().unwrap().clear();
    receiver.host.answer.send_replace(None);

    let busy = Arc::new(AtomicUsize::new(0));
    let mut strangers = tokio::task::JoinSet::new();
    for n in 0..20 {
        let (link, a, busy) = (link.clone(), a.clone(), busy.clone());
        strangers.spawn(async move {
            let stranger = node(None).await;
            let report = match n % 2 {
                0 => send(&stranger, &link, &[&a], "d").await,
                _ => send_v2(&stranger, &link, &[&a], "d").await,
            };
            if report.declined == Some(DeclineReason::Busy) {
                busy.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    let asked = || receiver.host.offers.lock().unwrap().len();
    until("the rest was told to wait", || {
        busy.load(Ordering::Relaxed) == 12
    })
    .await;
    assert_eq!(asked(), 8);

    let token = receiver.token(Grant::Push("mine".into()), None);
    let push = receiver.link(Mode::Push, Some(&token)).await;
    let holder = node(None).await;
    let questions = async {
        until("both were asked about", || asked() == 10).await;
        receiver.host.answer.send_replace(Some(Ok(())));
    };
    let (with_token, again, ()) = tokio::join!(
        send(&holder, &push, &[&a], "d"),
        send_v2(&known, &link, &[&a, &b], "known"),
        questions
    );
    assert!(with_token.arrived() && again.arrived());
    // Every answer makes room for another question.
    while strangers.join_next().await.is_some() {}
    assert!(send(&node(None).await, &link, &[&a], "d").await.arrived());
}

/// Passes packets on to `to`, and drops every answer, so that no handshake
/// through it ends.
async fn one_way(to: SocketAddr) -> SocketAddr {
    let outside = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let inside = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let at = outside.local_addr().unwrap();
    tokio::spawn(async move {
        let mut packet = vec![0; 1 << 16];
        loop {
            // Windows tells of a port that is gone as an error to receive.
            if let Ok((len, _)) = outside.recv_from(&mut packet).await {
                let _ = inside.send_to(&packet[..len], to).await;
            }
        }
    });
    at
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_fresh_keys_keeps_no_token_or_known_peer_out() {
    let mut receiver = Receiver::start(true).await;
    let dir = tempfile::tempdir().unwrap();
    let (a, big) = (dir.path().join("a"), dir.path().join("big"));
    std::fs::write(&a, "x").unwrap();
    std::fs::write(&big, noise(8 << 20)).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let token = receiver.token(Grant::Push("mine".into()), None);
    let push = receiver.link(Mode::Push, Some(&token)).await;
    let known = node(None).await;
    assert!(send_v2(&known, &link, &[&a], "known").await.arrived());
    receiver.report().await;

    let sockets = receiver.node.endpoint().bound_sockets();
    let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
    let mut stalled = link.clone();
    stalled.addrs = vec![one_way(([127, 0, 0, 1], port).into()).await];
    let keys = Arc::new(AtomicUsize::new(0));
    let mut flood = tokio::task::JoinSet::new();
    // Twice as many handshakes as there are places, and none of them ends.
    for _ in 0..8 {
        let stranger = node(None).await;
        for _ in 0..16 {
            let (stranger, stalled) = (stranger.clone(), stalled.clone());
            flood.spawn(async move {
                loop {
                    let _ = stranger.connect_v2(&stalled, SOON, None).await;
                }
            });
        }
    }
    for _ in 0..4 {
        let (link, a, keys) = (link.clone(), a.clone(), keys.clone());
        flood.spawn(async move {
            let mut held = VecDeque::new();
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if held.len() > 8 {
                    held.pop_front();
                }
                let stranger = node(None).await;
                keys.fetch_add(1, Ordering::Relaxed);
                // One connection asks a question, and the other holds a place.
                let Ok(session) = stranger.connect_v2(&link, SOON, None).await else {
                    continue;
                };
                let items = v2::from_paths(&[&a]).unwrap().items;
                let asking = session.send(items, None, SendOptions::default());
                let asking = AbortOnDropHandle::new(tokio::spawn(asking));
                let idle = stranger.connect_v2(&link, SOON, None).await;
                held.push_back((stranger, idle, asking));
            }
        });
    }
    until("the flood is there", || keys.load(Ordering::Relaxed) > 40).await;
    receiver.host.answer.send_replace(Some(Ok(())));
    let (before, start) = (keys.load(Ordering::Relaxed), Instant::now());
    for n in 0..5 {
        let holder = node(None).await;
        let sent = send(&holder, &push, &[&big], &format!("d{n}")).await;
        assert!(sent.arrived(), "{sent:?}");
        let again = send_v2(&known, &link, &[&a], "known").await;
        assert!(again.arrived(), "{again:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let during = keys.load(Ordering::Relaxed) - before;
    eprintln!("{during} fresh keys in {:?}", start.elapsed());
    assert!(during > 0, "the flood went on");
    flood.shutdown().await;
}
