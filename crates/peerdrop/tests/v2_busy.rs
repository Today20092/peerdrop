//! A busy receiver stays within its limits, and takes a normal transfer again
//! once its capacity returns: the room it reserves on a drive (§9.2), the
//! questions strangers may have open (§8.5), and the transfers one peer may
//! run at once (§4.2). Each limit is reached and exceeded alone, then freed by
//! an end, a cancel and a lost connection.
//!
//! Use four runtime workers for all handle counts. On a Windows machine
//! with 32 logical processors, warm-up added 10–12 handles before leveling
//! off. Keep the same resource limits regardless of the number of CPUs.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/process.rs"]
mod process;

use std::sync::Mutex;
use std::time::Duration;

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::v2::Persistent;
use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{
    Canceller, Error, Node, Outgoing, SendEnd, SendOptions, SendReport, Source, SourceReader,
};
use process::{allocated, handles};
use tokio::io::{AsyncWriteExt, DuplexStream};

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
