//! A relay dies in the middle of a transfer, and the next attempt goes over
//! another one: how long that takes, and that a slow relay is not left for it.
//! docs/benchmarks/relay-candidates.md has the numbers.

#![cfg(debug_assertions)]
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/door.rs"]
mod door;
#[path = "common/private.rs"]
mod servers;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use common::{Receiver, SOON, profile, until};
use door::{Relay, Way};
use iroh::Watcher;
use peerdrop::link::{Link, Mode};
use peerdrop::token::Grant;
use peerdrop::{
    ActivePath, Error, Event, Events, FolderOptions, Node, NodeOptions, Private, SendOptions,
    SendReport, Server, v2,
};

const MIB: usize = 1024 * 1024;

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
    /// Of the receiver.
    options: NodeOptions,
    /// How many connections came to the first one before the sender started.
    before: usize,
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
    let before = first.calls.load(Ordering::Relaxed);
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
        options: options([&first, &other]),
        before,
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

    /// Has the receiver measure its relays. The other one is faster.
    async fn change_home(&self) {
        let url = self.other.url.parse::<iroh::RelayUrl>().unwrap();
        let endpoint = self.receiver.node.endpoint();
        endpoint
            .insert_relay(url.clone(), Arc::new(url.into()))
            .await;
        until("the home changed", || self.home() == self.other.url).await;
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

/// The sender hears nothing more over the first relay, but the receiver does:
/// also that the sender ends the connection with `Done` in the middle of the
/// file. It keeps what it has for the next attempt.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_hears_the_sender_leave_keeps_its_part() {
    let mut both = both(true, 4 * MIB).await;
    let log = Log::default();
    let meanwhile = async {
        until("a part came", || both.came() > MIB as u64).await;
        // Before the move, which can take longer than the rest of the file.
        both.first.set(Way::LaterDeaf(both.before));
        both.change_home().await;
    };
    let ((sent, attempts, resumed), ()) = tokio::join!(both.send(&log), meanwhile);
    assert!(sent.unwrap().arrived());
    assert!(attempts > 1 && resumed > 0, "{:?}", log.lock().unwrap());
    // It closes its own side too, which can hide that the peer was first. Had it
    // heard nothing, it would have timed out.
    let error = both.receiver.report().await.error.unwrap().to_string();
    assert!(error.contains("connection lost: closed"), "{error}");
    assert_eq!(both.receiver.files().len(), 1);
}

/// The other way round: the receiver ends the first connection with `Done`.
#[tokio::test(flavor = "multi_thread")]
async fn a_sender_that_hears_the_receiver_leave_goes_on() {
    let mut both = both(false, 3 * MIB).await;
    // A second node for the same inbox, so that the test holds the connection.
    let node = Node::start(both.options.clone()).await.unwrap();
    node.endpoint().online().await;
    both.link = node.link(Mode::Push, both.link.token.clone()).await;
    let me = node.id();
    let host = both.receiver.host.clone();
    tokio::spawn(async move {
        while let Some(incoming) = node.endpoint().accept().await {
            let conn = incoming.await.unwrap();
            let (serving, me, by) = (conn.clone(), me.clone(), host.clone());
            tokio::spawn(async move { Server::default().serve(serving, &me, &*by).await });
            let part = host.inbox.join("in");
            let sizes = || {
                common::partials(&part)
                    .into_iter()
                    .flat_map(std::fs::metadata)
            };
            if host.offers.lock().unwrap().is_empty() {
                until("a part came", || sizes().any(|m| m.len() > MIB as u64)).await;
                conn.close(0u32.into(), b"");
            }
        }
    });
    let log = Log::default();
    let (sent, attempts, resumed) = both.send(&log).await;
    let log = log.lock().unwrap();
    assert!(sent.unwrap().arrived());
    assert!(attempts == 2 && resumed > 0, "{log:?}");
    // "closed by peer: 0", or "closed" when this side closed it too meanwhile.
    let left = "Connection(\"connection lost: closed";
    assert!(log.iter().any(|(_, what)| what.contains(left)), "{log:?}");
}

/// Its peers sleep, and its relay works. One question tells it so for all of
/// them, and the strangers get none.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_asks_once_for_all_silent_peers() {
    let both = Arc::new(both(false, 6 * MIB).await);
    let mut sending = Vec::new();
    let mut strangers = Vec::new();
    let computer = both.computer.clone();
    for nth in 0..6 {
        let (link, options) = (both.link.clone(), both.options.clone());
        let start = async move {
            let node = Node::start(options).await.unwrap();
            let session = node.connect_v2(&link, 2 * SOON, Some(&profile())).await;
            (node, session.unwrap())
        };
        let (node, session) = computer.spawn(start).await.unwrap();
        if nth % 2 == 0 {
            strangers.push((node, session));
            continue;
        }
        let both = both.clone();
        sending.push(both.computer.clone().spawn(async move {
            let _node = node;
            let items = v2::from_paths(std::slice::from_ref(&both.file))
                .unwrap()
                .items;
            let options = SendOptions {
                delivery_id: Some(format!("d{nth}")),
                max_rate: std::num::NonZeroU64::new(MIB as u64),
                ..SendOptions::default()
            };
            session.send(items, both.link.token.as_ref(), options).await
        }));
    }
    let parts = || common::partials(&both.receiver.host.inbox.join("in")).len();
    until("each file began", || parts() >= sending.len()).await;
    let came = both.first.servers.came();
    both.computer
        .spawn(async { std::thread::sleep(Duration::from_secs(5)) });
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(both.first.servers.came() - came, 1);
    for sent in sending {
        assert!(sent.await.unwrap().unwrap().arrived());
    }
}

/// One peer sleeps, and a second one falls asleep later. The question for the
/// second has no answer at first, which says nothing against the relay.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_silent_peer_casts_no_doubt_on_the_relay() {
    let both = Arc::new(both(false, 6 * MIB).await);
    // So that an answer takes longer than 1 s, and the other is far faster.
    both.first.set(Way::Late(Duration::from_millis(150)));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let computers = [both.computer.clone(), runtime.handle().clone()];
    // A runtime must not be dropped in a task.
    std::mem::forget(runtime);
    let sending = computers.clone().map(|computer| {
        let both = both.clone();
        computer.spawn(async move {
            let node = Node::start(both.options.clone()).await.unwrap();
            let session = node
                .connect_v2(&both.link, 2 * SOON, Some(&profile()))
                .await;
            let items = v2::from_paths(std::slice::from_ref(&both.file))
                .unwrap()
                .items;
            let options = SendOptions {
                max_rate: std::num::NonZeroU64::new(MIB as u64),
                ..SendOptions::default()
            };
            let session = session.unwrap();
            session.send(items, both.link.token.as_ref(), options).await
        })
    });
    let parts = || common::partials(&both.receiver.host.inbox.join("in")).len();
    until("each file began", || parts() == 2).await;
    for computer in computers {
        computer.spawn(async { std::thread::sleep(Duration::from_secs(5)) });
        // The question for the first is answered by then, so the second has its own.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(both.home(), both.first.url);
    both.first.set(Way::Open);
    for sent in sending {
        assert!(sent.await.unwrap().unwrap().arrived());
    }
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
    if apart {
        // A relay that only the link names never becomes one of the sender's own.
        let own = both.sender.link(Mode::Push, None).await.relays;
        assert!(!own.is_empty() && !own.contains(&both.first.url), "{own:?}");
    }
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
        both.change_home().await;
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

/// A link lives longer than a relay does: with two relays of one's own, a link
/// that was made before the first one died still leads over the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_outlives_the_first_of_two_private_relays() {
    no_way_but_relays();
    let (first, other) = (
        Relay::start(Way::Open).await,
        Relay::start(Way::Closed).await,
    );
    let options = NodeOptions {
        internet: true,
        route_policy: v2::RoutePolicy::PrivateOnly,
        private: Private {
            relays: vec![first.url.clone(), other.url.clone()],
            authorities: [&first, &other]
                .map(|r| r.servers.certificate.as_str())
                .concat()
                .into_bytes(),
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let receiver = Receiver::as_peer(options.clone(), true, FolderOptions::default()).await;
    at_home(&receiver.node, &first).await;
    let token = receiver.token(Grant::Push("in".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    other.set(Way::Open);
    first.set(Way::Closed);
    at_home(&receiver.node, &other).await;
    let sender = Node::start(options).await.unwrap();
    at_home(&sender, &other).await;
    let old = sender.connect_v2(&link, SOON, Some(&profile())).await;
    old.unwrap();
}
