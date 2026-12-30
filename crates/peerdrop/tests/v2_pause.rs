//! Pausing and cancelling some items of a v2 transfer, between two real peers:
//! §6.6, §6.7 and §9.4 of the specification. `scenarios-v2.json` has the
//! conversations.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::v2::PauseReason;
use peerdrop::{
    Canceller, Event, Events, Node, Outgoing, SendEnd, SendOptions, SendReport, Source,
    SourceReader, v2,
};
use tokio::io::AsyncReadExt;

/// Two whole chunks: the sender holds back a small one until more follows.
const PART: usize = 512 * 1024;

/// Gives the first bytes of a file, and then nothing more.
fn stuck(path: &Path) -> Source {
    let path = path.to_path_buf();
    Source::new(move || {
        let path = path.clone();
        Box::pin(async move {
            let part = tokio::fs::File::open(path).await?.take(PART as u64);
            let (more, never) = tokio::io::duplex(1);
            // Dropped, it would end the source.
            std::mem::forget(more);
            let reader: SourceReader = Box::pin(part.chain(never));
            Ok(reader)
        })
    })
}

/// How each item ended, in the order of their paths, and the bytes that did
/// not have to be sent again.
async fn send(
    node: &Node,
    link: &Link,
    items: Vec<Outgoing>,
    delivery: &str,
    canceller: &Canceller,
) -> (Vec<SendEnd>, u64) {
    let resumed = Arc::new(AtomicU64::new(0));
    let count = resumed.clone();
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        cancel: canceller.token(),
        events: Events::new(move |event| {
            if let Event::Resumed(bytes) = event {
                count.fetch_add(bytes, Relaxed);
            }
        }),
        ..SendOptions::default()
    };
    let session = node.connect_v2(link, SOON, Some(&profile())).await;
    let report: SendReport = session.unwrap().send(items, None, options).await.unwrap();
    assert!(report.error.is_none(), "{:?}", report.error);
    let mut ends: Vec<_> = report.items.into_iter().map(|i| (i.path, i.end)).collect();
    ends.sort_by(|one, other| one.0.cmp(&other.0));
    let ends = ends.into_iter().map(|(_, end)| end).collect();
    (ends, resumed.load(Relaxed))
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_paused_item_comes_again() {
    let receiver = Receiver::start(true).await;
    // Over a VPN, the receiver would first look for a local path.
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let inbox = receiver.host.inbox.clone();
    let (sender, dir) = (node(None).await, tempfile::tempdir().unwrap());
    let paths = ["a", "b", "c"].map(|name| dir.path().join(name));
    let [a, b, c] = [noise(3 * PART), noise(3 * PART + 1), noise(9)];
    for (path, bytes) in paths.iter().zip([&a, &b, &c]) {
        std::fs::write(path, bytes).unwrap();
    }
    let offer = || v2::from_paths(&paths).unwrap().items;

    let mut items = offer();
    for (item, path) in items.iter_mut().zip(&paths).take(2) {
        item.source = Some(stuck(path));
    }
    let [a_id, b_id, c_id] = [0, 1, 2].map(|n| items[n].item.id.clone());
    let canceller = Canceller::default();
    let sizes = || {
        // Beside each is the outboard, with which it can be mended (§7.4).
        let files = partials(&inbox).into_iter();
        let files = files.filter(|path| path.extension().is_none_or(|e| e != "tree"));
        files
            .flat_map(std::fs::metadata)
            .map(|m| m.len())
            .collect::<Vec<_>>()
    };
    let (first, ()) = tokio::join!(send(&sender, &link, items, "d", &canceller), async {
        until("c is saved and a and b are on the way", || {
            inbox.join("c").exists()
                && sizes().iter().filter(|n| **n >= PART as u64 - 32).count() == 2
        })
        .await;
        // A request can name both items. Only the unfinished one can stop (§6.7).
        canceller.cancel_items([b_id, c_id]);
        canceller.pause_items([a_id], PauseReason::UserPaused);
    });
    use SendEnd::{Cancelled, Paused, Saved};
    assert_eq!(first.0, [Paused, Cancelled, Saved]);
    assert_eq!(receiver.files(), [("c".to_owned(), c.clone())]);
    let left = sizes();
    assert_eq!(left.len(), 1, "only the part of a stays");
    assert_eq!(partials(&inbox).len(), 2, "and its outboard");

    let again = send(&sender, &link, offer(), "d", &Canceller::default()).await;
    assert_eq!(again.0, [Saved, Cancelled, Saved]);
    assert_eq!(again.1, left[0] + c.len() as u64, "no byte came twice");
    let mut files = receiver.files();
    files.sort();
    assert_eq!(files, [("a".to_owned(), a), ("c".to_owned(), c)]);
    assert!(partials(&inbox).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_beside_the_commit_tells_what_is_there() {
    let receiver = Receiver::start(true).await;
    // Over a VPN, the receiver would first look for a local path.
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let (sender, dir) = (node(None).await, tempfile::tempdir().unwrap());
    for n in 0..12 {
        *receiver.host.canceller.lock().unwrap() = Canceller::default();
        let name = format!("{n}");
        let path = dir.path().join(&name);
        std::fs::write(&path, noise(100_000)).unwrap();
        let items = v2::from_paths(&[path]).unwrap().items;
        let id = items[0].item.id.clone();
        let canceller = Canceller::default();
        let sending = send(&sender, &link, items, &name, &canceller);
        let ((ends, _), ()) = tokio::join!(sending, async {
            // From before the first byte to after the last one.
            until("the offer", || {
                receiver.host.offers.lock().unwrap().len() > n
            })
            .await;
            tokio::time::sleep(Duration::from_millis(2 * n as u64)).await;
            match n % 2 {
                0 => canceller.cancel_items([id]),
                // Both sides at the same time.
                _ => {
                    canceller.cancel_items([id.clone()]);
                    receiver.host.canceller.lock().unwrap().cancel_items([id]);
                }
            }
        });
        let there = receiver.files().iter().any(|(file, _)| *file == name);
        let saved = ends == [SendEnd::Saved];
        assert!(saved || ends == [SendEnd::Cancelled], "{ends:?}");
        assert_eq!(saved, there, "attempt {n}");
        assert!(partials(&receiver.host.inbox).is_empty());
    }
}

/// Sends `big` with a source that stops after its first part, and, once that
/// part is at the receiver, makes this sender see its paths to it as `kind`.
async fn lose_the_path(
    policy: v2::RoutePolicy,
    kind: v2::PathKind,
) -> (Receiver, Node, Link, tempfile::TempDir, SendReport) {
    let receiver = Receiver::start(true).await;
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let (sender, dir) = (routed(None, policy).await, tempfile::tempdir().unwrap());
    let path = dir.path().join("big");
    std::fs::write(&path, noise(3 * PART)).unwrap();
    let mut items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
    items[0].source = Some(stuck(&path));
    let to: iroh::EndpointId = receiver.node.id().parse().unwrap();
    let inbox = receiver.host.inbox.clone();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        ..SendOptions::default()
    };
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let (report, ()) = tokio::join!(session.send(items, None, options), async {
        let arrived = || {
            partials(&inbox)
                .iter()
                .flat_map(std::fs::metadata)
                .any(|m| m.len() >= PART as u64 - 32)
        };
        until("a part arrived", arrived).await;
        v2::see_paths_as(to, Some(kind));
    });
    v2::see_paths_as(to, None);
    (receiver, sender, link, dir, report.unwrap())
}

/// The file goes on from what arrived, on a path that both allow again.
async fn goes_on(receiver: &Receiver, sender: &Node, link: &Link, dir: &tempfile::TempDir) {
    let items = v2::from_paths(&[dir.path().join("big")]).unwrap().items;
    let (ends, resumed) = send(sender, link, items, "d", &Canceller::default()).await;
    assert_eq!(ends, [SendEnd::Saved]);
    assert!(resumed >= PART as u64 - 32, "{resumed}");
    assert_eq!(receiver.files(), [("big".to_owned(), noise(3 * PART))]);
}

/// §5.2 step 3: control may still go where file bytes may not, so the sender
/// pauses with `route_policy`, and the receiver keeps what came.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_payload_path_pauses_while_control_may_stay() {
    let relay_only = (v2::RoutePolicy::DirectOnly, v2::PathKind::PublicRelay);
    let (receiver, sender, link, dir, report) = lose_the_path(relay_only.0, relay_only.1).await;
    assert_eq!(report.items[0].end, SendEnd::Paused, "{report:?}");
    assert!(
        !partials(&receiver.host.inbox).is_empty(),
        "what arrived is kept"
    );
    goes_on(&receiver, &sender, &link, &dir).await;
}

/// §5.2 step 3: with no path left for control either, the sender says nothing
/// and closes, though both have `pause`.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_control_path_closes_though_pause_was_agreed() {
    let (receiver, sender, link, dir, report) =
        lose_the_path(v2::RoutePolicy::LocalOnly, v2::PathKind::OtherDirect).await;
    assert!(
        matches!(report.error, Some(peerdrop::Error::NoRoute(_))),
        "{report:?}"
    );
    assert_ne!(report.items[0].end, SendEnd::Saved);
    assert!(
        !partials(&receiver.host.inbox).is_empty(),
        "what arrived is kept"
    );
    goes_on(&receiver, &sender, &link, &dir).await;
}
