//! Ranges between a stream and a file (§7.5): one is sent, one is taken, and
//! what is on disk is checked. Each holds at most a few hundred KiB.

use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use iroh::endpoint::SendStream;
use n0_future::boxed::BoxFuture;

use super::ranges::{GROUP, GroupRange};
use super::streams::Arrived;
use super::tree::{Builder, PAIR, Part, Walk, outboard_len};
use crate::control::{Cancel, Meter};
use crate::delivery::Intent;
use crate::parts::{PartReader, PartWriter, Stored};
use crate::receive::ItemWriter;
use crate::send::{CHUNK, NotSent};
use crate::wire::{FailReason, ItemResult};

/// How much of an outboard is read at once: the pairs of 1 MiB.
const PAGE: usize = 4096;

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
            let len = chunk.len() as u64;
            out.write_chunk(chunk).await.map_err(|_| NotSent)?;
            meter.add(len);
        }
    }
    sent
}

/// What of `range` the file does not hold as its digest says: never written,
/// or damaged since. `hashed` hears how far it is.
pub(super) async fn missing(
    file: &dyn PartReader,
    (root, size): Claim,
    range: GroupRange,
    hashed: &(dyn Fn(u64) + Sync),
) -> Vec<GroupRange> {
    let mut missing: Vec<GroupRange> = Vec::new();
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
        let Some((start, end)) = walk.skip() else {
            break;
        };
        match missing.last_mut() {
            Some(before) if before.1 == start => before.1 = end,
            _ => missing.push((start, end)),
        }
    }
    missing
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
    let mut buf = vec![0; CHUNK];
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
                    data.extend_from_slice(&bytes);
                    checked += 1;
                }
            }
        }
        // The stream has to end here (§7.5).
        if end.is_none() && walk.next().is_none() && !came.is_empty() {
            end = Some(Err(Torn::Length));
        }
        if end.is_none() {
            end = tokio::select! {
                biased;
                () = stop[0].halted(id) => Some(Err(Torn::Stopped)),
                () = stop[1].halted(id) => Some(Err(Torn::Stopped)),
                read = stream.read(&mut buf) => match read {
                    Ok(Some(len)) => {
                        came.extend_from_slice(&buf[..len]);
                        None
                    }
                    Ok(None) if walk.next().is_none() => Some(Ok(())),
                    Ok(None) | Err(_) => Some(Err(Torn::Length)),
                },
            };
        }
        if data.len() >= CHUNK || end.is_some() {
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
    }
}

/// Writes a file that comes whole, in mode 0, and makes its outboard on the
/// way. If the file breaks off, each of its groups can be checked by itself
/// once the sender knows the digest, so damage to one costs only that one.
pub(super) struct Recorded {
    file: Arc<dyn PartWriter>,
    tree: Builder,
    at: u64,
}

impl Recorded {
    pub(super) fn new(file: Arc<dyn PartWriter>, size: u64) -> Self {
        Self {
            file,
            tree: Builder::new(size),
            at: 0,
        }
    }
}

impl ItemWriter for Recorded {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let at = self.at;
        self.at += bytes.len() as u64;
        let mut pairs = Vec::new();
        // Its reader stops a body that is too long before it comes here.
        let _ = self.tree.push(&bytes, &mut pairs);
        // At once, so that they are there too if this process dies.
        self.file.write(at, bytes, pairs)
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        self.file.commit(intent)
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async {})
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.file.discard()
    }
}
