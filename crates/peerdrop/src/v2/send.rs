//! The file sender's side of a transfer (§6.2, §7.2, §7.6), whoever
//! connected.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, SendStream};
use n0_future::time::{Instant, sleep, timeout};
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::AsyncReadExt;

use super::complete::Known;
use super::frame::{HASHING, NO_CHANGE, data_deadline};
use super::manifest;
use super::paging::Gathered;
use super::pieces;
use super::preview;
use super::progress::{Board, Told};
use super::ranges::{self, GroupRange, MAX_RANGES, RangeRequest, span};
use super::route::{Ours, Permissions, lost, why_closed};
use super::session::{Control, Quiet};
use super::{
    Accept, AcceptItem, Cancel, CancelReason, Close, Complete, DataHeader, FrameLimits, Item,
    ItemKind, Limits, Message, Mode, Negotiated, Offer, capability,
};
use super::{Pack, worth_packing};
use crate::control::{self, Canceller, Error, Event, Events, Halt, LAST_WORD, Meter, Stop};
use crate::send::{CHUNK, NotSent, SendEnd, SendReport, Sent, Source, Start};
use crate::wire::{DeclineReason, FailReason, ItemResult, WireError};

/// How long a withdrawn offer keeps its stream for an `accept` that was
/// already on its way (§6.7, rule 4).
pub(super) const CROSSING: Duration = Duration::from_secs(1);

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) control: &'a mut Control,
    pub(crate) offer: Offer,
    pub(crate) pages: Pages,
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
    /// The most bytes per second, over all streams.
    pub(crate) max_rate: Option<std::num::NonZeroU64>,
    pub(crate) cancel: control::Cancel,
    pub(crate) events: Events,
    pub(crate) heard: Heard,
    /// Told what the receiver takes, before any byte of it leaves. If it
    /// fails, nothing is sent.
    pub(crate) accepted: Option<OnAccept<'a>>,
    /// What the receiver may still see of pictures before it answers, in a
    /// fetch with `x-preview` (§11.5). `None`: a request is malformed.
    pub(crate) previews: Option<&'a preview::Budget>,
}

pub(crate) type OnAccept<'a> = Box<dyn FnOnce(&[AcceptItem]) -> Result<(), Error> + Send + 'a>;

/// Reuse the frame checked before sending. Paged offers are encoded on demand
/// because the receiver can skip pages saved during an earlier attempt (§6.5).
pub(crate) enum Pages {
    Single(Vec<u8>),
    Manifest(Vec<Range<usize>>),
}

pub(crate) fn pages(offer: &mut Offer, negotiated: &Negotiated) -> Result<Pages, Error> {
    let limits = negotiated.limits();
    match single_frame(offer, limits) {
        Err(Error::Invalid(_)) if negotiated.has(capability::PAGED_MANIFEST) => {
            manifest::paged(offer, limits).map(Pages::Manifest)
        }
        frame => frame.map(Pages::Single),
    }
}

/// Whether `offer` keeps to what the receiver told it can take (§4.5).
fn single_frame(offer: &Offer, limits: &Limits) -> Result<Vec<u8>, Error> {
    if offer.over_a_cap(limits) {
        return Err(Error::Declined(DeclineReason::TooLarge));
    }
    let frames = FrameLimits::of(limits);
    let most = limits.max_items_per_page;
    let reply_fits = || {
        // The longest answer, which has to fit too.
        let worst = offer.items.iter();
        let worst = worst.map(|i| ItemResult::failed(&i.id, FailReason::HashMismatch));
        let worst = Message::Complete(Complete::new(&offer.transfer_id, worst.collect()));
        worst.frame(frames).is_ok()
    };
    if offer.items.len() as u64 <= most
        && reply_fits()
        && let Ok(frame) = Message::Offer(offer.clone()).frame(frames)
    {
        return Ok(frame);
    }
    Err(Error::Invalid(format!(
        "more files than one transfer can list ({most}, fewer with long names): \
         send them in parts, or as one archive"
    )))
}

/// What the receiver said to the offer.
enum Answer {
    Accept(Vec<AcceptItem>),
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

/// Successful group intervals, by start. A later retry can fill a hole.
/// Nothing is dropped: a hole stays apart only around a group that was sent,
/// so this holds at most one entry per group (16 KiB) that went out.
#[derive(Default)]
struct Coverage(BTreeMap<u64, u64>);

impl Coverage {
    fn record(&mut self, (mut start, mut end): ranges::GroupRange) {
        // The one before may touch it; every other that does starts within it.
        let before = self.0.range(..start).next_back().map(|(&a, &b)| (a, b));
        if let Some((a, b)) = before.filter(|&(_, b)| b >= start) {
            self.0.remove(&a);
            (start, end) = (a, end.max(b));
        }
        while let Some((&a, &b)) = self.0.range(start..=end).next() {
            self.0.remove(&a);
            end = end.max(b);
        }
        self.0.insert(start, end);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.len() == 1 && self.0.get(&0) == Some(&ranges::groups(size))
    }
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
        let sizes = self.offer.items.iter().map(|i| (i.id.clone(), i.size));
        let mut told = Told::of(sizes);
        let mut until = Instant::now() + self.answer_within;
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
                    // Results without an `accept` are of an earlier attempt,
                    // and so are those that got lost.
                    Err(error) if !self.heard.complete.is_empty() => {
                        self.retry = true;
                        let ledger = Ledger {
                            results: std::mem::take(&mut self.heard.complete.entries),
                            ..Ledger::default()
                        };
                        return self.report(&ledger, Some(error));
                    }
                    Err(error) => return self.nothing_sent(SendEnd::NotDelivered, Some(error)),
                },
                () = cancel.cancelled() => break Error::Cancelled,
                () = patience => break Error::Timeout,
            }
        };
        self.withdraw(why).await
    }

    /// Sends the offer, and all its pages. `Some`: the receiver refused it
    /// before it had them all. `writing`: whether a frame is on its way out.
    async fn propose(&mut self, writing: &AtomicBool) -> Result<Option<DeclineReason>, Error> {
        let pages = match &mut self.pages {
            Pages::Single(frame) => {
                let frame = std::mem::take(frame);
                writing.store(true, Ordering::Relaxed);
                return self.control.say_offer(&frame).await.map(|()| None);
            }
            Pages::Manifest(pages) => pages,
        };
        let mut index = 0;
        while let Some(range) = pages.get(index).cloned() {
            let (first, end) = (range.start as u64, range.end as u64);
            let page = Offer {
                transfer_id: self.offer.transfer_id.clone(),
                delivery_id: self.offer.delivery_id.clone().filter(|_| index == 0),
                auth: self.offer.auth.clone().filter(|_| index == 0),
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
                        && (index == 0 || ack.next_item == end)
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
            index = pages.partition_point(|page| page.end as u64 <= next);
        }
        Ok(None)
    }

    async fn answered(mut self, answer: Answer) -> SendReport {
        match answer {
            Answer::Accept(accept) => {
                let accepted = self.accepted.take();
                if let Some(Err(error)) = accepted.map(|accepted| accepted(&accept)) {
                    return self.nothing_sent(SendEnd::NotDelivered, Some(error));
                }
                self.events.emit(Event::Accepted);
                self.stream(&accept).await
            }
            Answer::Complete(results) => self.completed(results),
            Answer::Declined(reason) => self.declined(reason),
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

    /// The receiver's answer, or `None` for a part of it, and for a `progress`,
    /// which is only advice.
    async fn answer(&mut self, told: &mut Told) -> Result<Option<Answer>, Error> {
        match self.control.hear().await? {
            Message::Accept(accept) => Ok(self.accepted(accept)?.map(Answer::Accept)),
            Message::Complete(complete) if self.heard.accept.is_empty() => {
                Ok(self.ended(complete)?.map(Answer::Complete))
            }
            Message::Decline(decline)
                if self.heard.is_empty()
                    && decline.transfer_id.as_ref() == Some(&self.offer.transfer_id) =>
            {
                Ok(Some(Answer::Declined(decline.reason)))
            }
            Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {
                told.hear(&progress);
                Ok(None)
            }
            Message::PreviewRequest(request)
                if self.previews.is_some()
                    && self.heard.is_empty()
                    && request.transfer_id == self.offer.transfer_id =>
            {
                self.preview(&request.items).await?;
                Ok(None)
            }
            _ => Err(Error::Unexpected),
        }
    }

    /// Answers each id with the file itself, if it is a small enough picture
    /// of this offer (§11.5).
    async fn preview(&mut self, ids: &[String]) -> Result<(), Error> {
        let Some(budget) = self.previews else {
            return Err(Error::Unexpected);
        };
        for id in ids {
            // Only a file of this offer, whatever is behind another kind.
            let mut items = self.offer.items.iter();
            let item = items.find(|i| i.id == *id && i.kind == ItemKind::File);
            let source = item.and_then(|_| self.sources.get(id));
            // Read again, so that a stream stays whole for the transfer, and
            // a token counts none of it.
            let rereads = source.filter(|source| source.rereads());
            let offered = item.map(|item| item.size.filter(|_| rereads.is_some()));
            let read = |most: usize| async move {
                let (Some(source), Some(item)) = (rereads, item) else {
                    return Err(std::io::ErrorKind::Unsupported.into());
                };
                source
                    .reread(item.size.unwrap_or(0), item.modified_ms, most)
                    .await
            };
            let tid = &self.offer.transfer_id;
            let answer = budget.answer(tid, id, offered, read).await;
            self.control.say(&Message::PreviewData(answer)).await?;
        }
        Ok(())
    }

    async fn say_cancel(&mut self, reason: CancelReason) {
        let cancel = Message::Cancel(Cancel::new(&self.offer.transfer_id, reason));
        let said = self.control.say(&cancel);
        let _ = timeout(CROSSING, said).await;
    }

    /// Takes the offer back before it was answered (§6.7, rule 4).
    async fn withdraw(mut self, why: Error) -> SendReport {
        // A preview may be half out: the end of the stream tells enough.
        if self.control.writing() {
            return match why {
                Error::Cancelled => self.cancelled(),
                why => self.nothing_sent(SendEnd::NotDelivered, Some(why)),
            };
        }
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
                let offered = super::pause::offered(&self.offer);
                let results = async {
                    loop {
                        let word = self.word(&mut Told::default(), &offered).await?;
                        if let Word::Ended(results) = word {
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

    /// The receiver's next word on an accepted transfer. Safe to drop and call
    /// again.
    async fn word(&mut self, told: &mut Told, offered: &HashSet<String>) -> Result<Word, Error> {
        loop {
            match self.control.hear().await? {
                Message::Complete(complete) => {
                    if let Some(results) = self.ended(complete)? {
                        return Ok(Word::Ended(results));
                    }
                }
                Message::Progress(progress) if progress.transfer_id == self.offer.transfer_id => {
                    told.hear(&progress);
                }
                Message::RangeRequest(more) if more.transfer_id == self.offer.transfer_id => {
                    return Ok(Word::Ranges(more));
                }
                stop => {
                    let stop = Stop::heard(stop, &self.offer.transfer_id, offered)?;
                    return Ok(Word::Stop(stop));
                }
            }
        }
    }

    /// Sends the accepted files until the receiver says how they ended.
    async fn stream(mut self, accept: &[AcceptItem]) -> SendReport {
        let mut ledger = self.ledger(accept);
        let offered = super::pause::offered(&self.offer);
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
            // The receiver says bit by bit which ranges it lacks.
            let size = items[*at].size.filter(|_| want.ranges.is_none());
            size.map(|size| size.saturating_sub(there))
        });
        let total = total.sum::<Option<u64>>();
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0)).paced(self.max_rate);
        // The streams of `stops` are reset. Without `pause` no message says why,
        // so the items of `skips` end like a source that fails (§7.6).
        let stops = ledger.stops.clone();
        let skips = ledger.skips.clone();
        let can_pause = self.control.has(capability::PAUSE);
        let packs = self.control.has(capability::X_COMPRESS_ZSTD);
        let board = Board::new(&self.offer.transfer_id);
        let mut told = Told::of(
            files
                .iter()
                .map(|(at, _)| (items[*at].id.clone(), items[*at].size)),
        );
        let slots = self.limits.max_concurrent_streams as usize;
        let transfer_id = self.offer.transfer_id.clone();
        // Files that go in ranges: how many are to be sent yet, and whether
        // all of those before were.
        let mut ranged: HashMap<String, (usize, usize, Coverage)> = HashMap::new();
        // Each file, or range of one, starts only when its turn comes: there
        // can be very many.
        let mut turns = Turns::default();
        for (at, want) in files {
            let Some(ranges) = &want.ranges else {
                let size = items[at].size.map(|size| size - want.offset.unwrap_or(0));
                turns.push((at, Some(want), None), size);
                continue;
            };
            for range in ranges {
                turns.push(
                    (at, None, Some(*range)),
                    items[at].size.map(|size| span(*range, size).1),
                );
            }
            ranged.insert(want.id.clone(), (at, ranges.len(), Coverage::default()));
        }
        let mut large = 0;
        let mut jobs = FuturesUnordered::new();
        let (mut sending, mut all_sent) = (true, false);
        let mut ended = 0;
        let mut seen = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let deadline = sleep(LAST_WORD);
        tokio::pin!(deadline);
        let cancel = self.cancel.clone();
        let routes = self.routes;
        let lost = lost(
            self.conn,
            self.ours,
            |path| routes.payload_on(path),
            can_pause.then_some(routes),
        );
        tokio::pin!(lost);
        let mut route_gone = false;
        let error = loop {
            let stopping = stops.halt();
            while stopping.is_none() && jobs.len() < slots {
                let Some(((at, want, range), small)) = turns.next(large, slots) else {
                    break;
                };
                large += usize::from(!small);
                let item = self.offer.items[at].clone();
                let source = self.sources.get(&item.id).cloned();
                let (conn, transfer_id) = (self.conn, &transfer_id);
                let way = Way {
                    stop: stops.token(),
                    skip: skips.token(),
                    meter: &meter,
                    board: &board,
                    packs,
                };
                jobs.push(async move {
                    let sent = match (range, want) {
                        (Some(range), _) => {
                            send_range(conn, transfer_id, &item, range, source, &way).await
                        }
                        (None, Some(want)) => {
                            send_file(conn, transfer_id, &item, want, source, &way).await
                        }
                        (None, None) => Err(NotSent),
                    };
                    way.board.ended(&item.id);
                    (item.id, range, sent.is_ok(), small)
                });
            }
            tokio::select! {
                biased;
                // Also while a stop waits for its results: losing control
                // then closes at once (§5.2 step 3).
                error = &mut lost, if !route_gone => {
                    route_gone = true;
                    if !matches!(error, Error::Paused) {
                        break Some(error);
                    }
                    // Its bytes have stopped already.
                    if stopping.is_some() {
                        continue;
                    }
                    let stop = Stop { halt: Halt::Pause(super::PauseReason::RoutePolicy), items: None };
                    stops.stop(stop.clone());
                    deadline.as_mut().reset(Instant::now() + LAST_WORD);
                    if !matches!(timeout(LAST_WORD, self.control.say_stop(&transfer_id, &stop)).await, Ok(Ok(_))) {
                        break Some(Error::Paused);
                    }
                }
                heard = self.word(&mut told, &offered) => match heard {
                    Ok(Word::Ended(results)) => {
                        ledger.results = results;
                        break None;
                    }
                    Ok(Word::Ranges(more)) => {
                        let Some((at, left, _)) = ranged.get_mut(&more.item_id) else {
                            break Some(Error::Unexpected);
                        };
                        // Twice what may be open: an end may still be on its way.
                        if !ranges::fit(&more.ranges, &self.offer.items[*at])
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
                        let size = self.offer.items[*at].size;
                        for range in more.ranges {
                            turns.push((*at, None, Some(range)), size.map(|size| span(range, size).1));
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
                    Some((id, part, mut sent, small)) => {
                        ended += 1;
                        large -= usize::from(!small);
                        if let (Some(range), Some((at, left, coverage))) = (part, ranged.get_mut(&id)) {
                            *left -= 1;
                            if sent {
                                coverage.record(range);
                            }
                            sent = *left == 0 && self.offer.items[*at].size.is_some_and(|size| coverage.whole(size));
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
                    let Some(stop) = stop.within(&offered).filter(|_| !late) else {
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
                    let changes = meter.done() + ended + board.changes();
                    if quiet.at(changes) >= NO_CHANGE {
                        break Some(Error::Timeout);
                    }
                }
            }
        };
        // What is still open is reset (`Unfinished`).
        drop(jobs);
        // The read may fail before `lost` hears of the close.
        let error = error.map(|error| why_closed(self.conn, self.ours, error));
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
                halt: (ledger.stops.halt_of(&item.id)).or_else(|| ledger.skips.halt_of(&item.id)),
                retry: self.retry,
            };
            sent.end = known.claim();
        }
        report.cancelled = ledger.stops.halt() == Some(Halt::Cancel);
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

/// Files and ranges of at most this many bytes may take the last free stream
/// ahead of larger ones, so that a few large files never hold every stream of
/// a transfer (§7).
const SMALL: u64 = 4 << 20;

/// What waits for a stream, in the order of `accept`, in two lines.
struct Turns<T> {
    small: VecDeque<(u64, T)>,
    large: VecDeque<(u64, T)>,
    pushed: u64,
}

impl<T> Default for Turns<T> {
    fn default() -> Self {
        Self {
            small: VecDeque::new(),
            large: VecDeque::new(),
            pushed: 0,
        }
    }
}

impl<T> Turns<T> {
    /// `size` is `None` when nobody knows it.
    fn push(&mut self, turn: T, size: Option<u64>) {
        let line = match size {
            Some(size) if size <= SMALL => &mut self.small,
            _ => &mut self.large,
        };
        line.push_back((self.pushed, turn));
        self.pushed += 1;
    }

    /// The next turn, and whether it is small, while `large` of `slots`
    /// streams carry large files.
    fn next(&mut self, large: usize, slots: usize) -> Option<(T, bool)> {
        let last_free = slots > 1 && large + 1 >= slots;
        let small_first = match (self.small.front(), self.large.front()) {
            (Some(_), None) => true,
            (Some(small), Some(larger)) => last_free || small.0 < larger.0,
            _ => false,
        };
        let line = if small_first {
            &mut self.small
        } else {
            &mut self.large
        };
        line.pop_front().map(|(_, turn)| (turn, small_first))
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
    /// Both peers listed `x-compress-zstd` (§11.6).
    packs: bool,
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
        // Its start tells whether it shrinks, and is sent first (§11.6).
        let mut first = bytes::BytesMut::new();
        let mut start = start;
        let mut pack = None;
        if let (Ok(source), Some(len), true) = (&mut start, body_len, way.packs)
            && super::packed::sample_name(&item.path)
        {
            let sample = len.min(super::packed::SAMPLE as u64) as usize;
            match read_up_to(&mut source.reader, &mut first, sample).await {
                Ok(()) if worth_packing(Some(&item.path), &first) => {
                    pack = Pack::new(len).ok();
                }
                Ok(()) => {}
                Err(not_sent) => start = Err(not_sent),
            }
        }
        // Sent also for a source that failed: the receiver learns from a short
        // stream which file it will not get (§7.6).
        let header = DataHeader {
            mode: Mode::Whole,
            zstd: pack.is_some(),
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
                    sent = send_body(out, body_len, start, (first, pack), meter) => sent,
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
            zstd: false,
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

/// Reads until `into` holds `len` bytes, or the source ends.
async fn read_up_to(
    reader: &mut crate::send::SourceReader,
    into: &mut bytes::BytesMut,
    len: usize,
) -> Result<(), NotSent> {
    into.reserve(len.saturating_sub(into.len()));
    while into.len() < len {
        if reader.read_buf(into).await.map_err(|_| NotSent)? == 0 {
            break;
        }
    }
    Ok(())
}

/// `first` is the start of the file, read already. With `pack`, the stream
/// carries one zstd frame of the file in place of its bytes (§11.6).
async fn send_body(
    out: &mut SendStream,
    size: Option<u64>,
    start: Start,
    (mut chunk, mut pack): (bytes::BytesMut, Option<Pack>),
    meter: &Meter,
) -> Result<(), NotSent> {
    let (mut reader, mut hasher) = (start.reader, start.hasher);
    let mut sent = 0u64;
    loop {
        // Even after the announced end, read once more to detect a growing file.
        // A trickle of small pipe writes can share one allocation in flight.
        let capacity = if size.is_none() && chunk.capacity() > 0 {
            chunk.capacity().min(CHUNK)
        } else {
            body_capacity(size, sent)
        };
        chunk.reserve(capacity.saturating_sub(chunk.len()));
        // A pipe or interactive producer can wait for the receiver before
        // it writes again. Forward the first available bytes immediately.
        let minimum = if size.is_none() || sent == 0 {
            1
        } else {
            capacity.min(CHUNK / 2)
        };
        read_up_to(&mut reader, &mut chunk, minimum).await?;
        if chunk.is_empty() {
            break;
        }
        // Coalesce already available fragments. If the next read is pending,
        // send what we have without waiting for the rest of the chunk.
        let goal = capacity.min(16 * 1024);
        if chunk.len() < goal {
            n0_future::future::poll_once(read_up_to(&mut reader, &mut chunk, goal))
                .await
                .transpose()?;
        }
        let len = chunk.len() as u64;
        sent += len;
        // The file grew since it was offered.
        if size.is_some_and(|size| sent > size) {
            return Err(NotSent);
        }
        hasher.update(&chunk);
        let wire = match &mut pack {
            Some(pack) => {
                let packed = pack.push(&chunk).map_err(|_| NotSent)?;
                chunk.clear();
                packed.into()
            }
            None => chunk.split().freeze(),
        };
        meter.write_as(out, wire, len).await.map_err(|_| NotSent)?;
    }
    if size.is_some_and(|size| sent != size) {
        return Err(NotSent);
    }
    if let Some(pack) = pack {
        let rest = pack.end().map_err(|_| NotSent)?;
        meter
            .write_as(out, rest.into(), 0)
            .await
            .map_err(|_| NotSent)?;
    }
    let digest = Bytes::copy_from_slice(hasher.finalize().as_bytes());
    out.write_chunk(digest).await.map_err(|_| NotSent)
}

fn body_capacity(size: Option<u64>, sent: u64) -> usize {
    size.map_or(CHUNK, |n| {
        n.saturating_sub(sent).clamp(1, CHUNK as u64) as usize
    })
}

#[test]
fn checked_offer_preserves_the_wire_bytes_and_negotiated_limits() {
    let item = serde_json::json!({"id":"a","kind":"file","size":1024,"path":"a.txt"});
    let offer = Offer::new(
        "t".into(),
        Some("d".into()),
        vec![serde_json::from_value(item).unwrap()],
    );
    let mut limits = Limits::OURS;
    let expected = Message::Offer(offer.clone())
        .frame(FrameLimits::of(&limits))
        .unwrap();
    assert_eq!(single_frame(&offer, &limits).unwrap(), expected);
    limits.max_list_bytes = (expected.len() - 5) as u64;
    assert!(matches!(
        single_frame(&offer, &limits),
        Err(Error::Invalid(_))
    ));
    limits = Limits::OURS;
    limits.max_file_bytes = Some(1023);
    assert!(matches!(
        single_frame(&offer, &limits),
        Err(Error::Declined(DeclineReason::TooLarge))
    ));
}

#[test]
fn small_bodies_reserve_only_the_remaining_bytes_and_still_check_eof() {
    assert_eq!(body_capacity(Some(1024), 0), 1024);
    assert_eq!(body_capacity(Some(1024), 1024), 1);
    assert_eq!(body_capacity(Some(0), 0), 1);
    assert_eq!(body_capacity(Some(u64::MAX), 0), CHUNK);
    assert_eq!(body_capacity(None, 0), CHUNK);
}

#[test]
fn a_last_group_and_repeated_groups_do_not_cover_a_gap() {
    let mut coverage = Coverage::default();
    let size = 4 * ranges::GROUP;
    for range in [(3, 4), (0, 2), (1, 2)] {
        coverage.record(range);
        assert!(!coverage.whole(size));
    }
    coverage.record((2, 3));
    assert!(coverage.whole(size));
}

#[test]
fn many_isolated_groups_still_add_up_to_a_whole_file() {
    let mut coverage = Coverage::default();
    let groups = 4 * MAX_RANGES as u64 + 2;
    let size = groups * ranges::GROUP;
    let (even, odd) = (0..groups).partition::<Vec<_>, _>(|g| g % 2 == 0);
    for g in even.into_iter().chain(odd) {
        assert!(!coverage.whole(size));
        coverage.record((g, g + 1));
    }
    assert!(coverage.whole(size));
}
