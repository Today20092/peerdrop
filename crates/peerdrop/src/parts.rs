//! Files that are read and written in any order, each with its outboard
//! (`v2::tree`): what ranges of v2 (§7.4) need from a device.

use std::sync::Arc;

use bytes::Bytes;
use n0_future::boxed::BoxFuture;

use crate::delivery::Intent;
use crate::v2::tree::Pair;
use crate::wire::{FailReason, ItemResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    File,
    /// Every hash pair of the file, in stream order.
    Outboard,
}

/// A file whose bytes, and whose outboard's, can be read from anywhere.
pub trait PartReader: Send + Sync {
    /// Up to `len` bytes from `at` on: fewer only where nothing more is. What
    /// was never written reads as zeros or is missing. Nobody trusts it.
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>>;
    /// What is stored does not fit the digest that it was offered with, so it
    /// must not be used again.
    fn differs(&self) {}
}

/// One file whose parts arrive in any order, under a temporary name. Dropping
/// it keeps what is there for a later attempt.
pub trait PartWriter: PartReader {
    /// Writes bytes that are checked at `at`, and pairs at their places.
    fn write(&self, at: u64, bytes: Bytes, pairs: Vec<Pair>) -> BoxFuture<Result<(), FailReason>>;
    /// Every byte is checked: gives the file its final name, and tells
    /// `intent` that name first. Runs to its end even when the transfer is
    /// cancelled meanwhile.
    fn commit(self: Arc<Self>, intent: Intent) -> BoxFuture<ItemResult>;
    fn discard(self: Arc<Self>) -> BoxFuture<()>;
}

/// See [`Destination::parts`](crate::Destination::parts).
pub struct Opened {
    /// How long the file is. Says nothing of what is in it.
    pub len: u64,
    /// Whether an earlier attempt left an outboard.
    pub outboard: bool,
    pub file: Arc<dyn PartWriter>,
}

/// Up to `len` bytes of `file` from `at` on.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn read_at(file: &std::fs::File, at: u64, len: usize) -> std::io::Result<Bytes> {
    let mut bytes = vec![0; len];
    let mut seen = 0;
    while seen < len {
        let (rest, from) = (&mut bytes[seen..], at + seen as u64);
        #[cfg(unix)]
        let read = std::os::unix::fs::FileExt::read_at(file, rest, from);
        #[cfg(windows)]
        let read = std::os::windows::fs::FileExt::seek_read(file, rest, from);
        match read {
            Ok(0) => break,
            Ok(more) => seen += more,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    bytes.truncate(seen);
    Ok(bytes.into())
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn write_at(file: &std::fs::File, at: u64, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_all_at(file, bytes, at);
    #[cfg(windows)]
    {
        let mut written = 0;
        while written < bytes.len() {
            let (rest, from) = (&bytes[written..], at + written as u64);
            match std::os::windows::fs::FileExt::seek_write(file, rest, from) {
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                Ok(more) => written += more,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Writes pairs at their places behind `head` bytes, neighbours together.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn write_pairs(file: &std::fs::File, head: u64, pairs: &[Pair]) -> std::io::Result<()> {
    for run in pairs.chunk_by(|one, other| one.0 + one.1.len() as u64 == other.0) {
        if let [pair] = run {
            write_at(file, head + pair.0, &pair.1)?;
            continue;
        }
        let bytes: Vec<u8> = run.iter().flat_map(|(_, pair)| *pair).collect();
        write_at(file, head + run[0].0, &bytes)?;
    }
    Ok(())
}
