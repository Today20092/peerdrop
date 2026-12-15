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
