//! Several transfers over one connection (v2 §4.2).
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use bytes::Bytes;
use common::{Receiver, SOON, node, noise, profile, until};
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::token::{Grant, Secret};
use peerdrop::v2::{Chosen, Persistent, from_paths, from_reader};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemResult, Status};
use peerdrop::{
    Answer, Canceller, Destination, Error, FetchOptions, Folder, FolderOptions, Incoming, Intent,
    ItemWriter, Node, Outgoing, ReceiveReport, SendEnd, SendOptions, SendReport, SourceReader,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// Two devices, and the session of each over the one connection between them.
struct Two {
    sender: Node,
    /// What `sender` answers with.
    here: Receiver,
    there: Receiver,
    ours: Persistent,
    theirs: Persistent,
    folder: tempfile::TempDir,
}

impl Two {
    async fn meet() -> Self {
        let (here, there) = (Receiver::start(true).await, Receiver::start(true).await);
        let sender = node(None).await;
        let link = there.link(Mode::Push, None).await;
        let session = sender.connect_v2(&link, SOON, Some(&profile())).await;
        let ours = session.unwrap().keep(here.host.clone()).unwrap();
        until("the session on the other side", || {
            there.host.sessions.lock().unwrap().len() == 1
        })
        .await;
        let theirs = there.host.sessions.lock().unwrap().pop().unwrap();
        let folder = tempfile::tempdir().unwrap();
        Self {
            sender,
            here,
            there,
            ours,
            theirs,
            folder,
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> Vec<Outgoing> {
        from_paths(&[put(self.folder.path(), name, bytes)])
            .unwrap()
            .items
    }

    /// Ends the session, and gives its sockets back.
    async fn part(self) {
        tokio::time::timeout(SOON, self.ours.end()).await.unwrap();
        tokio::time::timeout(SOON, self.theirs.closed())
            .await
            .unwrap();
        for node in [&self.sender, &self.here.node, &self.there.node] {
            node.close().await;
        }
    }
}

fn put(folder: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

async fn send(session: &Persistent, items: Vec<Outgoing>) -> Result<SendReport, Error> {
    session.send(items, None, SendOptions::default()).await
}

#[track_caller]
fn saved(report: Result<SendReport, Error>) {
    let report = report.unwrap();
    let all = report.items.iter().all(|i| i.end == SendEnd::Saved);
    assert!(all && report.error.is_none(), "{report:?}");
}

#[track_caller]
fn arrived(report: Result<ReceiveReport, Error>) {
    let report = report.unwrap();
    let all = report
        .items
        .iter()
        .all(|i| i.result.status == Status::Saved);
    assert!(all && report.error.is_none(), "{report:?}");
}

/// Fetches, and takes it all to `destination`.
async fn fetch(
    session: &Persistent,
    at: &Receiver,
    token: Option<&Secret>,
    destination: Box<dyn Destination>,
) -> Result<ReceiveReport, Error> {
    let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
        Box::pin(async move { Ok((offer.items, destination)) })
    };
    let options = FetchOptions::default();
    session.fetch(&at.host.state, token, options, choose).await
}

fn folder(at: &Path) -> Box<dyn Destination> {
    let folder = Folder::open(at, FolderOptions::default()).unwrap();
    Box::new(folder.delivery("peer", "delivery"))
}

#[tokio::test]
async fn an_outbound_session_reuses_the_connection_without_opening_an_inbox() {
    let there = Receiver::start(true).await;
    let sender = node(None).await;
    let link = there.link(Mode::Push, None).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let ours = session.keep_outbound().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let items = |name| from_paths(&[put(dir.path(), name, b"one")]).unwrap().items;
    saved(send(&ours, items("first")).await);
    until("the session on the other side", || {
        there.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let theirs = there.host.sessions.lock().unwrap().pop().unwrap();
    let report = send(&theirs, items("uninvited")).await.unwrap();
    assert_eq!(report.declined, Some(DeclineReason::Busy));
    saved(send(&ours, items("second")).await);
    assert_eq!(there.host.offers.lock().unwrap().len(), 2);
    tokio::time::timeout(SOON, ours.end()).await.unwrap();
    sender.close().await;
    there.node.close().await;
}

#[tokio::test]
async fn two_transfers_run_at_once_over_one_connection() {
    let two = Two::meet().await;
    let host = &two.there.host;
    // Neither has an answer before both were asked.
    host.answer.send_replace(None);
    let one = send(&two.ours, two.file("one", b"1"));
    let other = send(&two.ours, two.file("two", b"22"));
    let asked = async {
        until("both offers", || host.offers.lock().unwrap().len() == 2).await;
        host.answer.send_replace(Some(Ok(())));
    };
    let (one, other, ()) = tokio::join!(one, other, asked);
    saved(one);
    saved(other);
    assert_eq!(two.there.names(), ["one", "two"]);
    let offers = host.offers.lock().unwrap().clone();
    // Each has a receipt of its own, for the side that sent it.
    for offer in &offers {
        let answer = two.ours.check(&offer.delivery_id).await.unwrap();
        let Answer::Ended(items) = answer else {
            panic!("{answer:?}");
        };
        let statuses: Vec<_> = items.iter().map(|item| item.status).collect();
        assert_eq!(statuses, [Status::Saved]);
        let theirs = two.theirs.check(&offer.delivery_id).await.unwrap();
        assert!(matches!(theirs, Answer::Unknown), "{theirs:?}");
    }
    assert_eq!(offers[0].conn.stable_id(), offers[1].conn.stable_id());
    assert_ne!(offers[0].delivery_id, offers[1].delivery_id);
    two.part().await;
}

#[tokio::test]
async fn a_small_burst_from_a_pipe_arrives_before_the_producer_closes() {
    let two = Two::meet().await;
    let (mut writer, reader) = tokio::io::duplex(4096);
    let stream = from_reader("live.log", Box::pin(reader));
    let produce = async {
        for n in 1..=2 {
            writer.write_all(&[7; 1024]).await.unwrap();
            // Only the 32 bytes that might be the trailer may be held back.
            until("the current burst", || {
                common::partials(&two.there.host.inbox)
                    .iter()
                    .any(|p| p.metadata().is_ok_and(|m| m.len() >= n * 1024 - 32))
            })
            .await;
        }
        drop(writer);
    };
    let (result, ()) = tokio::join!(send(&two.ours, vec![stream]), produce);
    saved(result);
    assert_eq!(two.there.files(), [("live.log".into(), vec![7; 2048])]);
    two.part().await;
}

#[tokio::test]
async fn more_files_go_beside_a_transfer_that_stands_still() {
    let two = Two::meet().await;
    let (mut writer, reader) = tokio::io::duplex(1 << 16);
    let reader: SourceReader = Box::pin(reader);
    let slow = send(&two.ours, vec![from_reader("slow", reader)]);
    let more = async {
        writer.write_all(b"it goes ").await.unwrap();
        let inbox = &two.there.host.inbox;
        until("the first bytes", || !common::partials(inbox).is_empty()).await;
        // More of them than may run at once, one after another and from both sides.
        for n in 0..6 {
            saved(send(&two.ours, two.file(&format!("more {n}"), &noise(100_000))).await);
            saved(send(&two.theirs, two.file(&format!("back {n}"), b"b")).await);
        }
        assert!(!two.there.names().contains(&"slow".to_owned()));
        writer.write_all(b"on").await.unwrap();
        drop(writer);
    };
    let (slow, ()) = tokio::join!(slow, more);
    saved(slow);
    assert_eq!(two.there.names().len(), 7);
    assert_eq!(two.here.names().len(), 6);
    assert!(
        two.there
            .files()
            .contains(&("slow".into(), b"it goes on".to_vec()))
    );
    two.part().await;
}

#[tokio::test]
async fn each_transfer_proves_its_own_token_whichever_side_starts_it() {
    let two = Two::meet().await;
    let mut tokens = Vec::new();
    for side in [&two.here, &two.there] {
        let shared = put(side.home(), "shared", b"s");
        side.host.share.lock().unwrap().push(shared);
        let push = side.token(Grant::Push("in".into()), None);
        tokens.push((push, side.token(Grant::Pull("share".into()), None)));
    }
    let (here, there) = (&tokens[0], &tokens[1]);
    let got = |name: &str| folder(&two.folder.path().join(name));
    let options = SendOptions::default;
    let (up, down, from_there, from_here) = tokio::join!(
        two.ours
            .send(two.file("up", b"u"), Some(&there.0.secret), options()),
        two.theirs
            .send(two.file("down", b"d"), Some(&here.0.secret), options()),
        fetch(&two.ours, &two.here, Some(&there.1.secret), got("a")),
        fetch(&two.theirs, &two.there, Some(&here.1.secret), got("b")),
    );
    saved(up);
    saved(down);
    arrived(from_there);
    arrived(from_here);
    assert_eq!(two.there.names(), ["in/up"]);
    assert_eq!(two.here.names(), ["in/down"]);
    // The token of one side opens nothing on the other, and ends nothing.
    let wrong = two
        .ours
        .send(two.file("no", b"n"), Some(&here.0.secret), options());
    let declined = wrong.await.unwrap().declined;
    assert_eq!(declined, Some(DeclineReason::TokenInvalid));
    saved(send(&two.ours, two.file("yes", b"y")).await);
    two.part().await;
}

#[tokio::test]
async fn one_that_is_stopped_leaves_the_others_alone() {
    let two = Two::meet().await;
    let host = &two.there.host;
    host.answer.send_replace(None);
    let canceller = Canceller::default();
    let options = SendOptions {
        cancel: canceller.token(),
        ..SendOptions::default()
    };
    let stopped = async {
        let stopped = two.ours.send(two.file("no", b"n"), None, options).await;
        // Its place is free again, and the other one still waits.
        host.answer.send_replace(Some(Ok(())));
        stopped
    };
    let asked = async {
        until("both offers", || host.offers.lock().unwrap().len() == 2).await;
        canceller.cancel();
    };
    let (good, stopped, ()) = tokio::join!(send(&two.ours, two.file("yes", b"y")), stopped, asked);
    saved(good);
    assert_eq!(stopped.unwrap().items[0].end, SendEnd::Cancelled);
    assert_eq!(two.there.names(), ["yes"]);

    // A share that its person was not asked about yet, so there is no `offer`.
    two.there.host.share.lock().unwrap().clear();
    let canceller = Canceller::default();
    canceller.cancel();
    let options = FetchOptions {
        cancel: canceller.token(),
        ..FetchOptions::default()
    };
    let nothing = |_: Incoming| -> BoxFuture<Chosen> { panic!("it was given up") };
    let given_up = two.ours.fetch(&two.here.host.state, None, options, nothing);
    assert!(matches!(
        given_up.await,
        Err(Error::Cancelled | Error::Declined(_))
    ));
    saved(send(&two.ours, two.file("later", b"l")).await);
    two.part().await;
}

/// A destination that makes no folder, and whose files take nothing, while
/// `open` is false.
struct Stalled {
    inner: Box<dyn Destination>,
    open: watch::Receiver<bool>,
}

struct StalledFile {
    inner: Box<dyn ItemWriter>,
    open: watch::Receiver<bool>,
}

impl Destination for Stalled {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.inner.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (inner, open) = (self.inner.open(item, offset), self.open.clone());
        Box::pin(async move {
            let inner = inner.await?;
            Ok(Box::new(StalledFile { inner, open }) as _)
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (making, mut open) = (self.inner.dir(item), self.open.clone());
        Box::pin(async move {
            open.wait_for(|open| *open).await.unwrap();
            making.await
        })
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.text(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        self.inner.discard_partials()
    }
}

impl ItemWriter for StalledFile {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let mut open = self.open.clone();
        let writing = self.inner.write(bytes);
        Box::pin(async move {
            open.wait_for(|open| *open).await.unwrap();
            writing.await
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

/// Every stream of it is full, so that nothing more of its bytes can leave.
#[tokio::test]
async fn a_slow_disk_holds_up_its_own_transfer_alone() {
    // The stall lasts as long as the two transfers beside it, which on a busy
    // computer outlast the short silence of a quick check.
    // SAFETY: nextest runs each test in its own process, and this one sets it
    // before it starts a thread or reads it.
    unsafe { std::env::set_var("PEERDROP_TEST_SILENCE", "60") };
    let two = Two::meet().await;
    let bytes = noise(3 << 20);
    let files = (0..6).map(|n| put(two.there.home(), &format!("big {n}"), &bytes));
    *two.there.host.share.lock().unwrap() = files.collect();
    two.there
        .host
        .shares_openly
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (open, opened) = watch::channel(false);
    let got = two.folder.path().join("got");
    let stalled = Stalled {
        inner: folder(&got),
        open: opened,
    };
    let slow = fetch(&two.ours, &two.here, None, Box::new(stalled));
    let beside = async {
        until("four files that wait", || common::partials(&got).len() >= 4).await;
        saved(send(&two.theirs, two.file("beside", &bytes)).await);
        saved(send(&two.ours, two.file("back", &bytes)).await);
        open.send_replace(true);
    };
    let (slow, ()) = tokio::join!(slow, beside);
    arrived(slow);
    assert_eq!(common::files_in(&got).len(), 6);
    two.part().await;
}

/// One by one, the most folders an offer can hold outlast the sender's
/// patience on a disk that takes some milliseconds for each.
#[tokio::test]
async fn empty_folders_are_made_several_at_once() {
    let two = Two::meet().await;
    let shared = two.there.home().join("shared");
    for n in 0..100 {
        std::fs::create_dir_all(shared.join(format!("{n}"))).unwrap();
    }
    *two.there.host.share.lock().unwrap() = vec![shared];
    two.there
        .host
        .shares_openly
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (open, opened) = watch::channel(false);
    let got = two.folder.path().join("got");
    let stalled = Stalled {
        inner: folder(&got),
        open: opened,
    };
    let fetching = fetch(&two.ours, &two.here, None, Box::new(stalled));
    let several = async {
        // The destination holds one, and each folder that waits another.
        until("folders that wait together", || open.receiver_count() > 10).await;
        open.send_replace(true);
    };
    let (fetched, ()) = tokio::join!(fetching, several);
    arrived(fetched);
    let made = std::fs::read_dir(got.join("shared")).unwrap().count();
    assert_eq!(made, 100);
    two.part().await;
}

/// What ran comes to its own end, and the app hears of it.
#[tokio::test]
async fn a_lost_connection_is_the_end_of_its_transfers_too() {
    let mut two = Two::meet().await;
    let (mut writer, reader) = tokio::io::duplex(1 << 16);
    let reader: SourceReader = Box::pin(reader);
    let mut items = vec![from_reader("slow", reader)];
    items[0].item.id = "slow".into();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        ..SendOptions::default()
    };
    let cut = async {
        writer.write_all(b"it goes ").await.unwrap();
        let inbox = two.there.host.inbox.clone();
        until("the first bytes", || !common::partials(&inbox).is_empty()).await;
        two.sender.close().await;
    };
    let (_, ()) = tokio::join!(two.ours.send(items, None, options), cut);
    let report = two.there.report().await;
    assert!(report.error.is_some(), "{report:?}");
    let lost = ItemResult::failed("slow", FailReason::NotReceived);
    assert_eq!(report.items[0].result, lost);
    assert!(common::partials(&two.there.host.inbox).is_empty(), "a pipe");
}

/// The one that ends it waits for what runs, and the other side starts nothing
/// more.
#[tokio::test]
async fn the_session_ends_once_every_transfer_is_over() {
    let two = Two::meet().await;
    let host = &two.there.host;
    host.answer.send_replace(None);
    let last = send(&two.ours, two.file("last", b"l"));
    let ending = async {
        until("the offer", || host.offers.lock().unwrap().len() == 1).await;
        let ending = two.ours.end();
        let late = async {
            assert!(send(&two.ours, two.file("late", b"l")).await.is_err());
            host.answer.send_replace(Some(Ok(())));
        };
        tokio::join!(ending, late)
    };
    let (last, _) = tokio::join!(last, ending);
    saved(last);
    assert_eq!(two.there.names(), ["last"]);
    assert!(send(&two.theirs, two.file("after", b"a")).await.is_err());
    two.part().await;
}
