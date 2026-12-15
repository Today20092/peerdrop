//! Compression (v2 §11.5), over loopback: the streams of `compress-v2.json`
//! from a peer that writes its own, a zip bomb that must fail at once in
//! bounded memory, and transfers between two nodes with it on and off.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/process.rs"]
#[allow(dead_code)] // Only the bytes it holds.
mod process;

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use common::{Receiver, SOON, node, noise, partials};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use peerdrop::link::Mode;
use peerdrop::v2::capability::X_COMPRESS_ZSTD;
use peerdrop::v2::{self, Complete, FrameLimits, Frames, Hello, Limits, Message, Offer};
use peerdrop::wire::{FailReason, Item, ItemKind, Status};
use peerdrop::{FolderOptions, Node, NodeOptions, Outgoing, SendOptions, Source, SourceReader};
use serde_json::Value;

#[global_allocator]
static COUNTING: process::Counting = process::Counting;

fn fixture() -> Value {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/compress-v2.json"
    );
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn hex(value: &Value) -> Vec<u8> {
    data_encoding::HEXLOWER
        .decode(value.as_str().unwrap().as_bytes())
        .unwrap()
}

async fn packing(on: bool) -> Receiver {
    let peer = NodeOptions {
        compress: on,
        ..NodeOptions::default()
    };
    Receiver::as_peer(peer, true, FolderOptions::default()).await
}

/// A v2 peer that writes its own messages and streams.
struct Raw {
    node: Node,
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
}

impl Raw {
    async fn dial(receiver: &Receiver, capabilities: &[&str]) -> Self {
        Self::from(node(None).await, receiver, capabilities).await
    }

    /// From `node`, which a receiver may know from an earlier attempt.
    async fn from(node: Node, receiver: &Receiver, capabilities: &[&str]) -> Self {
        let link = receiver.link(Mode::Push, None).await;
        let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for ip in &link.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        let conn = node.endpoint().connect(addr, v2::ALPN).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        let mut raw = Self {
            node,
            conn,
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
        tokio::time::timeout(SOON, next).await.expect("an answer")
    }

    /// Offers item `1` of `size` bytes, and sends `stream` once it is taken.
    /// Returns the offset the receiver asked for.
    async fn offer_and_stream(&mut self, transfer: &str, size: u64, stream: &[u8]) -> u64 {
        let item = v2::Item {
            id: "1".into(),
            kind: v2::ItemKind::File,
            path: "f".into(),
            size: Some(size),
            seekable: None,
            modified_ms: None,
            mime: None,
            blake3: None,
            exec: None,
            target: None,
        };
        let offer = Offer::new(transfer.into(), Some("d".into()), vec![item]);
        self.say(&Message::Offer(offer)).await;
        // A receiver that hashes what it holds tells how far it is first.
        let accept = loop {
            match self.hear().await {
                Some(Message::Accept(accept)) => break accept,
                Some(Message::Progress(_)) => {}
                other => panic!("not accepted: {other:?}"),
            }
        };
        let mut out = self.conn.open_uni().await.unwrap();
        // The receiver may stop it before all of it is there.
        let _ = out.write_all(stream).await;
        let _ = out.finish();
        accept.items[0].offset.unwrap_or(0)
    }

    async fn complete(&mut self) -> Complete {
        loop {
            match self.hear().await {
                Some(Message::Complete(complete)) => return complete,
                Some(Message::Progress(_)) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    /// The code the peer closed the connection with.
    async fn closed(&self) -> u64 {
        let closed = tokio::time::timeout(SOON, self.conn.closed()).await;
        match closed.unwrap() {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => close.error_code.into(),
            other => panic!("{other:?}"),
        }
    }
}

fn result_of(complete: &Complete) -> String {
    let item = &complete.items[0];
    match (item.status, item.reason) {
        (Status::Saved, None) => "saved".into(),
        (Status::Failed, Some(FailReason::NotReceived)) => "not_received".into(),
        (Status::Failed, Some(FailReason::HashMismatch)) => "hash_mismatch".into(),
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn the_packed_streams_of_the_vectors() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();
    let receiver = packing(true).await;
    for case in all["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let size = case["offered_size"].as_u64().unwrap();
        let asked = case["accepted_offset"].as_u64().unwrap();
        let mut sender = node(None).await;
        if asked > 0 {
            // A plain first attempt that ends short leaves the part this case
            // goes on from, less the 32 bytes held back as a trailer.
            let mut first = Raw::from(sender, &receiver, &[X_COMPRESS_ZSTD]).await;
            let header = v2::DataHeader {
                mode: v2::Mode::Whole,
                zstd: false,
                transfer_id: "first".into(),
                item_id: "1".into(),
                offset: 0,
                body_len: Some(size),
            };
            let part = &hex(&case["whole_hex"])[..asked as usize + 32];
            let stream = [&header.encode()[..], part].concat();
            first
                .offer_and_stream(&header.transfer_id, size, &stream)
                .await;
            assert_eq!(result_of(&first.complete().await), "not_received");
            first.conn.close(0u32.into(), b"");
            sender = first.node;
        }
        let mut raw = Raw::from(sender, &receiver, &[X_COMPRESS_ZSTD]).await;
        let offset = raw
            .offer_and_stream(transfer, size, &hex(&case["stream_hex"]))
            .await;
        assert_eq!(offset, asked, "{name}");
        let complete = raw.complete().await;
        assert_eq!(result_of(&complete), case["result"], "{name}");
        if case["result"] == "saved" {
            let saved = receiver.files().into_iter().find(|(path, _)| path == "f");
            assert_eq!(saved.unwrap().1, hex(&case["whole_hex"]), "{name}");
            std::fs::remove_file(receiver.home().join("inbox").join("f")).unwrap();
        }
    }
}

#[tokio::test]
async fn bad_packed_headers_break_the_connection() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();
    let receiver = packing(true).await;
    for case in all["bad_headers"].as_array().unwrap() {
        let mut raw = Raw::dial(&receiver, &[X_COMPRESS_ZSTD]).await;
        raw.offer_and_stream(transfer, 5, &hex(&case["stream_hex"]))
            .await;
        assert_eq!(raw.closed().await, 1, "{}", case["name"]);
    }
}

#[tokio::test]
async fn a_packed_stream_needs_both_peers_to_list_it() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();
    let packs = &all["cases"][0];
    let size = packs["offered_size"].as_u64().unwrap();
    for (on, theirs) in [(true, &[][..]), (false, &[X_COMPRESS_ZSTD][..])] {
        let receiver = packing(on).await;
        let mut raw = Raw::dial(&receiver, theirs).await;
        raw.offer_and_stream(transfer, size, &hex(&packs["stream_hex"]))
            .await;
        assert_eq!(raw.closed().await, 1, "receiver on: {on}");
    }
}

#[tokio::test]
async fn a_packed_stream_cut_short_leaves_nothing_on_disk() {
    let receiver = packing(true).await;
    let mut raw = Raw::dial(&receiver, &[X_COMPRESS_ZSTD]).await;
    let size = 8 << 20;
    let header = v2::DataHeader {
        mode: v2::Mode::Whole,
        zstd: true,
        transfer_id: "t".into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(size),
    };
    // 8 MiB of zeros from 262 bytes, and the frame never ends.
    let mut stream = header.encode();
    let frame = bomb(64);
    stream.extend_from_slice(&frame[..frame.len() - 4]);
    raw.offer_and_stream("t", size, &stream).await;
    assert_eq!(result_of(&raw.complete().await), "not_received");
    let left = partials(&receiver.home().join("inbox"));
    assert!(left.is_empty(), "{left:?}");
    // The next attempt starts from 0.
    raw.conn.close(0u32.into(), b"");
    let mut again = Raw::from(raw.node, &receiver, &[X_COMPRESS_ZSTD]).await;
    assert_eq!(again.offer_and_stream("t2", size, &[]).await, 0);
}

/// A frame of RLE blocks that would make `blocks` times 128 KiB of zeros.
fn bomb(blocks: usize) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, (17 - 10) << 3];
    for n in 0..blocks {
        let last = u32::from(n == blocks - 1);
        frame.extend_from_slice(&((128 * 1024) << 3 | 1 << 1 | last).to_le_bytes()[..3]);
        frame.push(0);
    }
    frame
}

/// The most this process held while `work` ran, sampled.
async fn peak_during<T>(work: impl Future<Output = T>) -> (T, usize) {
    let peak = AtomicUsize::new(process::allocated());
    let watch = async {
        loop {
            peak.fetch_max(process::allocated(), Relaxed);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let done = tokio::select! {
        done = work => done,
        () = watch => unreachable!(),
    };
    (done, peak.load(Relaxed))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zip_bomb_of_4_gib_fails_at_once_in_bounded_memory() {
    let receiver = packing(true).await;
    let mut raw = Raw::dial(&receiver, &[X_COMPRESS_ZSTD]).await;
    let header = v2::DataHeader {
        mode: v2::Mode::Whole,
        zstd: true,
        transfer_id: "t".into(),
        item_id: "1".into(),
        offset: 0,
        body_len: Some(5),
    };
    let mut stream = header.encode();
    stream.extend(bomb(32 * 1024));
    stream.extend_from_slice(blake3::hash(b"hello").as_bytes());
    let before = process::allocated();
    let start = std::time::Instant::now();
    let (complete, peak) = peak_during(async {
        raw.offer_and_stream("t", 5, &stream).await;
        raw.complete().await
    })
    .await;
    assert_eq!(result_of(&complete), "not_received");
    // Unpacking 4 GiB would take seconds; stopping at the sixth byte does not.
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    let held = peak.saturating_sub(before);
    assert!(held < 32 << 20, "held {held} bytes");
}

/// A file of `size` bytes that `bytes` makes, named `name`.
fn file(id: usize, name: &str, bytes: Vec<u8>) -> Outgoing {
    let item = Item {
        id: id.to_string(),
        kind: ItemKind::File,
        path: Some(name.into()),
        size: Some(bytes.len() as u64),
        ..Item::default()
    };
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(std::io::Cursor::new(bytes.clone()));
        Box::pin(async { Ok(reader) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

fn text(len: usize) -> Vec<u8> {
    let line = b"2026-12-15 07:13:00 INFO peerdrop: a line of a log that repeats\n";
    line.iter().copied().cycle().take(len).collect()
}

/// Sends the files to a receiver; returns the bytes the sender's socket sent.
async fn send_all(sender_on: bool, receiver_on: bool, files: Vec<(&str, Vec<u8>)>) -> u64 {
    let receiver = packing(receiver_on).await;
    let options = NodeOptions {
        compress: sender_on,
        ..NodeOptions::default()
    };
    let sender = Node::start(options).await.unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let items = files.iter().enumerate();
    let items = items.map(|(id, (n, b))| file(id, n, b.clone())).collect();
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let report = session
        .send(items, None, SendOptions::default())
        .await
        .unwrap();
    assert!(report.arrived(), "{report:?}");
    let mut got = receiver.files();
    got.sort();
    let mut want: Vec<_> = files.into_iter().map(|(n, b)| (n.to_owned(), b)).collect();
    want.sort();
    assert!(got == want, "the files differ");
    let sent = sender.endpoint().metrics().socket.send_ipv4.get()
        + sender.endpoint().metrics().socket.send_ipv6.get();
    sender.close().await;
    sent
}

#[tokio::test(flavor = "multi_thread")]
async fn files_arrive_whole_with_it_on_off_and_on_one_side() {
    let files = || {
        vec![
            ("log.txt", text(3 << 20)),
            ("noise.bin", noise(1 << 20)),
            ("packed.zip", text(1 << 20)),
            ("empty.txt", Vec::new()),
            ("tiny.txt", b"hi".to_vec()),
        ]
    };
    let both = send_all(true, true, files()).await;
    let off = send_all(false, false, files()).await;
    let one = send_all(true, false, files()).await;
    let other = send_all(false, true, files()).await;
    // log.txt shrinks; noise.bin and the .zip, which is not looked into, do not.
    assert!(both + (2 << 20) < off, "packed {both}, plain {off}");
    for plain in [one, other] {
        assert!(
            plain + (1 << 20) > off,
            "one side only: {plain}, plain {off}"
        );
    }
}
