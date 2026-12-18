//! What a sender prepares before it tries a delivery again (audit tickets 3
//! and 4 of `docs/audits/2026-12-15-peerdrop.md`).
//!
//! - `cache`: digests of many small files, into an empty cache of outboards
//!   and then from a full one.
//! - `retry`: a delivery paused at a share of its bytes, then sent again with
//!   the same id: whole files as before (`prefix`), every digest made first
//!   (`cold`, what the command did), every outboard there already (`warm`),
//!   or digests for at most `--budget-ms` (`budget`).
//!
//! ```text
//! cargo bench -p peerdrop --bench retry -- [--photos 10000] [--mib 1024] [--budget-ms 2000]
//! ```
//!
//! Loopback on one PC, with the files in the system's cache: the time to read
//! a disk is not in it. `prep_read_bytes` counts bytes in completed digests.
//! `--after-check` compares two uses of the same delivery status after a
//! 99% cut, on the same connection as the retry.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::v2::{self, Outboards, PauseReason};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Answer, Cancel, Canceller, Event, Events, Folder, FolderOptions, Host, Incoming,
    Node, NodeOptions, ReceiveReport, SendOptions, Source, SourceReader,
};
use tokio::io::{AsyncRead, ReadBuf};

const MIB: usize = 1 << 20;

struct Takes {
    state: Arc<State>,
    inbox: PathBuf,
}

impl Host for Takes {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(Profile {
            app: "retry".into(),
            device_name: "bench".into(),
            ..Profile::default()
        })
    }
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.inbox, FolderOptions::default()).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok(Accepted::new(destination, Cancel::never())) })
    }
    fn received(&self, _: ReceiveReport) {}
}

fn sent(node: &Node) -> u64 {
    let socket = &node.endpoint().metrics().socket;
    socket.send_ipv4.get() + socket.send_ipv6.get()
}

fn arg(args: &[String], name: &str) -> Option<usize> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1)?.parse().ok()
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(&seed.to_le_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

fn write(dir: &Path, count: usize, len: usize) -> Vec<PathBuf> {
    std::fs::create_dir_all(dir).unwrap();
    let write = |n: usize| {
        let path = dir.join(format!("{n:05}"));
        std::fs::write(&path, noise(len, n as u64)).unwrap();
        path
    };
    (0..count).map(write).collect()
}

/// Ticket 3: digests of `count` files of 64 KiB, into an empty cache and then
/// with all of them there, each by a new handle as each command makes one.
async fn cache(work: &Path, count: usize) {
    let paths = write(&work.join("photos"), count, 64 << 10);
    let dir = work.join("outboards");
    for case in ["cold", "warm"] {
        let outboards = Outboards::open(&dir, 1 << 30).unwrap();
        let mut items = v2::from_paths(&paths).unwrap().items;
        let start = Instant::now();
        for item in &mut items {
            assert!(outboards.digest(item).await.unwrap());
        }
        let ms = start.elapsed().as_millis();
        println!("{{\"part\":\"cache\",\"case\":\"{case}\",\"files\":{count},\"ms\":{ms}}}");
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Prep {
    Prefix,
    Cold,
    Warm,
    Budget(Duration),
    AfterCheck(Duration, bool),
}

impl Prep {
    fn label(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Cold => "cold",
            Self::Warm => "warm",
            Self::Budget(_) => "budget",
            Self::AfterCheck(_, false) => "all_trees",
            Self::AfterCheck(_, true) => "unfinished_first",
        }
    }
}

/// A file that gives what is `left` of a budget that all share, and then
/// nothing, without an end.
fn budgeted(path: PathBuf, left: Arc<AtomicU64>) -> Source {
    Source::new(move || {
        let (path, left) = (path.clone(), left.clone());
        Box::pin(async move {
            let file = tokio::fs::File::open(path).await?;
            let reader: SourceReader = Box::pin(Budgeted { file, left });
            Ok(reader)
        })
    })
}

struct Budgeted {
    file: tokio::fs::File,
    left: Arc<AtomicU64>,
}

impl AsyncRead for Budgeted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let want = buf.remaining() as u64;
        let mut had = self.left.load(Relaxed);
        loop {
            if had == 0 {
                // Never woken: the pause ends it.
                return Poll::Pending;
            }
            let rest = had - had.min(want);
            match self.left.compare_exchange_weak(had, rest, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(now) => had = now,
            }
        }
        let may = had.min(want) as usize;
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(may));
        let read = Pin::new(&mut self.file).poll_read(cx, &mut part);
        let got = part.filled().len();
        // What was not read goes back.
        self.left.fetch_add(may as u64 - got as u64, Relaxed);
        if let Poll::Ready(Ok(())) = read {
            buf.advance(got);
        }
        read
    }
}

/// What is offered, the files in it, and the folder that names them.
struct Shape {
    offer: Vec<PathBuf>,
    files: Vec<PathBuf>,
    base: PathBuf,
}

struct Run {
    /// From the start of the retry, digests included, to its first progress.
    first_progress: Duration,
    total: Duration,
    prep: Duration,
    prep_read_bytes: u64,
    resumed_bytes: u64,
    udp_sent_bytes: u64,
    saved_before: usize,
    trees: usize,
}

async fn send(
    from: &Node,
    link: &Link,
    session: Option<v2::Session>,
    items: Vec<peerdrop::Outgoing>,
    canceller: &Canceller,
    events: Events,
) -> peerdrop::SendReport {
    let session = match session {
        Some(ready) => ready,
        None => from
            .connect_v2(link, Duration::from_secs(30), None)
            .await
            .unwrap(),
    };
    let options = SendOptions {
        delivery_id: Some("d".into()),
        cancel: canceller.token(),
        events,
        ..SendOptions::default()
    };
    session.send(items, None, options).await.unwrap()
}

/// Sends `paths`, pauses at `cut` percent of their bytes, then sends them
/// again as `prep` says.
async fn retry(work: &Path, shape: &Shape, cut: u64, prep: Prep) -> Run {
    let paths = &shape.offer;
    let home = work.join("receiver");
    let host = Arc::new(Takes {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        inbox: home.join("inbox"),
    });
    let to = Node::start(NodeOptions::default()).await.unwrap();
    let serving = tokio::spawn({
        let to = to.clone();
        async move { to.serve(host).await }
    });
    let link = to.link(Mode::Push, None).await;
    let from = Node::start(NodeOptions {
        key: Some([1; 32]),
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let cache = work.join("outboards");
    let _ = std::fs::remove_dir_all(&cache);
    let outboards = Outboards::open(&cache, 1 << 40).unwrap();
    let offer = || v2::from_paths(paths).unwrap().items;

    // The sources give `cut` percent of all bytes, then nothing: once the
    // receiver wrote that, the sender pauses.
    let total: u64 = shape
        .files
        .iter()
        .map(|f| f.metadata().unwrap().len())
        .sum();
    let left = Arc::new(AtomicU64::new(total * cut / 100));
    let mut first = offer();
    for item in &mut first {
        if item.source.is_some() {
            let path = shape.base.join(item.item.path.as_ref().unwrap());
            item.source = Some(budgeted(path, left.clone()));
        }
    }
    let canceller = Canceller::default();
    let pausing = async {
        while left.load(Relaxed) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        canceller.pause(PauseReason::UserPaused);
    };
    let (first, ()) = tokio::join!(
        send(&from, &link, None, first, &canceller, Events::default()),
        pausing
    );
    assert!(!first.arrived(), "the cut came too late");
    if prep == Prep::Warm {
        let mut items = offer();
        let far = tokio::time::Instant::now() + Duration::from_secs(3600);
        outboards.digest_until(&mut items, far, || false).await;
    }

    let wire = sent(&from) + sent(&to);
    let start = Instant::now();
    let mut items = offer();
    let mut session = None;
    let mut saved = std::collections::HashSet::new();
    let mut saved_before = 0;
    let budget = match prep {
        Prep::Prefix => None,
        Prep::Cold | Prep::Warm => Some(Duration::from_secs(3600)),
        Prep::Budget(within) => Some(within),
        Prep::AfterCheck(within, prioritize) => {
            let mut connected = from
                .connect_v2(&link, Duration::from_secs(30), None)
                .await
                .unwrap();
            let Answer::Ended(results) = connected.check("d").await.unwrap() else {
                panic!("missing delivery status")
            };
            for result in results.into_iter().filter(|item| item.arrived()) {
                saved_before += 1;
                if prioritize {
                    saved.insert(result.id);
                }
            }
            session = Some(connected);
            Some(within)
        }
    };
    if let Some(within) = budget {
        let until = tokio::time::Instant::now() + within;
        outboards
            .digest_retry_until(&mut items, &saved, until, || false)
            .await;
    }
    let prep_time = start.elapsed();
    // Even a warm tree needs a fresh root before it can be offered.
    let sizes = items.iter().filter(|i| i.item.blake3.is_some());
    let read = sizes.filter_map(|i| i.item.size).sum();
    let first_progress = Arc::new(Mutex::new(None));
    let resumed = Arc::new(AtomicU64::new(0));
    let events = Events::new({
        let (first_progress, resumed) = (first_progress.clone(), resumed.clone());
        move |event| match event {
            Event::Resumed(bytes) => _ = resumed.fetch_add(bytes, Relaxed),
            Event::Progress { .. } => {
                let mut first = first_progress.lock().unwrap();
                first.get_or_insert_with(|| start.elapsed());
            }
            _ => {}
        }
    });
    let report = send(&from, &link, session, items, &Canceller::default(), events).await;
    let total = start.elapsed();
    assert!(report.arrived(), "{report:?}");
    let inbox = work.join("receiver/inbox");
    for file in &shape.files {
        let there = inbox.join(file.strip_prefix(&shape.base).unwrap());
        assert_eq!(std::fs::read(&there).unwrap(), std::fs::read(file).unwrap());
    }
    assert_eq!(walk(&inbox), shape.files.len(), "a second copy");
    let run = Run {
        first_progress: first_progress.lock().unwrap().unwrap_or(total),
        total,
        prep: prep_time,
        prep_read_bytes: read,
        resumed_bytes: resumed.load(Relaxed),
        udp_sent_bytes: sent(&from) + sent(&to) - wire,
        saved_before,
        trees: std::fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name() != ".writer")
            .count(),
    };
    serving.abort();
    to.close().await;
    from.close().await;
    std::fs::remove_dir_all(&home).unwrap();
    run
}

/// The files under `dir`, without the receiver's own.
fn walk(dir: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            count += walk(&entry.path());
        } else {
            count += 1;
        }
    }
    count
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bench = args.iter().any(|a| a == "--bench");
    let named = args.iter().skip(1).find(|a| !a.starts_with('-'));
    let other = !bench && named.is_some_and(|name| !"retry".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let photos = arg(&args, "--photos").unwrap_or(if bench { 10_000 } else { 50 });
    let mib = arg(&args, "--mib").unwrap_or(if bench { 1024 } else { 4 });
    let budget = Duration::from_millis(arg(&args, "--budget-ms").unwrap_or(2000) as u64);
    let work = tempfile::tempdir().unwrap();
    if args.iter().any(|arg| arg == "--after-check") {
        let base = work.path().join("many");
        let files = Shape {
            offer: vec![base.join("files")],
            files: write(&base.join("files"), mib, MIB),
            base,
        };
        for round in 0..arg(&args, "--rounds").unwrap_or(3) {
            for turn in 0..2 {
                let prep = Prep::AfterCheck(budget, (round + turn) % 2 == 1);
                let run = retry(work.path(), &files, 99, prep).await;
                println!(
                    "{}",
                    serde_json::json!({
                        "round": round, "prep": prep.label(), "mib": mib, "cut": 99,
                        "saved_before": run.saved_before, "trees": run.trees,
                        "prep_ms": run.prep.as_millis(), "total_ms": run.total.as_millis(),
                        "prep_read_bytes": run.prep_read_bytes, "udp_sent_bytes": run.udp_sent_bytes,
                    })
                );
            }
        }
        return;
    }
    cache(work.path(), photos).await;
    std::fs::remove_dir_all(work.path().join("photos")).unwrap();

    let one = write(&work.path().join("one"), 1, mib * MIB);
    let many = work.path().join("many");
    let shapes = [
        (
            "1x",
            Shape {
                offer: one.clone(),
                files: one,
                base: work.path().join("one"),
            },
        ),
        (
            "many",
            Shape {
                offer: vec![many.join("files")],
                files: write(&many.join("files"), mib, MIB),
                base: many,
            },
        ),
    ];
    for (shape, files) in &shapes {
        for cut in [1, 50, 99] {
            for prep in [Prep::Prefix, Prep::Cold, Prep::Warm, Prep::Budget(budget)] {
                let run = retry(work.path(), files, cut, prep).await;
                println!(
                    "{{\"part\":\"retry\",\"shape\":\"{shape}\",\"mib\":{mib},\"cut\":{cut},\"prep\":\"{}\",\"prep_ms\":{},\"first_progress_ms\":{},\"total_ms\":{},\"prep_read_bytes\":{},\"resumed_bytes\":{},\"udp_sent_bytes\":{}}}",
                    prep.label(),
                    run.prep.as_millis(),
                    run.first_progress.as_millis(),
                    run.total.as_millis(),
                    run.prep_read_bytes,
                    run.resumed_bytes,
                    run.udp_sent_bytes,
                );
            }
        }
    }
}
