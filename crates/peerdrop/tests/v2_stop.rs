//! What ends a receive grant ends the delivery (G6), also while a write on stream
//! 0 waits for a sender that reads nothing and gives no room.
#![cfg(all(debug_assertions, feature = "unstable-receive-grants"))]
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use iroh::endpoint::{ConnectOptions, QuicTransportConfig};
use peerdrop::link::{Link, Mode};
use peerdrop::v2::grants::{NewGrant, ReceiveLimits, Until};
use peerdrop::{FolderOptions, Node, v2};

const SIZE: usize = 2_000_000;
/// From the offer until the grant ends.
const STOP: Duration = Duration::from_secs(4);

/// A sender by hand. The room that it gives on stream 0 is enough for one
/// `progress`, and not for a word behind it.
struct Mute {
    conn: iroh::endpoint::Connection,
    recv: iroh::endpoint::RecvStream,
    frames: v2::Frames,
    _send: iroh::endpoint::SendStream,
}

impl Mute {
    /// Offers `items`. It reads until `accept`, or not even that.
    async fn offers(node: &Node, link: &Link, items: serde_json::Value, accept: bool) -> Self {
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
            "transfer_id": "t", "delivery_id": "d", "items": items,
        });
        let offer = v2::Message::Offer(serde_json::from_value(offer).unwrap());
        loop {
            match frames.next(limits).unwrap() {
                Some(v2::Message::Hello(_)) => {
                    send.write_all(&offer.frame(limits).unwrap()).await.unwrap();
                    if !accept {
                        break;
                    }
                }
                Some(v2::Message::Accept(_)) => break,
                Some(other) => panic!("{other:?}"),
                None => frames.push(&recv.read_chunk(1 << 16).await.unwrap().unwrap()),
            }
        }
        Self {
            conn,
            recv,
            frames,
            _send: send,
        }
    }

    async fn offers_a_file(node: &Node, link: &Link) -> Self {
        let file =
            serde_json::json!([{"id": "1", "kind": "file", "path": "big.bin", "size": SIZE}]);
        Self::offers(node, link, file, true).await
    }

    /// Sends the file slowly, and rests for `quiet` after the first bytes:
    /// meanwhile there is no more to tell.
    async fn sends(&self, quiet: Duration) {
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
        if let Ok(mut out) = self.conn.open_uni().await {
            let _ = out.write_all(&header.encode()).await;
            for chunk in bytes.chunks(10_000) {
                if out.write_all(chunk).await.is_err() {
                    break;
                }
                tokio::time::sleep(rest).await;
                rest = Duration::from_millis(50);
            }
            let _ = out.write_all(blake3::hash(&bytes).as_bytes()).await;
            let _ = out.finish();
        }
        self.conn.closed().await;
    }

    /// Reads all that comes on stream 0 from now on.
    async fn reads(&mut self) -> Vec<v2::Message> {
        let limits = v2::FrameLimits::of(&v2::Limits::OURS);
        let mut heard = Vec::new();
        while let Ok(Some(chunk)) = self.recv.read_chunk(1 << 16).await {
            self.frames.push(&chunk);
            while let Some(message) = self.frames.next(limits).expect("whole frames") {
                heard.push(message);
            }
        }
        heard
    }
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
        Mute::offers_a_file(&sender, &link).await.sends(quiet).await;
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
async fn each_way_to_stop_ends_a_running_delivery() {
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

const SOON: Duration = Duration::from_millis(300);

/// Waits until a part is there and a word on stream 0 had time to get stuck.
async fn runs(receiver: &Receiver) {
    until("a part is there", || {
        !partials(&receiver.host.inbox).is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
}

async fn cancelled(receiver: &mut Receiver) -> peerdrop::ReceiveReport {
    let report = tokio::time::timeout(Duration::from_secs(4), receiver.report()).await;
    let report = report.expect("it ends soon");
    assert!(report.cancelled, "{report:?}");
    assert!(files_in(&receiver.host.inbox).is_empty(), "{report:?}");
    assert!(partials(&receiver.host.inbox).is_empty(), "{report:?}");
    report
}

/// The cancel counts, whatever the receiver sees first.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_drops_after_a_cancel_leaves_no_part() {
    peerdrop::force_loopback();
    let mut all = tokio::task::JoinSet::new();
    // Seen first, the connection is what the report names.
    let told = Arc::new(AtomicBool::new(false));
    for _ in 0..8 {
        let told = told.clone();
        all.spawn(async move {
            let mut receiver = Receiver::start(true).await;
            let sender = node(None).await;
            let link = receiver.link(Mode::Push, None).await;
            let mute = Mute::offers_a_file(&sender, &link).await;
            tokio::join!(mute.sends(Duration::from_millis(50)), async {
                runs(&receiver).await;
                receiver.host.canceller.lock().unwrap().cancel();
                tokio::time::sleep(SOON).await;
                mute.conn.close(0u32.into(), b"");
                told.fetch_or(cancelled(&mut receiver).await.error.is_some(), Relaxed);
            });
        });
    }
    while let Some(done) = all.join_next().await {
        done.unwrap();
    }
    assert!(told.load(Relaxed));
}

/// Behind half a frame any other one is garbage.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_follows_a_word_that_was_cut() {
    peerdrop::force_loopback();
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut mute = Mute::offers_a_file(&sender, &link).await;
    let canceller = receiver.host.canceller.lock().unwrap().clone();
    tokio::select! {
        () = mute.sends(STOP * 2) => unreachable!(),
        () = runs(&receiver) => {}
    }
    canceller.pause(v2::PauseReason::UserPaused);
    tokio::time::sleep(SOON).await;
    canceller.cancel();
    // The pause is given up after a second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (heard, _) = tokio::join!(mute.reads(), cancelled(&mut receiver));
    let progress = |m: &v2::Message| matches!(m, v2::Message::Progress(_));
    assert!(heard.iter().all(progress), "{heard:?}");
}

/// A route that is gone pauses the delivery, and a cancel still comes through.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_does_not_wait_for_the_pause_of_a_lost_route() {
    peerdrop::force_loopback();
    let policy = v2::RoutePolicy::DirectOnly;
    let mut receiver = Receiver::routed(policy, true, FolderOptions::default()).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let mute = Mute::offers_a_file(&sender, &link).await;
    let stopping = async {
        runs(&receiver).await;
        let to: iroh::EndpointId = sender.id().parse().unwrap();
        v2::see_paths_as(to, Some(v2::PathKind::PublicRelay));
        tokio::time::sleep(Duration::from_secs(2)).await;
        receiver.host.canceller.lock().unwrap().cancel();
        cancelled(&mut receiver).await;
    };
    tokio::select! {
        () = mute.sends(STOP * 3) => unreachable!(),
        () = stopping => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_folder_is_made_after_a_cancel() {
    peerdrop::force_loopback();
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let dirs =
        |n| serde_json::json!({"id": format!("{n}"), "kind": "dir", "path": format!("d{n}")});
    let dirs = (0..300).map(dirs).collect();
    let mut mute = Mute::offers(&sender, &link, dirs, false).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    receiver.host.canceller.lock().unwrap().cancel();
    tokio::time::sleep(SOON).await;
    let reading = async {
        mute.reads().await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = reading => unreachable!(),
        report = cancelled(&mut receiver) => assert!(report.error.is_none(), "{report:?}"),
    }
    let made = std::fs::read_dir(&receiver.host.inbox);
    assert_eq!(made.into_iter().flatten().count(), 0);
}
