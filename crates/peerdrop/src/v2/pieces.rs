//! Ranges between a stream and a file (§7.5): one is sent, one is taken, and
//! what is on disk is checked. Each holds at most a few hundred KiB.

use bytes::{Bytes, BytesMut};
use iroh::endpoint::SendStream;
use tokio::io::AsyncReadExt;

use super::ranges::{GROUP, GroupRange};
use super::streams::Arrived;
use super::tree::{PAIR, Part, Walk, finish, outboard_len, subtree};
use crate::control::{Cancel, Meter};
use crate::parts::{PartReader, PartWriter, Stored};
use crate::send::{CHUNK, NotSent};
use crate::wire::FailReason;

/// How much of an outboard is read at once: 128 KiB, the pairs of 32 MiB.
const PAGE: usize = 128 * 1024;
/// Extra receive buffer for the hash pairs leading to a short repair range
/// (up to 64 tree levels = 4 KiB).
const PROOF_HEADROOM: usize = 4096;

/// What a file should be: its digest and its size.
pub(super) type Claim = (blake3::Hash, u64);

/// Reads ahead, as a walk mostly goes forward.
struct Window {
    from: Stored,
    page: usize,
    /// Nothing from here on is wanted.
    end: u64,
    at: u64,
    bytes: Bytes,
}

impl Window {
    /// Fewer bytes than `len` where the file has no more.
    async fn read(&mut self, file: &dyn PartReader, at: u64, len: usize) -> std::io::Result<Bytes> {
        let held = self.at..self.at + self.bytes.len() as u64;
        if !(held.contains(&at) && at + len as u64 <= held.end) {
            let ahead = self.end.saturating_sub(at).min(self.page as u64) as usize;
            self.bytes = file.read(self.from, at, ahead.max(len)).await?;
            self.at = at;
        }
        let from = (at - self.at) as usize;
        Ok(self.bytes.slice(from..self.bytes.len().min(from + len)))
    }
}

/// The parts of a range as a walk asks for them.
struct Stock<'a> {
    file: &'a dyn PartReader,
    data: Window,
    outboard: Window,
}

impl<'a> Stock<'a> {
    fn new(file: &'a dyn PartReader, size: u64, range: GroupRange) -> Self {
        let window = |from, page, end| Window {
            from,
            page,
            end,
            at: 0,
            bytes: Bytes::new(),
        };
        let end = size.min(range.1.saturating_mul(GROUP));
        Self {
            file,
            data: window(Stored::File, CHUNK, end),
            outboard: window(Stored::Outboard, PAGE, outboard_len(size)),
        }
    }

    async fn part(&mut self, part: Part) -> std::io::Result<Bytes> {
        match part {
            Part::Pair(at) => self.outboard.read(self.file, at, PAIR).await,
            Part::Group { offset, len } => self.data.read(self.file, offset, len).await,
        }
    }
}

/// Sends what comes behind the header of a range. Every part is checked first:
/// a file that changed since it was offered is not sent as what it was.
pub(super) async fn send(
    out: &mut SendStream,
    file: &dyn PartReader,
    (root, size): Claim,
    range: GroupRange,
    meter: &Meter,
) -> Result<(), NotSent> {
    let mut walk = Walk::new(root, size, range);
    let mut stock = Stock::new(file, size, range);
    let mut ready = BytesMut::new();
    let mut sent = Ok(());
    while sent.is_ok()
        && let Some(part) = walk.next()
    {
        match stock.part(part).await {
            Ok(bytes) if walk.take(&bytes).is_ok() => ready.extend_from_slice(&bytes),
            Ok(_) => {
                file.differs();
                sent = Err(NotSent);
            }
            Err(_) => sent = Err(NotSent),
        }
        // What was right still goes out when the rest can't.
        if ready.len() >= CHUNK || walk.next().is_none() || sent.is_err() {
            let chunk = ready.split().freeze();
            meter.write(out, chunk).await.map_err(|_| NotSent)?;
        }
    }
    sent
}

/// Above this many groups, a part of the tree whose pair is not here, and
/// whose bytes here differ, is not asked for whole: first one group of it,
/// which brings the pairs that say which of its parts differ.
const PROBE_ABOVE: u64 = 16;
/// How many times a file is probed. Then what still differs is asked for
/// whole: each look reads the parts that differ once more.
pub(super) const PROBES: u8 = 6;

/// What of `range` the file does not hold as its digest says: never written,
/// or damaged since. `hashed` hears how far it is.
///
/// With `reuse`, the bytes here may be those of an older file. Where a pair is
/// missing, the bytes below it count if they hash to what the pair above says
/// (§9.6). With `probe`, parts that differ and are large are probed: the
/// second list names them, to be looked at again once their proofs
/// have come. A look that finds several parts, and none the same, asks for
/// them whole: the file was rewritten, and each look would read it again.
pub(super) async fn missing(
    file: &dyn PartReader,
    (root, size): Claim,
    range: GroupRange,
    hashed: &(dyn Fn(u64) + Sync),
    (reuse, probe): (bool, bool),
) -> (Vec<GroupRange>, Vec<GroupRange>) {
    let (mut missing, mut probes): (Vec<GroupRange>, _) = (Vec::new(), Vec::new());
    let mut add = |(start, end): GroupRange| match missing.last_mut() {
        Some(before) if before.1 == start => before.1 = end,
        _ => missing.push((start, end)),
    };
    // What differs, and whether it is a large part of the tree; and whether
    // any part here was the same.
    let (mut differs, mut same) = (Vec::new(), false);
    let mut walk = Walk::new(root, size, range);
    let mut stock = Stock::new(file, size, range);
    while let Some(part) = walk.next() {
        let bytes = stock.part(part).await.unwrap_or_default();
        if let Part::Group { offset, len } = part {
            hashed(offset + len as u64);
        }
        if walk.take(&bytes).is_ok() {
            continue;
        }
        let node = walk
            .node()
            .filter(|_| reuse && matches!(part, Part::Pair(_)));
        let Some((start, end)) = walk.skip() else {
            break;
        };
        let Some((whole, hash, root)) = node.filter(|(whole, ..)| *whole == (start, end)) else {
            differs.push(((start, end), false));
            continue;
        };
        hashed(size.min(end * GROUP));
        if holds(file, size, whole, hash, root).await {
            same = true;
            continue;
        }
        differs.push((whole, end - start > PROBE_ABOVE));
    }
    let probe = probe && (same || differs.len() < 2);
    // Only after finding matching subtrees. With a single large difference,
    // ask for both ends in the same request. The proof at the left edge
    // locates early edits that a succession of right edges halves each time.
    // Leave the first probe and the cost of a full rewrite unchanged.
    let both = same && differs.len() == 1;
    for (range, large) in differs {
        if probe && large {
            probes.push(range);
            if both {
                add((range.0, range.0 + 1));
            }
            add((range.1 - 1, range.1));
        } else {
            add(range);
        }
    }
    (missing, probes)
}

/// Whether the bytes here of a part of the tree have the hash that the pair
/// above it gives.
async fn holds(
    file: &dyn PartReader,
    size: u64,
    (start, end): GroupRange,
    hash: blake3::Hash,
    root: bool,
) -> bool {
    let (mut at, end) = (start * GROUP, size.min(end * GROUP));
    let mut hasher = subtree(start);
    while at < end {
        let len = (end - at).min(CHUNK as u64 * 4) as usize;
        match file.read(Stored::File, at, len).await {
            Ok(bytes) if bytes.len() == len => drop(hasher.update(&bytes)),
            _ => return false,
        }
        at += len as u64;
    }
    finish(&hasher, root) == hash
}

/// Why a range did not arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Torn {
    Stopped,
    /// It ended early, or went on after its end.
    Length,
    Differs,
    Storage(FailReason),
}

/// Takes a range from its stream, and writes what it has checked. Returns up
/// to which group all is written, and why that is not enough. Either of `stop`
/// ends it.
pub(super) async fn take(
    arrived: Arrived,
    file: &dyn PartWriter,
    (root, size): Claim,
    range: GroupRange,
    stop: &[Cancel; 2],
    meter: &Meter,
) -> (u64, Result<(), Torn>) {
    // Dropped at the end, the stream asks the sender to stop, with code 0.
    let Arrived {
        header,
        mut stream,
        first,
    } = arrived;
    let id = &header.item_id;
    let mut walk = Walk::new(root, size, range);
    let mut came = BytesMut::from(first);
    // Only reserve a whole chunk for large ranges. A short repair also
    // carries the hash pairs on the way to its first group.
    let capacity = header.body_len.unwrap_or(0).min(CHUNK as u64) as usize;
    let capacity = (capacity + PROOF_HEADROOM).min(CHUNK);
    let (mut data, mut pairs) = (BytesMut::new(), Vec::new());
    // Groups that are checked, and those of them that are written.
    let (mut checked, mut written) = (range.0, range.0);
    loop {
        let mut end = None;
        while let Some(part) = walk.next().filter(|part| part.len() <= came.len()) {
            let bytes = came.split_to(part.len());
            if walk.take(&bytes).is_err() {
                end = Some(Err(Torn::Differs));
                break;
            }
            match part {
                Part::Pair(at) => {
                    let mut pair = [0; PAIR];
                    pair.copy_from_slice(&bytes);
                    pairs.push((at, pair));
                }
                Part::Group { .. } => {
                    if data.is_empty() && walk.next().is_none() {
                        data = bytes;
                    } else {
                        data.extend_from_slice(&bytes);
                    }
                    checked += 1;
                }
            }
        }
        // The stream has to end here (§7.5).
        if end.is_none() && walk.next().is_none() && !came.is_empty() {
            end = Some(Err(Torn::Length));
        }
        let mut flush = data.len() >= CHUNK || end.is_some();
        if end.is_none() && !flush && !data.is_empty() {
            if came.capacity() - came.len() < capacity.min(GROUP as usize) {
                came.reserve(capacity);
            }
            // Coalesce bytes already queued in QUIC up to `CHUNK`, but flush
            // verified groups to disk once the stream pauses.
            match n0_future::future::poll_once(stream.read_buf(&mut came)).await {
                Some(Ok(0)) if walk.next().is_none() => end = Some(Ok(())),
                Some(Ok(0) | Err(_)) => end = Some(Err(Torn::Length)),
                Some(Ok(_)) => continue,
                None => flush = true,
            }
        }
        if (flush || end.is_some()) && (!data.is_empty() || !pairs.is_empty()) {
            let bytes = data.split().freeze();
            let len = bytes.len() as u64;
            let pairs = std::mem::take(&mut pairs);
            if let Err(reason) = file.write(written * GROUP, bytes, pairs).await {
                return (written, Err(Torn::Storage(reason)));
            }
            written = checked;
            meter.add(len);
        }
        if let Some(end) = end {
            return (written, end);
        }
        if came.capacity() - came.len() < capacity.min(GROUP as usize) {
            came.reserve(capacity);
        }
        end = tokio::select! {
            biased;
            () = stop[0].halted(id) => Some(Err(Torn::Stopped)),
            () = stop[1].halted(id) => Some(Err(Torn::Stopped)),
            read = stream.read_buf(&mut came) => match read {
                Ok(0) if walk.next().is_none() => Some(Ok(())),
                Ok(0) | Err(_) => Some(Err(Torn::Length)),
                Ok(_) => None,
            },
        };
        if let Some(end) = end {
            if !data.is_empty() || !pairs.is_empty() {
                let bytes = data.split().freeze();
                let len = bytes.len() as u64;
                let pairs = std::mem::take(&mut pairs);
                if let Err(reason) = file.write(written * GROUP, bytes, pairs).await {
                    return (written, Err(Torn::Storage(reason)));
                }
                written = checked;
                meter.add(len);
            }
            return (written, end);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::Mutex;

    use n0_future::boxed::BoxFuture;

    use super::*;
    use crate::v2::ranges::groups;
    use crate::v2::tree::Builder;

    /// A file here, and the pairs that came for it.
    struct Here {
        file: Mutex<Vec<u8>>,
        pairs: Mutex<Vec<u8>>,
        /// How many bytes of the file were read.
        read: std::sync::atomic::AtomicU64,
    }

    impl PartReader for Here {
        fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>> {
            let all = match from {
                Stored::File => {
                    let ordering = std::sync::atomic::Ordering::Relaxed;
                    self.read.fetch_add(len as u64, ordering);
                    self.file.lock().unwrap()
                }
                Stored::Outboard => self.pairs.lock().unwrap(),
            };
            let at = (at as usize).min(all.len());
            let bytes = Bytes::copy_from_slice(&all[at..all.len().min(at + len)]);
            Box::pin(async { Ok(bytes) })
        }
    }

    fn noise(len: usize, seed: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len);
        let mut hasher = blake3::Hasher::new();
        hasher.update(&[seed]);
        let mut reader = hasher.finalize_xof();
        bytes.resize(len, 0);
        reader.fill(&mut bytes);
        bytes
    }

    fn tree(bytes: &[u8]) -> (blake3::Hash, Vec<u8>) {
        let (mut builder, mut pairs) = (Builder::new(bytes.len() as u64), Vec::new());
        builder.push(bytes, &mut pairs).unwrap();
        let mut outboard = vec![0; outboard_len(bytes.len() as u64) as usize];
        for (at, pair) in pairs {
            outboard[at as usize..][..PAIR].copy_from_slice(&pair);
        }
        (builder.finish().unwrap(), outboard)
    }

    /// Takes the ranges that `missing` asks for, as the sender would send
    /// them, until nothing is missing. Returns how many groups came.
    async fn reuse(new: &[u8], here: &Here) -> u64 {
        looks(new, here).await.0
    }

    /// The same, and how many times it looked.
    async fn looks(new: &[u8], here: &Here) -> (u64, usize) {
        let size = new.len() as u64;
        let (root, outboard) = tree(new);
        let mut look = vec![(0, groups(size))];
        let mut came = 0;
        for round in 1..64 {
            let (mut want, mut again) = (Vec::new(), Vec::new());
            for range in look {
                let probe = round <= usize::from(PROBES) + 1;
                let found = missing(here, (root, size), range, &|_| {}, (true, probe)).await;
                let (missing, probes) = found;
                assert!(missing.windows(2).all(|pair| pair[0].1 <= pair[1].0));
                want.extend(missing);
                again.extend(probes);
            }
            for range in want {
                let mut walk = Walk::new(root, size, range);
                while let Some(part) = walk.next() {
                    let (at, all) = match part {
                        Part::Pair(at) => (at as usize, &mut *here.pairs.lock().unwrap()),
                        Part::Group { offset, .. } => {
                            came += 1;
                            (offset as usize, &mut *here.file.lock().unwrap())
                        }
                    };
                    let bytes = match part {
                        Part::Pair(at) => &outboard[at as usize..][..PAIR],
                        Part::Group { offset, len } => &new[offset as usize..][..len],
                    };
                    all[at..at + bytes.len()].copy_from_slice(bytes);
                    walk.take(bytes).unwrap();
                }
            }
            if again.is_empty() {
                return (came, round);
            }
            look = again;
        }
        panic!("it never ends");
    }

    fn base(old: Vec<u8>, size: usize) -> Here {
        let mut file = old;
        file.resize(size, 0);
        Here {
            file: Mutex::new(file),
            pairs: Mutex::new(vec![0; outboard_len(size as u64) as usize]),
            read: 0.into(),
        }
    }

    #[tokio::test]
    async fn early_edits_do_not_need_one_round_trip_per_tree_level() {
        for size in [1024 * GROUP as usize, 1291 * GROUP as usize + 263] {
            let new = noise(size, 7);
            for at in [0, GROUP as usize, size - 1] {
                let mut old = new.clone();
                old[at] ^= 1;
                let here = base(old, size);
                let (came, rounds) = looks(&new, &here).await;
                assert!(*here.file.lock().unwrap() == new);
                assert!(
                    came <= 4 && rounds <= 3,
                    "{came} groups in {rounds} looks at {at}"
                );
            }
        }
    }

    #[tokio::test]
    async fn only_what_changed_comes_and_the_rest_is_checked() {
        let new = noise(1000 * GROUP as usize + 123, 1);
        let mut old = new.clone();
        // 64 groups, across two parts of the tree.
        for byte in &mut old[480 * GROUP as usize..544 * GROUP as usize] {
            *byte ^= 0x55;
        }
        let here = base(old, new.len());
        let came = reuse(&new, &here).await;
        assert!(*here.file.lock().unwrap() == new);
        // The changed groups, and some to find them.
        assert!((64..=64 + 40).contains(&came), "{came} groups");
    }

    #[tokio::test]
    async fn the_same_file_needs_nothing() {
        let new = noise(300 * GROUP as usize, 2);
        let here = base(new.clone(), new.len());
        assert_eq!(reuse(&new, &here).await, 0);
    }

    #[tokio::test]
    async fn without_reuse_unknown_pairs_are_missing() {
        let new = noise(300 * GROUP as usize, 3);
        let here = base(new.clone(), new.len());
        let (root, size) = (blake3::hash(&new), new.len() as u64);
        let found = missing(&here, (root, size), (0, 300), &|_| {}, (false, false)).await;

        assert_eq!(found, (vec![(0, 300)], vec![]));
    }

    #[tokio::test]
    async fn an_unrelated_file_costs_little_more_than_the_whole() {
        let new = noise(1000 * GROUP as usize, 4);
        let here = base(noise(1000 * GROUP as usize, 5), new.len());
        let (came, looked) = looks(&new, &here).await;
        assert!(*here.file.lock().unwrap() == new);
        assert!(came <= 1000 + 40, "{came} groups");
        // One look finds that it differs, the next that it differs all over:
        // the copy here is read twice, and then the rest is asked for whole.
        assert!(looked <= 2, "{looked} looks");
        let read = here.read.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            read <= 2 * new.len() as u64 + 64 * GROUP,
            "{read} bytes read"
        );
    }

    #[tokio::test]
    async fn outboard_window_reads_ahead_in_128_kib_pages() {
        struct CountedOutboard {
            file: Vec<u8>,
            outboard: Vec<u8>,
            outboard_reads: std::sync::atomic::AtomicUsize,
        }

        impl PartReader for CountedOutboard {
            fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>> {
                let src = match from {
                    Stored::File => &self.file,
                    Stored::Outboard => {
                        self.outboard_reads
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        &self.outboard
                    }
                };
                let at = (at as usize).min(src.len());
                let bytes = Bytes::copy_from_slice(&src[at..src.len().min(at + len)]);
                Box::pin(async { Ok(bytes) })
            }
        }

        // 16 MiB file -> 1024 groups -> 1023 * 64 = ~64 KiB outboard, fitting in
        // a single 128 KiB read-ahead page instead of 16 x 4 KiB reads.
        let data = noise(1024 * GROUP as usize, 9);
        let (root, outboard) = tree(&data);
        assert_eq!(PAGE, 128 * 1024);
        let reader = CountedOutboard {
            file: data,
            outboard,
            outboard_reads: 0.into(),
        };
        let found = missing(
            &reader,
            (root, reader.file.len() as u64),
            (0, 1024),
            &|_| {},
            (false, false),
        )
        .await;
        assert_eq!(found, (vec![], vec![]));
        assert_eq!(
            reader
                .outboard_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }
}
