//! Whole transfers between two peers over loopback: what arrives, what
//! resumes, what a cancel leaves and what a sender may claim.
#![allow(clippy::unwrap_used)]

mod common;

use bytes::Bytes;
use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::token::Grant;
use peerdrop::wire::capability;
use peerdrop::wire::{
    DataHeader, DeclineReason, FailReason, Item, ItemResult, Message, Offer, Status,
};
use peerdrop::{
    Answer, Canceller, Destination, Event, Events, FetchOptions, FolderOptions, Intent, ItemWriter,
    Node, SendEnd, SendOptions, SourceReader, from_paths, from_reader,
};
use tokio::sync::watch;

#[tokio::test]
async fn a_folder_arrives_whole_and_the_sender_hears_it() {
    let mut receiver = Receiver::start(true).await;
    let dir = tempfile::tempdir().unwrap();
    let trip = dir.path().join("trip");
    std::fs::create_dir_all(trip.join("empty")).unwrap();
    std::fs::write(trip.join("a.txt"), "hello").unwrap();
    std::fs::write(trip.join("nothing"), "").unwrap();
    std::fs::write(trip.join("big"), noise(3_000_000)).unwrap();
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = send(&sender, &link, &[&trip], "d1").await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.report().await.arrived());
    assert_eq!(receiver.names(), ["trip/a.txt", "trip/big", "trip/nothing"]);
    assert!(receiver.files()[1].1 == noise(3_000_000));
    assert!(receiver.host.inbox.join("trip/empty").is_dir());
    let offers = receiver.host.offers.lock().unwrap();
    assert_eq!(offers[0].sender.device_name, "sender");
}

#[tokio::test]
async fn a_stream_of_unknown_length_arrives() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    for len in [0, 31, 32, 33, 1_000_000] {
        let bytes = noise(len);
        let name = format!("pipe-{len}");
        let reader = Box::pin(std::io::Cursor::new(bytes.clone()));
        let item = from_reader(&name, reader).unwrap();
        let session = dial(&sender, &link).await;
        let report = session.send(vec![item], None, SendOptions::default()).await;
        assert!(report.unwrap().arrived());
        let saved = std::fs::read(receiver.host.inbox.join(name)).unwrap();
        assert!(saved == bytes, "{len} bytes");
    }
}

#[tokio::test]
async fn two_baseline_peers_need_no_greeting() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "hello").unwrap();
    let session = sender.connect(&link, SOON).await.unwrap();
    let items = from_paths(&[path]).unwrap().items;
    let report = session.send(items, None, SendOptions::default()).await;
    assert!(report.unwrap().arrived());
}

#[tokio::test]
async fn a_peer_shows_itself_only_if_it_wants() {
    let sender = node(None).await;
    for open in [true, false] {
        let receiver = Receiver::start(open).await;
        let link = receiver.link(Mode::Push, None).await;
        let session = sender.connect(&link, SOON).await.unwrap();
        let found = session.probe().await.unwrap();
        assert_eq!(found.is_some(), open);
        let mut raw = Raw::dial(&sender, &link).await;
        let hello = raw.greet(&[]).await;
        assert_eq!(hello.device_name.is_some(), open, "the greeting hides too");
    }
}

#[tokio::test]
async fn a_stranger_is_refused_and_nothing_is_written() {
    let receiver = Receiver::start(false).await;
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "hello").unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let report = send(&sender, &link, &[&path], "d").await;
    assert_eq!(report.declined, Some(DeclineReason::Unauthorized));
    assert_eq!(report.items[0].end, SendEnd::NotDelivered);
    assert!(receiver.names().is_empty());
}

/// A data stream's bytes: header, body from `offset`, and the whole's digest.
fn stream_of(transfer: &str, item: &str, whole: &[u8], offset: usize) -> Vec<u8> {
    let header = DataHeader {
        transfer_id: transfer.into(),
        item_id: item.into(),
        offset: offset as u64,
        body_len: Some((whole.len() - offset) as u64),
    };
    let digest = blake3::hash(whole);
    [&header.encode()[..], &whole[offset..], digest.as_bytes()].concat()
}

/// Sends the first `part` bytes of `whole`, then drops the connection.
async fn cut_off(sender: &Node, receiver: &Receiver, link: &Link, whole: &[u8], part: usize) {
    let mut raw = Raw::dial(sender, link).await;
    raw.greet(&capability::ALL).await;
    let items = vec![file("1", "big", Some(whole.len() as u64))];
    raw.say(Message::Offer(offer("t1", "d", items))).await;
    assert!(matches!(raw.hear().await, Some(Message::Accept { .. })));
    let mut stream = raw.conn.open_uni().await.unwrap();
    let bytes = stream_of("t1", "1", whole, 0);
    stream.write_all(&bytes[..part]).await.unwrap();
    until("the part is on disk", || {
        let parts = partials(&receiver.host.inbox);
        let size = |path| std::fs::metadata(path).map_or(0, |m| m.len());
        parts.iter().any(|path| size(path) > 500_000)
    })
    .await;
    raw.conn.close(9u32.into(), b"cut");
}

/// Sends the rest of that delivery. Says where the receiver let it start.
async fn carry_on(sender: &Node, link: &Link, whole: &[u8]) -> (usize, Vec<ItemResult>) {
    let mut raw = Raw::dial(sender, link).await;
    raw.greet(&capability::ALL).await;
    let items = vec![file("1", "big", Some(whole.len() as u64))];
    raw.say(Message::Offer(offer("t2", "d", items))).await;
    let Some(Message::Accept { items, .. }) = raw.hear().await else {
        panic!("not accepted");
    };
    let offset = items[0].offset.unwrap_or(0) as usize;
    let prefix = blake3::hash(&whole[..offset]).to_hex().to_string();
    // The sender's rule: a part that does not match starts again from 0.
    let agreed = items[0].prefix_blake3.as_deref() == Some(&prefix);
    let from = if agreed { offset } else { 0 };
    let mut stream = raw.conn.open_uni().await.unwrap();
    let bytes = stream_of("t2", "1", whole, from);
    stream.write_all(&bytes).await.unwrap();
    stream.finish().unwrap();
    let Some(Message::Complete { items, .. }) = raw.hear().await else {
        panic!("no results");
    };
    (from, items)
}

#[tokio::test]
async fn a_cut_off_file_carries_on_after_a_restart() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let whole = noise(1_000_000);
    let link = receiver.link(Mode::Push, None).await;
    cut_off(&sender, &receiver, &link, &whole, 600_000).await;
    let cut = receiver.report().await.items[0].result.reason;
    assert_eq!(cut, Some(FailReason::NotReceived));
    assert!(receiver.names().is_empty(), "nothing looks finished");
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    let (from, results) = carry_on(&sender, &link, &whole).await;
    assert!(from > 500_000, "{from}");
    assert_eq!(results[0].status, Status::Saved);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
    assert!(partials(&receiver.host.inbox).is_empty());
}

#[tokio::test]
async fn a_damaged_part_starts_again_from_the_beginning() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let whole = noise(1_000_000);
    let link = receiver.link(Mode::Push, None).await;
    cut_off(&sender, &receiver, &link, &whole, 600_000).await;
    receiver.report().await;
    let part = partials(&receiver.host.inbox).remove(0);
    let mut bytes = std::fs::read(&part).unwrap();
    bytes[300_000] ^= 1;
    std::fs::write(&part, bytes).unwrap();
    let (from, results) = carry_on(&sender, &link, &whole).await;
    assert_eq!(from, 0);
    assert_eq!(results[0].status, Status::Saved);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test]
async fn a_part_is_never_offered_to_another_peer() {
    let mut receiver = Receiver::start(true).await;
    let whole = noise(1_000_000);
    let link = receiver.link(Mode::Push, None).await;
    let (one, other) = (node(None).await, node(None).await);
    cut_off(&one, &receiver, &link, &whole, 600_000).await;
    receiver.report().await;
    let (from, _) = carry_on(&other, &link, &whole).await;
    assert_eq!(from, 0);
}

#[tokio::test]
async fn the_sdk_carries_on_where_it_was_cut_off() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big");
    let whole = noise(40_000_000);
    std::fs::write(&path, &whole).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let session = dial(&sender, &link).await;
    let (tx, mut moved) = tokio::sync::mpsc::unbounded_channel();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        events: Events::new(move |event| {
            let _ = tx.send(event);
        }),
        ..SendOptions::default()
    };
    let items = from_paths(std::slice::from_ref(&path)).unwrap().items;
    let sending = tokio::spawn(session.send(items, None, options));
    let moving = |e| matches!(e, Some(Event::Progress { done, .. }) if done > 0);
    while !moving(moved.recv().await) {}
    let receiver = receiver.restart().await;
    let report = sending.await.unwrap().unwrap();
    assert!(!report.arrived() && report.error.is_some(), "{report:?}");
    let link = receiver.link(Mode::Push, None).await;
    let report = send(&sender, &link, &[&path], "d").await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test]
async fn a_lost_confirmation_is_found_again_and_makes_no_second_copy() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let items = vec![file("1", "a", Some(1000))];
    // Sends everything, and leaves before the answer.
    let mut raw = Raw::dial(&sender, &link).await;
    raw.say(Message::Offer(offer("t1", "d", items.clone())))
        .await;
    raw.hear().await;
    let mut stream = raw.conn.open_uni().await.unwrap();
    let bytes = stream_of("t1", "1", &noise(1000), 0);
    stream.write_all(&bytes).await.unwrap();
    stream.finish().unwrap();
    assert!(receiver.report().await.arrived());
    raw.conn.close(9u32.into(), b"gone");

    // After a restart it still knows, and tells only the sender.
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    let mut session = dial(&sender, &link).await;
    let saved = Answer::Ended(vec![ItemResult::new("1", Status::Saved)]);
    assert_eq!(session.check("d").await.unwrap(), saved);
    assert_eq!(session.check("other").await.unwrap(), Answer::Unknown);
    let other = node(None).await;
    let mut stranger = dial(&other, &link).await;
    assert_eq!(stranger.check("d").await.unwrap(), Answer::Unknown);

    // Sent again, it answers at once: nobody is asked and nothing is saved.
    let mut raw = Raw::dial(&sender, &link).await;
    raw.say(Message::Offer(offer("t2", "d", items))).await;
    let answer = raw.hear().await;
    assert!(
        matches!(answer, Some(Message::Complete { .. })),
        "{answer:?}"
    );
    assert_eq!(receiver.names(), ["a"]);
    assert!(receiver.host.offers.lock().unwrap().is_empty());

    // Another file under the same delivery is a conflict, never "saved".
    let mut raw = Raw::dial(&sender, &link).await;
    let changed = vec![file("1", "a", Some(1001))];
    raw.say(Message::Offer(offer("t3", "d", changed))).await;
    let Some(Message::Decline { reason, .. }) = raw.hear().await else {
        panic!("not declined");
    };
    assert_eq!(reason, DeclineReason::DeliveryConflict);
}

#[tokio::test]
async fn two_attempts_at_once_save_one_copy() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, noise(5_000_000)).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let paths = [path.as_path()];
    let (first, second) = tokio::join!(
        send(&sender, &link, &paths, "d"),
        send(&sender, &link, &paths, "d")
    );
    assert!(first.arrived() && second.arrived(), "{first:?} {second:?}");
    assert_eq!(receiver.names(), ["a"]);
}

#[tokio::test]
async fn a_retry_of_the_failed_items_keeps_the_saved_ones() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let [a, b, away] = ["a", "b", "away"].map(|name| dir.path().join(name));
    std::fs::write(&a, "aa").unwrap();
    std::fs::write(&b, "bb").unwrap();
    let link = receiver.link(Mode::Push, None).await;
    // One item's source is gone by the time it is read.
    let items = from_paths(&[a, b.clone()]).unwrap().items;
    std::fs::rename(&b, &away).unwrap();
    let session = dial(&sender, &link).await;
    let options = SendOptions {
        delivery_id: Some("d".into()),
        ..SendOptions::default()
    };
    let report = session.send(items, None, options).await.unwrap();
    let ends: Vec<_> = report.items.iter().map(|i| i.end).collect();
    let lost = SendEnd::Failed(FailReason::NotReceived);
    assert_eq!(ends, [SendEnd::Saved, lost]);
    std::fs::rename(&away, &b).unwrap();
    assert!(send(&sender, &link, &[&b], "d").await.arrived());
    assert_eq!(receiver.names(), ["a", "b"]);
}

#[tokio::test]
async fn cancelling_stops_what_is_not_saved_and_keeps_what_is() {
    for from_receiver in [false, true] {
        let mut receiver = Receiver::start(true).await;
        let sender = node(None).await;
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small");
        std::fs::write(&small, "done").unwrap();
        let link = receiver.link(Mode::Push, None).await;
        // The second one never ends by itself.
        let (mut endless, reader) = tokio::io::duplex(1 << 20);
        let mut items = from_paths(&[small]).unwrap().items;
        items.push(from_reader("endless", Box::pin(reader)).unwrap());
        let canceller = Canceller::default();
        let session = dial(&sender, &link).await;
        let options = SendOptions {
            cancel: canceller.token(),
            ..SendOptions::default()
        };
        let sending = tokio::spawn(session.send(items, None, options));
        tokio::io::AsyncWriteExt::write_all(&mut endless, &noise(600_000))
            .await
            .unwrap();
        let inbox = receiver.host.inbox.clone();
        until("the small file is saved", || inbox.join("small").exists()).await;
        until("the other one started", || !partials(&inbox).is_empty()).await;
        if from_receiver {
            receiver.host.canceller.lock().unwrap().cancel();
        } else {
            canceller.cancel();
        }
        let report = sending.await.unwrap().unwrap();
        assert!(report.cancelled && report.error.is_none(), "{report:?}");
        let ends: Vec<_> = report.items.iter().map(|i| i.end).collect();
        assert_eq!(
            ends,
            [SendEnd::Saved, SendEnd::Cancelled],
            "{from_receiver}"
        );
        assert!(receiver.report().await.cancelled);
        assert_eq!(receiver.names(), ["small"]);
        until("no partial stays", || partials(&inbox).is_empty()).await;
    }
}

#[tokio::test]
async fn a_cancel_that_comes_after_the_reset_it_caused_still_cancels() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let whole = noise(1_000_000);
    let mut raw = Raw::dial(&sender, &link).await;
    raw.greet(&capability::ALL).await;
    let items = vec![file("1", "big", Some(whole.len() as u64))];
    raw.say(Message::Offer(offer("t1", "d", items))).await;
    assert!(matches!(raw.hear().await, Some(Message::Accept { .. })));
    let mut stream = raw.conn.open_uni().await.unwrap();
    stream
        .write_all(&stream_of("t1", "1", &whole, 0)[..300_000])
        .await
        .unwrap();
    let inbox = receiver.host.inbox.clone();
    until("the part is on disk", || !partials(&inbox).is_empty()).await;
    // Streams have no order between them: the reset comes first (cancel rule 7).
    stream.reset(0u32.into()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let cancel = Message::Cancel {
        transfer_id: "t1".into(),
        reason: Some("user_cancelled".into()),
    };
    raw.say(cancel).await;
    let Some(Message::Complete { items, .. }) = raw.hear().await else {
        panic!("no results");
    };
    assert_eq!(items[0].status, Status::Cancelled, "{items:?}");
    assert!(receiver.report().await.cancelled);
    until("no partial stays", || partials(&inbox).is_empty()).await;
}

/// Saves nothing, and takes its last step only when it is let.
struct Slow {
    reached: watch::Sender<bool>,
    go: watch::Receiver<bool>,
    /// Why the files it took cannot be handed over together at the end.
    fails: Option<FailReason>,
}

impl Destination for Slow {
    fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }

    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }

    fn open(&self, item: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let writer = SlowWriter {
            id: item.id.clone(),
            reached: self.reached.clone(),
            go: self.go.clone(),
        };
        Box::pin(async { Ok(Box::new(writer) as Box<dyn ItemWriter>) })
    }

    fn dir(&self, _: &Item) -> BoxFuture<ItemResult> {
        unreachable!()
    }

    fn text(&self, _: &Item) -> BoxFuture<ItemResult> {
        unreachable!()
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }

    fn finish(&self, _: bool) -> BoxFuture<Result<(), FailReason>> {
        let end = self.fails.map_or(Ok(()), Err);
        Box::pin(async move { end })
    }
}

struct SlowWriter {
    id: String,
    reached: watch::Sender<bool>,
    go: watch::Receiver<bool>,
}

impl ItemWriter for SlowWriter {
    fn write(&mut self, _: Bytes) -> BoxFuture<Result<(), FailReason>> {
        Box::pin(async { Ok(()) })
    }

    fn commit(mut self: Box<Self>, _: Intent) -> BoxFuture<ItemResult> {
        Box::pin(async move {
            self.reached.send_replace(true);
            self.go.wait_for(|go| *go).await.unwrap();
            ItemResult::new(&self.id, Status::Saved)
        })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async {})
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn a_cancel_during_the_last_step_lets_it_finish() {
    let sharer = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "x").unwrap();
    *sharer.host.share.lock().unwrap() = vec![dir.path().join("a")];
    let token = sharer.token(Grant::Pull("a".into()), None);
    let link = sharer.link(Mode::Pull, Some(&token)).await;
    let (reached, mut arrived) = watch::channel(false);
    let (go, let_go) = watch::channel(false);
    let canceller = Canceller::default();
    let options = FetchOptions {
        cancel: canceller.token(),
        ..FetchOptions::default()
    };
    let me = node(None).await;
    let session = dial(&me, &link).await;
    let state = std::sync::Arc::new(State::new(Memory::default()));
    let fetching = tokio::spawn(async move {
        let slow = Slow {
            reached,
            go: let_go,
            fails: None,
        };
        let choose =
            async move |_: &Offer, items| Ok((items, Box::new(slow) as Box<dyn Destination>));
        let token = link.token.as_ref();
        session.fetch(&state, token, options, choose).await
    });
    arrived.wait_for(|there| *there).await.unwrap();
    canceller.cancel();
    // One thread: every task that the cancel wakes runs before this goes on.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    go.send_replace(true);
    let report = fetching.await.unwrap().unwrap();
    assert!(report.arrived(), "{report:?}");
}

#[tokio::test]
async fn files_that_fail_together_at_the_end_are_sent_again() {
    let sharer = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "x").unwrap();
    *sharer.host.share.lock().unwrap() = vec![dir.path().join("a")];
    let token = sharer.token(Grant::Pull("a".into()), None);
    let link = sharer.link(Mode::Pull, Some(&token)).await;
    let me = node(None).await;
    let state = std::sync::Arc::new(State::new(Memory::default()));
    let mut delivery_id = None;
    for fails in [Some(FailReason::StorageFull), None] {
        let slow = Slow {
            reached: watch::channel(false).0,
            go: watch::channel(true).1,
            fails,
        };
        let choose =
            async move |_: &Offer, items| Ok((items, Box::new(slow) as Box<dyn Destination>));
        let options = FetchOptions {
            delivery_id: delivery_id.take(),
            ..FetchOptions::default()
        };
        let session = dial(&me, &link).await;
        let token = link.token.as_ref();
        let report = session.fetch(&state, token, options, choose).await;
        let report = report.unwrap();
        let end = fails.map_or(ItemResult::new("1", Status::Saved), |why| {
            ItemResult::failed("1", why)
        });
        assert_eq!(report.items[0].result.status, end.status, "{report:?}");
        assert_eq!(report.items[0].result.reason, end.reason);
        delivery_id = Some(report.delivery_id);
    }
}

#[tokio::test]
async fn a_host_hears_that_an_offer_it_took_had_no_room() {
    let options = FolderOptions {
        max_bytes: Some(1),
        ..FolderOptions::default()
    };
    let receiver = Receiver::with(true, options).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, "hello").unwrap();
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = send(&sender, &link, &[&path], "d1").await;
    assert_eq!(report.declined, Some(DeclineReason::TooLarge));
    let refused = receiver.host.refused.lock().unwrap();
    assert_eq!(*refused, [DeclineReason::TooLarge]);
}

#[tokio::test]
async fn a_cancel_before_the_answer_takes_the_offer_back() {
    let receiver = Receiver::start(true).await;
    receiver.host.answer.send_replace(None);
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, "x").unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let canceller = Canceller::default();
    let options = SendOptions {
        cancel: canceller.token(),
        ..SendOptions::default()
    };
    let items = from_paths(&[path]).unwrap().items;
    let session = dial(&sender, &link).await;
    let sending = tokio::spawn(session.send(items, None, options));
    let offers = &receiver.host.offers;
    until("it is asked", || !offers.lock().unwrap().is_empty()).await;
    canceller.cancel();
    let report = sending.await.unwrap().unwrap();
    assert!(report.cancelled);
    assert_eq!(report.items[0].end, SendEnd::Cancelled);
    // A late yes changes nothing.
    receiver.host.answer.send_replace(Some(Ok(())));
    assert!(receiver.names().is_empty());
}

#[tokio::test]
async fn a_damaged_file_is_never_saved() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut raw = Raw::dial(&sender, &link).await;
    let ids = ["good", "bad", "long", "short", "flag"];
    let items = ids.map(|id| file(id, id, Some(4))).to_vec();
    raw.say(Message::Offer(offer("t", "d", items))).await;
    raw.hear().await;
    for id in ids {
        let mut bytes = stream_of("t", id, b"abcd", 0);
        let header = bytes.len() - 32 - 4;
        match id {
            "bad" => bytes[header + 1] ^= 1,
            "long" => bytes = stream_of("t", id, b"abcde", 0),
            "short" => drop(bytes.remove(header)),
            "flag" => bytes[4] = 1,
            _ => {}
        }
        let mut stream = raw.conn.open_uni().await.unwrap();
        let _ = stream.write_all(&bytes).await;
        let _ = stream.finish();
    }
    let Some(Message::Complete { items, .. }) = raw.hear().await else {
        panic!("no results");
    };
    let reasons: Vec<_> = items.iter().map(|i| i.reason).collect();
    let lost = Some(FailReason::NotReceived);
    let damaged = Some(FailReason::HashMismatch);
    assert_eq!(reasons, [None, damaged, lost, lost, lost]);
    assert_eq!(receiver.names(), ["good"]);
}

#[tokio::test]
async fn a_stream_reset_before_its_header_still_gets_a_result() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut raw = Raw::dial(&sender, &link).await;
    let items = vec![file("1", "a", Some(4))];
    raw.say(Message::Offer(offer("t", "d", items))).await;
    raw.hear().await;
    let mut stream = raw.conn.open_uni().await.unwrap();
    stream.reset(1u32.into()).unwrap();
    let Some(Message::Complete { items, .. }) = raw.hear().await else {
        panic!("no results");
    };
    assert_eq!(items[0].reason, Some(FailReason::NotReceived));
}

/// Folders that turn into links while the bytes are on their way.
#[tokio::test]
async fn a_receiver_writes_nowhere_else_when_a_folder_is_swapped() {
    use tokio::io::AsyncWriteExt;
    let receiver = Receiver::start(true).await;
    let inbox = receiver.host.inbox.clone();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(inbox.join("docs")).unwrap();
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let (mut pipe, reader) = tokio::io::duplex(1 << 16);
    let mut item = from_reader("x", Box::pin(reader)).unwrap();
    item.item.path = Some("docs/x".into());
    let session = dial(&sender, &link).await;
    let sending = tokio::spawn(session.send(vec![item], None, SendOptions::default()));
    let bytes = noise(1_000_000);
    pipe.write_all(&bytes[..500_000]).await.unwrap();
    until("the file grows", || {
        let files = partials(&inbox);
        files
            .iter()
            .any(|f| f.metadata().is_ok_and(|m| m.len() > 0))
    })
    .await;
    std::fs::rename(inbox.join("docs"), inbox.join("moved")).unwrap();
    lead(&inbox.join("docs"), outside.path());
    let place = inbox.join(".peerdrop-partial");
    let swapped = std::fs::rename(&place, inbox.join("moved partials")).is_ok();
    // Windows does not let go of a folder with an open file in it.
    assert_eq!(swapped, cfg!(unix));
    if swapped {
        lead(&place, outside.path());
    }
    pipe.write_all(&bytes[500_000..]).await.unwrap();
    drop(pipe);
    let report = sending.await.unwrap().unwrap();
    assert!(report.arrived(), "{report:?}");
    assert!(std::fs::read(inbox.join("docs (2)/x")).unwrap() == bytes);
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_sender_reads_nothing_else_when_a_folder_is_swapped() {
    let receiver = Receiver::start(true).await;
    receiver.host.answer.send_replace(None);
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("a"), "secret").unwrap();
    let trip = dir.path().join("trip");
    std::fs::create_dir_all(trip.join("day")).unwrap();
    std::fs::write(trip.join("day/a"), "public").unwrap();
    std::fs::write(trip.join("b"), "public").unwrap();
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let items = from_paths(std::slice::from_ref(&trip)).unwrap().items;
    let session = dial(&sender, &link).await;
    let sending = tokio::spawn(session.send(items, None, SendOptions::default()));
    until("the offer", || {
        !receiver.host.offers.lock().unwrap().is_empty()
    })
    .await;
    std::fs::rename(trip.join("day"), trip.join("old")).unwrap();
    lead(&trip.join("day"), outside.path());
    receiver.host.answer.send_replace(Some(Ok(())));
    let report = sending.await.unwrap().unwrap();
    let arrived = report.items.iter().map(|i| i.end == SendEnd::Saved);
    assert_eq!(arrived.collect::<Vec<_>>(), [true, false], "{report:?}");
    assert_eq!(
        receiver.files(),
        [("trip/b".to_owned(), b"public".to_vec())]
    );
}

#[tokio::test]
async fn bad_names_are_left_out_and_the_rest_arrives() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut raw = Raw::dial(&sender, &link).await;
    let bad = ["../up", "/root", "C:/x", "a\\b", "a/../b", "nul\0", "a//b"];
    let mut items: Vec<_> = bad
        .iter()
        .enumerate()
        .map(|(n, path)| file(&n.to_string(), path, Some(0)))
        .collect();
    items.push(file("ok", "ok", Some(0)));
    raw.say(Message::Offer(offer("t", "d", items))).await;
    let Some(Message::Accept { items, .. }) = raw.hear().await else {
        panic!("not accepted");
    };
    let taken: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(taken, ["ok"]);
    // With nothing else in it, the offer is refused whole.
    let mut raw = Raw::dial(&sender, &link).await;
    let items = vec![file("1", "../up", Some(0))];
    raw.say(Message::Offer(offer("t2", "d2", items))).await;
    let answer = raw.hear().await;
    assert!(
        matches!(answer, Some(Message::Decline { .. })),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_peer_that_breaks_the_protocol_is_cut_off() {
    let receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, None).await;
    for bytes in [
        (3 * 1024 * 1024u32).to_be_bytes().to_vec(),
        [&9u32.to_be_bytes()[..], b"not json!"].concat(),
        [&17u32.to_be_bytes()[..], br#"{"type":"future"}"#].concat(),
    ] {
        let mut raw = Raw::dial(&sender, &link).await;
        raw.send.write_all(&bytes).await.unwrap();
        assert_eq!(raw.hear().await, None);
    }
}

#[tokio::test]
async fn idle_strangers_make_room_for_the_next_peer() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut idle = Vec::new();
    for _ in 0..8 {
        let stranger = node(None).await;
        for _ in 0..8 {
            let mut raw = Raw::dial(&stranger, &link).await;
            raw.greet(&[]).await;
            idle.push((stranger.clone(), raw));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, "x").unwrap();
    assert!(
        send(&node(None).await, &link, &[&path], "d")
            .await
            .arrived()
    );
}
