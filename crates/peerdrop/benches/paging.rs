//! What the list of a very large tree costs: folders only, so that nothing but
//! the offer and its answers goes over the wire, between two peers in one
//! process. Ten times the items may cost ten times the time and the memory.
//!
//! ```text
//! cargo bench -p peerdrop --bench paging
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
    Accepted, Cancel, Destination, Events, Host, Incoming, ItemWriter, Node, NodeOptions, Outgoing,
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

struct Anyone(Arc<State>);

impl Host for Anyone {
    fn state(&self) -> &Arc<State> {
        &self.0
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }
    fn incoming(&self, _: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        Box::pin(async {
            Ok(Accepted {
                items: None,
                destination: Box::new(Nowhere),
                cancel: Cancel::never(),
                events: Events::default(),
            })
        })
    }
    fn received(&self, _: ReceiveReport) {}
}

/// Seconds, and the most memory on top of what the input takes.
async fn run(count: usize) -> (f64, usize) {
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
    let host = Arc::new(Anyone(Arc::new(State::new(
        Files::open(home.path()).unwrap(),
    ))));
    let serving = tokio::spawn(async move { receiver.serve(host).await });
    let sender = Node::start(NodeOptions::default()).await.unwrap();
    let link = Link {
        peer: SecretKey::from_bytes(&RECEIVER).public().to_string(),
        mode: Mode::Push,
        relays: Vec::new(),
        addrs: vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))],
        hosts: Vec::new(),
        token: None,
    };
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
    let start = Instant::now();
    let report = session.send(items, None, SendOptions::default()).await;
    let (seconds, peak) = (
        start.elapsed().as_secs_f64(),
        PEAK.load(Relaxed).saturating_sub(before),
    );
    let report = report.unwrap();
    assert!(report.error.is_none(), "{:?}", report.error);
    let saved = report.items.iter().filter(|i| i.end == SendEnd::Saved);
    assert_eq!((report.items.len(), saved.count()), (count, count));
    serving.abort();
    (seconds, peak)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let named = args.iter().find(|a| !a.starts_with('-'));
    let other = named.is_some_and(|name| !"paging".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    println!("| Items | Seconds | µs per item | Peak heap | Bytes per item |");
    println!("| --- | --- | --- | --- | --- |");
    let mut costs = Vec::new();
    for count in [25_000, 250_000] {
        let (seconds, peak) = run(count).await;
        let each = seconds * 1e6 / count as f64;
        let (mib, bytes) = (peak >> 20, peak / count);
        println!("| {count} | {seconds:.1} | {each:.0} | {mib} MiB | {bytes} |");
        costs.push((each, bytes));
    }
    // Room for noise, and far from the 10 times that a square would cost.
    let (small, large) = (costs[0], costs[1]);
    assert!(large.0 < small.0 * 4.0, "the time is not linear");
    assert!(large.1 < small.1 * 2, "the memory is not linear");
}
