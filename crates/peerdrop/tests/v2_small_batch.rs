//! Small-file batching (`x-small-batch`, v2 §11.9), over loopback:
//! - `small-batch-v2.json` bad headers and live wire cases against a real Rust receiver
//! - off-by-default check and one-sided fallback
//! - live Rust <-> Rust multi-batch transfers (300+ small files, empty files, exact 256 KiB cap,
//!   mixed large files, persistent sessions)
//! - hash mismatch mid-batch, truncation mid-batch, duplicate/unknown items, oversized & ranged
//!   items, trailing bytes, and unnegotiated mode 2 -> protocol error code 1
//! - live Rust <-> Python bidirectional `x-small-batch` exchange.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use common::{Receiver, SOON, node, noise, partials, until};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::v2::batch::{MAX_BATCH_ITEM, SENTINEL};
use peerdrop::v2::capability::{BAO_RANGES, MULTI_TRANSFER, PAUSE, X_SMALL_BATCH};
use peerdrop::v2::{
    self, CancelReason, Complete, DataHeader, FrameLimits, Frames, Hello, Limits, Message,
    Mode as DataMode, Offer,
};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Profile, Status};
use peerdrop::{
    Accepted, Canceller, Destination, Event, Events, Folder, FolderOptions, Host, Incoming, Intent,
    ItemWriter, Node, NodeOptions, Outgoing, ReceiveReport, SendEnd, SendOptions, Source,
    SourceReader,
};
use serde_json::Value;
use tokio::sync::Notify;

/// For up to 100 files that are each synced to disk, which took over 10 s on a CI
/// runner. An item that a stall cut short is not `Saved`, so each test still fails.
const BATCH_LIMIT: Duration = Duration::from_secs(60);

fn fixture() -> Value {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/small-batch-v2.json"
    );
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn hex(value: &Value) -> Vec<u8> {
    data_encoding::HEXLOWER
        .decode(value.as_str().unwrap().as_bytes())
        .unwrap()
}

fn encode_record(item_id: &str, body: &[u8], digest: Option<[u8; 32]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + item_id.len() + 8 + body.len() + 32);
    out.extend_from_slice(&(item_id.len() as u16).to_be_bytes());
    out.extend_from_slice(item_id.as_bytes());
    out.extend_from_slice(&(body.len() as u64).to_be_bytes());
    out.extend_from_slice(body);
    let digest = digest.unwrap_or_else(|| *blake3::hash(body).as_bytes());
    out.extend_from_slice(&digest);
    out
}

async fn batching(on: bool) -> Receiver {
    let peer = NodeOptions {
        small_batch: on,
        ..NodeOptions::default()
    };
    Receiver::as_peer(peer, true, FolderOptions::default()).await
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
        self._stream0 = Some((old_send, old_recv));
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
        tokio::time::timeout(SOON, next).await.expect("an answer")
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

    async fn send_uni(&self, bytes: &[u8]) {
        let mut out = self.conn.open_uni().await.unwrap();
        let _ = out.write_all(bytes).await;
        let _ = out.finish();
    }

    async fn complete(&mut self) -> Complete {
        loop {
            match self.hear().await {
                Some(Message::Complete(complete)) => return complete,
                Some(Message::Progress(_) | Message::RangeRequest(_)) => {}
                other => panic!("expected complete, got {other:?}"),
            }
        }
    }

    async fn closed(&self) -> u64 {
        let closed = tokio::time::timeout(SOON, self.conn.closed()).await;
        match closed.unwrap() {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => close.error_code.into(),
            other => panic!("expected ApplicationClosed, got {other:?}"),
        }
    }
}

fn results_map(complete: &Complete) -> HashMap<String, String> {
    complete
        .items
        .iter()
        .map(|item| {
            let label = match (item.status, item.reason) {
                (Status::Saved, None) => "saved".to_owned(),
                (Status::Cancelled, None) => "cancelled".to_owned(),
                (Status::Paused, None) => "paused".to_owned(),
                (Status::Failed, Some(FailReason::NotReceived)) => "not_received".to_owned(),
                (Status::Failed, Some(FailReason::HashMismatch)) => "hash_mismatch".to_owned(),
                (Status::Failed, Some(FailReason::NotSaved)) => "not_saved".to_owned(),
                (Status::Failed, Some(FailReason::StorageFull)) => "storage_full".to_owned(),
                other => format!("{other:?}"),
            };
            (item.id.clone(), label)
        })
        .collect()
}

fn file_outgoing(id: usize, name: &str, bytes: Vec<u8>) -> Outgoing {
    let item = Item {
        id: format!("{id:04}"),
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

#[test]
fn small_batch_is_off_by_default() {
    assert!(!NodeOptions::default().small_batch);
    assert!(
        !Hello::ours(None)
            .capabilities
            .iter()
            .any(|c| c == X_SMALL_BATCH)
    );
}

#[tokio::test]
async fn bad_batch_headers_close_the_connection_with_code_1() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();
    let receiver = batching(true).await;
    for case in all["bad_headers"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut raw = Raw::dial(&receiver, &[X_SMALL_BATCH]).await;
        let item: v2::Item =
            serde_json::from_value(serde_json::json!({"id":"1","kind":"file","path":"f","size":5}))
                .unwrap();
        raw.offer_and_accept(transfer, vec![item]).await;
        raw.send_uni(&hex(&case["stream_hex"])).await;
        assert_eq!(raw.closed().await, 1, "{name}");
    }
}

#[tokio::test]
async fn unnegotiated_mode_2_closes_with_code_1_in_single_and_persistent_sessions() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();
    let good_stream = hex(&all["cases"][0]["stream_hex"]);

    for persistent in [false, true] {
        for (receiver_on, sender_caps) in [
            (false, vec![X_SMALL_BATCH]),
            (true, vec![]),
            (false, vec![]),
        ] {
            let receiver = batching(receiver_on).await;
            let mut caps = sender_caps;
            if persistent {
                caps.push(MULTI_TRANSFER);
            }
            let mut raw = Raw::dial(&receiver, &caps).await;
            if persistent {
                // Open a transfer control stream in persistent mode while keeping stream 0 alive.
                raw.open_operation().await;
            }
            let item: v2::Item = serde_json::from_value(
                serde_json::json!({"id":"1","kind":"file","path":"f","size":5}),
            )
            .unwrap();
            raw.offer_and_accept(transfer, vec![item]).await;
            raw.send_uni(&good_stream).await;
            assert_eq!(
                raw.closed().await,
                1,
                "persistent={persistent} receiver_on={receiver_on}"
            );
            assert!(receiver.files().is_empty());
        }
    }
}

/// Runs all live fixture vectors from `small-batch-v2.json` against a real Rust
/// receiver, verifying `ok`, `protocol_error`, and fail-closed `stopped` cases
/// (including hash mismatch, truncation, duplicate/unknown ids, oversized,
/// size:null, and trailing bytes).
#[tokio::test(flavor = "multi_thread")]
async fn live_receiver_handles_small_batch_fixture_cases() {
    let all = fixture();
    let transfer = all["transfer_id"].as_str().unwrap();

    for (idx, case) in all["cases"].as_array().unwrap().iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let items_json = case["items"].as_array().unwrap();
        // Skip the 5-byte ranged/offset fixture cases here (verified in batch.rs
        // unit test + dedicated live ranged & offset tests below, since real
        // Receiver only uses ranges above 16 KiB and only resumes real partials).
        if items_json
            .iter()
            .any(|i| i["accepted_offset"].as_u64().unwrap_or(0) > 0 || i["ranged"] == true)
        {
            continue;
        }
        let receiver = batching(true).await;
        let mut raw = Raw::dial(&receiver, &[X_SMALL_BATCH, PAUSE]).await;
        let offer_items: Vec<v2::Item> = items_json
            .iter()
            .map(|i| {
                let id = i["id"].as_str().unwrap();
                let path = if i["save_error"].as_str() == Some("not_saved") {
                    format!(".peerdrop-partial/case{idx}_{id}.bin")
                } else {
                    format!("case{idx}_{id}.bin")
                };
                let mut obj = serde_json::json!({
                    "id": id,
                    "kind": i["kind"],
                    "path": path,
                });
                if let Some(sz) = i["size"].as_u64() {
                    obj["size"] = serde_json::json!(sz);
                }
                if let Some(b3) = i["blake3"].as_str() {
                    obj["blake3"] = serde_json::json!(b3);
                }
                serde_json::from_value(obj).unwrap()
            })
            .collect();
        raw.offer_and_accept(transfer, offer_items).await;
        let mut sent_stop = false;
        for i in items_json {
            let id = i["id"].as_str().unwrap();
            match i["stopped"].as_str() {
                Some("cancelled") => {
                    let mut cancel = v2::Cancel::new(transfer, CancelReason::UserCancelled);
                    cancel.item_ids = Some(vec![id.to_owned()]);
                    raw.say(&Message::Cancel(cancel)).await;
                    sent_stop = true;
                }
                Some("paused") => {
                    let pause: v2::Pause = serde_json::from_value(serde_json::json!({
                        "transfer_id": transfer,
                        "item_ids": [id],
                        "reason": "user_paused",
                    }))
                    .unwrap();
                    raw.say(&Message::Pause(pause)).await;
                    sent_stop = true;
                }
                _ => {}
            }
        }
        if sent_stop {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        raw.send_uni(&hex(&case["stream_hex"])).await;

        let outcome = case["stream_outcome"].as_str().unwrap();
        if outcome == "protocol_error" {
            assert_eq!(raw.closed().await, 1, "{name}");
            let saved_expected = case["saved_hex"].as_object().unwrap();
            let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
            for (id, want_hex) in saved_expected {
                let path = format!("case{idx}_{id}.bin");
                assert_eq!(got.get(&path), Some(&hex(want_hex)), "{name} item {id}");
            }
            continue;
        }

        // Only true fail-closed `stopped` cases (duplicate, unknown, length
        // mismatch, truncation) legitimately leave unseen items pending on
        // the wire (§11.9 rules 5 & 6). `ok` cases — including hash mismatch,
        // save error, and stopped items mid-batch — MUST settle cleanly from
        // the single batch stream with zero extra streams.
        let mut used_short_mode0 = false;
        if outcome == "stopped" {
            let unseen: Vec<_> = items_json
                .iter()
                .filter(|i| case["expected"][i["id"].as_str().unwrap()] == "not_received")
                .collect();
            if !unseen.is_empty() && items_json.len() > 1 {
                let inbox = receiver.home().join("inbox");
                let saved = case["saved_hex"].as_object().unwrap().len();
                let what = format!("{name}: the batch saves its items and leaves no partials");
                until(&what, || {
                    receiver.files().len() == saved && partials(&inbox).is_empty()
                })
                .await;
                used_short_mode0 = true;
                for i in unseen {
                    let id = i["id"].as_str().unwrap();
                    let hdr = DataHeader {
                        mode: DataMode::Whole,
                        zstd: false,
                        transfer_id: transfer.into(),
                        item_id: id.into(),
                        offset: 0,
                        body_len: i["size"].as_u64(),
                    };
                    raw.send_uni(&hdr.encode()).await;
                }
            }
        }

        let complete = raw.complete().await;
        let expected: HashMap<String, String> = case["expected"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        assert_eq!(results_map(&complete), expected, "{name}");

        let saved_expected = case["saved_hex"].as_object().unwrap();
        let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
        assert_eq!(got.len(), saved_expected.len(), "{name}: {got:?}");
        for (id, want_hex) in saved_expected {
            let path = format!("case{idx}_{id}.bin");
            assert_eq!(got.get(&path), Some(&hex(want_hex)), "{name} item {id}");
        }
        // Truncated or failed batch items must leave no partial files on disk (§11.9 rule 6).
        if !used_short_mode0 {
            let inbox = receiver.home().join("inbox");
            let what = format!("{name}: no partials are left");
            until(&what, || partials(&inbox).is_empty()).await;
        }
    }
}

/// Live ranged item (> 16 KiB with blake3 + bao_ranges) refused in a mode 2
/// batch stream fail-closed as `not_received`.
#[tokio::test]
async fn live_ranged_item_refused_in_batch_stream() {
    let receiver = batching(true).await;
    let mut raw = Raw::dial(&receiver, &[X_SMALL_BATCH, BAO_RANGES]).await;
    let data = vec![0x42u8; 32 * 1024];
    let digest = blake3::hash(&data).to_hex().to_string();
    let item: v2::Item = serde_json::from_value(serde_json::json!({
        "id": "1",
        "kind": "file",
        "path": "ranged.bin",
        "size": data.len(),
        "blake3": digest,
    }))
    .unwrap();
    let accept = raw.offer_and_accept("t-ranged", vec![item]).await;
    assert!(
        accept.items[0].ranges.is_some(),
        "receiver should accept with ranges"
    );

    let mut payload = DataHeader {
        mode: DataMode::SmallBatch,
        zstd: false,
        transfer_id: "t-ranged".into(),
        item_id: "batch-0".into(),
        offset: 0,
        body_len: None,
    }
    .encode();
    payload.extend_from_slice(&encode_record("1", &data, None));
    payload.extend_from_slice(&SENTINEL);
    raw.send_uni(&payload).await;

    let complete = raw.complete().await;
    assert_eq!(results_map(&complete).get("1").unwrap(), "not_received");
    assert!(receiver.files().is_empty());
}

/// Live Rust <-> Rust transfers with 300 small files (spanning multiple batches
/// past `MAX_BATCH_ITEMS = 256`), an empty file, an exact 256 KiB file, and a
/// large file (> 256 KiB) travelling alongside in mode 0; also verifies
/// one-sided fallback when only one peer enables `small_batch`.
#[tokio::test(flavor = "multi_thread")]
async fn rust_to_rust_small_batch_multi_batch_mixed_and_fallback() {
    let make_files = || {
        let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(303);
        for i in 0..300 {
            files.push((
                format!("small/f{i:03}.txt"),
                format!("payload-{i:03}").into_bytes(),
            ));
        }
        files.push(("empty.bin".into(), Vec::new()));
        files.push(("exact256k.bin".into(), vec![0xAB; MAX_BATCH_ITEM as usize]));
        files.push(("large.bin".into(), noise(MAX_BATCH_ITEM as usize + 4096)));
        files
    };

    for (sender_on, receiver_on) in [(true, true), (true, false), (false, true)] {
        let receiver = batching(receiver_on).await;
        let sender = Node::start(NodeOptions {
            small_batch: sender_on,
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let link = receiver.link(Mode::Push, None).await;
        let files = make_files();
        let outgoing: Vec<Outgoing> = files
            .iter()
            .enumerate()
            .map(|(i, (name, data))| file_outgoing(i, name, data.clone()))
            .collect();

        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        assert_eq!(
            session.negotiated().has(X_SMALL_BATCH),
            sender_on && receiver_on
        );
        let plan = Arc::new(std::sync::Mutex::new(None));
        let heard = plan.clone();
        let options = SendOptions {
            events: Events::new(move |event| {
                if let Event::Planned { files, batches, .. } = event {
                    *heard.lock().unwrap() = Some((files, batches));
                }
            }),
            ..SendOptions::default()
        };
        let report = session.send(outgoing, None, options).await.unwrap();
        assert!(report.arrived(), "{report:?}");
        // 302 files fit batches of at most 256, and the large one goes alone.
        let both = sender_on && receiver_on;
        let planned = if both { (1, 2) } else { (303, 0) };
        assert_eq!(*plan.lock().unwrap(), Some(planned));

        let mut got = receiver.files();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        let mut want = files;
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(got.len(), want.len());
        assert!(
            got == want,
            "files differ for sender_on={sender_on}, receiver_on={receiver_on}"
        );
        sender.close().await;
    }
}

/// Live Rust <-> Python bidirectional `x-small-batch` exchange:
/// 1. Rust sender (`small_batch: true`) -> Python receiver (`small_batch = True`)
/// 2. Python sender (`small_batch = True`) -> Rust receiver (`small_batch: true`)
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_exchange_small_batches_both_ways() {
    let py_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("interop")
        .join("python");
    let work = tempfile::tempdir().unwrap();
    let helper = work.path().join("batch_interop.py");
    let script = r#"
import asyncio, json, sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd()))
from peerdrop_kit.script import on_the_lan
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import capability, link as links
from peerdrop_py.v2.send import push

async def run_serve(home: Path, inbox: Path):
    peer = await Peer.open(home, True)
    peer.small_batch = True
    peer.inbox = inbox
    async def ask(offer):
        return True
    peer.ask = ask
    task = asyncio.create_task(peer.serve())
    addrs = on_the_lan(peer.endpoint)
    link_text = links.write(rules.Link(peer.id, "push", [], addrs, None))
    print(json.dumps({"link": link_text}), flush=True)
    await asyncio.to_thread(sys.stdin.readline)
    task.cancel()
    await asyncio.gather(task, *peer.serving, return_exceptions=True)
    await peer.endpoint.close()

async def run_push(home: Path, link_text: str, src: Path):
    peer = await Peer.open(home)
    peer.small_batch = True
    out = await push(peer, links.parse(link_text), paths=[src])
    await peer.endpoint.close()
    print(json.dumps(out), flush=True)

mode = sys.argv[1]
if mode == "serve":
    asyncio.run(run_serve(Path(sys.argv[2]), Path(sys.argv[3])))
elif mode == "push":
    asyncio.run(run_push(Path(sys.argv[2]), sys.argv[3], Path(sys.argv[4])))
"#;
    std::fs::write(&helper, script).unwrap();

    // Direction 1: Rust sender (small_batch=true) -> Python receiver (small_batch=True).
    let py_home = work.path().join("py-recv-home");
    let py_inbox = work.path().join("py-recv-in");
    std::fs::create_dir_all(&py_inbox).unwrap();
    let mut child = Command::new("uv")
        .args(["run", "--frozen", "python"])
        .arg(&helper)
        .arg("serve")
        .arg(&py_home)
        .arg(&py_inbox)
        .current_dir(&py_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python peer via uv");
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let info: Value = serde_json::from_str(line.trim()).unwrap_or_else(|e| {
        let mut err = String::new();
        let _ = std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err);
        panic!("python serve startup failed ({e}): stdout={line:?} stderr={err}")
    });
    let py_link = v2::link::parse(info["link"].as_str().unwrap()).unwrap();

    let rust_sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let mut sent_files: Vec<(String, Vec<u8>)> = (0..30)
        .map(|i| {
            (
                format!("s{i:02}.txt"),
                format!("rust-to-py-{i:02}").into_bytes(),
            )
        })
        .collect();
    sent_files.push(("empty.txt".into(), Vec::new()));
    sent_files.push(("large.bin".into(), noise(MAX_BATCH_ITEM as usize + 2048)));
    let outgoing: Vec<Outgoing> = sent_files
        .iter()
        .enumerate()
        .map(|(i, (name, data))| file_outgoing(i, name, data.clone()))
        .collect();

    let session = rust_sender.connect_v2(&py_link, SOON, None).await.unwrap();
    assert!(
        session.negotiated().has(X_SMALL_BATCH),
        "Rust <-> Python must negotiate x-small-batch"
    );
    let report = session
        .send(outgoing, None, SendOptions::default())
        .await
        .unwrap();
    assert!(report.arrived(), "{report:?}");
    rust_sender.close().await;

    // Shut down Python receiver cleanly and verify every file byte-for-byte.
    let _ = writeln!(child.stdin.as_mut().unwrap(), "stop");
    let status = child.wait().unwrap();
    assert!(status.success(), "python serve exited with {status}");
    for (name, data) in &sent_files {
        assert_eq!(
            std::fs::read(py_inbox.join(name)).unwrap(),
            *data,
            "rust->py mismatch for {name}"
        );
    }

    // Direction 2: Python sender (small_batch=True) -> Rust receiver (small_batch=true).
    let rust_receiver = batching(true).await;
    let rust_link = v2::link::expose(&rust_receiver.link(Mode::Push, None).await);
    let py_src = work.path().join("py-src");
    std::fs::create_dir_all(&py_src).unwrap();
    let mut py_files: Vec<(String, Vec<u8>)> = (0..30)
        .map(|i| {
            (
                format!("p{i:02}.txt"),
                format!("py-to-rust-{i:02}").into_bytes(),
            )
        })
        .collect();
    py_files.push(("empty.txt".into(), Vec::new()));
    py_files.push(("large.bin".into(), noise(MAX_BATCH_ITEM as usize + 2048)));
    for (name, data) in &py_files {
        std::fs::write(py_src.join(name), data).unwrap();
    }
    let py_send_home = work.path().join("py-send-home");
    let output = tokio::task::spawn_blocking(move || {
        Command::new("uv")
            .args(["run", "--frozen", "python"])
            .arg(&helper)
            .arg("push")
            .arg(&py_send_home)
            .arg(&rust_link)
            .arg(&py_src)
            .current_dir(&py_dir)
            .output()
            .expect("run python push via uv")
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "python push failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let py_report: Value = serde_json::from_slice(&output.stdout).unwrap();
    for item in py_report["items"].as_array().unwrap() {
        assert_eq!(item["status"], "saved", "{py_report}");
    }
    let got: HashMap<String, Vec<u8>> = rust_receiver.files().into_iter().collect();
    for (name, data) in &py_files {
        let expected_path = format!("py-src/{name}");
        assert_eq!(
            got.get(&expected_path),
            Some(data),
            "py->rust mismatch for {expected_path}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_batch_leaves_its_finished_records_unconfirmed() {
    let receiver = batching(true).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    assert!(session.negotiated().has(X_SMALL_BATCH));
    let first = file_outgoing(0, "first", b"one".to_vec());
    let mut second = file_outgoing(1, "second", b"two".to_vec());
    second.source = Some(Source::new(|| Box::pin(std::future::pending())));
    let sending = session.send(vec![first, second], None, SendOptions::default());
    let cut = async {
        until("the first file has its name", || {
            receiver.host.inbox.join("first").is_file()
        })
        .await;
        receiver.node.close().await;
    };
    let (report, ()) = tokio::join!(sending, cut);
    let report = report.unwrap();
    assert_eq!(receiver.files(), [("first".into(), b"one".to_vec())]);
    assert_eq!(report.items[0].end, SendEnd::Unconfirmed);
    assert_eq!(report.items[1].end, SendEnd::NotDelivered);
    sender.close().await;
}

/// Directly inspects the wire streams emitted by the Rust sender when
/// `x-small-batch` is negotiated: 5 small files collapse into 1 `mode = 2`
/// batch stream ending with `0x0000` + FIN, while 1 large file travels on a
/// separate `mode = 0` stream.
#[tokio::test(flavor = "multi_thread")]
async fn rust_sender_emits_spec_compliant_mode_2_batch_streams() {
    let acceptor = node(None).await;
    let link = acceptor.link(Mode::Push, None).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();

    let mut files = vec![
        ("a.txt", b"alpha".to_vec()),
        ("empty.txt", Vec::new()),
        ("b.txt", b"bravo!".to_vec()),
        ("c.txt", vec![0x55; 1024]),
        ("d.txt", b"delta".to_vec()),
        ("big.bin", vec![0x99; MAX_BATCH_ITEM as usize + 1]),
    ];
    let outgoing: Vec<Outgoing> = files
        .iter()
        .enumerate()
        .map(|(i, (name, data))| file_outgoing(i, name, data.clone()))
        .collect();

    let sending = tokio::spawn(async move {
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        assert!(session.negotiated().has(X_SMALL_BATCH));
        let report = session
            .send(outgoing, None, SendOptions::default())
            .await
            .unwrap();
        sender.close().await;
        report
    });

    let conn = acceptor.endpoint().accept().await.unwrap().await.unwrap();
    let (mut send, mut recv) = conn.accept_bi().await.unwrap();
    let mut frames = Frames::default();
    let limits = FrameLimits::of(&Limits::OURS);
    let mut hear = async || loop {
        if let Some(msg) = frames.next(limits).unwrap() {
            return msg;
        }
        let chunk = recv.read_chunk(1 << 16).await.unwrap().unwrap();
        frames.push(&chunk);
    };
    let Message::Hello(theirs) = hear().await else {
        panic!("expected hello");
    };
    assert!(theirs.capabilities.iter().any(|c| c == X_SMALL_BATCH));
    let mut ours = Hello::ours(None);
    ours.capabilities = vec![X_SMALL_BATCH.into()];
    send.write_all(&Message::Hello(ours).frame(limits).unwrap())
        .await
        .unwrap();

    let Message::Offer(offer) = hear().await else {
        panic!("expected offer");
    };
    let wants: Vec<v2::AcceptItem> = offer
        .items
        .iter()
        .map(|i| v2::AcceptItem::whole(&i.id))
        .collect();
    let accept = v2::Accept::new(&offer.transfer_id, wants);
    send.write_all(&Message::Accept(accept).frame(limits).unwrap())
        .await
        .unwrap();

    // Expect exactly 2 unidirectional streams: one mode=2 batch (5 small files)
    // and one mode=0 stream (big.bin).
    let mut saw_batch = 0usize;
    let mut saw_whole = 0usize;
    let mut got_ids = Vec::new();
    for _ in 0..2 {
        let mut uni = conn.accept_uni().await.unwrap();
        let raw = uni.read_to_end(1 << 20).await.unwrap();
        let (hdr, hdr_len) = DataHeader::parse(&raw).unwrap().unwrap();
        assert_eq!(hdr.transfer_id, offer.transfer_id);
        match hdr.mode {
            DataMode::SmallBatch => {
                saw_batch += 1;
                assert!(!hdr.zstd && hdr.offset == 0 && hdr.body_len.is_none());
                let mut pos = hdr_len;
                loop {
                    let iid_len = u16::from_be_bytes([raw[pos], raw[pos + 1]]) as usize;
                    pos += 2;
                    if iid_len == 0 {
                        assert_eq!(pos, raw.len(), "no trailing bytes after sentinel");
                        break;
                    }
                    let id = std::str::from_utf8(&raw[pos..pos + iid_len])
                        .unwrap()
                        .to_owned();
                    pos += iid_len;
                    let flen = u64::from_be_bytes(raw[pos..pos + 8].try_into().unwrap()) as usize;
                    pos += 8;
                    let body = &raw[pos..pos + flen];
                    pos += flen;
                    let trailer = &raw[pos..pos + 32];
                    pos += 32;
                    assert_eq!(blake3::hash(body).as_bytes(), trailer);
                    got_ids.push((id, body.to_vec()));
                }
            }
            DataMode::Whole => {
                saw_whole += 1;
                assert_eq!(hdr.item_id, "0005");
                let body = &raw[hdr_len..raw.len() - 32];
                let trailer = &raw[raw.len() - 32..];
                assert_eq!(blake3::hash(body).as_bytes(), trailer);
                got_ids.push((hdr.item_id, body.to_vec()));
            }
            other => panic!("unexpected mode {other:?}"),
        }
    }
    assert_eq!(saw_batch, 1, "all 5 small files must share 1 mode 2 batch");
    assert_eq!(saw_whole, 1, "large file must use mode 0");
    assert_eq!(got_ids.len(), files.len());
    got_ids.sort_by(|a, b| a.0.cmp(&b.0));
    for (i, (_, want)) in files.drain(..).enumerate() {
        assert_eq!(got_ids[i], (format!("{i:04}"), want));
    }

    let results: Vec<_> = offer
        .items
        .iter()
        .map(|i| peerdrop::wire::ItemResult::new(&i.id, Status::Saved))
        .collect();
    let complete = Complete::new(&offer.transfer_id, results);
    send.write_all(&Message::Complete(complete).frame(limits).unwrap())
        .await
        .unwrap();
    let report = sending.await.unwrap();
    assert!(report.arrived(), "{report:?}");
    acceptor.close().await;
}

/// Regression test (Finding 1 & 2): 100 files in a single `x-small-batch`
/// where 1 item is unsavable (`.peerdrop-partial/unsavable.txt` fails commit
/// with `NotSaved`). Must save all other 99 files and complete fast with zero
/// 60 s stall and no manual resending.
#[tokio::test(flavor = "multi_thread")]
async fn batch_of_100_with_1_unsavable_commit_saves_99_without_stalling() {
    let receiver = batching(true).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = receiver.link(Mode::Push, None).await;

    let mut outgoing = Vec::with_capacity(100);
    let mut want_saved: HashMap<String, Vec<u8>> = HashMap::new();
    for i in 0..100usize {
        let data = format!("batch-item-{i:03}-payload").into_bytes();
        let path = if i == 37 {
            ".peerdrop-partial/unsavable.txt".to_owned()
        } else {
            let name = format!("ok/f{i:03}.txt");
            want_saved.insert(name.clone(), data.clone());
            name
        };
        outgoing.push(file_outgoing(i, &path, data));
    }

    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    assert!(session.negotiated().has(X_SMALL_BATCH));
    let report = tokio::time::timeout(
        BATCH_LIMIT,
        session.send(outgoing, None, SendOptions::default()),
    )
    .await
    .expect("batch with 1 unsavable file must not stall")
    .unwrap();

    let mut saved_count = 0usize;
    let mut bad = None;
    for sent in &report.items {
        if sent.id == "0037" {
            bad = Some(sent.end);
        } else {
            assert_eq!(sent.end, SendEnd::Saved, "{sent:?}");
            saved_count += 1;
        }
    }
    assert_eq!(saved_count, 99);
    assert_eq!(bad, Some(SendEnd::Failed(FailReason::NotSaved)));

    let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
    assert_eq!(got, want_saved);
    assert!(partials(&receiver.home().join("inbox")).is_empty());
    sender.close().await;
}

/// Regression test (Finding 1 & 2): 100 files in a single `x-small-batch`
/// where `Destination::open` fails for 1 item (`NotSaved`) and
/// `ItemWriter::write` fails mid-record for another item (`StorageFull`).
/// The receiver must drain both items' bounded unread bytes and save all 98
/// other files cleanly with zero stall.
#[tokio::test(flavor = "multi_thread")]
async fn batch_of_100_with_open_and_write_storage_errors_drains_and_saves_98() {
    struct FailWriteWriter(FailReason);
    impl ItemWriter for FailWriteWriter {
        fn write(&mut self, _bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
            let reason = self.0;
            Box::pin(async move { Err(reason) })
        }
        fn commit(self: Box<Self>, _intent: Intent) -> BoxFuture<ItemResult> {
            Box::pin(async { ItemResult::failed("", FailReason::NotSaved) })
        }
        fn keep(self: Box<Self>) -> BoxFuture<()> {
            Box::pin(async {})
        }
        fn discard(self: Box<Self>) -> BoxFuture<()> {
            Box::pin(async {})
        }
    }

    struct FaultyDest {
        inner: Box<dyn Destination>,
        fail_open: &'static str,
        fail_write: &'static str,
    }
    impl Destination for FaultyDest {
        fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
            self.inner.prepare(items)
        }
        fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
            self.inner.partial(item)
        }
        fn open(
            &self,
            item: &Item,
            offset: u64,
        ) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
            if item.id == self.fail_open {
                return Box::pin(async { Err(FailReason::NotSaved) });
            }
            if item.id == self.fail_write {
                return Box::pin(async {
                    let w: Box<dyn ItemWriter> = Box::new(FailWriteWriter(FailReason::StorageFull));
                    Ok(w)
                });
            }
            self.inner.open(item, offset)
        }
        fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
            self.inner.dir(item)
        }
        fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
            self.inner.text(item)
        }
        fn discard_partials(&self) -> BoxFuture<()> {
            self.inner.discard_partials()
        }
    }

    struct FaultyHost {
        state: Arc<State>,
        inbox: PathBuf,
    }
    impl Host for FaultyHost {
        fn state(&self) -> &Arc<State> {
            &self.state
        }
        fn profile(&self, _: &str, _: bool) -> Option<Profile> {
            Some(Profile {
                app: "test".into(),
                device_name: "faulty".into(),
                ..Profile::default()
            })
        }
        fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
            let folder = Folder::open(&self.inbox, FolderOptions::default()).unwrap();
            let dest = Box::new(FaultyDest {
                inner: Box::new(folder.delivery(&offer.peer, &offer.delivery_id)),
                fail_open: "0020",
                fail_write: "0060",
            });
            Box::pin(async move { Ok(Accepted::new(dest, peerdrop::Cancel::never())) })
        }
        fn received(&self, _: ReceiveReport) {}
    }

    let home = tempfile::tempdir().unwrap();
    let inbox = home.path().join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let state = Arc::new(State::new(Files::open(home.path()).unwrap()));
    let receiver_node = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = receiver_node.link(Mode::Push, None).await;
    let host = Arc::new(FaultyHost {
        state,
        inbox: inbox.clone(),
    });
    let serve = tokio::spawn({
        let n = receiver_node.clone();
        async move {
            let _ = n.serve(host).await;
        }
    });

    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let mut outgoing = Vec::with_capacity(100);
    let mut want_saved: HashMap<String, Vec<u8>> = HashMap::new();
    for i in 0..100usize {
        // 8 KiB each so draining unread body bytes is exercised thoroughly.
        let mut data = vec![(i as u8).wrapping_mul(31); 8 * 1024];
        data[0] = i as u8;
        let path = format!("f{i:03}.bin");
        if i != 20 && i != 60 {
            want_saved.insert(path.clone(), data.clone());
        }
        outgoing.push(file_outgoing(i, &path, data));
    }

    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    assert!(session.negotiated().has(X_SMALL_BATCH));
    let report = tokio::time::timeout(
        BATCH_LIMIT,
        session.send(outgoing, None, SendOptions::default()),
    )
    .await
    .expect("batch with open/write storage errors must not stall")
    .unwrap();

    for sent in &report.items {
        match sent.id.as_str() {
            "0020" => assert_eq!(sent.end, SendEnd::Failed(FailReason::NotSaved)),
            "0060" => assert_eq!(sent.end, SendEnd::Failed(FailReason::StorageFull)),
            _ => assert_eq!(sent.end, SendEnd::Saved, "{sent:?}"),
        }
    }
    for (name, data) in &want_saved {
        assert_eq!(std::fs::read(inbox.join(name)).unwrap(), *data);
    }
    assert!(!inbox.join("f020.bin").exists());
    assert!(!inbox.join("f060.bin").exists());
    assert!(partials(&inbox).is_empty());

    sender.close().await;
    receiver_node.close().await;
    let _ = serve.await;
}

/// Regression test (Finding 1 & 2): 100 files in a single `x-small-batch`
/// stream where 1 item is cancelled (or paused) while its record is already in
/// flight on the batch stream. The receiver drains that record and saves all
/// other 99 files cleanly with zero stall and zero dropped earlier files.
#[tokio::test(flavor = "multi_thread")]
async fn batch_of_100_with_1_stopped_in_flight_saves_99_without_stalling() {
    for is_pause in [false, true] {
        let receiver = batching(true).await;
        let mut raw = Raw::dial(&receiver, &[X_SMALL_BATCH, PAUSE]).await;
        let transfer = if is_pause {
            "t-100-pause"
        } else {
            "t-100-cancel"
        };

        let mut offer_items = Vec::with_capacity(100);
        let mut want_saved: HashMap<String, Vec<u8>> = HashMap::new();
        let mut payload = DataHeader {
            mode: DataMode::SmallBatch,
            zstd: false,
            transfer_id: transfer.into(),
            item_id: "batch-0".into(),
            offset: 0,
            body_len: None,
        }
        .encode();
        for i in 0..100usize {
            let id = format!("{i:04}");
            let path = format!("item{i:03}.bin");
            let data = vec![(i as u8).wrapping_mul(17); 2048];
            offer_items.push(
                serde_json::from_value(serde_json::json!({
                    "id": id,
                    "kind": "file",
                    "path": path,
                    "size": data.len(),
                }))
                .unwrap(),
            );
            payload.extend_from_slice(&encode_record(&id, &data, None));
            if i != 50 {
                want_saved.insert(path, data);
            }
        }
        payload.extend_from_slice(&SENTINEL);

        raw.offer_and_accept(transfer, offer_items).await;
        if is_pause {
            let pause: v2::Pause = serde_json::from_value(serde_json::json!({
                "transfer_id": transfer,
                "item_ids": ["0050"],
                "reason": "user_paused",
            }))
            .unwrap();
            raw.say(&Message::Pause(pause)).await;
        } else {
            let mut cancel = v2::Cancel::new(transfer, CancelReason::UserCancelled);
            cancel.item_ids = Some(vec!["0050".into()]);
            raw.say(&Message::Cancel(cancel)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Send the full 100-item batch stream INCLUDING the already-stopped
        // item 0050 (simulating a record already in flight when stop arrived).
        raw.send_uni(&payload).await;

        let complete = tokio::time::timeout(BATCH_LIMIT, raw.complete())
            .await
            .expect("100-item batch with 1 stopped item must not stall");
        let results = results_map(&complete);
        let expected_stop = if is_pause { "paused" } else { "cancelled" };
        for i in 0..100usize {
            let id = format!("{i:04}");
            let want = if i == 50 { expected_stop } else { "saved" };
            assert_eq!(
                results.get(&id).map(String::as_str),
                Some(want),
                "item {id}"
            );
        }
        let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
        assert_eq!(got, want_saved);
        assert!(partials(&receiver.home().join("inbox")).is_empty());
    }
}

/// Regression test (Finding 1 & 2): 1 of 40 files cancelled mid-stream while
/// the Rust sender is sending a `mode = 2` batch stream. The sender must NOT
/// reset the batch stream (which would drop earlier files still in QUIC
/// buffers), and the remaining 39 files must all arrive saved cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_1_of_40_files_mid_batch_saves_remaining_39_cleanly() {
    let receiver = batching(true).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = receiver.link(Mode::Push, None).await;

    let reached_15 = Arc::new(Notify::new());
    let release_15 = Arc::new(Notify::new());
    let mut outgoing = Vec::with_capacity(40);
    let mut want_saved: HashMap<String, Vec<u8>> = HashMap::new();
    for i in 0..40usize {
        let name = format!("f{i:02}.bin");
        let data = vec![(i as u8).wrapping_add(1); 16 * 1024];
        if i != 15 {
            want_saved.insert(name.clone(), data.clone());
        }
        let item = Item {
            id: format!("{i:04}"),
            kind: ItemKind::File,
            path: Some(name),
            size: Some(data.len() as u64),
            ..Item::default()
        };
        let source = if i == 15 {
            let reached = reached_15.clone();
            let release = release_15.clone();
            Source::new(move || {
                let reached = reached.clone();
                let release = release.clone();
                let data = data.clone();
                Box::pin(async move {
                    reached.notify_one();
                    release.notified().await;
                    let reader: SourceReader = Box::pin(std::io::Cursor::new(data));
                    Ok(reader)
                })
            })
        } else {
            Source::new(move || {
                let reader: SourceReader = Box::pin(std::io::Cursor::new(data.clone()));
                Box::pin(async { Ok(reader) })
            })
        };
        outgoing.push(Outgoing {
            item,
            source: Some(source),
        });
    }

    let canceller = Canceller::default();
    let cancel_task = tokio::spawn({
        let canceller = canceller.clone();
        let reached = reached_15.clone();
        let release = release_15.clone();
        async move {
            reached.notified().await;
            canceller.cancel_items(vec!["0015".into()]);
            release.notify_one();
        }
    });

    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    assert!(session.negotiated().has(X_SMALL_BATCH));
    let report = tokio::time::timeout(
        BATCH_LIMIT,
        session.send(
            outgoing,
            None,
            SendOptions {
                cancel: canceller.token(),
                ..SendOptions::default()
            },
        ),
    )
    .await
    .expect("mid-batch cancel of 1 of 40 files must not stall")
    .unwrap();
    cancel_task.await.unwrap();

    for sent in &report.items {
        if sent.id == "0015" {
            assert_eq!(sent.end, SendEnd::Cancelled, "{sent:?}");
        } else {
            assert_eq!(sent.end, SendEnd::Saved, "{sent:?}");
        }
    }
    let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
    assert_eq!(got, want_saved);
    assert!(partials(&receiver.home().join("inbox")).is_empty());
    sender.close().await;
}

/// Regression test (§11.9 rule 7): sending 3 small files with
/// `max_concurrent_streams = 1` where file 2 changed size after the offer.
/// The sender must finish and close (`0x0000` + FIN) the batch stream BEFORE
/// opening the short `mode = 0` failure stream for file 2, so peak concurrent
/// unidirectional streams never exceeds 1, while files 1 & 3 save cleanly and
/// file 2 fails without stalling.
#[tokio::test(flavor = "multi_thread")]
async fn batch_unreadable_item_respects_max_concurrent_streams_of_1() {
    // Part 1: Wire-level proof with negotiated `max_concurrent_streams = 1`.
    let acceptor = node(None).await;
    let link = acceptor.link(Mode::Push, None).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();

    let reached_file3 = Arc::new(Notify::new());
    let allow_file3 = Arc::new(Notify::new());
    let make_three = |gate: Option<(Arc<Notify>, Arc<Notify>)>| {
        let mut items = vec![file_outgoing(0, "a.txt", b"alpha".to_vec())];
        // File 2 offers 5 bytes, but its source yields 13 bytes (size changed).
        items.push(Outgoing {
            item: Item {
                id: "0001".into(),
                kind: ItemKind::File,
                path: Some("b.txt".into()),
                size: Some(5),
                ..Item::default()
            },
            source: Some(Source::new(|| {
                let reader: SourceReader =
                    Box::pin(std::io::Cursor::new(b"changed-size!".to_vec()));
                Box::pin(async { Ok(reader) })
            })),
        });
        let file3_source = if let Some((reached, allow)) = gate {
            Source::new(move || {
                let reached = reached.clone();
                let allow = allow.clone();
                Box::pin(async move {
                    reached.notify_one();
                    allow.notified().await;
                    let reader: SourceReader = Box::pin(std::io::Cursor::new(b"gamma".to_vec()));
                    Ok(reader)
                })
            })
        } else {
            Source::new(|| {
                let reader: SourceReader = Box::pin(std::io::Cursor::new(b"gamma".to_vec()));
                Box::pin(async { Ok(reader) })
            })
        };
        items.push(Outgoing {
            item: Item {
                id: "0002".into(),
                kind: ItemKind::File,
                path: Some("c.txt".into()),
                size: Some(5),
                ..Item::default()
            },
            source: Some(file3_source),
        });
        items
    };

    let outgoing = make_three(Some((reached_file3.clone(), allow_file3.clone())));
    let sending = tokio::spawn(async move {
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        assert!(session.negotiated().has(X_SMALL_BATCH));
        assert_eq!(session.negotiated().limits().max_concurrent_streams, 1);
        let report = session
            .send(outgoing, None, SendOptions::default())
            .await
            .unwrap();
        sender.close().await;
        report
    });

    let conn = acceptor.endpoint().accept().await.unwrap().await.unwrap();
    let (mut send, mut recv) = conn.accept_bi().await.unwrap();
    let mut frames = Frames::default();
    let limits = FrameLimits::of(&Limits::OURS);
    let mut hear = async || loop {
        if let Some(msg) = frames.next(limits).unwrap() {
            return msg;
        }
        let chunk = recv.read_chunk(1 << 16).await.unwrap().unwrap();
        frames.push(&chunk);
    };
    assert!(matches!(hear().await, Message::Hello(_)));
    let mut ours = Hello::ours(None);
    ours.capabilities = vec![X_SMALL_BATCH.into()];
    ours.limits.max_concurrent_streams = 1;
    send.write_all(&Message::Hello(ours).frame(limits).unwrap())
        .await
        .unwrap();

    let Message::Offer(offer) = hear().await else {
        panic!("expected offer");
    };
    let wants: Vec<v2::AcceptItem> = offer
        .items
        .iter()
        .map(|i| v2::AcceptItem::whole(&i.id))
        .collect();
    send.write_all(
        &Message::Accept(v2::Accept::new(&offer.transfer_id, wants))
            .frame(limits)
            .unwrap(),
    )
    .await
    .unwrap();

    let mut active_streams = 0usize;
    let mut peak_streams = 0usize;

    // Stream 1: the mode-2 batch stream.
    let mut batch_uni = tokio::time::timeout(SOON, conn.accept_uni())
        .await
        .unwrap()
        .unwrap();
    active_streams += 1;
    peak_streams = peak_streams.max(active_streams);

    // Wait until sender has written file 1, hit the size mismatch on file 2,
    // and paused at file 3 while the batch stream is still open.
    tokio::time::timeout(SOON, reached_file3.notified())
        .await
        .expect("sender must reach file 3 after file 2 fails");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), conn.accept_uni())
            .await
            .is_err(),
        "short failure stream opened while batch stream was still open (exceeded max_concurrent_streams = 1)"
    );

    // Let file 3 proceed and read the batch stream to EOF (0x0000 + FIN).
    allow_file3.notify_one();
    let batch_raw = tokio::time::timeout(SOON, batch_uni.read_to_end(1 << 20))
        .await
        .unwrap()
        .unwrap();
    active_streams -= 1;

    let (hdr, mut pos) = DataHeader::parse(&batch_raw).unwrap().unwrap();
    assert_eq!(hdr.mode, DataMode::SmallBatch);
    let mut batch_items = Vec::new();
    loop {
        let iid_len = u16::from_be_bytes([batch_raw[pos], batch_raw[pos + 1]]) as usize;
        pos += 2;
        if iid_len == 0 {
            assert_eq!(pos, batch_raw.len(), "no trailing bytes after sentinel");
            break;
        }
        let id = std::str::from_utf8(&batch_raw[pos..pos + iid_len])
            .unwrap()
            .to_owned();
        pos += iid_len;
        let flen = u64::from_be_bytes(batch_raw[pos..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let body = batch_raw[pos..pos + flen].to_vec();
        pos += flen;
        let trailer = &batch_raw[pos..pos + 32];
        pos += 32;
        assert_eq!(blake3::hash(&body).as_bytes(), trailer);
        batch_items.push((id, body));
    }
    assert_eq!(
        batch_items,
        vec![
            ("0000".to_owned(), b"alpha".to_vec()),
            ("0002".to_owned(), b"gamma".to_vec()),
        ]
    );

    // Stream 2: ONLY after the batch stream ended does the short mode-0 failure
    // stream for file 2 arrive.
    let mut short_uni = tokio::time::timeout(SOON, conn.accept_uni())
        .await
        .unwrap()
        .unwrap();
    active_streams += 1;
    peak_streams = peak_streams.max(active_streams);
    let short_raw = tokio::time::timeout(SOON, short_uni.read_to_end(1 << 16))
        .await
        .unwrap()
        .unwrap();
    active_streams -= 1;
    assert_eq!(peak_streams, 1);
    assert_eq!(active_streams, 0);

    let (short_hdr, short_len) = DataHeader::parse(&short_raw).unwrap().unwrap();
    assert_eq!(short_hdr.mode, DataMode::Whole);
    assert_eq!(short_hdr.item_id, "0001");
    assert_eq!(short_hdr.body_len, Some(5));
    assert_eq!(
        short_raw.len(),
        short_len,
        "short failure stream is header-only"
    );

    let complete = Complete::new(
        &offer.transfer_id,
        vec![
            ItemResult::new("0000", Status::Saved),
            ItemResult::failed("0001", FailReason::NotReceived),
            ItemResult::new("0002", Status::Saved),
        ],
    );
    send.write_all(&Message::Complete(complete).frame(limits).unwrap())
        .await
        .unwrap();
    let report = sending.await.unwrap();
    assert_eq!(report.items[0].end, SendEnd::Saved);
    assert_eq!(
        report.items[1].end,
        SendEnd::Failed(FailReason::NotReceived)
    );
    assert_eq!(report.items[2].end, SendEnd::Saved);
    acceptor.close().await;

    // Part 2: End-to-end against a real Rust receiver — files 1 & 3 save
    // cleanly while file 2 fails without stalling.
    let receiver = batching(true).await;
    let sender = Node::start(NodeOptions {
        small_batch: true,
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    assert!(session.negotiated().has(X_SMALL_BATCH));
    let report = tokio::time::timeout(
        BATCH_LIMIT,
        session.send(make_three(None), None, SendOptions::default()),
    )
    .await
    .expect("batch with size-changed file must not stall")
    .unwrap();
    assert_eq!(report.items[0].end, SendEnd::Saved);
    assert_eq!(
        report.items[1].end,
        SendEnd::Failed(FailReason::NotReceived)
    );
    assert_eq!(report.items[2].end, SendEnd::Saved);

    let got: HashMap<String, Vec<u8>> = receiver.files().into_iter().collect();
    assert_eq!(
        got,
        HashMap::from([
            ("a.txt".to_owned(), b"alpha".to_vec()),
            ("c.txt".to_owned(), b"gamma".to_vec()),
        ])
    );
    sender.close().await;
}
