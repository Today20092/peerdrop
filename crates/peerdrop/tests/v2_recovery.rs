//! What a v2 transfer keeps over a crash, and when it may not use it: §7.2 and
//! §9.4 of the specification. `benches/recovery.rs` kills real processes, and
//! `scenarios-v2.json` has the conversations.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::token::Grant;
use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{Event, Events, Node, SendEnd, SendOptions, SendReport, Source, SourceReader, v2};
use tokio::io::AsyncReadExt;

/// Two whole chunks: the sender holds back a small one until more follows.
const PART: usize = 512 * 1024;

struct Sender {
    node: Node,
    dir: tempfile::TempDir,
    /// The bytes that the last attempt did not have to send.
    resumed: Arc<AtomicU64>,
}

impl Sender {
    async fn new() -> Self {
        Self {
            node: node(None).await,
            dir: tempfile::tempdir().unwrap(),
            resumed: Arc::default(),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("big")
    }

    async fn send(&self, link: &Link, source: Option<Source>) -> SendReport {
        let mut items = v2::from_paths(&[self.path()]).unwrap().items;
        if source.is_some() {
            items[0].source = source;
        }
        self.resumed.store(0, Relaxed);
        let resumed = self.resumed.clone();
        let options = SendOptions {
            delivery_id: Some("d".into()),
            events: Events::new(move |event| {
                if let Event::Resumed(bytes) = event {
                    resumed.store(bytes, Relaxed);
                }
            }),
            ..SendOptions::default()
        };
        let session = self
            .node
            .connect_v2(link, SOON, Some(&profile()))
            .await
            .unwrap();
        session.send(items, None, options).await.unwrap()
    }

    /// Sends a part of the file and no more, until `receiver` has it on disk
    /// and dies.
    async fn cut(&self, receiver: Receiver) -> Receiver {
        let path = self.path();
        let stuck = Source::new(move || {
            let path = path.clone();
            Box::pin(async move {
                let part = tokio::fs::File::open(path).await?.take(PART as u64);
                let (more, never) = tokio::io::duplex(1);
                // Dropped, it would end the source.
                std::mem::forget(more);
                let reader: SourceReader = Box::pin(part.chain(never));
                Ok(reader)
            })
        });
        let link = receiver.link(Mode::Push, None).await;
        let inbox = receiver.host.inbox.clone();
        let (report, receiver) = tokio::join!(self.send(&link, Some(stuck)), async {
            until("the part is on disk", || part(&inbox).1.len() >= PART - 32).await;
            receiver.restart().await
        });
        assert_eq!(report.items[0].end, SendEnd::NotDelivered);
        receiver
    }
}

/// The one unfinished file, beside its outboard.
fn part(inbox: &Path) -> (PathBuf, Vec<u8>) {
    let mut all = partials(inbox).into_iter();
    let path = all.find(|path| path.extension().is_none());
    let path = path.unwrap_or_default();
    let bytes = std::fs::read(&path).unwrap_or_default();
    (path, bytes)
}

/// Changes one byte of a file, and neither its length nor its time.
fn edit(path: &Path, at: usize) -> Vec<u8> {
    let before = std::fs::metadata(path).unwrap();
    let mut bytes = std::fs::read(path).unwrap();
    bytes[at] ^= 1;
    std::fs::write(path, &bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
    let after = file.metadata().unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    bytes
}

#[tokio::test]
async fn a_cut_file_resumes_and_is_saved_once() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    assert!(receiver.names().is_empty(), "nothing looks finished");
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, PART - 32);
    // And once more, after another crash: the sender may not have heard it.
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, whole.len());
    assert!(receiver.files() == [("big".to_owned(), whole)]);
    assert!(partials(&receiver.host.inbox).is_empty());
    assert!(receiver.host.offers.lock().unwrap().is_empty(), "not asked");
}

#[tokio::test]
async fn an_edit_behind_the_saved_part_arrives_as_edited() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1_000_000)).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    let edited = edit(&sender.path(), 900_000);
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert!(sender.resumed.load(Relaxed) > 0);
    assert!(receiver.files() == [("big".to_owned(), edited)]);
}

#[tokio::test]
async fn an_edit_of_a_delivered_file_gets_no_receipt() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    edit(&sender.path(), 900_000);
    let report = sender.send(&link, None).await;
    let refused = SendEnd::Failed(FailReason::HashMismatch);
    assert_eq!(report.items[0].end, refused);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test]
async fn a_damaged_part_is_thrown_away() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    let (path, mut bytes) = part(&receiver.host.inbox);
    bytes[300_000] ^= 1;
    std::fs::write(path, bytes).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed), 0);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

/// The grant a delivery came with stays part of it, also once that grant is
/// gone: without one, its part and its results are out of reach.
#[tokio::test]
async fn a_delivery_of_a_revoked_token_is_not_carried_on() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1000)).unwrap();
    let receiver = Receiver::start(true).await;
    let token = receiver.token(Grant::Push("in".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    assert!(
        send(&sender.node, &link, &[&sender.path()], "d")
            .await
            .arrived()
    );
    receiver.host.state.revoke(&token.id()).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let report = sender.send(&link, None).await;
    assert_eq!(report.declined, Some(DeclineReason::DeliveryConflict));
    assert_eq!(receiver.names(), ["in/big"]);
}
