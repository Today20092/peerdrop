//! What ends a receive grant ends the delivery (G6), also while a write on stream
//! 0 waits for a sender that reads nothing and gives no room.
#![cfg(all(debug_assertions, feature = "unstable-receive-grants"))]
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use iroh::endpoint::{ConnectOptions, QuicTransportConfig};
use peerdrop::link::{Link, Mode};
use peerdrop::v2::grants::{NewGrant, ReceiveLimits, Until};
use peerdrop::{Node, v2};

const SIZE: usize = 2_000_000;
/// From the offer until the grant ends.
const STOP: Duration = Duration::from_secs(4);

/// Reads stream 0 until `accept`, and then never again. The room it gives is
/// enough for one `progress`, and not for a word behind it. Sends a file slowly,
/// and rests for `quiet` after the first bytes: meanwhile there is no more to tell.
async fn sends_and_does_not_read(node: &Node, link: &Link, quiet: Duration) {
    let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let transport = QuicTransportConfig::builder()
        .stream_receive_window(128u32.into())
        .build();
    let options = ConnectOptions::new().with_transport_config(transport);
    let endpoint = node.endpoint();
    let connecting = endpoint.connect_with_opts(addr, v2::ALPN, options).await;
    let conn = connecting.unwrap().await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let limits = v2::FrameLimits::of(&v2::Limits::OURS);
    let mut frames = v2::Frames::default();
    let mut hello = v2::Hello::ours(None);
    hello.capabilities = vec!["delivery".into(), "pause".into()];
    let hello = v2::Message::Hello(hello);
    send.write_all(&hello.frame(limits).unwrap()).await.unwrap();
    let offer = serde_json::json!({
        "transfer_id": "t", "delivery_id": "d",
        "items": [{"id": "1", "kind": "file", "path": "big.bin", "size": SIZE}],
    });
    let offer = v2::Message::Offer(serde_json::from_value(offer).unwrap());
    loop {
        match frames.next(limits).unwrap() {
            Some(v2::Message::Hello(_)) => {
                send.write_all(&offer.frame(limits).unwrap()).await.unwrap();
            }
            Some(v2::Message::Accept(_)) => break,
            Some(other) => panic!("{other:?}"),
            None => frames.push(&recv.read_chunk(1 << 16).await.unwrap().unwrap()),
        }
    }
    let header = v2::DataHeader {
        mode: v2::Mode::Whole,
        zstd: false,
        transfer_id: "t".into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(SIZE as u64),
    };
    let bytes = noise(SIZE);
    let mut rest = quiet;
    // The receiver may end the stream at any time.
    if let Ok(mut out) = conn.open_uni().await {
        let _ = out.write_all(&header.encode()).await;
        for chunk in bytes.chunks(10_000) {
            let _ = out.write_all(chunk).await;
            tokio::time::sleep(rest).await;
            rest = Duration::from_millis(50);
        }
        let _ = out.write_all(blake3::hash(&bytes).as_bytes()).await;
        let _ = out.finish();
    }
    conn.closed().await;
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as u64
}

async fn ends(how: &'static str, blocked: &'static str) {
    let mut receiver = Receiver::start(true).await;
    let inbox = receiver.host.inbox.clone();
    std::fs::create_dir_all(&inbox).unwrap();
    let sender = node(None).await;
    let state = receiver.host.state.clone();
    let known = Link::new(sender.id(), Mode::Push);
    state.import_paired(known, "Phone", 1).unwrap();
    receiver.host.grants.store(true, Relaxed);
    let settings = state.change_grant_settings(|all| all.stay_free = 0);
    settings.unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let until = match how {
        "ended" => Until::Ms(now_ms() + STOP.as_millis() as u64),
        _ => Until::TURNED_OFF,
    };
    let grant = NewGrant {
        peer: sender.id(),
        folder: inbox.clone(),
        until,
        limits: ReceiveLimits::default(),
    };
    state.grant_receiving(&grant).unwrap();
    // Then the first word that finds no room is the cancel.
    let quiet = match blocked {
        "cancel" => STOP * 2,
        _ => Duration::from_millis(50),
    };
    let sending = async {
        sends_and_does_not_read(&sender, &link, quiet).await;
        std::future::pending::<()>().await;
    };
    let stopping = async {
        tokio::time::sleep(STOP).await;
        let case = format!("{how}, {blocked}");
        assert_eq!(receiver.host.granted.lock().unwrap().len(), 1, "{case}");
        assert!(!partials(&inbox).is_empty(), "{case}");
        match how {
            "paused" => {
                let paused = state.change_grant_settings(|all| all.paused = true);
                paused.unwrap();
            }
            "revoked" => assert!(state.revoke_receiving(&sender.id()).unwrap()),
            "unpaired" => assert!(state.unpair(&sender.id()).unwrap()),
            _ => {}
        }
        // It looks once a second, and then gives the write one second more.
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(files_in(&inbox).is_empty(), "{case}");
        assert!(partials(&inbox).is_empty(), "{case}");
        let report = receiver.report().await;
        assert!(report.cancelled, "{case}: {report:?}");
        assert!(files_in(&inbox).is_empty(), "{case}");
        assert!(partials(&inbox).is_empty(), "{case}");
    };
    tokio::select! {
        () = sending => unreachable!(),
        () = stopping => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_that_does_not_read_holds_up_no_stop() {
    peerdrop::force_loopback();
    v2::grants::see_home_as(env!("CARGO_TARGET_TMPDIR").into());
    let mut all = tokio::task::JoinSet::new();
    for how in ["paused", "revoked", "ended", "unpaired"] {
        for blocked in ["progress", "cancel"] {
            all.spawn(ends(how, blocked));
        }
    }
    let mut failed = Vec::new();
    while let Some(done) = all.join_next().await {
        failed.extend(done.err());
    }
    assert!(failed.is_empty(), "{failed:?}");
}
