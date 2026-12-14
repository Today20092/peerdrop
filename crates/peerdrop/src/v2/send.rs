//! The file sender's side of a transfer (§6.2, §7.2, §7.6), whoever
//! connected.

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, SendStream};
use n0_future::time::{Instant, sleep, timeout};
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;

use super::complete::Known;
use super::frame::NO_CHANGE;
use super::pieces;
use super::ranges::{self, GroupRange, MAX_RANGES, RangeRequest, span};
use super::route::{Permissions, lost};
use super::session::{Control, Quiet};
use super::{
    Accept, AcceptItem, Cancel, CancelReason, Close, Complete, DataHeader, FrameLimits, Item,
    ItemKind, Limits, Message, Mode, Offer,
};
use crate::control::{self, Canceller, Error, Event, Events, LAST_WORD, Meter};
use crate::send::{CHUNK, NotSent, SendEnd, SendReport, Sent, Source, Start};
use crate::wire::{DeclineReason, FailReason, ItemResult};

/// How long a withdrawn offer keeps its stream for an `accept` that was
/// already on its way (§6.7, rule 4).
const CROSSING: Duration = Duration::from_secs(1);

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: Offer,
    pub(crate) sources: HashMap<String, Source>,
    /// What binds both peers.
    pub(crate) limits: Limits,
    /// What both policies allow.
    pub(crate) routes: Permissions,
    /// The receiver may know this delivery, so an item it leaves out may be
    /// there already.
    pub(crate) retry: bool,
    /// How long the receiver's person has to answer.
    pub(crate) answer_within: Duration,
    pub(crate) cancel: control::Cancel,
    pub(crate) events: Events,
}

/// Whether `offer` keeps to what the receiver told it can take (§4.5).
pub(crate) fn fits(offer: &Offer, limits: &Limits) -> Result<(), Error> {
    if offer.over_a_cap(limits) {
        return Err(Error::Declined(DeclineReason::TooLarge));
    }
    let frames = FrameLimits::of(limits);
    // The longest answer, which has to fit too.
    let worst = offer.items.iter();
    let worst = worst.map(|i| ItemResult::failed(&i.id, FailReason::HashMismatch));
    let worst = Message::Complete(Complete::new(&offer.transfer_id, worst.collect()));
    let most = limits.max_items_per_page;
    let fits = offer.items.len() as u64 <= most
        && Message::Offer(offer.clone()).frame(frames).is_ok()
        && worst.frame(frames).is_ok();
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
    Accept(Accept),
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

/// What the receiver said to an accepted transfer.
enum Word {
    Results(Vec<ItemResult>),
    /// The results follow.
    Cancelled,
    Ranges(RangeRequest),
}

impl Run<'_> {
    /// Offers the items, sends what the receiver takes, and returns what is
    /// known of each item. The caller ends the connection.
    pub(crate) async fn go(mut self) -> SendReport {
        if let Err(error) = self.control.say(&Message::Offer(self.offer.clone())).await {
            return self.nothing_sent(SendEnd::NotDelivered, Some(error));
        }
        self.events.emit(Event::Offered);
        let patience = sleep(self.answer_within);
        let cancel = self.cancel.clone();
        let why = tokio::select! {
            biased;
            answer = self.answer() => return match answer {
                Ok(Answer::Accept(accept)) => {
                    self.events.emit(Event::Accepted);
                    self.stream(&accept).await
                }
                Ok(Answer::Complete(results)) => self.completed(results),
                Ok(Answer::Declined(reason)) => {
                    let mut report = self.nothing_sent(SendEnd::NotDelivered, None);
                    report.declined = Some(reason);
                    report
                }
                Err(error) => self.nothing_sent(SendEnd::NotDelivered, Some(error)),
            },
            () = cancel.cancelled() => Error::Cancelled,
            () = patience => Error::Timeout,
        };
        self.withdraw(why).await
    }

    /// The receiver's answer. A `progress` while a person decides is only
    /// advice.
    async fn answer(&mut self) -> Result<Answer, Error> {
        loop {
            match self.control.hear().await? {
                Message::Accept(accept) => {
                    accept.check(&self.offer)?;
                    return Ok(Answer::Accept(accept));
                }
                Message::Complete(complete) => {
                    complete.check(&self.offer)?;
                    return Ok(Answer::Complete(complete.items));
                }
                Message::Decline(decline)
                    if decline.transfer_id.as_ref() == Some(&self.offer.transfer_id) =>
                {
                    return Ok(Answer::Declined(decline.reason));
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {}
                _ => return Err(Error::Unexpected),
            }
        }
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
                        if let Word::Results(results) = self.word().await? {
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
                    Err(error) => Some(error),
                };
                self.report(&ledger, error)
            }
            Ok(Ok(Answer::Complete(results))) => self.completed(results),
            _ => match why {
                Error::Cancelled => {
                    let mut report = self.nothing_sent(SendEnd::Cancelled, None);
                    report.cancelled = true;
                    report
                }
                why => self.nothing_sent(SendEnd::NotDelivered, Some(why)),
            },
        }
    }

    /// The accepted items. A folder is over as soon as it is accepted.
    fn ledger(&self, accept: &Accept) -> Ledger {
        let accepted = accept.items.iter().map(|want| want.id.clone());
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

    /// The receiver's next word on an accepted transfer. Safe to drop and call
    /// again.
    async fn word(&mut self) -> Result<Word, Error> {
        loop {
            match self.control.hear().await? {
                Message::Complete(complete) => {
                    complete.check(&self.offer)?;
                    return Ok(Word::Results(complete.items));
                }
                Message::Cancel(cancel) if cancel.transfer_id == self.offer.transfer_id => {
                    return Ok(Word::Cancelled);
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {}
                Message::RangeRequest(more) if more.transfer_id == self.offer.transfer_id => {
                    return Ok(Word::Ranges(more));
                }
                _ => return Err(Error::Unexpected),
            }
        }
    }

    /// Sends the accepted files until the receiver says how they ended.
    async fn stream(mut self, accept: &Accept) -> SendReport {
        let mut ledger = self.ledger(accept);
        let items: HashMap<_, _> = self.offer.items.iter().map(|i| (&i.id, i)).collect();
        // In the order of `accept` (§6.4).
        let wanted = accept.items.iter();
        let wanted = wanted.filter_map(|want| Some(((*items.get(&want.id)?).clone(), want)));
        let files: Vec<(Item, &AcceptItem)> = wanted
            .filter(|(item, _)| item.kind == ItemKind::File)
            .collect();
        let total = files.iter().map(|(item, want)| {
            let there = want.offset.unwrap_or(0);
            // The receiver says bit by bit which ranges it lacks.
            let size = item.size.filter(|_| want.ranges.is_none());
            size.map(|size| size.saturating_sub(there))
        });
        let total = total.sum::<Option<u64>>();
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let stop = Canceller::default();
        let slots = Semaphore::new(self.limits.max_concurrent_streams as usize);
        let transfer_id = self.offer.transfer_id.clone();
        let mut jobs = FuturesUnordered::new();
        let (conn, sources) = (self.conn, std::mem::take(&mut self.sources));
        let job = |item: Item, want: AcceptItem, range: Option<GroupRange>| {
            let source = sources.get(&item.id).cloned();
            let (stop, slots, meter) = (stop.token(), &slots, &meter);
            let transfer_id = &transfer_id;
            async move {
                let _slot = slots.acquire().await;
                let sent = match range {
                    Some(range) => {
                        send_range(conn, transfer_id, &item, range, source, &stop, meter).await
                    }
                    None => send_file(conn, transfer_id, &item, &want, source, &stop, meter).await,
                };
                (item.id, range.is_some(), sent.is_ok())
            }
        };
        // Files that go in ranges: how many are to be sent yet, and whether
        // all of those before were.
        let mut ranged: HashMap<String, (Item, usize, bool)> = HashMap::new();
        for (item, want) in files {
            let Some(ranges) = &want.ranges else {
                jobs.push(job(item, want.clone(), None));
                continue;
            };
            for range in ranges {
                jobs.push(job(item.clone(), AcceptItem::default(), Some(*range)));
            }
            ranged.insert(item.id.clone(), (item, ranges.len(), true));
        }
        let (mut sending, mut all_sent) = (true, false);
        let mut ended = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let deadline = sleep(LAST_WORD);
        tokio::pin!(deadline);
        let cancel = self.cancel.clone();
        let routes = self.routes;
        let lost = lost(conn, |path| routes.payload_on(path));
        tokio::pin!(lost);
        let error = loop {
            let stopping = ledger.cancelled;
            tokio::select! {
                biased;
                error = &mut lost => break Some(error),
                heard = self.word() => match heard {
                    Ok(Word::Results(results)) => {
                        ledger.results = results;
                        break None;
                    }
                    Ok(Word::Ranges(more)) => {
                        let Some((item, left, _)) = ranged.get_mut(&more.item_id) else {
                            break Some(Error::Unexpected);
                        };
                        // Twice what may be open: an end may still be on its way.
                        if !ranges::fit(&more.ranges, item)
                            || *left + more.ranges.len() > 2 * MAX_RANGES
                        {
                            break Some(Error::Unexpected);
                        }
                        if stopping {
                            continue;
                        }
                        *left += more.ranges.len();
                        ledger.whole.insert(more.item_id, false);
                        for range in more.ranges {
                            jobs.push(job(item.clone(), AcceptItem::default(), Some(range)));
                        }
                        sending = true;
                    }
                    Ok(Word::Cancelled) if stopping => {}
                    Ok(Word::Cancelled) => {
                        ledger.cancelled = true;
                        stop.cancel();
                        deadline.as_mut().reset(Instant::now() + LAST_WORD);
                    }
                    Err(error) => break Some(error),
                },
                done = jobs.next(), if sending => match done {
                    Some((id, part, mut sent)) => {
                        ended += 1;
                        if let Some((_, left, good)) = ranged.get_mut(&id).filter(|_| part) {
                            *left -= 1;
                            // The receiver asks again for a range that failed.
                            *good = sent || *left > 0;
                            sent = *left == 0 && *good;
                        }
                        ledger.whole.insert(id, sent);
                    }
                    None => {
                        sending = false;
                        if !std::mem::replace(&mut all_sent, true) {
                            self.events.emit(Event::AllSent);
                        }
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

/// Sends one range of a file that was accepted with ranges (§7.5).
async fn send_range(
    conn: &Connection,
    transfer_id: &str,
    item: &Item,
    range: GroupRange,
    source: Option<Source>,
    stop: &control::Cancel,
    meter: &Meter,
) -> Result<(), NotSent> {
    let size = item.size.ok_or(NotSent)?;
    let root = ranges::root(item.blake3.as_deref()).ok_or(NotSent)?;
    let mut stream = Unfinished(None);
    let sending = async {
        let (offset, body_len) = span(range, size);
        let header = DataHeader {
            mode: Mode::Range,
            transfer_id: transfer_id.to_owned(),
            item_id: item.id.clone(),
            offset,
            body_len: Some(body_len),
        };
        let opened = conn.open_uni().await.map_err(|_| NotSent)?;
        let out = stream.0.insert(opened);
        out.write_all(&header.encode()).await.map_err(|_| NotSent)?;
        let file = match &source {
            Some(source) => source.parts().await.map_err(|_| NotSent),
            None => Err(NotSent),
        };
        let sent = match file {
            Ok(file) => pieces::send(out, &*file, (root, size), range, meter).await,
            Err(not_sent) => Err(not_sent),
        };
        // Also after a source that failed: ended, not reset (§7.6).
        out.finish().map_err(|_| NotSent)?;
        sent
    };
    let sent = tokio::select! {
        biased;
        () = stop.cancelled() => return Err(NotSent),
        sent = sending => sent,
    };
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
