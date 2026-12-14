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
use super::frame::{HASHING, NO_CHANGE};
use super::pieces;
use super::progress::{Board, Told};
use super::ranges::{self, GroupRange, MAX_RANGES, RangeRequest, span};
use super::route::{Ours, Permissions, lost};
use super::session::{Control, Quiet};
use super::{
    Accept, AcceptItem, Cancel, CancelReason, Close, Complete, DataHeader, FrameLimits, Item,
    ItemKind, Limits, Message, Mode, Offer, capability,
};
use crate::control::{self, Canceller, Error, Event, Events, Halt, LAST_WORD, Meter, Stop};
use crate::send::{CHUNK, NotSent, SendEnd, SendReport, Sent, Source, Start};
use crate::wire::{DeclineReason, FailReason, ItemResult};

/// How long a withdrawn offer keeps its stream for an `accept` that was
/// already on its way (§6.7, rule 4).
pub(super) const CROSSING: Duration = Duration::from_secs(1);

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: Offer,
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

/// What the receiver says of an accepted transfer.
enum Word {
    Ended(Vec<ItemResult>),
    /// It stopped items, or all, and their results follow.
    Stop(Stop),
    Ranges(RangeRequest),
}

/// What became of the items so far.
#[derive(Default)]
struct Ledger {
    /// The accepted items, and whether each was sent whole.
    whole: HashMap<String, bool>,
    results: Vec<ItemResult>,
    /// What either side stopped, and what this side did on its own, as the
    /// receiver has no `pause`.
    stops: Canceller,
    skips: Canceller,
}

impl Run<'_> {
    /// Offers the items, sends what the receiver takes, and returns what is
    /// known of each item. The caller ends the connection.
    pub(crate) async fn go(mut self) -> SendReport {
        if let Err(error) = self.control.say(&Message::Offer(self.offer.clone())).await {
            return self.nothing_sent(SendEnd::NotDelivered, Some(error));
        }
        self.events.emit(Event::Offered);
        let sizes = self.offer.items.iter().map(|i| (i.id.clone(), i.size));
        let mut told = Told::of(sizes);
        let mut until = Instant::now() + self.answer_within;
        let cancel = self.cancel.clone();
        let why = loop {
            // What it has already may take the receiver longer to hash than a
            // person gets: that has a clock of its own (§3.4).
            let before = told.total();
            let patience = sleep(until.saturating_duration_since(Instant::now()));
            tokio::select! {
                biased;
                answer = self.answer(&mut told) => match answer {
                    Ok(Some(answer)) => return self.answered(answer).await,
                    Ok(None) if told.total() > before => {
                        until = until.max(Instant::now() + HASHING);
                    }
                    Ok(None) => {}
                    Err(error) => return self.nothing_sent(SendEnd::NotDelivered, Some(error)),
                },
                () = cancel.cancelled() => break Error::Cancelled,
                () = patience => break Error::Timeout,
            }
        };
        self.withdraw(why).await
    }

    async fn answered(self, answer: Answer) -> SendReport {
        match answer {
            Answer::Accept(accept) => {
                self.events.emit(Event::Accepted);
                self.stream(&accept).await
            }
            Answer::Complete(results) => self.completed(results),
            Answer::Declined(reason) => {
                let mut report = self.nothing_sent(SendEnd::NotDelivered, None);
                report.declined = Some(reason);
                report
            }
        }
    }

    /// The receiver's answer, or `None` for a `progress`, which is only advice.
    async fn answer(&mut self, told: &mut Told) -> Result<Option<Answer>, Error> {
        Ok(Some(match self.control.hear().await? {
            Message::Accept(accept) => {
                accept.check(&self.offer)?;
                Answer::Accept(accept)
            }
            Message::Complete(complete) => {
                complete.check(&self.offer)?;
                Answer::Complete(complete.items)
            }
            Message::Decline(decline)
                if decline.transfer_id.as_ref() == Some(&self.offer.transfer_id) =>
            {
                Answer::Declined(decline.reason)
            }
            Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {
                told.hear(&progress);
                return Ok(None);
            }
            _ => return Err(Error::Unexpected),
        }))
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
        let answer = async {
            loop {
                if let Some(answer) = self.answer(&mut Told::default()).await? {
                    return Ok::<_, Error>(answer);
                }
            }
        };
        match timeout(CROSSING, answer).await {
            // They crossed. No stream is opened, and the receiver still says
            // how each item ended.
            Ok(Ok(Answer::Accept(accept))) => {
                let mut ledger = self.ledger(&accept);
                ledger.stops.cancel();
                let results = async {
                    loop {
                        if let Word::Ended(results) = self.word(&mut Told::default()).await? {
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
    async fn word(&mut self, told: &mut Told) -> Result<Word, Error> {
        loop {
            match self.control.hear().await? {
                Message::Complete(complete) => {
                    complete.check(&self.offer)?;
                    return Ok(Word::Ended(complete.items));
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {
                    told.hear(&progress);
                }
                Message::RangeRequest(more) if more.transfer_id == self.offer.transfer_id => {
                    return Ok(Word::Ranges(more));
                }
                stop => return Ok(Word::Stop(Stop::heard(stop, &self.offer)?)),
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
        // The streams of `stops` are reset. Without `pause` no message says why,
        // so the items of `skips` end like a source that fails (§7.6).
        let stops = ledger.stops.clone();
        let skips = ledger.skips.clone();
        let can_pause = self.control.has(capability::PAUSE);
        let board = Board::new(&self.offer.transfer_id);
        let mut told = Told::of(files.iter().map(|(item, _)| (item.id.clone(), item.size)));
        let slots = Semaphore::new(self.limits.max_concurrent_streams as usize);
        let transfer_id = self.offer.transfer_id.clone();
        let mut jobs = FuturesUnordered::new();
        let (conn, sources) = (self.conn, std::mem::take(&mut self.sources));
        let job = |item: Item, want: AcceptItem, range: Option<GroupRange>| {
            let source = sources.get(&item.id).cloned();
            let (slots, transfer_id) = (&slots, &transfer_id);
            let way = Way {
                stop: stops.token(),
                skip: skips.token(),
                meter: &meter,
                board: &board,
            };
            async move {
                let _slot = slots.acquire().await;
                let sent = match range {
                    Some(range) => send_range(conn, transfer_id, &item, range, source, &way).await,
                    None => send_file(conn, transfer_id, &item, &want, source, &way).await,
                };
                way.board.ended(&item.id);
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
        let mut seen = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let deadline = sleep(LAST_WORD);
        tokio::pin!(deadline);
        let cancel = self.cancel.clone();
        let routes = self.routes;
        let lost = lost(conn, self.ours, |path| routes.payload_on(path));
        tokio::pin!(lost);
        let error = loop {
            let stopping = stops.halt();
            tokio::select! {
                biased;
                error = &mut lost => break Some(error),
                heard = self.word(&mut told) => match heard {
                    Ok(Word::Ended(results)) => {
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
                        // It crossed the word that stops this file.
                        if stops.halt_of(&more.item_id).is_some() {
                            continue;
                        }
                        *left += more.ranges.len();
                        ledger.whole.insert(more.item_id, false);
                        for range in more.ranges {
                            jobs.push(job(item.clone(), AcceptItem::default(), Some(range)));
                        }
                        sending = true;
                    }
                    Ok(Word::Stop(stop)) => {
                        if stop.items.is_none() && stopping.is_none() {
                            deadline.as_mut().reset(Instant::now() + LAST_WORD);
                        }
                        stops.stop(stop);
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
                stop = cancel.next(&mut seen), if stopping != Some(Halt::Cancel) => {
                    // Only a cancel still goes behind a pause of it all.
                    let late = stopping.is_some() && stop.halt != Halt::Cancel;
                    let Some(stop) = stop.within(&self.offer).filter(|_| !late) else {
                        continue;
                    };
                    let whole = stop.items.is_none();
                    if !can_pause && stop.halt != Halt::Cancel && whole {
                        stops.stop(stop);
                        break Some(Error::Paused);
                    }
                    if !can_pause && !whole {
                        skips.stop(stop);
                        continue;
                    }
                    if whole && stopping.is_none() {
                        deadline.as_mut().reset(Instant::now() + LAST_WORD);
                    }
                    stops.stop(stop.clone());
                    // A connection that is gone says so itself.
                    let said = self.control.say_stop(&transfer_id, &stop);
                    if timeout(LAST_WORD, said).await.is_err() {
                        break Some(Error::Timeout);
                    }
                }
                () = &mut deadline, if stopping.is_some() => break Some(Error::Timeout),
                _ = look.tick(), if stopping.is_none() => {
                    // A connection that is gone says so itself, after what it
                    // still brought.
                    if matches!(self.control.advise(&board).await, Err(Error::Timeout)) {
                        break Some(Error::Timeout);
                    }
                    let changes = meter.done() + ended + board.changes() + told.total();
                    if quiet.at(changes) >= NO_CHANGE {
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
                halt: (ledger.stops.halt_of(&item.id)).or_else(|| ledger.skips.halt_of(&item.id)),
                retry: self.retry,
            };
            sent.end = known.claim();
        }
        report.cancelled = ledger.stops.halt() == Some(Halt::Cancel);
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

/// What a file's stream listens to, and what hears of it.
struct Way<'a> {
    /// Resets it.
    stop: control::Cancel,
    /// Ends it early.
    skip: control::Cancel,
    meter: &'a Meter,
    board: &'a Board,
}

async fn send_file(
    conn: &Connection,
    transfer_id: &str,
    item: &Item,
    want: &AcceptItem,
    source: Option<Source>,
    way: &Way<'_>,
) -> Result<(), NotSent> {
    let meter = way.meter;
    let mut stream = Unfinished(None);
    let sending = async {
        let opened = conn.open_uni().await.map_err(|_| NotSent)?;
        let out = stream.0.insert(opened);
        let prefix = want.prefix_blake3.as_deref();
        let start = match &source {
            Some(source) => {
                let hashed = |n| way.board.hashed(&item.id, item.size.unwrap_or(n), n);
                tokio::select! {
                    biased;
                    () = way.skip.halted(&item.id) => Err(NotSent),
                    start = Start::find(source, want.offset.unwrap_or(0), prefix, &hashed) => start,
                }
            }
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
                tokio::select! {
                    biased;
                    () = way.skip.halted(&item.id) => Err(NotSent),
                    sent = send_body(out, body_len, start, meter) => sent,
                }
            }
            Err(not_sent) => Err(not_sent),
        };
        // Also after a source that failed: ended, not reset.
        out.finish().map_err(|_| NotSent)?;
        sent
    };
    let sent = tokio::select! {
        biased;
        () = way.stop.halted(&item.id) => return Err(NotSent),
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
    way: &Way<'_>,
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
            Ok(file) => tokio::select! {
                biased;
                () = way.skip.halted(&item.id) => Err(NotSent),
                sent = pieces::send(out, &*file, (root, size), range, way.meter) => sent,
            },
            Err(not_sent) => Err(not_sent),
        };
        // Also after a source that failed: ended, not reset (§7.6).
        out.finish().map_err(|_| NotSent)?;
        sent
    };
    let sent = tokio::select! {
        biased;
        () = way.stop.halted(&item.id) => return Err(NotSent),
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
