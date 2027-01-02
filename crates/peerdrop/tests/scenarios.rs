//! Holds this crate to `docs/protocol/fixtures/scenarios.json` and
//! `scenarios-v2.json`: the script plays the other peer, with frames and
//! streams of its own making.
//! `docs/protocol/conformance.md` says what each step means.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bao_tree::io::outboard::PreOrderMemOutboard;
use bao_tree::io::sync::encode_ranges_validated;
use bao_tree::{BlockSize, ChunkNum, ChunkRanges};
use common::{Receiver, SOON, fetch, fetch_v2, node, on_the_lan, partials, profile, routed, until};
use data_encoding::HEXLOWER;
use iroh::endpoint::{Connection, ReadError, RecvStream, SendStream};
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Operation, Policy, Secret, Token};
use peerdrop::v2::{Direction, PathKind, PauseReason, Proof, RoutePolicy};
use peerdrop::wire::{DeclineReason, Profile, Status};
use peerdrop::{
    Canceller, Error, FetchOptions, FolderOptions, Node, ReceiveReport, SendEnd, SendOptions,
    SendReport, from_paths,
};
use serde_json::{Map, Value, json};

#[tokio::test(flavor = "multi_thread")]
async fn every_scenario_goes_as_written() {
    play_all("scenarios.json", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_v2_scenario_goes_as_written() {
    play_all("scenarios-v2.json", true).await;
}

/// `a_sender_pauses_it_all` of `scenarios-v2.json`, where the script answers
/// with `policy`, and `instead` replaces the steps from the person's pause on.
fn paused_it_all(policy: &str, instead: Value) -> Value {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol/fixtures/");
    let text = std::fs::read_to_string(format!("{dir}scenarios-v2.json")).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap();
    let scenarios = all["scenarios"].as_array().unwrap();
    let name = |s: &&Value| s["name"] == "a_sender_pauses_it_all";
    let mut scenario = scenarios.iter().find(name).unwrap().clone();
    let steps = scenario["steps"].as_array_mut().unwrap();
    steps[2]["say"]["route_policy"] = policy.into();
    steps.truncate(5);
    steps.extend(instead.as_array().unwrap().iter().cloned());
    scenario
}

/// A preview that a cancel cuts off is not followed by the cancel (§3.1): the
/// receiver reads slowly, so the sender is in the middle of a long frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_never_lands_inside_a_preview() {
    let chunk = |kind: &[u8], data: &[u8]| {
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend(kind);
        chunk.extend(data);
        chunk.extend([0; 4]);
        chunk
    };
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 2, 8, 0, 0, 0, 0]));
    png.extend(chunk(b"IDAT", &vec![0; 40_960 - png.len() - 12]));
    let request = json!({"type": "x-preview_request", "transfer_id": "t1", "items": ["$i"]});
    // More than the 2 MiB that the stream's window holds.
    let requests = (0..64).map(|_| json!({"on": "a", "say": request}));
    let mut steps = vec![
        json!({"on": "a", "connect": true}),
        json!({"on": "a", "say": {"type": "hello", "protocol": 2, "challenge": "5f".repeat(32), "capabilities": ["token", "fetch", "x-preview"], "limits": {"max_control_bytes": 65536, "max_list_bytes": 2097152, "max_items_per_page": 10000, "max_total_items": 10000, "max_concurrent_streams": 4, "max_path_bytes": 1024}, "route_policy": "auto"}}),
        json!({"on": "a", "hear": {"type": "hello", "protocol": 2, "capabilities": "*", "limits": "*", "route_policy": "auto", "app": null, "app_version": null, "device_name": null, "device_kind": null}}),
        json!({"on": "a", "say": {"type": "fetch", "transfer_id": "t1", "auth": {"$prove": {"token": "token", "operation": "fetch", "transfer_id": "t1"}}}}),
        json!({"on": "a", "hear": {"type": "offer", "transfer_id": "t1", "delivery_id": "$d", "auth": null, "manifest": null, "items": [{"id": "$i", "kind": "file", "path": "p.png", "size": 40_960}]}}),
    ];
    steps.extend(requests);
    steps.extend([
        json!({"revoke": "token"}),
        json!({"on": "a", "no_word_behind_half_a_frame": true}),
    ]);
    let scenario = json!({
        "name": "a_cancel_never_lands_inside_a_preview",
        "role": "acceptor",
        "setup": {
            "tokens": {"token": {"grant": "pull", "target": "album"}},
            "share": {"album": {"files": {"p.png": {"hex": HEXLOWER.encode(&png)}}}},
            "previews": true,
        },
        "steps": steps,
    });
    play(scenario, true).await;
}

/// §5.2 step 3 also holds while a pause waits for its results: the last path
/// that may carry control is gone, so the sender closes at once, and does not
/// wait for the 15 s of its last word.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_lost_during_a_pause_closes_at_once() {
    let steps = json!([
        {"on": "a", "person": "pauses"},
        {"on": "a", "hear": {"type": "pause", "transfer_id": "$t", "reason": "user_paused", "item_ids": null}},
        {"on": "a", "paths": "other_direct"},
        {"on": "a", "closed": 0},
        {"report": {"items": {"huge": "paused"}, "error": Error::NoRoute("the last one was lost").to_string()}},
        {"on": "a", "paths": null},
    ]);
    play(paused_it_all("local_only", steps), true).await;
}

/// §5.2 step 3: file bytes may no longer go, but control may, and `pause` is
/// agreed: the sender pauses everything with `route_policy`.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_payload_path_pauses_everything() {
    let steps = json!([
        {"on": "a", "paths": "public_relay"},
        {"on": "a", "hear": {"type": "pause", "transfer_id": "$t", "reason": "route_policy", "item_ids": null}},
        {"on": "a", "paths": null},
        {"on": "a", "say": {"type": "complete", "transfer_id": "$t", "items": [{"id": "$i", "status": "paused"}]}},
        {"on": "a", "closed": 0},
        {"report": {"items": {"huge": "paused"}, "error": null}},
    ]);
    play(paused_it_all("direct_only", steps), true).await;
}

/// `a_cut_manifest_goes_on_after_a_restart` without the restart: the sender
/// hangs up after three of four pages, and comes again. With `token` it proves
/// one on page 0 of each attempt; without, it is a stranger on this network.
fn cut_manifest(token: bool) -> Value {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol/fixtures/");
    let text = std::fs::read_to_string(format!("{dir}scenarios-v2.json")).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap();
    let scenarios = all["scenarios"].as_array().unwrap();
    let name = |s: &&Value| s["name"] == "a_cut_manifest_goes_on_after_a_restart";
    let base = scenarios.iter().find(name).unwrap()["steps"]
        .as_array()
        .unwrap();
    // The scenario crashes in place of the hang-up.
    let hang_up = [json!({"on": "a", "hang_up": true})];
    let mut steps: Vec<Value> = [&base[..9], &hang_up, &base[10..15]].concat();
    let mut setup = json!({});
    if token {
        setup = json!({"tokens": {"token": {"grant": "push", "target": "in"}}});
        for n in [1, 11] {
            let hello = &mut steps[n]["say"];
            hello["capabilities"]
                .as_array_mut()
                .unwrap()
                .push("token".into());
            hello["challenge"] = "5f".repeat(32).into();
        }
        for n in [3, 13] {
            let t = steps[n]["say"]["transfer_id"].clone();
            let prove = json!({"token": "token", "operation": "offer", "transfer_id": t});
            steps[n]["say"]["auth"] = json!({ "$prove": prove });
        }
    } else {
        // Nothing was kept.
        steps[14]["hear"]["next_item"] = 1.into();
    }
    json!({"name": format!("cut, token: {token}"), "role": "acceptor", "setup": setup, "steps": steps})
}

/// #60: a peer with a token goes on from the pages it sent; a stranger's
/// pages are gone with its connection, so nothing of it stays behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_manifest_is_kept_only_for_a_peer_that_may_send() {
    for token in [true, false] {
        play(cut_manifest(token), true).await;
    }
}

async fn play_all(file: &str, v2: bool) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol/fixtures/");
    let file = format!("{dir}{file}");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let only = std::env::var("SCENARIO").ok();
    let mut waiting = all["scenarios"].as_array().unwrap().clone();
    waiting.retain(|s| only.as_deref().is_none_or(|o| s["name"] == o));
    assert!(!waiting.is_empty());
    let mut running = tokio::task::JoinSet::new();
    let mut failed = Vec::new();
    loop {
        while running.len() < 8
            && let Some(scenario) = waiting.pop()
        {
            running.spawn(async move {
                let name = scenario["name"].as_str().unwrap().to_owned();
                // Its own task, so that one panic does not end them all.
                (name, tokio::spawn(play(scenario, v2)).await.is_ok())
            });
        }
        match running.join_next().await {
            Some(ended) => {
                let (name, fine) = ended.unwrap();
                if !fine {
                    failed.push(name);
                }
            }
            None => break,
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// `docs/protocol/conformance.md` maps each rule to its tests.
#[test]
fn the_guide_names_every_scenario() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let read = |path: &str| std::fs::read_to_string(format!("{root}/{path}")).unwrap();
    let guide = read("docs/protocol/conformance.md");
    let map = guide.split("## Which test proves which rule").nth(1);
    let map = map.unwrap().split("\n## ").next().unwrap();
    let all: Value = serde_json::from_str(&read("docs/protocol/fixtures/scenarios.json")).unwrap();
    let all = all["scenarios"].as_array().unwrap().iter();
    let scenarios: Vec<_> = all.map(|s| s["name"].as_str().unwrap()).collect();
    let sources: String = ["tests/transfer.rs", "tests/scenarios.rs", "src/folder.rs"]
        .into_iter()
        .chain(["src/delivery.rs", "src/wire.rs"])
        .map(|path| read(&format!("crates/peerdrop/{path}")))
        .collect();
    let named: Vec<_> = map.split('`').skip(1).step_by(2).collect();
    for name in named.iter().filter(|n| !n.contains(['.', '/', ':'])) {
        let there = scenarios.contains(name) || sources.contains(&format!("fn {name}("));
        assert!(there, "the guide names {name}, which is not there");
    }
    for name in scenarios {
        assert!(named.contains(&name), "the guide does not name {name}");
    }
}

/// Plays it once more when a reset came in place of the close code (#89): up to
/// noq-proto 1.7.0, one that arrives while a connection drains replaces a code
/// that was not read yet. A wrong code, or a second reset, still fails.
/// Drop this once iroh here has n0-computer/noq#924.
async fn play(scenario: Value, v2: bool) {
    let Err(ended) = tokio::spawn(attempt(scenario.clone(), v2)).await else {
        return;
    };
    let panic = ended.into_panic();
    if panic.is::<CloseLost>() {
        eprintln!("{}: replaying it once", scenario["name"]);
        return attempt(scenario, v2).await;
    }
    std::panic::resume_unwind(panic);
}

/// What a scenario panics with when the connection was reset before its close
/// code was read.
struct CloseLost;

async fn attempt(scenario: Value, v2: bool) {
    let mut script = Script::new(&scenario, v2).await;
    for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        script.at = format!("{} step {n}: {step}", scenario["name"]);
        // At 80 s the last stream races the 60 s data deadline plus
        // 15 s for the last word and 5 s for the connection to close.
        let late = scenario["name"] == "a_sender_that_tells_nothing_new_gets_none"
            && step["stream"]["offset"] == "$offset";
        script.step(step, late).await;
    }
    // Its task would hold its sockets until the last scenario ends, and Windows
    // has only so many.
    if let Some(receiver) = &script.receiver {
        receiver.node.close().await;
    }
}

/// The text, or the bytes of the pattern that docs/protocol/conformance.md gives.
fn content(of: &Value) -> Vec<u8> {
    match (&of["text"], of["pattern"].as_u64()) {
        (Value::String(text), _) => text.clone().into_bytes(),
        (_, Some(len)) => (0..len).map(|i| ((i * 7 + i / 251) % 256) as u8).collect(),
        _ => hex(&of["hex"]),
    }
}

fn hex(text: &Value) -> Vec<u8> {
    let text = text.as_str().unwrap().as_bytes();
    HEXLOWER.decode(text).unwrap()
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// What follows the header of a range (§7.5), as the `bao-tree` crate makes it.
fn range_payload(bytes: &[u8], start: u64, end: u64) -> Vec<u8> {
    let outboard = PreOrderMemOutboard::create(bytes, BlockSize::from_chunk_log(4));
    let ranges = ChunkRanges::from(ChunkNum(start * 16)..ChunkNum(end * 16));
    let mut payload = Vec::new();
    encode_ranges_validated(bytes, &outboard, &ranges, &mut payload).unwrap();
    payload
}

/// One connection of the script's, and its control stream.
struct Wire {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    heard: Vec<u8>,
    /// Streams left open on purpose.
    open: Vec<SendStream>,
    peer: char,
    /// The latest one it was given.
    challenge: Value,
    /// The latest `accept` it was given.
    accepted: Value,
}

impl Wire {
    async fn hear(&mut self) -> Result<Option<Value>, ReadError> {
        loop {
            if let Some((len, rest)) = self.heard.split_at_checked(4) {
                let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
                if rest.len() >= len {
                    let message = serde_json::from_slice(&rest[..len]).unwrap();
                    self.heard.drain(..4 + len);
                    return Ok(Some(message));
                }
            }
            let Some(chunk) = self.recv.read_chunk(1 << 16).await? else {
                return Ok(None);
            };
            self.heard.extend_from_slice(&chunk);
        }
    }
}

/// The implementation, when it is the one that connects.
struct Initiator {
    node: Node,
    script: Node,
    state: Arc<State>,
    dir: tempfile::TempDir,
    run: Option<tokio::task::JoinHandle<Value>>,
    canceller: Canceller,
}

/// The script's own endpoint, on the local network only. Otherwise iroh offers
/// the implementation this PC's VPN address too, and may move the connection
/// there: for a script that says `local_only`, that is the last path lost (§5.2).
async fn script_node(key: Option<[u8; 32]>) -> Node {
    routed(key, RoutePolicy::LocalOnly).await
}

struct Script {
    v2: bool,
    at: String,
    vars: HashMap<String, Value>,
    tokens: HashMap<String, Token>,
    peers: HashMap<char, Node>,
    wires: HashMap<String, Wire>,
    /// The peers that made an offer.
    offered: HashSet<char>,
    /// Transfer ids that already sent a later offer page (§6.5).
    pipelining: HashSet<String>,
    receiver: Option<Receiver>,
    initiator: Option<Initiator>,
}

impl Script {
    async fn new(scenario: &Value, v2: bool) -> Self {
        let setup = &scenario["setup"];
        let mut tokens = HashMap::new();
        for (name, wanted) in setup["tokens"].as_object().into_iter().flatten() {
            let target = wanted["target"].as_str().unwrap().to_owned();
            let grant = match wanted["grant"].as_str().unwrap() {
                "push" => Grant::Push(target),
                _ => Grant::Pull(target),
            };
            let mut token = Token::new(grant, Policy::AutoAccept);
            token.max_uses = wanted["max_uses"].as_u64().map(|n| n as u32);
            token.expires_ms = wanted["expired"].as_bool().map(|_| 1);
            tokens.insert(name.clone(), token);
        }
        let mut script = Self {
            v2,
            at: String::new(),
            vars: HashMap::new(),
            tokens,
            peers: HashMap::new(),
            wires: HashMap::new(),
            offered: HashSet::new(),
            pipelining: HashSet::new(),
            receiver: None,
            initiator: None,
        };
        if scenario["role"] == "initiator" {
            let dir = tempfile::tempdir().unwrap();
            for (name, what) in setup["files"].as_object().into_iter().flatten() {
                std::fs::write(dir.path().join(name), content(what)).unwrap();
            }
            script.initiator = Some(Initiator {
                node: node(None).await,
                script: script_node(None).await,
                state: Arc::new(State::new(Memory::default())),
                dir,
                run: None,
                canceller: Canceller::default(),
            });
            return script;
        }
        let options = FolderOptions {
            max_bytes: setup["max_bytes"].as_u64(),
            ..FolderOptions::default()
        };
        let receiver = Receiver::with(setup["unknown_peers"] != "refuse", options).await;
        for token in script.tokens.values() {
            receiver.host.state.issue(token).unwrap();
        }
        for share in setup["share"].as_object().into_iter().flatten() {
            let mut paths = Vec::new();
            for (name, what) in share.1["files"].as_object().unwrap() {
                let path = receiver.home().join(name);
                std::fs::write(&path, content(what)).unwrap();
                paths.push(path);
            }
            *receiver.host.share.lock().unwrap() = paths;
            *receiver.host.text.lock().unwrap() = share.1["text"].as_str().map(str::to_owned);
        }
        // Not in the fixtures: the experiment of §11.5, turned on here.
        let previews = setup["previews"] == true;
        receiver
            .host
            .previews
            .store(previews, std::sync::atomic::Ordering::Relaxed);
        *receiver.host.takes.lock().unwrap() = setup["takes"].as_array().map(|paths| {
            let paths = paths.iter().map(|path| path.as_str().unwrap().to_owned());
            paths.collect()
        });
        match setup["person"].as_str() {
            Some("waits") => receiver.host.answer.send_replace(None),
            Some("no") => {
                let no = Some(Err(DeclineReason::UserDeclined));
                receiver.host.answer.send_replace(no)
            }
            _ => None,
        };
        script.receiver = Some(receiver);
        script
    }

    fn receiver(&self) -> &Receiver {
        self.receiver.as_ref().unwrap()
    }

    async fn step(&mut self, step: &Value, late: bool) {
        let step = step.as_object().unwrap();
        let on = step.get("on").and_then(Value::as_str).unwrap_or("");
        let (what, with) = step.iter().find(|(key, _)| *key != "on").unwrap();
        match what.as_str() {
            "connect" => self.connect(on).await,
            // Another control stream of `a`, for `a/1`.
            "operation" => {
                let first = &self.wires[on.split('/').next().unwrap()];
                let (conn, challenge) = (first.conn.clone(), first.challenge.clone());
                let stream = async {
                    match with == "opens" {
                        true => conn.open_bi().await,
                        false => conn.accept_bi().await,
                    }
                };
                let stream = tokio::time::timeout(SOON, stream).await;
                let (send, recv) = stream.expect(&self.at).unwrap();
                self.wire(on, conn, send, recv);
                self.wires.get_mut(on).unwrap().challenge = challenge;
            }
            "broken" => {
                let heard = self.hear(on).await;
                assert!(heard.is_none(), "{heard:?} at {}", self.at);
                let recv = &mut self.wires.get_mut(on).unwrap().recv;
                let reset = tokio::time::timeout(SOON, recv.received_reset()).await;
                let code = reset.expect(&self.at).unwrap().map(|c| c.into_inner());
                assert_eq!(code, with.as_u64(), "{}", self.at);
            }
            "say" => {
                let message = self.filled(with, on);
                if message["type"] == "offer" {
                    self.offered.insert(self.wires[on].peer);
                }
                self.say(on, &message).await;
            }
            "hear" => {
                let start = std::time::Instant::now();
                let heard = loop {
                    let want = with["type"].as_str().unwrap();
                    let Some(heard) = self.hear_a(on, want).await else {
                        panic!("the peer hung up at {}", self.at);
                    };
                    // An attempt outlives its connection until its last write
                    // is on disk, so its sender asks again (§3.7). To any
                    // other peer, "active" is a leak.
                    let early = heard["state"] == "active"
                        && with["state"] != "active"
                        && self.offered.contains(&self.wires[on].peer);
                    if !early || start.elapsed() > SOON {
                        break heard;
                    }
                    // Slow enough to stay under the acceptor's message limit.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let id = &heard["delivery_id"];
                    let ask = json!({ "type": "delivery_check", "delivery_id": id });
                    self.say(on, &ask).await;
                };
                // A mismatch deep inside says what came instead.
                if heard["type"] == "offer"
                    && heard["page_index"].as_u64().is_some_and(|p| p > 0)
                    && let Some(tid) = heard["transfer_id"].as_str()
                {
                    self.pipelining.insert(tid.to_owned());
                }
                self.at = format!("{}, heard {heard}", self.at);
                self.compare(with, &heard, on);
            }
            "raw" => {
                let wire = self.wires.get_mut(on).unwrap();
                wire.send.write_all(&hex(with)).await.expect(&self.at);
            }
            "closed" if with.is_number() => {
                let closed = self.wires[on].conn.closed();
                let closed = tokio::time::timeout(SOON * 2, closed).await;
                let closed = closed.expect(&self.at);
                if matches!(closed, iroh::endpoint::ConnectionError::Reset) {
                    eprintln!("a reset hid the close at {}", self.at);
                    std::panic::panic_any(CloseLost);
                }
                let iroh::endpoint::ConnectionError::ApplicationClosed(closed) = closed else {
                    panic!("the connection was lost at {}: {closed:?}", self.at);
                };
                let code = closed.error_code.into_inner();
                assert_eq!(code, with.as_u64().unwrap(), "{}", self.at);
                let mut heard = self.hear(on).await;
                while code == 1
                    && let Some(msg) = &heard
                    && msg["type"] == "offer"
                    && msg["page_index"].as_u64().is_some_and(|p| p > 0)
                    && msg["transfer_id"]
                        .as_str()
                        .is_some_and(|tid| self.pipelining.contains(tid))
                {
                    heard = self.hear(on).await;
                }
                assert!(heard.is_none(), "{heard:?} at {}", self.at);
            }
            "second" => {
                let (mut send, _recv) = self.wires[on].conn.open_bi().await.unwrap();
                send.write_all(&[0]).await.unwrap();
                self.stopped(send, with).await;
            }
            "stopped" => {
                let stream = self.wires.get_mut(on).unwrap().open.pop().unwrap();
                self.stopped(stream, with).await;
            }
            "stop" => {
                let code = with.as_u64().unwrap() as u32;
                let mut stream = self.coming(on).await;
                stream.stop(code.into()).unwrap();
            }
            "change" => {
                let dir = match &self.initiator {
                    Some(initiator) => initiator.dir.path(),
                    None => self.receiver().home(),
                };
                for (name, what) in with.as_object().unwrap() {
                    std::fs::write(dir.join(name), content(what)).unwrap();
                }
            }
            "closed" => {
                let heard = self.hear(on).await;
                assert!(heard.is_none(), "{heard:?} at {}", self.at);
            }
            "refused" => {
                let heard = self.hear(on).await;
                let no = heard
                    .as_ref()
                    .is_none_or(|m| m["type"] == "decline" || m["type"] == "cancel");
                assert!(no, "{heard:?} at {}", self.at);
            }
            "hang_up" => {
                let wire = self.wires.remove(on).unwrap();
                wire.conn.close(0u32.into(), b"");
            }
            "reset" => {
                for mut out in self.wires.get_mut(on).unwrap().open.drain(..) {
                    out.reset(1u32.into()).unwrap();
                }
            }
            "finish" => self.wires.get_mut(on).unwrap().send.finish().unwrap(),
            "stream" => self.stream(on, with, late).await,
            "receive" => self.receive(on, with).await,
            "send_ranges" => self.send_ranges(on, with).await,
            "files" | "has_file" => {
                let wanted: Vec<_> = with.as_object().unwrap().iter().collect();
                let wanted: Vec<_> = wanted
                    .into_iter()
                    .map(|(name, what)| (name.clone(), content(what)))
                    .collect();
                let all = what == "files";
                until(&self.at, || {
                    let have = self.files();
                    wanted.iter().all(|file| have.contains(file))
                        && (!all || have.len() == wanted.len())
                })
                .await;
            }
            // Not in the fixtures: what is left after the last whole message,
            // once the stream ends, holds no other message behind it.
            "no_word_behind_half_a_frame" => {
                // Slowly, so that the sender waits in the middle of a frame.
                let wire = self.wires.get_mut(on).unwrap();
                let mut bytes = std::mem::take(&mut wire.heard);
                while let Ok(Ok(Some(chunk))) =
                    tokio::time::timeout(Duration::from_secs(3), wire.recv.read_chunk(16 * 1024))
                        .await
                {
                    bytes.extend_from_slice(&chunk);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let mut rest = &bytes[..];
                while let Some((len, after)) = rest.split_at_checked(4) {
                    let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
                    let Some((frame, after)) = after.split_at_checked(len) else {
                        break;
                    };
                    let message = serde_json::from_slice::<Value>(frame);
                    assert!(message.is_ok(), "a broken frame at {}", self.at);
                    rest = after;
                }
                let rest = String::from_utf8_lossy(rest);
                assert!(
                    !rest.contains("\"cancel\""),
                    "a cancel in half a frame at {}",
                    self.at
                );
            }
            "file_count" => assert_eq!(self.files().len() as u64, with.as_u64().unwrap()),
            "asked" => {
                let offers = &self.receiver().host.offers;
                let count = with.as_u64().unwrap() as usize;
                until(&self.at, || offers.lock().unwrap().len() == count).await;
            }
            "unfinished" => {
                let inbox = match &self.initiator {
                    Some(initiator) => initiator.dir.path().join("got"),
                    None => self.receiver().host.inbox.clone(),
                };
                let least = with.as_u64().unwrap();
                until(&self.at, || {
                    // A token's folder is in the inbox, with its own partials.
                    let inside = std::fs::read_dir(&inbox).into_iter().flatten().flatten();
                    let folders = inside.map(|e| e.path()).chain([inbox.clone()]);
                    let sizes = folders.flat_map(|f| partials(&f)).map(std::fs::metadata);
                    let sizes: Vec<_> = sizes.flatten().map(|m| m.len()).collect();
                    sizes.iter().sum::<u64>() >= least && (least > 0 || sizes.is_empty())
                })
                .await;
            }
            "person" if with == "yes" => {
                self.receiver().host.answer.send_replace(Some(Ok(())));
            }
            "person" => {
                let canceller = match &self.initiator {
                    Some(initiator) => initiator.canceller.clone(),
                    None => self.receiver().host.canceller.lock().unwrap().clone(),
                };
                let ids = |key: &str| {
                    let ids = self.filled(&with[key], on);
                    let ids = ids.as_array()?.iter();
                    Some(
                        ids.map(|id| id.as_str().unwrap().to_owned())
                            .collect::<Vec<_>>(),
                    )
                };
                let why = PauseReason::UserPaused;
                match (with.as_str(), ids("pauses"), ids("cancels")) {
                    (Some("cancels"), ..) => canceller.cancel(),
                    (Some("pauses"), ..) => canceller.pause(why),
                    (_, Some(ids), _) => canceller.pause_items(ids, why),
                    (_, _, Some(ids)) => canceller.cancel_items(ids),
                    _ => panic!("unknown at {}", self.at),
                }
            }
            "revoke" => {
                let token = self.tokens[with.as_str().unwrap()].id();
                self.receiver().host.state.revoke(&token).unwrap();
            }
            "forget" => self.receiver().forget_deliveries(),
            "restart" => {
                // A file is in the inbox a moment before its result is on
                // disk. A crash in between may forget the item (§3.7), which
                // is not what these scenarios are about.
                until(&self.at, || {
                    self.receiver().remembered() >= self.files().len()
                })
                .await;
                let receiver = self.receiver.take().unwrap();
                let restarted = receiver.restart().await;
                // Only now: a receiver that saw its connections end first
                // would write down how they ended, which a crash does not.
                self.wires.clear();
                // The script's endpoints would also dial the old port, and another device may
                // have it by now (#609). New ones of the same peers know no old address.
                for peer in self.peers.values_mut() {
                    let key = peer.endpoint().secret_key().to_bytes();
                    peer.close().await;
                    *peer = script_node(Some(key)).await;
                }
                self.receiver = Some(restarted);
            }
            "start" => self.start(with).await,
            // The report that follows waits longer than that.
            "silence" if !self.v2 => {}
            "silence" => {
                // `scripts/check.py` shortens the receiver's 60 s deadline (§3.4).
                let quick = std::env::var("PEERDROP_TEST_SILENCE");
                let secs = match (with.as_u64().unwrap(), quick) {
                    (secs @ (40 | 60), Ok(quick)) => {
                        secs as f64 / 60.0 * quick.parse::<f64>().unwrap()
                    }
                    (secs, _) => secs as f64,
                };
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
            }
            "report" => self.report(with).await,
            // Not in the fixtures: the implementation sees its paths to the
            // script as another kind (§5.2), or as they are with `null`.
            "paths" => {
                let script = self.initiator.as_ref().unwrap().script.id();
                let kind = match with.as_str() {
                    Some("other_direct") => Some(PathKind::OtherDirect),
                    Some("public_relay") => Some(PathKind::PublicRelay),
                    _ => None,
                };
                peerdrop::v2::see_paths_as(script.parse().unwrap(), kind);
            }
            other => panic!("unknown step {other}"),
        }
    }

    fn files(&self) -> Vec<(String, Vec<u8>)> {
        match &self.initiator {
            Some(initiator) => common::files_in(&initiator.dir.path().join("got")),
            None => self.receiver().files(),
        }
    }

    async fn connect(&mut self, on: &str) {
        let peer = on.chars().next().unwrap();
        if let Entry::Vacant(new) = self.peers.entry(peer) {
            new.insert(script_node(None).await);
        }
        let link = on_the_lan(self.receiver().link(Mode::Push, None).await);
        let mut to = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for addr in &link.addrs {
            to = to.with_ip_addr(*addr);
        }
        let endpoint = self.peers[&peer].endpoint();
        let alpn = if self.v2 {
            peerdrop::v2::ALPN
        } else {
            peerdrop::ALPN
        };
        let conn = endpoint.connect(to, alpn).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        self.wire(on, conn, send, recv);
    }

    fn wire(&mut self, on: &str, conn: Connection, send: SendStream, recv: RecvStream) {
        let wire = Wire {
            conn,
            send,
            recv,
            heard: Vec::new(),
            open: Vec::new(),
            peer: on.chars().next().unwrap(),
            challenge: Value::Null,
            accepted: Value::Null,
        };
        self.wires.insert(on.to_owned(), wire);
    }

    /// The other side asked the script to stop `stream`, with this code.
    async fn stopped(&self, stream: SendStream, code: &Value) {
        let stopped = tokio::time::timeout(SOON, stream.stopped()).await;
        let stopped = stopped.expect(&self.at).unwrap().map(|c| c.into_inner());
        assert_eq!(stopped, code.as_u64(), "{}", self.at);
    }

    /// The next data stream that the implementation opens.
    async fn coming(&self, on: &str) -> RecvStream {
        let coming = self.wires[on].conn.accept_uni();
        let coming = tokio::time::timeout(SOON, coming).await;
        coming.expect(&self.at).unwrap()
    }

    /// The start of a data stream, up to its ids.
    fn magic(&self, with: &Value) -> Vec<u8> {
        let number = |key: &str| with[key].as_u64().unwrap_or(0) as u8;
        if self.v2 {
            [&b"PDD2"[..], &[number("mode"), number("flags")]].concat()
        } else {
            [&b"PDD1"[..], &[number("flags")]].concat()
        }
    }

    async fn say(&mut self, on: &str, message: &Value) {
        let payload = serde_json::to_vec(message).unwrap();
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend(payload);
        let wire = self.wires.get_mut(on).unwrap();
        wire.send.write_all(&frame).await.expect(&self.at);
    }

    async fn hear(&mut self, on: &str) -> Option<Value> {
        self.hear_a(on, "").await
    }

    /// The next message. A `progress` may come at any time, so it only counts
    /// for a step that wants it.
    async fn hear_a(&mut self, on: &str, want: &str) -> Option<Value> {
        // Longer than a waiting attempt waits for its turn.
        let wait = SOON * 3;
        let wire = self.wires.get_mut(on).unwrap();
        let hearing = async {
            loop {
                let heard = match wire.hear().await {
                    Ok(message) => message?,
                    // A step checking for silence may expect a reset or a close.
                    Err(_) if want.is_empty() => return None,
                    Err(error) => panic!("reading {want} at {}: {error:?}", self.at),
                };
                if heard["type"] != "progress" || want == "progress" {
                    return Some(heard);
                }
            }
        };
        let heard = tokio::time::timeout(wait, hearing).await;
        let heard = heard.unwrap_or_else(|_| panic!("silence at {}", self.at))?;
        // §3.2: no message holds a local path.
        let home = match &self.initiator {
            Some(initiator) => initiator.dir.path().to_path_buf(),
            None => self.receiver().home().to_path_buf(),
        };
        let home = home.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(!heard.to_string().contains(&home), "{heard}");
        if heard["type"] == "hello" {
            self.wires.get_mut(on).unwrap().challenge = heard["challenge"].clone();
        }
        if heard["type"] == "accept" {
            self.wires.get_mut(on).unwrap().accepted = heard.clone();
        }
        Some(heard)
    }

    fn var(&self, name: &str) -> &Value {
        let known = self.vars.get(name);
        known.unwrap_or_else(|| panic!("{name} is not known at {}", self.at))
    }

    /// A step's value with what the script has learnt put in.
    fn filled(&self, with: &Value, on: &str) -> Value {
        match with {
            Value::String(name) if name.starts_with('$') => self.var(name).clone(),
            Value::Array(all) => all.iter().map(|v| self.filled(v, on)).collect(),
            Value::Object(all) => {
                if let Some(prove) = all.get("$prove") {
                    return self.proof(prove, on);
                }
                if all.contains_key("$digest_of") {
                    return self.digest_of(all).into();
                }
                let filled = all.iter().map(|(k, v)| (k.clone(), self.filled(v, on)));
                filled.collect::<Map<_, _>>().into()
            }
            other => other.clone(),
        }
    }

    fn digest_of(&self, all: &Map<String, Value>) -> String {
        let bytes = content(&all["$digest_of"]);
        let length = all.get("length").map(|l| self.filled(l, ""));
        let length = length.and_then(|l| l.as_u64()).map(|l| l as usize);
        digest(&bytes[..length.unwrap_or(bytes.len())])
    }

    fn proof(&self, how: &Value, on: &str) -> Value {
        let token = &self.tokens[how["token"].as_str().unwrap()];
        let given = match &how["challenge"] {
            Value::Null => self.wires[on].challenge.clone(),
            named => self.filled(named, on),
        };
        let challenge = given.clone();
        let challenge = HEXLOWER.decode(challenge.as_str().unwrap().as_bytes());
        let challenge = challenge.unwrap().try_into().unwrap();
        let operation = match how["operation"].as_str().unwrap() {
            "offer" => Operation::Offer,
            _ => Operation::Fetch,
        };
        let (issuer, holder) = if let Some(initiator) = &self.initiator {
            (initiator.script.id(), initiator.node.id())
        } else {
            let other = how["holder"].as_str().and_then(|h| h.chars().next());
            let holder = other.unwrap_or(self.wires[on].peer);
            let holder = self.peers.get(&holder).map_or("f".repeat(64), |n| n.id());
            (self.receiver().node.id(), holder)
        };
        let (issuer, holder) = if how["swapped"] == true {
            (holder, issuer)
        } else {
            (issuer, holder)
        };
        if self.v2 {
            let direction = match how["direction"].as_str() {
                Some("acceptor_to_initiator") => Direction::AcceptorToInitiator,
                _ => Direction::InitiatorToAcceptor,
            };
            let transfer = self.filled(&how["transfer_id"], on);
            let proof = Proof {
                challenge: given.as_str().unwrap(),
                issuer: &issuer,
                holder: &holder,
                direction,
                operation,
                stream: how["stream"]
                    .as_u64()
                    .unwrap_or(self.wires[on].send.id().into()),
                transfer_id: transfer.as_str().unwrap(),
            };
            let mut auth = serde_json::to_value(proof.auth(&token.secret).unwrap()).unwrap();
            if how["mac"].is_string() {
                auth["mac"] = how["mac"].clone();
            }
            return auth;
        }
        let auth = token.secret.prove(&challenge, &issuer, &holder, operation);
        serde_json::to_value(auth).unwrap()
    }

    /// Holds what was heard to what the script wants, and learns the `$names`.
    fn compare(&mut self, want: &Value, got: &Value, on: &str) {
        match want {
            Value::Null => assert!(got.is_null(), "{got} at {}", self.at),
            Value::String(any) if any == "*" => assert!(!got.is_null(), "absent at {}", self.at),
            Value::String(name) if name.starts_with('$') => {
                assert!(!got.is_null(), "{name} is absent at {}", self.at);
                let known = self.vars.entry(name.clone()).or_insert_with(|| got.clone());
                assert_eq!(known, got, "{name} at {}", self.at);
            }
            Value::Array(all) => {
                let items = got.as_array().map_or(&[][..], Vec::as_slice);
                assert_eq!(all.len(), items.len(), "{got} at {}", self.at);
                for (n, want) in all.iter().enumerate() {
                    // Items have no order: one that the script can name is
                    // found by its id.
                    let id = want["id"].as_str().filter(|id| !id.starts_with('$'));
                    let named = id.and_then(|id| items.iter().find(|i| i["id"] == id));
                    self.compare(want, named.unwrap_or(&items[n]), on);
                }
            }
            Value::Object(all) => {
                if let Some(how) = all.get("$proof") {
                    return assert_eq!(got, &self.proof(how, on), "at {}", self.at);
                }
                if all.contains_key("$digest_of") {
                    return assert_eq!(got, &self.digest_of(all), "at {}", self.at);
                }
                // A proof may need a name that another field teaches.
                let mut all: Vec<_> = all.iter().collect();
                all.sort_by_key(|(_, want)| want.get("$proof").is_some());
                for (key, want) in all {
                    self.compare(want, &got[key], on);
                }
            }
            other => assert_eq!(other, got, "at {}", self.at),
        }
    }

    /// Sends one data stream (§3.3), as wrong as the step says.
    async fn stream(&mut self, on: &str, with: &Value, late: bool) {
        if with["hex"].is_string() {
            let mut out = self.wires[on].conn.open_uni().await.unwrap();
            // The peer may stop it before its end.
            let _ = out.write_all(&hex(&with["hex"])).await;
            let _ = out.finish();
            return;
        }
        let bytes = content(&with["content"]);
        let offset = self.filled(&with["offset"], on).as_u64().unwrap_or(0);
        let body = &bytes[offset as usize..];
        let id = self.filled(&with["item"], on);
        let transfer = self.filled(&with["transfer_id"], on);
        let body_len = match &with["body_len"] {
            Value::String(_) => u64::MAX,
            other => other.as_u64().unwrap_or(body.len() as u64),
        };
        let mut header = self.magic(with);
        for text in [&transfer, &id] {
            let text = text.as_str().unwrap().as_bytes();
            header.extend((text.len() as u16).to_be_bytes());
            header.extend(text);
        }
        header.extend(offset.to_be_bytes());
        header.extend(body_len.to_be_bytes());
        let wire = self.wires.get_mut(on).unwrap();
        let mut out = match wire.conn.open_uni().await {
            Ok(out) => out,
            // The next step still requires the exact complete with not_received.
            Err(iroh::endpoint::ConnectionError::ApplicationClosed(close))
                if late && close.error_code.into_inner() == 0 =>
            {
                return;
            }
            Err(error) => panic!("opening a stream at {}: {error:?}", self.at),
        };
        let end = with["end"].as_str().unwrap_or("finish");
        if with["before_header"] != true {
            let part = with["send"].as_u64().map_or(body.len(), |n| n as usize);
            // The peer may stop reading a stream that breaks a rule.
            let _ = out.write_all(&header).await;
            let _ = out.write_all(&body[..part]).await;
            if end == "finish" && with["send"].is_null() {
                let trailer = match with["trailer"].as_str() {
                    Some(_) => [0; 32],
                    None => *blake3::hash(&bytes).as_bytes(),
                };
                let _ = out.write_all(&trailer).await;
            }
        }
        match end {
            "finish" => drop(out.finish()),
            "reset" => drop(out.reset(1u32.into())),
            _ => wire.open.push(out),
        }
    }

    /// Sends every range of an item that it is asked for, until it hears of
    /// something else. `change` breaks the one that holds a group; with `hold`,
    /// that one stays open and nothing follows it.
    async fn send_ranges(&mut self, on: &str, with: &Value) {
        let bytes = content(&with["content"]);
        let transfer = self.filled(&with["transfer_id"], on);
        let change = &with["change"];
        let mut times = change["times"].as_u64().unwrap_or(0);
        let items = self.wires[on].accepted["items"].as_array().unwrap().clone();
        let item = items.iter().find(|item| item["id"] == with["item"]);
        let mut asked = item.expect(&self.at)["ranges"].clone();
        loop {
            for range in asked.as_array().expect(&self.at) {
                let (start, end) = (range[0].as_u64().unwrap(), range[1].as_u64().unwrap());
                let len = (bytes.len() as u64).min(end * 16384) - start * 16384;
                let mut payload = range_payload(&bytes, start, end);
                let group = change["group"].as_u64().unwrap_or(0);
                let broken = times > 0 && (start..end).contains(&group);
                if broken {
                    times -= 1;
                    if change["flip"] == true {
                        *payload.last_mut().unwrap() ^= 1;
                    }
                    payload.truncate(payload.len() - change["cut"].as_u64().unwrap_or(0) as usize);
                    if change["add_hex"].is_string() {
                        payload.extend(hex(&change["add_hex"]));
                    }
                }
                let mut out = self.magic(&json!({"mode": 1}));
                for text in [&transfer, &with["item"]] {
                    let text = text.as_str().unwrap().as_bytes();
                    out.extend((text.len() as u16).to_be_bytes());
                    out.extend(text);
                }
                out.extend((start * 16384).to_be_bytes());
                out.extend(len.to_be_bytes());
                out.extend(payload);
                let mut stream = self.wires[on].conn.open_uni().await.unwrap();
                // The peer may stop it.
                let _ = stream.write_all(&out).await;
                if broken && change["hold"] == true {
                    self.wires.get_mut(on).unwrap().open.push(stream);
                    return;
                }
                let _ = stream.finish();
            }
            let heard = self.hear(on).await.expect(&self.at);
            if heard["type"] == "range_request" {
                assert_eq!(heard["transfer_id"], transfer, "{}", self.at);
                assert_eq!(heard["item_id"], with["item"], "{}", self.at);
                asked = heard["ranges"].clone();
            } else if heard["type"] == "progress" {
                asked = json!([]);
            } else {
                // For the next step.
                let payload = serde_json::to_vec(&heard).unwrap();
                let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
                frame.extend(payload);
                let wire = self.wires.get_mut(on).unwrap();
                frame.append(&mut wire.heard);
                wire.heard = frame;
                return;
            }
        }
    }

    /// Reads one data stream to its end and checks every part of it.
    async fn receive(&mut self, on: &str, with: &Value) {
        let mut stream = self.coming(on).await;
        let all = tokio::time::timeout(SOON, stream.read_to_end(1 << 24)).await;
        let all = all.expect(&self.at).unwrap();
        let bytes = content(&with["content"]);
        let offset = with["offset"].as_u64().unwrap_or(0);
        let mut start = self.magic(&json!({"mode": with["range"].is_array() as u8}));
        for name in ["transfer_id", "item"] {
            let text = self.filled(&with[name], on);
            let text = text.as_str().unwrap().as_bytes();
            start.extend((text.len() as u16).to_be_bytes());
            start.extend(text);
        }
        let header = |offset: u64| {
            let length = match &with["body_len"] {
                Value::String(_) => u64::MAX,
                _ => bytes.len() as u64 - offset,
            };
            [&start[..], &offset.to_be_bytes(), &length.to_be_bytes()].concat()
        };
        let whole = |offset: u64| {
            let body = &bytes[offset as usize..];
            [&header(offset)[..], body, blake3::hash(&bytes).as_bytes()].concat()
        };
        let good = if let Some(range) = with["range"].as_array() {
            let (first, end) = (range[0].as_u64().unwrap(), range[1].as_u64().unwrap());
            let at = first * 16384;
            let len = (bytes.len() as u64).min(end * 16384) - at;
            let payload = range_payload(&bytes, first, end);
            let head = [&start[..], &at.to_be_bytes(), &len.to_be_bytes()].concat();
            match with["short"] == true {
                true => all.starts_with(&head) && all.len() < head.len() + payload.len(),
                false => all == [head, payload].concat(),
            }
        } else if with["short"] == true {
            // Ended, not reset, and the receiver can tell.
            all.starts_with(&header(0)) && all.len() < whole(0).len()
        } else {
            all == whole(offset) || (with["or_whole"] == true && all == whole(0))
        };
        assert!(good, "another stream at {}", self.at);
    }

    /// Starts the implementation, and answers its connection.
    async fn start(&mut self, with: &Value) {
        let initiator = self.initiator.as_mut().unwrap();
        let token = with["token"].as_str().map(|name| self.tokens[name].clone());
        let fetching = with["fetch"] == true;
        let mode = if fetching { Mode::Pull } else { Mode::Push };
        let secret = token.map(|t| t.secret);
        let link = on_the_lan(initiator.script.link(mode, secret.clone()).await);
        let (me, state) = (initiator.node.clone(), initiator.state.clone());
        let delivery_id = with["delivery"].as_str().map(str::to_owned);
        initiator.canceller = Canceller::default();
        let cancel = initiator.canceller.token();
        let dir = initiator.dir.path().to_path_buf();
        let names = with["send"].as_array().cloned().unwrap_or_default();
        let v2 = self.v2;
        let pipe = with["pipe"].as_object().cloned().unwrap_or_default();
        let guarded = match &secret {
            Some(secret) => Some(secret.clone()),
            None => (with["token"] == true).then(Secret::generate),
        };
        let labels = (with["labels"] != false).then(profile);
        let digests = with["digests"] == true;
        initiator.run = Some(tokio::spawn(async move {
            if v2 && fetching {
                let options = FetchOptions {
                    delivery_id,
                    cancel,
                    ..FetchOptions::default()
                };
                let to = dir.join("got");
                let token = guarded.as_ref();
                return got(fetch_v2(&me, &link, token, &state, &to, options).await);
            }
            if v2 {
                let paths = names.iter().map(|name| dir.join(name.as_str().unwrap()));
                let found = peerdrop::v2::from_paths(&paths.collect::<Vec<_>>());
                // A pipe alone leaves no path to send.
                let mut items = found.map(|f| f.items).unwrap_or_default();
                if digests {
                    let cache = peerdrop::v2::Outboards::open(dir.join("cache"), 1 << 20).unwrap();
                    for item in &mut items {
                        assert!(cache.digest(item).await.unwrap());
                    }
                }
                items.extend(pipe.iter().map(|(name, what)| {
                    let reader = Box::pin(std::io::Cursor::new(content(what)));
                    peerdrop::v2::from_reader(name, reader)
                }));
                let options = SendOptions {
                    delivery_id,
                    cancel,
                    ..SendOptions::default()
                };
                return sent_v2(&me, &link, labels, items, guarded, options).await;
            }
            if fetching {
                let options = FetchOptions {
                    delivery_id,
                    cancel,
                    ..FetchOptions::default()
                };
                return fetched(&me, &link, &state, &dir, options).await;
            }
            let paths = names.iter().map(|name| dir.join(name.as_str().unwrap()));
            let items = from_paths(&paths.collect::<Vec<_>>()).unwrap().items;
            let options = SendOptions {
                delivery_id,
                cancel,
                ..SendOptions::default()
            };
            sent(&me, &link, items, options).await
        }));
        let coming = async {
            let conn = initiator.script.endpoint().accept().await.unwrap();
            let conn = conn.await.unwrap();
            let (send, recv) = conn.accept_bi().await.unwrap();
            (conn, send, recv)
        };
        let coming = tokio::time::timeout(SOON, coming).await;
        let (conn, send, recv) = coming.expect(&self.at);
        self.wire("a", conn, send, recv);
    }

    /// What the implementation tells its app at the end.
    async fn report(&mut self, want: &Value) {
        let run = self.initiator.as_mut().unwrap().run.take().unwrap();
        let got = tokio::time::timeout(SOON * 2, run).await;
        let got = got.expect(&self.at).unwrap();
        for (key, want) in want.as_object().unwrap() {
            assert_eq!(want, &got[key], "{got} at {}", self.at);
        }
    }
}

async fn sent(
    me: &Node,
    link: &Link,
    items: Vec<peerdrop::Outgoing>,
    options: SendOptions,
) -> Value {
    let names: Vec<_> = items.iter().map(|o| o.item.path.clone().unwrap()).collect();
    let session = async {
        let mut session = me.connect(link, SOON).await?;
        session.greet(&profile()).await?;
        session.send(items, link.token.as_ref(), options).await
    };
    let report = match session.await {
        Ok(report) => report,
        // Ended over a broken rule, before anything left.
        Err(error) => {
            let ends = names.into_iter().map(|n| (n, "not_delivered".into()));
            let ends: Map<_, _> = ends.collect();
            return json!({ "items": ends, "error": error.to_string() });
        }
    };
    told(&report)
}

async fn sent_v2(
    me: &Node,
    link: &Link,
    labels: Option<Profile>,
    items: Vec<peerdrop::Outgoing>,
    token: Option<Secret>,
    options: SendOptions,
) -> Value {
    let names: Vec<_> = items.iter().map(|o| o.item.path.clone().unwrap()).collect();
    let session = async {
        let session = me.connect_v2(link, SOON, labels.as_ref()).await?;
        session.send(items, token.as_ref(), options).await
    };
    match session.await {
        Ok(report) => told(&report),
        // Nothing was offered.
        Err(error) => {
            let ends = names.into_iter().map(|n| (n, "not_delivered".into()));
            let declined = match &error {
                Error::Declined(reason) => json!(reason),
                _ => Value::Null,
            };
            json!({
                "items": ends.collect::<Map<_, _>>(),
                "declined": declined,
                "error": error.to_string(),
            })
        }
    }
}

fn told(report: &SendReport) -> Value {
    let ends = report.items.iter().map(|item| {
        let end = match item.end {
            SendEnd::Saved => "saved".to_owned(),
            SendEnd::Received => "received".to_owned(),
            SendEnd::Skipped => "skipped".to_owned(),
            SendEnd::Cancelled => "cancelled".to_owned(),
            SendEnd::Paused => "paused".to_owned(),
            SendEnd::Unconfirmed => "unconfirmed".to_owned(),
            SendEnd::NotDelivered => "not_delivered".to_owned(),
            SendEnd::Failed(reason) => {
                format!("failed:{}", json!(reason).as_str().unwrap())
            }
            end => panic!("a later end: {end:?}"),
        };
        (item.path.clone().unwrap(), end.into())
    });
    json!({
        "items": ends.collect::<Map<_, _>>(),
        "declined": report.declined,
        "cancelled": report.cancelled,
        "error": report.error.as_ref().map(ToString::to_string),
    })
}

async fn fetched(
    me: &Node,
    link: &Link,
    state: &Arc<State>,
    dir: &std::path::Path,
    options: FetchOptions,
) -> Value {
    got(fetch(me, link, state, &dir.join("got"), options).await)
}

fn got(report: Result<ReceiveReport, Error>) -> Value {
    let report = match report {
        Ok(report) => report,
        Err(Error::Declined(reason)) => return json!({ "items": {}, "declined": reason }),
        Err(Error::DeliveryGone) => return json!({ "items": {}, "other_delivery": true }),
        Err(error) => return json!({ "items": {}, "error": error.to_string() }),
    };
    let ends = report.items.iter().map(|item| {
        let saved = item.result.status == Status::Saved;
        let end = if saved { "saved" } else { "not_saved" };
        (item.path.clone().unwrap(), end.into())
    });
    json!({ "items": ends.collect::<Map<_, _>>(), "cancelled": report.cancelled })
}
