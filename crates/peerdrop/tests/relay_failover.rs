//! A relay dies in the middle of a transfer, and the next attempt goes over
//! another one: how long that takes, and that a slow relay is not left for it.
//! docs/benchmarks/relay-candidates.md has the numbers.

#![cfg(debug_assertions)]
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/private.rs"]
mod servers;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use common::{Receiver, SOON, profile, until};
use iroh::Watcher;
use peerdrop::link::{Link, Mode};
use peerdrop::token::Grant;
use peerdrop::{
    ActivePath, Error, Event, Events, FolderOptions, Node, NodeOptions, Private, SendOptions,
    SendReport, v2,
};
use servers::PrivateServers;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const MIB: usize = 1024 * 1024;

/// What the network does with the bytes between the peers and one relay.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    Open,
    /// The relay's process died: connections end, and nothing listens.
    Closed,
    /// Every packet is lost. Nothing closes.
    Silent,
    /// Each piece comes this late.
    Late(Duration),
    /// And one in twenty another 600 ms later, as when TCP sends a lost packet again.
    Lossy(Duration),
}

const AGAIN: Duration = Duration::from_millis(600);

/// A relay behind a door that a test can shut.
struct Relay {
    servers: PrivateServers,
    url: String,
    way: watch::Sender<Way>,
    /// How many connections came to it.
    calls: Arc<AtomicUsize>,
}

impl Relay {
    async fn start(way: Way) -> Self {
        let calls = Arc::<AtomicUsize>::default();
        let called = calls.clone();
        let door = TcpListener::bind((HERE, 0)).await.unwrap();
        let at = door.local_addr().unwrap();
        let url = format!("https://{at}/");
        let servers = PrivateServers::known_as(HERE, None, Some(&url)).await;
        let inside = servers.relay["https://".len()..].trim_end_matches('/');
        let inside = inside.to_owned();
        let (way, seen) = watch::channel(way);
        tokio::spawn(async move {
            let mut door = Some(door);
            loop {
                let mut now = seen.clone();
                if *now.borrow_and_update() == Way::Closed {
                    door = None;
                    if now.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
                if door.is_none() {
                    door = Some(TcpListener::bind(at).await.unwrap());
                }
                tokio::select! {
                    came = door.as_ref().unwrap().accept() => {
                        let near = came.unwrap().0;
                        called.fetch_add(1, Ordering::Relaxed);
                        tokio::spawn(pass(near, inside.clone(), seen.clone()));
                    }
                    changed = now.changed() => if changed.is_err() { return },
                }
            }
        });
        Self {
            servers,
            url,
            way,
            calls,
        }
    }

    fn set(&self, way: Way) {
        self.way.send_replace(way);
    }
}

async fn pass(near: TcpStream, inside: String, way: watch::Receiver<Way>) {
    let (mut end, mut open) = (way.clone(), way.clone());
    let through = async {
        if open.wait_for(|way| *way != Way::Silent).await.is_err() {
            return;
        }
        let far = TcpStream::connect(inside).await.unwrap();
        let ((a, b), (c, d)) = (near.into_split(), far.into_split());
        tokio::select! {
            () = carry(a, d, way.clone()) => {}
            () = carry(c, b, way) => {}
        }
    };
    tokio::select! {
        () = through => {}
        _ = end.wait_for(|way| *way == Way::Closed) => {}
    }
}

async fn carry(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, mut way: watch::Receiver<Way>) {
    let (tx, mut rx) = mpsc::channel::<(tokio::time::Instant, Vec<u8>)>(256);
    let late = way.clone();
    let read = async move {
        for nth in 1u32.. {
            let mut bytes = vec![0; 16 * 1024];
            let len = from.read(&mut bytes).await.unwrap_or(0);
            bytes.truncate(len);
            let late = match *late.borrow() {
                Way::Lossy(late) if nth.is_multiple_of(20) => late + AGAIN,
                Way::Late(late) | Way::Lossy(late) => late,
                _ => Duration::ZERO,
            };
            let due = tokio::time::Instant::now() + late;
            if len == 0 || tx.send((due, bytes)).await.is_err() {
                return;
            }
        }
    };
    let write = async move {
        while let Some((due, bytes)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            let open = way.wait_for(|way| *way != Way::Silent).await.is_ok();
            if !open || to.write_all(&bytes).await.is_err() {
                return;
            }
        }
    };
    tokio::join!(read, write);
}

/// Two peers that reach each other only by relays, as behind two strict routers.
struct Both {
    receiver: Receiver,
    /// Has its one thread to itself, so that a test can put it to sleep.
    computer: tokio::runtime::Handle,
    sender: Node,
    link: Link,
    /// The home of the receiver, and the relay beside it.
    first: Relay,
    other: Relay,
    _dir: tempfile::TempDir,
    file: std::path::PathBuf,
    content: Vec<u8>,
}

fn no_way_but_relays() {
    static ONCE: Once = Once::new();
    // SAFETY: every test here sets the same value, before it starts anything.
    ONCE.call_once(|| unsafe { std::env::set_var("PEERDROP_TEST_LOOPBACK", "relays") });
}

async fn at_home(node: &Node, relay: &Relay) {
    let there = async {
        while node.link(Mode::Push, None).await.relays.first() != Some(&relay.url) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(2 * SOON, there).await.unwrap();
}

/// With `apart` the sender is at home on the other relay.
async fn both(apart: bool, size: usize) -> Both {
    no_way_but_relays();
    // Not the faster one, so that nothing but its speed speaks for the other.
    let (first, other) = (
        Relay::start(Way::Late(Duration::from_millis(20))).await,
        Relay::start(Way::Closed).await,
    );
    let certificates = [&first, &other].map(|r| r.servers.certificate.as_str());
    let options = |relays: [&Relay; 2]| NodeOptions {
        internet: true,
        volunteers: relays.map(|relay| relay.url.clone()).into(),
        private: Private {
            authorities: certificates.concat().into_bytes(),
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let known = options([&first, &other]);
    let receiver = Receiver::as_peer(known.clone(), true, FolderOptions::default()).await;
    at_home(&receiver.node, &first).await;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let computer = runtime.handle().clone();
    // A runtime must not be dropped in a task.
    std::mem::forget(runtime);
    let sender = if apart {
        other.set(Way::Open);
        // The sender does not know the first, and this one never opens.
        let shut = Relay::start(Way::Closed).await;
        computer.spawn(Node::start(options([&other, &shut])))
    } else {
        computer.spawn(Node::start(known))
    };
    let sender = sender.await.unwrap().unwrap();
    at_home(&sender, if apart { &other } else { &first }).await;
    other.set(Way::Open);
    // A stranger without a token would wait 6 s for a local path in each attempt (§9.1).
    let token = receiver.token(Grant::Push("in".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    assert_eq!(link.relays, [first.url.clone(), other.url.clone()]);
    let dir = tempfile::tempdir().unwrap();
    let content = common::noise(size);
    let file = dir.path().join("big");
    std::fs::write(&file, &content).unwrap();
    Both {
        receiver,
        computer,
        sender,
        link,
        first,
        other,
        _dir: dir,
        file,
        content,
    }
}

type Log = Arc<Mutex<Vec<(Instant, String)>>>;

fn note(log: &Log, what: impl Into<String>) {
    log.lock().unwrap().push((Instant::now(), what.into()));
}

impl Both {
    async fn attempt(&self, log: &Log, resumed: &Arc<Mutex<u64>>) -> Result<SendReport, Error> {
        let session = self
            .sender
            .connect_v2(&self.link, 2 * SOON, Some(&profile()))
            .await?;
        note(log, "connected");
        let items = v2::from_paths(std::slice::from_ref(&self.file))
            .unwrap()
            .items;
        let (log, seen) = (log.clone(), resumed.clone());
        let options = SendOptions {
            delivery_id: Some("d".into()),
            max_rate: std::num::NonZeroU64::new(MIB as u64),
            events: Events::new(move |event| match event {
                Event::Resumed(bytes) => {
                    note(&log, "resumed");
                    *seen.lock().unwrap() = bytes;
                }
                Event::Accepted => note(&log, "accepted"),
                _ => {}
            }),
            ..SendOptions::default()
        };
        session.send(items, self.link.token.as_ref(), options).await
    }

    /// Sends the file as the command does: up to three attempts, with its waits.
    /// Returns the last report, how many attempts it took and what was kept.
    async fn send(&self, log: &Log) -> (Result<SendReport, Error>, u32, u64) {
        let resumed = Arc::default();
        for nth in 1.. {
            let sent = self.attempt(log, &resumed).await;
            let why = match &sent {
                Ok(report) if report.arrived() => "arrived".into(),
                Ok(report) => format!("ended: {:?}", report.error),
                Err(error) => format!("failed: {error}"),
            };
            note(log, why);
            if nth == 3 || sent.as_ref().is_ok_and(SendReport::arrived) {
                let resumed = *resumed.lock().unwrap();
                return (sent, nth, resumed);
            }
            tokio::time::sleep(Duration::from_secs(1 << nth)).await;
        }
        unreachable!()
    }

    /// The home relay of the receiver.
    fn home(&self) -> String {
        let homes = self.receiver.node.endpoint().home_relay_status().get();
        homes[0].url().to_string()
    }

    fn came(&self) -> u64 {
        let parts = common::partials(&self.receiver.host.inbox.join("in"));
        let sizes = parts.iter().flat_map(std::fs::metadata).map(|m| m.len());
        sizes.max().unwrap_or(0)
    }

    /// Notes each time that more of the file is on the receiver's disk after
    /// `quiet`, and when a peer is at home on the other relay.
    async fn watch(&self, log: &Log) {
        let (mut had, mut last) = (self.came(), Instant::now());
        let mut homes = [false; 2];
        loop {
            let now = self.came();
            if now > had {
                if last.elapsed() > Duration::from_secs(1) {
                    note(log, format!("bytes again after {:?}", last.elapsed()));
                }
                (had, last) = (now, Instant::now());
            }
            let nodes = [("sender", &self.sender), ("receiver", &self.receiver.node)];
            for ((name, node), there) in nodes.into_iter().zip(&mut homes) {
                let status = node.endpoint().home_relay_status().get();
                let moved = status
                    .iter()
                    .any(|s| s.is_connected() && s.url().as_str() == self.other.url);
                if moved != *there {
                    *there = moved;
                    note(log, format!("{name} at home on the other: {moved}"));
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Cuts the relay in the middle of a file, which goes on over the other one.
async fn cut(apart: bool, way: Way) {
    let both = both(apart, 3 * MIB).await;
    let log = Log::default();
    let cut = Mutex::new(Instant::now());
    let cutting = async {
        until("a part came", || both.came() > MIB as u64).await;
        *cut.lock().unwrap() = Instant::now();
        both.first.set(way);
    };
    let sending = async { tokio::join!(both.send(&log), cutting).0 };
    let (sent, attempts, resumed) = tokio::select! {
        sent = sending => sent,
        () = both.watch(&log) => unreachable!(),
    };
    let cut = *cut.lock().unwrap();
    let log = log.lock().unwrap();
    let mut said = format!("== {way:?}, apart: {apart}: {attempts} attempts, from {resumed}\n");
    for (at, what) in &*log {
        let after = at.saturating_duration_since(cut).as_secs_f64();
        let before = cut.saturating_duration_since(*at).as_secs_f64();
        said += &format!("{:8.3} s  {what}\n", after - before);
    }
    println!("{said}");
    let sent = sent.unwrap();
    assert!(sent.arrived(), "{sent:?}");
    assert_eq!(sent.path, Some(ActivePath::Relay(both.other.url.clone())));
    assert!(resumed > 0, "it began again");
    assert_eq!(
        both.receiver.files(),
        [("in/big".into(), both.content.clone())]
    );
    let again = log
        .iter()
        .filter(|(at, _)| *at > cut)
        .find(|(_, what)| what.starts_with("bytes again"));
    // About 5 s for one that stopped and 8 s for a silent one, on a computer with nothing
    // else to do. QUIC alone takes 30 s.
    let after = again.unwrap().0 - cut;
    assert!(after < Duration::from_secs(20), "{after:?}");
}

/// The file has to arrive in one attempt over the first relay, whatever `goes_on`
/// does to the relays meanwhile.
async fn stays(apart: bool, goes_on: impl AsyncFnOnce(&Both)) {
    let both = Arc::new(both(apart, 4 * MIB).await);
    let log = Log::default();
    let sending = both.computer.spawn({
        let (both, log) = (both.clone(), log.clone());
        async move { both.send(&log).await }
    });
    let meanwhile = async {
        until("a part came", || both.came() > MIB as u64).await;
        goes_on(&both).await;
    };
    let (sending, ()) = tokio::join!(sending, meanwhile);
    let (sent, attempts, _) = sending.unwrap();
    let sent = sent.unwrap();
    assert!(sent.arrived(), "{sent:?}");
    assert_eq!(attempts, 1, "{:?}", log.lock().unwrap());
    assert_eq!(sent.path, Some(ActivePath::Relay(both.first.url.clone())));
    assert_eq!(
        both.receiver.files(),
        [("in/big".into(), both.content.clone())]
    );
}

const LOSSY: Way = Way::Lossy(Duration::from_millis(500));

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_stays_on_a_slow_and_lossy_relay() {
    stays(false, async |both| both.first.set(LOSSY)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_at_home_elsewhere_stays_on_a_slow_and_lossy_relay() {
    stays(true, async |both| both.first.set(LOSSY)).await;
}

/// This device lost its network for a moment: no relay answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_outlasts_six_seconds_without_any_relay() {
    stays(false, async |both| {
        let all = [&both.first, &both.other];
        for relay in all {
            relay.set(Way::Silent);
        }
        tokio::time::sleep(Duration::from_secs(6)).await;
        for relay in all {
            relay.set(Way::Open);
        }
    })
    .await;
}

/// The sender sleeps for a moment. The relay of the receiver works, and another
/// that is a little faster is no reason to leave it.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_outlasts_six_seconds_without_the_sender() {
    stays(false, async |both| {
        both.computer
            .spawn(async { std::thread::sleep(Duration::from_secs(6)) });
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(both.home(), both.first.url);
    })
    .await;
}

/// iroh may change the home relay for one that is only a little faster.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_stays_when_the_receiver_changes_its_home() {
    stays(false, async |both| {
        let url = both.other.url.parse::<iroh::RelayUrl>().unwrap();
        let endpoint = both.receiver.node.endpoint();
        endpoint
            .insert_relay(url.clone(), Arc::new(url.into()))
            .await;
        until("the home changed", || both.home() == both.other.url).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_leaves_a_relay_that_stopped() {
    cut(false, Way::Closed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_leaves_a_silent_relay() {
    cut(false, Way::Silent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_at_home_elsewhere_leaves_a_relay_that_stopped() {
    cut(true, Way::Closed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_at_home_elsewhere_leaves_a_silent_relay() {
    cut(true, Way::Silent).await;
}

/// Under `private_only` the other relay of a link is not on the list, so it is
/// not asked whether the peer answers there.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_private_relay_leads_to_no_relay_that_is_not_listed() {
    no_way_but_relays();
    let (listed, other) = (Relay::start(Way::Open).await, Relay::start(Way::Open).await);
    let options = NodeOptions {
        internet: true,
        route_policy: v2::RoutePolicy::PrivateOnly,
        private: Private {
            relays: vec![listed.url.clone()],
            // Trusted, so that a call would go through.
            authorities: [&listed, &other]
                .map(|r| r.servers.certificate.as_str())
                .concat()
                .into_bytes(),
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let receiver = Receiver::as_peer(options.clone(), true, FolderOptions::default()).await;
    let token = receiver.token(Grant::Push("in".into()), None);
    let mut link = receiver.link(Mode::Push, Some(&token)).await;
    link.relays.push(other.url.clone());
    let sender = Node::start(options).await.unwrap();
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    listed.set(Way::Silent);
    tokio::time::sleep(Duration::from_secs(5)).await;
    listed.set(Way::Open);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "hello").unwrap();
    let items = v2::from_paths(&[dir.path().join("a")]).unwrap().items;
    let sent = session
        .send(items, link.token.as_ref(), SendOptions::default())
        .await;
    assert!(sent.unwrap().arrived());
    assert_eq!(other.calls.load(Ordering::Relaxed), 0);
}
