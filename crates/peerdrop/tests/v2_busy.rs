//! A busy receiver stays within its limits, and takes a normal transfer again
//! once its capacity returns: the room it reserves on a drive (§9.2), the
//! questions strangers may have open (§8.5), and the transfers one peer may
//! run at once (§4.2). Each limit is reached and exceeded alone, then freed by
//! an end, a cancel and a lost connection. And a busy delivery: a retry waits
//! for its turn while the earlier sender lives, and gets it soon once that one
//! is dead (§9.4).
//!
//! Use four runtime workers for all handle counts. On a Windows machine
//! with 32 logical processors, warm-up added 10–12 handles before leveling
//! off. Keep the same resource limits regardless of the number of CPUs.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/process.rs"]
mod process;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::token::Grant;
use peerdrop::v2::{Persistent, Session};
use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{
    Canceller, Error, Event, Events, FetchOptions, Node, Outgoing, SendEnd, SendOptions,
    SendReport, Source, SourceReader, v2,
};
use process::{allocated, handles};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

#[global_allocator]
static COUNTING: process::Counting = process::Counting;

/// How often a full receiver is asked again while it is full.
const REFUSALS: usize = 20;

/// Refusals hold nothing: the memory and handles of `REFUSALS` of them stay
/// below `most` bytes and what they would take if each kept a handle. Threads
/// that the runtime starts under load take a few.
async fn refusals_hold_nothing(most: usize, refuse: impl AsyncFn()) {
    refuse().await;
    let (memory, open) = (allocated(), handles());
    for _ in 0..REFUSALS {
        refuse().await;
    }
    // A closed connection lingers a moment while it drains (on GitHub's Linux
    // 20 refusals still held 1.8 MB right after): what leaks never goes.
    let settled = std::time::Instant::now() + Duration::from_secs(5);
    let mut grown = allocated().saturating_sub(memory);
    while grown >= most && std::time::Instant::now() < settled {
        tokio::time::sleep(Duration::from_millis(100)).await;
        grown = allocated().saturating_sub(memory);
    }
    assert!(grown < most, "{grown} bytes more after {REFUSALS} refusals");
    let more = handles().saturating_sub(open);
    assert!(
        more < REFUSALS / 2,
        "{more} handles more after {REFUSALS} refusals"
    );
}

/// What the test host keeps of each connection, which an app need not.
fn forget(receiver: &Receiver) {
    receiver.host.offers.lock().unwrap().clear();
    receiver.host.sessions.lock().unwrap().clear();
}

/// How long a fresh transfer may take once the receiver has room again.
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
enum Release {
    Completion,
    Cancel,
    Disconnect,
}

/// A file of `size` whose bytes come only as the test writes them.
fn held(name: &str, size: usize) -> (Outgoing, DuplexStream) {
    let (writer, reader) = tokio::io::duplex(1 << 16);
    let reader = Mutex::new(Some(reader));
    let mut outgoing = known(name, size);
    outgoing.source = Some(Source::new(move || {
        let reader: SourceReader = Box::pin(reader.lock().unwrap().take().expect("read once"));
        Box::pin(async { Ok(reader) })
    }));
    (outgoing, writer)
}

/// The sender sends no less than half of its 256 KiB chunks at once.
const LIMIT: usize = 1 << 20;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_drive_takes_a_whole_transfer_again_once_its_room_is_free() {
    let drive = Drive::with(LIMIT as u64, None).await;
    let inbox = drive.receiver.host.inbox.clone();
    let mut saved = Vec::new();
    for release in [Release::Completion, Release::Cancel, Release::Disconnect] {
        let name = format!("{release:?}");
        let (item, mut writer) = held(&name, LIMIT);
        let holder = node(None).await;
        let canceller = Canceller::default();
        let options = SendOptions {
            cancel: canceller.token(),
            ..SendOptions::default()
        };
        let sending = tokio::spawn({
            let (holder, link) = (holder.clone(), drive.link.clone());
            async move {
                let session = holder.connect_v2(&link, SOON, Some(&profile())).await;
                session.unwrap().send(vec![item], None, options).await
            }
        });
        // The transfer that holds all the room goes on.
        let half = noise(LIMIT);
        writer.write_all(&half[..LIMIT / 2]).await.unwrap();
        let written = || {
            partials(&inbox)
                .iter()
                .map(|p| p.metadata().unwrap().len())
                .sum::<u64>()
        };
        until("a part of it is on the drive", || written() > 0).await;

        refusals_hold_nothing(1 << 20, async || {
            // The test host keeps every offer and session, with its connection.
            forget(&drive.receiver);
            let report = drive.send(vec![known("small", 1)]).await;
            assert_eq!(report.declined, Some(DeclineReason::StorageFull));
        })
        .await;
        let report = drive.send(vec![pipe("pipe", 1)]).await;
        assert_eq!(
            report.items[0].end,
            SendEnd::Failed(FailReason::StorageFull)
        );

        match release {
            Release::Completion => {
                writer.write_all(&half[LIMIT / 2..]).await.unwrap();
                drop(writer);
            }
            Release::Cancel => canceller.cancel(),
            Release::Disconnect => holder.close().await,
        }
        let report = tokio::time::timeout(SOON, sending).await.unwrap().unwrap();
        match release {
            Release::Completion => {
                assert!(report.unwrap().arrived());
                saved.push(name.clone());
            }
            Release::Cancel => assert!(report.unwrap().cancelled),
            Release::Disconnect => assert!(report.is_err() || report.unwrap().error.is_some()),
        }
        holder.close().await;

        // Every reservation is back: what is left of the drive fits to the
        // byte, and one byte more does not.
        let room = LIMIT - written() as usize;
        let over = drive.send(vec![known("over", room + 1)]).await;
        assert_eq!(
            over.declined,
            Some(DeclineReason::StorageFull),
            "{release:?}"
        );
        let fresh = format!("after-{name}");
        let sent = tokio::time::timeout(DEADLINE, drive.send(vec![known(&fresh, room)]));
        assert!(sent.await.unwrap().arrived(), "{release:?}");
        let files = drive.receiver.files();
        let (_, bytes) = files.iter().find(|(n, _)| *n == fresh).unwrap();
        assert_eq!(blake3::hash(bytes), blake3::hash(&noise(room)));
        saved.push(fresh);
    }
    // Nothing that was stopped has a name.
    saved.sort();
    assert_eq!(drive.receiver.names(), saved);
}

/// The questions that strangers may have open at once (§8.5).
const QUESTIONS: usize = 8;

/// A peer this receiver does not know, whose offer of one small file waits for
/// the person here.
struct Stranger {
    node: Node,
    name: String,
    canceller: Canceller,
    sent: tokio::task::JoinHandle<Result<SendReport, Error>>,
}

impl Stranger {
    async fn offer(link: &Link, name: &str) -> Self {
        let node = node(None).await;
        let canceller = Canceller::default();
        let options = SendOptions {
            cancel: canceller.token(),
            delivery_id: Some(name.into()),
            ..SendOptions::default()
        };
        let sent = tokio::spawn({
            let (node, link, items) = (node.clone(), link.clone(), vec![known(name, 1000)]);
            async move {
                let session = node.connect_v2(&link, SOON, Some(&profile())).await?;
                session.send(items, None, options).await
            }
        });
        Self {
            node,
            name: name.into(),
            canceller,
            sent,
        }
    }

    /// Offers once a place is free: until then each try is told `busy`.
    async fn when_asked(link: &Link, name: &str, receiver: &Receiver) -> Self {
        let asked = || receiver.host.offers.lock().unwrap().len();
        let start = std::time::Instant::now();
        loop {
            let before = asked();
            let stranger = Self::offer(link, name).await;
            until("asked, or told to wait", || {
                asked() > before || stranger.sent.is_finished()
            })
            .await;
            if asked() > before {
                return stranger;
            }
            let report = stranger.report().await;
            assert_eq!(report.unwrap().declined, Some(DeclineReason::Busy));
            assert!(start.elapsed() < SOON, "no place came free");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn report(self) -> Result<SendReport, Error> {
        let report = tokio::time::timeout(SOON, self.sent)
            .await
            .unwrap()
            .unwrap();
        self.node.close().await;
        report
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_ask_again_once_their_questions_are_answered_or_given_up() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let host = receiver.host.clone();
    let asked = || host.offers.lock().unwrap().len();

    // A transfer that was taken before the person got busy goes on.
    let (item, mut writer) = held("admitted", LIMIT);
    let admitted = node(None).await;
    let taken = tokio::spawn({
        let (admitted, link) = (admitted.clone(), link.clone());
        async move {
            let session = admitted.connect_v2(&link, SOON, Some(&profile())).await;
            session
                .unwrap()
                .send(vec![item], None, SendOptions::default())
                .await
        }
    });
    let bytes = noise(LIMIT);
    writer.write_all(&bytes[..LIMIT / 2]).await.unwrap();
    let idle = std::time::Instant::now();
    let inbox = host.inbox.clone();
    until("a part of it is on the drive", || {
        !partials(&inbox).is_empty()
    })
    .await;

    host.answer.send_replace(None);
    let mut strangers = Vec::new();
    for n in 0..QUESTIONS {
        strangers.push(Stranger::offer(&link, &format!("s{n}")).await);
    }
    until("every place is taken", || asked() == 1 + QUESTIONS).await;
    let knocker = node(None).await;
    refusals_hold_nothing(1 << 20, async || {
        host.sessions.lock().unwrap().clear();
        let session = knocker.connect_v2(&link, SOON, Some(&profile())).await;
        let items = vec![known("late", 1)];
        let report = session
            .unwrap()
            .send(items, None, SendOptions::default())
            .await;
        assert_eq!(report.unwrap().declined, Some(DeclineReason::Busy));
    })
    .await;
    assert_eq!(asked(), 1 + QUESTIONS, "nobody else was asked");
    if let Err(error) = writer.write_all(&bytes[LIMIT / 2..]).await {
        // How the receiver ended it reaches the sender's report.
        let report = tokio::time::timeout(SOON, taken).await;
        panic!("{error} after {:?} idle; {report:?}", idle.elapsed());
    }
    drop(writer);
    let taken = tokio::time::timeout(SOON, taken).await.unwrap().unwrap();
    assert!(taken.unwrap().arrived());

    // Given up: its place is free.
    let mut given_up = Vec::new();
    let cancelled = strangers.remove(0);
    cancelled.canceller.cancel();
    given_up.push(cancelled.name.clone());
    assert!(cancelled.report().await.unwrap().cancelled);
    strangers.push(Stranger::when_asked(&link, "after-cancel", &receiver).await);
    // Gone: so is its place.
    let lost = strangers.remove(0);
    lost.node.close().await;
    given_up.push(lost.name.clone());
    let _ = lost.report().await;
    strangers.push(Stranger::when_asked(&link, "after-disconnect", &receiver).await);

    // Answered: every place is free, and no more than before.
    let mut saved = vec!["admitted".to_owned()];
    host.answer.send_replace(Some(Ok(())));
    for stranger in strangers.drain(..) {
        saved.push(stranger.name.clone());
        assert!(stranger.report().await.unwrap().arrived());
    }
    host.answer.send_replace(None);
    let before = asked();
    for n in 0..QUESTIONS {
        strangers.push(Stranger::offer(&link, &format!("again{n}")).await);
    }
    until("every place is taken again", || {
        asked() == before + QUESTIONS
    })
    .await;
    let late = Stranger::offer(&link, "late").await;
    assert_eq!(
        late.report().await.unwrap().declined,
        Some(DeclineReason::Busy)
    );
    host.answer.send_replace(Some(Ok(())));
    for stranger in strangers.drain(..) {
        saved.push(stranger.name.clone());
        assert!(stranger.report().await.unwrap().arrived());
    }

    // A fresh one goes straight through, whole.
    let fresh = Stranger::offer(&link, "fresh").await;
    let report = tokio::time::timeout(DEADLINE, fresh.sent)
        .await
        .unwrap()
        .unwrap();
    assert!(report.unwrap().arrived());
    fresh.node.close().await;
    saved.push("fresh".into());
    let files = receiver.files();
    let (_, got) = files.iter().find(|(name, _)| name == "fresh").unwrap();
    assert_eq!(blake3::hash(got), blake3::hash(&noise(1000)));
    // Nothing given up has a name.
    saved.sort();
    assert_eq!(receiver.names(), saved);
    assert!(given_up.iter().all(|name| !saved.contains(name)));
    for node in [admitted, knocker] {
        node.close().await;
    }
}

/// A transfer over `session` of a file that comes only as the test writes it.
struct Running {
    writer: DuplexStream,
    canceller: Canceller,
    sent: tokio::task::JoinHandle<Result<SendReport, Error>>,
}

impl Running {
    fn start(session: &Persistent, name: &str) -> Self {
        let (item, writer) = held(name, LIMIT);
        let canceller = Canceller::default();
        let options = SendOptions {
            cancel: canceller.token(),
            ..SendOptions::default()
        };
        let session = session.clone();
        let sent = tokio::spawn(async move { session.send(vec![item], None, options).await });
        Self {
            writer,
            canceller,
            sent,
        }
    }

    async fn report(self) -> Result<SendReport, Error> {
        drop(self.writer);
        tokio::time::timeout(SOON, self.sent)
            .await
            .unwrap()
            .unwrap()
    }
}

fn send_later(
    session: &Persistent,
    name: &str,
) -> tokio::task::JoinHandle<Result<SendReport, Error>> {
    let (session, items) = (session.clone(), vec![known(name, 1000)]);
    tokio::spawn(async move { session.send(items, None, SendOptions::default()).await })
}

/// Waits for its turn: the receiver has not heard of it yet.
async fn waits(
    sent: &tokio::task::JoinHandle<Result<SendReport, Error>>,
    there: &Receiver,
    offers: usize,
) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sent.is_finished(), "it did not wait");
    assert_eq!(there.host.offers.lock().unwrap().len(), offers);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_starts_another_transfer_once_one_of_its_own_ends() {
    let (here, there) = (Receiver::start(true).await, Receiver::start(true).await);
    let link = there.link(Mode::Push, None).await;
    let sender = node(None).await;
    let session = sender.connect_v2(&link, SOON, Some(&profile())).await;
    let session = session.unwrap().keep(here.host.clone()).unwrap();
    let most = session
        .negotiated()
        .limits()
        .max_concurrent_transfers
        .unwrap() as usize;
    let inbox = there.host.inbox.clone();
    let bytes = noise(LIMIT);
    // Each file, beside the outboard of its proofs.
    let on_their_way = || {
        let files = partials(&inbox)
            .into_iter()
            .filter(|p| p.extension().is_none_or(|e| e != "tree"));
        files.filter(|p| p.metadata().unwrap().len() > 0).count()
    };

    // As many as both allow run, and each makes progress.
    let mut running: Vec<_> = (0..most)
        .map(|n| Running::start(&session, &format!("r{n}")))
        .collect();
    for transfer in &mut running {
        transfer
            .writer
            .write_all(&bytes[..LIMIT / 2])
            .await
            .unwrap();
    }
    until("each has bytes on the drive", || on_their_way() == most).await;
    let later = send_later(&session, "after-completion");
    waits(&later, &there, most).await;
    // Those that wait hold their own task and nothing of a connection. Such a
    // task took about 56 KB on GitHub's Linux (1.1 MB for 20), and a kept
    // connection would add about 80 KB more to each.
    let queued = Mutex::new(Vec::new());
    refusals_hold_nothing((REFUSALS * 100) << 10, async || {
        queued.lock().unwrap().push(send_later(&session, "queued"));
    })
    .await;
    for queued in queued.into_inner().unwrap() {
        queued.abort();
    }
    waits(&later, &there, most).await;

    // One ends: the next starts.
    let mut done = running.remove(0);
    done.writer.write_all(&bytes[LIMIT / 2..]).await.unwrap();
    assert!(done.report().await.unwrap().arrived());
    let later = tokio::time::timeout(SOON, later).await.unwrap().unwrap();
    assert!(later.unwrap().arrived());

    // Full again, to the same number: one is cancelled, and the next starts.
    let mut again = Running::start(&session, &format!("r{most}"));
    again.writer.write_all(&bytes[..LIMIT / 2]).await.unwrap();
    running.push(again);
    until("each has bytes on the drive", || on_their_way() == most).await;
    let later = send_later(&session, "after-cancel");
    waits(&later, &there, most + 2).await;
    let cancelled = running.remove(0);
    cancelled.canceller.cancel();
    assert!(cancelled.report().await.unwrap().cancelled);
    let later = tokio::time::timeout(SOON, later).await.unwrap().unwrap();
    assert!(later.unwrap().arrived());

    // The connection goes, and every transfer on it with it.
    sender.close().await;
    for transfer in running {
        let report = transfer.report().await;
        assert!(report.is_err() || report.unwrap().error.is_some());
    }

    // A fresh one goes straight through, whole.
    let fresh = node(None).await;
    let session = fresh.connect_v2(&link, SOON, Some(&profile())).await;
    let session = session.unwrap().keep(here.host.clone()).unwrap();
    let sent = tokio::time::timeout(
        DEADLINE,
        session.send(vec![known("fresh", LIMIT)], None, SendOptions::default()),
    );
    assert!(sent.await.unwrap().unwrap().arrived());
    let files = there.files();
    let (_, got) = files.iter().find(|(name, _)| name == "fresh").unwrap();
    assert_eq!(blake3::hash(got), blake3::hash(&bytes));
    // Nothing stopped has a name.
    assert_eq!(
        there.names(),
        ["after-cancel", "after-completion", "fresh", "r0"]
    );
    tokio::time::timeout(SOON, session.end()).await.unwrap();
    for node in [&fresh, &here.node, &there.node] {
        node.close().await;
    }
}

/// Sends a file as the delivery `d`, read from `source` if there is one. Also
/// returns how many bytes the receiver had already.
async fn deliver(session: Session, path: &Path, source: Option<Source>) -> (SendReport, u64) {
    let mut items = v2::from_paths(&[path.to_owned()]).unwrap().items;
    if source.is_some() {
        items[0].source = source;
    }
    let resumed = Arc::new(AtomicU64::new(0));
    let seen = resumed.clone();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        events: Events::new(move |event| {
            if let Event::Resumed(bytes) = event {
                seen.store(bytes, Relaxed);
            }
        }),
        ..SendOptions::default()
    };
    let report = session.send(items, None, options).await.unwrap();
    (report, resumed.load(Relaxed))
}

/// Until the first [`PART`] of a file is on disk in `folder`.
async fn started(folder: &Path) {
    until("the part is on disk", || {
        let parts = partials(folder);
        let mut sizes = parts.iter().flat_map(std::fs::metadata);
        sizes.any(|m| m.len() as usize >= PART - 32)
    })
    .await;
}

/// Two programs with one key and one delivery. The first says nothing for long,
/// as its file does not come, but it lives: it keeps its turn, and there is one
/// copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_sender_that_says_nothing_keeps_its_turn() {
    let (first, second) = (node(Some([26; 32])).await, node(Some([26; 32])).await);
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let (mut more, rest) = tokio::io::duplex(1024);
    let start = std::io::Cursor::new(whole[..PART].to_vec());
    let reader = Mutex::new(Some(start.chain(rest)));
    let slow = Source::new(move || {
        let reader: SourceReader = Box::pin(reader.lock().unwrap().take().unwrap());
        Box::pin(async move { Ok(reader) })
    });
    let dial = async |from: &Node| {
        from.connect_v2(&link, SOON, Some(&profile()))
            .await
            .unwrap()
    };
    let retry = async {
        started(&receiver.host.inbox).await;
        let mut sending = Box::pin(deliver(dial(&second).await, &path, None));
        let early = tokio::time::timeout(Duration::from_secs(10), &mut sending).await;
        assert!(early.is_err(), "{early:?}");
        assert_eq!(receiver.host.offers.lock().unwrap().len(), 1);
        more.write_all(&whole[PART..]).await.unwrap();
        drop(more);
        sending.await
    };
    let first = deliver(dial(&first).await, &path, Some(slow));
    let ((sent, _), (retried, _)) = tokio::join!(first, retry);
    assert!(sent.arrived() && retried.arrived(), "{sent:?} {retried:?}");
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

/// The retry reaches another process that serves the same store: it waits for its
/// turn there too, and the first attempt goes on (§9.4).
#[tokio::test(flavor = "multi_thread")]
async fn a_retry_at_a_second_process_waits_for_the_first() {
    let (first, second) = (node(Some([27; 32])).await, node(Some([27; 32])).await);
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let other = receiver.beside().await;
    let (link, other_link) = (
        receiver.link(Mode::Push, None).await,
        other.link(Mode::Push, None).await,
    );
    let (mut more, rest) = tokio::io::duplex(1024);
    let start = std::io::Cursor::new(whole[..PART].to_vec());
    let reader = Mutex::new(Some(start.chain(rest)));
    let slow = Source::new(move || {
        let reader: SourceReader = Box::pin(reader.lock().unwrap().take().unwrap());
        Box::pin(async move { Ok(reader) })
    });
    let dial = async |from: &Node, link: &Link| {
        from.connect_v2(link, SOON, Some(&profile())).await.unwrap()
    };
    let retry = async {
        started(&receiver.host.inbox).await;
        let mut sending = Box::pin(deliver(dial(&second, &other_link).await, &path, None));
        let early = tokio::time::timeout(Duration::from_secs(5), &mut sending).await;
        assert!(early.is_err(), "it ran beside the first: {early:?}");
        more.write_all(&whole[PART..]).await.unwrap();
        drop(more);
        sending.await
    };
    let first = deliver(dial(&first, &link).await, &path, Some(slow));
    let ((sent, _), (retried, _)) = tokio::join!(first, retry);
    assert!(sent.arrived() && retried.arrived(), "{sent:?} {retried:?}");
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

/// Who dies in the tests below, and comes back.
const MORTAL: [u8; 32] = [26; 32];
/// Set for a process that is started to be killed: what it does, the link and
/// its folder.
const DOOMED: &str = "PEERDROP_TEST_DOOMED";
/// Far below the 30 s after which the transport gives a silent peer up, with
/// room for a busy machine.
const QUICK: Duration = Duration::from_secs(15);

fn carry_on() -> FetchOptions {
    FetchOptions {
        carry_on: true,
        ..FetchOptions::default()
    }
}

/// Not a test: a process that serves the store in the folder of [`DOOMED`], and
/// writes its link there. It never ends by itself.
#[tokio::test(flavor = "multi_thread")]
async fn doomed_receiver() {
    let Ok(home) = std::env::var(DOOMED) else {
        return;
    };
    let home = Path::new(&home);
    let receiver = Receiver::at(home).await;
    let link = v2::link::expose(&receiver.link(Mode::Push, None).await);
    std::fs::write(home.join("link.new"), link).unwrap();
    std::fs::rename(home.join("link.new"), home.join("link")).unwrap();
    std::future::pending::<()>().await;
}

/// Stop the receiver even if an assertion fails while it serves.
struct Doomed(std::process::Child);

impl Drop for Doomed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Two real processes on one store: the retry waits while the first receives.
/// The system frees the lock of one that is killed, and the retry goes on with
/// its part (§9.4).
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_receiver_leaves_its_turn_to_a_second_process() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let process = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "doomed_receiver"])
        .env(DOOMED, receiver.home())
        .spawn()
        .unwrap();
    let process = Doomed(process);
    let theirs = receiver.home().join("link");
    until("the other process serves", || theirs.exists()).await;
    let theirs = v2::link::parse(&std::fs::read_to_string(theirs).unwrap()).unwrap();
    let (first, second) = (node(Some(MORTAL)).await, node(Some(MORTAL)).await);
    let session = first.connect_v2(&theirs, SOON, Some(&profile())).await;
    let (session, slow) = (session.unwrap(), stuck(path.clone()));
    let at = path.clone();
    let cut = tokio::spawn(async move { deliver(session, &at, Some(slow)).await });
    started(&receiver.host.inbox).await;

    let session = second.connect_v2(&link, SOON, Some(&profile())).await;
    let mut retry = Box::pin(deliver(session.unwrap(), &path, None));
    let early = tokio::time::timeout(Duration::from_secs(3), &mut retry).await;
    assert!(early.is_err(), "it ran beside the first: {early:?}");
    drop(process);
    let killed = Instant::now();
    let (report, resumed) = retry.await;
    assert!(report.arrived(), "{report:?}");
    assert!(killed.elapsed() < QUICK, "{:?}", killed.elapsed());
    assert_eq!(resumed as usize, PART - 32);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
    cut.abort();
}

/// Not a test: the process that [`doom`] starts. It never ends by itself.
#[tokio::test(flavor = "multi_thread")]
async fn doomed() {
    let Ok(what) = std::env::var(DOOMED) else {
        return;
    };
    let [role, link, dir] = what.split('\n').collect::<Vec<_>>()[..] else {
        panic!("{DOOMED}");
    };
    let (link, dir) = (v2::link::parse(link).unwrap(), Path::new(dir));
    let me = node(Some(MORTAL)).await;
    if role == "send" {
        let mut items = v2::from_paths(&[dir.join("big")]).unwrap().items;
        items[0].source = Some(stuck(dir.join("big")));
        let options = SendOptions {
            delivery_id: Some("d".into()),
            ..SendOptions::default()
        };
        let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
        let _ = session.send(items, None, options).await;
    } else {
        let state = Arc::new(State::new(Files::open(dir.join("state")).unwrap()));
        let (to, token) = (dir.join("to"), link.token.as_ref());
        let _ = fetch_v2(&me, &link, token, &state, &to, carry_on()).await;
    }
}

/// Runs [`doomed`] until a part of the file is in `inbox`, and kills it: it
/// closes nothing.
async fn doom(role: &str, link: &Link, dir: &Path, inbox: &Path) {
    let what = [role, &v2::link::expose(link), dir.to_str().unwrap()].join("\n");
    let mut process = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "doomed"])
        .env(DOOMED, what)
        .spawn()
        .unwrap();
    started(inbox).await;
    process.kill().unwrap();
    process.wait().unwrap();
}

/// The receiver does not wait for the transport to give the dead sender up.
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_sender_is_let_in_again_soon() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    doom("send", &link, home.path(), &receiver.host.inbox).await;

    let me = node(Some(MORTAL)).await;
    let start = Instant::now();
    let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
    let (report, resumed) = deliver(session, &path, None).await;
    let took = start.elapsed();
    println!("let in after {took:?}");
    assert!(report.arrived());
    assert!(took < QUICK, "{took:?}");
    assert_eq!(resumed as usize, PART - 32);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_fetch_is_let_in_again_soon() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let sharer = Receiver::start(false).await;
    let mut item = v2::from_paths(std::slice::from_ref(&path))
        .unwrap()
        .items
        .remove(0);
    let source = item.source.replace(stuck(path));
    sharer.host.extra.lock().unwrap().push(item);
    let token = sharer.token(Grant::Pull("album".into()), None);
    let link = sharer.link(Mode::Pull, Some(&token)).await;
    let to = dir.path().join("to");
    doom("fetch", &link, dir.path(), &to).await;

    sharer.host.extra.lock().unwrap()[0].source = source;
    let me = node(Some(MORTAL)).await;
    let state = Arc::new(State::new(Files::open(dir.path().join("state")).unwrap()));
    let start = Instant::now();
    let secret = link.token.as_ref();
    let report = fetch_v2(&me, &link, secret, &state, &to, carry_on()).await;
    let took = start.elapsed();
    println!("let in after {took:?}");
    assert!(report.unwrap().arrived());
    assert!(took < QUICK, "{took:?}");
    assert!(files_in(&to) == [("big".to_owned(), whole)]);
}

/// Rivals on networks that a test can spoil. Over iroh, each would find other
/// ways to the receiver.
#[cfg(feature = "lan-quic")]
mod over_a_network {
    use std::net::SocketAddr;

    use peerdrop::lan_quic::LanQuic;

    use super::*;

    /// How the way between two peers is now.
    #[derive(Clone, Copy, PartialEq)]
    enum Way {
        Good,
        /// 300 ms each way, and every tenth packet is lost.
        Bad,
        /// Nothing comes through.
        Cut,
    }

    /// A network between two peers of [`LanQuic`].
    struct Network {
        addr: SocketAddr,
        way: tokio::sync::watch::Sender<Way>,
    }

    impl Network {
        async fn to(there: SocketAddr) -> Self {
            let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
            let near = Arc::new(bind().await.unwrap());
            let far = Arc::new(bind().await.unwrap());
            let addr = near.local_addr().unwrap();
            let (way, now) = tokio::sync::watch::channel(Way::Good);
            tokio::spawn(async move {
                let mut here = None;
                let (mut a, mut b) = (vec![0; 65536], vec![0; 65536]);
                for packet in 1u64.. {
                    let (bytes, out, to) = tokio::select! {
                        got = near.recv_from(&mut a) => {
                            let Ok((len, from)) = got else { continue };
                            here = Some(from);
                            (a[..len].to_vec(), &far, there)
                        }
                        got = far.recv_from(&mut b) => {
                            let (Ok((len, _)), Some(here)) = (got, here) else { continue };
                            (b[..len].to_vec(), &near, here)
                        }
                    };
                    match *now.borrow() {
                        Way::Good => drop(out.try_send_to(&bytes, to)),
                        Way::Bad if packet % 10 > 0 => {
                            let out = out.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                let _ = out.send_to(&bytes, to).await;
                            });
                        }
                        Way::Bad | Way::Cut => {}
                    }
                }
            });
            Self { addr, way }
        }
    }

    /// Two programs with one key send one delivery, each over a network of its own.
    /// The first one is stuck after [`PART`], and the second waits for its turn.
    struct Rivals {
        there: Receiver,
        networks: [Network; 2],
        first: tokio::task::JoinHandle<(SendReport, u64)>,
        second: tokio::task::JoinHandle<(SendReport, u64)>,
        whole: Vec<u8>,
        _home: tempfile::TempDir,
    }

    impl Rivals {
        async fn start(key: u8) -> Self {
            let there = Receiver::start(true).await;
            let bind = |key: u8| LanQuic::bind(&[key; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
            let listener = bind(key);
            let (serving, host) = (listener.clone(), there.host.clone());
            tokio::spawn(async move { serving.serve(host).await });
            let addr = listener.addr().unwrap();
            let id = listener.id();
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("big");
            let whole = noise(1_000_000);
            std::fs::write(&path, &whole).unwrap();
            let networks = [Network::to(addr).await, Network::to(addr).await];
            let dial = async |to: SocketAddr| {
                let me = bind(key + 1);
                let session = me.connect(&id, &[to], Some(&profile())).await.unwrap();
                (me, session)
            };
            let send = |(me, session): (LanQuic, Session), is_stuck: bool| {
                let path = path.clone();
                tokio::spawn(async move {
                    let sent = deliver(session, &path, is_stuck.then(|| stuck(path.clone()))).await;
                    me.close().await;
                    sent
                })
            };
            let first = send(dial(networks[0].addr).await, true);
            started(&there.host.inbox).await;
            let second = send(dial(networks[1].addr).await, false);
            // Until its offer is there and waits, which nothing tells.
            tokio::time::sleep(Duration::from_secs(2)).await;
            Self {
                there,
                networks,
                first,
                second,
                whole,
                _home: home,
            }
        }

        /// The first one keeps its turn for longer than a dead one would.
        async fn nobody_ends(&self) {
            tokio::time::sleep(Duration::from_secs(10)).await;
            assert!(!self.first.is_finished() && !self.second.is_finished());
            assert_eq!(self.there.host.offers.lock().unwrap().len(), 1);
        }
    }

    /// A live sender behind a slow network that loses packets keeps its turn. Once
    /// nothing comes from it any more, the retry is let in, and well before the
    /// 30 s after which QUIC gives it up.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_silence_ends_the_turn_of_a_far_sender() {
        let rivals = Rivals::start(20).await;
        rivals.networks[0].way.send_replace(Way::Bad);
        rivals.nobody_ends().await;
        rivals.networks[0].way.send_replace(Way::Cut);
        let soon = tokio::time::timeout(Duration::from_secs(15), rivals.second).await;
        let (report, resumed) = soon.unwrap().unwrap();
        assert!(report.arrived(), "{report:?}");
        assert_eq!(resumed as usize, PART - 32);
        assert!(rivals.there.files() == [("big".to_owned(), rivals.whole)]);
        rivals.first.abort();
    }

    /// When the retry is silent too, the network is at fault, and nobody is dead.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lost_network_ends_no_turn() {
        let rivals = Rivals::start(30).await;
        for way in [Way::Cut, Way::Good] {
            for network in &rivals.networks {
                network.way.send_replace(way);
            }
            rivals.nobody_ends().await;
        }
        rivals.first.abort();
        rivals.second.abort();
    }
}
