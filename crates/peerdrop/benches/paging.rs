//! What the list of a very large tree costs: folders only, so that nothing but
//! the offer and its answers goes over the wire, between two peers in one
//! process. Ten times the items may cost ten times the work and the memory.
//!
//! The work is the processor time of this process, so that it does not matter
//! what else the computer does. Each run has one sender, a stranger, and a
//! receiver with a state of its own: it needs one of the places that strangers
//! have for offers in pages.
//!
//! ```text
//! cargo bench -p peerdrop --bench paging
//! cargo bench -p peerdrop --bench paging -- --selected
//! ```
//!
//! `docs/benchmarks/paging.md` holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use iroh::SecretKey;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Profile, Status};
use peerdrop::{
    Accepted, Cancel, Destination, Host, Incoming, ItemWriter, Node, NodeOptions, Outgoing,
    ReceiveReport, SendEnd, SendOptions, SourceReader,
};

/// Bytes that are allocated now, and the most there were.
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: it hands every call on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const RECEIVER: [u8; 32] = [1; 32];
/// The most runs of one size.
const RUNS: usize = 3;

struct Nowhere;

impl Destination for Nowhere {
    fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }
    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }
    fn open(&self, _: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        Box::pin(async { Err(FailReason::NotSaved) })
    }
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        let saved = ItemResult::new(&item.id, Status::Saved);
        Box::pin(async { saved })
    }
    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.dir(item)
    }
    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

struct Anyone {
    state: Arc<State>,
    selected: bool,
}

impl Host for Anyone {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let mut accepted = Accepted::new(Box::new(Nowhere), Cancel::never());
        if self.selected {
            // An app returns its explicit selection in its own order.
            accepted.items = Some(offer.items.into_iter().rev().map(|item| item.id).collect());
        }
        Box::pin(async move { Ok(accepted) })
    }
    fn received(&self, _: ReceiveReport) {}
}

/// The processor time that this process has used, in seconds.
#[cfg(windows)]
fn cpu_time() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: all four are writable.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) };
    assert!(ok != 0, "no process times");
    let seconds = |t: &FILETIME| {
        let ticks = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        ticks as f64 / 1e7
    };
    seconds(kernel) + seconds(user)
}

#[cfg(unix)]
fn cpu_time() -> f64 {
    // SAFETY: every bit pattern is a valid timespec.
    let mut time: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `time` is writable.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    assert_eq!(ok, 0, "no process times");
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

struct Cost {
    seconds: f64,
    /// Of processor time, for each item.
    work: f64,
    /// For each item, on top of what the input takes.
    bytes: usize,
}

async fn run(count: usize, selected: bool) -> Cost {
    let home = tempfile::tempdir().unwrap();
    let free = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let options = NodeOptions {
        key: Some(RECEIVER),
        port: Some(port),
        ..NodeOptions::default()
    };
    let receiver = Node::start(options).await.unwrap();
    let host = Arc::new(Anyone {
        state: Arc::new(State::new(Files::open(home.path()).unwrap())),
        selected,
    });
    let serving = tokio::spawn(async move { receiver.serve(host).await });
    let sender = Node::start(NodeOptions::default()).await.unwrap();
    let mut link = Link::new(
        SecretKey::from_bytes(&RECEIVER).public().to_string(),
        Mode::Push,
    );
    link.addrs = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))];
    let item = |n: usize| Outgoing {
        item: Item {
            id: format!("{n:06}"),
            kind: ItemKind::Dir,
            path: Some(format!("tree/{}/{}/folder {n}", n % 100, n % 1000)),
            ..Item::default()
        },
        source: None,
    };
    let items: Vec<_> = (1..=count).map(item).collect();
    let session = sender
        .connect_v2(&link, Duration::from_secs(10), None)
        .await
        .unwrap();
    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    let (start, worked) = (Instant::now(), cpu_time());
    let report = session.send(items, None, SendOptions::default()).await;
    let cost = Cost {
        seconds: start.elapsed().as_secs_f64(),
        work: (cpu_time() - worked) / count as f64,
        bytes: PEAK.load(Relaxed).saturating_sub(before) / count,
    };
    let report = report.unwrap();
    assert!(report.error.is_none(), "{:?}", report.error);
    let saved = report.items.iter().filter(|i| i.end == SendEnd::Saved);
    assert_eq!((report.items.len(), saved.count()), (count, count));
    serving.abort();
    let Cost {
        seconds,
        work,
        bytes,
    } = cost;
    let (work, mib) = (work * 1e6, (bytes * count) >> 20);
    println!("| {count} | {seconds:.1} | {work:.0} | {mib} MiB | {bytes} |");
    cost
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let named = args.iter().find(|a| !a.starts_with('-'));
    let other = named.is_some_and(|name| !"paging".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    println!("| Items | Seconds | CPU µs per item | Peak heap | Bytes per item |");
    println!("| --- | --- | --- | --- | --- |");
    if args.iter().any(|a| a == "--selected") {
        for _ in 0..RUNS {
            run(50_000, true).await;
        }
        return;
    }
    // Whatever disturbs a run only adds to it, so the cheapest one counts.
    let mut small = run(25_000, false).await;
    for _ in 1..RUNS {
        small.work = small.work.min(run(25_000, false).await.work);
    }
    let mut work = f64::INFINITY;
    for _ in 0..RUNS {
        let large = run(250_000, false).await;
        assert!(large.bytes < small.bytes * 2, "the memory is not linear");
        work = work.min(large.work);
        // Far from the 10 times that a square would cost.
        if work < small.work * 4.0 {
            return;
        }
    }
    panic!("the work is not linear");
}
