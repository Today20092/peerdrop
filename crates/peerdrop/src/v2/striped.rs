//! Multi-stream striped transfers (`x-striped` draft extension): sends one
//! large seekable file of known `size` across parallel `mode = 3` data streams
//! without reading or hashing the file before the first offer.
//!
//! Stripes are aligned to `STRIPE_UNIT` (1 MiB = 1,024 BLAKE3 chunks) so both
//! sender and receiver compute the exact standard whole-file BLAKE3 digest in
//! one pass by folding per-block chaining values.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use blake3::hazmat::{HasherExt, Mode, merge_subtrees_non_root, merge_subtrees_root};
use bytes::{Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use crate::connection::{Connection, SendStream};
use crate::control::{Cancel, Canceller, Error, Meter};
use crate::delivery::Intents;
use crate::parts::{PartReader, PartWriter, Stored};
use crate::receive::Destination;
use crate::send::{CHUNK, NotSent, Source};
use crate::wire::{
    FailReason, Item as WireItem, ItemResult, MAX_INTEGER, TRAILER, WireError, valid_digest,
    valid_id,
};

use super::fetch::Fetches;
use super::progress::{Board, Told};
use super::streams::Arrived;
use super::{AcceptItem, Close, DataHeader, Item, Mode as DataMode, Offer};

/// Alignment unit for stripes and BLAKE3 subtree chaining values: 1 MiB
/// (1,024 BLAKE3 1 KiB chunks).
pub const STRIPE_UNIT: u64 = 1_048_576;
/// Recommended minimum file size for a sender to stripe (4 MiB).
pub const STRIPE_THRESHOLD: u64 = 4 * STRIPE_UNIT;
/// Maximum recommended stripe size (16 MiB) before the `MAX_STRIPES` cap forces
/// larger stripes on multi-terabyte files.
pub const MAX_RECOMMENDED_STRIPE: u64 = 16 * STRIPE_UNIT;
/// Maximum number of stripes in one file partition.
pub const MAX_STRIPES: u64 = 65_536;
/// Maximum `[offset, body_len]` pairs in one `x-stripe_retry` message.
pub const MAX_RETRY_STRIPES: usize = 64;
/// Maximum total retried stripes a sender allows for one item before closing
/// with protocol error (code `1`).
pub const MAX_TOTAL_RETRIES: usize = 256;
/// Receiver retry cap for any single stripe before failing the item.
pub const MAX_STRIPE_RETRIES: u8 = 2;
/// Domain separator for per-stripe BLAKE3 trailers (§4.2).
pub const STRIPE_DOMAIN: &[u8] = b"peerdrop/stripe/v1\0";

/// One contiguous stripe span: `(offset, body_len)`.
pub type StripeSpan = (u64, u64);

/// Sent by the file sender once all stripes covering `[start_offset, size)`
/// have been dispatched and the whole-file BLAKE3 digest is computed (§4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StripeDone {
    pub transfer_id: String,
    pub item_id: String,
    pub start_offset: u64,
    pub stripes: u64,
    pub blake3: String,
}

impl StripeDone {
    #[must_use]
    pub fn new(
        transfer_id: impl Into<String>,
        item_id: impl Into<String>,
        start_offset: u64,
        stripes: u64,
        blake3: impl Into<String>,
    ) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            item_id: item_id.into(),
            start_offset,
            stripes,
            blake3: blake3.into(),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id)
            && valid_id(&self.item_id)
            && self.start_offset <= MAX_INTEGER
            && (1..=MAX_STRIPES).contains(&self.stripes)
            && valid_digest(&self.blake3)
    }
}

/// Sent by the file receiver to ask for failed or truncated stripes again (§4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StripeRetry {
    pub transfer_id: String,
    pub item_id: String,
    pub stripes: Vec<StripeSpan>,
}

impl StripeRetry {
    #[must_use]
    pub fn new(
        transfer_id: impl Into<String>,
        item_id: impl Into<String>,
        stripes: Vec<StripeSpan>,
    ) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            item_id: item_id.into(),
            stripes,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id)
            && valid_id(&self.item_id)
            && (1..=MAX_RETRY_STRIPES).contains(&self.stripes.len())
            && self.stripes.iter().all(|&(off, len)| {
                len >= 1 && off.checked_add(len).is_some_and(|end| end <= MAX_INTEGER)
            })
            && self
                .stripes
                .windows(2)
                .all(|pair| pair[0].0 + pair[0].1 <= pair[1].0)
    }
}

/// Initializes the domain-separated hasher for one stripe trailer (§4.2).
#[must_use]
pub fn stripe_hasher(offset: u64, body_len: u64) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.update(STRIPE_DOMAIN);
    hasher.update(&offset.to_be_bytes());
    hasher.update(&body_len.to_be_bytes());
    hasher
}

/// Number of `STRIPE_UNIT` (1 MiB) BLAKE3 blocks covering a file of `size` bytes.
#[must_use]
pub fn num_blocks(size: u64) -> usize {
    size.div_ceil(STRIPE_UNIT).max(1) as usize
}

/// Initializes a BLAKE3 subtree hasher for aligned 1 MiB block `block_idx`.
#[must_use]
pub fn block_hasher(block_idx: u64) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.set_input_offset(block_idx * STRIPE_UNIT);
    hasher
}

/// Finalizes a 1 MiB block hasher, keeping the `ROOT` flag only when the whole
/// file fits inside one block (so BLAKE3's single-chunk root rule holds).
#[must_use]
pub fn finish_block(hasher: &blake3::Hasher, total_blocks: usize) -> blake3::Hash {
    if total_blocks == 1 {
        hasher.finalize()
    } else {
        hasher.finalize_non_root().into()
    }
}

fn merge_cvs(left: &blake3::Hash, right: &blake3::Hash, root: bool) -> blake3::Hash {
    if root {
        merge_subtrees_root(left.as_bytes(), right.as_bytes(), Mode::Hash)
    } else {
        merge_subtrees_non_root(left.as_bytes(), right.as_bytes(), Mode::Hash).into()
    }
}

/// Folds the `ceil(size / 1 MiB)` block chaining values using BLAKE3's
/// left-heavy binary parent merge to recover the exact standard whole-file
/// BLAKE3 digest with zero second disk read (§3.2).
#[must_use]
pub fn fold_block_cvs(cvs: &[blake3::Hash]) -> blake3::Hash {
    fn fold(slice: &[blake3::Hash], root: bool) -> blake3::Hash {
        if slice.len() == 1 {
            return slice[0];
        }
        let left = slice.len().next_power_of_two() / 2;
        let l = fold(&slice[..left], false);
        let r = fold(&slice[left..], false);
        merge_cvs(&l, &r, root)
    }
    if cvs.is_empty() {
        return blake3::hash(&[]);
    }
    fold(cvs, true)
}

/// Partitions `[start_offset, size)` into `1..=MAX_STRIPES` contiguous,
/// non-overlapping stripes aligned to `STRIPE_UNIT` (§3.1).
///
/// # Panics
/// Panics if `start_offset >= size`.
#[must_use]
pub fn partition(start_offset: u64, size: u64, max_concurrent_streams: u64) -> Vec<StripeSpan> {
    assert!(
        start_offset < size,
        "stripe partition requires start_offset < size"
    );
    let remaining = size - start_offset;
    let streams = max_concurrent_streams.max(1);
    let target = remaining.div_ceil(4 * streams);
    let mut stripe_size = target
        .clamp(STRIPE_UNIT, MAX_RECOMMENDED_STRIPE)
        .next_multiple_of(STRIPE_UNIT);
    // Keep total stripes within MAX_STRIPES (65,536) even past 1 TiB.
    let aligned_start = if start_offset.is_multiple_of(STRIPE_UNIT) {
        start_offset
    } else {
        size.min(start_offset.next_multiple_of(STRIPE_UNIT))
    };
    let max_after_first = if aligned_start > start_offset && aligned_start < size {
        MAX_STRIPES - 1
    } else {
        MAX_STRIPES
    };
    let tail = size - aligned_start;
    if tail > 0 {
        let min_for_cap = tail.div_ceil(max_after_first).next_multiple_of(STRIPE_UNIT);
        if min_for_cap > stripe_size {
            stripe_size = min_for_cap;
        }
    }

    let mut out = Vec::new();
    let mut pos = start_offset;
    if !pos.is_multiple_of(STRIPE_UNIT) {
        let first_end = size.min(pos.next_multiple_of(STRIPE_UNIT));
        out.push((pos, first_end - pos));
        pos = first_end;
    }
    while pos < size {
        let len = stripe_size.min(size - pos);
        out.push((pos, len));
        pos += len;
    }
    out
}

/// Shared incremental hasher for one stripe `[offset, offset + body_len)`
/// within a file of `file_size` bytes. Feeds the domain-separated stripe
/// trailer hasher and computes aligned 1 MiB block CVs in a single pass.
pub(crate) struct BlockCvTracker {
    file_size: u64,
    total_blocks: usize,
    pos: u64,
    end: u64,
    stripe_hasher: blake3::Hasher,
    /// When `offset` is unaligned, bytes up to `min(file_size, next_multiple_of(STRIPE_UNIT))`
    /// feed this optional pre-seeded hasher (sender on unaligned resume).
    partial_end: u64,
    partial_block: Option<blake3::Hasher>,
    current_block: Option<(u64, blake3::Hasher)>,
    completed_cvs: Vec<(usize, blake3::Hash)>,
}

impl BlockCvTracker {
    pub(crate) fn new(
        file_size: u64,
        offset: u64,
        body_len: u64,
        partial_block: Option<blake3::Hasher>,
    ) -> Self {
        let partial_end = if offset.is_multiple_of(STRIPE_UNIT) {
            offset
        } else {
            file_size.min(offset.next_multiple_of(STRIPE_UNIT))
        };
        Self {
            file_size,
            total_blocks: num_blocks(file_size),
            pos: offset,
            end: offset + body_len,
            stripe_hasher: stripe_hasher(offset, body_len),
            partial_end,
            partial_block,
            current_block: None,
            completed_cvs: Vec::new(),
        }
    }

    /// Feeds the next contiguous slice of this stripe.
    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.stripe_hasher.update(bytes);
        if self.pos < self.partial_end {
            let take = ((self.partial_end - self.pos) as usize).min(bytes.len());
            let (head, tail) = bytes.split_at(take);
            if let Some(hasher) = self.partial_block.as_mut() {
                hasher.update(head);
            }
            self.pos += take as u64;
            if self.pos == self.partial_end
                && let Some(hasher) = self.partial_block.take()
            {
                let block_idx = ((self.partial_end - 1) / STRIPE_UNIT) as usize;
                self.completed_cvs
                    .push((block_idx, finish_block(&hasher, self.total_blocks)));
            }
            bytes = tail;
        }
        while !bytes.is_empty() {
            let block_idx = self.pos / STRIPE_UNIT;
            let block_end = self.file_size.min((block_idx + 1) * STRIPE_UNIT);
            let take = ((block_end - self.pos) as usize).min(bytes.len());
            let (piece, tail) = bytes.split_at(take);
            let (_, hasher) = self
                .current_block
                .get_or_insert_with(|| (block_idx, block_hasher(block_idx)));
            hasher.update(piece);
            self.pos += take as u64;
            if self.pos == block_end
                && let Some((idx, hasher)) = self.current_block.take()
            {
                self.completed_cvs
                    .push((idx as usize, finish_block(&hasher, self.total_blocks)));
            }
            bytes = tail;
        }
    }

    /// Returns `(stripe_blake3, completed_block_cvs)`.
    pub(crate) fn finish(self) -> (blake3::Hash, Vec<(usize, blake3::Hash)>) {
        debug_assert_eq!(self.pos, self.end);
        debug_assert!(self.partial_block.is_none());
        debug_assert!(self.current_block.is_none());
        (self.stripe_hasher.finalize(), self.completed_cvs)
    }
}

/// Checks whether `span` is aligned to `STRIPE_UNIT` (except at `start_offset`
/// and `file_size`) and lies within `[start_offset, file_size)`.
fn valid_aligned_span(offset: u64, body_len: u64, start_offset: u64, file_size: u64) -> bool {
    if body_len == 0 {
        return false;
    }
    let Some(end) = offset.checked_add(body_len) else {
        return false;
    };
    if offset < start_offset || end > file_size {
        return false;
    }
    let start_ok = offset == start_offset || offset.is_multiple_of(STRIPE_UNIT);
    let end_ok = end == file_size || end.is_multiple_of(STRIPE_UNIT);
    start_ok && end_ok
}

/// Tracks non-overlapping verified byte intervals `[start, end)` sorted by start.
#[derive(Debug, Default)]
pub(crate) struct Intervals {
    map: BTreeMap<u64, u64>,
}

impl Intervals {
    /// Whether `[start, end)` overlaps any tracked interval.
    fn overlaps(&self, start: u64, end: u64) -> bool {
        if let Some((_, &prev_end)) = self.map.range(..start).next_back()
            && prev_end > start
        {
            return true;
        }
        if let Some((&next_start, _)) = self.map.range(start..).next()
            && next_start < end
        {
            return true;
        }
        false
    }

    fn insert_disjoint(&mut self, start: u64, end: u64) {
        let prev = self.map.insert(start, end);
        debug_assert!(prev.is_none());
    }

    fn remove(&mut self, start: u64) {
        self.map.remove(&start);
    }

    /// Inserts `[start, end)` and merges with touching or overlapping neighbours.
    fn insert_merge(&mut self, mut start: u64, mut end: u64) {
        let before = self.map.range(..start).next_back().map(|(&a, &b)| (a, b));
        if let Some((a, b)) = before.filter(|&(_, b)| b >= start) {
            self.map.remove(&a);
            start = a;
            end = end.max(b);
        }
        while let Some((&a, &b)) = self.map.range(start..=end).next() {
            self.map.remove(&a);
            end = end.max(b);
        }
        self.map.insert(start, end);
    }

    /// Returns the end of the contiguous verified interval covering `from`
    /// (or `from` itself if nothing starts at or before `from`).
    fn contiguous_end_from(&self, from: u64) -> u64 {
        self.map
            .range(..=from)
            .next_back()
            .filter(|&(_, &end)| end >= from)
            .map_or(from, |(_, &end)| end)
    }

    fn covers(&self, start: u64, end: u64) -> bool {
        self.contiguous_end_from(start) >= end
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Sender-side eligibility check (§2): file, known size >= 4 MiB, seekable,
/// whole or prefix resume (never ranged or proof-only).
pub(crate) fn can_stripe_send(item: &Item, want: &AcceptItem) -> bool {
    let Some(size) = item.size else {
        return false;
    };
    let offset = want.offset.unwrap_or(0);
    item.kind == super::ItemKind::File
        && size >= STRIPE_THRESHOLD
        && item.seekable != Some(false)
        && want.ranges.is_none()
        && offset < size
}

/// Open seekable file backing all stripes of one item on the sender.
#[derive(Clone)]
pub(crate) enum StripeSource {
    #[cfg(not(target_family = "wasm"))]
    File {
        file: Arc<std::fs::File>,
        size: u64,
        modified: Option<std::time::SystemTime>,
    },
    Parts(Arc<dyn PartReader>),
}

impl StripeSource {
    #[cfg(not(target_family = "wasm"))]
    fn check_unchanged(&self) -> Result<(), NotSent> {
        let Self::File {
            file,
            size,
            modified,
        } = self
        else {
            return Ok(());
        };
        let meta = file.metadata().map_err(|_| NotSent)?;
        if meta.len() != *size {
            return Err(NotSent);
        }
        if let Some(expected) = modified
            && meta.modified().ok().as_ref() != Some(expected)
        {
            return Err(NotSent);
        }
        Ok(())
    }

    #[cfg(target_family = "wasm")]
    fn check_unchanged(&self) -> Result<(), NotSent> {
        Ok(())
    }

    async fn read_at(&self, at: u64, len: usize) -> Result<Bytes, NotSent> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::File { file, .. } => {
                let file = Arc::clone(file);
                tokio::task::spawn_blocking(move || crate::parts::read_at(&file, at, len))
                    .await
                    .map_err(|_| NotSent)?
                    .map_err(|_| NotSent)
            }
            Self::Parts(parts) => parts.read(Stored::File, at, len).await.map_err(|_| NotSent),
        }
    }
}

/// Outcome of preparing one striped item on the sender.
pub(crate) enum PrepOutcome {
    Ready(Box<PreparedStripe>),
    /// The source does not support random reads; fall back cleanly to Mode 0.
    Fallback(Item, AcceptItem, Option<Source>),
    /// The source failed to open, changed, or was skipped.
    Failed {
        item: Item,
        skipped: bool,
    },
    /// Stopped via whole/item pause or cancel.
    Stopped(String),
}

/// Opened source and initial state for a sender's striped item.
pub(crate) struct PreparedStripe {
    pub(crate) item_id: String,
    pub(crate) source: StripeSource,
    pub(crate) file_size: u64,
    pub(crate) start_offset: u64,
    pub(crate) block_cvs: Vec<Option<blake3::Hash>>,
    pub(crate) partial_block: Option<blake3::Hasher>,
    pub(crate) initial_stripes: Vec<StripeSpan>,
    pub(crate) total_stripes: u64,
}

/// Opens a sender's seekable source and (only when `want.offset > 0`) verifies
/// the prefix while collecting its block CVs. Fresh sends read zero file bytes.
pub(crate) async fn prep_striped(
    item: Item,
    want: AcceptItem,
    source: Option<Source>,
    max_concurrent_streams: u64,
    stop: Cancel,
    skip: Cancel,
    board: &Board,
) -> PrepOutcome {
    let Some(size) = item.size else {
        return PrepOutcome::Fallback(item, want, source);
    };
    let Some(src) = source.clone() else {
        return PrepOutcome::Failed {
            item,
            skipped: false,
        };
    };

    let stripe_source = open_stripe_source(&src, &item, size).await;
    let stripe_source = match stripe_source {
        Ok(Some(s)) => s,
        Ok(None) => return PrepOutcome::Fallback(item, want, source),
        Err(()) => {
            return PrepOutcome::Failed {
                item,
                skipped: false,
            };
        }
    };

    let mut block_cvs = vec![None; num_blocks(size)];
    let mut partial_block = None;
    let requested = want.offset.unwrap_or(0);
    let mut start_offset = 0;

    if requested > 0 {
        let prefix = want.prefix_blake3.as_deref();
        let checked = tokio::select! {
            biased;
            () = stop.halted(&item.id) => return PrepOutcome::Stopped(item.id),
            () = skip.halted(&item.id) => return PrepOutcome::Failed { item, skipped: true },
            res = verify_prefix(&stripe_source, &item.id, size, requested, prefix, board) => res,
        };
        match checked {
            Ok(Some((cvs, partial))) => {
                for (idx, cv) in cvs {
                    if let Some(slot) = block_cvs.get_mut(idx) {
                        *slot = Some(cv);
                    }
                }
                partial_block = partial;
                start_offset = requested;
            }
            Ok(None) => {
                start_offset = 0;
            }
            Err(NotSent) => {
                return PrepOutcome::Failed {
                    item,
                    skipped: false,
                };
            }
        }
    }

    let initial_stripes = partition(start_offset, size, max_concurrent_streams);
    let total_stripes = initial_stripes.len() as u64;
    PrepOutcome::Ready(Box::new(PreparedStripe {
        item_id: item.id,
        source: stripe_source,
        file_size: size,
        start_offset,
        block_cvs,
        partial_block,
        initial_stripes,
        total_stripes,
    }))
}

async fn open_stripe_source(
    src: &Source,
    item: &Item,
    size: u64,
) -> Result<Option<StripeSource>, ()> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(on_disk) = src.on_disk.clone() {
        let expected_ms = item.modified_ms;
        let opened = tokio::task::spawn_blocking(move || {
            let file = (on_disk.open)().map_err(|_| ())?;
            let meta = file.metadata().map_err(|_| ())?;
            if meta.len() != size {
                return Err(());
            }
            let modified = meta.modified().ok();
            if let Some(ms) = expected_ms {
                let actual_ms = modified
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| u64::try_from(d.as_millis()).ok());
                if actual_ms != Some(ms) {
                    return Err(());
                }
            }
            Ok(StripeSource::File {
                file: Arc::new(file),
                size,
                modified,
            })
        })
        .await
        .map_err(|_| ())??;
        return Ok(Some(opened));
    }
    let _ = (item, size);
    match src.parts().await {
        Ok(parts) => Ok(Some(StripeSource::Parts(parts))),
        Err(err) if err.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        Err(_) => Err(()),
    }
}

async fn verify_prefix(
    source: &StripeSource,
    item_id: &str,
    size: u64,
    offset: u64,
    expected_hex: Option<&str>,
    board: &Board,
) -> Result<Option<(Vec<(usize, blake3::Hash)>, Option<blake3::Hasher>)>, NotSent> {
    source.check_unchanged()?;
    let total_blocks = num_blocks(size);
    let mut seq = blake3::Hasher::new();
    let mut cvs = Vec::new();
    let mut cur: Option<(u64, blake3::Hasher)> = None;
    let mut pos = 0u64;
    while pos < offset {
        let want = ((offset - pos) as usize).min(CHUNK);
        let chunk = source.read_at(pos, want).await?;
        if chunk.len() != want {
            return Err(NotSent);
        }
        seq.update(&chunk);
        let mut slice = chunk.as_ref();
        while !slice.is_empty() {
            let block_idx = pos / STRIPE_UNIT;
            let block_end = size.min((block_idx + 1) * STRIPE_UNIT);
            let take = ((block_end - pos) as usize).min(slice.len());
            let (piece, rest) = slice.split_at(take);
            let (_, h) = cur.get_or_insert_with(|| (block_idx, block_hasher(block_idx)));
            h.update(piece);
            pos += take as u64;
            if pos == block_end
                && let Some((idx, h)) = cur.take()
            {
                cvs.push((idx as usize, finish_block(&h, total_blocks)));
            }
            slice = rest;
        }
        board.hashed(item_id, size, pos);
    }
    source.check_unchanged()?;
    if expected_hex != Some(seq.finalize().to_hex().as_str()) {
        return Ok(None);
    }
    let partial = cur.map(|(_, h)| h);
    Ok(Some((cvs, partial)))
}

/// A data stream that resets when dropped before completion.
struct Unfinished(Option<SendStream>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(mut stream) = self.0.take() {
            let _ = stream.reset(Close::Done.into());
        }
    }
}

/// Reads and hashes the next chunk of a stripe so disk I/O + BLAKE3 overlap
/// with QUIC stream transmission.
async fn read_and_track(
    source: StripeSource,
    tracker: BlockCvTracker,
    pos: u64,
    len: usize,
) -> Result<(Bytes, BlockCvTracker), NotSent> {
    #[cfg(not(target_family = "wasm"))]
    if let StripeSource::File { file, .. } = &source {
        let file = Arc::clone(file);
        return tokio::task::spawn_blocking(move || {
            let mut tracker = tracker;
            let bytes = crate::parts::read_at(&file, pos, len).map_err(|_| NotSent)?;
            if bytes.len() != len {
                return Err(NotSent);
            }
            tracker.update(&bytes);
            Ok((bytes, tracker))
        })
        .await
        .map_err(|_| NotSent)?;
    }
    let mut tracker = tracker;
    let bytes = source.read_at(pos, len).await?;
    if bytes.len() != len {
        return Err(NotSent);
    }
    tracker.update(&bytes);
    Ok((bytes, tracker))
}

/// Sends one `mode = 3` stripe stream (§4.1–§4.2).
///
/// On source modification or I/O failure, ends the stream with FIN (NOT reset,
/// per §4.2 and §7.6) so the receiver discovers the short stream immediately.
/// On whole/item stop, resets via `Unfinished`.
#[expect(clippy::too_many_arguments)]
pub(crate) async fn send_stripe(
    conn: &Connection,
    transfer_id: &str,
    item_id: &str,
    source: StripeSource,
    file_size: u64,
    (offset, body_len): StripeSpan,
    partial_block: Option<blake3::Hasher>,
    stop: Cancel,
    skip: Cancel,
    meter: &Meter,
) -> Result<Vec<(usize, blake3::Hash)>, NotSent> {
    let mut stream = Unfinished(None);
    let sending = async {
        let opened = conn.open_uni().await.map_err(|_| NotSent)?;
        let out = stream.0.insert(opened);
        let header = DataHeader {
            mode: DataMode::Striped,
            zstd: false,
            transfer_id: transfer_id.to_owned(),
            item_id: item_id.to_owned(),
            offset,
            body_len: Some(body_len),
        };
        out.write_all(&header.encode()).await.map_err(|_| NotSent)?;
        let body = async {
            source.check_unchanged()?;
            let mut tracker = BlockCvTracker::new(file_size, offset, body_len, partial_block);
            let mut pos = offset;
            let end = offset + body_len;
            let first_len = ((end - pos) as usize).min(CHUNK);
            let (mut cur_bytes, mut cur_tracker) =
                read_and_track(source.clone(), tracker, pos, first_len).await?;
            pos += first_len as u64;
            while pos < end {
                let next_len = ((end - pos) as usize).min(CHUNK);
                let write_fut = async { meter.write(out, cur_bytes).await.map_err(|_| NotSent) };
                let read_fut = read_and_track(source.clone(), cur_tracker, pos, next_len);
                let ((), (next_bytes, next_tracker)) = tokio::try_join!(write_fut, read_fut)?;
                pos += next_len as u64;
                cur_bytes = next_bytes;
                cur_tracker = next_tracker;
            }
            meter.write(out, cur_bytes).await.map_err(|_| NotSent)?;
            tracker = cur_tracker;
            source.check_unchanged()?;
            let (digest, cvs) = tracker.finish();
            out.write_chunk(Bytes::copy_from_slice(digest.as_bytes()))
                .await
                .map_err(|_| NotSent)?;
            Ok(cvs)
        };
        let result = tokio::select! {
            biased;
            () = skip.halted(item_id) => Err(NotSent),
            res = body => res,
        };
        // End with FIN even when the source changed or failed (§4.2, §7.6).
        out.finish().map_err(|_| NotSent)?;
        result
    };
    let sent = tokio::select! {
        biased;
        () = stop.halted(item_id) => return Err(NotSent),
        res = sending => res,
    };
    stream.0.take();
    sent
}

/// Sender-side per-item state for an active `mode = 3` file.
pub(crate) struct SendState {
    pub(crate) source: StripeSource,
    pub(crate) file_size: u64,
    pub(crate) start_offset: u64,
    pub(crate) partial_block: Option<blake3::Hasher>,
    pub(crate) block_cvs: Vec<Option<blake3::Hash>>,
    pub(crate) pending_initial: usize,
    pub(crate) total_stripes: u64,
    pub(crate) failed: bool,
    pub(crate) done_sent: bool,
    pub(crate) retried_total: usize,
}

impl SendState {
    pub(crate) fn from_prepared(prep: PreparedStripe) -> Self {
        Self {
            source: prep.source,
            file_size: prep.file_size,
            start_offset: prep.start_offset,
            partial_block: prep.partial_block,
            block_cvs: prep.block_cvs,
            pending_initial: prep.initial_stripes.len(),
            total_stripes: prep.total_stripes,
            failed: false,
            done_sent: false,
            retried_total: 0,
        }
    }

    pub(crate) fn partial_for(&self, offset: u64) -> Option<blake3::Hasher> {
        if offset == self.start_offset {
            self.partial_block.clone()
        } else {
            None
        }
    }

    /// Records the result of one stripe. Returns `Some(StripeDone)` once all
    /// initial stripes finished cleanly and every block CV is ready.
    pub(crate) fn finish_stripe(
        &mut self,
        transfer_id: &str,
        item_id: &str,
        is_retry: bool,
        result: Option<Vec<(usize, blake3::Hash)>>,
    ) -> Option<StripeDone> {
        match result {
            Some(cvs) => {
                for (idx, cv) in cvs {
                    if let Some(slot) = self.block_cvs.get_mut(idx) {
                        *slot = Some(cv);
                    }
                }
            }
            None => {
                self.failed = true;
            }
        }
        if !is_retry {
            self.pending_initial = self.pending_initial.saturating_sub(1);
        }
        if self.pending_initial == 0 && !self.failed && !self.done_sent {
            let cvs: Option<Vec<blake3::Hash>> = self.block_cvs.iter().copied().collect();
            let cvs = cvs?;
            self.done_sent = true;
            let root = fold_block_cvs(&cvs);
            return Some(StripeDone::new(
                transfer_id,
                item_id,
                self.start_offset,
                self.total_stripes,
                root.to_hex().to_string(),
            ));
        }
        None
    }

    /// Validates an incoming `x-stripe_retry` batch and updates the per-item
    /// retry counter (§4.3).
    pub(crate) fn accept_retry(&mut self, retry: &StripeRetry) -> Result<(), Error> {
        let next_total = self.retried_total.saturating_add(retry.stripes.len());
        if next_total > MAX_TOTAL_RETRIES {
            return Err(WireError::Malformed.into());
        }
        for &(off, len) in &retry.stripes {
            if !valid_aligned_span(off, len, self.start_offset, self.file_size) {
                return Err(WireError::Malformed.into());
            }
        }
        self.retried_total = next_total;
        Ok(())
    }
}

// --- Receiver side -----------------------------------------------------------

/// Why receiving one stripe stream failed.
pub(crate) enum StripeError {
    Stopped,
    Truncated,
    Trailing,
    HashMismatch,
    Storage(FailReason),
}

/// Work descriptor returned when a `mode = 3` stream is accepted.
pub(crate) struct RecvJob {
    pub(crate) item_id: String,
    pub(crate) span: StripeSpan,
    pub(crate) file_size: u64,
    pub(crate) file: Arc<dyn PartWriter>,
    pub(crate) arrived: Arrived,
    pub(crate) stop_item: Cancel,
    pub(crate) stop_all: Cancel,
    pub(crate) progress: Arc<AtomicU64>,
    pub(crate) start_offset: u64,
}

/// Output of one finished stripe receive worker.
pub(crate) struct RecvDone {
    pub(crate) item_id: String,
    pub(crate) span: StripeSpan,
    pub(crate) max_written: u64,
    pub(crate) result: Result<Vec<(usize, blake3::Hash)>, StripeError>,
}

/// Work descriptor to verify whole-file BLAKE3 and commit a completed item.
pub(crate) struct CommitJob<'a> {
    pub(crate) item: &'a WireItem,
    pub(crate) file: Arc<dyn PartWriter>,
    pub(crate) file_size: u64,
    pub(crate) start_offset: u64,
    pub(crate) block_cvs: BTreeMap<usize, blake3::Hash>,
    pub(crate) done_blake3: String,
}

/// Outcome of a finished commit worker.
pub(crate) struct CommitDone {
    pub(crate) id: String,
    pub(crate) result: ItemResult,
    pub(crate) digest: Option<blake3::Hash>,
}

/// Outcome of handing a finished stripe back to [`StripedItems`].
pub(crate) enum RecvNext<'a> {
    Continue,
    Commit(CommitJob<'a>),
    Stopped(String),
    Settled { id: String, result: ItemResult },
}

/// Outcome of halting an item by name on the receiver.
pub(crate) enum HaltOutcome {
    /// Not tracked by `StripedItems`.
    NotHere,
    /// Active stripes still running; will settle once they drain.
    Draining,
    /// Idle now and ready to be settled by `receive.rs`.
    SettledNow,
}

struct RecvItem<'a> {
    item: &'a WireItem,
    to: &'a dyn Destination,
    file_size: u64,
    accepted_offset: u64,
    start_offset: u64,
    restarted: bool,
    resumed_emitted: bool,
    file: Option<Arc<dyn PartWriter>>,
    active: Intervals,
    verified: Intervals,
    block_cvs: BTreeMap<usize, blake3::Hash>,
    done: Option<StripeDone>,
    retries: HashMap<StripeSpan, u8>,
    total_retries: usize,
    stripes_seen: u64,
    pending_retries: BTreeSet<StripeSpan>,
    progress: Arc<AtomicU64>,
    max_written: u64,
    committing: bool,
    halted: bool,
    failed: Option<FailReason>,
    stop: Canceller,
}

impl<'a> RecvItem<'a> {
    fn new(item: &'a WireItem, to: &'a dyn Destination, accepted_offset: u64) -> Self {
        let file_size = item.size.unwrap_or(0);
        Self {
            item,
            to,
            file_size,
            accepted_offset,
            start_offset: accepted_offset,
            restarted: false,
            resumed_emitted: false,
            file: None,
            active: Intervals::default(),
            verified: Intervals::default(),
            block_cvs: BTreeMap::new(),
            done: None,
            retries: HashMap::new(),
            total_retries: 0,
            stripes_seen: 0,
            pending_retries: BTreeSet::new(),
            progress: Arc::new(AtomicU64::new(0)),
            max_written: 0,
            committing: false,
            halted: false,
            failed: None,
            stop: Canceller::default(),
        }
    }

    fn record_retry(&mut self, span: StripeSpan) -> bool {
        let next_total = self.total_retries.saturating_add(1);
        let tries = self.retries.entry(span).or_default();
        let next_span = tries.saturating_add(1);
        if next_total > MAX_TOTAL_RETRIES || next_span > MAX_STRIPE_RETRIES {
            return false;
        }
        self.total_retries = next_total;
        *tries = next_span;
        self.pending_retries.insert(span);
        true
    }

    fn reserve_stripe_slot(&mut self) -> bool {
        if self.stripes_seen >= MAX_STRIPES {
            return false;
        }
        self.stripes_seen += 1;
        true
    }

    fn ready_to_commit(&self) -> bool {
        !self.committing
            && !self.halted
            && self.failed.is_none()
            && self.done.is_some()
            && self.active.is_empty()
            && self.file.is_some()
            && self.verified.covers(self.start_offset, self.file_size)
    }

    fn take_commit(&mut self) -> Option<CommitJob<'a>> {
        if !self.ready_to_commit() {
            return None;
        }
        let file = self.file.take()?;
        let done = self.done.as_ref()?;
        self.committing = true;
        Some(CommitJob {
            item: self.item,
            file,
            file_size: self.file_size,
            start_offset: self.start_offset,
            block_cvs: std::mem::take(&mut self.block_cvs),
            done_blake3: done.blake3.clone(),
        })
    }

    /// Computes the contiguous verified prefix `[0, P)` on disk, keeping an
    /// already-verified accepted prefix when the sender did not restart from 0.
    fn verified_prefix(&self) -> u64 {
        let base = if self.restarted { 0 } else { self.start_offset };
        self.verified.contiguous_end_from(base)
    }
}

/// Manages all `mode = 3` items on the receiver side of one transfer.
pub(crate) struct StripedItems<'a> {
    transfer_id: String,
    /// Eligible offered items (`item_id -> accepted_offset`).
    eligible: HashMap<String, u64>,
    /// Items already claimed by Mode 0 or Mode 2 (cannot mix with Mode 3).
    other_mode: HashSet<String>,
    /// Items that already received an `x-stripe_done` message (duplicates are malformed).
    done_seen: HashSet<String>,
    /// Active striped items.
    items: HashMap<String, RecvItem<'a>>,
    /// Failed/halted items awaiting active stripes to drain before final cleanup.
    draining_settled: Vec<RecvItem<'a>>,
}

impl<'a> StripedItems<'a> {
    pub(crate) fn new(transfer_id: &str, offer: &Offer) -> Self {
        let mut eligible = HashMap::new();
        for item in &offer.items {
            if item.seekable() && item.size.is_some_and(|s| s >= 1) {
                eligible.insert(item.id.clone(), 0);
            }
        }
        Self {
            transfer_id: transfer_id.to_owned(),
            eligible,
            other_mode: HashSet::new(),
            done_seen: HashSet::new(),
            items: HashMap::new(),
            draining_settled: Vec::new(),
        }
    }

    /// Records the accepted prefix offset for an eligible non-ranged, non-proof item.
    pub(crate) fn note_plan(&mut self, id: &str, offset: u64, is_prove: bool) {
        if is_prove {
            self.eligible.remove(id);
            return;
        }
        if let Some(slot) = self.eligible.get_mut(id) {
            *slot = offset;
        }
    }

    /// Marks an item as started in Mode 0 or Mode 2 so Mode 3 cannot mix with it.
    pub(crate) fn mark_other_mode(&mut self, id: &str) {
        self.other_mode.insert(id.to_owned());
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn busy(&self) -> bool {
        self.items.values().any(|s| s.committing)
    }

    /// Validates an incoming `mode = 3` stream header and returns a [`RecvJob`]
    /// if valid and disjoint, or refuses the stream with code `0` without
    /// touching any partial file (§5.1).
    pub(super) async fn arrived(
        &mut self,
        arrived: Arrived,
        take_waiting: impl FnOnce(&str) -> Option<(&'a WireItem, &'a dyn Destination, u64)>,
        fetches: &Fetches<'a>,
        told: &mut Told,
        stop_all: Cancel,
        meter: &Meter,
    ) -> Result<RecvJob, Option<(String, FailReason)>> {
        let id = arrived.header.item_id.clone();
        let offset = arrived.header.offset;
        let Some(body_len) = arrived.header.body_len else {
            arrived.refuse();
            return Err(None);
        };
        let Some(end) = offset.checked_add(body_len) else {
            arrived.refuse();
            return Err(None);
        };
        if self.other_mode.contains(&id)
            || fetches.contains(&id)
            || !self.eligible.contains_key(&id)
        {
            arrived.refuse();
            return Err(None);
        }

        // Activate from `waiting` on first stripe if `x-stripe_done` didn't arrive first.
        if !self.items.contains_key(&id) {
            let Some((item, to, accepted_offset)) = take_waiting(&id) else {
                arrived.refuse();
                return Err(None);
            };
            told.forget(&id);
            self.items
                .insert(id.clone(), RecvItem::new(item, to, accepted_offset));
        }

        let state = self.items.get_mut(&id).expect("inserted or present above");
        if state.halted || state.failed.is_some() || state.committing {
            arrived.refuse();
            return Err(None);
        }
        if end > state.file_size {
            arrived.refuse();
            return Err(None);
        }

        // Check alignment and sender restart semantics (§5.1).
        let restart_now = if offset == 0 && state.accepted_offset > 0 && !state.restarted {
            if state.done.as_ref().is_some_and(|d| d.start_offset != 0) {
                arrived.refuse();
                return Err(None);
            }
            if !state.verified.is_empty() || !state.active.is_empty() {
                arrived.refuse();
                return Err(None);
            }
            true
        } else {
            false
        };
        let effective_start = if restart_now { 0 } else { state.start_offset };
        if !valid_aligned_span(offset, body_len, effective_start, state.file_size) {
            arrived.refuse();
            return Err(None);
        }
        if state.active.overlaps(offset, end) || state.verified.overlaps(offset, end) {
            arrived.refuse();
            return Err(None);
        }
        if !state.reserve_stripe_slot() {
            arrived.refuse();
            state.failed = Some(FailReason::NotReceived);
            state.pending_retries.clear();
            state.stop.cancel();
            if state.active.is_empty()
                && let Some(removed) = self.items.remove(&id)
            {
                cleanup_partial(removed, false).await;
                return Err(Some((id, FailReason::NotReceived)));
            }
            return Err(None);
        }

        if restart_now {
            state.start_offset = 0;
            state.restarted = true;
            state.file = None;
        }
        if state.file.is_none() {
            let keep = state.accepted_offset > 0 && !state.restarted;
            let opened = state.to.parts(state.item, keep).await;
            let Some(opened) = opened else {
                arrived.refuse();
                state.failed = Some(FailReason::NotSaved);
                let _ = self.items.remove(&id);
                return Err(Some((id, FailReason::NotSaved)));
            };
            if keep && opened.len < state.accepted_offset {
                // Local partial shrank since `accept`; cannot safely commit.
                opened.file.discard().await;
                arrived.refuse();
                state.failed = Some(FailReason::NotSaved);
                let _ = self.items.remove(&id);
                return Err(Some((id, FailReason::NotSaved)));
            }
            state.file = Some(opened.file);
        }
        if !state.resumed_emitted && state.start_offset > 0 && !state.restarted {
            state.resumed_emitted = true;
            meter.resumed(state.start_offset);
        }
        state.active.insert_disjoint(offset, end);
        let file = Arc::clone(state.file.as_ref().expect("opened above"));
        Ok(RecvJob {
            item_id: id,
            span: (offset, body_len),
            file_size: state.file_size,
            file,
            arrived,
            stop_item: state.stop.token(),
            stop_all,
            progress: Arc::clone(&state.progress),
            start_offset: state.start_offset,
        })
    }

    /// Validates an incoming `x-stripe_done` control message (§4.3).
    pub(super) fn on_done(
        &mut self,
        done: StripeDone,
        take_waiting: impl FnOnce(&str) -> Option<(&'a WireItem, &'a dyn Destination, u64)>,
        fetches: &Fetches<'a>,
        told: &mut Told,
    ) -> Result<Option<CommitJob<'a>>, Error> {
        if done.transfer_id != self.transfer_id {
            return Err(WireError::Malformed.into());
        }
        if self.done_seen.contains(&done.item_id) {
            return Err(WireError::Malformed.into());
        }
        let Some(&accepted_offset) = self.eligible.get(&done.item_id) else {
            return Err(WireError::Malformed.into());
        };
        if self.other_mode.contains(&done.item_id) || fetches.contains(&done.item_id) {
            return Err(WireError::Malformed.into());
        }
        if done.start_offset != 0 && done.start_offset != accepted_offset {
            return Err(WireError::Malformed.into());
        }
        self.done_seen.insert(done.item_id.clone());

        if !self.items.contains_key(&done.item_id) {
            let Some((item, to, _)) = take_waiting(&done.item_id) else {
                // Already halted or failed before `x-stripe_done` crossed on wire.
                return Ok(None);
            };
            told.forget(&done.item_id);
            let mut state = RecvItem::new(item, to, accepted_offset);
            if done.start_offset == 0 && accepted_offset > 0 {
                state.start_offset = 0;
                state.restarted = true;
            }
            state.done = Some(done);
            self.items.insert(item.id.clone(), state);
            return Ok(None);
        }

        let state = self
            .items
            .get_mut(&done.item_id)
            .expect("present or inserted above");
        if state.restarted && done.start_offset != 0 {
            return Err(WireError::Malformed.into());
        }
        if done.start_offset == 0 && state.accepted_offset > 0 && !state.restarted {
            if !state.verified.is_empty() || !state.active.is_empty() {
                return Err(WireError::Malformed.into());
            }
            state.start_offset = 0;
            state.restarted = true;
            state.file = None;
        }
        state.done = Some(done);
        Ok(state.take_commit())
    }

    /// Processes a completed stripe worker result.
    pub(crate) async fn on_stripe_done(
        &mut self,
        done: RecvDone,
        discard_halted: impl FnOnce(&str) -> bool,
    ) -> RecvNext<'a> {
        let Some(state) = self.items.get_mut(&done.item_id) else {
            return RecvNext::Continue;
        };
        let (offset, body_len) = done.span;
        let end = offset + body_len;
        state.active.remove(offset);
        state.max_written = state.max_written.max(done.max_written);

        if state.halted || state.failed.is_some() {
            if state.active.is_empty()
                && let Some(removed) = self.items.remove(&done.item_id)
            {
                let discard_all = match removed.failed {
                    Some(
                        FailReason::HashMismatch | FailReason::StorageFull | FailReason::NotSaved,
                    ) => true,
                    Some(_) => false,
                    None => discard_halted(&done.item_id),
                };
                let reason = removed.failed;
                let id = done.item_id;
                cleanup_partial(removed, discard_all).await;
                if let Some(reason) = reason {
                    let result = ItemResult::failed(&id, reason);
                    return RecvNext::Settled { id, result };
                }
                return RecvNext::Stopped(id);
            }
            return RecvNext::Continue;
        }

        match done.result {
            Ok(cvs) => {
                state.verified.insert_merge(offset, end);
                for (idx, cv) in cvs {
                    state.block_cvs.insert(idx, cv);
                }
                if let Some(commit) = state.take_commit() {
                    return RecvNext::Commit(commit);
                }
                RecvNext::Continue
            }
            Err(StripeError::Stopped) => RecvNext::Continue,
            Err(StripeError::Storage(reason)) => {
                state.failed = Some(reason);
                state.pending_retries.clear();
                state.stop.cancel();
                if state.active.is_empty()
                    && let Some(removed) = self.items.remove(&done.item_id)
                {
                    cleanup_partial(removed, true).await;
                    return RecvNext::Settled {
                        id: done.item_id.clone(),
                        result: ItemResult::failed(&done.item_id, reason),
                    };
                }
                RecvNext::Continue
            }
            Err(
                err @ (StripeError::HashMismatch | StripeError::Truncated | StripeError::Trailing),
            ) => {
                if state.record_retry(done.span) {
                    return RecvNext::Continue;
                }
                let reason = match err {
                    StripeError::HashMismatch => FailReason::HashMismatch,
                    _ => FailReason::NotReceived,
                };
                state.failed = Some(reason);
                state.pending_retries.clear();
                state.stop.cancel();
                if state.active.is_empty()
                    && let Some(removed) = self.items.remove(&done.item_id)
                {
                    cleanup_partial(removed, reason == FailReason::HashMismatch).await;
                    return RecvNext::Settled {
                        id: done.item_id.clone(),
                        result: ItemResult::failed(&done.item_id, reason),
                    };
                }
                RecvNext::Continue
            }
        }
    }

    /// Removes the item entry once its commit worker finished.
    pub(crate) fn on_commit_done(&mut self, id: &str) {
        self.items.remove(id);
    }

    /// Drains pending `x-stripe_retry` messages (up to 64 sorted, non-overlapping
    /// spans per message).
    pub(crate) fn take_retries(&mut self) -> Vec<StripeRetry> {
        let mut out = Vec::new();
        for (id, state) in &mut self.items {
            if state.halted || state.failed.is_some() || state.pending_retries.is_empty() {
                continue;
            }
            let mut batch = Vec::new();
            while batch.len() < MAX_RETRY_STRIPES {
                let Some(&span) = state.pending_retries.iter().next() else {
                    break;
                };
                if let Some(&(prev_off, prev_len)) = batch.last()
                    && prev_off + prev_len > span.0
                {
                    break;
                }
                state.pending_retries.remove(&span);
                batch.push(span);
            }
            if !batch.is_empty() {
                out.push(StripeRetry::new(&self.transfer_id, id, batch));
            }
        }
        out
    }

    /// Halts one item by name (pause or cancel).
    pub(crate) async fn halt(&mut self, id: &str, discard: bool) -> HaltOutcome {
        let Some(state) = self.items.get_mut(id) else {
            return HaltOutcome::NotHere;
        };
        state.halted = true;
        state.pending_retries.clear();
        state.stop.cancel();
        if state.committing {
            return HaltOutcome::Draining;
        }
        if state.active.is_empty() {
            if let Some(removed) = self.items.remove(id) {
                cleanup_partial(removed, discard).await;
            }
            HaltOutcome::SettledNow
        } else {
            HaltOutcome::Draining
        }
    }

    /// Cleans up partial files for all halted/unfinished items once streams stopped.
    pub(crate) async fn cleanup(&mut self, discard_all: bool) {
        let drained = std::mem::take(&mut self.draining_settled);
        for item in drained {
            cleanup_partial(item, discard_all).await;
        }
        let leftover: Vec<RecvItem<'a>> = self.items.drain().map(|(_, v)| v).collect();
        for item in leftover {
            let wipe = discard_all || item.failed == Some(FailReason::HashMismatch);
            cleanup_partial(item, wipe).await;
        }
    }
}

async fn cleanup_partial(mut state: RecvItem<'_>, discard_all: bool) {
    let prefix = state.verified_prefix();
    let file = state.file.take();
    if discard_all || prefix == 0 {
        if let Some(file) = file {
            file.discard().await;
        }
        return;
    }
    drop(file);
    if state.max_written > prefix
        && let Ok(writer) = state.to.open(state.item, prefix).await
    {
        writer.keep().await;
    }
}

/// Receives one `mode = 3` stripe stream into `file` at `offset`, pipelining
/// storage writes with network reads and verifying the 32-byte domain-separated
/// trailer and immediate EOF (§4.2, §5.2).
pub(crate) async fn receive_stripe(job: RecvJob, meter: &Meter, board: &Board) -> RecvDone {
    let RecvJob {
        item_id,
        span: (offset, body_len),
        file_size,
        file,
        mut arrived,
        stop_item,
        stop_all,
        progress,
        start_offset,
    } = job;
    let mut tracker = BlockCvTracker::new(file_size, offset, body_len, None);
    let mut buf = BytesMut::with_capacity(body_len.min(CHUNK as u64) as usize + TRAILER);
    buf.extend_from_slice(&arrived.first);
    let mut written = 0u64;
    let mut pending_write: Option<n0_future::boxed::BoxFuture<Result<(), FailReason>>> = None;

    let read = async {
        while written < body_len {
            let left = body_len - written;
            if buf.is_empty() {
                let want = (left.min(CHUNK as u64) as usize + TRAILER).min(CHUNK + TRAILER);
                buf.reserve(want);
                match arrived.stream.read_buf(&mut buf).await {
                    Ok(0) | Err(_) => return Err(StripeError::Truncated),
                    Ok(_) => {}
                }
            }
            let take = (left as usize).min(buf.len());
            let chunk = buf.split_to(take).freeze();
            if let Some(prev) = pending_write.take() {
                prev.await.map_err(StripeError::Storage)?;
            }
            tracker.update(&chunk);
            let at = offset + written;
            let len = chunk.len() as u64;
            let fut = file.write(at, chunk, Vec::new());
            pending_write = Some(fut);
            written += len;
            meter.add(len);
            let done = start_offset.saturating_add(progress.fetch_add(len, Relaxed) + len);
            board.moved(&item_id, done.min(file_size));
        }
        if let Some(prev) = pending_write.take() {
            prev.await.map_err(StripeError::Storage)?;
        }
        while buf.len() < TRAILER {
            buf.reserve(TRAILER - buf.len());
            match arrived.stream.read_buf(&mut buf).await {
                Ok(0) | Err(_) => return Err(StripeError::Truncated),
                Ok(_) => {}
            }
        }
        if buf.len() > TRAILER {
            return Err(StripeError::Trailing);
        }
        // Confirm immediate FIN with zero trailing bytes (§4.2).
        buf.reserve(1);
        match arrived.stream.read_buf(&mut buf).await {
            Ok(0) => {}
            Ok(_) => return Err(StripeError::Trailing),
            Err(_) => return Err(StripeError::Truncated),
        }
        let (digest, cvs) = tracker.finish();
        if digest.as_bytes()[..] != buf[..TRAILER] {
            return Err(StripeError::HashMismatch);
        }
        Ok(cvs)
    };

    let result = tokio::select! {
        biased;
        () = stop_all.halted_all() => Err(StripeError::Stopped),
        () = stop_item.halted(&item_id) => Err(StripeError::Stopped),
        res = read => res,
    };
    // Ensure any in-flight write finishes before returning so cleanup never races it.
    if let Some(prev) = pending_write.take() {
        let _ = prev.await;
    }
    if result.is_err() {
        let _ = arrived.stream.stop(Close::Done.into());
    }
    drop(arrived.stream);
    RecvDone {
        item_id,
        span: (offset, body_len),
        max_written: offset + written,
        result,
    }
}

/// Completes whole-file BLAKE3 verification and commits (or discards) the file.
/// Fresh transfers (`start_offset == 0`) do zero disk reads; prefix resumes read
/// only the prefix blocks up to `min(size, start_offset.next_multiple_of(1 MiB))`.
pub(crate) async fn commit_striped(job: CommitJob<'_>, intents: &Arc<Intents>) -> CommitDone {
    let CommitJob {
        item,
        file,
        file_size,
        start_offset,
        mut block_cvs,
        done_blake3,
    } = job;
    let id = item.id.clone();
    let failed = |reason| CommitDone {
        id: id.clone(),
        result: ItemResult::failed(&id, reason),
        digest: None,
    };

    if start_offset > 0 {
        let prefix_end = if start_offset.is_multiple_of(STRIPE_UNIT) {
            start_offset
        } else {
            file_size.min(start_offset.next_multiple_of(STRIPE_UNIT))
        };
        let total_blocks = num_blocks(file_size);
        let mut pos = 0u64;
        while pos < prefix_end {
            let block_idx = pos / STRIPE_UNIT;
            let block_end = prefix_end.min((block_idx + 1) * STRIPE_UNIT);
            let mut hasher = block_hasher(block_idx);
            while pos < block_end {
                let want = ((block_end - pos) as usize).min(CHUNK);
                let Ok(bytes) = file.read(Stored::File, pos, want).await else {
                    file.discard().await;
                    return failed(FailReason::NotSaved);
                };
                if bytes.len() != want {
                    file.discard().await;
                    return failed(FailReason::HashMismatch);
                }
                hasher.update(&bytes);
                pos += bytes.len() as u64;
            }
            block_cvs.insert(block_idx as usize, finish_block(&hasher, total_blocks));
        }
    }

    let total_blocks = num_blocks(file_size);
    let Some(cvs): Option<Vec<blake3::Hash>> = (0..total_blocks)
        .map(|idx| block_cvs.get(&idx).copied())
        .collect()
    else {
        file.discard().await;
        return failed(FailReason::HashMismatch);
    };
    let whole_digest = fold_block_cvs(&cvs);
    let whole_hex = whole_digest.to_hex();
    let matches_done = whole_hex.as_str() == done_blake3;
    let matches_offered = item
        .blake3
        .as_deref()
        .is_none_or(|b| b == whole_hex.as_str());
    if !matches_done || !matches_offered {
        file.discard().await;
        return failed(FailReason::HashMismatch);
    }

    let intent = intents.of(&id, whole_digest);
    let mut result = file.commit(intent).await;
    result.id.clone_from(&id);
    let digest = result.arrived().then_some(whole_digest);
    CommitDone { id, result, digest }
}

/// Ensures crossing `x-stripe_done` doesn't cause false protocol errors during
/// receiver `tell`, while still validating nothing broke.
pub(crate) fn is_crossing_done(msg: &super::Message, transfer_id: &str) -> bool {
    matches!(msg, super::Message::StripeDone(d) if d.transfer_id == transfer_id)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn test_bytes(len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        blake3::Hasher::new().finalize_xof().fill(&mut out);
        out
    }

    #[test]
    fn fold_block_cvs_matches_blake3_across_boundaries() {
        let sizes = [
            1usize,
            63,
            64,
            65,
            1023,
            1024,
            1025,
            16_384,
            STRIPE_UNIT as usize - 1,
            STRIPE_UNIT as usize,
            STRIPE_UNIT as usize + 1,
            STRIPE_UNIT as usize + 1024,
            STRIPE_UNIT as usize + 1025,
            2 * STRIPE_UNIT as usize,
            2 * STRIPE_UNIT as usize + 1,
            3 * STRIPE_UNIT as usize,
            3 * STRIPE_UNIT as usize + 500,
            4 * STRIPE_UNIT as usize,
            5 * STRIPE_UNIT as usize + 7,
        ];
        for size in sizes {
            let data = test_bytes(size);
            let expected = blake3::hash(&data);
            let total = num_blocks(size as u64);
            let cvs: Vec<_> = data
                .chunks(STRIPE_UNIT as usize)
                .enumerate()
                .map(|(idx, chunk)| {
                    let mut h = block_hasher(idx as u64);
                    h.update(chunk);
                    finish_block(&h, total)
                })
                .collect();
            assert_eq!(fold_block_cvs(&cvs), expected, "size={size}");
        }
    }

    #[test]
    fn block_cv_tracker_handles_aligned_unaligned_and_cross_boundary_chunks() {
        let size = 5 * STRIPE_UNIT as usize + 777;
        let data = test_bytes(size);
        let expected = blake3::hash(&data);

        // Aligned partition with odd chunk sizes that cross 1 MiB boundaries.
        let spans = partition(0, size as u64, 2);
        let mut cvs = vec![None; num_blocks(size as u64)];
        for &(off, len) in &spans {
            let mut tracker = BlockCvTracker::new(size as u64, off, len, None);
            let slice = &data[off as usize..(off + len) as usize];
            for piece in slice.chunks(300_000) {
                tracker.update(piece);
            }
            let (digest, done_cvs) = tracker.finish();
            assert_eq!(digest, stripe_hasher(off, len).update(slice).finalize());
            for (idx, cv) in done_cvs {
                cvs[idx] = Some(cv);
            }
        }
        let cvs: Vec<_> = cvs.into_iter().map(Option::unwrap).collect();
        assert_eq!(fold_block_cvs(&cvs), expected);

        // Unaligned resume at 1.5 MiB.
        let resume = STRIPE_UNIT + STRIPE_UNIT / 2;
        let mut partial_h = block_hasher(1);
        partial_h.update(&data[STRIPE_UNIT as usize..resume as usize]);
        let mut block0_h = block_hasher(0);
        block0_h.update(&data[..STRIPE_UNIT as usize]);
        let mut cvs2 = vec![None; num_blocks(size as u64)];
        cvs2[0] = Some(finish_block(&block0_h, num_blocks(size as u64)));
        let spans2 = partition(resume, size as u64, 4);
        assert_eq!(spans2[0], (resume, STRIPE_UNIT / 2));
        for &(off, len) in &spans2 {
            let p = if off == resume {
                Some(partial_h.clone())
            } else {
                None
            };
            let mut tracker = BlockCvTracker::new(size as u64, off, len, p);
            let slice = &data[off as usize..(off + len) as usize];
            for piece in slice.chunks(200_000) {
                tracker.update(piece);
            }
            let (digest, done_cvs) = tracker.finish();
            assert_eq!(digest, stripe_hasher(off, len).update(slice).finalize());
            for (idx, cv) in done_cvs {
                cvs2[idx] = Some(cv);
            }
        }
        let cvs2: Vec<_> = cvs2.into_iter().map(Option::unwrap).collect();
        assert_eq!(fold_block_cvs(&cvs2), expected);
    }

    #[test]
    fn partition_covers_ranges_and_caps_total_stripes() {
        for (start, size, streams) in [
            (0, 4 * STRIPE_UNIT, 8),
            (0, 200 * STRIPE_UNIT, 8),
            (0, 400 * STRIPE_UNIT, 8),
            (0, 20 * 1024 * STRIPE_UNIT, 8),
            (0, 2 * 1024 * 1024 * STRIPE_UNIT, 8), // 2 TiB
            (STRIPE_UNIT / 2 + 13, 5 * STRIPE_UNIT + 99, 8),
            (5 * STRIPE_UNIT - 1, 5 * STRIPE_UNIT + 1, 4),
        ] {
            let spans = partition(start, size, streams);
            assert!(!spans.is_empty());
            assert!(
                spans.len() as u64 <= MAX_STRIPES,
                "size={size} len={}",
                spans.len()
            );
            assert_eq!(spans[0].0, start);
            let mut pos = start;
            for (i, &(off, len)) in spans.iter().enumerate() {
                assert_eq!(off, pos);
                assert!(len >= 1);
                if i > 0 {
                    assert_eq!(off % STRIPE_UNIT, 0);
                }
                if i + 1 < spans.len() {
                    assert_eq!((off + len) % STRIPE_UNIT, 0);
                }
                pos += len;
            }
            assert_eq!(pos, size);
        }
    }

    #[test]
    fn control_message_validation_boundaries() {
        let good_digest = blake3::hash(b"ok").to_hex().to_string();
        assert!(StripeDone::new("t1", "1", 0, 1, &good_digest).valid());
        assert!(StripeDone::new("t1", "1", 0, MAX_STRIPES, &good_digest).valid());
        assert!(!StripeDone::new("t1", "1", 0, 0, &good_digest).valid());
        assert!(!StripeDone::new("t1", "1", 0, MAX_STRIPES + 1, &good_digest).valid());
        assert!(!StripeDone::new("t1", "1", 0, 1, "bad").valid());
        assert!(!StripeDone::new("t1", "1", MAX_INTEGER + 1, 1, &good_digest).valid());

        assert!(StripeRetry::new("t1", "1", vec![(0, STRIPE_UNIT)]).valid());
        assert!(
            StripeRetry::new(
                "t1",
                "1",
                (0..MAX_RETRY_STRIPES as u64)
                    .map(|i| (i * STRIPE_UNIT, STRIPE_UNIT))
                    .collect()
            )
            .valid()
        );
        assert!(!StripeRetry::new("t1", "1", vec![]).valid());
        assert!(
            !StripeRetry::new(
                "t1",
                "1",
                (0..=MAX_RETRY_STRIPES as u64)
                    .map(|i| (i * STRIPE_UNIT, STRIPE_UNIT))
                    .collect()
            )
            .valid()
        );
        assert!(!StripeRetry::new("t1", "1", vec![(STRIPE_UNIT, 10), (0, 10)]).valid());
        assert!(!StripeRetry::new("t1", "1", vec![(0, 11), (10, 10)]).valid());
        assert!(!StripeRetry::new("t1", "1", vec![(0, 0)]).valid());
        assert!(!StripeRetry::new("t1", "1", vec![(MAX_INTEGER, 1)]).valid());
    }

    #[test]
    fn mode_3_header_parse_rules() {
        let good = DataHeader {
            mode: DataMode::Striped,
            zstd: false,
            transfer_id: "t1".into(),
            item_id: "1".into(),
            offset: STRIPE_UNIT,
            body_len: Some(STRIPE_UNIT),
        };
        let enc = good.encode();
        assert_eq!(DataHeader::parse(&enc), Ok(Some((good.clone(), enc.len()))));

        for bad in [
            DataHeader {
                zstd: true,
                ..good.clone()
            },
            DataHeader {
                body_len: Some(0),
                ..good.clone()
            },
            DataHeader {
                body_len: None,
                ..good.clone()
            },
            DataHeader {
                offset: MAX_INTEGER,
                body_len: Some(1),
                ..good
            },
        ] {
            assert_eq!(
                DataHeader::parse(&bad.encode()),
                Err(WireError::BadHeader),
                "{bad:?}"
            );
        }
        // flags == 2
        let mut raw = enc;
        raw[5] = 2;
        assert_eq!(DataHeader::parse(&raw), Err(WireError::BadHeader));
    }

    #[test]
    fn recv_item_stays_lazy_and_caps_retries_and_stripes() {
        struct NoopDest;
        impl Destination for NoopDest {
            fn prepare(
                &self,
                _: &[WireItem],
            ) -> n0_future::boxed::BoxFuture<Result<(), crate::wire::DeclineReason>> {
                Box::pin(async { Ok(()) })
            }
            fn partial(
                &self,
                _: &WireItem,
            ) -> n0_future::boxed::BoxFuture<Option<(u64, crate::send::SourceReader)>> {
                Box::pin(async { None })
            }
            fn open(
                &self,
                _: &WireItem,
                _: u64,
            ) -> n0_future::boxed::BoxFuture<Result<Box<dyn crate::receive::ItemWriter>, FailReason>>
            {
                Box::pin(async { Err(FailReason::NotSaved) })
            }
            fn dir(&self, item: &WireItem) -> n0_future::boxed::BoxFuture<ItemResult> {
                let id = item.id.clone();
                Box::pin(async move { ItemResult::failed(&id, FailReason::NotSaved) })
            }
            fn text(&self, item: &WireItem) -> n0_future::boxed::BoxFuture<ItemResult> {
                let id = item.id.clone();
                Box::pin(async move { ItemResult::failed(&id, FailReason::NotSaved) })
            }
            fn discard_partials(&self) -> n0_future::boxed::BoxFuture<()> {
                Box::pin(async {})
            }
        }

        let item = WireItem {
            id: "1".into(),
            kind: crate::wire::ItemKind::File,
            path: Some("huge.bin".into()),
            size: Some(MAX_INTEGER),
            ..WireItem::default()
        };
        let dest = NoopDest;
        let mut recv = RecvItem::new(&item, &dest, 0);
        assert!(recv.block_cvs.is_empty());

        // Per-span cap of MAX_STRIPE_RETRIES (2).
        assert!(recv.record_retry((0, STRIPE_UNIT)));
        assert!(recv.record_retry((0, STRIPE_UNIT)));
        assert!(!recv.record_retry((0, STRIPE_UNIT)));

        // Total cap of MAX_TOTAL_RETRIES (256) across distinct spans.
        let mut accepted = recv.total_retries;
        for i in 1..=(MAX_TOTAL_RETRIES as u64 + 5) {
            if recv.record_retry((i * STRIPE_UNIT, STRIPE_UNIT)) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, MAX_TOTAL_RETRIES);
        assert_eq!(recv.total_retries, MAX_TOTAL_RETRIES);

        // Total accepted stripes cap of MAX_STRIPES (65,536).
        for _ in 0..MAX_STRIPES {
            assert!(recv.reserve_stripe_slot());
        }
        assert!(!recv.reserve_stripe_slot());
    }
}
