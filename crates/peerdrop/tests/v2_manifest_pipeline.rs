//! Pipelined paged manifests (v2 §6.5), over loopback: page 0 stays strictly
//! stop-and-wait, pages 1..N pipeline within a bounded window, manifest resume
//! jumps on page 0, mid-pipeline declines stop sending, crossing pages on a
//! single-transfer session are ignored cleanly, and malformed pipelined acks
//! close with protocol error code 1.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::{Receiver, SOON, node};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use peerdrop::link::Mode;
use peerdrop::v2::capability::PAGED_MANIFEST;
use peerdrop::v2::{
    self, Accept, AcceptItem, Decline, FrameLimits, Frames, Hello, Limits, Manifest, Message, Offer,
};
use peerdrop::wire::{DeclineReason, Item, ItemKind};
use peerdrop::{Node, Outgoing, SendOptions, Source, SourceReader};

/// A raw v2 acceptor that advertises `max_items_per_page = 1` so multi-item
/// offers are cut into 1-item pages, allowing exact inspection of page 0
/// stop-and-wait, pipelining window, resume jumps, declines, and malformed acks.
struct RawAcceptor {
    node: Node,
}

struct RawPeer {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
    limits: Limits,
}

impl RawAcceptor {
    async fn start() -> Self {
        Self {
            node: node(None).await,
        }
    }

    async fn link(&self) -> peerdrop::link::Link {
        self.node.link(Mode::Push, None).await
    }

    /// Accepts one v2 connection, replies with `Hello` advertising
    /// `max_items_per_page = per_page` and `paged_manifest` (no `multi_transfer`).
    async fn accept(&self, per_page: u64) -> RawPeer {
        let conn = self.node.endpoint().accept().await.unwrap().await.unwrap();
        let (send, recv) = conn.accept_bi().await.unwrap();
        let mut limits = Limits::OURS;
        limits.max_items_per_page = per_page;
        let mut peer = RawPeer {
            conn,
            send,
            recv,
            frames: Frames::default(),
            limits,
        };
        let hello = peer.hear().await.unwrap();
        assert!(matches!(hello, Message::Hello(_)));
        let mut ours = Hello::ours(None);
        ours.capabilities = vec![PAGED_MANIFEST.into()];
        ours.limits = limits;
        peer.say(&Message::Hello(ours)).await;
        peer
    }
}

impl RawPeer {
    /// Connects, and says that it takes `paged_manifest` (no `multi_transfer`).
    async fn dial(node: &Node, link: &peerdrop::link::Link) -> Self {
        let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for ip in &link.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        let conn = node.endpoint().connect(addr, v2::ALPN).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        let mut raw = Self {
            conn,
            send,
            recv,
            frames: Frames::default(),
            limits: Limits::OURS,
        };
        let mut ours = Hello::ours(None);
        ours.capabilities = vec![PAGED_MANIFEST.into()];
        raw.say(&Message::Hello(ours)).await;
        assert!(matches!(raw.hear().await, Some(Message::Hello(_))));
        raw
    }

    async fn say(&mut self, message: &Message) {
        let frame = message.frame(FrameLimits::of(&self.limits)).unwrap();
        let _ = self.send.write_all(&frame).await;
    }

    async fn hear(&mut self) -> Option<Message> {
        self.hear_within(SOON).await.expect("a message in time")
    }

    async fn hear_within(
        &mut self,
        wait: Duration,
    ) -> Result<Option<Message>, tokio::time::error::Elapsed> {
        let limits = FrameLimits::of(&self.limits);
        let next = async {
            loop {
                if let Some(message) = self.frames.next(limits).unwrap() {
                    return Some(message);
                }
                let chunk = self.recv.read_chunk(1 << 16).await.ok().flatten()?;
                self.frames.push(&chunk);
            }
        };
        tokio::time::timeout(wait, next).await
    }

    async fn closed(&self) -> u64 {
        let closed = tokio::time::timeout(SOON, self.conn.closed()).await;
        match closed.unwrap() {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => close.error_code.into(),
            other => panic!("expected ApplicationClosed, got {other:?}"),
        }
    }
}

fn small_files(count: usize) -> Vec<Outgoing> {
    (0..count)
        .map(|n| {
            let body = format!("file-{n:02}").into_bytes();
            let item = Item {
                id: format!("{n:04}"),
                kind: ItemKind::File,
                path: Some(format!("f{n:02}.txt")),
                size: Some(body.len() as u64),
                ..Item::default()
            };
            let source = Source::new(move || {
                let reader: SourceReader = Box::pin(std::io::Cursor::new(body.clone()));
                Box::pin(async { Ok(reader) })
            });
            Outgoing {
                item,
                source: Some(source),
            }
        })
        .collect()
}

fn one_byte_files(count: usize) -> Vec<v2::Item> {
    (0..count)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "id": format!("{i:02}"),
                "kind": "file",
                "path": format!("p{i}.txt"),
                "size": 1,
            }))
            .unwrap()
        })
        .collect()
}

fn manifest_ack(transfer_id: &str, page_index: u64, next_item: u64) -> Message {
    serde_json::from_value(serde_json::json!({
        "type": "manifest_ack",
        "transfer_id": transfer_id,
        "page_index": page_index,
        "next_item": next_item,
    }))
    .unwrap()
}

/// 12-page manifest: page 0 is strictly stop-and-wait, pages 1..=8 pipeline
/// immediately after page 0's ack without waiting for ack 1, window holds at 8
/// until ack 1 frees a slot for page 9, and all 12 items complete cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn pipelined_12_page_manifest_respects_page0_wait_and_window() {
    let acceptor = RawAcceptor::start().await;
    let link = acceptor.link().await;
    let sender = node(None).await;

    let sending = tokio::spawn(async move {
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        let report = session
            .send(small_files(12), None, SendOptions::default())
            .await
            .unwrap();
        sender.close().await;
        report
    });

    let mut peer = acceptor.accept(1).await;
    let Message::Offer(page0) = peer.hear().await.unwrap() else {
        panic!("expected page 0");
    };
    let tid = page0.transfer_id.clone();
    let delivery = page0.delivery().to_owned();
    let snapshot = page0.manifest.as_ref().unwrap().snapshot_blake3.clone();
    assert_eq!(page0.page_index, Some(0));
    assert_eq!(page0.manifest.as_ref().unwrap().pages, 12);

    // Page 0 MUST be stop-and-wait: nothing arrives until ack 0 is sent.
    assert!(
        peer.hear_within(Duration::from_millis(80)).await.is_err(),
        "page 1 arrived before page 0 was acknowledged"
    );

    // Ack page 0 -> sender pipelines pages 1..=8 (window = 8) without waiting for ack 1.
    peer.say(&manifest_ack(&tid, 0, 1)).await;
    let mut got_pages = vec![0u64];
    for expected in 1..=8u64 {
        let Message::Offer(p) = peer.hear().await.unwrap() else {
            panic!("expected page {expected}");
        };
        assert_eq!(p.page_index, Some(expected));
        assert_eq!(p.first_item, Some(expected));
        got_pages.push(expected);
    }

    // Window is now full (8 unacked pages in flight): page 9 must NOT arrive yet.
    assert!(
        peer.hear_within(Duration::from_millis(80)).await.is_err(),
        "page 9 exceeded the pipeline window of 8"
    );

    // Ack page 1 -> window slides to let page 9 through.
    peer.say(&manifest_ack(&tid, 1, 2)).await;
    let Message::Offer(p9) = peer.hear().await.unwrap() else {
        panic!("expected page 9");
    };
    assert_eq!(p9.page_index, Some(9));
    got_pages.push(9);

    // Ack pages 2..=4 -> pages 10..=11 arrive; then ack the remaining pages 5..=11.
    for idx in 2..=4u64 {
        peer.say(&manifest_ack(&tid, idx, idx + 1)).await;
    }
    for expected in 10..=11u64 {
        let Message::Offer(p) = peer.hear().await.unwrap() else {
            panic!("expected page {expected}");
        };
        assert_eq!(p.page_index, Some(expected));
        got_pages.push(expected);
    }
    for idx in 5..=11u64 {
        peer.say(&manifest_ack(&tid, idx, idx + 1)).await;
    }
    assert_eq!(got_pages, (0..12u64).collect::<Vec<_>>());

    // Finish cleanly by replying with a paged `complete` (already-here results).
    for idx in 0..12usize {
        let complete: Message = serde_json::from_value(serde_json::json!({
            "type": "complete",
            "transfer_id": tid,
            "delivery_id": delivery,
            "snapshot_blake3": snapshot,
            "page_index": idx,
            "total_pages": 12,
            "items": [{ "id": format!("{idx:04}"), "status": "saved" }],
        }))
        .unwrap();
        peer.say(&complete).await;
    }

    let report = sending.await.unwrap();
    assert!(report.arrived(), "{report:?}");
    assert_eq!(report.items.len(), 12);
    acceptor.node.close().await;
}

/// Manifest resume jump on page 0 skips already-held pages and pipelines only
/// the remaining pages; jumping to `total_items` finishes immediately.
#[tokio::test(flavor = "multi_thread")]
async fn manifest_resume_jump_on_page0_skips_held_pages_and_pipelines_rest() {
    let acceptor = RawAcceptor::start().await;
    let link = acceptor.link().await;

    // Case 1: partial jump (next_item = 6 out of 10) -> pipelines pages 6..=9.
    let sender = node(None).await;
    let link1 = link.clone();
    let sending = tokio::spawn(async move {
        let session = sender.connect_v2(&link1, SOON, None).await.unwrap();
        let report = session
            .send(small_files(10), None, SendOptions::default())
            .await
            .unwrap();
        sender.close().await;
        report
    });

    let mut peer = acceptor.accept(1).await;
    let Message::Offer(page0) = peer.hear().await.unwrap() else {
        panic!("expected page 0");
    };
    let tid = page0.transfer_id.clone();
    peer.say(&manifest_ack(&tid, 0, 6)).await;
    for expected in 6..=9u64 {
        let Message::Offer(p) = peer.hear().await.unwrap() else {
            panic!("expected page {expected}");
        };
        assert_eq!(p.page_index, Some(expected));
        assert_eq!(p.first_item, Some(expected));
    }
    for idx in 6..=9u64 {
        peer.say(&manifest_ack(&tid, idx, idx + 1)).await;
    }
    peer.say(&Message::Decline(Decline {
        transfer_id: Some(tid),
        reason: DeclineReason::UserDeclined,
    }))
    .await;
    let report = sending.await.unwrap();
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));

    // Case 2: full jump (next_item = total_items = 6) -> zero further pages sent.
    let sender2 = node(None).await;
    let sending2 = tokio::spawn(async move {
        let session = sender2.connect_v2(&link, SOON, None).await.unwrap();
        let report = session
            .send(small_files(6), None, SendOptions::default())
            .await
            .unwrap();
        sender2.close().await;
        report
    });

    let mut peer2 = acceptor.accept(1).await;
    let Message::Offer(page0) = peer2.hear().await.unwrap() else {
        panic!("expected page 0");
    };
    let tid = page0.transfer_id.clone();
    peer2.say(&manifest_ack(&tid, 0, 6)).await;
    assert!(
        peer2.hear_within(Duration::from_millis(60)).await.is_err(),
        "no further pages should be sent when page 0 resumes to total_items"
    );
    peer2
        .say(&Message::Decline(Decline {
            transfer_id: Some(tid),
            reason: DeclineReason::UserDeclined,
        }))
        .await;
    let report2 = sending2.await.unwrap();
    assert_eq!(report2.declined, Some(DeclineReason::UserDeclined));
    acceptor.node.close().await;
}

/// Mid-pipeline `decline` stops sending immediately, and on a single-transfer
/// session the Rust receiver ignores crossing pipelined pages after declining
/// so a subsequent offer on the same session still succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn mid_pipeline_decline_stops_sender_and_receiver_ignores_crossing_pages() {
    // Part A: Rust sender stops sending immediately on mid-pipeline decline.
    let acceptor = RawAcceptor::start().await;
    let link = acceptor.link().await;
    let sender = node(None).await;
    let sending = tokio::spawn(async move {
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        let report = session
            .send(small_files(20), None, SendOptions::default())
            .await
            .unwrap();
        sender.close().await;
        report
    });

    let mut peer = acceptor.accept(1).await;
    let Message::Offer(page0) = peer.hear().await.unwrap() else {
        panic!("expected page 0");
    };
    let tid = page0.transfer_id.clone();
    peer.say(&manifest_ack(&tid, 0, 1)).await;
    // Wait for page 1, then decline while pages 2..=8 may be in flight.
    let Message::Offer(page1) = peer.hear().await.unwrap() else {
        panic!("expected page 1");
    };
    assert_eq!(page1.page_index, Some(1));
    peer.say(&Message::Decline(Decline {
        transfer_id: Some(tid),
        reason: DeclineReason::ManifestInvalid,
    }))
    .await;
    let report = sending.await.unwrap();
    assert_eq!(report.declined, Some(DeclineReason::ManifestInvalid));
    assert!(report.error.is_none());
    acceptor.node.close().await;

    // Part B: Rust receiver in single-session mode ignores crossing pages 2..=3
    // after declining bad page 1, and accepts a follow-up offer on stream 0.
    let receiver = Receiver::start(true).await;
    let rlink = receiver.link(Mode::Push, None).await;
    let client = node(None).await;
    let mut raw = RawPeer::dial(&client, &rlink).await;

    let items = one_byte_files(4);
    let manifest = Manifest::of(&items, 4);
    let page = |idx: usize, item: v2::Item| {
        let mut offer = Offer::new(
            "t-pipe".into(),
            (idx == 0).then(|| "d-pipe".into()),
            vec![item],
        );
        offer.manifest = (idx == 0).then(|| manifest.clone());
        offer.page_index = Some(idx as u64);
        offer.first_item = Some(idx as u64);
        Message::Offer(offer)
    };

    raw.say(&page(0, items[0].clone())).await;
    let Message::ManifestAck(ack0) = raw.hear().await.unwrap() else {
        panic!("expected manifest_ack for page 0");
    };
    assert_eq!(ack0.page_index, 0);
    assert_eq!(ack0.next_item, 1);

    // Pipeline bad page 1 (duplicate/out-of-order id "00") + crossing pages 2 and 3.
    let mut bad_item = items[1].clone();
    bad_item.id = "00".into();
    raw.say(&page(1, bad_item)).await;
    raw.say(&page(2, items[2].clone())).await;
    raw.say(&page(3, items[3].clone())).await;

    let Message::Decline(dec) = raw.hear().await.unwrap() else {
        panic!("expected decline for bad page 1");
    };
    assert_eq!(dec.transfer_id.as_deref(), Some("t-pipe"));
    assert_eq!(dec.reason, DeclineReason::ManifestInvalid);

    // Single-transfer session MUST still accept a fresh valid offer on stream 0!
    let ok_item: v2::Item = serde_json::from_value(serde_json::json!({
        "id": "1",
        "kind": "file",
        "path": "after.txt",
        "size": 0,
    }))
    .unwrap();
    raw.say(&Message::Offer(Offer::new(
        "t-after".into(),
        Some("d-after".into()),
        vec![ok_item],
    )))
    .await;
    let Message::Accept(Accept {
        transfer_id, items, ..
    }) = raw.hear().await.unwrap()
    else {
        panic!("expected accept for follow-up offer after crossing pages");
    };
    assert_eq!(transfer_id, "t-after");
    assert_eq!(items, vec![AcceptItem::whole("1")]);
    client.close().await;
}

/// As many strangers as there are places come between two pages of a peer whose
/// delivery was accepted before. They push out each other, and not that peer
/// (§9.1).
#[tokio::test(flavor = "multi_thread")]
async fn strangers_push_no_known_peer_out_between_its_pages() {
    let receiver = Receiver::start(true).await;
    let mut link = receiver.link(Mode::Push, None).await;
    // The address with the most connections makes room, so all come from one.
    let sockets = receiver.node.endpoint().bound_sockets();
    let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
    link.addrs = vec![([127, 0, 0, 1], port).into()];
    let key = Some([7; 32]);
    let before = node(key).await;
    let options = SendOptions {
        delivery_id: Some("known".into()),
        ..SendOptions::default()
    };
    let session = before.connect_v2(&link, SOON, None).await.unwrap();
    let report = session.send(small_files(1), None, options).await.unwrap();
    assert!(report.arrived());
    before.close().await;

    let known = node(key).await;
    let mut raw = RawPeer::dial(&known, &link).await;
    let items = one_byte_files(3);
    let page = |index: usize| {
        let delivery = (index == 0).then(|| "known".into());
        let mut offer = Offer::new("t".into(), delivery, vec![items[index].clone()]);
        offer.manifest = (index == 0).then(|| Manifest::of(&items, 3));
        offer.page_index = Some(index as u64);
        offer.first_item = Some(index as u64);
        Message::Offer(offer)
    };
    raw.say(&page(0)).await;
    assert!(matches!(raw.hear().await, Some(Message::ManifestAck(_))));

    let mut held = Vec::new();
    for _ in 0..8 {
        let stranger = node(None).await;
        let connections = (0..8).map(|_| stranger.connect_v2(&link, SOON, None));
        let connections = n0_future::join_all(connections).await;
        assert!(connections.iter().all(Result::is_ok));
        held.push((stranger, connections));
    }
    raw.say(&page(1)).await;
    let ack = raw.hear().await;
    assert!(matches!(ack, Some(Message::ManifestAck(_))), "{ack:?}");
}

/// Malformed pipelined `manifest_ack`s (out-of-order `page_index`, jumping
/// `next_item` on page > 0, or wrong `transfer_id`) fail with `Unexpected` and
/// close the connection with protocol error code 1.
#[tokio::test(flavor = "multi_thread")]
async fn malformed_pipelined_acks_close_with_protocol_error() {
    let acceptor = RawAcceptor::start().await;
    let link = acceptor.link().await;

    let cases: [(&str, u64, u64, bool); 3] = [
        ("out-of-order page_index", 2, 3, false),
        ("later page jumped next_item", 1, 3, false),
        ("wrong transfer_id", 1, 2, true),
    ];
    for (name, bad_page, bad_next, wrong_tid) in cases {
        let sender = node(None).await;
        let link = link.clone();
        let sending = tokio::spawn(async move {
            let session = sender.connect_v2(&link, SOON, None).await.unwrap();
            let report = session
                .send(small_files(6), None, SendOptions::default())
                .await
                .unwrap();
            sender.close().await;
            report
        });

        let mut peer = acceptor.accept(1).await;
        let Message::Offer(page0) = peer.hear().await.unwrap() else {
            panic!("{name}: expected page 0");
        };
        let tid = page0.transfer_id.clone();
        peer.say(&manifest_ack(&tid, 0, 1)).await;
        let _ = peer.hear().await.unwrap();
        let ack_tid = if wrong_tid { "other-tid" } else { tid.as_str() };
        peer.say(&manifest_ack(ack_tid, bad_page, bad_next)).await;

        assert_eq!(peer.closed().await, 1, "{name}");
        let report = sending.await.unwrap();
        assert!(
            matches!(report.error, Some(peerdrop::Error::Unexpected)),
            "{name}: {:?}",
            report.error
        );
    }
    acceptor.node.close().await;
}
