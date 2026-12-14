//! Keeps files of unknown length within what their token allows (v2 §8.4).

use bytes::Bytes;
use n0_future::boxed::BoxFuture;

use crate::delivery::{Allowance, Intent};
use crate::parts::Opened;
use crate::receive::{Destination, ItemWriter};
use crate::send::SourceReader;
use crate::wire::{DeclineReason, FailReason, Item, ItemResult};

/// `inner`, with every byte counted that could not be counted beforehand.
pub(crate) struct Counted<'a> {
    pub(crate) inner: &'a dyn Destination,
    /// `None`: there is nothing to count.
    pub(crate) allowance: Option<Allowance>,
}

impl Destination for Counted<'_> {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.inner.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let opened = self.inner.open(item, offset);
        let Some(allowance) = self.allowance.clone().filter(|_| item.size.is_none()) else {
            return opened;
        };
        let item = item.id.clone();
        Box::pin(async move {
            let before = allowance.book(&item, 0).map_err(|_| FailReason::NotSaved)?;
            let counting = Counting {
                inner: opened.await?,
                count: Count {
                    allowance,
                    item,
                    before,
                    booked: before,
                    came: 0,
                },
            };
            Ok(Box::new(counting) as Box<dyn ItemWriter>)
        })
    }

    // Only a file of known length comes in parts, and that is counted already.
    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        self.inner.parts(item, keep)
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.dir(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.text(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        self.inner.discard_partials()
    }

    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        self.inner.finish(whole)
    }
}

struct Counting {
    inner: Box<dyn ItemWriter>,
    count: Count,
}

struct Count {
    allowance: Allowance,
    item: String,
    /// What an earlier attempt at this item spent.
    before: u64,
    booked: u64,
    came: u64,
}

impl Drop for Count {
    fn drop(&mut self) {
        // If it fails, more stays spent than came, and never less.
        let _ = self.allowance.settle(&self.item, self.before, self.came);
    }
}

impl ItemWriter for Counting {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let count = &mut self.count;
        let came = count.came + bytes.len() as u64;
        if came > count.booked {
            match count.allowance.book(&count.item, came) {
                Ok(booked) => count.booked = booked,
                Err(_) => return Box::pin(async { Err(FailReason::NotSaved) }),
            }
        }
        if came > count.booked {
            return Box::pin(async { Err(FailReason::TooLarge) });
        }
        count.came = came;
        self.inner.write(bytes)
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        self.inner.commit(intent)
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.inner.discard()
    }
}
