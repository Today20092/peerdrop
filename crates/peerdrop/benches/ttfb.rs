//! Where a small transfer to a nearby peer spends its time, from the send
//! request to the receipt that the file was saved: with fresh peers each time
//! (cold), and over a connection that stays open (warm). Both peers run in this
//! process, so one monotonic clock times every phase.
//!
//! ```text
//! cargo bench -p peerdrop --bench ttfb -- --out ../../docs/benchmarks/ttfb.json
//! ```
//!
//! `docs/benchmarks/ttfb.md` explains every number and holds the results.
//! With `--perf` it gives the samples that `scripts/perf.py` compares
//! (`docs/benchmarks/perf.md`).
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use n0_future::StreamExt;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::nearby::{Nearby, Sighting};
use peerdrop::state::{Files, Memory, State};
use peerdrop::v2::Persistent;
use peerdrop::wire::{DeclineReason, Item, ItemKind, Profile};
use peerdrop::{
    Accepted, Cancel, Event, Events, Folder, FolderOptions, Host, Incoming, Node, NodeOptions,
    Outgoing, ReceiveReport, SendOptions, Source, SourceReader,
};
use serde::Serialize;
use tokio::io::AsyncWriteExt;

/// A trial that has not ended by then counts as a timeout.
const TRIAL: Duration = Duration::from_secs(30);
const MIB: u64 = 1024 * 1024;
const SIZES: [u64; 2] = [1024, MIB];
/// The delay that the short run puts into one phase.
const DELAY: Duration = Duration::from_millis(500);

/// The moment the receiver held the first payload byte.
type First = Arc<Mutex<Option<Instant>>>;

/// Takes every offer at once, so no person's time is in any phase.
struct Takes {
    state: Arc<State>,
    inbox: PathBuf,
    first: First,
    sessions: Mutex<Vec<Persistent>>,
}

impl Takes {
    fn new(home: &Path) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
            inbox: home.join("inbox"),
            first: First::default(),
            sessions: Mutex::default(),
        })
    }
}

impl Host for Takes {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(Profile {
            app: "ttfb".into(),
            device_name: "bench".into(),
            ..Profile::default()
        })
    }
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.inbox, FolderOptions::default()).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        let first = self.first.clone();
        // The first progress comes with the first bytes (`Meter::add`).
        let events = Events::new(move |event| {
            if let Event::Progress { .. } = event {
                first.lock().unwrap().get_or_insert_with(Instant::now);
            }
        });
        let mut accepted = Accepted::new(destination, Cancel::never());
        accepted.events = events;
        Box::pin(async move { Ok(accepted) })
    }
    fn connected(&self, session: Persistent) {
        self.sessions.lock().unwrap().push(session);
    }
    fn received(&self, _: ReceiveReport) {}
}

/// A file of `bytes`, whose opening waits `delay` first, and whose reading
/// waits `delay` again after each whole MiB.
fn file(at: &Path, n: usize, bytes: u64, delay: Duration) -> Vec<Outgoing> {
    let path = at.join(format!("{n}.bin"));
    std::fs::write(&path, vec![7; bytes as usize]).unwrap();
    let source = Source::new(move || {
        let path = path.clone();
        Box::pin(async move {
            if delay.is_zero() {
                let reader: SourceReader = Box::pin(tokio::fs::File::open(path).await?);
                return Ok(reader);
            }
            tokio::time::sleep(delay).await;
            let data = tokio::fs::read(path).await?;
            let (mut into, reader) = tokio::io::duplex(MIB as usize);
            tokio::spawn(async move {
                for part in data.chunks(MIB as usize) {
                    if into.write_all(part).await.is_err() {
                        return;
                    }
                    if part.len() as u64 == MIB {
                        tokio::time::sleep(delay).await;
                    }
                }
            });
            let reader: SourceReader = Box::pin(reader);
            Ok(reader)
        })
    });
    let item = Item {
        id: format!("{n}"),
        kind: ItemKind::File,
        path: Some(format!("{n}.bin")),
        size: Some(bytes),
        ..Item::default()
    };
    vec![Outgoing {
        item,
        source: Some(source),
    }]
}

/// One trial. Only numbers and words: no ids, addresses, links or names.
#[derive(Debug, Clone, Serialize)]
struct Sample {
    mode: &'static str,
    bytes: u64,
    outcome: &'static str,
    /// From the request until the sender knows where the receiver is. Cold
    /// only: it includes starting the sender's node.
    discovery_us: Option<u64>,
    /// Until both peers said hello. Cold only.
    connection_us: Option<u64>,
    /// Until the receiver held the first byte of the file.
    first_byte_us: Option<u64>,
    /// Until the sender held the receipt: saved and checked.
    receipt_us: Option<u64>,
    /// Request to first byte, and request to receipt.
    startup_us: Option<u64>,
    total_us: Option<u64>,
    /// Useful bytes per second after the first byte: the file's size over
    /// the receipt phase.
    bytes_per_s: Option<u64>,
}

/// The moments of a trial, each `None` until it came.
#[derive(Default)]
struct Moments {
    start: Option<Instant>,
    found: Option<Instant>,
    connected: Option<Instant>,
    first: Option<Instant>,
    receipt: Option<Instant>,
}

impl Moments {
    fn sample(&self, mode: &'static str, bytes: u64, outcome: &'static str) -> Sample {
        let start = self.start.unwrap();
        let between = |from: Option<Instant>, to: Option<Instant>| {
            Some(to?.checked_duration_since(from?)?.as_micros() as u64)
        };
        // Warm trials start connected.
        let ready = self.connected.or(self.start);
        let receipt_us = between(self.first, self.receipt);
        Sample {
            mode,
            bytes,
            outcome,
            discovery_us: between(self.start, self.found),
            connection_us: between(self.found, self.connected),
            first_byte_us: between(ready, self.first),
            receipt_us,
            startup_us: between(Some(start), self.first),
            total_us: between(Some(start), self.receipt),
            bytes_per_s: receipt_us.map(|us| bytes * 1_000_000 / us.max(1)),
        }
    }
}

/// A receiver with a node of its own, seen nearby when `mdns`.
struct Receiver {
    node: Node,
    host: Arc<Takes>,
    _shown: Option<Nearby>,
    serving: tokio::task::JoinHandle<()>,
    _home: tempfile::TempDir,
}

impl Receiver {
    async fn start(mdns: bool) -> Self {
        let home = tempfile::tempdir().unwrap();
        let host = Takes::new(home.path());
        let node = Node::start(NodeOptions::default()).await.unwrap();
        let shown = mdns.then(|| node.nearby(true).unwrap());
        let (serving, served) = (node.clone(), host.clone());
        let serving = tokio::spawn(async move { serving.serve(served).await });
        Self {
            node,
            host,
            _shown: shown,
            serving,
            _home: home,
        }
    }

    async fn stop(self) {
        self.serving.abort();
        self.node.close().await;
    }
}

/// Where the sender finds `receiver`: by mDNS, or from its link.
async fn find(sender: &Node, receiver: &Receiver, mdns: bool) -> Link {
    if !mdns {
        return receiver.node.link(Mode::Push, None).await;
    }
    let nearby = sender.nearby(false).unwrap();
    let mut seen = nearby.watch().await;
    let id = receiver.node.id();
    while let Some(sighting) = seen.next().await {
        if let Sighting::Seen { link, .. } = sighting
            && link.peer == id
        {
            return link;
        }
    }
    panic!("mDNS stopped");
}

/// Fresh peers on both sides; the receiver is up before the request.
async fn cold(work: &Path, n: usize, bytes: u64, mdns: bool, delay: Duration) -> Sample {
    let receiver = Receiver::start(mdns).await;
    let sender_home = tempfile::tempdir().unwrap();
    let items = file(work, n, bytes, delay);
    let mut at = Moments::default();
    let trial = async {
        at.start = Some(Instant::now());
        let sender = Node::start(NodeOptions::default()).await?;
        let link = find(&sender, &receiver, mdns).await;
        at.found = Some(Instant::now());
        let session = sender.connect_v2(&link, TRIAL, None).await?;
        at.connected = Some(Instant::now());
        let report = session.send(items, None, SendOptions::default()).await;
        at.receipt = Some(Instant::now());
        sender.close().await;
        drop(sender_home);
        report
    };
    let ended = tokio::time::timeout(TRIAL, trial).await;
    at.first = *receiver.host.first.lock().unwrap();
    receiver.stop().await;
    let outcome = outcome(ended);
    if outcome != "ok" {
        at.first = None;
        at.receipt = None;
    }
    at.sample("cold", bytes, outcome)
}

fn outcome(
    ended: Result<Result<peerdrop::SendReport, peerdrop::Error>, impl Sized>,
) -> &'static str {
    match ended {
        Err(_) => "timeout",
        Ok(Ok(report)) if report.arrived() => "ok",
        Ok(_) => "failed",
    }
}

/// One connection, opened before the first trial. Each trial asks the node for it,
/// as an app does.
struct Warm {
    sender: Node,
    receiver: Receiver,
    state: Arc<State>,
    ours: Persistent,
}

impl Warm {
    async fn open() -> Self {
        let receiver = Receiver::start(false).await;
        let state = Arc::new(State::new(Memory::default()));
        let sender = Node::start(NodeOptions::default()).await.unwrap();
        let link = receiver.node.link(Mode::Push, None).await;
        let session = sender.connect_v2(&link, TRIAL, None).await.unwrap();
        let ours = sender.keep_warm(session, &state).unwrap();
        Self {
            sender,
            receiver,
            state,
            ours,
        }
    }

    async fn trial(&self, work: &Path, n: usize, bytes: u64, delay: Duration) -> Sample {
        *self.receiver.host.first.lock().unwrap() = None;
        let items = file(work, n, bytes, delay);
        let mut at = Moments::default();
        let trial = async {
            at.start = Some(Instant::now());
            let peer = self.receiver.node.id();
            let open = self.sender.warm(&self.state, &peer).await;
            let open = open.expect("the session is open");
            let report = open.send(items, None, SendOptions::default()).await;
            at.receipt = Some(Instant::now());
            report
        };
        let ended = tokio::time::timeout(TRIAL, trial).await;
        at.first = *self.receiver.host.first.lock().unwrap();
        let outcome = outcome(ended);
        if outcome != "ok" {
            at.first = None;
            at.receipt = None;
        }
        at.sample("warm", bytes, outcome)
    }

    async fn close(self) {
        self.ours.end().await;
        self.sender.close().await;
        self.receiver.stop().await;
    }
}

/// Nearest rank: the smallest value with at least `p` of them at or below it.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.max(1) - 1]
}

#[derive(Serialize)]
struct Summary {
    mode: &'static str,
    bytes: u64,
    trials: usize,
    ok: usize,
    timeouts: usize,
    failures: usize,
    startup_median_us: Option<u64>,
    startup_p95_us: Option<u64>,
    total_median_us: Option<u64>,
    total_p95_us: Option<u64>,
}

fn summary(samples: &[Sample]) -> Summary {
    let count = |o: &str| samples.iter().filter(|s| s.outcome == o).count();
    let sorted = |of: fn(&Sample) -> Option<u64>| {
        let mut all: Vec<_> = samples.iter().filter_map(of).collect();
        all.sort_unstable();
        all
    };
    let (startup, total) = (sorted(|s| s.startup_us), sorted(|s| s.total_us));
    let at = |all: &[u64], p| (!all.is_empty()).then(|| percentile(all, p));
    Summary {
        mode: samples[0].mode,
        bytes: samples[0].bytes,
        trials: samples.len(),
        ok: count("ok"),
        timeouts: count("timeout"),
        failures: count("failed"),
        startup_median_us: at(&startup, 0.5),
        startup_p95_us: at(&startup, 0.95),
        total_median_us: at(&total, 0.5),
        total_p95_us: at(&total, 0.95),
    }
}

fn ms(us: Option<u64>) -> String {
    us.map_or("–".into(), |us| format!("{:.1}", us as f64 / 1000.0))
}

/// The short run of `cargo test`: the numbers are worked out right, and a
/// delay put into one phase shows up in that phase and no other.
async fn check(work: &Path) {
    let thirty: Vec<u64> = (1..=30).collect();
    assert_eq!(
        (percentile(&thirty, 0.5), percentile(&thirty, 0.95)),
        (15, 29)
    );
    assert_eq!(percentile(&[4], 0.95), 4);

    for mdns in [false] {
        let plain = cold(work, 0, 1024, mdns, Duration::ZERO).await;
        let slow = cold(work, 1, 1024, mdns, DELAY).await;
        assert_eq!((plain.outcome, slow.outcome), ("ok", "ok"));
        let delay = DELAY.as_micros() as u64;
        let first = |s: &Sample| s.first_byte_us.unwrap();
        assert!(first(&slow) >= delay, "{slow:?}");
        assert!(first(&plain) < delay, "{plain:?}");
        for other in [
            |s: &Sample| s.discovery_us,
            |s: &Sample| s.connection_us,
            |s: &Sample| s.receipt_us,
        ] {
            assert!(other(&slow).unwrap() < delay, "{slow:?}");
        }
    }
    let warm = Warm::open().await;
    let plain = warm.trial(work, 2, 1024, Duration::ZERO).await;
    let slow = warm.trial(work, 3, 1024, DELAY).await;
    // The same delay after each MiB: the bulk phase slows, bytes per second fall.
    // Two MiB: the wait after the first falls inside the bulk phase, even if the
    // receiver notes the first byte late (GitHub's Mac, 1 MiB: 496 ms of 500).
    let bulk = warm.trial(work, 4, 2 * MIB, Duration::ZERO).await;
    assert_eq!(bulk.outcome, "ok", "{bulk:?}");
    // Even the undelayed debug build can take longer than 500 ms to move two MiB.
    let bulk_delay = Duration::from_micros(bulk.receipt_us.unwrap()) + DELAY;
    let slow_bulk = warm.trial(work, 5, 2 * MIB, bulk_delay).await;
    warm.close().await;
    let delay = DELAY.as_micros() as u64;
    assert!(plain.first_byte_us.unwrap() < delay, "{plain:?}");
    assert!(slow.first_byte_us.unwrap() >= delay, "{slow:?}");
    assert!(slow.receipt_us.unwrap() < delay, "{slow:?}");
    assert_eq!(slow_bulk.outcome, "ok", "{slow_bulk:?}");
    assert!(
        slow_bulk.receipt_us.unwrap() >= bulk_delay.as_micros() as u64,
        "{slow_bulk:?}"
    );
    assert!(slow_bulk.bytes_per_s < bulk.bytes_per_s, "{slow_bulk:?}");
    assert_eq!((plain.discovery_us, plain.connection_us), (None, None));
    println!("A delay of {DELAY:?} before the first byte shows up in that phase alone.");
}

/// What `scripts/perf.py` compares: name, file size, warmups, repetitions.
/// All of them go over one kept connection, so no discovery is in them.
const PERF: [(&str, u64, usize, usize); 2] = [("small", 1024, 20, 40), ("bulk", 32 * MIB, 3, 10)];

/// The samples for one side of a comparison, `delay` slower when asked.
async fn perf(work: &Path, delay: Duration, out: Option<String>) {
    let warm = Warm::open().await;
    let mut cases = serde_json::Map::new();
    let mut n = 0;
    for (name, bytes, warmups, repetitions) in PERF {
        let mut samples = Vec::new();
        for i in 0..warmups + repetitions {
            n += 1;
            let sample = warm.trial(work, n, bytes, delay).await;
            std::fs::remove_file(work.join(format!("{n}.bin"))).unwrap();
            if i >= warmups {
                samples.push(sample);
            }
        }
        let case = serde_json::json!({ "bytes": bytes, "warmups": warmups, "samples": samples });
        cases.insert(name.into(), case);
    }
    warm.close().await;
    let report = serde_json::json!({
        // Both peers are in this process: the packets never leave the machine.
        "network": "loopback",
        "build": if cfg!(debug_assertions) { "debug" } else { "optimised" },
        "system": std::env::consts::OS,
        "processor": std::env::consts::ARCH,
        "slowdown_ms": delay.as_millis() as u64,
        "cases": cases,
    });
    let text = serde_json::to_string_pretty(&report).unwrap() + "\n";
    match out {
        Some(out) => std::fs::write(out, text).unwrap(),
        None => print!("{text}"),
    }
}

/// Four files of 64 MiB ahead of one of 1 MiB in one transfer, over a kept
/// connection: when the small one is saved, and when all are
/// (`docs/benchmarks/scheduling.md`).
async fn mixed(work: &Path, trials: usize) {
    let warm = Warm::open().await;
    let inbox = warm.receiver.host.inbox.clone();
    let mut n = 0;
    println!("| Trial | Small file saved | All saved |");
    println!("| --- | --- | --- |");
    for trial in 1..=trials {
        let mut items = Vec::new();
        for _ in 0..4 {
            n += 1;
            items.extend(file(work, n, 64 * MIB, Duration::ZERO));
        }
        n += 1;
        items.extend(file(work, n, MIB, Duration::ZERO));
        let small = inbox.join(format!("{n}.bin"));
        let start = Instant::now();
        let sending = warm.ours.send(items, None, SendOptions::default());
        let saved = async {
            while !small.exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            start.elapsed()
        };
        let (report, saved) = tokio::time::timeout(TRIAL, async { tokio::join!(sending, saved) })
            .await
            .unwrap();
        let all = start.elapsed();
        assert!(report.unwrap().arrived());
        println!(
            "| {trial} | {} ms | {} ms |",
            saved.as_millis(),
            all.as_millis()
        );
        for folder in [work, inbox.as_path()] {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry.path().is_file() {
                    std::fs::remove_file(entry.path()).unwrap();
                }
            }
        }
    }
    warm.close().await;
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `cargo bench` says so. `cargo test` does not, and may name one test.
    let full = args.iter().any(|a| a == "--bench");
    let value = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    };
    let named = args.iter().find(|a| !a.starts_with('-'));
    let other = !full && named.is_some_and(|name| !"ttfb".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    if !full {
        return check(work.path()).await;
    }
    if args.iter().any(|a| a == "--perf") {
        let ms = value("--slowdown").map_or(0, |ms| ms.parse().unwrap());
        return perf(work.path(), Duration::from_millis(ms), value("--out")).await;
    }
    let trials: usize = value("--trials").map_or(30, |n| n.parse().unwrap());
    if args.iter().any(|a| a == "--mixed") {
        return mixed(work.path(), trials).await;
    }
    let mdns = !args.iter().any(|a| a == "--no-mdns");

    let mut samples = Vec::new();
    let mut n = 0;
    for bytes in SIZES {
        for _ in 0..trials {
            n += 1;
            samples.push(cold(work.path(), n, bytes, mdns, Duration::ZERO).await);
        }
        let warm = Warm::open().await;
        for _ in 0..trials {
            n += 1;
            samples.push(warm.trial(work.path(), n, bytes, Duration::ZERO).await);
        }
        warm.close().await;
    }

    println!(
        "| Peers | File | Ok | Timeouts | Failures | Startup median | p95 | Total median | p95 |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let mut summaries = Vec::new();
    for group in samples.chunk_by(|a, b| (a.mode, a.bytes) == (b.mode, b.bytes)) {
        let s = summary(group);
        println!(
            "| {} | {} KiB | {} | {} | {} | {} ms | {} ms | {} ms | {} ms |",
            s.mode,
            s.bytes / 1024,
            s.ok,
            s.timeouts,
            s.failures,
            ms(s.startup_median_us),
            ms(s.startup_p95_us),
            ms(s.total_median_us),
            ms(s.total_p95_us),
        );
        summaries.push(s);
    }
    if let Some(out) = value("--out") {
        let all = serde_json::json!({
            "build": if cfg!(debug_assertions) { "debug" } else { "optimised" },
            "system": std::env::consts::OS,
            "processor": std::env::consts::ARCH,
            "discovery": if mdns { "mdns" } else { "link" },
            "summaries": summaries,
            "samples": samples,
        });
        std::fs::write(out, serde_json::to_string_pretty(&all).unwrap() + "\n").unwrap();
    }
}
