//! Files that are read and written in any order, each with its outboard
//! (`v2::tree`): what ranges of v2 (§7.4) need from a device.

use std::sync::Arc;

use bytes::Bytes;
use n0_future::boxed::BoxFuture;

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
    /// Every byte is checked: gives the file its final name. Runs to its end
    /// even when the transfer is cancelled meanwhile.
    fn commit(self: Arc<Self>) -> BoxFuture<ItemResult>;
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
