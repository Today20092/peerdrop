//! What an interrupted transfer costs: a sender and a receiver, each its own
//! process, one of them or both killed at an exact byte, then started again.
//! The same input goes over v1, over v2, and over v2 with ranges.
//!
//! ```text
//! cargo bench -p peerdrop --bench recovery -- --out FILE
//! ```
//!
//! `docs/benchmarks/recovery.md` explains every number and holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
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
use peerdrop::v2::Outboards;
use peerdrop::v2::tree::Pair;
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemResult, Profile};
use peerdrop::{
    Accepted, Canceller, Destination, Error, Folder, FolderDelivery, FolderOptions, Host, Incoming,
    Intent, ItemWriter, Node, NodeOptions, Opened, PartReader, PartWriter, ReceiveReport,
    SendOptions, SendReport, Source, SourceReader, Stored,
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
/// The least that a range can bring.
const GROUP: u64 = 16 * 1024;
const STUCK: Duration = Duration::from_secs(180);

const RECEIVER: [u8; 32] = [1; 32];
const SENDER: [u8; 32] = [2; 32];

#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    V1,
    V2,
    /// v2, and a sender that gives the file's digest in every attempt but the
    /// first (§7.4).
    Ranges,
}

#[derive(Clone, Copy, PartialEq)]
enum Cut {
    /// Nothing is cut: what the transfer costs by itself.
    Never,
    /// The sender stops here, and the receiver wrote all it can.
    Percent(u64),
    /// As `Percent(50)`. Then one byte changes on the receiver's disk, at 25 %.
    Damaged,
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
            Self::Ranges => "v2-bao-ranges",
        }
    }
}

impl Cut {
    /// Where the sender stops.
    fn at(self, size: u64) -> Option<u64> {
        match self {
            Self::Percent(n) => Some(size / 100 * n),
            Self::Damaged => Some(size / 100 * 50),
            _ => None,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Never => "none".into(),
            Self::Percent(n) => format!("{n}%"),
            Self::Damaged => "50%-and-damaged".into(),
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
        Cut::Percent(_) | Cut::Damaged => cut.at(size).unwrap(),
        Cut::Eof | Cut::Named | Cut::Saved => size,
    };
    let (retransmitted, sender_reread, receiver_reread, files) = match protocol {
        Protocol::V1 if saved || cut == Cut::Never => (0, 0, 0, 1),
        Protocol::V1 if cut == Cut::Eof => (0, size, size, 1),
        // Its whole start is worth nothing then, and both had to read it.
        Protocol::V1 | Protocol::V2 if cut == Cut::Damaged => {
            (sent, 2 * sent - TAIL, sent - TAIL, 1)
        }
        // Both sides hash the part that is there. The held-back bytes go again,
        // and the sender had read them too.
        Protocol::V1 => (TAIL, sent, sent - TAIL, 1),
        Protocol::V2 if cut == Cut::Never => (0, 0, 0, 1),
        // The sender hashes its file, as its size and time don't show that it
        // is still the one that was saved.
        Protocol::V2 if saved => (0, size, 0, 1),
        Protocol::V2 if cut == Cut::Eof => (0, size, size, 1),
        Protocol::V2 => (TAIL, sent, sent - TAIL, 1),
        Protocol::Ranges if cut == Cut::Never => (0, 0, 0, 1),
        // To give the digest, the sender reads its file once more.
        Protocol::Ranges if saved => (0, size, 0, 1),
        // All is there. An `accept` has to ask for something, so one group
        // comes again.
        Protocol::Ranges if cut == Cut::Eof => (GROUP, size + GROUP, size, 1),
        // The group that the cut went through, and the one with the damage.
        Protocol::Ranges => {
            let again = GROUP * (1 + u64::from(cut == Cut::Damaged));
            (again, size + again, sent - GROUP, 1)
        }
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
    let large = args.iter().any(|a| a == "--large");
    let size = if large {
        50 << 30
    } else if full {
        FULL
    } else {
        SHORT
    };
    let work = tempfile::tempdir().unwrap();
    let input = work.path().join("input.bin");
    let digest = make_input(&input, size);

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
    cases.push((Cut::Damaged, Kill::Both));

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
    let protocols = if large {
        cases = vec![(Cut::Damaged, Kill::Both)];
        &[Protocol::Ranges][..]
    } else {
        &[Protocol::V1, Protocol::V2, Protocol::Ranges][..]
    };
    for &protocol in protocols {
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

/// Keep the same deterministic input even when it exceeds physical memory.
fn make_input(path: &Path, size: u64) -> String {
    let mut writer = std::fs::File::create(path).unwrap();
    let mut generator = blake3::Hasher::new().finalize_xof();
    let mut hash = blake3::Hasher::new();
    let mut buffer = vec![0; 1024 * 1024];
    let mut left = size;
    while left > 0 {
        let n = left.min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..n];
        generator.fill(bytes);
        writer.write_all(bytes).unwrap();
        hash.update(bytes);
        left -= bytes.len() as u64;
    }
    hash.finalize().to_hex().to_string()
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
        Cut::Percent(_) | Cut::Damaged => {
            let at = cut.at(size).unwrap();
            (at.to_string(), (at - TAIL).to_string())
        }
        Cut::Never => ("-".into(), "-".into()),
        Cut::Eof => ("-".into(), "eof".into()),
        Cut::Named => ("-".into(), "named".into()),
        Cut::Saved => ("-".into(), "saved".into()),
    };
    let ranges = if protocol == Protocol::Ranges {
        "ranges"
    } else {
        "-"
    };
    let start_receiver = |hold: &str| {
        let peer = Peer::start(&["child-receive", home_arg, &port, hold, ranges]);
        peer.wait("ready", &name);
        peer
    };
    let start_sender = |gate: &str, first: bool| {
        let version = match protocol {
            Protocol::V1 => "1",
            Protocol::V2 => "2",
            Protocol::Ranges if first => "2 ranges later",
            Protocol::Ranges => "2 ranges",
        };
        let input = input.to_str().unwrap();
        Peer::start(&["child-send", input, &port, version, gate])
    };

    let mut receiver = start_receiver(&hold);
    let began = Instant::now();
    let mut sender = start_sender(&gate, true);
    let (mut sent, mut received) = (Stats::default(), Stats::default());
    let mut cut_at = None;
    if cut != Cut::Never {
        receiver.wait_for_transfer("cut", &name, size);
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
            if cut == Cut::Damaged {
                damage(&home.join("inbox"), size / 4);
            }
            receiver = start_receiver("-");
        } else {
            receiver.say("go");
        }
        if lose_sender {
            sender = start_sender("-", false);
        }
    }
    sender.wait_for_transfer("arrived", &name, size);
    let (total, after) = (began.elapsed(), cut_at.map(|at| at.elapsed()));
    sent.add(&sender.stats(&name));
    received.add(&receiver.stats(&name));
    sender.kill();
    receiver.kill();

    let files = files_in(&home.join("inbox"));
    for file in &files {
        let mut hash = blake3::Hasher::new();
        hash.update_reader(std::fs::File::open(file).unwrap())
            .unwrap();
        let found = hash.finalize();
        assert_eq!(found.to_hex().as_str(), digest, "{name}: {file:?}");
    }
    let held_back = if cut.at(size).is_some() { TAIL } else { 0 };
    let cost = Cost {
        retransmitted: received.written + held_back - size,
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

/// Changes the byte at `at` in the largest unfinished file.
fn damage(inbox: &Path, at: u64) {
    let partials = inbox.join(".peerdrop-partial").read_dir().unwrap();
    let partials = partials.flat_map(|delivery| delivery.unwrap().path().read_dir().unwrap());
    let partials = partials.map(|entry| entry.unwrap().path());
    let file = partials.max_by_key(|path| path.metadata().unwrap().len());
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(file.unwrap())
        .unwrap();
    let mut byte = [0];
    file.seek(SeekFrom::Start(at)).unwrap();
    file.read_exact(&mut byte).unwrap();
    file.seek(SeekFrom::Start(at)).unwrap();
    file.write_all(&[byte[0] ^ 1]).unwrap();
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
        self.wait_for_transfer(word, case, 0)
    }

    fn wait_for_transfer(&self, word: &str, case: &str, size: u64) -> String {
        // Only the opt-in large run needs time for several full disk passes.
        let until = Instant::now() + STUCK + Duration::from_secs((size >> 30) * 120);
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
        let [read, written, udp, peak] = numbers[..] else {
            panic!("{case}: {line}");
        };
        Stats {
            read,
            written,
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
    /// File bytes that came from the other side, and were written.
    written: u64,
    udp: u64,
    peak: u64,
}

impl Stats {
    fn add(&mut self, other: &Self) {
        self.read += other.read;
        self.written += other.written;
        self.udp += other.udp;
        self.peak = self.peak.max(other.peak);
    }
}

// --- The two peers ---

#[derive(Default)]
struct Counts {
    read: AtomicU64,
    written: AtomicU64,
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
                counts.written.load(Relaxed),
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
    let mut link = Link::new(
        SecretKey::from_bytes(&RECEIVER).public().to_string(),
        Mode::Push,
    );
    link.addrs = vec![SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        port.parse().unwrap(),
    ))];
    let mut gate = gate.parse().ok();
    let mut version = version.as_str();
    loop {
        let sent = attempt(&node, &link, version, input, gate.take(), &counts).await;
        if version == "2 ranges later" {
            version = "2 ranges";
        }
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
    let options = SendOptions {
        delivery_id: Some("recovery".into()),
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
        items[0].source = Some(if version == "2 ranges" {
            // This reads the file from start to end, and does not tell.
            // The harness kills this child. Its parent owns cleanup.
            let cache = tempfile::tempdir_in(paths[0].parent().unwrap()).unwrap();
            let cache = Outboards::open(cache.keep(), 1 << 30).unwrap();
            assert!(cache.digest(&mut items[0]).await.unwrap());
            let size = paths[0].metadata().unwrap().len();
            counts.read.fetch_add(size, Relaxed);
            let (real, counts) = (items[0].source.take().unwrap(), counts.clone());
            source.with_parts(move || {
                let (real, counts) = (real.clone(), counts.clone());
                Box::pin(async move {
                    let inner = real.parts().await?;
                    let parts: Arc<dyn PartReader> = Arc::new(CountedReader { inner, counts });
                    Ok(parts)
                })
            })
        } else {
            source
        });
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

/// Counts what is read of a file for ranges, and not of its outboard.
struct CountedReader {
    inner: Arc<dyn PartReader>,
    counts: Arc<Counts>,
}

impl PartReader for CountedReader {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<io::Result<Bytes>> {
        counted(&self.counts, from, self.inner.read(from, at, len))
    }
}

fn counted(
    counts: &Arc<Counts>,
    from: Stored,
    reading: BoxFuture<io::Result<Bytes>>,
) -> BoxFuture<io::Result<Bytes>> {
    let counts = counts.clone();
    Box::pin(async move {
        let bytes = reading.await?;
        if from == Stored::File {
            counts.read.fetch_add(bytes.len() as u64, Relaxed);
        }
        Ok(bytes)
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
    let [home, port, hold, ranges] = args else {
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
        ranges: ranges == "ranges",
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
    /// Whether it takes ranges. Without, it recovers as v2 did before them.
    ranges: bool,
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
            ranges: self.ranges,
        });
        Box::pin(async move { Ok(Accepted::new(destination, Canceller::default().token())) })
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
    ranges: bool,
}

impl Watched {
    fn watch(&self, written: u64) -> Watch {
        Watch {
            counts: self.counts.clone(),
            written: Arc::new(AtomicU64::new(written)),
            cut_at: self.hold.parse().ok(),
            at_eof: self.hold == "eof",
            at_name: self.hold == "named",
            go: self.go.clone(),
        }
    }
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
        let (opened, watch) = (self.inner.open(item, offset), self.watch(offset));
        Box::pin(async move {
            let inner = opened.await?;
            let writer: Box<dyn ItemWriter> = Box::new(WatchedWriter { inner, watch });
            Ok(writer)
        })
    }

    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        if !self.ranges {
            return Box::pin(async { None });
        }
        let (opened, watch) = (self.inner.parts(item, keep), self.watch(0));
        Box::pin(async move {
            let mut opened = opened.await?;
            let inner = opened.file;
            opened.file = Arc::new(WatchedParts { inner, watch });
            Some(opened)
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

/// Counts what is written of one file, and holds it.
#[derive(Clone)]
struct Watch {
    counts: Arc<Counts>,
    written: Arc<AtomicU64>,
    cut_at: Option<u64>,
    at_eof: bool,
    at_name: bool,
    go: watch::Sender<bool>,
}

impl Watch {
    fn write(
        &self,
        len: usize,
        writing: BoxFuture<Result<(), FailReason>>,
    ) -> BoxFuture<Result<(), FailReason>> {
        let (watch, len) = (self.clone(), len as u64);
        Box::pin(async move {
            writing.await?;
            watch.counts.written.fetch_add(len, Relaxed);
            // The gated sender gives not one byte more, so this is hit once.
            if Some(watch.written.fetch_add(len, Relaxed) + len) == watch.cut_at {
                println!("cut");
            }
            Ok(())
        })
    }

    fn commit(
        &self,
        commit: impl FnOnce() -> BoxFuture<ItemResult> + Send + 'static,
    ) -> BoxFuture<ItemResult> {
        let watch = self.clone();
        Box::pin(async move {
            if watch.at_eof {
                held(watch.go.clone()).await;
            }
            let end = commit().await;
            if watch.at_name {
                held(watch.go).await;
            }
            end
        })
    }
}

struct WatchedWriter {
    inner: Box<dyn ItemWriter>,
    watch: Watch,
}

impl ItemWriter for WatchedWriter {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        self.watch.write(bytes.len(), self.inner.write(bytes))
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let Self { inner, watch } = *self;
        watch.commit(move || inner.commit(intent))
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.inner.discard()
    }
}

struct WatchedParts {
    inner: Arc<dyn PartWriter>,
    watch: Watch,
}

impl PartReader for WatchedParts {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<io::Result<Bytes>> {
        counted(&self.watch.counts, from, self.inner.read(from, at, len))
    }
}

impl PartWriter for WatchedParts {
    fn write(&self, at: u64, bytes: Bytes, pairs: Vec<Pair>) -> BoxFuture<Result<(), FailReason>> {
        let len = bytes.len();
        self.watch.write(len, self.inner.write(at, bytes, pairs))
    }

    fn commit(self: Arc<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let inner = self.inner.clone();
        self.watch.commit(move || inner.commit(intent))
    }

    fn discard(self: Arc<Self>) -> BoxFuture<()> {
        self.inner.clone().discard()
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
