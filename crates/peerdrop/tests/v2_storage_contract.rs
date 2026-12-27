//! What an app's own source and storage can count on, with neither a file nor
//! a folder on either side (docs/bindings/storage.md).
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use common::*;
use peerdrop::state::State;
use peerdrop::v2::from_reader;
use peerdrop::wire::{FailReason, Status};
use peerdrop::{Canceller, FetchOptions, Node, Outgoing, SendEnd, Source, SourceReader};

const MIB: u64 = 1 << 20;
/// Twice the window of one stream (2 MiB): both sides also hold a few chunks of
/// 256 KiB.
const BUDGET: u64 = 4 * MIB;

/// A peer that shares `item`, and one that fetches it.
struct Pair {
    there: Receiver,
    here: Node,
    state: Arc<State>,
    _home: tempfile::TempDir,
}

impl Pair {
    async fn sharing(item: Outgoing) -> Self {
        let there = Receiver::start(true).await;
        there.host.extra.lock().unwrap().push(item);
        let home = tempfile::tempdir().unwrap();
        Self {
            there,
            here: node(Some([7; 32])).await,
            state: Arc::new(state_in(home.path(), None)),
            _home: home,
        }
    }

    async fn fetch(&self, sink: &Sink, options: FetchOptions) -> peerdrop::ReceiveReport {
        fetch_into(&self.here, &self.there, &self.state, sink, options).await
    }

    /// How the sharing side says that its one item ended.
    async fn told(&self) -> SendEnd {
        let shared = &self.there.host.shared;
        until("the sender's report", || !shared.lock().unwrap().is_empty()).await;
        shared.lock().unwrap().remove(0).items[0].end
    }

    async fn part(self) {
        self.here.close().await;
        self.there.node.close().await;
    }
}

/// A stream of no known length that can't seek.
fn pipe(len: u64, flow: &Arc<Flow>) -> Outgoing {
    from_reader("stream", Box::pin(Generated::new(len, flow)))
}

/// Every handle was let go once, after one call that ends it.
#[track_caller]
fn released(sink: &Sink, flow: &Flow, ends: &[&str]) {
    assert_eq!(sink.calls(), ends);
    assert_eq!(sink.released.load(Relaxed), ends.len(), "handles");
    assert_eq!(flow.closed.load(Relaxed), flow.opened.load(Relaxed));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_sink_holds_back_a_source_larger_than_the_budget() {
    let (flow, len) = (Arc::<Flow>::default(), 5 * BUDGET);
    let pair = Pair::sharing(pipe(len, &flow)).await;
    let sink = Sink::new(&flow, false, Ok(Status::Saved));
    let (report, held) = tokio::join!(pair.fetch(&sink, FetchOptions::default()), async {
        let held = flow.stands_still().await;
        sink.gate.send_replace(true);
        held
    });
    assert!(report.arrived(), "{report:?}");
    println!("held at {held}, peak {} bytes", flow.peak.load(Relaxed));
    assert!(held <= BUDGET, "{held} bytes went ahead of a closed sink");
    assert!(flow.peak.load(Relaxed) <= BUDGET, "{:?}", flow.peak);
    assert_eq!(flow.taken.load(Relaxed), len);
    assert!(sink.exact.load(Relaxed));
    assert_eq!(pair.told().await, SendEnd::Saved);
    released(&sink, &flow, &["commit"]);
    pair.part().await;
}

/// Taking every byte proves nothing: the sender hears what the commit says.
#[tokio::test]
async fn the_commit_decides_what_the_sender_hears() {
    let failed = FailReason::NotSaved;
    for (end, told) in [
        (Ok(Status::Saved), SendEnd::Saved),
        (Ok(Status::Received), SendEnd::Received),
        (Err(failed), SendEnd::Failed(failed)),
    ] {
        let flow = Arc::<Flow>::default();
        let pair = Pair::sharing(pipe(MIB + 1, &flow)).await;
        let sink = Sink::new(&flow, true, end);
        let report = pair.fetch(&sink, FetchOptions::default()).await;
        assert_eq!(flow.taken.load(Relaxed), MIB + 1, "all of it was written");
        assert_eq!(report.arrived(), end.is_ok(), "{report:?}");
        assert_eq!(report.items[0].result.reason, end.err());
        assert_eq!(pair.told().await, told);
        released(&sink, &flow, &["commit"]);
        pair.part().await;
    }
}

/// A write that has begun runs to its end first, so a provider must bound it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_in_the_middle_of_a_write_lets_everything_go_once() {
    let flow = Arc::<Flow>::default();
    let pair = Pair::sharing(pipe(5 * BUDGET, &flow)).await;
    let sink = Sink::new(&flow, false, Ok(Status::Saved));
    let canceller = Canceller::default();
    let options = FetchOptions {
        cancel: canceller.token(),
        ..FetchOptions::default()
    };
    let (report, told) = tokio::join!(pair.fetch(&sink, options), async {
        flow.stands_still().await;
        canceller.cancel();
        let told = until("the source is let go", || flow.closed.load(Relaxed) == 1);
        told.await;
        assert!(sink.calls().is_empty(), "the write still runs");
        sink.gate.send_replace(true);
        pair.told().await
    });
    assert!(report.cancelled, "{report:?}");
    assert_eq!(report.items[0].result.status, Status::Cancelled);
    assert_eq!(told, SendEnd::Cancelled);
    released(&sink, &flow, &["discard"]);
    pair.part().await;
}

#[tokio::test]
async fn a_short_write_is_never_a_commit() {
    for reason in [FailReason::NotSaved, FailReason::StorageFull] {
        let flow = Arc::<Flow>::default();
        let pair = Pair::sharing(pipe(MIB, &flow)).await;
        let mut sink = Sink::new(&flow, true, Ok(Status::Saved));
        sink.write_limit = Some((12_345, reason));
        let report = pair.fetch(&sink, FetchOptions::default()).await;
        assert_eq!(flow.taken.load(Relaxed), 12_345);
        assert_eq!(report.items[0].result.reason, Some(reason));
        assert_eq!(pair.told().await, SendEnd::Failed(reason));
        released(&sink, &flow, &["discard"]);
        pair.part().await;
    }
}

#[tokio::test]
async fn a_failed_final_handoff_overrules_the_item_commit() {
    let flow = Arc::<Flow>::default();
    let pair = Pair::sharing(pipe(513, &flow)).await;
    let mut sink = Sink::new(&flow, true, Ok(Status::Received));
    sink.finish = Err(FailReason::NotSaved);
    let report = pair.fetch(&sink, FetchOptions::default()).await;
    assert!(!report.arrived());
    assert_eq!(report.items[0].result.reason, Some(FailReason::NotSaved));
    assert_eq!(pair.told().await, SendEnd::Failed(FailReason::NotSaved));
    released(&sink, &flow, &["commit"]);
    pair.part().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_host_while_a_write_waits_releases_the_handle() {
    let flow = Arc::<Flow>::default();
    let pair = Pair::sharing(pipe(5 * BUDGET, &flow)).await;
    let sink = Sink::new(&flow, false, Ok(Status::Saved));
    tokio::select! {
        report = pair.fetch(&sink, FetchOptions::default()) => panic!("unexpected {report:?}"),
        () = until("blocked writer", || sink.writing.load(Relaxed)) => {}
    }
    pair.part().await;
    until("handles released", || {
        sink.released.load(Relaxed) == 1 && flow.closed.load(Relaxed) == 1
    })
    .await;
    assert!(sink.calls().is_empty());
}

/// An opaque selection. Only the app holds the slot. Opening pins a snapshot.
fn selected(slot: Arc<Mutex<Option<bytes::Bytes>>>) -> Outgoing {
    let item = {
        let selected = slot.lock().unwrap();
        let bytes = selected.as_ref().unwrap();
        let mut item = file("1", "selected", Some(bytes.len() as u64));
        item.blake3 = Some(blake3::hash(bytes).to_hex().to_string());
        item
    };
    let source = Source::new(move || {
        let snapshot = slot.lock().unwrap().clone();
        Box::pin(async move {
            let bytes = snapshot.ok_or(std::io::ErrorKind::PermissionDenied)?;
            let reader: SourceReader = Box::pin(std::io::Cursor::new(bytes));
            Ok(reader)
        })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

#[tokio::test]
async fn a_revoked_or_replaced_selection_cannot_be_reported_as_saved() {
    for replacement in [None, Some(bytes::Bytes::from_static(b"world"))] {
        let replaced = replacement.is_some();
        let slot = Arc::new(Mutex::new(Some(bytes::Bytes::from_static(b"hello"))));
        let pair = Pair::sharing(selected(slot.clone())).await;
        *slot.lock().unwrap() = replacement;
        let sink = Sink::new(&Arc::default(), true, Ok(Status::Saved));
        let report = pair.fetch(&sink, FetchOptions::default()).await;
        assert!(!report.arrived(), "{report:?}");
        if replaced {
            assert_eq!(
                report.items[0].result.reason,
                Some(FailReason::HashMismatch)
            );
        }
        assert!(!sink.calls().contains(&"commit"));
        assert_eq!(
            sink.released.load(Relaxed),
            sink.offsets.lock().unwrap().len()
        );
        assert!(matches!(
            pair.told().await,
            SendEnd::Failed(_) | SendEnd::NotDelivered
        ));
        pair.part().await;
    }
}

/// The app let the first attempt read, and took its permission back before the
/// retry. What came before the cut then proves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn access_revoked_between_a_cut_and_its_retry_saves_nothing() {
    let slot = Arc::new(Mutex::new(Some(vec![0; 2 * BUDGET as usize].into())));
    let mut pair = Pair::sharing(selected(slot.clone())).await;
    let sink = Sink::new(&Arc::default(), false, Ok(Status::Saved));
    let (cut, ()) = tokio::join!(pair.fetch(&sink, FetchOptions::default()), async {
        until("a write waits", || sink.writing.load(Relaxed)).await;
        pair.here.close().await;
        sink.gate.send_replace(true);
    });
    assert!(!cut.arrived(), "{cut:?}");
    assert_eq!(pair.told().await, SendEnd::NotDelivered);

    *slot.lock().unwrap() = None;
    pair.here = node(Some([7; 32])).await;
    let options = FetchOptions {
        delivery_id: Some(cut.delivery_id.clone()),
        ..FetchOptions::default()
    };
    let report = pair.fetch(&sink, options).await;
    assert!(!report.arrived(), "{report:?}");
    assert!(!sink.calls().contains(&"commit"));
    let opened = sink.offsets.lock().unwrap().len();
    assert_eq!(sink.released.load(Relaxed), opened);
    assert!(matches!(
        pair.told().await,
        SendEnd::Failed(_) | SendEnd::NotDelivered
    ));
    pair.part().await;
}

/// The sink answers `None` to [`Destination::partial`], so nothing is asked
/// for from the middle, however much of it was written before.
#[tokio::test(flavor = "multi_thread")]
async fn storage_that_cannot_resume_starts_again_from_zero() {
    let (flow, len) = (Arc::<Flow>::default(), 2 * BUDGET);
    let mut pair = Pair::sharing(Generated::file("big", len, &flow)).await;
    let sink = Sink::new(&flow, false, Ok(Status::Saved));
    let (cut, ()) = tokio::join!(pair.fetch(&sink, FetchOptions::default()), async {
        flow.stands_still().await;
        pair.here.close().await;
        sink.gate.send_replace(true);
    });
    assert!(!cut.arrived(), "{cut:?}");
    assert_eq!(sink.calls(), ["keep"]);

    pair.here = node(Some([7; 32])).await;
    let options = FetchOptions {
        delivery_id: Some(cut.delivery_id.clone()),
        ..FetchOptions::default()
    };
    let report = pair.fetch(&sink, options).await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(report.delivery_id, cut.delivery_id);
    assert_eq!(*sink.offsets.lock().unwrap(), [0, 0]);
    assert!(sink.exact.load(Relaxed));
    until("both readers are let go", || flow.closed.load(Relaxed) == 2).await;
    released(&sink, &flow, &["keep", "commit"]);
    pair.part().await;
}
