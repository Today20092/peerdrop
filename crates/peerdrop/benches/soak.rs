//! A soak: two peers, each its own process, send files to each other again
//! and again through dropped connections, restarts and lost receipts. Peer A
//! lives through the whole run; peer B is killed and started again. Every
//! file must arrive whole, be published once, and be reported as arrived;
//! A's memory, handles and tasks, and the storage both keep, must not grow
//! past declared limits from warmup to the end.
//!
//! ```text
//! cargo test  -p peerdrop --bench soak                  # the smoke run
//! cargo bench -p peerdrop --bench soak -- --minutes 180 --seed 7 --log FILE --storage BYTES
//! cargo bench -p peerdrop --bench soak -- --seed 7 --cycles 42   # replays the first 42 cycles
//! ```
//!
//! `docs/benchmarks/soak.md` explains the run, its limits and its results.
//!
//! The log holds only numbers and fixed words, never an id, a path, a link or
//! a key, so it can be shared as it is.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

#[path = "../tests/common/process.rs"]
mod process;

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::SecretKey;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemResult, Profile};
use peerdrop::{
    Accepted, Canceller, Destination, Events, Folder, FolderDelivery, FolderOptions, Host,
    Incoming, Intent, ItemWriter, Node, NodeOptions, Opened, ReceiveReport, SendOptions, Source,
    SourceReader,
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::watch;

#[global_allocator]
static COUNTING: process::Counting = process::Counting;

/// A sender moves a file in parts of this size.
const PART: u64 = 256 * 1024;
const TAIL: u64 = 32;
/// How long one cycle may take, retries included, before the run is stalled.
const STALLED: Duration = Duration::from_secs(120);

/// What A may gain between the sample after warmup and the one after cleanup.
const MEMORY_GROWTH: u64 = 16 << 20;
const HANDLES_GROWTH: u64 = 32;
const TASKS_GROWTH: u64 = 8;
/// Records of deliveries, which the state prunes by itself.
const STORAGE_GROWTH: u64 = 4 << 20;

const KEY_A: [u8; 32] = [3; 32];
const KEY_B: [u8; 32] = [4; 32];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("child") => peer(&args[1..]),
        _ => run(&args),
    }
}

// --- The plan ---

/// splitmix64: the same seed gives the same run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number from `low` up to and with `high`.
    fn within(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    /// The receiver holds part of the file.
    Midway,
    /// The receiver saved the file and noted it; the sender does not know.
    Saved,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    /// The sender lets its connection go.
    Drop,
    /// B's process is killed and started again.
    Restart,
}

/// Both ways, untouched and each fault each way.
const KINDS: u64 = 2 * (1 + 2 * 2);

/// One delivery and what happens to it.
struct Cycle {
    a_sends: bool,
    size: u64,
    fault: Fault,
    how: How,
    /// Where the sender's first attempt stops, at `Midway`.
    gate: u64,
}

impl Cycle {
    /// Drawn from `rng`, or the `nth` of every kind in turn.
    fn plan(rng: &mut Rng, nth: Option<u64>) -> Self {
        let mut a_sends = rng.next().is_multiple_of(2);
        let size = rng.within(2, 4) * PART + rng.within(0, PART - 1);
        let mut fault = [Fault::None, Fault::Midway, Fault::Saved][rng.within(0, 2) as usize];
        let mut how = [How::Drop, How::Restart][rng.within(0, 1) as usize];
        if let Some(n) = nth {
            let n = n % KINDS;
            a_sends = n.is_multiple_of(2);
            (fault, how) = match n / 2 {
                0 => (Fault::None, How::Drop),
                1 => (Fault::Midway, How::Drop),
                2 => (Fault::Midway, How::Restart),
                3 => (Fault::Saved, How::Drop),
                _ => (Fault::Saved, How::Restart),
            };
        }
        let gate = rng.within(1, size / PART - 1) * PART;
        Self {
            a_sends,
            size,
            fault,
            how,
            gate,
        }
    }
}

impl Fault {
    fn word(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Midway => "midway",
            Self::Saved => "saved",
        }
    }
}

impl How {
    fn word(self) -> &'static str {
        match self {
            Self::Drop => "drop",
            Self::Restart => "restart",
        }
    }
}

// --- The log ---

/// A fact for the log: a fixed word, or a number. Nothing else can get in.
enum Fact {
    Word(&'static str, &'static str),
    Number(&'static str, u64),
}

struct Log(Option<std::fs::File>);

impl Log {
    fn line(&mut self, what: &'static str, facts: &[Fact]) {
        let mut line = what.to_owned();
        for fact in facts {
            line += &match fact {
                Fact::Word(name, word) => format!(" {name}={word}"),
                Fact::Number(name, n) => format!(" {name}={n}"),
            };
        }
        println!("{line}");
        if let Some(file) = &mut self.0 {
            writeln!(file, "{line}").unwrap();
            file.flush().unwrap();
        }
    }

    fn len(&self) -> u64 {
        self.0.as_ref().map_or(0, |f| f.metadata().unwrap().len())
    }
}

/// Why a run stopped, in a word.
type Stop = &'static str;

// --- The harness ---

struct Run {
    seed: u64,
    cycles: u64,
    until: Option<Instant>,
    warmup: u64,
    /// Whether every kind of cycle comes in turn, as the smoke run wants.
    in_turn: bool,
    storage: u64,
}

fn run(args: &[String]) {
    let value = |name: &str| {
        let at = args.iter().position(|a| a == name)?;
        Some(args[at + 1].parse::<u64>().unwrap())
    };
    const VALUED: [&str; 5] = ["--minutes", "--cycles", "--seed", "--storage", "--log"];
    let named = args.iter().enumerate().find_map(|(n, a)| {
        let value = n > 0 && VALUED.contains(&args[n - 1].as_str());
        (!a.starts_with('-') && !value).then_some(a)
    });
    // `cargo test` may name one test, and lists them.
    if named.is_some_and(|name| !"soak".contains(name.as_str()))
        || args.iter().any(|a| a == "--list")
    {
        return;
    }
    let minutes = value("--minutes");
    let long = minutes.is_some() || value("--cycles").is_some();
    let seed = value("--seed").unwrap_or_else(|| {
        if long {
            std::time::SystemTime::UNIX_EPOCH
                .elapsed()
                .unwrap()
                .as_secs()
        } else {
            1
        }
    });
    let run = Run {
        seed,
        cycles: value("--cycles").unwrap_or(if minutes.is_some() {
            u64::MAX
        } else {
            KINDS + 4
        }),
        until: minutes.map(|m| Instant::now() + Duration::from_secs(m * 60)),
        warmup: if long { 20 } else { 4 },
        in_turn: !long,
        storage: value("--storage").unwrap_or(256 << 20),
    };
    let log = args
        .iter()
        .position(|a| a == "--log")
        .map(|at| &args[at + 1]);
    let mut log = Log(log.map(|path| std::fs::File::create(path).unwrap()));
    log.line(
        "soak",
        &[
            Fact::Number("seed", run.seed),
            Fact::Number("part", PART),
            Fact::Word("os", std::env::consts::OS),
            Fact::Word(
                "optimised",
                if cfg!(debug_assertions) { "no" } else { "yes" },
            ),
        ],
    );
    let began = Instant::now();
    match soak(&run, &mut log) {
        Ok(cycles) => log.line(
            "passed",
            &[
                Fact::Number("cycles", cycles),
                Fact::Number("seconds", began.elapsed().as_secs()),
            ],
        ),
        Err((cycle, why)) => {
            log.line(
                "failed",
                &[
                    Fact::Number("cycle", cycle),
                    Fact::Word("why", why),
                    Fact::Number("seed", run.seed),
                ],
            );
            panic!(
                "the soak failed at cycle {cycle}: {why}; replay with --seed {} --cycles {}",
                run.seed,
                cycle + 1
            );
        }
    }
}

/// Both peers, and where they keep their files.
struct Peers {
    work: tempfile::TempDir,
    a: Peer,
    b: Peer,
    ports: [u16; 2],
}

impl Peers {
    fn home(&self, a: bool) -> PathBuf {
        self.work.path().join(if a { "a" } else { "b" })
    }

    fn start(&self, a: bool) -> Result<Peer, Stop> {
        let home = self.home(a);
        let (us, them) = if a { (0, 1) } else { (1, 0) };
        let (key, other) = if a { (KEY_A, KEY_B) } else { (KEY_B, KEY_A) };
        let peer = Peer::start(&[
            "child",
            home.to_str().unwrap(),
            &self.ports[us].to_string(),
            &key[0].to_string(),
            &self.ports[them].to_string(),
            &other[0].to_string(),
        ]);
        peer.wait("ready")?;
        Ok(peer)
    }

    fn restart_b(&mut self) -> Result<(), Stop> {
        self.b.kill();
        self.b = self.start(false)?;
        Ok(())
    }

    fn sender(&mut self, a_sends: bool) -> &mut Peer {
        if a_sends { &mut self.a } else { &mut self.b }
    }

    fn receiver(&mut self, a_sends: bool) -> &mut Peer {
        self.sender(!a_sends)
    }

    /// Bytes both keep, besides the files they published.
    fn storage(&self) -> u64 {
        size_of(&self.home(true)) + size_of(&self.home(false))
    }
}

fn soak(run: &Run, log: &mut Log) -> Result<u64, (u64, Stop)> {
    let work = tempfile::tempdir().unwrap();
    let outbox = work.path().join("outbox");
    std::fs::create_dir(&outbox).unwrap();
    let ports = [free_port(), free_port()];
    let mut peers = Peers {
        a: Peer::idle(),
        b: Peer::idle(),
        work,
        ports,
    };
    peers.a = peers.start(true).map_err(|why| (0, why))?;
    peers.b = peers.start(false).map_err(|why| (0, why))?;
    let mut rng = Rng(run.seed);
    let mut warm = None;
    let mut cycle = 0;
    while cycle < run.cycles && run.until.is_none_or(|until| Instant::now() < until) {
        let plan = Cycle::plan(&mut rng, run.in_turn.then_some(cycle));
        let began = Instant::now();
        let attempts =
            deliver(&mut peers, &outbox, cycle, run.seed, &plan).map_err(|why| (cycle, why))?;
        log.line(
            "cycle",
            &[
                Fact::Number("n", cycle),
                Fact::Word("from", if plan.a_sends { "a" } else { "b" }),
                Fact::Word("fault", plan.fault.word()),
                Fact::Word("how", plan.how.word()),
                Fact::Number("bytes", plan.size),
                Fact::Number("gate", plan.gate),
                Fact::Number("attempts", attempts),
                Fact::Number("ms", began.elapsed().as_millis() as u64),
            ],
        );
        cycle += 1;
        let storage = peers.storage() + log.len();
        if storage > run.storage {
            return Err((cycle, "storage"));
        }
        if cycle == run.warmup {
            warm = Some(sample(&mut peers, log, "warm").map_err(|why| (cycle, why))?);
        } else if cycle.is_multiple_of(100) {
            // For the trend only: transfers that just ended may still hold some.
            sample(&mut peers, log, "every").map_err(|why| (cycle, why))?;
        }
    }
    // A replay that stops before warmup has nothing to compare.
    let Some(warm) = warm else {
        return Ok(cycle);
    };
    // Connections that just closed may still be ending: give them a moment.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let end = sample(&mut peers, log, "end").map_err(|why| (cycle, why))?;
        let over = end.over(&warm);
        if over.is_none() {
            return Ok(cycle);
        }
        if Instant::now() > deadline {
            return Err((cycle, over.unwrap()));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// What A holds, and what both keep on disk.
struct Sample {
    memory: u64,
    handles: u64,
    tasks: u64,
    storage: u64,
    partial: u64,
}

impl Sample {
    /// The first limit that `self` breaks, against `warm`.
    fn over(&self, warm: &Self) -> Option<Stop> {
        let grew = |now: u64, then: u64, limit: u64| now.saturating_sub(then) > limit;
        if grew(self.memory, warm.memory, MEMORY_GROWTH) {
            Some("memory")
        } else if grew(self.handles, warm.handles, HANDLES_GROWTH) {
            Some("handles")
        } else if grew(self.tasks, warm.tasks, TASKS_GROWTH) {
            Some("tasks")
        } else if grew(self.storage, warm.storage, STORAGE_GROWTH) {
            Some("storage")
        } else if self.partial > 0 {
            Some("partial")
        } else {
            None
        }
    }
}

fn sample(peers: &mut Peers, log: &mut Log, when: &'static str) -> Result<Sample, Stop> {
    peers.a.say("stats");
    let line = peers.a.wait("stats")?;
    let numbers: Vec<u64> = line
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    let [memory, handles, tasks] = numbers[..] else {
        return Err("stats");
    };
    let partial = [true, false]
        .map(|a| size_of(&peers.home(a).join("inbox").join(".peerdrop-partial")))
        .iter()
        .sum();
    let sample = Sample {
        memory,
        handles,
        tasks,
        storage: peers.storage(),
        partial,
    };
    log.line(
        "sample",
        &[
            Fact::Word("when", when),
            Fact::Number("memory", sample.memory),
            Fact::Number("handles", sample.handles),
            Fact::Number("tasks", sample.tasks),
            Fact::Number("storage", sample.storage),
            Fact::Number("partial", sample.partial),
        ],
    );
    Ok(sample)
}

/// One file, interrupted as planned and sent again until it arrives. Returns
/// how many attempts the sender made.
fn deliver(
    peers: &mut Peers,
    outbox: &Path,
    cycle: u64,
    seed: u64,
    plan: &Cycle,
) -> Result<u64, Stop> {
    let name = format!("f{cycle}.bin");
    let input = outbox.join(&name);
    let mut bytes = vec![0; plan.size as usize];
    let mut hasher = blake3::Hasher::new();
    hasher
        .update(&seed.to_le_bytes())
        .update(&cycle.to_le_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    std::fs::write(&input, &bytes).unwrap();
    let digest = blake3::hash(&bytes);
    drop(bytes);
    let send = |gate: Option<u64>| {
        let gate = gate.map_or("-".into(), |g| g.to_string());
        format!("send {} d{cycle} {gate}", input.to_str().unwrap())
    };
    let inbox = peers.home(!plan.a_sends).join("inbox");
    let b_receives = plan.a_sends;

    match plan.fault {
        Fault::None => peers.sender(plan.a_sends).say(&send(None)),
        Fault::Midway => {
            // The receiver holds the last bytes back: they may be the digest.
            let written = plan.gate - TAIL;
            peers.receiver(plan.a_sends).say(&format!("hold {written}"));
            peers.sender(plan.a_sends).say(&send(Some(plan.gate)));
            peers.receiver(plan.a_sends).wait("cut")?;
            interrupt(peers, plan, b_receives)?;
            peers.sender(plan.a_sends).say(&send(None));
        }
        Fault::Saved => {
            peers.receiver(plan.a_sends).say("hold saved");
            peers.sender(plan.a_sends).say(&send(None));
            peers.receiver(plan.a_sends).wait("cut")?;
            interrupt(peers, plan, b_receives)?;
            if !(plan.how == How::Restart && b_receives) {
                peers.receiver(plan.a_sends).say("go");
            }
            peers.sender(plan.a_sends).say(&send(None));
        }
    }
    let attempts = peers.sender(plan.a_sends).wait("arrived")?;
    let attempts = attempts.trim().parse().unwrap();

    // One publication, whole.
    let published: Vec<PathBuf> = std::fs::read_dir(&inbox)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    if published.len() != 1 {
        return Err("publications");
    }
    if published[0].file_name().unwrap() != name.as_str() {
        return Err("name");
    }
    if blake3::hash(&std::fs::read(&published[0]).unwrap()) != digest {
        return Err("hash");
    }
    std::fs::remove_file(&published[0]).unwrap();
    std::fs::remove_file(&input).unwrap();
    Ok(attempts)
}

/// Stops the sender's first attempt as planned.
fn interrupt(peers: &mut Peers, plan: &Cycle, b_receives: bool) -> Result<(), Stop> {
    match plan.how {
        How::Drop => peers.sender(plan.a_sends).say("abort"),
        How::Restart => {
            peers.restart_b()?;
            // A, if it was the sender, notices a lost peer only after a while:
            // its next `send` drops the old attempt.
            let _ = b_receives;
        }
    }
    Ok(())
}

fn free_port() -> u16 {
    let free = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    free.local_addr().unwrap().port()
}

/// Bytes in the files under `at`, which may not be there.
fn size_of(at: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(at) else {
        return 0;
    };
    entries
        .map(|entry| entry.unwrap())
        .map(|entry| match entry.file_type().unwrap().is_dir() {
            true => size_of(&entry.path()),
            false => entry.metadata().map_or(0, |m| m.len()),
        })
        .sum()
}

/// A peer in a process of its own. It ends with its stdin, so none outlives
/// the harness.
struct Peer {
    process: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
}

impl Peer {
    fn idle() -> Self {
        Self {
            process: None,
            stdin: None,
            lines: mpsc::channel().1,
        }
    }

    fn start(args: &[&str]) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(args)
            // Only debug builds read it: a silent sender is given up sooner.
            .env("PEERDROP_TEST_SILENCE", "8")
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
            stdin: process.stdin.take(),
            process: Some(process),
            lines,
        }
    }

    fn say(&mut self, words: &str) {
        writeln!(self.stdin.as_mut().unwrap(), "{words}").unwrap();
    }

    /// The rest of the first line that starts with `word`.
    fn wait(&self, word: &'static str) -> Result<String, Stop> {
        let until = Instant::now() + STALLED;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).map_err(|_| "stalled")?;
            if let Some(rest) = line.strip_prefix(word) {
                return Ok(rest.to_owned());
            }
        }
    }

    fn kill(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            process.wait().unwrap();
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.kill();
    }
}

// --- A peer ---

#[tokio::main]
async fn peer(args: &[String]) {
    let [home, port, key, other_port, other_key] = args else {
        panic!("{args:?}");
    };
    let key = [key.parse().unwrap(); 32];
    let node = Node::start(NodeOptions {
        key: Some(key),
        port: Some(port.parse().unwrap()),
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let home = Path::new(home);
    let go = watch::channel(false).0;
    let host = Arc::new(Inbox {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        folder: Folder::open(home.join("inbox"), FolderOptions::default()).unwrap(),
        hold: Arc::new(Mutex::new(Hold::No)),
        go: go.clone(),
    });
    let serving = tokio::spawn({
        let (node, host) = (node.clone(), host.clone());
        async move { node.serve(host).await }
    });
    let other = Link {
        peer: SecretKey::from_bytes(&[other_key.parse().unwrap(); 32])
            .public()
            .to_string(),
        mode: Mode::Push,
        relays: Vec::new(),
        addrs: vec![SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            other_port.parse().unwrap(),
        ))],
        hosts: Vec::new(),
        token: None,
    };

    let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
        std::process::exit(0);
    });
    println!("ready");
    let mut sending: Option<tokio::task::JoinHandle<()>> = None;
    while let Some(line) = commands.recv().await {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["hold", "saved"] => {
                go.send_replace(false);
                *host.hold.lock().unwrap() = Hold::Saved;
            }
            ["hold", written] => {
                *host.hold.lock().unwrap() = Hold::Written(written.parse().unwrap());
            }
            ["go"] => {
                go.send_replace(true);
            }
            ["abort"] => {
                if let Some(old) = sending.take() {
                    old.abort();
                }
            }
            ["send", path, delivery, gate] => {
                if let Some(old) = sending.take() {
                    old.abort();
                }
                let (node, link) = (node.clone(), other.clone());
                let (path, delivery) = (PathBuf::from(path), delivery.to_owned());
                let gate = gate.parse().ok();
                sending = Some(tokio::spawn(async move {
                    send(&node, &link, &path, &delivery, gate).await;
                }));
            }
            ["stats"] => {
                let tasks = tokio::runtime::Handle::current()
                    .metrics()
                    .num_alive_tasks();
                println!(
                    "stats {} {} {tasks}",
                    process::allocated(),
                    process::handles(),
                );
            }
            _ => panic!("{line}"),
        }
    }
    serving.abort();
}

/// Offers the file until it arrives. Only the first attempt is gated.
async fn send(node: &Node, link: &Link, path: &Path, delivery: &str, mut gate: Option<u64>) {
    for attempt in 1.. {
        let mut items = peerdrop::v2::from_paths(&[path.to_owned()]).unwrap().items;
        if let Some(gate) = gate.take() {
            items[0].source = Some(gated(path, gate));
        }
        let options = SendOptions {
            delivery_id: Some(delivery.into()),
            ..SendOptions::default()
        };
        let sent = match node
            .connect_v2(link, Duration::from_secs(10), Some(&Profile::default()))
            .await
        {
            Ok(session) => session.send(items, None, options).await,
            Err(e) => Err(e),
        };
        if sent.as_ref().is_ok_and(|report| report.arrived()) {
            println!("arrived {attempt}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn gated(path: &Path, gate: u64) -> Source {
    let path = path.to_owned();
    Source::new(move || {
        let path = path.clone();
        Box::pin(async move {
            let file = tokio::fs::File::open(path).await?;
            let reader: SourceReader =
                Box::pin(Gated(Box::pin(tokio::io::AsyncReadExt::take(file, gate))));
            Ok(reader)
        })
    })
}

/// A file that stops at its gate and never ends: the attempt is dropped there.
struct Gated(SourceReader);

impl AsyncRead for Gated {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(self.0.as_mut().poll_read(cx, buf))?;
        if buf.filled().len() == before {
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
    }
}

/// Takes every offer into its folder.
struct Inbox {
    state: Arc<State>,
    folder: Folder,
    hold: Arc<Mutex<Hold>>,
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
        let destination = Box::new(Held {
            inner: Arc::new(self.folder.delivery(&offer.peer, &offer.delivery_id)),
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

    fn received(&self, _: ReceiveReport) {}
}

/// Where a receiver says `cut`, once.
#[derive(Clone, Copy, PartialEq)]
enum Hold {
    No,
    /// Once this many bytes of a file are written.
    Written(u64),
    /// Once a whole delivery is saved and noted, and before the sender hears
    /// of it. It waits there for `go`.
    Saved,
}

/// The real folder, which says where it is.
struct Held {
    inner: Arc<FolderDelivery>,
    hold: Arc<Mutex<Hold>>,
    go: watch::Sender<bool>,
}

impl Destination for Held {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.inner.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (opened, hold) = (self.inner.open(item, offset), self.hold.clone());
        Box::pin(async move {
            let inner = opened.await?;
            let writer: Box<dyn ItemWriter> = Box::new(Counted {
                inner,
                written: offset,
                hold,
            });
            Ok(writer)
        })
    }

    // shortcut: files resume by their prefix, as `benches/recovery.rs` shows
    // for v2; ranges would need their writes counted too.
    fn parts(&self, _: &Item, _: bool) -> BoxFuture<Option<Opened>> {
        Box::pin(async { None })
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
        let held = whole && {
            let mut hold = self.hold.lock().unwrap();
            let saved = *hold == Hold::Saved;
            if saved {
                *hold = Hold::No;
            }
            saved
        };
        let (inner, go) = (self.inner.clone(), self.go.subscribe());
        Box::pin(async move {
            if held {
                println!("cut");
                let mut go = go;
                go.wait_for(|go| *go).await.unwrap();
            }
            inner.finish(whole).await
        })
    }
}

/// Counts what is written of one file.
struct Counted {
    inner: Box<dyn ItemWriter>,
    written: u64,
    hold: Arc<Mutex<Hold>>,
}

impl ItemWriter for Counted {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        self.written += bytes.len() as u64;
        let (writing, written, hold) = (self.inner.write(bytes), self.written, self.hold.clone());
        Box::pin(async move {
            writing.await?;
            let mut hold = hold.lock().unwrap();
            if matches!(*hold, Hold::Written(at) if written >= at) {
                *hold = Hold::No;
                println!("cut");
            }
            Ok(())
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        self.inner.commit(intent)
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.inner.discard()
    }
}
