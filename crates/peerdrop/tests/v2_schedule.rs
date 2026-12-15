//! Which files take the streams of a transfer (v2 §6.4, §7).
#![allow(clippy::unwrap_used)]

mod common;

use common::{Receiver, SOON, known, node, noise, on_the_lan, profile, until};
use peerdrop::link::Mode;
use peerdrop::wire::{Item, ItemKind};
use peerdrop::{Outgoing, SendEnd, SendOptions, Source, SourceReader};
use tokio::sync::watch;

/// A large file whose bytes are not there until `open` is true.
fn held(name: &str, size: usize, open: &watch::Receiver<bool>) -> Outgoing {
    let item = Item {
        id: name.into(),
        kind: ItemKind::File,
        path: Some(name.into()),
        size: Some(size as u64),
        ..Item::default()
    };
    let open = open.clone();
    let source = Source::new(move || {
        let mut open = open.clone();
        Box::pin(async move {
            open.wait_for(|open| *open).await.unwrap();
            let reader: SourceReader = Box::pin(std::io::Cursor::new(noise(size)));
            Ok(reader)
        })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// Four large files ahead of it in `accept` hold every stream but one.
#[tokio::test]
async fn a_small_file_does_not_wait_behind_four_large_ones() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let (open, opened) = watch::channel(false);
    let mut items: Vec<_> = (0..4)
        .map(|n| held(&format!("large{n}"), 8 << 20, &opened))
        .collect();
    items.push(known("small", 1000));
    let sending = session.send(items, None, SendOptions::default());
    let small_first = async {
        until("the small file", || {
            receiver.names().contains(&"small".to_owned())
        })
        .await;
        open.send_replace(true);
    };
    let (report, ()) = tokio::join!(sending, small_first);
    let report = report.unwrap();
    assert!(
        report.items.iter().all(|i| i.end == SendEnd::Saved),
        "{report:?}"
    );
    assert_eq!(receiver.report().await.items.len(), 5);
    sender.close().await;
    receiver.node.close().await;
}

/// Two streams share one rate, and a rate so slow that a whole chunk would
/// take longer than the receiver's patience still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_capped_rate_holds_over_every_stream_and_times_nothing_out() {
    // The receiver gives up after 5 s without a byte. Each file is one chunk,
    // which takes 8 s at this rate. 2 s was too tight for GitHub's Windows.
    // SAFETY: nextest runs each test in its own process, and this one sets it
    // before it starts a thread or reads it.
    unsafe { std::env::set_var("PEERDROP_TEST_SILENCE", "5") };
    const RATE: u64 = 16 << 10;
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let items: Vec<_> = (0..2).map(|n| known(&format!("f{n}"), 128 << 10)).collect();
    let options = SendOptions {
        max_rate: std::num::NonZeroU64::new(RATE),
        ..SendOptions::default()
    };
    let start = std::time::Instant::now();
    let report = session.send(items, None, options).await.unwrap();
    let took = start.elapsed().as_secs_f64();
    assert!(
        report.items.iter().all(|i| i.end == SendEnd::Saved),
        "{report:?}"
    );
    assert!(report.error.is_none(), "{report:?}");
    // 256 KiB is 16 s at the rate. The first piece of 4 KiB goes at once.
    let rate = f64::from(256 << 10) / took;
    assert!(took >= 15.75, "{took} s");
    assert!(rate >= 0.8 * RATE as f64, "{rate} bytes/s");
    assert_eq!(receiver.report().await.items.len(), 2);
    sender.close().await;
    receiver.node.close().await;
}
