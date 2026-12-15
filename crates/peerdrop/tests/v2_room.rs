//! The room that v2 transfers take on a drive, between two real peers: §9.2 of
//! the specification, rules 1 and 2. The drive's free space is made up, so no
//! drive is filled.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering::Relaxed;

use common::*;
use peerdrop::token::Grant;
use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{Canceller, Event, Events, Outgoing, SendEnd, SendOptions, Source, SourceReader};

/// More than one message may list, so they come in pages.
const MANY: u64 = 10_001;

fn many() -> Vec<Outgoing> {
    (0..MANY).map(|n| known(&format!("{n:05}"), 1)).collect()
}

const LIMIT: usize = 100_000;

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_takes_what_fits_to_the_byte() {
    let drive = Drive::with(LIMIT as u64, None).await;
    for size in [LIMIT - 1, LIMIT, LIMIT + 1] {
        let fits = size <= LIMIT;
        let full = (!fits).then_some(DeclineReason::StorageFull);
        let report = drive
            .send(vec![known(&format!("known-{size}"), size)])
            .await;
        assert_eq!((report.arrived(), report.declined), (fits, full), "{size}");

        let report = drive.send(vec![pipe(&format!("pipe-{size}"), size)]).await;
        let end = if fits {
            SendEnd::Saved
        } else {
            SendEnd::Failed(FailReason::StorageFull)
        };
        assert_eq!(report.items[0].end, end, "{size}");
    }
    let mut files = drive.receiver.files();
    files.sort();
    let saved = files.iter().map(|(name, bytes)| (&**name, bytes.len()));
    assert_eq!(
        saved.collect::<Vec<_>>(),
        [
            ("known-100000", LIMIT),
            ("known-99999", LIMIT - 1),
            ("pipe-100000", LIMIT),
            ("pipe-99999", LIMIT - 1),
        ]
    );
    assert!(partials(&drive.receiver.host.inbox).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limit_of_a_transfer_holds_to_the_byte() {
    let drive = Drive::with(u64::MAX, Some(LIMIT as u64)).await;
    for size in [LIMIT - 1, LIMIT, LIMIT + 1] {
        let fits = size <= LIMIT;
        let large = (!fits).then_some(DeclineReason::TooLarge);
        let report = drive
            .send(vec![known(&format!("known-{size}"), size)])
            .await;
        assert_eq!((report.arrived(), report.declined), (fits, large), "{size}");

        // Beside one whose size is known, which counts too.
        let items = vec![known(&format!("one-{size}"), 1), pipe("pipe", size - 1)];
        let end = if fits {
            SendEnd::Saved
        } else {
            SendEnd::Failed(FailReason::TooLarge)
        };
        assert_eq!(drive.send(items).await.items[1].end, end, "{size}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_files_fit_on_a_full_drive() {
    let drive = Drive::with(0, Some(0)).await;
    let report = drive.send(vec![known("known", 0), pipe("pipe", 0)]).await;
    assert!(report.arrived(), "{report:?}");
    let report = drive.send(vec![pipe("more", 1)]).await;
    assert_eq!(report.items[0].end, SendEnd::Failed(FailReason::TooLarge));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_in_pages_needs_the_room_of_all_its_pages() {
    for (free, max_bytes, declined) in [
        (MANY - 1, None, Some(DeclineReason::StorageFull)),
        (MANY, None, None),
        (u64::MAX, Some(MANY - 1), Some(DeclineReason::TooLarge)),
        (u64::MAX, Some(MANY), None),
    ] {
        let drive = Drive::with(free, max_bytes).await;
        // Saving them all would only take long.
        let canceller = Canceller::default();
        let options = SendOptions {
            cancel: canceller.token(),
            events: Events::new(move |event| {
                if matches!(event, Event::Accepted) {
                    canceller.cancel();
                }
            }),
            ..SendOptions::default()
        };
        let report = drive.offer(many(), options).await;
        assert_eq!(report.declined, declined, "{free} {max_bytes:?}");
        assert_eq!(report.cancelled, declined.is_none());
    }
    // Only what the person wants counts.
    let drive = Drive::with(1, None).await;
    *drive.receiver.host.takes.lock().unwrap() = Some(vec!["00007".into()]);
    let report = drive.send(many()).await;
    assert_eq!(report.declined, None);
    assert_eq!(drive.receiver.names(), ["00007"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_transfers_that_fit_only_alone_do_not_both_run() {
    let drive = Drive::with(LIMIT as u64, None).await;
    let mut stuck = known("stuck", LIMIT);
    stuck.source = Some(Source::new(|| {
        let (more, never) = tokio::io::duplex(1);
        // Dropped, it would end the source.
        std::mem::forget(more);
        let reader: SourceReader = Box::pin(never);
        Box::pin(async { Ok(reader) })
    }));
    let canceller = Canceller::default();
    let (accepted, hears) = tokio::sync::oneshot::channel();
    let accepted = std::sync::Mutex::new(Some(accepted));
    let options = SendOptions {
        cancel: canceller.token(),
        events: Events::new(move |event| {
            if matches!(event, Event::Accepted) {
                accepted.lock().unwrap().take().unwrap().send(()).unwrap();
            }
        }),
        ..SendOptions::default()
    };
    let others = async {
        hears.await.unwrap();
        let report = drive.send(vec![known("small", 1)]).await;
        assert_eq!(report.declined, Some(DeclineReason::StorageFull));
        let report = drive.send(vec![pipe("pipe", 1)]).await;
        assert_eq!(
            report.items[0].end,
            SendEnd::Failed(FailReason::StorageFull)
        );
        canceller.cancel();
    };
    let (first, ()) = tokio::join!(drive.offer(vec![stuck], options), others);
    assert!(first.cancelled);
    let report = drive.send(vec![known("whole", LIMIT)]).await;
    assert!(report.arrived(), "{report:?}");
}

/// The room is asked for after the quota is held, and before a use is spent.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_drive_spends_nothing_of_a_token() {
    let drive = Drive::with(LIMIT as u64 - 1, None).await;
    let grant = Grant::Push("album".into());
    let token = drive.receiver.token(grant, Some(1));
    for (free, declined) in [
        (LIMIT - 1, Some(DeclineReason::StorageFull)),
        (LIMIT, None),
        (LIMIT, Some(DeclineReason::TokenUsedUp)),
    ] {
        drive.free.store(free as u64, Relaxed);
        let session = drive
            .sender
            .connect_v2(&drive.link, SOON, Some(&profile()))
            .await
            .unwrap();
        let sent = session.send(
            vec![known("a", LIMIT)],
            Some(&token.secret),
            SendOptions::default(),
        );
        assert_eq!(sent.await.unwrap().declined, declined);
    }
    assert_eq!(drive.receiver.names(), ["album/a"]);
}
