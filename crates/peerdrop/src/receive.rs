//! The receiver's side of a transfer (spec §3.2, §3.3, §3.6, §3.7), whoever
//! connected.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use bytes::{Bytes, BytesMut};
use iroh::endpoint::{Connection, RecvStream};
use n0_future::boxed::BoxFuture;
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::AsyncReadExt;

use crate::control::{
    ActivePath, Cancel, Canceller, Control, Count, Error, Event, Events, LAST_WORD, Meter,
};
use crate::delivery::{Intent, Intents, Journal};
use crate::parts::{Opened, PartWriter};
use crate::path;
use crate::send::SourceReader;
use crate::state::lock;
use crate::wire::{
    AcceptItem, DataHeader, DeclineReason, FailReason, Item, ItemKind, ItemResult,
    MAX_CONTROL_MESSAGE, MAX_HEADER, MAX_LIST_MESSAGE, Message, Offer, Status, TRAILER,
};

/// How long a data stream's reset may run ahead of the `cancel` that caused it
/// (cancel rule 7).
const CROSSING: std::time::Duration = std::time::Duration::from_secs(1);

/// Where one transfer's items go. The engine checks every byte; a destination
/// stores them, keeps its room (§3.6) and gives finished files their names.
pub trait Destination: Send + Sync {
    /// Sets room aside for these items before they are accepted, or says why
    /// there is none. The room is released when the destination is dropped.
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>>;
    /// What an earlier attempt at this delivery left of a file: its length and
    /// its bytes, read back from storage. `None` starts the file afresh.
    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>>;
    /// Opens a file for its bytes from `offset` on, keeping exactly the bytes
    /// before it. 0 starts it afresh.
    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>>;
    /// Opens a file whose parts come in any order. With `keep`, what an earlier
    /// attempt left stays. `None`: it can't, and takes whole files only.
    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        let _ = (item, keep);
        Box::pin(async { None })
    }
    /// Puts an older copy of `item` where an unfinished file of it would be,
    /// when this peer sent that copy here before and it is still unchanged
    /// (v2 §9.6). Says whether it did. Its bytes are checked like any others
    /// before they count.
    fn reuse(&self, item: &Item) -> BoxFuture<bool> {
        let _ = item;
        Box::pin(async { false })
    }
    /// Makes an empty folder.
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult>;
    /// Makes a link whose target, in `item.link`, was checked (v2 §11.4).
    fn link(&self, item: &Item) -> BoxFuture<ItemResult> {
        let failed = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { failed })
    }
    /// Stores or shows a text.
    fn text(&self, item: &Item) -> BoxFuture<ItemResult>;
    /// Deletes what this delivery left unfinished.
    fn discard_partials(&self) -> BoxFuture<()>;
    /// No more files come; `whole` says every accepted one was committed. A
    /// destination that hands its files over together, such as a page filling
    /// one zip, does it here. On an error none of the files it committed in
    /// this attempt count as arrived.
    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        let _ = whole;
        Box::pin(async { Ok(()) })
    }
}

/// One file on its way in, under a temporary name.
pub trait ItemWriter: Send {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>>;
    /// The bytes are checked: gives the file its final name. Runs to its end
    /// even when the transfer is cancelled meanwhile.
    ///
    /// `intent` hears the name first. A destination that does not tell it
    /// leaves the file unknown after a crash at the wrong moment.
    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult>;
    /// The stream was cut off: a later attempt may carry on from here.
    fn keep(self: Box<Self>) -> BoxFuture<()>;
    fn discard(self: Box<Self>) -> BoxFuture<()>;
}

/// How one item of a receive ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Received {
    /// The item's path as offered, or `None` for a text. Untrusted.
    pub path: Option<String>,
    pub result: ItemResult,
}

/// How a receive ended, item by item.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReceiveReport {
    /// The sender, as the transport proved it.
    pub peer: String,
    pub transfer_id: String,
    pub delivery_id: String,
    pub items: Vec<Received>,
    /// Someone stopped it, here or there. What was saved by then stays.
    pub cancelled: bool,
    /// The connection broke before the sender could hear the results.
    pub error: Option<Error>,
    /// The way the connection took, at last.
    pub path: Option<ActivePath>,
}

impl ReceiveReport {
    pub(crate) fn new(peer: &str, offer: &Offer, results: &[ItemResult]) -> Self {
        let items = offer.items.iter().zip(results);
        Self {
            peer: peer.to_owned(),
            transfer_id: offer.transfer_id.clone(),
            delivery_id: offer.delivery().to_owned(),
            items: items
                .map(|(item, result)| Received {
                    path: item.path.clone(),
                    result: result.clone(),
                })
                .collect(),
            cancelled: false,
            error: None,
            path: None,
        }
    }

    /// Whether every item is here.
    #[must_use]
    pub fn arrived(&self) -> bool {
        self.items.iter().all(|i| i.result.arrived())
    }
}

/// An accepted file that has not started: what its stream must carry.
struct Plan {
    item: Item,
    offset: u64,
    /// Fed with the kept part.
    hasher: blake3::Hasher,
}

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: &'a Offer,
    /// The items to take.
    pub(crate) take: &'a [Item],
    pub(crate) destination: &'a dyn Destination,
    pub(crate) journal: &'a mut Journal,
    /// The sender advertised `resume`, and the greeting happened.
    pub(crate) resume: bool,
    pub(crate) cancel: Cancel,
    pub(crate) events: Events,
}

/// How a run ended. The journal holds what became of the items.
#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) cancelled: bool,
    pub(crate) lost: Option<Error>,
}

impl Run<'_> {
    /// Accepts the items, takes their bytes and notes how each ended. Telling
    /// the sender is the caller's, once the journal is written.
    pub(crate) async fn go(mut self) -> Result<Outcome, Error> {
        let mut plans = HashMap::new();
        let mut accept = Vec::new();
        for item in self.take {
            let mut want = AcceptItem {
                id: item.id.clone(),
                ..AcceptItem::default()
            };
            if item.kind == ItemKind::File {
                let (offset, hasher) = if self.resume {
                    kept(self.destination, item, &|_| {}).await
                } else {
                    (0, blake3::Hasher::new())
                };
                if offset > 0 {
                    want.offset = Some(offset);
                    want.prefix_blake3 = Some(hasher.finalize().to_hex().to_string());
                }
                let item = item.clone();
                let plan = Plan {
                    item,
                    offset,
                    hasher,
                };
                plans.insert(want.id.clone(), plan);
            }
            accept.push(want);
        }
        let accept = Message::Accept {
            transfer_id: self.offer.transfer_id.clone(),
            items: accept,
        };
        self.control.say(&accept).await?;
        self.events.emit(Event::Accepted);
        for item in self.take {
            let result = match item.kind {
                ItemKind::Dir => self.destination.dir(item).await,
                ItemKind::Text => self.destination.text(item).await,
                _ => continue,
            };
            self.journal.note(&result)?;
        }
        let outcome = self.files(plans).await?;
        self.finish(&outcome).await?;
        Ok(outcome)
    }

    async fn finish(&mut self, outcome: &Outcome) -> Result<(), Error> {
        let arrived: Vec<String> = self
            .take
            .iter()
            .filter_map(|i| self.journal.record.result(&i.id))
            .filter(|r| r.arrived())
            .map(|r| r.id.clone())
            .collect();
        // An empty folder it has no way to make is left out, not missing.
        let left_out = |i: &&Item| {
            let result = self.journal.record.result(&i.id);
            result.is_some_and(|r| r.status == Status::Skipped)
        };
        let left_out = self.take.iter().filter(left_out).count();
        let whole = arrived.len() + left_out == self.take.len();
        if let Err(reason) = self.destination.finish(whole).await {
            for id in arrived {
                self.journal.withdraw(&if outcome.cancelled {
                    ItemResult::new(&id, Status::Cancelled)
                } else {
                    ItemResult::failed(&id, reason)
                })?;
            }
        }
        Ok(())
    }

    async fn files(&mut self, plans: HashMap<String, Plan>) -> Result<Outcome, Error> {
        let count = plans.len();
        let total = plans
            .values()
            .map(|p| p.item.size.map(|s| s - p.offset))
            .sum::<Option<u64>>();
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let mut waiting: HashSet<String> = plans.keys().cloned().collect();
        let plans = Mutex::new(plans);
        let stop = Canceller::default();
        let intents = self.journal.intents.clone();
        let mut jobs = FuturesUnordered::new();
        let mut ended = 0;
        let mut outcome = Outcome::default();
        let cancel = self.cancel.clone();
        // One stream per accepted file, so that many ends mean no more come
        // (§3.3). After a cancel the sender need not open the rest.
        while ended < count {
            let open = outcome.lost.is_none() && !outcome.cancelled;
            if !open && jobs.is_empty() {
                break;
            }
            tokio::select! {
                stream = self.conn.accept_uni(), if open => match stream {
                    Ok(stream) => jobs.push(receive_file(
                        stream,
                        &self.offer.transfer_id,
                        &plans,
                        self.destination,
                        &intents,
                        stop.token(),
                        &meter,
                    )),
                    Err(error) => outcome.lost = Some(Error::connection(error)),
                },
                done = jobs.next(), if !jobs.is_empty() => {
                    ended += 1;
                    if let Some(Some(result)) = done {
                        waiting.remove(&result.id);
                        self.journal.note(&result)?;
                    }
                }
                heard = self.control.hear(MAX_CONTROL_MESSAGE), if outcome.lost.is_none() => {
                    match heard {
                        Ok(Message::Cancel { .. }) => {
                            outcome.cancelled = true;
                            stop.cancel();
                        }
                        Ok(_) => outcome.lost = Some(Error::Unexpected),
                        Err(error) => outcome.lost = Some(error),
                    }
                }
                () = cancel.cancelled(), if !outcome.cancelled => {
                    outcome.cancelled = true;
                    stop.cancel();
                    let message = Message::Cancel {
                        transfer_id: self.offer.transfer_id.clone(),
                        reason: Some("user_cancelled".into()),
                    };
                    let _ = self.control.say(&message).await;
                }
            }
        }
        drop(jobs);
        for id in waiting {
            let result = if outcome.cancelled {
                ItemResult::new(&id, Status::Cancelled)
            } else {
                ItemResult::failed(&id, FailReason::NotReceived)
            };
            self.journal.note(&result)?;
        }
        if outcome.cancelled {
            self.destination.discard_partials().await;
        }
        Ok(outcome)
    }
}

/// How much of `item` an earlier attempt left, and that part's hash, read back
/// now: an old digest would not show damage since (§3.2). `hashed` hears how far
/// that is.
pub(crate) async fn kept(
    destination: &dyn Destination,
    item: &Item,
    hashed: Count<'_>,
) -> (u64, blake3::Hasher) {
    let afresh = (0, blake3::Hasher::new());
    let Some(size) = item.size else {
        return afresh;
    };
    let Some((len, mut reader)) = destination.partial(item).await else {
        return afresh;
    };
    if len == 0 || len > size {
        return afresh;
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; 256 * 1024];
    let mut read = 0;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) if read == len => return (len, hasher),
            Ok(0) | Err(_) => return afresh,
            Ok(n) => {
                hasher.update(&buf[..n]);
                read += n as u64;
                hashed(read);
            }
        }
    }
}

/// Every offered item's result: this attempt's, an earlier one's, or
/// "skipped" for one left out on purpose.
pub(crate) fn results(offer: &Offer, journal: &Journal, take: &[Item]) -> Vec<ItemResult> {
    let taken: std::collections::HashSet<_> = take.iter().map(|i| i.id.as_str()).collect();
    let of = |item: &Item| match (journal.record.result(&item.id), taken.contains(&*item.id)) {
        (Some(known), took) if known.arrived() || took => known.clone(),
        (_, true) => ItemResult::failed(&item.id, FailReason::NotReceived),
        (_, false) => ItemResult::new(&item.id, Status::Skipped),
    };
    offer.items.iter().map(of).collect()
}

/// Tells the sender the results, and stays until it has them (§3.2).
pub(crate) async fn tell(
    conn: &Connection,
    control: &mut Control,
    offer: &Offer,
    results: Vec<ItemResult>,
    destination: Option<&dyn Destination>,
) -> Result<(), Error> {
    let complete = Message::Complete {
        transfer_id: offer.transfer_id.clone(),
        items: results,
    };
    control.say(&complete).await?;
    let stay = async {
        loop {
            tokio::select! {
                biased;
                // Cancel rule 7: too late to change a result, but nothing
                // half-written stays.
                heard = control.hear(MAX_LIST_MESSAGE) => match heard {
                    Ok(Message::Cancel { .. }) => {
                        if let Some(destination) = destination {
                            destination.discard_partials().await;
                        }
                    }
                    _ => return,
                },
                _ = conn.closed() => return,
            }
        }
    };
    let _ = n0_future::time::timeout(LAST_WORD, stay).await;
    Ok(())
}

/// The path is one this peer may write (§3.5), and the kind one it knows.
pub(crate) fn acceptable(item: &Item) -> bool {
    match item.kind {
        ItemKind::File | ItemKind::Dir => item
            .path
            .as_deref()
            .is_some_and(|path| path::check(path).is_ok()),
        ItemKind::Text => true,
        // v1 has no links.
        ItemKind::Link | ItemKind::Unknown => false,
    }
}

/// Takes one data stream. `None` when it never said which file it is for.
async fn receive_file(
    mut stream: RecvStream,
    transfer_id: &str,
    plans: &Mutex<HashMap<String, Plan>>,
    destination: &dyn Destination,
    intents: &Arc<Intents>,
    stop: Cancel,
    meter: &Meter,
) -> Option<ItemResult> {
    let (header, rest) = tokio::select! {
        header = read_header(&mut stream) => header?,
        () = stop.cancelled() => return None,
    };
    if header.transfer_id != transfer_id {
        return None;
    }
    // Taken out: a second stream for the same file finds nothing.
    let plan = lock(plans).remove(&header.item_id)?;
    let id = header.item_id.clone();
    let not_received = ItemResult::failed(&id, FailReason::NotReceived);
    let offset_agreed = header.offset == plan.offset || header.offset == 0;
    let length_agreed = plan
        .item
        .size
        .is_none_or(|size| header.body_len == size.checked_sub(header.offset));
    if !offset_agreed || !length_agreed {
        return Some(not_received);
    }
    let mut writer = match destination.open(&plan.item, header.offset).await {
        Ok(writer) => writer,
        Err(reason) => return Some(ItemResult::failed(&id, reason)),
    };
    meter.resumed(header.offset);
    let mut hasher = if header.offset == plan.offset {
        plan.hasher
    } else {
        blake3::Hasher::new()
    };
    let moved = |len| meter.add(len);
    let body = Body::new(&mut *writer, &mut hasher, header.body_len, &moved);
    let read = tokio::select! {
        biased;
        () = stop.cancelled() => Err(Cut::Stopped),
        read = body.read(&mut stream, rest) => read,
    };
    // Streams have no order between them: a `cancel` can come after the reset it caused.
    let read = match read {
        Err(Cut::Short) => match n0_future::time::timeout(CROSSING, stop.cancelled()).await {
            Ok(()) => Err(Cut::Stopped),
            Err(_) => Err(Cut::Short),
        },
        read => read,
    };
    let resumable = plan.item.size.is_some();
    Some(match read {
        Ok(digest) => {
            let offered = plan.item.blake3.as_deref();
            if offered.is_some_and(|b| b != digest.to_hex().as_str()) {
                writer.discard().await;
                return Some(ItemResult::failed(&id, FailReason::HashMismatch));
            }
            let mut result = writer.commit(intents.of(&id, digest)).await;
            result.id = id;
            result
        }
        Err(Cut::Stopped) => {
            writer.discard().await;
            ItemResult::new(&id, Status::Cancelled)
        }
        Err(Cut::Short) if resumable => {
            writer.keep().await;
            not_received
        }
        Err(Cut::Short | Cut::TooMuch) => {
            writer.discard().await;
            not_received
        }
        Err(Cut::Damaged) => {
            writer.discard().await;
            ItemResult::failed(&id, FailReason::HashMismatch)
        }
        Err(Cut::Storage(reason)) => {
            writer.discard().await;
            ItemResult::failed(&id, reason)
        }
    })
}

/// The stream's header, and the bytes read past it.
async fn read_header(stream: &mut RecvStream) -> Option<(DataHeader, Bytes)> {
    let mut seen = BytesMut::new();
    loop {
        match DataHeader::parse(&seen) {
            Ok(Some((header, len))) => return Some((header, seen.split_off(len).freeze())),
            Ok(None) => {}
            Err(_) => return None,
        }
        let chunk = stream.read_chunk(MAX_HEADER).await.ok()??;
        seen.extend_from_slice(&chunk);
    }
}

/// Why a file's bytes did not all arrive in order.
pub(crate) enum Cut {
    Stopped,
    /// The stream was reset or ended early.
    Short,
    /// More bytes than agreed.
    TooMuch,
    Damaged,
    Storage(FailReason),
}

/// Both ways compute the same BLAKE3 digest. A v2 receiver that records
/// hash pairs already computes the root and need not hash the bytes again.
enum Output<'a> {
    Stream(&'a mut dyn ItemWriter, &'a mut blake3::Hasher),
    Record(&'a dyn PartWriter, crate::v2::tree::Builder),
}

/// A file's bytes between the header and the stream's end.
pub(crate) struct Body<'a> {
    output: Output<'a>,
    expected: Option<u64>,
    written: u64,
    /// Hears the length of each part that was written.
    moved: Count<'a>,
    /// Of a packed stream (v2 §11.6).
    unpack: Option<crate::v2::Unpack>,
}

impl<'a> Body<'a> {
    /// `hasher` knows what the file already holds; `expected` more bytes come.
    pub(crate) fn new(
        writer: &'a mut dyn ItemWriter,
        hasher: &'a mut blake3::Hasher,
        expected: Option<u64>,
        moved: Count<'a>,
    ) -> Self {
        Self::with_output(Output::Stream(writer, hasher), expected, moved)
    }

    /// A whole file from byte zero, in mode 0. The pairs let a later attempt
    /// check the parts independently if this stream breaks off.
    pub(crate) fn recording(file: &'a dyn PartWriter, size: u64, moved: Count<'a>) -> Self {
        let output = Output::Record(file, crate::v2::tree::Builder::new(size));
        Self::with_output(output, Some(size), moved)
    }

    fn with_output(output: Output<'a>, expected: Option<u64>, moved: Count<'a>) -> Self {
        Self {
            output,
            expected,
            written: 0,
            moved,
            unpack: None,
        }
    }

    /// For a stream whose body is one zstd frame (v2 §11.6).
    pub(crate) fn unpacked(mut self, unpack: crate::v2::Unpack) -> Self {
        self.unpack = Some(unpack);
        self
    }

    /// Writes everything but the trailer, and returns the digest once it
    /// matches.
    pub(crate) async fn read(
        mut self,
        stream: &mut RecvStream,
        first: Bytes,
    ) -> Result<blake3::Hash, Cut> {
        // Read straight into the buffer handed to the writer. Keep the last
        // 32 bytes until FIN, even for a known size (§3.3). The stream may
        // deliver many packets in one read, saving a call per packet into
        // storage, Java or JavaScript.
        let capacity = self.expected.map_or(crate::send::CHUNK, |n| {
            n.saturating_add(TRAILER as u64)
                .min(crate::send::CHUNK as u64) as usize
        });
        let mut buf = BytesMut::with_capacity(capacity + TRAILER);
        buf.extend_from_slice(&first);
        // A header read can leave a few bytes of a packet here. Include
        // the rest in the first write when it is already queued. A slow
        // producer must still see progress before its next write.
        let ended = if buf.len() > TRAILER && buf.len() < buf.capacity() {
            n0_future::future::poll_once(stream.read_buf(&mut buf))
                .await
                .transpose()
                .map_err(|_| Cut::Short)?
                == Some(0)
        } else {
            false
        };
        loop {
            if buf.len() > TRAILER {
                let body = buf.split_to(buf.len() - TRAILER).freeze();
                self.take(body).await?;
            }
            if ended {
                break;
            }
            if buf.capacity() - buf.len() < capacity.min(16 * 1024) {
                buf.reserve(capacity);
            }
            if stream.read_buf(&mut buf).await.map_err(|_| Cut::Short)? == 0 {
                break;
            }
        }
        let whole = self.expected.is_none_or(|len| len == self.written);
        let ended = self.unpack.as_ref().is_none_or(crate::v2::Unpack::done);
        if buf.len() != TRAILER || !whole || !ended {
            return Err(Cut::Short);
        }
        let digest = match self.output {
            Output::Stream(_, hasher) => hasher.finalize(),
            Output::Record(_, tree) => tree.finish().ok_or(Cut::Short)?,
        };
        if digest.as_bytes()[..] != buf[..] {
            return Err(Cut::Damaged);
        }
        Ok(digest)
    }

    /// Passes on a piece of the body, without the possible trailer.
    async fn take(&mut self, held: Bytes) -> Result<(), Cut> {
        let Some(mut unpack) = self.unpack.take() else {
            return self.write(held).await;
        };
        // A piece at a time, each counted before it is written: a frame that
        // makes more than agreed stops at the first byte over (§11.6).
        let mut used = 0;
        while let Some(piece) = unpack.next(&held, &mut used).map_err(|_| Cut::TooMuch)? {
            self.write(piece.into()).await?;
        }
        self.unpack = Some(unpack);
        Ok(())
    }

    async fn write(&mut self, bytes: Bytes) -> Result<(), Cut> {
        if bytes.is_empty() {
            return Ok(());
        }
        let len = bytes.len() as u64;
        let at = self.written;
        self.written = at.checked_add(len).ok_or(Cut::TooMuch)?;
        // Checked before a byte over the agreed size is written (§3.6).
        if self
            .expected
            .is_some_and(|expected| self.written > expected)
        {
            return Err(Cut::TooMuch);
        }
        let writing = match &mut self.output {
            Output::Stream(writer, hasher) => {
                hasher.update(&bytes);
                writer.write(bytes)
            }
            Output::Record(file, tree) => {
                let mut pairs = Vec::new();
                tree.push(&bytes, &mut pairs).map_err(|_| Cut::TooMuch)?;
                // In disk order, so adjacent pairs go in one write. Keep
                // them with their bytes even if the process dies mid-file.
                pairs.sort_unstable_by_key(|p| p.0);
                file.write(at, bytes, pairs)
            }
        };
        writing.await.map_err(Cut::Storage)?;
        (self.moved)(len);
        Ok(())
    }
}
