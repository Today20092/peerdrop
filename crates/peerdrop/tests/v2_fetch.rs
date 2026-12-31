//! Shares that are fetched over `/peerdrop/2` (§6.9), and what they count
//! (§8.4). The order of the messages is in `scenarios-v2.json`.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::{Chosen, Outboards, PauseReason};
use peerdrop::wire::{DeclineReason, FailReason, Status};
use peerdrop::{
    Canceller, Error, Event, Events, FetchOptions, Folder, FolderOptions, Incoming, Node,
    ReceiveReport, SendEnd,
};

/// A device that shares files, and one that fetches them.
struct Pair {
    sharer: Receiver,
    files: tempfile::TempDir,
    me: Node,
    state: Arc<State>,
    to: tempfile::TempDir,
}

impl Pair {
    async fn new(files: &[(&str, &[u8])]) -> Self {
        let pair = Self {
            sharer: Receiver::start(false).await,
            files: tempfile::tempdir().unwrap(),
            me: node(None).await,
            state: Arc::new(State::new(Memory::default())),
            to: tempfile::tempdir().unwrap(),
        };
        for (name, content) in files {
            std::fs::write(pair.path(name), content).unwrap();
            let mut share = pair.sharer.host.share.lock().unwrap();
            share.push(pair.path(name));
        }
        pair
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.path().join(name)
    }

    fn token(&self, limit: impl FnOnce(&mut Token)) -> Token {
        let mut token = Token::new(Grant::Pull("album".into()), Policy::AutoAccept);
        limit(&mut token);
        self.sharer.host.state.issue(&token).unwrap();
        token
    }

    /// What a person opens: the link of the sharing device, as text.
    async fn link(&self, token: Option<&Token>) -> Link {
        let link = self.sharer.link(Mode::Pull, token).await;
        let text = peerdrop::v2::link::expose(&link);
        assert!(text.starts_with("peerdrop://v2/") && text.contains("m=pull"));
        peerdrop::v2::link::parse(&text).unwrap()
    }

    async fn fetch(
        &self,
        token: Option<&Token>,
        options: FetchOptions,
    ) -> Result<ReceiveReport, Error> {
        let link = self.link(token).await;
        let secret = link.token.as_ref();
        fetch_v2(
            &self.me,
            &link,
            secret,
            &self.state,
            self.to.path(),
            options,
        )
        .await
    }

    fn got(&self) -> Vec<(String, Vec<u8>)> {
        files_in(self.to.path())
    }

    fn bytes_used(&self, token: &Token) -> u64 {
        let state = &self.sharer.host.state;
        state.bytes_used(&token.id()).unwrap()
    }
}

fn refused(result: &Result<ReceiveReport, Error>, why: DeclineReason) -> bool {
    matches!(result, Err(Error::Declined(reason)) if *reason == why)
}

fn file(name: &str, content: &[u8]) -> (String, Vec<u8>) {
    (name.to_owned(), content.to_owned())
}

#[tokio::test]
async fn an_open_share_is_fetched_without_a_token() {
    let pair = Pair::new(&[("a", b"album")]).await;
    let closed = pair.fetch(None, FetchOptions::default()).await;
    assert!(refused(&closed, DeclineReason::Unauthorized), "{closed:?}");
    let host = &pair.sharer.host;
    host.shares_openly.store(true, Ordering::Relaxed);
    *host.text.lock().unwrap() = Some("a note".into());
    let report = pair.fetch(None, FetchOptions::default()).await.unwrap();
    assert!(report.arrived() && report.error.is_none(), "{report:?}");
    assert_eq!(
        pair.got(),
        [file("a", b"album"), file("message.txt", b"a note")]
    );
    until("the sharer knows", || {
        !host.shared.lock().unwrap().is_empty()
    })
    .await;
    assert!(host.shared.lock().unwrap()[0].arrived());
}

#[tokio::test]
async fn only_what_is_taken_is_counted() {
    let pair = Pair::new(&[("a", b"123456"), ("b", b"1234")]).await;
    let token = pair.token(|t| t.max_total_bytes = Some(10));
    let link = pair.link(Some(&token)).await;
    let folder = Folder::open(pair.to.path(), FolderOptions::default()).unwrap();
    let one = move |offer: Incoming| -> BoxFuture<Chosen> {
        let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        let mut items = offer.items;
        items.retain(|item| item.path.as_deref() == Some("a"));
        Box::pin(async move { Ok((items, to as _)) })
    };
    let session = pair.me.connect_v2(&link, SOON, None).await.unwrap();
    let secret = link.token.as_ref();
    let options = FetchOptions::default();
    let taken = session.fetch(&pair.state, secret, options, one).await;
    let delivery_id = Some(taken.unwrap().delivery_id);
    assert_eq!(pair.got(), [file("a", b"123456")]);
    assert_eq!(pair.bytes_used(&token), 6);
    // A new delivery needs all 10 bytes of the share again.
    let more = pair.fetch(Some(&token), FetchOptions::default()).await;
    assert!(refused(&more, DeclineReason::TokenUsedUp), "{more:?}");
    // The same one needs only the other 4.
    let options = FetchOptions {
        delivery_id,
        ..FetchOptions::default()
    };
    pair.fetch(Some(&token), options).await.unwrap();
    assert_eq!(pair.got(), [file("a", b"123456"), file("b", b"1234")]);
    assert_eq!(pair.bytes_used(&token), 10);
}

#[tokio::test]
async fn a_length_nobody_knows_stops_at_the_limit() {
    let pair = Pair::new(&[("a", b"album")]).await;
    *pair.sharer.host.pipe.lock().unwrap() = Some(noise(1_000_000));
    let token = pair.token(|t| t.max_total_bytes = Some(300_005));
    let report = pair.fetch(Some(&token), FetchOptions::default()).await;
    assert!(!report.unwrap().arrived());
    assert_eq!(pair.got(), [file("a", b"album")]);
    let shared = &pair.sharer.host.shared;
    until("the sharer knows", || !shared.lock().unwrap().is_empty()).await;
    let pipe = shared.lock().unwrap()[0].items[1].end;
    assert_eq!(pipe, SendEnd::Failed(FailReason::NotReceived));
    // What left is counted, and the part that did not fit never left.
    let used = pair.bytes_used(&token);
    assert!((6..=300_005).contains(&used), "{used}");
}

#[tokio::test]
async fn a_bound_token_gives_to_one_peer() {
    let pair = Pair::new(&[("a", b"album")]).await;
    let token = pair.token(|t| t.lock_to_first_peer = true);
    let first = pair.fetch(Some(&token), FetchOptions::default()).await;
    assert!(first.unwrap().arrived());
    let other = Pair {
        me: node(None).await,
        ..pair
    };
    let theirs = other.fetch(Some(&token), FetchOptions::default()).await;
    assert!(refused(&theirs, DeclineReason::TokenInvalid), "{theirs:?}");
}

/// Cuts a fetch of `pair` after its first bytes, and starts the sharer again.
async fn cut(mut pair: Pair, token: &Token) -> (Pair, ReceiveReport) {
    let (tx, mut moved) = tokio::sync::mpsc::unbounded_channel();
    let options = FetchOptions {
        carry_on: true,
        events: Events::new(move |event| {
            let _ = tx.send(event);
        }),
        ..FetchOptions::default()
    };
    let link = pair.link(Some(token)).await;
    let (me, state) = (pair.me.clone(), pair.state.clone());
    let to = pair.to.path().to_owned();
    let fetching = tokio::spawn(async move {
        let secret = link.token.as_ref();
        fetch_v2(&me, &link, secret, &state, Path::new(&to), options).await
    });
    let moving = |e| matches!(e, Some(Event::Progress { done, .. }) if done > 0);
    while !moving(moved.recv().await) {}
    pair.sharer = pair.sharer.restart().await;
    let report = fetching.await.unwrap().unwrap();
    assert!(!report.arrived(), "{report:?}");
    (pair, report)
}

fn carried_on() -> FetchOptions {
    FetchOptions {
        carry_on: true,
        ..FetchOptions::default()
    }
}

/// The app that fetches need not keep the delivery id itself.
#[tokio::test]
async fn a_cut_fetch_goes_on_and_is_paid_once() {
    let content = noise(40_000_000);
    let size = content.len() as u64;
    let pair = Pair::new(&[("a", &content)]).await;
    let token = pair.token(|t| {
        t.max_uses = Some(1);
        t.max_total_bytes = Some(size);
    });
    let (pair, first) = cut(pair, &token).await;
    let resumed = Arc::new(AtomicU64::new(0));
    let from = resumed.clone();
    let options = FetchOptions {
        events: Events::new(move |event| {
            if let Event::Resumed(at) = event {
                from.store(at, Ordering::Relaxed);
            }
        }),
        ..carried_on()
    };
    let second = pair.fetch(Some(&token), options).await.unwrap();
    assert!(second.arrived(), "{second:?}");
    assert_eq!(second.delivery_id, first.delivery_id);
    assert!(resumed.load(Ordering::Relaxed) > 0);
    assert_eq!(pair.got(), [file("a", &content)]);
    assert_eq!(pair.bytes_used(&token), size);
    // It arrived, so the next fetch is a new delivery, which needs a use.
    let third = pair.fetch(Some(&token), carried_on()).await;
    assert!(refused(&third, DeclineReason::TokenUsedUp), "{third:?}");
}

/// Ranges count only with the digest, and a disk may take minutes to read a very
/// large file for it (#440).
#[tokio::test]
async fn a_cut_fetch_in_ranges_goes_on_after_a_long_read() {
    let (large, small) = (noise(40_000_000), noise(50_000));
    let pair = Pair::new(&[("large", &large), ("small", &small)]).await;
    let token = pair.token(|t| t.max_uses = Some(1));
    let cache = tempfile::tempdir().unwrap();
    let outboards = Outboards::open(cache.path(), 1 << 30).unwrap();
    // From memory, the first read takes no time.
    let disk = |takes| Some((outboards.clone(), Duration::from_secs(takes)));
    *pair.sharer.host.reads.lock().unwrap() = disk(0);
    let (pair, first) = cut(pair, &token).await;
    let host = &pair.sharer.host;
    *host.reads.lock().unwrap() = disk(8 * 60);
    let resumed = Arc::new(AtomicU64::new(0));
    let from = resumed.clone();
    let options = FetchOptions {
        events: Events::new(move |event| {
            if let Event::Resumed(at) = event {
                from.store(at, Ordering::Relaxed);
            }
        }),
        ..carried_on()
    };
    let second = pair.fetch(Some(&token), options).await.unwrap();
    assert!(second.arrived(), "{second:?}");
    assert_eq!(second.delivery_id, first.delivery_id);
    assert!(resumed.load(Ordering::Relaxed) > 0);
    assert_eq!(pair.got(), [file("large", &large), file("small", &small)]);
    // It waits 11 minutes for the offer (§3.4), which has to arrive before.
    let within = host.read_again.lock().unwrap()[0].1;
    assert!(within < Duration::from_secs(10 * 60), "{within:?}");
}

/// Only the file that did not arrive needs the long read.
#[tokio::test]
async fn files_that_arrived_do_not_use_up_the_long_read() {
    let (small, large) = (noise(50_000), noise(40_000_000));
    let pair = Pair::new(&[("a", &small), ("b", &small), ("c", &large)]).await;
    let total = 2 * small.len() as u64 + large.len() as u64;
    let token = pair.token(|t| (t.max_uses, t.max_total_bytes) = (Some(1), Some(total)));
    let host = &pair.sharer.host;
    let cache = tempfile::tempdir().unwrap();
    let outboards = Outboards::open(cache.path(), 1 << 30).unwrap();
    *host.reads.lock().unwrap() = Some((outboards, Duration::ZERO));
    let paths = ["a", "b", "c"].map(|name| pair.path(name));
    let items = peerdrop::from_paths(&paths).unwrap().items;
    let [a, b, c] = [0, 1, 2].map(|n: usize| items[n].item.id.clone());
    // The other two go on, so the results of all three come.
    let (canceller, paused) = (Canceller::default(), c.clone());
    let options = FetchOptions {
        cancel: canceller.token(),
        events: Events::new(move |event| {
            if matches!(event, Event::Progress { done, .. } if done > 0) {
                canceller.pause_items([paused.clone()], PauseReason::UserPaused);
            }
        }),
        ..carried_on()
    };
    let first = pair.fetch(Some(&token), options).await.unwrap();
    let ends: Vec<_> = first.items.iter().map(|item| item.result.status).collect();
    assert_eq!(ends, [Status::Saved, Status::Saved, Status::Paused]);
    until("the sharer knows", || {
        !host.shared.lock().unwrap().is_empty()
    })
    .await;
    let second = pair.fetch(Some(&token), carried_on()).await.unwrap();
    assert!(second.arrived(), "{second:?}");
    assert_eq!(second.delivery_id, first.delivery_id);
    let read = host.read_again.lock().unwrap().clone();
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(
        read[0].0 == [c] && read[0].1 > Duration::from_secs(8 * 60),
        "{read:?}"
    );
    assert_eq!(read[1], (vec![a, b], Duration::from_secs(60)));
    let want = [file("a", &small), file("b", &small), file("c", &large)];
    assert_eq!(pair.got(), want);
    assert_eq!(host.state.uses(&token.id()).unwrap(), 1);
    assert_eq!(pair.bytes_used(&token), total);
}

/// Nothing of it is missing, so nobody waits long for its digest.
#[tokio::test]
async fn a_finished_share_is_read_for_a_minute_at_most() {
    let content = noise(50_000);
    let pair = Pair::new(&[("a", &content)]).await;
    let token = pair.token(|t| t.max_uses = Some(1));
    let host = &pair.sharer.host;
    let cache = tempfile::tempdir().unwrap();
    let outboards = Outboards::open(cache.path(), 1 << 30).unwrap();
    *host.reads.lock().unwrap() = Some((outboards, Duration::ZERO));
    let first = pair.fetch(Some(&token), carried_on()).await.unwrap();
    assert!(first.arrived(), "{first:?}");
    until("the sharer knows", || {
        !host.shared.lock().unwrap().is_empty()
    })
    .await;
    let again = FetchOptions {
        delivery_id: Some(first.delivery_id.clone()),
        ..FetchOptions::default()
    };
    let second = pair.fetch(Some(&token), again).await.unwrap();
    assert!(second.arrived() && second.delivery_id == first.delivery_id);
    let read = host.read_again.lock().unwrap().clone();
    assert_eq!(read.len(), 1, "{read:?}");
    assert_eq!(read[0].1, Duration::from_secs(60));
    assert_eq!(pair.got(), [file("a", &content)]);
    assert_eq!(host.state.uses(&token.id()).unwrap(), 1);
}

/// A read of minutes is not worth its end once the peer may not have the file.
#[tokio::test]
async fn a_revoked_token_ends_a_long_read() {
    let pair = Pair::new(&[("a", &noise(40_000_000))]).await;
    let token = pair.token(|_| {});
    let (pair, _) = cut(pair, &token).await;
    let host = pair.sharer.host.clone();
    let cache = tempfile::tempdir().unwrap();
    let outboards = Outboards::open(cache.path(), 1 << 30).unwrap();
    *host.reads.lock().unwrap() = Some((outboards, Duration::MAX));
    let revoked = async {
        until("it reads", || !host.read_again.lock().unwrap().is_empty()).await;
        host.state.revoke(&token.id()).unwrap();
    };
    let fetched = async { tokio::join!(pair.fetch(Some(&token), carried_on()), revoked).0 };
    let fetched = tokio::time::timeout(SOON, fetched).await.expect("an end");
    assert!(
        refused(&fetched, DeclineReason::TokenInvalid),
        "{fetched:?}"
    );
}

/// A file that goes whole goes on without a digest, so nobody waits long for it.
#[tokio::test]
async fn a_file_that_went_whole_is_read_for_a_minute_at_most() {
    let pair = Pair::new(&[("a", &noise(40_000_000))]).await;
    let token = pair.token(|_| {});
    let (pair, _) = cut(pair, &token).await;
    let second = pair.fetch(Some(&token), carried_on()).await.unwrap();
    assert!(second.arrived(), "{second:?}");
    let read = pair.sharer.host.read_again.lock().unwrap().clone();
    assert_eq!(read.len(), 1, "{read:?}");
    assert_eq!(read[0].1, Duration::from_secs(60));
}

#[tokio::test]
async fn another_delivery_needs_the_persons_word() {
    let pair = Pair::new(&[("a", &noise(40_000_000))]).await;
    let token = pair.token(|t| t.max_uses = Some(2));
    let (pair, first) = cut(pair, &token).await;
    std::fs::write(pair.path("a"), "edited").unwrap();
    let again = |accept_new_delivery| FetchOptions {
        delivery_id: Some(first.delivery_id.clone()),
        accept_new_delivery,
        ..FetchOptions::default()
    };
    let asked = pair.fetch(Some(&token), again(false)).await;
    assert!(matches!(asked, Err(Error::DeliveryGone)), "{asked:?}");
    assert_eq!(pair.got(), []);
    let uses = || pair.sharer.host.state.uses(&token.id()).unwrap();
    assert_eq!(uses(), 1);
    let agreed = pair.fetch(Some(&token), again(true)).await.unwrap();
    assert!(agreed.arrived() && agreed.delivery_id != first.delivery_id);
    assert_eq!(pair.got(), [file("a", b"edited")]);
    assert_eq!(uses(), 2);
}

/// The peer that fetches dies around the final name of the file (§9.3).
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_after_a_crash_makes_no_second_file_and_is_paid_once() {
    let content = noise(100_000);
    for fault in [BEFORE_THE_NAME, BEFORE_THE_NOTE, AFTER_THE_NOTE] {
        let mut pair = Pair::new(&[("a", &content)]).await;
        let token = pair.token(|t| {
            (t.max_uses, t.max_total_bytes) = (Some(1), Some(100_000));
        });
        let dir = tempfile::tempdir().unwrap();
        let (me, link) = (pair.me.clone(), pair.link(Some(&token)).await);
        let (state, to) = (
            Arc::new(state_in(dir.path(), Some(fault))),
            pair.to.path().to_owned(),
        );
        let died = tokio::spawn(async move {
            let secret = link.token.as_ref();
            fetch_v2(&me, &link, secret, &state, &to, carried_on()).await
        });
        assert!(!matches!(died.await, Ok(Ok(report)) if report.arrived()));
        pair.state = Arc::new(state_in(dir.path(), None));
        let report = pair.fetch(Some(&token), carried_on()).await.unwrap();
        assert!(report.arrived(), "{report:?}");
        assert_eq!(pair.got(), [file("a", &content)]);
        assert_eq!(pair.sharer.host.state.uses(&token.id()).unwrap(), 1);
        assert_eq!(pair.bytes_used(&token), 100_000);
    }
}
