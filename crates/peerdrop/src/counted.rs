//! Keeps files of unknown length within what their token allows (v2 §8.4).

use std::pin::Pin;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use tokio::io::{AsyncRead, ReadBuf};

use crate::delivery::{Allowance, Intent};
use crate::parts::Opened;
use crate::receive::{Destination, ItemWriter};
use crate::send::{Source, SourceReader};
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
            let count = Count::new(allowance, item)?;
            let counting = Counting {
                inner: opened.await?,
                count,
            };
            Ok(Box::new(counting) as Box<dyn ItemWriter>)
        })
    }

    // Only a file of known length comes in parts, and that is counted already.
    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        self.inner.parts(item, keep)
    }

    fn reuse(&self, item: &Item) -> BoxFuture<bool> {
        self.inner.reuse(item)
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.dir(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.text(item)
    }

    fn link(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.link(item)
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

impl Count {
    fn new(allowance: Allowance, item: String) -> Result<Self, FailReason> {
        let before = allowance.book(&item, 0).map_err(|_| FailReason::NotSaved)?;
        Ok(Self {
            allowance,
            item,
            before,
            booked: before,
            came: 0,
        })
    }

    /// Counts `bytes` more, before anybody has them.
    fn add(&mut self, bytes: usize) -> Result<(), FailReason> {
        let came = self.came + bytes as u64;
        if came > self.booked {
            let booked = self.allowance.book(&self.item, came);
            self.booked = booked.map_err(|_| FailReason::NotSaved)?;
        }
        if came > self.booked {
            return Err(FailReason::TooLarge);
        }
        self.came = came;
        Ok(())
    }
}

impl Drop for Count {
    fn drop(&mut self) {
        // If it fails, more stays spent than came, and never less.
        let _ = self.allowance.settle(&self.item, self.before, self.came);
    }
}

impl ItemWriter for Counting {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        match self.count.add(bytes.len()) {
            Ok(()) => self.inner.write(bytes),
            Err(reason) => Box::pin(async move { Err(reason) }),
        }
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

/// `source` of an item whose length nobody knows, with every byte counted
/// before it leaves. It fails once the token has no more.
pub(crate) fn counted_source(source: Source, item: &str, allowance: &Allowance) -> Source {
    let (item, allowance) = (item.to_owned(), allowance.clone());
    Source::new(move || {
        let (source, item, allowance) = (source.clone(), item.clone(), allowance.clone());
        Box::pin(async move {
            let full = |_| std::io::Error::other("the token's bytes can't be counted");
            let reader = CountedReader {
                count: Count::new(allowance, item).map_err(full)?,
                inner: source.open().await?,
            };
            Ok(Box::pin(reader) as SourceReader)
        })
    })
}

struct CountedReader {
    inner: SourceReader,
    count: Count,
}

impl AsyncRead for CountedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        ready!(self.inner.as_mut().poll_read(cx, buf))?;
        let new = buf.filled().len() - before;
        let none_left = |_| std::io::Error::other("the token has no bytes left");
        Poll::Ready(self.count.add(new).map_err(none_left))
    }
}
