//! Multi-stream striped transfers (`x-striped` draft extension, `mode = 3`):
//! - off-by-default check and one-sided fallback
//! - Rust <-> Rust push and fetch, small-file / non-seekable / many-file fallbacks
//! - all §7 bad-input vectors (unnegotiated mode 3, bad headers, out-of-bounds /
//!   unaligned / overlapping stripes, swapped payloads, truncation & trailing bytes,
//!   bad `x-stripe_done` digest, duplicate/invalid `x-stripe_done`, invalid & >256
//!   `x-stripe_retry`, cross-mode mixing)
//! - early `x-stripe_done`, aligned & unaligned prefix resume, restart from 0,
//!   pause/disconnect truncation to contiguous prefix, and mid-read source change.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Receiver, SOON, node, noise, partials, profile};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::v2::capability::{BAO_RANGES, MULTI_TRANSFER, PAUSE, X_STRIPED};
use peerdrop::v2::striped::{
    MAX_TOTAL_RETRIES, STRIPE_UNIT, block_hasher, finish_block, fold_block_cvs, num_blocks,
    partition, stripe_hasher,
};
use peerdrop::v2::{
    self, AcceptItem, DataHeader, FrameLimits, Frames, Hello, Limits, Message, Mode as DataMode,
    Offer, StripeDone, StripeRetry,
};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, Profile, Status};
use peerdrop::{
    Accepted, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, Outgoing, ReceiveReport,
    SendEnd, SendOptions, Source, SourceReader,
};
use serde_json::json;

const LIMIT: Duration = Duration::from_secs(30);

async fn striped_receiver(on: bool) -> Receiver {
    let opts = NodeOptions {
        striped: on,
        ..NodeOptions::default()
    };
    Receiver::as_peer(opts, true, FolderOptions::default()).await
}

async fn send_v2(
    sender: &Node,
    link: &peerdrop::link::Link,
    items: Vec<Outgoing>,
) -> peerdrop::SendReport {
    let session = sender
        .connect_v2(link, SOON, Some(&profile()))
        .await
        .unwrap();
    session
        .send(items, None, SendOptions::default())
        .await
        .unwrap()
}

struct Raw {
    _node: Node,
    conn: Connection,
    _stream0: Option<(SendStream, RecvStream)>,
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
}

impl Raw {
    async fn dial(receiver: &Receiver, capabilities: &[&str]) -> Self {
        let sender = node(None).await;
        let link = receiver.link(Mode::Push, None).await;
        let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for ip in &link.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        let conn = sender.endpoint().connect(addr, v2::ALPN).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        let mut raw = Self {
            _node: sender,
            conn,
            _stream0: None,
            send,
            recv,
            frames: Frames::default(),
        };
        let mut hello = Hello::ours(None);
        hello.capabilities = capabilities.iter().map(ToString::to_string).collect();
        raw.say(&Message::Hello(hello)).await;
        assert!(matches!(raw.hear().await, Some(Message::Hello(_))));
        raw
    }

    async fn open_operation(&mut self) {
        let (send, recv) = self.conn.open_bi().await.unwrap();
        let old_send = std::mem::replace(&mut self.send, send);
        let old_recv = std::mem::replace(&mut self.recv, recv);
        if self._stream0.is_none() {
            self._stream0 = Some((old_send, old_recv));
        }
        self.frames = Frames::default();
    }

    async fn say(&mut self, message: &Message) {
        let frame = message.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        let _ = self.send.write_all(&frame).await;
    }

    async fn hear(&mut self) -> Option<Message> {
        let limits = FrameLimits::of(&Limits::OURS);
        let next = async {
            loop {
                if let Some(message) = self.frames.next(limits).unwrap() {
                    return Some(message);
                }
                let chunk = self.recv.read_chunk(1 << 16).await.ok().flatten()?;
                self.frames.push(&chunk);
            }
        };
        tokio::time::timeout(LIMIT, next).await.expect("an answer")
    }

    async fn offer_and_accept(&mut self, transfer: &str, items: Vec<v2::Item>) -> v2::Accept {
        let offer = Offer::new(transfer.into(), Some(transfer.into()), items);
        self.say(&Message::Offer(offer)).await;
        loop {
            match self.hear().await {
                Some(Message::Accept(accept)) => return accept,
                Some(Message::Progress(_)) => {}
                other => panic!("not accepted: {other:?}"),
            }
        }
    }

    async fn wait_complete(&mut self) -> v2::Complete {
        loop {
            match self.hear().await {
                Some(Message::Complete(c)) => return c,
                Some(Message::Progress(_)) | Some(Message::StripeRetry(_)) => {}
                other => panic!("expected complete, got {other:?}"),
            }
        }
    }

    async fn send_stripe_bytes(&self, tid: &str, iid: &str, offset: u64, body: &[u8]) {
        let trailer = stripe_hasher(offset, body.len() as u64)
            .update(body)
            .finalize();
        let mut out = self.conn.open_uni().await.unwrap();
        let hdr = DataHeader {
            mode: DataMode::Striped,
            zstd: false,
            transfer_id: tid.into(),
            item_id: iid.into(),
            offset,
            body_len: Some(body.len() as u64),
        };
        out.write_all(&hdr.encode()).await.unwrap();
        out.write_all(body).await.unwrap();
        out.write_all(trailer.as_bytes()).await.unwrap();
        out.finish().unwrap();
    }

    async fn send_raw_stream(&self, bytes: &[u8]) -> SendStream {
        let mut out = self.conn.open_uni().await.unwrap();
        let _ = out.write_all(bytes).await;
        let _ = out.finish();
        out
    }

    async fn wait_retry(&mut self) -> StripeRetry {
        loop {
            match self.hear().await {
                Some(Message::StripeRetry(r)) => return r,
                Some(Message::Progress(_)) => {}
                other => panic!("expected x-stripe_retry, got {other:?}"),
            }
        }
    }

    async fn expect_control_refused(&mut self) {
        expect_stream_refused(&mut self.recv).await;
    }

    async fn expect_protocol_error(&self) {
        let reason = tokio::time::timeout(SOON, self.conn.closed())
            .await
            .expect("connection should close");
        match reason {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.error_code.into_inner(), 1, "expected close code 1");
            }
            other => panic!("expected application close code 1, got {other:?}"),
        }
    }
}

async fn expect_stream_refused(recv: &mut RecvStream) {
    let outcome = tokio::time::timeout(SOON, async {
        loop {
            match recv.read_chunk(1 << 16).await {
                Ok(Some(_)) => {}
                Ok(None) => panic!("expected control reset code 1, got clean EOF"),
                Err(iroh::endpoint::ReadError::Reset(code)) => {
                    assert_eq!(code.into_inner(), 1, "expected reset code 1");
                    return;
                }
                Err(iroh::endpoint::ReadError::ConnectionLost(
                    iroh::endpoint::ConnectionError::ApplicationClosed(close),
                )) => {
                    assert_eq!(close.error_code.into_inner(), 1, "expected close code 1");
                    return;
                }
                Err(other) => panic!("expected control reset code 1, got {other:?}"),
            }
        }
    })
    .await;
    outcome.expect("control stream should be reset with code 1");
}

fn file_item(id: &str, path: &str, size: u64, blake3: Option<String>) -> v2::Item {
    serde_json::from_value(json!({
        "id": id,
        "kind": "file",
        "path": path,
        "size": size,
        "blake3": blake3,
    }))
    .unwrap()
}

fn whole_digest(data: &[u8]) -> String {
    let total = num_blocks(data.len() as u64);
    let cvs: Vec<_> = data
        .chunks(STRIPE_UNIT as usize)
        .enumerate()
        .map(|(idx, c)| {
            let mut h = block_hasher(idx as u64);
            h.update(c);
            finish_block(&h, total)
        })
        .collect();
    fold_block_cvs(&cvs).to_hex().to_string()
}

/// Starts a raw v2 acceptor that accepts one connection and returns its
/// operation control stream and peer `Hello` (keeping stream 0 alive when
/// `multi` is true, or returning stream 0 directly when `multi` is false).
async fn accept_raw_connection(
    on: bool,
) -> (
    Node,
    tokio::task::JoinHandle<(
        Connection,
        Option<(SendStream, RecvStream)>,
        SendStream,
        RecvStream,
        Hello,
    )>,
) {
    accept_raw_connection_mode(on, true).await
}

async fn accept_raw_connection_mode(
    on: bool,
    multi: bool,
) -> (
    Node,
    tokio::task::JoinHandle<(
        Connection,
        Option<(SendStream, RecvStream)>,
        SendStream,
        RecvStream,
        Hello,
    )>,
) {
    let opts = NodeOptions {
        striped: on,
        ..NodeOptions::default()
    };
    let acceptor = Node::start(opts).await.unwrap();
    let cloned = acceptor.clone();
    let task = tokio::spawn(async move {
        let conn = cloned.endpoint().accept().await.unwrap().await.unwrap();
        let (mut send0, mut recv0) = conn.accept_bi().await.unwrap();
        let mut frames = Frames::default();
        let limits = FrameLimits::of(&Limits::OURS);
        let theirs = loop {
            if let Some(msg) = frames.next(limits).unwrap() {
                match msg {
                    Message::Hello(h) => break h,
                    other => panic!("expected hello, got {other:?}"),
                }
            }
            let chunk = recv0.read_chunk(1 << 16).await.unwrap().unwrap();
            frames.push(&chunk);
        };
        let mut ours = Hello::ours(None);
        if !multi {
            ours.capabilities.retain(|c| c != MULTI_TRANSFER);
        }
        if on {
            ours.capabilities.push(X_STRIPED.into());
        }
        let frame = Message::Hello(ours).frame(limits).unwrap();
        send0.write_all(&frame).await.unwrap();
        if multi {
            let (csend, crecv) = conn.accept_bi().await.unwrap();
            (conn, Some((send0, recv0)), csend, crecv, theirs)
        } else {
            (conn, None, send0, recv0, theirs)
        }
    });
    (acceptor, task)
}

async fn write_frame(send: &mut SendStream, msg: &Message) {
    let frame = msg.frame(FrameLimits::of(&Limits::OURS)).unwrap();
    send.write_all(&frame).await.unwrap();
}

async fn read_frame(recv: &mut RecvStream, frames: &mut Frames) -> Message {
    let limits = FrameLimits::of(&Limits::OURS);
    tokio::time::timeout(LIMIT, async {
        loop {
            if let Some(msg) = frames.next(limits).unwrap() {
                return msg;
            }
            let chunk = recv.read_chunk(1 << 16).await.unwrap().unwrap();
            frames.push(&chunk);
        }
    })
    .await
    .expect("frame")
}

fn partial_len(folder: &std::path::Path) -> (usize, u64) {
    let paths = partials(folder);
    let len = paths
        .first()
        .map_or(0, |p| std::fs::metadata(p).unwrap().len());
    (paths.len(), len)
}

#[test]
fn striped_is_off_by_default() {
    assert!(!NodeOptions::default().striped);
    let hello = Hello::ours(None);
    assert!(!hello.capabilities.iter().any(|c| c == X_STRIPED));
}

#[tokio::test]
async fn rust_to_rust_striped_push_fetch_and_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let big_len = 5 * STRIPE_UNIT as usize + 1234;
    let big_data = noise(big_len);
    let big_path = dir.path().join("big.bin");
    std::fs::write(&big_path, &big_data).unwrap();

    // 1. Both peers enable striped -> Push succeeds and matches bytes.
    let recv_on = striped_receiver(true).await;
    let sender_on = Node::start(NodeOptions {
        striped: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = recv_on.link(Mode::Push, None).await;
    let items = v2::from_paths(std::slice::from_ref(&big_path))
        .unwrap()
        .items;
    let report = send_v2(&sender_on, &link, items).await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("big.bin")).unwrap(),
        big_data
    );

    // 2. One-sided fallback: sender has striped=true, receiver has striped=false.
    let recv_off = striped_receiver(false).await;
    let link_off = recv_off.link(Mode::Push, None).await;
    let items = v2::from_paths(std::slice::from_ref(&big_path))
        .unwrap()
        .items;
    let report = send_v2(&sender_on, &link_off, items).await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(
        std::fs::read(recv_off.host.inbox.join("big.bin")).unwrap(),
        big_data
    );

    // 3. Raw acceptor checks sender emits mode=3 ONLY when both list x-striped.
    for (recv_flag, expect_mode) in [(true, DataMode::Striped), (false, DataMode::Whole)] {
        let (acceptor, task) = accept_raw_connection(recv_flag).await;
        let sender = Node::start(NodeOptions {
            striped: true,
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let link = acceptor.link(Mode::Push, None).await;
        let send_items = v2::from_paths(std::slice::from_ref(&big_path))
            .unwrap()
            .items;
        let send_task = tokio::spawn(async move { send_v2(&sender, &link, send_items).await });
        let (conn, _stream0, mut csend, mut crecv, theirs) = task.await.unwrap();
        assert!(theirs.capabilities.iter().any(|c| c == X_STRIPED));
        let mut frames = Frames::default();
        let offer = match read_frame(&mut crecv, &mut frames).await {
            Message::Offer(o) => o,
            other => panic!("expected offer, got {other:?}"),
        };
        let iid = offer.items[0].id.clone();
        let accept = v2::Accept::new(&offer.transfer_id, vec![AcceptItem::whole(&iid)]);
        write_frame(&mut csend, &Message::Accept(accept)).await;

        let mut seen_modes = Vec::new();
        let mut buf = vec![0u8; big_len];
        let expected_stripes = if expect_mode == DataMode::Striped {
            partition(0, big_len as u64, Limits::OURS.max_concurrent_streams).len()
        } else {
            1
        };
        for _ in 0..expected_stripes {
            let mut uni = conn.accept_uni().await.unwrap();
            let raw = uni.read_to_end(big_len + 256).await.unwrap();
            let (hdr, hdr_len) = DataHeader::parse(&raw).unwrap().unwrap();
            seen_modes.push(hdr.mode);
            let body = &raw[hdr_len..raw.len() - 32];
            buf[hdr.offset as usize..hdr.offset as usize + body.len()].copy_from_slice(body);
        }
        assert!(
            seen_modes.iter().all(|m| *m == expect_mode),
            "{seen_modes:?}"
        );
        if expect_mode == DataMode::Striped {
            assert!(expected_stripes >= 2, "expected multiple stripes");
            match read_frame(&mut crecv, &mut frames).await {
                Message::StripeDone(d) => {
                    assert_eq!(d.blake3, blake3::hash(&big_data).to_hex().as_str());
                    assert_eq!(d.start_offset, 0);
                }
                other => panic!("expected x-stripe_done, got {other:?}"),
            }
        }
        assert_eq!(buf, big_data);
        let done = v2::Complete::new(
            &offer.transfer_id,
            vec![peerdrop::wire::ItemResult::new(&iid, Status::Saved)],
        );
        write_frame(&mut csend, &Message::Complete(done)).await;
        assert!(send_task.await.unwrap().arrived());
        acceptor.close().await;
    }

    // 4. Receiver still accepts a 100-byte file sent in mode=3 (§2).
    let tiny = noise(100);
    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "tiny-striped";
    raw.offer_and_accept(
        tid,
        vec![file_item("1", "tiny.bin", tiny.len() as u64, None)],
    )
    .await;
    raw.send_stripe_bytes(tid, "1", 0, &tiny).await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        1,
        blake3::hash(&tiny).to_hex().to_string(),
    )))
    .await;
    let complete = raw.wait_complete().await;
    assert_eq!(complete.items[0].status, Status::Saved);
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("tiny.bin")).unwrap(),
        tiny
    );

    // 5. Non-seekable stream (known size, no on_disk/parts) falls back to Mode 0.
    let stream_bytes = noise(4 * STRIPE_UNIT as usize + 10);
    let shared = Arc::new(stream_bytes.clone());
    let src = Source::new(move || {
        let data = Arc::clone(&shared);
        Box::pin(async move {
            let reader: SourceReader = Box::pin(std::io::Cursor::new(data.as_ref().clone()));
            Ok(reader)
        })
    });
    let item = Item {
        id: "nonseek".into(),
        kind: ItemKind::File,
        path: Some("nonseek.bin".into()),
        size: Some(stream_bytes.len() as u64),
        ..Item::default()
    };
    let report = send_v2(
        &sender_on,
        &link,
        vec![Outgoing {
            item,
            source: Some(src),
        }],
    )
    .await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("nonseek.bin")).unwrap(),
        stream_bytes
    );

    // 6. Many large files (>= slots) fall back to Mode 0 cleanly.
    let (acceptor, task) = accept_raw_connection(true).await;
    let sender = Node::start(NodeOptions {
        striped: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link_many = acceptor.link(Mode::Push, None).await;
    let many_items: Vec<Outgoing> = (0..4)
        .map(|i| {
            let p = dir.path().join(format!("m{i}.bin"));
            std::fs::write(&p, &big_data[..4 * STRIPE_UNIT as usize]).unwrap();
            v2::from_paths(&[p]).unwrap().items.remove(0)
        })
        .collect();
    let send_task = tokio::spawn(async move { send_v2(&sender, &link_many, many_items).await });
    let (conn, _stream0, mut csend, mut crecv, _) = task.await.unwrap();
    let mut frames = Frames::default();
    let offer = match read_frame(&mut crecv, &mut frames).await {
        Message::Offer(o) => o,
        other => panic!("expected offer, got {other:?}"),
    };
    let wants: Vec<_> = offer
        .items
        .iter()
        .map(|i| AcceptItem::whole(&i.id))
        .collect();
    write_frame(
        &mut csend,
        &Message::Accept(v2::Accept::new(&offer.transfer_id, wants)),
    )
    .await;
    for _ in 0..4 {
        let mut uni = conn.accept_uni().await.unwrap();
        let raw = uni
            .read_to_end(4 * STRIPE_UNIT as usize + 256)
            .await
            .unwrap();
        let (hdr, _) = DataHeader::parse(&raw).unwrap().unwrap();
        assert_eq!(
            hdr.mode,
            DataMode::Whole,
            "4 large files with 4 slots must stay mode 0"
        );
    }
    let results: Vec<_> = offer
        .items
        .iter()
        .map(|i| peerdrop::wire::ItemResult::new(&i.id, Status::Saved))
        .collect();
    write_frame(
        &mut csend,
        &Message::Complete(v2::Complete::new(&offer.transfer_id, results)),
    )
    .await;
    assert!(send_task.await.unwrap().arrived());
    acceptor.close().await;

    recv_on.node.close().await;
    recv_off.node.close().await;
}

#[tokio::test]
async fn fetch_with_striped_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let data = noise(5 * STRIPE_UNIT as usize + 555);
    let file = dir.path().join("share.bin");
    std::fs::write(&file, &data).unwrap();

    struct Sharer {
        state: Arc<State>,
        file: std::path::PathBuf,
    }
    impl Host for Sharer {
        fn state(&self) -> &Arc<State> {
            &self.state
        }
        fn profile(&self, _: &str, _: bool) -> Option<Profile> {
            None
        }
        fn incoming(&self, _: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
            Box::pin(async { Err(DeclineReason::Unauthorized) })
        }
        fn received(&self, _: ReceiveReport) {}
        fn share(
            &self,
            _: String,
            _: Option<peerdrop::token::Token>,
        ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
            let p = self.file.clone();
            Box::pin(async move { Ok(v2::from_paths(&[p]).unwrap().items) })
        }
    }

    let sharer_state = Arc::new(State::new(
        Files::open(dir.path().join("sharer-state")).unwrap(),
    ));
    let sharer_node = Node::start(NodeOptions {
        striped: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let host = Arc::new(Sharer {
        state: sharer_state,
        file,
    });
    let serving = {
        let n = sharer_node.clone();
        let h = host.clone();
        tokio::spawn(async move { n.serve(h).await })
    };
    let link = sharer_node.link(Mode::Pull, None).await;

    let inbox = dir.path().join("fetch-inbox");
    let fetch_state = Arc::new(State::new(
        Files::open(dir.path().join("fetch-home")).unwrap(),
    ));
    let fetcher = Node::start(NodeOptions {
        striped: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let session = fetcher
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let folder = Folder::open(&inbox, FolderOptions::default()).unwrap();
    let report = session
        .fetch(
            &fetch_state,
            None,
            peerdrop::FetchOptions::default(),
            move |offer: Incoming| {
                let dest: Box<dyn peerdrop::Destination> =
                    Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
                let items = offer.items;
                Box::pin(async move { Ok((items, dest)) })
            },
        )
        .await
        .unwrap();
    assert!(report.arrived(), "{report:?}");
    assert_eq!(std::fs::read(inbox.join("share.bin")).unwrap(), data);
    serving.abort();
    sharer_node.close().await;
    fetcher.close().await;
}

/// §7 Vector 1: mode = 3 without `x-striped` negotiated -> protocol error (code 1),
/// both in persistent (`multi_transfer`) and single-transfer sessions.
#[tokio::test]
async fn unnegotiated_mode_3_is_protocol_error() {
    let recv_on = striped_receiver(true).await;
    for caps in [
        &[MULTI_TRANSFER, BAO_RANGES, PAUSE][..],
        &[BAO_RANGES, PAUSE][..],
    ] {
        let mut raw = Raw::dial(&recv_on, caps).await;
        if caps.contains(&MULTI_TRANSFER) {
            raw.open_operation().await;
        }
        raw.offer_and_accept("unneg", vec![file_item("1", "a.bin", 10, None)])
            .await;
        raw.send_stripe_bytes("unneg", "1", 0, b"0123456789").await;
        raw.expect_protocol_error().await;
    }
    recv_on.node.close().await;
}

/// §7 Vector 2: bad mode = 3 headers -> protocol error (code 1) even when
/// `x-striped` IS negotiated.
#[tokio::test]
async fn bad_mode_3_headers_are_protocol_error() {
    let recv_on = striped_receiver(true).await;
    let base = DataHeader {
        mode: DataMode::Striped,
        zstd: false,
        transfer_id: "badhdr".into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(10),
    };
    let mut bad_flag1 = base.encode();
    bad_flag1[5] = 1;
    let mut bad_flag2 = base.encode();
    bad_flag2[5] = 2;
    let bad_zero = DataHeader {
        body_len: Some(0),
        ..base.clone()
    }
    .encode();
    let bad_unknown = DataHeader {
        body_len: None,
        ..base.clone()
    }
    .encode();
    let bad_overflow = DataHeader {
        offset: (1u64 << 53) - 1,
        body_len: Some(1),
        ..base
    }
    .encode();

    for (name, bytes) in [
        ("flags=1", bad_flag1),
        ("flags=2", bad_flag2),
        ("body_len=0", bad_zero),
        ("body_len=UNKNOWN", bad_unknown),
        ("overflow", bad_overflow),
    ] {
        let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
        raw.open_operation().await;
        raw.offer_and_accept("badhdr", vec![file_item("1", "a.bin", 10, None)])
            .await;
        let _keep = raw.send_raw_stream(&bytes).await;
        raw.expect_protocol_error().await;
        let _ = name;
    }
    recv_on.node.close().await;
}

/// §7 Vectors 3 & 4: out-of-bounds, unaligned middle, and overlapping stripes
/// are stopped with code 0 without modifying verified bytes, and valid stripes
/// still commit cleanly.
#[tokio::test]
async fn oob_unaligned_and_overlapping_stripes_are_stopped_cleanly() {
    let recv_on = striped_receiver(true).await;
    let data = noise(2 * STRIPE_UNIT as usize + 500);
    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "guards";
    raw.offer_and_accept(tid, vec![file_item("1", "g.bin", data.len() as u64, None)])
        .await;

    raw.send_stripe_bytes(tid, "1", 2 * STRIPE_UNIT, &[0u8; 600])
        .await;
    raw.send_stripe_bytes(tid, "1", STRIPE_UNIT + 17, &[0u8; 100])
        .await;
    raw.send_stripe_bytes(tid, "1", 0, &data[..STRIPE_UNIT as usize])
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    raw.send_stripe_bytes(tid, "1", 0, &vec![0xFFu8; STRIPE_UNIT as usize])
        .await;
    raw.send_stripe_bytes(
        tid,
        "1",
        STRIPE_UNIT,
        &data[STRIPE_UNIT as usize..2 * STRIPE_UNIT as usize],
    )
    .await;
    raw.send_stripe_bytes(tid, "1", 2 * STRIPE_UNIT, &data[2 * STRIPE_UNIT as usize..])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        3,
        whole_digest(&data),
    )))
    .await;
    let complete = raw.wait_complete().await;
    assert_eq!(complete.items[0].status, Status::Saved, "{complete:?}");
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("g.bin")).unwrap(),
        data
    );
    recv_on.node.close().await;
}

/// §7 Vector 5: swapped stripe payloads trigger `x-stripe_retry`; valid retry
/// saves cleanly, while >2 bad attempts fail with `hash_mismatch`.
#[tokio::test]
async fn swapped_stripe_triggers_retry_and_exhaustion_fails_hash_mismatch() {
    let recv_on = striped_receiver(true).await;
    let data = noise(2 * STRIPE_UNIT as usize);
    let s0 = &data[..STRIPE_UNIT as usize];
    let s1 = &data[STRIPE_UNIT as usize..];

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "swap-recover";
    raw.offer_and_accept(tid, vec![file_item("1", "s.bin", data.len() as u64, None)])
        .await;
    let mut out = raw.conn.open_uni().await.unwrap();
    let hdr = DataHeader {
        mode: DataMode::Striped,
        zstd: false,
        transfer_id: tid.into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(STRIPE_UNIT),
    };
    out.write_all(&hdr.encode()).await.unwrap();
    out.write_all(s1).await.unwrap();
    out.write_all(
        stripe_hasher(STRIPE_UNIT, STRIPE_UNIT)
            .update(s1)
            .finalize()
            .as_bytes(),
    )
    .await
    .unwrap();
    out.finish().unwrap();

    let retry = raw.wait_retry().await;
    assert_eq!(retry.stripes, vec![(0, STRIPE_UNIT)]);
    raw.send_stripe_bytes(tid, "1", 0, s0).await;
    raw.send_stripe_bytes(tid, "1", STRIPE_UNIT, s1).await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        2,
        whole_digest(&data),
    )))
    .await;
    let complete = raw.wait_complete().await;
    assert_eq!(complete.items[0].status, Status::Saved);
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("s.bin")).unwrap(),
        data
    );

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "swap-fail";
    raw.offer_and_accept(
        tid,
        vec![file_item("1", "bad.bin", data.len() as u64, None)],
    )
    .await;
    for attempt in 0..3 {
        let mut bad_s0 = s0.to_vec();
        bad_s0[0] ^= 1;
        let mut out = raw.conn.open_uni().await.unwrap();
        let hdr = DataHeader {
            mode: DataMode::Striped,
            zstd: false,
            transfer_id: tid.into(),
            item_id: "1".into(),
            offset: 0,
            body_len: Some(STRIPE_UNIT),
        };
        out.write_all(&hdr.encode()).await.unwrap();
        out.write_all(&bad_s0).await.unwrap();
        out.write_all(
            stripe_hasher(0, STRIPE_UNIT)
                .update(s0)
                .finalize()
                .as_bytes(),
        )
        .await
        .unwrap();
        out.finish().unwrap();
        if attempt < 2 {
            let _ = raw.wait_retry().await;
        }
    }
    let complete = raw.wait_complete().await;
    assert_eq!(complete.items[0].status, Status::Failed);
    assert_eq!(complete.items[0].reason, Some(FailReason::HashMismatch));
    assert!(partials(&recv_on.host.inbox).is_empty());
    recv_on.node.close().await;
}

/// §7 Vector 6: truncated stripe and trailing byte after trailer trigger retry
/// and settle as `not_received` after exhausting retries.
#[tokio::test]
async fn truncated_and_trailing_byte_stripes_retry_then_fail() {
    let recv_on = striped_receiver(true).await;
    let data = noise(STRIPE_UNIT as usize);

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "trunc";
    raw.offer_and_accept(tid, vec![file_item("1", "t.bin", data.len() as u64, None)])
        .await;
    for attempt in 0..3 {
        let mut out = raw.conn.open_uni().await.unwrap();
        let hdr = DataHeader {
            mode: DataMode::Striped,
            zstd: false,
            transfer_id: tid.into(),
            item_id: "1".into(),
            offset: 0,
            body_len: Some(STRIPE_UNIT),
        };
        out.write_all(&hdr.encode()).await.unwrap();
        out.write_all(&data[..1024]).await.unwrap();
        out.finish().unwrap();
        if attempt < 2 {
            let _ = raw.wait_retry().await;
        }
    }
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].reason, Some(FailReason::NotReceived));

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "trail";
    raw.offer_and_accept(tid, vec![file_item("1", "tr.bin", data.len() as u64, None)])
        .await;
    let mut out = raw.conn.open_uni().await.unwrap();
    let hdr = DataHeader {
        mode: DataMode::Striped,
        zstd: false,
        transfer_id: tid.into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(STRIPE_UNIT),
    };
    out.write_all(&hdr.encode()).await.unwrap();
    out.write_all(&data).await.unwrap();
    out.write_all(
        stripe_hasher(0, STRIPE_UNIT)
            .update(&data)
            .finalize()
            .as_bytes(),
    )
    .await
    .unwrap();
    out.write_all(&[0x42]).await.unwrap();
    out.finish().unwrap();
    let _ = raw.wait_retry().await;
    raw.send_stripe_bytes(tid, "1", 0, &data).await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        1,
        whole_digest(&data),
    )))
    .await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].status, Status::Saved);
    recv_on.node.close().await;
}

/// §7 Vector 7: valid stripes with bad `x-stripe_done.blake3` (and mismatched
/// offered `item.blake3`) delete partial and fail with `hash_mismatch`.
#[tokio::test]
async fn bad_whole_file_blake3_deletes_partial_and_fails() {
    let recv_on = striped_receiver(true).await;
    let data = noise(2 * STRIPE_UNIT as usize);
    let wrong = blake3::hash(b"wrong").to_hex().to_string();

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "bad-done";
    raw.offer_and_accept(tid, vec![file_item("1", "b1.bin", data.len() as u64, None)])
        .await;
    raw.send_stripe_bytes(tid, "1", 0, &data[..STRIPE_UNIT as usize])
        .await;
    raw.send_stripe_bytes(tid, "1", STRIPE_UNIT, &data[STRIPE_UNIT as usize..])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid, "1", 0, 2, &wrong,
    )))
    .await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].reason, Some(FailReason::HashMismatch));
    assert!(partials(&recv_on.host.inbox).is_empty());

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "bad-offer";
    raw.offer_and_accept(
        tid,
        vec![file_item("1", "b2.bin", data.len() as u64, Some(wrong))],
    )
    .await;
    raw.send_stripe_bytes(tid, "1", 0, &data[..STRIPE_UNIT as usize])
        .await;
    raw.send_stripe_bytes(tid, "1", STRIPE_UNIT, &data[STRIPE_UNIT as usize..])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        2,
        whole_digest(&data),
    )))
    .await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].reason, Some(FailReason::HashMismatch));
    assert!(partials(&recv_on.host.inbox).is_empty());
    recv_on.node.close().await;
}

/// §7 Vector 8: duplicate `x-stripe_done`, bad `start_offset`, unnegotiated
/// `x-stripe_done`, and Mode 0 / Mode 3 mixing -> control reset code 1 under
/// `multi_transfer`, and connection close code 1 on single-transfer sessions.
#[tokio::test]
async fn invalid_stripe_done_and_cross_mode_mixing() {
    let recv_on = striped_receiver(true).await;
    let data = noise(STRIPE_UNIT as usize);
    let digest = whole_digest(&data);

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "dup-done";
    raw.offer_and_accept(tid, vec![file_item("1", "d.bin", data.len() as u64, None)])
        .await;
    let done = Message::StripeDone(StripeDone::new(tid, "1", 0, 1, &digest));
    raw.say(&done).await;
    raw.say(&done).await;
    raw.expect_control_refused().await;

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "bad-start";
    raw.offer_and_accept(tid, vec![file_item("1", "bs.bin", data.len() as u64, None)])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid, "1", 123, 1, &digest,
    )))
    .await;
    raw.expect_control_refused().await;

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "mix-0-3";
    raw.offer_and_accept(tid, vec![file_item("1", "m.bin", data.len() as u64, None)])
        .await;
    let mut out = raw.conn.open_uni().await.unwrap();
    let hdr = DataHeader {
        mode: DataMode::Whole,
        zstd: false,
        transfer_id: tid.into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(STRIPE_UNIT),
    };
    out.write_all(&hdr.encode()).await.unwrap();
    out.write_all(&data[..1024]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid, "1", 0, 1, &digest,
    )))
    .await;
    raw.expect_control_refused().await;

    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE]).await;
    raw.open_operation().await;
    let tid = "unneg-done";
    raw.offer_and_accept(tid, vec![file_item("1", "u.bin", data.len() as u64, None)])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid, "1", 0, 1, &digest,
    )))
    .await;
    raw.expect_control_refused().await;

    // Single-transfer (no multi_transfer): duplicate x-stripe_done closes the connection with code 1.
    let mut raw = Raw::dial(&recv_on, &[BAO_RANGES, PAUSE, X_STRIPED]).await;
    let tid = "dup-done-single";
    raw.offer_and_accept(tid, vec![file_item("1", "ds.bin", data.len() as u64, None)])
        .await;
    let done = Message::StripeDone(StripeDone::new(tid, "1", 0, 1, &digest));
    raw.say(&done).await;
    raw.say(&done).await;
    raw.expect_protocol_error().await;
    recv_on.node.close().await;
}

/// §7 Vector 9: invalid `x-stripe_retry` (out-of-bounds or >256 total retries)
/// resets the control stream with code 1 under `multi_transfer`, and closes
/// the connection with code 1 on single-transfer sessions.
#[tokio::test]
async fn invalid_stripe_retry_is_protocol_error_on_sender() {
    let dir = tempfile::tempdir().unwrap();
    let len = 4 * STRIPE_UNIT as usize;
    let path = dir.path().join("r.bin");
    std::fs::write(&path, noise(len)).unwrap();

    for (case, multi) in [("oob", true), ("too_many", true), ("oob_single", false)] {
        let (acceptor, task) = accept_raw_connection_mode(true, multi).await;
        let sender = Node::start(NodeOptions {
            striped: true,
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let link = acceptor.link(Mode::Push, None).await;
        let items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
        let send_task = tokio::spawn(async move {
            let report = send_v2(&sender, &link, items).await;
            (report, sender)
        });
        let (conn, _stream0, mut csend, mut crecv, _) = task.await.unwrap();
        let mut frames = Frames::default();
        let offer = match read_frame(&mut crecv, &mut frames).await {
            Message::Offer(o) => o,
            other => panic!("expected offer, got {other:?}"),
        };
        let iid = offer.items[0].id.clone();
        write_frame(
            &mut csend,
            &Message::Accept(v2::Accept::new(
                &offer.transfer_id,
                vec![AcceptItem::whole(&iid)],
            )),
        )
        .await;
        let _ = conn.accept_uni().await.unwrap();
        if case == "too_many" {
            let batch = vec![(0, STRIPE_UNIT)];
            let mut sent = 0;
            while sent <= MAX_TOTAL_RETRIES {
                if send_task.is_finished() {
                    break;
                }
                let req =
                    Message::StripeRetry(StripeRetry::new(&offer.transfer_id, &iid, batch.clone()));
                let _ = csend
                    .write_all(&req.frame(FrameLimits::of(&Limits::OURS)).unwrap())
                    .await;
                sent += 1;
            }
        } else {
            let bad = Message::StripeRetry(StripeRetry::new(
                &offer.transfer_id,
                &iid,
                vec![(len as u64, STRIPE_UNIT)],
            ));
            write_frame(&mut csend, &bad).await;
        }
        if multi {
            expect_stream_refused(&mut crecv).await;
            let (report, sender) = send_task.await.unwrap();
            assert!(
                report.error.is_some(),
                "case={case} expected error in report, got {report:?}"
            );
            sender.close().await;
        } else {
            let (report, sender) = send_task.await.unwrap();
            assert!(
                report.error.is_some(),
                "case={case} expected error in report, got {report:?}"
            );
            let closed = tokio::time::timeout(SOON, conn.closed())
                .await
                .expect("sender should close on invalid retry");
            assert!(
                matches!(
                    closed,
                    iroh::endpoint::ConnectionError::ApplicationClosed(ref c)
                        if c.error_code.into_inner() == 1
                ),
                "case={case} got {closed:?}"
            );
            sender.close().await;
        }
        acceptor.close().await;
    }
}

/// Recovery edge cases:
/// - `x-stripe_done` arriving before any stripe commits cleanly once stripes arrive.
/// - Pause with `[0, 2 MiB)` + hole `[2 MiB, 3 MiB)` + `[3 MiB, 4 MiB)` truncates
///   partial file to `2 MiB` so a later attempt resumes from `2 MiB`.
/// - Unaligned prefix resume (`1.5 MiB`) commits with exact whole-file BLAKE3.
#[tokio::test]
async fn early_done_prefix_resume_and_pause_truncation() {
    let recv_on = striped_receiver(true).await;
    let data = noise(4 * STRIPE_UNIT as usize + 333);

    // 1. Early x-stripe_done before first stripe.
    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "early-done";
    raw.offer_and_accept(tid, vec![file_item("1", "e.bin", data.len() as u64, None)])
        .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid,
        "1",
        0,
        5,
        whole_digest(&data),
    )))
    .await;
    for &(off, len) in &partition(0, data.len() as u64, 4) {
        raw.send_stripe_bytes(tid, "1", off, &data[off as usize..(off + len) as usize])
            .await;
    }
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].status, Status::Saved);
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("e.bin")).unwrap(),
        data
    );

    // 2. Pause with hole [2 MiB, 3 MiB) truncates partial to 2 MiB.
    let mut raw = Raw::dial(&recv_on, &[MULTI_TRANSFER, BAO_RANGES, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid = "hole-pause";
    let did = "hole-delivery";
    let item = file_item("1", "h.bin", data.len() as u64, None);
    raw.say(&Message::Offer(Offer::new(
        tid.into(),
        Some(did.into()),
        vec![item.clone()],
    )))
    .await;
    assert!(matches!(raw.hear().await, Some(Message::Accept(_))));
    raw.send_stripe_bytes(tid, "1", 0, &data[..2 * STRIPE_UNIT as usize])
        .await;
    raw.send_stripe_bytes(
        tid,
        "1",
        3 * STRIPE_UNIT,
        &data[3 * STRIPE_UNIT as usize..4 * STRIPE_UNIT as usize],
    )
    .await;
    common::until("both stripes written", || {
        partial_len(&recv_on.host.inbox).1 == 4 * STRIPE_UNIT
    })
    .await;
    loop {
        match raw.hear().await {
            Some(Message::Progress(p))
                if p.items
                    .as_deref()
                    .into_iter()
                    .flatten()
                    .any(|item| item.id == "1" && item.bytes_done >= 3 * STRIPE_UNIT) =>
            {
                break;
            }
            Some(Message::Progress(_)) => {}
            other => panic!("expected progress >= 3 MiB, got {other:?}"),
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let pause: Message = serde_json::from_value(json!({
        "type": "pause",
        "transfer_id": tid,
        "reason": "user_paused",
    }))
    .unwrap();
    raw.say(&pause).await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].status, Status::Paused);
    assert_eq!(partial_len(&recv_on.host.inbox), (1, 2 * STRIPE_UNIT));

    // Resume the same delivery over striped mode 3.
    raw.open_operation().await;
    let tid2 = "hole-resume";
    raw.say(&Message::Offer(Offer::new(
        tid2.into(),
        Some(did.into()),
        vec![item],
    )))
    .await;
    let accept = loop {
        match raw.hear().await {
            Some(Message::Accept(a)) => break a,
            Some(Message::Progress(_)) => {}
            other => panic!("expected accept, got {other:?}"),
        }
    };
    assert_eq!(accept.items[0].offset, Some(2 * STRIPE_UNIT));
    raw.send_stripe_bytes(
        tid2,
        "1",
        2 * STRIPE_UNIT,
        &data[2 * STRIPE_UNIT as usize..],
    )
    .await;
    raw.say(&Message::StripeDone(StripeDone::new(
        tid2,
        "1",
        2 * STRIPE_UNIT,
        1,
        whole_digest(&data),
    )))
    .await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].status, Status::Saved);
    assert_eq!(
        std::fs::read(recv_on.host.inbox.join("h.bin")).unwrap(),
        data
    );

    // 3. Unaligned prefix resume (1.5 MiB) seeded via a truncated Mode 0 partial.
    let prefix_len = STRIPE_UNIT as usize + STRIPE_UNIT as usize / 2;
    let ua_recv = striped_receiver(true).await;
    let mut raw = Raw::dial(&ua_recv, &[MULTI_TRANSFER, PAUSE, X_STRIPED]).await;
    raw.open_operation().await;
    let tid_m0 = "ua-m0";
    let did_m0 = "ua-del-m0";
    let m0_item = file_item("1", "ua2.bin", data.len() as u64, None);
    raw.say(&Message::Offer(Offer::new(
        tid_m0.into(),
        Some(did_m0.into()),
        vec![m0_item.clone()],
    )))
    .await;
    assert!(matches!(raw.hear().await, Some(Message::Accept(_))));
    let mut out = raw.conn.open_uni().await.unwrap();
    let hdr = DataHeader {
        mode: DataMode::Whole,
        zstd: false,
        transfer_id: tid_m0.into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(data.len() as u64),
    };
    out.write_all(&hdr.encode()).await.unwrap();
    out.write_all(&data[..prefix_len + 32]).await.unwrap();
    let _ = out.finish();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = raw.wait_complete().await;

    assert_eq!(partial_len(&ua_recv.host.inbox), (1, prefix_len as u64));
    raw.open_operation().await;
    let tid_r = "ua-resume";
    raw.say(&Message::Offer(Offer::new(
        tid_r.into(),
        Some(did_m0.into()),
        vec![m0_item],
    )))
    .await;
    let accept = loop {
        match raw.hear().await {
            Some(Message::Accept(a)) => break a,
            Some(Message::Progress(_)) => {}
            other => panic!("expected accept, got {other:?}"),
        }
    };
    let off = accept.items[0].offset.unwrap_or(0);
    assert_eq!(off, prefix_len as u64);
    let resume_spans = partition(off, data.len() as u64, 4);
    for &(s_off, s_len) in &resume_spans {
        raw.send_stripe_bytes(
            tid_r,
            "1",
            s_off,
            &data[s_off as usize..(s_off + s_len) as usize],
        )
        .await;
    }
    raw.say(&Message::StripeDone(StripeDone::new(
        tid_r,
        "1",
        off,
        resume_spans.len() as u64,
        whole_digest(&data),
    )))
    .await;
    let c = raw.wait_complete().await;
    assert_eq!(c.items[0].status, Status::Saved);
    assert_eq!(
        std::fs::read(ua_recv.host.inbox.join("ua2.bin")).unwrap(),
        data
    );
    ua_recv.node.close().await;
    recv_on.node.close().await;
}

/// §4.2: sender detects source modification, ends stream with FIN (not reset),
/// and does NOT send `x-stripe_done`.
#[tokio::test]
async fn sender_source_change_ends_with_fin_and_no_stripe_done() {
    let dir = tempfile::tempdir().unwrap();
    let len = 4 * STRIPE_UNIT as usize;
    let path = dir.path().join("mut.bin");
    std::fs::write(&path, noise(len)).unwrap();

    let (acceptor, task) = accept_raw_connection(true).await;
    let sender = Node::start(NodeOptions {
        striped: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = acceptor.link(Mode::Push, None).await;
    let items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
    let path_for_change = path.clone();
    let send_task = tokio::spawn(async move { send_v2(&sender, &link, items).await });
    let (conn, _stream0, mut csend, mut crecv, _) = task.await.unwrap();
    let mut frames = Frames::default();
    let offer = match read_frame(&mut crecv, &mut frames).await {
        Message::Offer(o) => o,
        other => panic!("expected offer, got {other:?}"),
    };
    let iid = offer.items[0].id.clone();
    std::fs::write(&path_for_change, noise(len - 10)).unwrap();
    write_frame(
        &mut csend,
        &Message::Accept(v2::Accept::new(
            &offer.transfer_id,
            vec![AcceptItem::whole(&iid)],
        )),
    )
    .await;
    let mut uni = conn.accept_uni().await.unwrap();
    let raw = uni
        .read_to_end(4096)
        .await
        .expect("must end with FIN, not reset");
    let (hdr, hdr_len) = DataHeader::parse(&raw).unwrap().unwrap();
    assert_eq!(hdr_len, raw.len(), "short stream must carry no bytes");
    assert_eq!(hdr.item_id, iid);
    let results = vec![peerdrop::wire::ItemResult::failed(
        &iid,
        FailReason::NotReceived,
    )];
    write_frame(
        &mut csend,
        &Message::Complete(v2::Complete::new(&offer.transfer_id, results)),
    )
    .await;
    let report = send_task.await.unwrap();
    assert_eq!(
        report.items[0].end,
        SendEnd::Failed(FailReason::NotReceived)
    );
    acceptor.close().await;
}
