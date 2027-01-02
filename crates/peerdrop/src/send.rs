//! The sender's side of a transfer (spec §3.2, §3.3), whoever connected.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::connection::SendStream;
use bytes::Bytes;

use crate::connection::Connection;
use n0_future::boxed::BoxFuture;
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Semaphore;

use crate::control::{
    ActivePath, Cancel, Canceller, Control, Count, Error, Event, Events, LAST_WORD, Meter,
};
use crate::parts::PartReader;
use crate::wire::{
    AcceptItem, DataHeader, DeclineReason, FailReason, Item, ItemKind, ItemResult, MAX_ITEMS,
    MAX_LIST_MESSAGE, Message, Offer, Status, WireError,
};

/// An item's bytes, from its start.
pub type SourceReader = Pin<Box<dyn AsyncRead + Send>>;

/// Opens an item's bytes from the start, again for every attempt.
#[derive(Clone)]
pub struct Source {
    open: Open<SourceReader>,
    /// `None` when only whole files can be sent from it.
    parts: Option<Open<Arc<dyn PartReader>>>,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) on_disk: Option<OnDisk>,
}

type Open<T> = Arc<dyn Fn() -> BoxFuture<std::io::Result<T>> + Send + Sync>;

/// A file of this device, for [`Outboards`](crate::v2::Outboards).
#[cfg(not(target_family = "wasm"))]
#[derive(Clone)]
pub(crate) struct OnDisk {
    pub(crate) path: std::path::PathBuf,
    pub(crate) open: Arc<dyn Fn() -> std::io::Result<std::fs::File> + Send + Sync>,
}

impl Source {
    pub fn new(
        open: impl Fn() -> BoxFuture<std::io::Result<SourceReader>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            open: Arc::new(open),
            parts: None,
            #[cfg(not(target_family = "wasm"))]
            on_disk: None,
        }
    }

    /// Also sends ranges, from what `open` opens for each. The item has to say
    /// its `size` and its `blake3`.
    #[must_use]
    pub fn with_parts(
        mut self,
        open: impl Fn() -> BoxFuture<std::io::Result<Arc<dyn PartReader>>> + Send + Sync + 'static,
    ) -> Self {
        self.parts = Some(Arc::new(open));
        self
    }

    /// Its bytes from the start. For an adapter of another protocol: a native
    /// send opens its sources by itself.
    pub async fn open(&self) -> std::io::Result<SourceReader> {
        (self.open)().await
    }

    /// Whether [`reread`](Self::reread) can read it: a file of this device, and
    /// not a stream, which can be read only once.
    pub(crate) fn rereads(&self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        return self.on_disk.is_some();
        #[cfg(target_family = "wasm")]
        false
    }

    /// At most `most` of its first bytes, read again apart from any transfer,
    /// of a file that is still `size` long and, where it is known, was last
    /// changed at `modified_ms`.
    pub(crate) async fn reread(
        &self,
        size: u64,
        modified_ms: Option<u64>,
        most: usize,
    ) -> std::io::Result<Vec<u8>> {
        #[cfg(target_family = "wasm")]
        {
            let _ = (size, modified_ms, most);
            Err(std::io::ErrorKind::Unsupported.into())
        }
        #[cfg(not(target_family = "wasm"))]
        {
            use std::io::Read;
            let on_disk = self
                .on_disk
                .clone()
                .ok_or(std::io::ErrorKind::Unsupported)?;
            let read = tokio::task::spawn_blocking(move || {
                let file = (on_disk.open)()?;
                let meta = file.metadata()?;
                let modified = crate::source::modified_ms(&meta);
                if meta.len() != size || modified_ms.is_some_and(|ms| modified != Some(ms)) {
                    return Err(std::io::Error::other("the file changed"));
                }
                let mut bytes = Vec::new();
                file.take(most as u64).read_to_end(&mut bytes)?;
                Ok(bytes)
            });
            read.await.map_err(std::io::Error::other)?
        }
    }

    /// Opens what ranges are sent from.
    pub async fn parts(&self) -> std::io::Result<Arc<dyn PartReader>> {
        match &self.parts {
            Some(open) => open().await,
            None => Err(std::io::ErrorKind::Unsupported.into()),
        }
    }
}

/// One item to send.
#[derive(Clone)]
pub struct Outgoing {
    pub item: Item,
    /// `None` for a folder or a text, which travel inside the offer.
    pub source: Option<Source>,
}

/// What a sender may say about one item (§3.2, "What a sender may claim").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendEnd {
    /// Delivered: the receiver confirmed the save.
    Saved,
    /// The receiver has every byte, but cannot see the save.
    Received,
    Skipped,
    Cancelled,
    /// Stopped for now: the same delivery goes on with it (v2 §6.6).
    Paused,
    Failed(FailReason),
    /// Sent whole, and no answer came: it may have arrived, or it may not.
    Unconfirmed,
    NotDelivered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sent {
    pub id: String,
    /// The item's path, or `None` for a text.
    pub path: Option<String>,
    pub end: SendEnd,
    /// Whether it is one of [`SendReport::exec_not_sent`].
    pub exec_not_sent: bool,
}

/// How a send ended, item by item.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendReport {
    pub transfer_id: String,
    /// Keep it, and this peer's key, to ask or try again later (§3.7).
    pub delivery_id: String,
    pub items: Vec<Sent>,
    /// The receiver said no to the whole offer.
    pub declined: Option<DeclineReason>,
    /// Someone stopped it, here or there. What was saved by then stays.
    pub cancelled: bool,
    /// Why it ended before the receiver's results came.
    pub error: Option<Error>,
    /// The way the connection took, at last.
    pub path: Option<ActivePath>,
    /// Files sent this attempt without their execute bit because the other
    /// peer does not take one (v2 §11.4). Includes unconfirmed sends.
    pub exec_not_sent: usize,
}

impl SendReport {
    /// Whether the receiver has every item.
    #[must_use]
    pub fn arrived(&self) -> bool {
        self.items
            .iter()
            .all(|i| matches!(i.end, SendEnd::Saved | SendEnd::Received))
    }
}

/// How many files travel at once (§3.3).
const PARALLEL: usize = 4;
pub(crate) const CHUNK: usize = 256 * 1024;

/// Whether one message can list what is offered (§3.1).
pub(crate) fn fits(offer: &Offer) -> Result<(), Error> {
    let too_long = || {
        matches!(
            Message::Offer(offer.clone()).frame(),
            Err(WireError::TooLong(_))
        )
    };
    if offer.items.len() > MAX_ITEMS || too_long() {
        return Err(Error::Invalid(format!(
            "more files than one transfer can list ({MAX_ITEMS}, fewer with long names): \
             send them in parts, or as one archive"
        )));
    }
    Ok(())
}

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: Offer,
    pub(crate) sources: HashMap<String, Source>,
    /// This side advertised `resume`, and the greeting happened.
    pub(crate) resume: bool,
    /// The receiver may know this delivery, so an item it leaves out may be
    /// there already.
    pub(crate) retry: bool,
    /// How long the receiver's person has to answer.
    pub(crate) answer_within: Duration,
    /// The most bytes per second, over all streams.
    pub(crate) max_rate: Option<std::num::NonZeroU64>,
    pub(crate) cancel: Cancel,
    pub(crate) events: Events,
}

impl Run<'_> {
    /// Offers the items, sends what the receiver takes and returns its
    /// results. `accepted` runs when the receiver accepts, before any byte
    /// leaves; its error ends the transfer.
    pub(crate) async fn go(
        mut self,
        accepted: impl FnOnce(HashSet<&str>) -> Result<(), Error>,
    ) -> Result<SendReport, Error> {
        self.control
            .say(&Message::Offer(self.offer.clone()))
            .await?;
        self.events.emit(Event::Offered);
        let wanted = match self.answer().await {
            Ok(Answered::Accept(items)) => items,
            Ok(Answered::Complete(results)) => return Ok(self.report(&HashMap::new(), results)),
            Ok(Answered::Declined(reason)) => {
                let mut report = self.nothing_sent(None);
                report.declined = Some(reason);
                return Ok(report);
            }
            Ok(Answered::Cancelled) => {
                let mut report = self.nothing_sent(None);
                report.cancelled = true;
                for item in &mut report.items {
                    item.end = SendEnd::Cancelled;
                }
                return Ok(report);
            }
            Err(error) => return Ok(self.nothing_sent(Some(error))),
        };
        accepted(self.check(&wanted)?)?;
        self.events.emit(Event::Accepted);
        self.stream(wanted).await
    }

    /// Waits for the receiver to take or refuse the offer.
    async fn answer(&mut self) -> Result<Answered, Error> {
        let patience = n0_future::time::sleep(self.answer_within);
        tokio::pin!(patience);
        let cancel = self.cancel.clone();
        let why = tokio::select! {
            biased;
            answer = self.hear_answer() => return answer,
            () = cancel.cancelled() => Error::Cancelled,
            () = &mut patience => Error::Timeout,
        };
        self.say_cancel().await;
        // An answer already on its way still counts (§3.2, cancel rule 6).
        let late = n0_future::time::timeout(Duration::from_secs(1), self.hear_answer());
        match (late.await, why) {
            (Ok(Ok(answer @ (Answered::Accept(_) | Answered::Complete(_)))), _) => Ok(answer),
            (_, Error::Cancelled) => Ok(Answered::Cancelled),
            (_, why) => Err(why),
        }
    }

    async fn hear_answer(&mut self) -> Result<Answered, Error> {
        loop {
            match self.control.hear(MAX_LIST_MESSAGE).await? {
                Message::Accept { transfer_id, items } if transfer_id == self.offer.transfer_id => {
                    return Ok(Answered::Accept(items));
                }
                // This delivery arrived before (§3.7).
                Message::Complete { transfer_id, items }
                    if transfer_id == self.offer.transfer_id =>
                {
                    return Ok(Answered::Complete(items));
                }
                Message::Decline { reason, .. } => return Ok(Answered::Declined(reason)),
                Message::Cancel { .. } => return Ok(Answered::Cancelled),
                Message::Progress { .. } => {}
                _ => return Err(Error::Unexpected),
            }
        }
    }

    async fn say_cancel(&mut self) {
        let cancel = Message::Cancel {
            transfer_id: self.offer.transfer_id.clone(),
            reason: Some("user_cancelled".into()),
        };
        let said = self.control.say(&cancel);
        let _ = n0_future::time::timeout(Duration::from_secs(1), said).await;
    }

    /// The accepted ids: offered items only, once each, and a resume only
    /// where it was agreed.
    fn check<'a>(&self, wanted: &'a [AcceptItem]) -> Result<HashSet<&'a str>, Error> {
        if wanted.is_empty() {
            return Err(Error::Unexpected);
        }
        let offered: HashMap<_, _> = self.offer.items.iter().map(|i| (&i.id, i)).collect();
        let mut seen = HashSet::new();
        for want in wanted {
            let item = offered.get(&want.id).ok_or(Error::Unexpected)?;
            let offset = want.offset.unwrap_or(0);
            let digest = want.prefix_blake3.as_deref();
            let resumable = self.resume
                && item.kind == ItemKind::File
                && item.size.is_some_and(|size| offset <= size)
                && digest.is_some_and(crate::wire::valid_digest);
            if !seen.insert(want.id.as_str()) || (offset > 0 && !resumable) {
                return Err(WireError::Malformed.into());
            }
        }
        Ok(seen)
    }

    async fn stream(mut self, wanted: Vec<AcceptItem>) -> Result<SendReport, Error> {
        // What is sent whole: items that travel in the offer are, by now.
        let mut whole: HashMap<String, bool> = HashMap::new();
        let mut files = Vec::new();
        let offered: HashMap<_, _> = self.offer.items.iter().map(|i| (&i.id, i)).collect();
        for want in wanted {
            let item = offered.get(&want.id);
            let is_file = item.is_some_and(|i| i.kind == ItemKind::File);
            whole.insert(want.id.clone(), !is_file);
            if let Some(item) = item.filter(|_| is_file) {
                files.push(((*item).clone(), want));
            }
        }
        let total = files.iter().map(|(item, want)| {
            item.size
                .map(|size| size.saturating_sub(want.offset.unwrap_or(0)))
        });
        let meter = Meter::new(
            self.events.clone(),
            total.sum::<Option<u64>>().filter(|t| *t > 0),
        )
        .paced(self.max_rate);
        let _watch = crate::standstill::watch();
        let _timers = crate::timers::FineTimers::hold();
        let stop = Canceller::default();
        let slots = Semaphore::new(PARALLEL);
        let transfer_id = self.offer.transfer_id.clone();
        let mut jobs = FuturesUnordered::new();
        for (item, want) in files {
            let source = self.sources.get(&item.id).cloned();
            let (conn, stop, slots, meter) = (self.conn, stop.token(), &slots, &meter);
            let transfer_id = &transfer_id;
            jobs.push(async move {
                let id = item.id.clone();
                let sent = async {
                    let _slot = slots.acquire().await;
                    if stop.is_cancelled() {
                        return false;
                    }
                    send_file(conn, transfer_id, &item, &want, source, &stop, meter)
                        .await
                        .is_ok()
                };
                (id, sent.await)
            });
        }
        let mut cancelled = false;
        let mut sending = true;
        let deadline = n0_future::time::sleep(LAST_WORD);
        tokio::pin!(deadline);
        let cancel = self.cancel.clone();
        let (results, error) = loop {
            tokio::select! {
                biased;
                heard = self.control.hear(MAX_LIST_MESSAGE) => match heard {
                    Ok(Message::Complete { transfer_id, items })
                        if transfer_id == self.offer.transfer_id => break (items, None),
                    Ok(Message::Cancel { .. }) => {
                        if !cancelled {
                            cancelled = true;
                            deadline.as_mut().reset(n0_future::time::Instant::now() + LAST_WORD);
                        }
                        stop.cancel();
                    }
                    Ok(Message::Progress { .. }) => {}
                    Ok(_) => break (Vec::new(), Some(Error::Unexpected)),
                    Err(error) => break (Vec::new(), Some(error)),
                },
                // Before the files: those not started yet then send nothing.
                () = cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    stop.cancel();
                    self.say_cancel().await;
                    deadline.as_mut().reset(n0_future::time::Instant::now() + LAST_WORD);
                }
                done = jobs.next(), if sending => match done {
                    Some((id, sent)) => {
                        whole.insert(id, sent);
                    }
                    None => {
                        sending = false;
                        self.events.emit(Event::AllSent);
                    }
                },
                () = &mut deadline, if cancelled => break (Vec::new(), Some(Error::Timeout)),
            }
        };
        // Streams still open are reset, not finished (`Unfinished`).
        drop(jobs);
        let mut report = self.report(&whole, results);
        report.cancelled = cancelled;
        report.error = error;
        if cancelled {
            for item in &mut report.items {
                // Cancel rule 7: the reset can overtake the cancel.
                let overtaken = item.end == SendEnd::Failed(FailReason::NotReceived);
                if overtaken || item.end == SendEnd::NotDelivered {
                    item.end = SendEnd::Cancelled;
                }
            }
        }
        Ok(report)
    }

    /// What the receiver's results, and what was sent, prove about each item.
    /// `whole` holds the accepted items, and whether each was sent whole.
    fn report(&self, whole: &HashMap<String, bool>, results: Vec<ItemResult>) -> SendReport {
        let heard = !results.is_empty();
        let results: HashMap<_, _> = results.into_iter().map(|r| (r.id.clone(), r)).collect();
        let items = self.offer.items.iter().map(|item| {
            let end = match (results.get(&item.id), whole.get(&item.id)) {
                (Some(result), _) => match result.status {
                    Status::Saved => SendEnd::Saved,
                    Status::Received => SendEnd::Received,
                    Status::Skipped => SendEnd::Skipped,
                    Status::Cancelled => SendEnd::Cancelled,
                    // v1 has no pause, so that is a status it does not know.
                    Status::Failed | Status::Paused => {
                        SendEnd::Failed(result.reason.unwrap_or(FailReason::NotSaved))
                    }
                },
                (None, Some(true)) => SendEnd::Unconfirmed,
                (None, Some(false)) => SendEnd::NotDelivered,
                // Left out of `accept`, and no word on why.
                (None, None) if self.retry || heard => SendEnd::Unconfirmed,
                (None, None) => SendEnd::Skipped,
            };
            Sent {
                id: item.id.clone(),
                path: item.path.clone(),
                end,
                exec_not_sent: false,
            }
        });
        SendReport {
            transfer_id: self.offer.transfer_id.clone(),
            delivery_id: self.offer.delivery().to_owned(),
            items: items.collect(),
            declined: None,
            cancelled: false,
            error: None,
            path: None,
            exec_not_sent: 0,
        }
    }

    fn nothing_sent(&self, error: Option<Error>) -> SendReport {
        let mut report = self.report(&HashMap::new(), Vec::new());
        for item in &mut report.items {
            item.end = SendEnd::NotDelivered;
        }
        report.error = error;
        report
    }
}

enum Answered {
    Accept(Vec<AcceptItem>),
    Complete(Vec<ItemResult>),
    Declined(DeclineReason),
    Cancelled,
}

/// A data stream that is reset when it is dropped before its end. A stream
/// that is just dropped looks finished to the receiver.
struct Unfinished(Option<SendStream>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(mut stream) = self.0.take() {
            let _ = stream.reset(1u32.into());
        }
    }
}

/// The file could not be sent whole. The receiver learns it from the reset.
pub(crate) struct NotSent;

async fn send_file(
    conn: &Connection,
    transfer_id: &str,
    item: &Item,
    want: &AcceptItem,
    source: Option<Source>,
    stop: &Cancel,
    meter: &Meter,
) -> Result<(), NotSent> {
    let opened = conn.open_uni().await.map_err(|_| NotSent)?;
    // Opened first: even a file that can't be read ends in one stream (§3.3).
    let mut stream = Unfinished(Some(opened));
    let sending = async {
        let source = source.ok_or(NotSent)?;
        let prefix = want.prefix_blake3.as_deref();
        let start = Start::find(&source, want.offset.unwrap_or(0), prefix, &|_| {}).await?;
        let Start {
            mut reader,
            mut hasher,
            offset,
        } = start;
        let out = stream.0.as_mut().ok_or(NotSent)?;
        let body = item.size.map(|size| size - offset);
        let header = DataHeader {
            transfer_id: transfer_id.to_owned(),
            item_id: item.id.clone(),
            offset,
            body_len: body,
        };
        out.write_all(&header.encode()).await.map_err(|_| NotSent)?;
        meter.resumed(offset);
        let mut sent = 0u64;
        loop {
            let mut chunk = bytes::BytesMut::with_capacity(CHUNK);
            while chunk.len() < CHUNK / 2 {
                if reader.read_buf(&mut chunk).await.map_err(|_| NotSent)? == 0 {
                    break;
                }
            }
            if chunk.is_empty() {
                break;
            }
            sent += chunk.len() as u64;
            // The file grew since it was offered.
            if body.is_some_and(|body| sent > body) {
                return Err(NotSent);
            }
            hasher.update(&chunk);
            meter
                .write(out, chunk.freeze())
                .await
                .map_err(|_| NotSent)?;
        }
        if body.is_some_and(|body| sent != body) {
            return Err(NotSent);
        }
        let digest = Bytes::copy_from_slice(hasher.finalize().as_bytes());
        out.write_chunk(digest).await.map_err(|_| NotSent)?;
        out.finish().map_err(|_| NotSent)
    };
    tokio::select! {
        sent = sending => sent?,
        () = stop.cancelled() => return Err(NotSent),
    }
    // Finished: dropping it now must not reset it.
    stream.0.take();
    Ok(())
}

/// A source, open where its stream begins.
pub(crate) struct Start {
    pub(crate) reader: SourceReader,
    /// Fed with the bytes before `offset`.
    pub(crate) hasher: blake3::Hasher,
    pub(crate) offset: u64,
}

impl Start {
    /// Behind the first `offset` bytes if their digest is `prefix`, else at
    /// the beginning: the source or the kept part changed (§3.2).
    pub(crate) async fn find(
        source: &Source,
        offset: u64,
        prefix: Option<&str>,
        hashed: Count<'_>,
    ) -> Result<Self, NotSent> {
        let mut reader = source.open().await.map_err(|_| NotSent)?;
        let mut hasher = blake3::Hasher::new();
        if offset > 0 {
            let same = hash_prefix(&mut reader, &mut hasher, offset, hashed).await?
                && prefix == Some(hasher.finalize().to_hex().as_str());
            if !same {
                // Release a streaming producer before opening the replacement.
                drop(reader);
                reader = source.open().await.map_err(|_| NotSent)?;
                hasher.reset();
                return Ok(Self {
                    reader,
                    hasher,
                    offset: 0,
                });
            }
        }
        Ok(Self {
            reader,
            hasher,
            offset,
        })
    }
}

/// Feeds the first `len` bytes to `hasher`; false when the source is shorter.
async fn hash_prefix(
    reader: &mut SourceReader,
    hasher: &mut blake3::Hasher,
    len: u64,
    hashed: Count<'_>,
) -> Result<bool, NotSent> {
    let mut prefix = reader.take(len);
    let mut buf = vec![0; CHUNK];
    let mut read = 0;
    loop {
        match prefix.read(&mut buf).await.map_err(|_| NotSent)? {
            0 => return Ok(read == len),
            n => {
                hasher.update(&buf[..n]);
                read += n as u64;
                hashed(read);
            }
        }
    }
}

pub(crate) fn sources(outgoing: Vec<Outgoing>) -> HashMap<String, Source> {
    let source = |o: Outgoing| Some((o.item.id, o.source?));
    outgoing.into_iter().filter_map(source).collect()
}
