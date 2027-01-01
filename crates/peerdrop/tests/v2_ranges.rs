//! Files that arrive in ranges (§7.4, §7.5), between two whole peers. What a
//! broken peer does is in `scenarios-v2.json`, and the bytes of a range are in
//! `bao-v2.json`.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::v2::ranges::GROUP;
use peerdrop::v2::tree::{Builder, Part, Walk};
use peerdrop::v2::{self, Outboards};
use peerdrop::wire::FailReason;
use peerdrop::{
    Canceller, Event, Events, FolderOptions, Node, NodeOptions, Outgoing, PartReader, SendEnd,
    SendOptions, SendReport, Source, SourceReader, Stored,
};

const MIB: usize = 1 << 20;

/// A file in memory that counts what is read of it, which is what is sent.
struct Memory {
    bytes: Vec<u8>,
    outboard: Vec<u8>,
    /// How often each group was read.
    read: Mutex<BTreeMap<u64, usize>>,
    opened: AtomicUsize,
    /// Can't be read for now.
    broken: Mutex<Range<u64>>,
}

impl Memory {
    fn new(bytes: Vec<u8>) -> Arc<Self> {
        let (mut tree, mut pairs) = (Builder::new(bytes.len() as u64), Vec::new());
        tree.push(&bytes, &mut pairs).unwrap();
        let mut outboard = vec![0; pairs.len() * 64];
        for (at, pair) in pairs {
            outboard[at as usize..][..64].copy_from_slice(&pair);
        }
        Arc::new(Self {
            bytes,
            outboard,
            read: Mutex::default(),
            opened: AtomicUsize::default(),
            broken: Mutex::new(0..0),
        })
    }

    /// The groups that were read since the last call.
    fn read(&self) -> Vec<u64> {
        let read = std::mem::take(&mut *self.read.lock().unwrap());
        assert!(read.values().all(|times| *times == 1), "sent twice");
        read.into_keys().collect()
    }
}

struct Reader(Arc<Memory>);

impl PartReader for Reader {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>> {
        let all = match from {
            Stored::File => &self.0.bytes,
            Stored::Outboard => &self.0.outboard,
        };
        let end = all.len().min(at as usize + len);
        let bytes = Bytes::copy_from_slice(&all[at as usize..end]);
        let mut done = Ok(bytes);
        if from == Stored::File {
            let broken = self.0.broken.lock().unwrap().clone();
            if at < broken.end && broken.start < end as u64 {
                done = Err(std::io::Error::other("broken"));
            } else {
                let mut read = self.0.read.lock().unwrap();
                for group in at / GROUP..(end as u64).div_ceil(GROUP) {
                    *read.entry(group).or_default() += 1;
                }
            }
        }
        Box::pin(async { done })
    }
}

/// `file` as an item that can go in ranges.
fn ranged(file: &Arc<Memory>) -> Outgoing {
    let nothing = Box::pin(tokio::io::empty());
    let mut outgoing = v2::from_reader("big", nothing);
    outgoing.item.size = Some(file.bytes.len() as u64);
    outgoing.item.blake3 = Some(blake3::hash(&file.bytes).to_hex().to_string());
    let (whole, parts) = (file.clone(), file.clone());
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(std::io::Cursor::new(whole.bytes.clone()));
        Box::pin(async { Ok(reader) })
    });
    outgoing.source = Some(source.with_parts(move || {
        parts.opened.fetch_add(1, Relaxed);
        let reader: Arc<dyn PartReader> = Arc::new(Reader(parts.clone()));
        Box::pin(async { Ok(reader) })
    }));
    outgoing
}

async fn give(node: &Node, link: &Link, items: Vec<Outgoing>) -> SendReport {
    give_as(node, link, items, "d").await
}

async fn give_as(node: &Node, link: &Link, items: Vec<Outgoing>, delivery: &str) -> SendReport {
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        ..SendOptions::default()
    };
    let session = node.connect_v2(link, SOON, Some(&profile())).await.unwrap();
    session.send(items, None, options).await.unwrap()
}

/// The unfinished file, beside its outboard.
fn part(receiver: &Receiver) -> PathBuf {
    let all = partials(&receiver.host.inbox);
    let mut all = all.into_iter().filter(|p| p.extension().is_none());
    all.next().unwrap_or_default()
}

/// Sends the first `len` bytes of `file` whole, in mode 0 and without its
/// digest, until the sender is gone.
async fn cut(receiver: &mut Receiver, node: Node, file: &Arc<Memory>, len: usize) {
    use tokio::io::AsyncReadExt;
    let mut outgoing = ranged(file);
    outgoing.item.blake3 = None;
    let bytes = file.bytes[..len].to_vec();
    outgoing.source = Some(Source::new(move || {
        let (more, never) = tokio::io::duplex(1);
        std::mem::forget(more);
        let reader: SourceReader = Box::pin(std::io::Cursor::new(bytes.clone()).chain(never));
        Box::pin(async { Ok(reader) })
    }));
    let link = receiver.link(Mode::Push, None).await;
    let sending = give(&node, &link, vec![outgoing]);
    let watching = async {
        until("the part is on disk", || {
            std::fs::metadata(part(receiver)).is_ok_and(|m| m.len() as usize >= len - 32)
        })
        .await;
        node.close().await;
    };
    tokio::join!(sending, watching);
    receiver.report().await;
}

/// Nobody can come back as the sender without its key.
fn key() -> Option<[u8; 32]> {
    Some([7; 32])
}

#[tokio::test]
async fn one_damaged_byte_costs_one_group() {
    let file = Memory::new(noise(6 * MIB + 100));
    let mut receiver = Receiver::start(true).await;
    cut(&mut receiver, node(key()).await, &file, 4 * MIB).await;
    let path = part(&receiver);
    let mut bytes = std::fs::read(&path).unwrap();
    let there = bytes.len() as u64 / GROUP;
    bytes[3_000_000] ^= 1;
    std::fs::write(&path, bytes).unwrap();

    let link = receiver.link(Mode::Push, None).await;
    let report = give(&node(key()).await, &link, vec![ranged(&file)]).await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
    let mut sent = vec![3_000_000 / GROUP];
    sent.extend(there..=6 * MIB as u64 / GROUP);
    assert_eq!(file.read(), sent);
    assert!(partials(&receiver.host.inbox).is_empty());
}

/// Every group of the file can be right, and the file still not be the one
/// that was sent: something else wrote behind its end.
#[tokio::test]
async fn bytes_behind_the_end_of_a_part_are_not_saved() {
    let file = Memory::new(noise(2 * MIB + 100));
    let mut receiver = Receiver::start(true).await;
    cut(&mut receiver, node(key()).await, &file, MIB).await;
    let path = part(&receiver);
    let mut bytes = file.bytes.clone();
    bytes.extend_from_slice(b"junk");
    std::fs::write(&path, bytes).unwrap();

    let link = receiver.link(Mode::Push, None).await;
    let report = give(&node(key()).await, &link, vec![ranged(&file)]).await;
    assert!(report.arrived(), "{report:?}");
    let files = receiver.files();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1.len(), file.bytes.len());
    assert!(files[0].1 == file.bytes);
    assert!(partials(&receiver.host.inbox).is_empty());
}

/// The bytes of the hash pairs in the stream of a range (§7.5).
fn proof(file: &Memory, range: (u64, u64)) -> usize {
    let root = blake3::hash(&file.bytes);
    let mut walk = Walk::new(root, file.bytes.len() as u64, range);
    let mut pairs = 0;
    while let Some(part) = walk.next() {
        let bytes = match part {
            Part::Pair(at) => &file.outboard[at as usize..][..part.len()],
            Part::Group { offset, .. } => &file.bytes[offset as usize..][..part.len()],
        };
        pairs += usize::from(matches!(part, Part::Pair(_))) * part.len();
        walk.take(bytes).unwrap();
    }
    pairs
}

/// Two groups apart from each other, after both peers came back.
#[tokio::test]
async fn two_holes_cost_two_groups_and_their_proofs() {
    repair_two_holes(NodeOptions::default(), None).await;
}

#[cfg(feature = "lan-tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn two_holes_cost_the_same_on_tcp_fallback() {
    let options = NodeOptions {
        lan_tcp: true,
        ..NodeOptions::default()
    };
    // Only the retry can use TCP. Its only UDP address never answers.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    repair_two_holes(options, Some(silent.local_addr().unwrap())).await;
}

async fn repair_two_holes(options: NodeOptions, silent: Option<std::net::SocketAddr>) {
    let file = Memory::new(noise(6 * MIB + 100));
    let mut receiver = Receiver::as_peer(options.clone(), true, FolderOptions::default()).await;
    cut(&mut receiver, node(key()).await, &file, 4 * MIB).await;
    assert!(
        receiver.host.offers.lock().unwrap()[0]
            .conn
            .iroh()
            .is_some()
    );
    let path = part(&receiver);
    let mut bytes = std::fs::read(&path).unwrap();
    let there = bytes.len() as u64 / GROUP;
    let holes = [40, 200];
    for hole in holes {
        bytes[(hole * GROUP) as usize + 9] ^= 1;
    }
    std::fs::write(&path, bytes).unwrap();
    let receiver = receiver.restart().await;

    let mut link = receiver.link(Mode::Push, None).await;
    if let Some(addr) = silent {
        assert!(!link.lan_tcp.is_empty());
        link.addrs = vec![addr];
    }
    let sender = Node::start(NodeOptions {
        key: key(),
        ..options
    })
    .await
    .unwrap();
    let report = give(&sender, &link, vec![ranged(&file)]).await;
    let over_iroh = receiver.host.offers.lock().unwrap()[0]
        .conn
        .iroh()
        .is_some();
    assert_eq!(over_iroh, silent.is_none());
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].end, SendEnd::Saved);
    assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
    assert!(partials(&receiver.host.inbox).is_empty());
    let mut sent = holes.to_vec();
    sent.extend(there..=6 * MIB as u64 / GROUP);
    assert_eq!(file.read(), sent);
    // What a hole costs beside its 16 KiB: the pairs from the root down to it,
    // one for each level of a tree over 385 groups.
    let proofs = holes.map(|hole| proof(&file, (hole, hole + 1)));
    println!("each hole: {GROUP} bytes and proofs of {proofs:?} bytes");
    assert_eq!(proofs, [9 * 64; 2]);
}

/// A crash leaves any number of bytes. Only whole groups of them count.
#[tokio::test]
async fn a_part_that_ends_around_a_group_goes_on_at_the_group() {
    let file = Memory::new(noise(6 * MIB + 100));
    for (kept, first) in [(0, 0), (16_383, 0), (16_384, 1), (16_385, 1)] {
        let mut receiver = Receiver::start(true).await;
        cut(&mut receiver, node(key()).await, &file, 4 * MIB).await;
        let left = std::fs::File::options().write(true).open(part(&receiver));
        left.unwrap().set_len(kept).unwrap();
        let receiver = receiver.restart().await;

        let link = receiver.link(Mode::Push, None).await;
        let report = give(&node(key()).await, &link, vec![ranged(&file)]).await;
        assert!(report.arrived(), "{kept}: {report:?}");
        assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
        let groups = file.bytes.len() as u64 / GROUP;
        assert_eq!(file.read(), (first..=groups).collect::<Vec<_>>(), "{kept}");
    }
}

/// The sender did not hear that these arrived, and offers them once more.
#[tokio::test]
async fn files_around_one_group_are_saved_once_over_a_restart() {
    for size in [0, 16_383, 16_384, 16_385] {
        let file = Memory::new(noise(size));
        let receiver = Receiver::start(true).await;
        let link = receiver.link(Mode::Push, None).await;
        let report = give(&node(key()).await, &link, vec![ranged(&file)]).await;
        assert!(report.arrived(), "{size}: {report:?}");
        file.read();

        let receiver = receiver.restart().await;
        let link = receiver.link(Mode::Push, None).await;
        let report = give(&node(key()).await, &link, vec![ranged(&file)]).await;
        assert!(report.arrived(), "{size}: {report:?}");
        assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
        assert!(file.read().is_empty(), "{size}: nothing is read again");
    }
}

#[tokio::test]
async fn streams_share_a_file_and_put_it_together() {
    // Any size that ends inside a group, and one that does not.
    for (size, pieces) in [(18 * MIB + 16_383, 8), (5 * MIB, 5)] {
        let file = Memory::new(noise(size));
        let receiver = Receiver::start(true).await;
        let link = receiver.link(Mode::Push, None).await;
        let report = give(&node(None).await, &link, vec![ranged(&file)]).await;
        assert!(report.arrived(), "{report:?}");
        assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
        let groups = (size as u64).div_ceil(GROUP);
        assert_eq!(file.read(), (0..groups).collect::<Vec<_>>());
        // The last group, and a piece of 1 MiB or more for each stream that may
        // run at once.
        assert_eq!(file.opened.load(Relaxed), 1 + pieces);
    }
}

#[tokio::test]
async fn what_arrived_around_a_hole_is_not_sent_again() {
    // Eight pieces of 2 MiB: the damage and the hole are both in the first.
    let file = Memory::new(noise(16 * MIB));
    let receiver = Receiver::start(true).await;
    *file.broken.lock().unwrap() = 100 * GROUP..101 * GROUP;
    let sender = node(key()).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = give(&sender, &link, vec![ranged(&file)]).await;
    let lost = SendEnd::Failed(FailReason::NotReceived);
    assert_eq!(report.items[0].end, lost);
    assert!(receiver.names().is_empty(), "nothing looks finished");
    file.read.lock().unwrap().clear();

    *file.broken.lock().unwrap() = 0..0;
    // And one byte goes bad meanwhile, before the hole.
    let path = part(&receiver);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[MIB] ^= 1;
    std::fs::write(&path, &bytes).unwrap();
    bytes.resize(16 * MIB, 0);
    // The other pieces stopped wherever they were when the file was lost.
    let groups = bytes.chunks(GROUP as usize);
    let groups = groups.zip(file.bytes.chunks(GROUP as usize)).zip(0..);
    let lacks = groups.filter(|((here, right), _)| here != right);
    let lacks: Vec<u64> = lacks.map(|(_, group)| group).collect();
    assert!(lacks.starts_with(&[64, 96]), "{lacks:?}");
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    let there = Arc::new(AtomicU64::default());
    let heard = there.clone();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        events: Events::new(move |event| {
            if let Event::Resumed(bytes) = event {
                heard.fetch_add(bytes, Relaxed);
            }
        }),
        ..SendOptions::default()
    };
    let me = profile();
    let session = sender.connect_v2(&link, SOON, Some(&me)).await.unwrap();
    let report = session.send(vec![ranged(&file)], None, options).await;
    let report = report.unwrap();
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("big".to_owned(), file.bytes.clone())]);
    assert_eq!(file.read(), lacks);
    // The sender hears how much it did not have to send.
    let sent = lacks.len() as u64 * GROUP;
    assert_eq!(there.load(Relaxed), (16 * MIB) as u64 - sent);
}

#[tokio::test]
async fn a_file_that_is_not_what_was_offered_is_not_saved() {
    let file = Memory::new(noise(5 * MIB));
    let mut outgoing = ranged(&file);
    outgoing.item.blake3 = Some(blake3::hash(b"other").to_hex().to_string());
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = give(&node(None).await, &link, vec![outgoing]).await;
    assert!(matches!(report.items[0].end, SendEnd::Failed(_)));
    assert!(receiver.names().is_empty());
}

#[tokio::test]
async fn a_cancel_leaves_nothing_behind() {
    let file = Memory::new(noise(64 * MIB));
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let stop = Canceller::default();
    let options = SendOptions {
        cancel: stop.token(),
        ..SendOptions::default()
    };
    let node = node(None).await;
    let session = node
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let sending = session.send(vec![ranged(&file)], None, options);
    let (report, ()) = tokio::join!(sending, async {
        until("some of it is sent", || file.opened.load(Relaxed) > 1).await;
        stop.cancel();
    });
    let report = report.unwrap();
    assert!(report.cancelled);
    until("the parts are gone", || {
        partials(&receiver.host.inbox).is_empty()
    })
    .await;
    assert!(receiver.names().is_empty());
}

/// The cache holds one outboard at a time here, so each file drops the one of
/// the other, also while both are sent.
#[tokio::test]
async fn outboards_that_were_dropped_are_made_again() {
    let home = tempfile::tempdir().unwrap();
    let path = |name: &str| home.path().join(name);
    let (one, other) = (noise(5 * MIB), noise(6 * MIB));
    std::fs::write(path("one"), &one).unwrap();
    std::fs::write(path("other"), &other).unwrap();
    // 64 bytes for each 16 KiB, and the digest.
    let limit = 6 * 64 * 64 + 32;
    let cache = path("cache");
    let outboards = Outboards::open(&cache, limit).unwrap();
    // They tell which files were sent.
    assert!(peerdrop::owner_only::is_private(&cache).unwrap());
    let mut items = v2::from_paths(&[path("one"), path("other")]).unwrap().items;
    for item in &mut items {
        assert!(outboards.digest(item).await.unwrap());
        assert_eq!(outboard_files(&cache).count(), 1);
    }
    let digest = |bytes: &[u8]| Some(blake3::hash(bytes).to_hex().to_string());
    assert_eq!(items[0].item.blake3, digest(&one));
    assert_eq!(items[1].item.blake3, digest(&other));

    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = give(&node(None).await, &link, items).await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("one".to_owned(), one), ("other".to_owned(), other)]);
    let kept = outboard_files(&cache);
    let kept: u64 = kept.map(|entry| entry.metadata().unwrap().len()).sum();
    assert!(kept <= limit, "{kept}");
}

fn outboard_files(dir: &std::path::Path) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_name() != ".writer")
}

#[tokio::test]
async fn a_full_disk_keeps_no_outboards() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("a");
    std::fs::write(&path, noise(MIB)).unwrap();
    let cache = home.path().join("cache");
    let full = Outboards::with_free_space(&cache, u64::MAX, |_| Some(4000)).unwrap();
    let mut items = v2::from_paths(&[path]).unwrap().items;
    assert!(!full.digest(&mut items[0]).await.unwrap());
    assert_eq!(items[0].item.blake3, None);
    assert_eq!(outboard_files(&cache).count(), 0);
}

/// Files that the time for digests did not reach go whole, and arrive.
#[tokio::test]
async fn files_without_time_for_their_digest_go_whole() {
    let home = tempfile::tempdir().unwrap();
    let path = |name: &str| home.path().join(name);
    let (one, other) = (noise(MIB), noise(2 * MIB));
    std::fs::write(path("one"), &one).unwrap();
    std::fs::write(path("other"), &other).unwrap();
    let cache = path("cache");
    let outboards = Outboards::open(&cache, 1 << 30).unwrap();
    let mut items = v2::from_paths(&[path("one"), path("other")]).unwrap().items;
    let over = tokio::time::Instant::now();
    assert_eq!(outboards.digest_until(&mut items, over, || false).await, 0);
    assert!(items.iter().all(|item| item.item.blake3.is_none()));
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);

    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let report = give(&node(None).await, &link, items).await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("one".to_owned(), one), ("other".to_owned(), other)]);
}

/// An edit after the offer was prepared invalidates its range proofs.
#[tokio::test]
async fn an_outboard_of_an_older_file_is_dropped() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("a");
    let mut bytes = noise(5 * MIB);
    std::fs::write(&path, &bytes).unwrap();
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let outboards = Outboards::open(home.path().join("cache"), 1 << 30).unwrap();
    let item = async || {
        let mut items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
        assert!(outboards.digest(&mut items[0]).await.unwrap());
        items
    };
    let prepared = item().await;
    bytes[4 * MIB] ^= 1;
    std::fs::write(&path, &bytes).unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    drop(file);

    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(None).await;
    let report = give(&sender, &link, prepared).await;
    let lost = SendEnd::Failed(FailReason::NotReceived);
    assert_eq!(report.items[0].end, lost);
    assert!(receiver.names().is_empty());
    let items = item().await;
    assert_eq!(
        items[0].item.blake3,
        Some(blake3::hash(&bytes).to_hex().to_string())
    );
    // Another file now, so it is no retry of that delivery: here, of a peer
    // that never made it.
    let report = give(&node(None).await, &link, items).await;
    assert!(report.arrived(), "{report:?}");
    assert!(receiver.files() == [("a".to_owned(), bytes)]);
}

/// A receiver with the previous version may only request the last group.
/// The new offer must account for changes elsewhere, even with the old stamp.
#[tokio::test]
async fn a_new_offer_checks_the_current_bytes_before_reusing_a_cached_tree() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("report");
    let cache = Outboards::open(home.path().join("cache"), 1 << 20).unwrap();
    let offer = async || {
        let mut items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
        assert!(cache.digest(&mut items[0]).await.unwrap());
        items
    };
    let (receiver, sender) = (reusing().await, node(key()).await);
    let link = receiver.link(Mode::Push, None).await;
    let old = noise(MIB);
    std::fs::write(&path, &old).unwrap();
    let stamp = path.metadata().unwrap().modified().unwrap();
    assert!(
        give_as(&sender, &link, offer().await, "old")
            .await
            .arrived()
    );
    let mut new = old.clone();
    new[0] ^= 1;
    std::fs::write(&path, &new).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert!(
        give_as(&sender, &link, offer().await, "new")
            .await
            .arrived()
    );
    let files = receiver.files();
    assert_eq!(files.len(), 2);
    assert!(files.iter().any(|(_, contents)| *contents == old));
    assert!(files.iter().any(|(_, contents)| *contents == new));
}

#[tokio::test]
async fn a_peer_that_keeps_no_parts_does_not_say_that_it_can_go_on() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(None).await;
    for (hands_on, recovers) in [(false, true), (true, false)] {
        receiver.host.hands_on.store(hands_on, Relaxed);
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        let theirs = &session.negotiated().theirs().capabilities;
        for capability in [v2::capability::BAO_RANGES, v2::capability::PAUSE] {
            let says = theirs.iter().any(|c| c == capability);
            assert_eq!(says, recovers, "{capability}");
        }
        // What has nothing to do with storage stays.
        assert!(theirs.iter().any(|c| c == v2::capability::PAGED_MANIFEST));
    }
}

/// As `v2_recovery` has it for a file that comes whole (§9.3).
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_around_the_final_name_makes_no_second_file() {
    let file = Memory::new(noise(100_000));
    for fault in [BEFORE_THE_NAME, BEFORE_THE_NOTE, AFTER_THE_NOTE] {
        let receiver = Receiver::start(true).await.restart_to_die(fault).await;
        let link = receiver.link(Mode::Push, None).await;
        let node = node(key()).await;
        let report = give(&node, &link, vec![ranged(&file)]).await;
        assert_eq!(report.items[0].end, SendEnd::Unconfirmed, "never told");
        assert!(file.opened.swap(0, Relaxed) > 0, "it went in ranges");
        let receiver = receiver.restart().await;
        let link = receiver.link(Mode::Push, None).await;
        assert!(give(&node, &link, vec![ranged(&file)]).await.arrived());
        assert_eq!(receiver.names(), ["big"]);
        assert_eq!(receiver.state_keys("will-"), 0, "names do not stay");
    }
}

/// A receiver that may reuse what a peer sent before (§9.6).
async fn reusing() -> Receiver {
    let options = FolderOptions {
        reuse: true,
        ..FolderOptions::default()
    };
    Receiver::with(true, options).await
}

/// Sends `file` as a new delivery, and returns the groups that were sent.
async fn again(receiver: &Receiver, sender: &Node, file: &Arc<Memory>, delivery: &str) -> Vec<u64> {
    let link = receiver.link(Mode::Push, None).await;
    let report = give_as(sender, &link, vec![ranged(file)], delivery).await;
    assert!(report.arrived(), "{report:?}");
    file.read()
}

fn all(file: &Memory) -> Vec<u64> {
    (0..(file.bytes.len() as u64).div_ceil(GROUP)).collect()
}

#[tokio::test]
async fn the_same_file_again_costs_one_group() {
    let file = Memory::new(noise(8 * MIB + 5));
    let (receiver, sender) = (reusing().await, node(key()).await);
    assert_eq!(again(&receiver, &sender, &file, "a").await, all(&file));
    // The last group shows that the size is right (§7.5).
    assert_eq!(
        again(&receiver, &sender, &file, "b").await,
        [8 * MIB as u64 / GROUP]
    );
    let names = receiver.names();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        receiver
            .files()
            .iter()
            .all(|(_, bytes)| *bytes == file.bytes)
    );
}

#[tokio::test]
async fn an_edited_file_sends_what_changed() {
    let old = Memory::new(noise(32 * MIB));
    let mut bytes = old.bytes.clone();
    let changed = 10 * MIB..11 * MIB;
    bytes[changed.clone()]
        .iter_mut()
        .for_each(|byte| *byte ^= 0x5a);
    let new = Memory::new(bytes);
    let (receiver, sender) = (reusing().await, node(key()).await);
    again(&receiver, &sender, &old, "a").await;
    let sent = again(&receiver, &sender, &new, "b").await;
    let groups = changed.start as u64 / GROUP..changed.end as u64 / GROUP;
    assert!(groups.clone().all(|group| sent.contains(&group)));
    // The rest found which parts changed.
    assert!(sent.len() <= groups.count() + 24, "{} groups", sent.len());
    let files = receiver.files();
    assert!(files.iter().any(|(_, bytes)| *bytes == new.bytes));
    assert!(files.iter().any(|(_, bytes)| *bytes == old.bytes));
}

#[tokio::test]
async fn what_another_peer_sent_is_never_reused() {
    let file = Memory::new(noise(4 * MIB));
    let receiver = reusing().await;
    again(&receiver, &node(key()).await, &file, "a").await;
    let other = node(Some([8; 32])).await;
    assert_eq!(again(&receiver, &other, &file, "a").await, all(&file));
}

#[tokio::test]
async fn a_file_that_no_peer_sent_is_never_read() {
    let file = Memory::new(noise(4 * MIB));
    let receiver = reusing().await;
    std::fs::create_dir_all(&receiver.host.inbox).unwrap();
    std::fs::write(receiver.host.inbox.join("big"), &file.bytes).unwrap();
    let sender = node(key()).await;
    assert_eq!(again(&receiver, &sender, &file, "a").await, all(&file));
    // Its own copy is no base for later either: the name was taken.
    assert_eq!(again(&receiver, &sender, &file, "b").await, all(&file));
}

#[tokio::test]
async fn a_file_changed_here_since_is_not_reused() {
    let file = Memory::new(noise(4 * MIB));
    let (receiver, sender) = (reusing().await, node(key()).await);
    again(&receiver, &sender, &file, "a").await;
    let saved = receiver.host.inbox.join("big");
    let mut bytes = std::fs::read(&saved).unwrap();
    bytes[MIB] ^= 1;
    std::fs::write(&saved, &bytes).unwrap();
    // What the person here changed would show in what is asked for.
    assert_eq!(again(&receiver, &sender, &file, "b").await, all(&file));
    assert!(receiver.files().iter().any(|(_, b)| *b == file.bytes));
}

#[tokio::test]
async fn without_the_option_nothing_is_reused() {
    let file = Memory::new(noise(4 * MIB));
    let (receiver, sender) = (Receiver::start(true).await, node(key()).await);
    again(&receiver, &sender, &file, "a").await;
    assert_eq!(again(&receiver, &sender, &file, "b").await, all(&file));
}

/// Without `blake3`, the copy is a partial file of mode 0, whose start the
/// sender checks (§7.2): one that differs is sent again from `0`.
#[tokio::test]
async fn without_a_digest_a_changed_file_still_arrives_as_sent() {
    let old = Memory::new(noise(4 * MIB));
    let mut bytes = old.bytes.clone();
    bytes[MIB] ^= 1;
    let new = Memory::new(bytes);
    let (receiver, sender) = (reusing().await, node(key()).await);
    for (file, delivery) in [(&old, "a"), (&new, "b")] {
        let mut plain = ranged(file);
        plain.item.blake3 = None;
        let link = receiver.link(Mode::Push, None).await;
        let report = give_as(&sender, &link, vec![plain], delivery).await;
        assert!(report.arrived(), "{report:?}");
    }
    let files = receiver.files();
    assert!(files.iter().any(|(_, bytes)| *bytes == new.bytes));
    assert!(files.iter().any(|(_, bytes)| *bytes == old.bytes));
}

#[tokio::test]
async fn a_much_smaller_file_at_the_same_path_arrives_as_sent() {
    let old = Memory::new(noise(8 * MIB));
    let new = Memory::new(old.bytes[..MIB + 7].to_vec());
    let (receiver, sender) = (reusing().await, node(key()).await);
    again(&receiver, &sender, &old, "a").await;
    // Its start is that of the old one, so only the last group comes (§7.5).
    assert_eq!(
        again(&receiver, &sender, &new, "b").await,
        [MIB as u64 / GROUP]
    );
    assert!(receiver.files().iter().any(|(_, b)| *b == new.bytes));
}
