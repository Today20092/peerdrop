//! What an interrupted transfer costs: a sender and a receiver, each its own
//! process, one of them or both killed at an exact byte, then started again.
//! The same input goes over v1 and over v2.
//!
//! ```text
//! cargo bench -p peerdrop --bench recovery -- --out FILE
//! ```
//!
//! `docs/benchmarks/recovery.md` explains every number and holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::SecretKey;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemResult, Profile};
use peerdrop::{
    Accepted, Canceller, Destination, Error, Event, Events, Folder, FolderDelivery, FolderOptions,
    Host, Incoming, Intent, ItemWriter, Node, NodeOptions, ReceiveReport, SendOptions, SendReport,
    Source, SourceReader,
};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::watch;

/// A sender moves a file in parts of this size, so a cut at a multiple of it
/// leaves nothing read but not sent.
const PART: u64 = 256 * 1024;
/// 1 % of this is 4 parts; 1 % of the short run's input is one.
const FULL: u64 = 400 * PART;
const SHORT: u64 = 100 * PART;
/// The receiver holds the last 32 bytes back: they may be the digest.
const TAIL: u64 = 32;
const STUCK: Duration = Duration::from_secs(180);

const RECEIVER: [u8; 32] = [1; 32];
const SENDER: [u8; 32] = [2; 32];

#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    V1,
    V2,
}

#[derive(Clone, Copy, PartialEq)]
enum Cut {
    /// Nothing is cut: what the transfer costs by itself.
    Never,
    /// The sender stops here, and the receiver wrote all it can.
    Percent(u64),
    /// The receiver has the whole stream, and the file has no name yet.
    Eof,
    /// The file has its name, and the receiver did not note that yet.
    Named,
    /// The receiver noted it, and the sender does not know.
    Saved,
}

#[derive(Clone, Copy, PartialEq)]
enum Kill {
    Nobody,
    Sender,
    Receiver,
    Both,
}

impl Protocol {
    fn label(self) -> &'static str {
        match self {
            Self::V1 => "v1-prefix-resume",
            Self::V2 => "v2-prefix-resume",
        }
    }
}

impl Cut {
    fn label(self) -> String {
        match self {
            Self::Never => "none".into(),
            Self::Percent(n) => format!("{n}%"),
            Self::Eof => "eof-before-save".into(),
            Self::Named => "named-before-noted".into(),
            Self::Saved => "saved-before-complete".into(),
        }
    }
}

impl Kill {
    fn label(self) -> &'static str {
        match self {
            Self::Nobody => "none",
            Self::Sender => "sender",
            Self::Receiver => "receiver",
            Self::Both => "both",
        }
    }
}

/// What a recovery costs in bytes, which does not change from run to run.
#[derive(Debug, PartialEq)]
struct Cost {
    /// File bytes that were sent although they had been sent before.
    retransmitted: u64,
    /// File bytes that each side read again from its disk.
    sender_reread: u64,
    receiver_reread: u64,
    files: usize,
}

/// What the two protocols must cost, from their rules.
fn expected(protocol: Protocol, cut: Cut, kill: Kill, size: u64) -> Cost {
    // The receiver lives on after a lost sender, and saves what it has.
    let saved = matches!(cut, Cut::Named | Cut::Saved) || (cut == Cut::Eof && kill == Kill::Sender);
    let sent = match cut {
        Cut::Never => 0,
        Cut::Percent(n) => size / 100 * n,
        Cut::Eof | Cut::Named | Cut::Saved => size,
    };
    let (retransmitted, sender_reread, receiver_reread, files) = match protocol {
        Protocol::V1 if saved || cut == Cut::Never => (0, 0, 0, 1),
        Protocol::V1 if cut == Cut::Eof => (0, size, size, 1),
        // Both sides hash the part that is there. The held-back bytes go again,
        // and the sender had read them too.
        Protocol::V1 => (TAIL, sent, sent - TAIL, 1),
        Protocol::V2 if cut == Cut::Never => (0, 0, 0, 1),
        // The sender hashes its file, as its size and time don't show that it
        // is still the one that was saved.
        Protocol::V2 if saved => (0, size, 0, 1),
        Protocol::V2 if cut == Cut::Eof => (0, size, size, 1),
        Protocol::V2 => (TAIL, sent, sent - TAIL, 1),
    };
    Cost {
        retransmitted,
        sender_reread,
        receiver_reread,
        files,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("child-send") => send(&args[1..]),
        Some("child-receive") => receive(&args[1..]),
        _ => run(&args),
    }
}

// --- The harness ---

fn run(args: &[String]) {
    // `cargo bench` says so. `cargo test` does not, and may name one test.
    let full = args.iter().any(|a| a == "--bench");
    let out = args.iter().position(|a| a == "--out").map(|n| &args[n + 1]);
    let named = args.iter().find(|a| !a.starts_with('-'));
    let other = !full && named.is_some_and(|name| !"recovery".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let size = if full { FULL } else { SHORT };
    let work = tempfile::tempdir().unwrap();
    let input = work.path().join("input.bin");
    let mut bytes = vec![0; size as usize];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    std::fs::write(&input, &bytes).unwrap();
    let digest = blake3::hash(&bytes).to_hex().to_string();
    drop(bytes);

    // A peer that survives takes 30 s to notice the other's death, so the
    // short run kills both.
    let kills: &[Kill] = match full {
        true => &[Kill::Sender, Kill::Receiver, Kill::Both],
        false => &[Kill::Both],
    };
    let cuts = [1, 50, 99].map(Cut::Percent);
    let cuts = cuts.into_iter().chain([Cut::Eof, Cut::Named, Cut::Saved]);
    let mut cases = vec![(Cut::Never, Kill::Nobody)];
    cases.extend(cuts.flat_map(|cut| kills.iter().map(move |kill| (cut, *kill))));

    println!(
        "{:<21} {:<22} {:<9} {:>12} {:>12} {:>12} {:>12} {:>6} {:>8} {:>8} {:>7} {:>7}",
        "protocol",
        "cut",
        "killed",
        "wire again",
        "send reread",
        "recv reread",
        "UDP sent",
        "files",
        "total s",
        "after s",
        "snd MiB",
        "rcv MiB",
    );
    let mut baselines = serde_json::Map::new();
    for protocol in [Protocol::V1, Protocol::V2] {
        let mut rows = Vec::new();
        for (n, (cut, kill)) in cases.iter().copied().enumerate() {
            let home = work.path().join(format!("{}-{n}", protocol.label()));
            rows.push(case(protocol, cut, kill, &input, size, &digest, &home));
            std::fs::remove_dir_all(home).unwrap();
        }
        baselines.insert(protocol.label().into(), rows.into());
    }
    if let Some(out) = out {
        let report = json!({
            "input": { "bytes": size, "blake3": digest, "files": 1 },
            "build": {
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "optimised": !cfg!(debug_assertions),
            },
            "baselines": baselines,
        });
        let text = serde_json::to_string_pretty(&report).unwrap() + "\n";
        std::fs::write(out, text).unwrap();
    }
}

/// One transfer, cut once and carried on until the sender hears that the file
/// arrived.
fn case(
    protocol: Protocol,
    cut: Cut,
    kill: Kill,
    input: &Path,
    size: u64,
    digest: &str,
    home: &Path,
) -> Value {
    let name = format!("{} {} {}", protocol.label(), cut.label(), kill.label());
    let free = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    let home_arg = home.to_str().unwrap();
    let (gate, hold) = match cut {
        Cut::Percent(n) => {
            let at = size / 100 * n;
            (at.to_string(), (at - TAIL).to_string())
        }
        Cut::Never => ("-".into(), "-".into()),
        Cut::Eof => ("-".into(), "eof".into()),
        Cut::Named => ("-".into(), "named".into()),
        Cut::Saved => ("-".into(), "saved".into()),
    };
    let start_receiver = |hold: &str| {
        let peer = Peer::start(&["child-receive", home_arg, &port, hold]);
        peer.wait("ready", &name);
        peer
    };
    let start_sender = |gate: &str| {
        let version = if protocol == Protocol::V1 { "1" } else { "2" };
        let input = input.to_str().unwrap();
        Peer::start(&["child-send", input, &port, version, gate])
    };

    let mut receiver = start_receiver(&hold);
    let began = Instant::now();
    let mut sender = start_sender(&gate);
    let (mut sent, mut received) = (Stats::default(), Stats::default());
    let mut cut_at = None;
    if cut != Cut::Never {
        receiver.wait("cut", &name);
        let (lose_sender, lose_receiver) = (kill != Kill::Receiver, kill != Kill::Sender);
        // Asked of both before either dies: what one does after the other's
        // death is part of the recovery.
        if lose_sender {
            sent.add(&sender.stats(&name));
        }
        if lose_receiver {
            received.add(&receiver.stats(&name));
        }
        cut_at = Some(Instant::now());
        if lose_sender {
            sender.kill();
        }
        if lose_receiver {
            receiver.kill();
            receiver = start_receiver("-");
        } else {
            receiver.say("go");
        }
        if lose_sender {
            sender = start_sender("-");
        }
    }
    sender.wait("arrived", &name);
    let (total, after) = (began.elapsed(), cut_at.map(|at| at.elapsed()));
    sent.add(&sender.stats(&name));
    received.add(&receiver.stats(&name));
    sender.kill();
    receiver.kill();

    let files = files_in(&home.join("inbox"));
    for file in &files {
        let found = blake3::hash(&std::fs::read(file).unwrap());
        assert_eq!(found.to_hex().as_str(), digest, "{name}: {file:?}");
    }
    let cost = Cost {
        retransmitted: sent.read - sent.resumed - size,
        sender_reread: sent.read - size,
        receiver_reread: received.read,
        files: files.len(),
    };
    let udp = sent.udp + received.udp;
    let seconds = |d: Duration| (d.as_secs_f64() * 1000.0).round() / 1000.0;
    let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
    println!(
        "{:<21} {:<22} {:<9} {:>12} {:>12} {:>12} {:>12} {:>6} {:>8.2} {:>8.2} {:>7.1} {:>7.1}",
        protocol.label(),
        cut.label(),
        kill.label(),
        cost.retransmitted,
        cost.sender_reread,
        cost.receiver_reread,
        udp,
        cost.files,
        seconds(total),
        after.map_or(0.0, seconds),
        mib(sent.peak),
        mib(received.peak),
    );
    assert_eq!(cost, expected(protocol, cut, kill, size), "{name}");
    json!({
        "cut": cut.label(),
        "killed": kill.label(),
        "wire_retransmitted_bytes": cost.retransmitted,
        "disk_reread_bytes": {
            "sender": cost.sender_reread,
            "receiver": cost.receiver_reread,
        },
        "udp_sent_bytes": udp,
        "wall_seconds": seconds(total),
        "recovery_seconds": after.map(seconds),
        "peak_ram_bytes": { "sender": sent.peak, "receiver": received.peak },
        "blake3_equal": true,
        "files": cost.files,
        "duplicate_files": cost.files - 1,
    })
}

/// Every file in the inbox that is not an unfinished one.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).unwrap();
    let paths = entries.map(|entry| entry.unwrap().path());
    paths.filter(|path| path.is_file()).collect()
}

/// A sender or a receiver in a process of its own. It ends with its stdin, so
/// none outlives the harness.
struct Peer {
    process: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

impl Peer {
    fn start(args: &[&str]) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(process.stdout.take().unwrap());
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self {
            stdin: process.stdin.take().unwrap(),
            process,
            lines,
        }
    }

    fn say(&mut self, word: &str) {
        writeln!(self.stdin, "{word}").unwrap();
    }

    /// The rest of the first line that starts with `word`.
    fn wait(&self, word: &str, case: &str) -> String {
        let until = Instant::now() + STUCK;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left);
            let line = line.unwrap_or_else(|e| panic!("{case}: no {word:?}: {e}"));
            if let Some(rest) = line.strip_prefix(word) {
                return rest.to_owned();
            }
        }
    }

    fn stats(&mut self, case: &str) -> Stats {
        self.say("stats");
        let line = self.wait("stats", case);
        let numbers: Vec<u64> = line
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        let [read, resumed, udp, peak] = numbers[..] else {
            panic!("{case}: {line}");
        };
        Stats {
            read,
            resumed,
            udp,
            peak,
        }
    }

    fn kill(&mut self) {
        let _ = self.process.kill();
        self.process.wait().unwrap();
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What one side did, over all its processes.
#[derive(Default)]
struct Stats {
    /// File bytes taken from this side's disk.
    read: u64,
    /// Of those, the ones that only proved a part the receiver has.
    resumed: u64,
    udp: u64,
    peak: u64,
}

impl Stats {
    fn add(&mut self, other: &Self) {
        self.read += other.read;
        self.resumed += other.resumed;
        self.udp += other.udp;
        self.peak = self.peak.max(other.peak);
    }
}

// --- The two peers ---

#[derive(Default)]
struct Counts {
    read: AtomicU64,
    resumed: AtomicU64,
}

/// Answers the harness until it hangs up. `go` ends a hold.
fn obey(node: &Node, counts: &Arc<Counts>, go: watch::Sender<bool>) {
    let (node, counts) = (node.clone(), counts.clone());
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if line == "go" {
                go.send_replace(true);
                continue;
            }
            let socket = &node.endpoint().metrics().socket;
            println!(
                "stats {} {} {} {}",
                counts.read.load(Relaxed),
                counts.resumed.load(Relaxed),
                socket.send_ipv4.get() + socket.send_ipv6.get(),
                peak_ram(),
            );
        }
        std::process::exit(0);
    });
}

#[tokio::main]
async fn send(args: &[String]) {
    let [input, port, version, gate] = args else {
        panic!("{args:?}");
    };
    let options = NodeOptions {
        key: Some(SENDER),
        ..NodeOptions::default()
    };
    let node = Node::start(options).await.unwrap();
    let counts = Arc::new(Counts::default());
    obey(&node, &counts, watch::channel(false).0);
    let link = Link {
        peer: SecretKey::from_bytes(&RECEIVER).public().to_string(),
        mode: Mode::Push,
        relays: Vec::new(),
        addrs: vec![SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            port.parse().unwrap(),
        ))],
        hosts: Vec::new(),
        token: None,
    };
    let mut gate = gate.parse().ok();
    loop {
        let sent = attempt(&node, &link, version, input, gate.take(), &counts).await;
        if sent.as_ref().is_ok_and(SendReport::arrived) {
            println!("arrived");
            return std::future::pending().await;
        }
        eprintln!("the sender tries again: {sent:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Offers the file once. It is the same delivery each time.
async fn attempt(
    node: &Node,
    link: &Link,
    version: &str,
    input: &str,
    gate: Option<u64>,
    counts: &Arc<Counts>,
) -> Result<SendReport, Error> {
    let paths = [PathBuf::from(input)];
    let resumed = counts.clone();
    let options = SendOptions {
        delivery_id: Some("recovery".into()),
        events: Events::new(move |event| {
            if let Event::Resumed(bytes) = event {
                resumed.resumed.fetch_add(bytes, Relaxed);
            }
        }),
        ..SendOptions::default()
    };
    let within = Duration::from_secs(10);
    let source = source(&paths[0], gate, counts);
    if version == "1" {
        let mut items = peerdrop::from_paths(&paths).unwrap().items;
        items[0].source = Some(source);
        let mut session = node.connect(link, within).await?;
        session.greet(&Profile::default()).await?;
        session.send(items, None, options).await
    } else {
        let mut items = peerdrop::v2::from_paths(&paths).unwrap().items;
        items[0].source = Some(source);
        let session = node
            .connect_v2(link, within, Some(&Profile::default()))
            .await?;
        session.send(items, None, options).await
    }
}

fn source(path: &Path, gate: Option<u64>, counts: &Arc<Counts>) -> Source {
    let (path, counts) = (path.to_owned(), counts.clone());
    Source::new(move || {
        let (path, counts) = (path.clone(), counts.clone());
        Box::pin(async move {
            let file = tokio::fs::File::open(path).await?;
            let reader: SourceReader = Box::pin(Counted {
                inner: Box::pin(file.take(gate.unwrap_or(u64::MAX))),
                counts,
                gated: gate.is_some(),
            });
            Ok(reader)
        })
    })
}

/// Counts what is read from a disk. A gated one does not end: it stops.
struct Counted {
    inner: SourceReader,
    counts: Arc<Counts>,
    gated: bool,
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(self.inner.as_mut().poll_read(cx, buf))?;
        let read = buf.filled().len() - before;
        self.counts.read.fetch_add(read as u64, Relaxed);
        if read == 0 && self.gated {
            // Nothing wakes it: the process or its connection ends instead.
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
    }
}

#[tokio::main]
async fn receive(args: &[String]) {
    let [home, port, hold] = args else {
        panic!("{args:?}");
    };
    let options = NodeOptions {
        key: Some(RECEIVER),
        port: Some(port.parse().unwrap()),
        ..NodeOptions::default()
    };
    let node = Node::start(options).await.unwrap();
    let home = Path::new(home);
    let counts = Arc::new(Counts::default());
    let go = watch::channel(false).0;
    obey(&node, &counts, go.clone());
    let host = Inbox {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        folder: Folder::open(home.join("inbox"), FolderOptions::default()).unwrap(),
        counts,
        hold: hold.clone(),
        go,
    };
    println!("ready");
    node.serve(Arc::new(host)).await;
}

/// Takes every offer.
struct Inbox {
    state: Arc<State>,
    folder: Folder,
    counts: Arc<Counts>,
    /// Where to say "cut": a number of written bytes, `eof`, `named`, `saved`
    /// or `-`. Those with a name also wait there for `go`.
    hold: String,
    go: watch::Sender<bool>,
}

impl Host for Inbox {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let destination = Box::new(Watched {
            inner: Arc::new(self.folder.delivery(&offer.peer, &offer.delivery_id)),
            counts: self.counts.clone(),
            hold: self.hold.clone(),
            go: self.go.clone(),
        });
        Box::pin(async move {
            Ok(Accepted {
                items: None,
                destination,
                cancel: Canceller::default().token(),
                events: Events::default(),
            })
        })
    }

    fn received(&self, report: ReceiveReport) {
        if !report.arrived() {
            eprintln!("the receiver lost it: {:?}", report.error);
        }
    }
}

/// Says that the cut is reached, and waits until the harness lets it go on.
async fn held(go: watch::Sender<bool>) {
    let mut go = go.subscribe();
    if !*go.borrow() {
        println!("cut");
        go.wait_for(|go| *go).await.unwrap();
    }
}

/// The real folder, counted and held.
struct Watched {
    inner: Arc<FolderDelivery>,
    counts: Arc<Counts>,
    hold: String,
    go: watch::Sender<bool>,
}

impl Destination for Watched {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        let (partial, counts) = (self.inner.partial(item), self.counts.clone());
        Box::pin(async move {
            let (len, inner) = partial.await?;
            let reader: SourceReader = Box::pin(Counted {
                inner,
                counts,
                gated: false,
            });
            Some((len, reader))
        })
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let opened = self.inner.open(item, offset);
        let (cut_at, go) = (self.hold.parse().ok(), self.go.clone());
        let (at_eof, at_name) = (self.hold == "eof", self.hold == "named");
        Box::pin(async move {
            let writer: Box<dyn ItemWriter> = Box::new(WatchedWriter {
                inner: opened.await?,
                written: Arc::new(AtomicU64::new(offset)),
                cut_at,
                at_eof,
                at_name,
                go,
            });
            Ok(writer)
        })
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

    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        let (inner, go) = (self.inner.clone(), self.go.clone());
        let saved = whole && self.hold == "saved";
        Box::pin(async move {
            if saved {
                held(go).await;
            }
            inner.finish(whole).await
        })
    }
}

struct WatchedWriter {
    inner: Box<dyn ItemWriter>,
    written: Arc<AtomicU64>,
    cut_at: Option<u64>,
    at_eof: bool,
    at_name: bool,
    go: watch::Sender<bool>,
}

impl ItemWriter for WatchedWriter {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let (len, cut_at) = (bytes.len() as u64, self.cut_at);
        let (writing, written) = (self.inner.write(bytes), self.written.clone());
        Box::pin(async move {
            writing.await?;
            // The gated sender gives not one byte more, so this is hit once.
            if Some(written.fetch_add(len, Relaxed) + len) == cut_at {
                println!("cut");
            }
            Ok(())
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        Box::pin(async move {
            if self.at_eof {
                held(self.go.clone()).await;
            }
            let end = self.inner.commit(intent).await;
            if self.at_name {
                held(self.go).await;
            }
            end
        })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.inner.discard()
    }
}

/// The most memory this process ever held.
#[cfg(windows)]
fn peak_ram() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: every bit pattern is a valid PROCESS_MEMORY_COUNTERS.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&counters) as u32;
    // SAFETY: `counters` is writable and `size` is its size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    assert!(ok != 0, "no memory information");
    counters.PeakWorkingSetSize as u64
}

#[cfg(unix)]
fn peak_ram() -> u64 {
    // SAFETY: every bit pattern is a valid rusage.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is writable.
    assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) }, 0);
    // Apple counts bytes, the others KiB.
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    usage.ru_maxrss as u64 * unit
}
