//! The file sender's side of a transfer (§6.2, §7.2, §7.6), whoever
//! connected.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, SendStream};
use n0_future::time::{Instant, sleep, timeout};
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::AsyncReadExt;

use super::complete::Known;
use super::frame::{NO_CHANGE, data_deadline};
use super::paging::Gathered;
use super::route::{Ours, Permissions, lost};
use super::session::{Control, Quiet};
use super::{
    Accept, AcceptItem, Cancel, CancelReason, Close, Complete, DataHeader, FrameLimits, Item,
    ItemKind, Limits, Message, Mode, Offer,
};
use crate::control::{self, Canceller, Error, Event, Events, LAST_WORD, Meter};
use crate::send::{CHUNK, NotSent, SendEnd, SendReport, Sent, Source, Start};
use crate::wire::{DeclineReason, FailReason, ItemResult, WireError};

/// How long a withdrawn offer keeps its stream for an `accept` that was
/// already on its way (§6.7, rule 4).
const CROSSING: Duration = Duration::from_secs(1);

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: Offer,
    /// Its items in each page, of an offer with a manifest.
    pub(crate) pages: Vec<Range<usize>>,
    pub(crate) sources: HashMap<String, Source>,
    /// What binds both peers.
    pub(crate) limits: Limits,
    /// What both policies allow.
    pub(crate) routes: Permissions,
    pub(crate) ours: &'a Ours,
    /// The receiver may know this delivery, so an item it leaves out may be
    /// there already.
    pub(crate) retry: bool,
    /// How long the receiver's person has to answer.
    pub(crate) answer_within: Duration,
    pub(crate) cancel: control::Cancel,
    pub(crate) events: Events,
    pub(crate) heard: Heard,
}

/// Whether `offer` keeps to what the receiver told it can take (§4.5).
pub(crate) fn fits(offer: &Offer, limits: &Limits) -> Result<(), Error> {
    if offer.over_a_cap(limits) {
        return Err(Error::Declined(DeclineReason::TooLarge));
    }
    let frames = FrameLimits::of(limits);
    let most = limits.max_items_per_page;
    let fits = || {
        // The longest answer, which has to fit too.
        let worst = offer.items.iter();
        let worst = worst.map(|i| ItemResult::failed(&i.id, FailReason::HashMismatch));
        let worst = Message::Complete(Complete::new(&offer.transfer_id, worst.collect()));
        Message::Offer(offer.clone()).frame(frames).is_ok() && worst.frame(frames).is_ok()
    };
    let fits = offer.items.len() as u64 <= most && fits();
    if fits {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "more files than one transfer can list ({most}, fewer with long names): \
             send them in parts, or as one archive"
        )))
    }
}

/// What the receiver said to the offer.
enum Answer {
    Accept(Vec<AcceptItem>),
    Complete(Vec<ItemResult>),
    Declined(DeclineReason),
}

/// What became of the items so far.
#[derive(Default)]
struct Ledger {
    /// The accepted items, and whether each was sent whole.
    whole: HashMap<String, bool>,
    results: Vec<ItemResult>,
    cancelled: bool,
}

/// The pages of the receiver's answers so far. Kept apart from what reads
/// them, which may be dropped between two pages.
#[derive(Default)]
pub(crate) struct Heard {
    accept: Gathered<AcceptItem>,
    complete: Gathered<ItemResult>,
}

impl Heard {
    fn is_empty(&self) -> bool {
        self.accept.is_empty() && self.complete.is_empty()
    }
}

impl Run<'_> {
    /// Offers the items, sends what the receiver takes, and returns what is
    /// known of each item. The caller ends the connection.
    pub(crate) async fn go(mut self) -> SendReport {
        let cancel = self.cancel.clone();
        let writing = AtomicBool::new(false);
        let offered = tokio::select! {
            biased;
            offered = self.propose(&writing) => offered,
            () = cancel.cancelled() => {
                // No word fits behind half a frame: the end of the connection
                // tells enough.
                if writing.into_inner() {
                    return self.cancelled();
                }
                return self.withdraw(Error::Cancelled).await;
            }
        };
        match offered {
            Ok(None) => self.events.emit(Event::Offered),
            Ok(Some(reason)) => return self.declined(reason),
            Err(error) => return self.nothing_sent(SendEnd::NotDelivered, Some(error)),
        }
        let patience = sleep(self.answer_within);
        let why = tokio::select! {
            biased;
            answer = self.answer() => return match answer {
                Ok(Answer::Accept(accept)) => {
                    self.events.emit(Event::Accepted);
                    self.stream(&accept).await
                }
                Ok(Answer::Complete(results)) => self.completed(results),
                Ok(Answer::Declined(reason)) => self.declined(reason),
                // Results without an `accept` are of an earlier attempt, and
                // so are those that got lost.
                Err(error) if !self.heard.complete.is_empty() => {
                    self.retry = true;
                    let ledger = Ledger {
                        results: std::mem::take(&mut self.heard.complete.entries),
                        ..Ledger::default()
                    };
                    self.report(&ledger, Some(error))
                }
                Err(error) => self.nothing_sent(SendEnd::NotDelivered, Some(error)),
            },
            () = cancel.cancelled() => Error::Cancelled,
            () = patience => Error::Timeout,
        };
        self.withdraw(why).await
    }

    /// Sends the offer, and all its pages. `Some`: the receiver refused it
    /// before it had them all. `writing`: whether a frame is on its way out.
    async fn propose(&mut self, writing: &AtomicBool) -> Result<Option<DeclineReason>, Error> {
        if self.pages.is_empty() {
            let offer = Message::Offer(self.offer.clone());
            writing.store(true, Ordering::Relaxed);
            return self.control.say(&offer).await.map(|()| None);
        }
        let mut index = 0;
        while let Some(range) = self.pages.get(index).cloned() {
            let (first, end) = (range.start as u64, range.end as u64);
            let page = Offer {
                transfer_id: self.offer.transfer_id.clone(),
                delivery_id: self.offer.delivery_id.clone().filter(|_| index == 0),
                auth: None,
                items: self.offer.items[range].to_vec(),
                manifest: self.offer.manifest.clone().filter(|_| index == 0),
                page_index: Some(index as u64),
                first_item: Some(first),
            };
            let exchange = async {
                writing.store(true, Ordering::Relaxed);
                self.control.say(&Message::Offer(page)).await?;
                writing.store(false, Ordering::Relaxed);
                self.control.hear_short().await
            };
            let heard = timeout(data_deadline(), exchange).await;
            let next = match heard.map_err(|_| Error::Timeout)?? {
                Message::ManifestAck(ack)
                    if ack.transfer_id == self.offer.transfer_id
                        && ack.page_index == index as u64
                        && (end..=self.offer.items.len() as u64).contains(&ack.next_item) =>
                {
                    ack.next_item
                }
                Message::Decline(d) if d.transfer_id.as_ref() == Some(&self.offer.transfer_id) => {
                    return Ok(Some(d.reason));
                }
                _ => return Err(Error::Unexpected),
            };
            // Past what the receiver has from an earlier attempt.
            index = self.pages.partition_point(|page| page.end as u64 <= next);
        }
        Ok(None)
    }

    /// The receiver's answer. A `progress` while a person decides is only
    /// advice.
    async fn answer(&mut self) -> Result<Answer, Error> {
        loop {
            match self.control.hear().await? {
                Message::Accept(accept) => {
                    if let Some(items) = self.accepted(accept)? {
                        return Ok(Answer::Accept(items));
                    }
                }
                Message::Complete(complete) if self.heard.accept.is_empty() => {
                    if let Some(results) = self.ended(complete)? {
                        return Ok(Answer::Complete(results));
                    }
                }
                Message::Decline(decline)
                    if self.heard.is_empty()
                        && decline.transfer_id.as_ref() == Some(&self.offer.transfer_id) =>
                {
                    return Ok(Answer::Declined(decline.reason));
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {}
                _ => return Err(Error::Unexpected),
            }
        }
    }

    /// Every accepted item, once all pages of `accept` are here.
    fn accepted(&mut self, accept: Accept) -> Result<Option<Vec<AcceptItem>>, Error> {
        if !self.heard.complete.is_empty() || accept.transfer_id != self.offer.transfer_id {
            return Err(WireError::Malformed.into());
        }
        if self.offer.manifest.is_none() {
            accept.check(&self.offer)?;
            return Ok(Some(accept.items));
        }
        let heard = &mut self.heard.accept;
        let page = accept.paging()?.ok_or(WireError::Malformed)?;
        let last = heard.add(&self.offer, &page, accept.items)?;
        Ok(last.then(|| std::mem::take(&mut heard.entries)))
    }

    /// The result of every item, once all pages of `complete` are here.
    fn ended(&mut self, complete: Complete) -> Result<Option<Vec<ItemResult>>, Error> {
        if complete.transfer_id != self.offer.transfer_id {
            return Err(WireError::Malformed.into());
        }
        if self.offer.manifest.is_none() {
            complete.check(&self.offer)?;
            return Ok(Some(complete.items));
        }
        let heard = &mut self.heard.complete;
        let page = complete.paging()?.ok_or(WireError::Malformed)?;
        let last = heard.add(&self.offer, &page, complete.items)?;
        Ok(last.then(|| std::mem::take(&mut heard.entries)))
    }

    async fn say_cancel(&mut self, reason: CancelReason) {
        let cancel = Message::Cancel(Cancel::new(&self.offer.transfer_id, reason));
        let said = self.control.say(&cancel);
        let _ = timeout(CROSSING, said).await;
    }

    /// Takes the offer back before it was answered (§6.7, rule 4).
    async fn withdraw(mut self, why: Error) -> SendReport {
        self.say_cancel(match why {
            Error::Timeout => CancelReason::Timeout,
            _ => CancelReason::UserCancelled,
        })
        .await;
        match timeout(CROSSING, self.answer()).await {
            // They crossed. No stream is opened, and the receiver still says
            // how each item ended.
            Ok(Ok(Answer::Accept(accept))) => {
                let mut ledger = self.ledger(&accept);
                ledger.cancelled = true;
                let results = async {
                    loop {
                        if let Some(results) = self.word().await? {
                            return Ok(results);
                        }
                    }
                };
                let heard = timeout(LAST_WORD, results).await;
                let error = match heard.unwrap_or(Err(Error::Timeout)) {
                    Ok(results) => {
                        ledger.results = results;
                        None
                    }
                    Err(error) => {
                        ledger.results = std::mem::take(&mut self.heard.complete.entries);
                        Some(error)
                    }
                };
                self.report(&ledger, error)
            }
            Ok(Ok(Answer::Complete(results))) => self.completed(results),
            _ => match why {
                Error::Cancelled => self.cancelled(),
                why => self.nothing_sent(SendEnd::NotDelivered, Some(why)),
            },
        }
    }

    /// The accepted items. A folder is over as soon as it is accepted.
    fn ledger(&self, accept: &[AcceptItem]) -> Ledger {
        let accepted = accept.iter().map(|want| want.id.clone());
        let mut whole: HashMap<_, _> = accepted.map(|id| (id, false)).collect();
        for item in &self.offer.items {
            if let Some(whole) = whole.get_mut(&item.id) {
                *whole = item.kind != ItemKind::File;
            }
        }
        Ledger {
            whole,
            ..Ledger::default()
        }
    }

    /// The receiver's next word on an accepted transfer: its results, or
    /// `None` for a cancel, which they follow. Safe to drop and call again.
    async fn word(&mut self) -> Result<Option<Vec<ItemResult>>, Error> {
        loop {
            match self.control.hear().await? {
                Message::Complete(complete) => {
                    if let Some(results) = self.ended(complete)? {
                        return Ok(Some(results));
                    }
                }
                Message::Cancel(cancel) if cancel.transfer_id == self.offer.transfer_id => {
                    return Ok(None);
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {}
                _ => return Err(Error::Unexpected),
            }
        }
    }

    /// Sends the accepted files until the receiver says how they ended.
    async fn stream(mut self, accept: &[AcceptItem]) -> SendReport {
        let mut ledger = self.ledger(accept);
        let items = &self.offer.items;
        let files = items.iter().enumerate();
        let files = files.filter(|(_, item)| item.kind == ItemKind::File);
        let files: HashMap<_, _> = files.map(|(at, item)| (&item.id, at)).collect();
        // In the order of `accept` (§6.4).
        let wanted = accept.iter();
        let wanted = wanted.filter_map(|want| Some((*files.get(&want.id)?, want)));
        let files: Vec<(usize, &AcceptItem)> = wanted.collect();
        let total = files.iter().map(|(at, want)| {
            let there = want.offset.unwrap_or(0);
            items[*at].size.map(|size| size.saturating_sub(there))
        });
        let total = total.sum::<Option<u64>>();
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let stop = Canceller::default();
        let slots = self.limits.max_concurrent_streams as usize;
        let transfer_id = self.offer.transfer_id.clone();
        // Each file starts only when its turn comes: there can be very many.
        let mut files = files.into_iter();
        let mut jobs = FuturesUnordered::new();
        let mut sending = true;
        let mut ended = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let deadline = sleep(LAST_WORD);
        tokio::pin!(deadline);
        let cancel = self.cancel.clone();
        let (conn, routes) = (self.conn, self.routes);
        let lost = lost(conn, self.ours, |path| routes.payload_on(path));
        tokio::pin!(lost);
        let error = loop {
            let stopping = ledger.cancelled;
            while !stopping && jobs.len() < slots {
                let Some((at, want)) = files.next() else {
                    break;
                };
                let item = self.offer.items[at].clone();
                let source = self.sources.get(&item.id).cloned();
                let (conn, stop, meter) = (self.conn, stop.token(), &meter);
                let transfer_id = &transfer_id;
                jobs.push(async move {
                    let sent =
                        send_file(conn, transfer_id, &item, want, source, &stop, meter).await;
                    (item.id, sent.is_ok())
                });
            }
            tokio::select! {
                biased;
                error = &mut lost => break Some(error),
                heard = self.word() => match heard {
                    Ok(Some(results)) => {
                        ledger.results = results;
                        break None;
                    }
                    Ok(None) if stopping => {}
                    Ok(None) => {
                        ledger.cancelled = true;
                        stop.cancel();
                        deadline.as_mut().reset(Instant::now() + LAST_WORD);
                    }
                    Err(error) => break Some(error),
                },
                done = jobs.next(), if sending => match done {
                    Some((id, sent)) => {
                        ended += 1;
                        ledger.whole.insert(id, sent);
                    }
                    None => {
                        sending = false;
                        self.events.emit(Event::AllSent);
                    }
                },
                () = cancel.cancelled(), if !stopping => {
                    ledger.cancelled = true;
                    stop.cancel();
                    self.say_cancel(CancelReason::UserCancelled).await;
                    deadline.as_mut().reset(Instant::now() + LAST_WORD);
                }
                () = &mut deadline, if stopping => break Some(Error::Timeout),
                _ = look.tick(), if !stopping => {
                    if quiet.at(meter.done() + ended) >= NO_CHANGE {
                        break Some(Error::Timeout);
                    }
                }
            }
        };
        // What is still open is reset (`Unfinished`).
        drop(jobs);
        if error.is_some() {
            // Of results in pages, those that came are known.
            ledger.results = std::mem::take(&mut self.heard.complete.entries);
        }
        self.report(&ledger, error)
    }

    fn completed(&self, results: Vec<ItemResult>) -> SendReport {
        let ledger = Ledger {
            results,
            ..Ledger::default()
        };
        self.report(&ledger, None)
    }

    /// What the receiver's results, and what was sent, prove about each item.
    fn report(&self, ledger: &Ledger, error: Option<Error>) -> SendReport {
        let results = ledger.results.iter().map(|r| (r.id.as_str(), r));
        let results: HashMap<_, _> = results.collect();
        let mut report = self.nothing_sent(SendEnd::NotDelivered, error);
        for (sent, item) in report.items.iter_mut().zip(&self.offer.items) {
            let known = Known {
                item,
                whole: ledger.whole.get(&item.id).copied(),
                result: results.get(item.id.as_str()).copied(),
                cancelled: ledger.cancelled,
                retry: self.retry,
            };
            sent.end = known.claim();
        }
        report.cancelled = ledger.cancelled;
        report
    }

    fn cancelled(&self) -> SendReport {
        let mut report = self.nothing_sent(SendEnd::Cancelled, None);
        report.cancelled = true;
        report
    }

    fn declined(&self, reason: DeclineReason) -> SendReport {
        let mut report = self.nothing_sent(SendEnd::NotDelivered, None);
        report.declined = Some(reason);
        report
    }

    fn nothing_sent(&self, end: SendEnd, error: Option<Error>) -> SendReport {
        let items = self.offer.items.iter().map(|item| Sent {
            id: item.id.clone(),
            path: Some(item.path.clone()),
            end,
        });
        SendReport {
            transfer_id: self.offer.transfer_id.clone(),
            delivery_id: self.offer.delivery().to_owned(),
            items: items.collect(),
            declined: None,
            cancelled: false,
            error,
            path: None,
        }
    }
}

/// A data stream that is reset when it is dropped before its end. A stream
/// that is just dropped looks finished to the receiver.
struct Unfinished(Option<SendStream>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(mut stream) = self.0.take() {
            let _ = stream.reset(Close::Done.into());
        }
    }
}

async fn send_file(
    conn: &Connection,
    transfer_id: &str,
    item: &Item,
    want: &AcceptItem,
    source: Option<Source>,
    stop: &control::Cancel,
    meter: &Meter,
) -> Result<(), NotSent> {
    let mut stream = Unfinished(None);
    let sending = async {
        let opened = conn.open_uni().await.map_err(|_| NotSent)?;
        let out = stream.0.insert(opened);
        let prefix = want.prefix_blake3.as_deref();
        let start = match &source {
            Some(source) => Start::find(source, want.offset.unwrap_or(0), prefix).await,
            None => Err(NotSent),
        };
        let offset = start.as_ref().map_or(0, |start| start.offset);
        let body_len = item.size.map(|size| size - offset);
        // Sent also for a source that failed: the receiver learns from a short
        // stream which file it will not get (§7.6).
        let header = DataHeader {
            mode: Mode::Whole,
            transfer_id: transfer_id.to_owned(),
            item_id: item.id.clone(),
            offset,
            body_len,
        };
        out.write_all(&header.encode()).await.map_err(|_| NotSent)?;
        let sent = match start {
            Ok(start) => {
                meter.resumed(offset);
                send_body(out, body_len, start, meter).await
            }
            Err(not_sent) => Err(not_sent),
        };
        // Also after a source that failed: ended, not reset.
        out.finish().map_err(|_| NotSent)?;
        sent
    };
    let sent = tokio::select! {
        biased;
        () = stop.cancelled() => return Err(NotSent),
        sent = sending => sent,
    };
    // Finished: dropping it now must not reset it.
    stream.0.take();
    sent
}

async fn send_body(
    out: &mut SendStream,
    size: Option<u64>,
    start: Start,
    meter: &Meter,
) -> Result<(), NotSent> {
    let (mut reader, mut hasher) = (start.reader, start.hasher);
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
        let len = chunk.len() as u64;
        sent += len;
        // The file grew since it was offered.
        if size.is_some_and(|size| sent > size) {
            return Err(NotSent);
        }
        hasher.update(&chunk);
        out.write_chunk(chunk.freeze()).await.map_err(|_| NotSent)?;
        meter.add(len);
    }
    if size.is_some_and(|size| sent != size) {
        return Err(NotSent);
    }
    let digest = Bytes::copy_from_slice(hasher.finalize().as_bytes());
    out.write_chunk(digest).await.map_err(|_| NotSent)
}
