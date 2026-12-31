//! The file sender's side of a transfer (§6.2, §7.2, §7.6), whoever
//! connected.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::connection::SendStream;
use bytes::Bytes;

use crate::connection::Connection;
use n0_future::time::{Instant, sleep, timeout};
use n0_future::{FuturesUnordered, StreamExt};
use tokio::io::AsyncReadExt;

use super::Pack;
use super::batch;
use super::complete::Known;
use super::frame::{HASHING, NO_CHANGE, data_deadline};
use super::manifest;
use super::paging::Gathered;
use super::persistent::{lanes, round_trip};
use super::pieces;
use super::preview;
use super::progress::{Board, Told};
use super::ranges::{self, GroupRange, MAX_RANGES, RangeRequest, span};
use super::route::{Ours, Permissions, lost, why_closed};
use super::session::{Control, Quiet};
#[cfg(feature = "unstable-striped")]
use super::striped::{self, PrepOutcome, StripeRetry, StripeSpan};
#[cfg(not(target_family = "wasm"))]
use super::worth_packing;
use super::{
    Accept, AcceptItem, Auth, Cancel, CancelReason, Close, Complete, DataHeader, FrameLimits, Item,
    ItemKind, Limits, Message, Mode, Negotiated, Offer, capability,
};
use crate::control::{self, Canceller, Error, Event, Events, Halt, LAST_WORD, Meter, Stop};
use crate::send::{CHUNK, NotSent, SendEnd, SendReport, Sent, Source, Start};
use crate::wire::{DeclineReason, FailReason, ItemResult, Status, WireError};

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
    let paged = offer.hold_id.is_none() && negotiated.has(capability::PAGED_MANIFEST);
    // It binds an offer in one frame too (§4.5), and `paged` refuses the offer.
    if paged && offer.items.len() as u64 > limits.max_total_items {
        return manifest::paged(offer, limits).map(Pages::Manifest);
    }
    match single_frame(offer, limits) {
        Err(Error::Invalid(_)) if paged => manifest::paged(offer, limits).map(Pages::Manifest),
        frame => frame.map(Pages::Single),
    }
}

/// Borrowed wire shape of [`Offer`] so single and paged offers frame without
/// cloning their item vectors.
#[derive(serde::Serialize)]
struct OfferPage<'a> {
    transfer_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery_id: Option<&'a str>,
    #[serde(rename = "x-peerdrop-hold", skip_serializing_if = "Option::is_none")]
    hold_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth: Option<&'a Auth>,
    items: &'a [Item],
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest: Option<&'a manifest::Manifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_item: Option<u64>,
}

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BorrowedOffer<'a> {
    Offer(OfferPage<'a>),
}

/// Serializes `page` into `frame` with its 4-byte length prefix, checking
/// `limits.list` without cloning any items.
fn frame_offer_into(
    page: &OfferPage<'_>,
    limits: FrameLimits,
    frame: &mut Vec<u8>,
) -> Result<(), WireError> {
    frame.clear();
    frame.resize(4, 0);
    serde_json::to_writer(&mut *frame, &BorrowedOffer::Offer(OfferPage { ..*page }))
        .map_err(|_| WireError::Malformed)?;
    let len = frame.len() - 4;
    if len > limits.list {
        return Err(WireError::TooLong(len));
    }
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(())
}

/// Whether the worst-case single-frame `complete` reply for `offer` fits inside
/// `frames.list`, measured without allocating a fake result vector.
fn reply_fits(offer: &Offer, frames: FrameLimits) -> bool {
    #[derive(serde::Serialize)]
    struct WorstResult<'a> {
        id: &'a str,
        status: Status,
        reason: FailReason,
    }

    struct WorstItems<'a>(&'a [Item]);

    impl serde::Serialize for WorstItems<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq;
            let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
            for item in self.0 {
                seq.serialize_element(&WorstResult {
                    id: &item.id,
                    status: Status::Failed,
                    reason: FailReason::HashMismatch,
                })?;
            }
            seq.end()
        }
    }

    #[derive(serde::Serialize)]
    struct WorstComplete<'a> {
        transfer_id: &'a str,
        items: WorstItems<'a>,
    }

    #[derive(serde::Serialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum BorrowedComplete<'a> {
        Complete(WorstComplete<'a>),
    }

    let mut count = super::manifest::Length(0);
    let msg = BorrowedComplete::Complete(WorstComplete {
        transfer_id: &offer.transfer_id,
        items: WorstItems(&offer.items),
    });
    serde_json::to_writer(&mut count, &msg).is_ok() && count.0 <= frames.list
}

/// Whether `offer` keeps to what the receiver told it can take (§4.5).
fn single_frame(offer: &Offer, limits: &Limits) -> Result<Vec<u8>, Error> {
    if offer.over_a_cap(limits) {
        return Err(Error::Declined(DeclineReason::TooLarge));
    }
    let most = limits.max_items_per_page;
    let too_many = || {
        Error::Invalid(format!(
            "more files than one transfer can list ({most}, fewer with long names): \
             send them in parts, or as one archive"
        ))
    };
    // Reject over-limit offers before sizing replies or framing any items.
    if offer.items.len() as u64 > most {
        return Err(too_many());
    }
    let frames = FrameLimits::of(limits);
    if !reply_fits(offer, frames) {
        return Err(too_many());
    }
    let page = OfferPage {
        transfer_id: &offer.transfer_id,
        delivery_id: offer.delivery_id.as_deref(),
        hold_id: offer.hold_id.as_deref(),
        auth: offer.auth.as_ref(),
        items: &offer.items,
        manifest: offer.manifest.as_ref(),
        page_index: offer.page_index,
        first_item: offer.first_item,
    };
    let mut frame = Vec::new();
    match frame_offer_into(&page, frames, &mut frame) {
        Ok(()) => Ok(frame),
        Err(_) => Err(too_many()),
    }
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
    #[cfg(feature = "unstable-striped")]
    StripeRetry(StripeRetry),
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

    fn bytes(&self, size: u64) -> u64 {
        self.0.iter().map(|(&a, &b)| span((a, b), size).1).sum()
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
        let frames = FrameLimits::of(&self.limits);
        let tid = &self.offer.transfer_id;
        let total = self.offer.items.len() as u64;
        let mut frame = Vec::new();

        // Page 0 is strictly stop-and-wait (§6.5): wait for its `manifest_ack`
        // (or `decline`) before sending any later page.
        let Some(first_range) = pages.first().cloned() else {
            return Ok(None);
        };
        let first_end = first_range.end as u64;
        let page0 = OfferPage {
            transfer_id: tid,
            delivery_id: self.offer.delivery_id.as_deref(),
            hold_id: None,
            auth: self.offer.auth.as_ref(),
            items: &self.offer.items[first_range],
            manifest: self.offer.manifest.as_ref(),
            page_index: Some(0),
            first_item: Some(0),
        };
        frame_offer_into(&page0, frames, &mut frame)?;
        let exchange0 = async {
            writing.store(true, Ordering::Relaxed);
            self.control.say_offer(&frame).await?;
            writing.store(false, Ordering::Relaxed);
            self.control.hear_short().await
        };
        let heard0 = timeout(data_deadline(), exchange0).await;
        let next = match heard0.map_err(|_| Error::Timeout)?? {
            Message::ManifestAck(ack)
                if ack.transfer_id == *tid
                    && ack.page_index == 0
                    && (first_end..=total).contains(&ack.next_item) =>
            {
                ack.next_item
            }
            Message::Decline(d) if d.transfer_id.as_deref() == Some(tid.as_str()) => {
                return Ok(Some(d.reason));
            }
            _ => return Err(Error::Unexpected),
        };
        // Past what the receiver has from an earlier attempt.
        let mut next_send = pages.partition_point(|page| page.end as u64 <= next);
        if next_send >= pages.len() {
            return Ok(None);
        }

        // Pages 1..N pipeline up to `PIPELINE_WINDOW` unacknowledged pages in
        // strictly ascending `page_index` order (§6.5).
        let window = manifest::PIPELINE_WINDOW.max(1);
        let (mut writer, mut reader) = self.control.split_mut();
        let mut in_flight: VecDeque<(u64, u64)> = VecDeque::with_capacity(window);
        let mut out_pos = frame.len();
        let mut write_error: Option<Error> = None;
        let deadline = sleep(data_deadline());
        tokio::pin!(deadline);

        while next_send < pages.len() || out_pos < frame.len() || !in_flight.is_empty() {
            if write_error.is_none()
                && out_pos == frame.len()
                && next_send < pages.len()
                && in_flight.len() < window
            {
                let range = pages[next_send].clone();
                let (first, end) = (range.start as u64, range.end as u64);
                let page = OfferPage {
                    transfer_id: tid,
                    delivery_id: None,
                    hold_id: None,
                    auth: None,
                    items: &self.offer.items[range],
                    manifest: None,
                    page_index: Some(next_send as u64),
                    first_item: Some(first),
                };
                frame_offer_into(&page, frames, &mut frame)?;
                writer.check_offer(&frame)?;
                out_pos = 0;
                in_flight.push_back((next_send as u64, end));
                next_send += 1;
            }

            let sending = write_error.is_none() && out_pos < frame.len();
            let reading = !in_flight.is_empty();
            tokio::select! {
                biased;
                heard = reader.hear_short(), if reading => {
                    match heard {
                        Ok(Message::ManifestAck(ack)) => {
                            let Some((expected_page, expected_end)) = in_flight.pop_front() else {
                                return Err(Error::Unexpected);
                            };
                            if ack.transfer_id != *tid
                                || ack.page_index != expected_page
                                || ack.next_item != expected_end
                            {
                                return Err(Error::Unexpected);
                            }
                            deadline.as_mut().reset(Instant::now() + data_deadline());
                        }
                        Ok(Message::Decline(d))
                            if d.transfer_id.as_deref() == Some(tid.as_str()) =>
                        {
                            return Ok(Some(d.reason));
                        }
                        Ok(_) => return Err(Error::Unexpected),
                        Err(error) => return Err(write_error.unwrap_or(error)),
                    }
                }
                wrote = writer.write_some(&frame[out_pos..]), if sending => {
                    match wrote {
                        Ok(n) => {
                            out_pos += n;
                            let partial = out_pos < frame.len();
                            writing.store(partial, Ordering::Relaxed);
                            writer.set_writing(partial);
                            if !partial {
                                deadline.as_mut().reset(Instant::now() + data_deadline());
                            }
                        }
                        Err(error) => {
                            // The receiver may have sent `decline` and closed
                            // the stream while pipelined pages were in flight:
                            // drain any pending `decline` briefly before
                            // reporting the write error.
                            let partial = out_pos > 0 && out_pos < frame.len();
                            writing.store(partial, Ordering::Relaxed);
                            writer.set_writing(partial);
                            out_pos = frame.len();
                            next_send = pages.len();
                            write_error = Some(error);
                            deadline.as_mut().reset(Instant::now() + CROSSING);
                        }
                    }
                }
                () = &mut deadline => return Err(write_error.unwrap_or(Error::Timeout)),
            }
        }
        match write_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }

    async fn answered(mut self, answer: Answer) -> SendReport {
        match answer {
            Answer::Accept(accept) => {
                let accepted = self.accepted.take();
                if let Some(Err(error)) = accepted.map(|accepted| accepted(&accept)) {
                    return self.nothing_sent(SendEnd::NotDelivered, Some(error));
                }
                self.events.emit(Event::Accepted);
                self.stream(accept).await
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
            if self.offer.hold_id.is_some() && accept.items.iter().any(|i| i.ranges.is_some()) {
                return Err(WireError::Malformed.into());
            }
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
                #[cfg(feature = "unstable-striped")]
                Message::StripeRetry(retry) if retry.transfer_id == self.offer.transfer_id => {
                    return Ok(Word::StripeRetry(retry));
                }
                stop => {
                    let stop = Stop::heard(stop, &self.offer.transfer_id, offered)?;
                    return Ok(Word::Stop(stop));
                }
            }
        }
    }

    /// Sends the accepted files until the receiver says how they ended.
    async fn stream(mut self, accept: Vec<AcceptItem>) -> SendReport {
        let mut ledger = self.ledger(&accept);
        let offered = super::pause::offered(&self.offer);
        let items = &self.offer.items;
        let files = items.iter().enumerate();
        let files = files.filter(|(_, item)| item.kind == ItemKind::File);
        let files: HashMap<_, _> = files.map(|(at, item)| (&item.id, at)).collect();
        // In the order of `accept` (§6.4).
        let wanted = accept.into_iter();
        let wanted = wanted.filter_map(|want| Some((*files.get(&want.id)?, want)));
        let files: Vec<(usize, AcceptItem)> = wanted.collect();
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
        let packs = self.offer.hold_id.is_none() && self.control.has(capability::X_COMPRESS_ZSTD);
        let use_batch = self.offer.hold_id.is_none() && self.control.has(capability::X_SMALL_BATCH);
        #[cfg(feature = "unstable-striped")]
        let use_striped =
            self.offer.hold_id.is_none() && self.control.has(capability::X_STRIPED) && !packs;
        let board = Board::new(&self.offer.transfer_id);
        let mut told = Told::of(
            files
                .iter()
                .map(|(at, _)| (items[*at].id.clone(), items[*at].size)),
        );
        let round_trip = round_trip(self.conn);
        let slots = lanes(round_trip, self.limits.max_concurrent_streams);
        let transfer_id = self.offer.transfer_id.clone();
        // Files that go in ranges: how many are to be sent yet, and whether
        // all of those before were.
        let mut ranged: HashMap<String, (usize, usize, Coverage)> = HashMap::new();
        #[cfg(feature = "unstable-striped")]
        let mut striped_states: HashMap<String, striped::SendState> = HashMap::new();
        #[cfg(feature = "unstable-striped")]
        let mut stripe_preps: HashSet<String> = HashSet::new();
        // Each file, batch, or range of one starts only when its turn comes:
        // there can be very many.
        let mut turns = Turns::default();
        let mut batchable: Vec<(usize, AcceptItem)> = Vec::new();
        #[cfg(feature = "unstable-striped")]
        let mut stripe_candidates: Vec<(usize, AcceptItem)> = Vec::new();
        for (at, want) in files {
            if let Some(ranges) = want.ranges {
                for range in &ranges {
                    turns.push(
                        Turn::Range(at, *range),
                        items[at].size.map(|size| span(*range, size).1),
                    );
                }
                ranged.insert(want.id, (at, ranges.len(), Coverage::default()));
                continue;
            }
            if use_batch && batch::eligible_send(&items[at], &want) {
                batchable.push((at, want));
                continue;
            }
            #[cfg(feature = "unstable-striped")]
            if use_striped && slots > 1 && striped::can_stripe_send(&items[at], &want) {
                stripe_candidates.push((at, want));
                continue;
            }
            let size = items[at].size.map(|size| size - want.offset.unwrap_or(0));
            turns.push(Turn::File(at, want), size);
        }
        #[cfg(feature = "unstable-striped")]
        if stripe_candidates.len() < slots {
            for (at, want) in stripe_candidates {
                stripe_preps.insert(items[at].id.clone());
                turns.push(Turn::StripePrep(at, want), Some(0));
            }
        } else {
            for (at, want) in stripe_candidates {
                let size = items[at].size.map(|size| size - want.offset.unwrap_or(0));
                turns.push(Turn::File(at, want), size);
            }
        }
        if batchable.len() >= 2 {
            let indices: Vec<usize> = batchable.into_iter().map(|(at, _)| at).collect();
            for (batch_idx, (chunk, bytes)) in
                batch::partition(indices, |&at| items[at].size.unwrap_or(0))
                    .into_iter()
                    .enumerate()
            {
                turns.push(
                    Turn::Batch(format!("batch-{batch_idx}"), chunk),
                    Some(bytes),
                );
            }
        } else {
            for (at, want) in batchable {
                let size = items[at].size.map(|size| size - want.offset.unwrap_or(0));
                turns.push(Turn::File(at, want), size);
            }
        }
        let (mut files, mut ranges, mut batches) = (0, 0, 0);
        for (_, turn) in turns.small.iter().chain(&turns.large) {
            match turn {
                Turn::File(..) => files += 1,
                #[cfg(feature = "unstable-striped")]
                Turn::StripePrep(..) | Turn::Stripe { .. } => files += 1,
                Turn::Range(..) => ranges += 1,
                Turn::Batch(..) => batches += 1,
            }
        }
        self.events.emit(Event::Planned {
            round_trip,
            streams: slots,
            files,
            ranges,
            batches,
            compress: packs,
        });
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
                let Some((turn, small)) = turns.next(large, slots) else {
                    break;
                };
                large += usize::from(!small);
                let (conn, transfer_id) = (self.conn, &transfer_id);
                let way = Way {
                    stop: stops.token(),
                    skip: skips.token(),
                    meter: &meter,
                    board: &board,
                    packs,
                };
                let job = match turn {
                    Turn::File(at, want) => {
                        let item = self.offer.items[at].clone();
                        let source = self.sources.get(&item.id).cloned();
                        Job::File(item, want, source)
                    }
                    Turn::Range(at, range) => {
                        let item = self.offer.items[at].clone();
                        let source = self.sources.get(&item.id).cloned();
                        Job::Range(item, range, source)
                    }
                    Turn::Batch(batch_id, chunk) => {
                        let entries = chunk
                            .into_iter()
                            .map(|at| {
                                let item = self.offer.items[at].clone();
                                let source = self.sources.get(&item.id).cloned();
                                (item, source)
                            })
                            .collect();
                        Job::Batch(batch_id, entries)
                    }
                    #[cfg(feature = "unstable-striped")]
                    Turn::StripePrep(at, want) => {
                        let item = self.offer.items[at].clone();
                        let source = self.sources.get(&item.id).cloned();
                        Job::StripePrep(at, item, want, source)
                    }
                    #[cfg(feature = "unstable-striped")]
                    Turn::Stripe { id, span, is_retry } => {
                        let Some(state) = striped_states.get(&id) else {
                            large -= usize::from(!small);
                            continue;
                        };
                        let partial = state.partial_for(span.0).map(Box::new);
                        Job::Stripe {
                            id,
                            source: state.source.clone(),
                            file_size: state.file_size,
                            span,
                            partial,
                            is_retry,
                        }
                    }
                };
                jobs.push(async move {
                    match job {
                        Job::File(item, want, source) => {
                            let sent =
                                send_file(conn, transfer_id, &item, &want, source, &way).await;
                            way.board.ended(&item.id);
                            JobDone::One {
                                id: item.id,
                                range: None,
                                sent: sent.is_ok(),
                                small,
                            }
                        }
                        Job::Range(item, range, source) => {
                            let sent =
                                send_range(conn, transfer_id, &item, range, source, &way).await;
                            way.board.ended(&item.id);
                            JobDone::One {
                                id: item.id,
                                range: Some(range),
                                sent: sent.is_ok(),
                                small,
                            }
                        }
                        Job::Batch(batch_id, entries) => {
                            let outcomes =
                                send_batch(conn, transfer_id, &batch_id, entries, &way).await;
                            JobDone::Batch { outcomes, small }
                        }
                        #[cfg(feature = "unstable-striped")]
                        Job::StripePrep(at, item, want, source) => {
                            let outcome = striped::prep_striped(
                                item,
                                want,
                                source,
                                slots as u64,
                                way.stop.clone(),
                                way.skip.clone(),
                                way.board,
                            )
                            .await;
                            match outcome {
                                PrepOutcome::Ready(prep) => {
                                    if prep.start_offset > 0 {
                                        way.meter.resumed(prep.start_offset);
                                    }
                                    way.board.ended(&prep.item_id);
                                    JobDone::StripePrep {
                                        id: prep.item_id.clone(),
                                        prep: Some(prep),
                                        fallback: None,
                                        failed: None,
                                        small,
                                    }
                                }
                                PrepOutcome::Fallback(item, want, source) => {
                                    let id = item.id.clone();
                                    let sent =
                                        send_file(conn, transfer_id, &item, &want, source, &way)
                                            .await;
                                    way.board.ended(&id);
                                    JobDone::StripePrep {
                                        id,
                                        prep: None,
                                        fallback: Some((at, sent.is_ok())),
                                        failed: None,
                                        small,
                                    }
                                }
                                PrepOutcome::Failed { item, skipped } => {
                                    if !skipped {
                                        send_short_whole(conn, transfer_id, &item, &way.stop).await;
                                    }
                                    let id = item.id;
                                    way.board.ended(&id);
                                    JobDone::StripePrep {
                                        id,
                                        prep: None,
                                        fallback: None,
                                        failed: Some(()),
                                        small,
                                    }
                                }
                                PrepOutcome::Stopped(id) => JobDone::StripePrep {
                                    id,
                                    prep: None,
                                    fallback: None,
                                    failed: None,
                                    small,
                                },
                            }
                        }
                        #[cfg(feature = "unstable-striped")]
                        Job::Stripe {
                            id,
                            source,
                            file_size,
                            span,
                            partial,
                            is_retry,
                        } => {
                            let res = striped::send_stripe(
                                conn,
                                transfer_id,
                                &id,
                                source,
                                file_size,
                                span,
                                partial.map(|p| *p),
                                way.stop.clone(),
                                way.skip.clone(),
                                way.meter,
                            )
                            .await;
                            JobDone::Stripe {
                                id,
                                is_retry,
                                cvs: res.ok(),
                                small,
                            }
                        }
                    }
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
                            turns.push(Turn::Range(*at, range), size.map(|size| span(range, size).1));
                        }
                        sending = true;
                    }
                    #[cfg(feature = "unstable-striped")]
                    Ok(Word::StripeRetry(retry)) => {
                        let Some(state) = striped_states.get_mut(&retry.item_id) else {
                            break Some(WireError::Malformed.into());
                        };
                        if let Err(error) = state.accept_retry(&retry) {
                            break Some(error);
                        }
                        // It crossed a pause or cancel of this item (§4.3).
                        if stops.halt_of(&retry.item_id).is_some()
                            || skips.halt_of(&retry.item_id).is_some()
                        {
                            continue;
                        }
                        for span in retry.stripes.into_iter().rev() {
                            turns.push_front_large(Turn::Stripe {
                                id: retry.item_id.clone(),
                                span,
                                is_retry: true,
                            });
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
                    Some(JobDone::One { id, range: part, mut sent, small }) => {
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
                    Some(JobDone::Batch { outcomes, small }) => {
                        ended += outcomes.len().max(1) as u64;
                        large -= usize::from(!small);
                        for (id, sent) in outcomes {
                            ledger.whole.insert(id, sent);
                        }
                    }
                    #[cfg(feature = "unstable-striped")]
                    Some(JobDone::StripePrep {
                        id,
                        prep,
                        fallback,
                        failed,
                        small,
                    }) => {
                        large -= usize::from(!small);
                        stripe_preps.remove(&id);
                        if let Some(prep) = prep {
                            let id = prep.item_id.clone();
                            let spans = prep.initial_stripes.clone();
                            striped_states.insert(id.clone(), striped::SendState::from_prepared(*prep));
                            for span in spans {
                                turns.push(
                                    Turn::Stripe {
                                        id: id.clone(),
                                        span,
                                        is_retry: false,
                                    },
                                    None,
                                );
                            }
                            sending = true;
                        } else if let Some((_, sent)) = fallback {
                            ended += 1;
                            ledger.whole.insert(id, sent);
                        } else if failed.is_some() {
                            ended += 1;
                            ledger.whole.insert(id, false);
                        }
                    }
                    #[cfg(feature = "unstable-striped")]
                    Some(JobDone::Stripe {
                        id,
                        is_retry,
                        cvs,
                        small,
                    }) => {
                        large -= usize::from(!small);
                        let sent_done = if let Some(state) = striped_states.get_mut(&id) {
                            let done_msg = state.finish_stripe(&transfer_id, &id, is_retry, cvs);
                            let whole = state.pending_initial == 0 && !state.failed;
                            if state.pending_initial == 0 {
                                ledger.whole.insert(id.clone(), whole);
                            }
                            done_msg
                        } else {
                            None
                        };
                        if let Some(done_msg) = sent_done {
                            ended += 1;
                            if stops.halt_of(&id).is_none()
                                && skips.halt_of(&id).is_none()
                                && let Err(error) =
                                    self.control.say(&Message::StripeDone(done_msg)).await
                            {
                                break Some(error);
                            }
                        }
                    }
                    None => {
                        #[cfg(feature = "unstable-striped")]
                        if !turns.is_empty() || !stripe_preps.is_empty() {
                            continue;
                        }
                        #[cfg(not(feature = "unstable-striped"))]
                        if !turns.is_empty() {
                            continue;
                        }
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
                    meter.flush();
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
        // Only now is it known what the receiver never asked for.
        for result in ledger.results.iter().filter(|result| result.arrived()) {
            if let Some((at, _, coverage)) = ranged.get(&result.id) {
                let size = self.offer.items[*at].size.unwrap_or(0);
                meter.resumed(size.saturating_sub(coverage.bytes(size)));
            }
        }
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
            // The read may fail before `lost` hears of the close.
            error: error.map(|error| why_closed(self.conn, self.ours, error)),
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

    #[cfg(feature = "unstable-striped")]
    fn push_front_large(&mut self, turn: T) {
        self.large.push_front((self.pushed, turn));
        self.pushed += 1;
    }

    fn is_empty(&self) -> bool {
        self.small.is_empty() && self.large.is_empty()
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

/// What waits for a stream slot in `Run::stream`.
enum Turn {
    File(usize, AcceptItem),
    Range(usize, GroupRange),
    Batch(String, Vec<usize>),
    #[cfg(feature = "unstable-striped")]
    StripePrep(usize, AcceptItem),
    #[cfg(feature = "unstable-striped")]
    Stripe {
        id: String,
        span: StripeSpan,
        is_retry: bool,
    },
}

/// Owned inputs for one scheduled stream job.
enum Job {
    File(Item, AcceptItem, Option<Source>),
    Range(Item, GroupRange, Option<Source>),
    Batch(String, Vec<(Item, Option<Source>)>),
    #[cfg(feature = "unstable-striped")]
    StripePrep(usize, Item, AcceptItem, Option<Source>),
    #[cfg(feature = "unstable-striped")]
    Stripe {
        id: String,
        source: StripeSourceAlias,
        file_size: u64,
        span: StripeSpan,
        partial: Option<Box<blake3::Hasher>>,
        is_retry: bool,
    },
}

#[cfg(feature = "unstable-striped")]
type StripeSourceAlias = striped::StripeSource;

/// Outcome of one scheduled stream job.
enum JobDone {
    One {
        id: String,
        range: Option<GroupRange>,
        sent: bool,
        small: bool,
    },
    Batch {
        outcomes: Vec<(String, bool)>,
        small: bool,
    },
    #[cfg(feature = "unstable-striped")]
    StripePrep {
        id: String,
        prep: Option<Box<striped::PreparedStripe>>,
        fallback: Option<(usize, bool)>,
        failed: Option<()>,
        small: bool,
    },
    #[cfg(feature = "unstable-striped")]
    Stripe {
        id: String,
        is_retry: bool,
        cvs: Option<Vec<(usize, blake3::Hash)>>,
        small: bool,
    },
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
        let mut first = Bytes::new();
        let mut first_eof = false;
        let mut start = start;
        let mut pack = None;
        if let (Ok(source), Some(len), true) = (&mut start, body_len, way.packs)
            && len >= super::packed::MIN_PACK as u64
            && super::packed::sample_name(&item.path)
        {
            let mut sample_buf = bytes::BytesMut::new();
            let sample = len.saturating_add(1).min(super::packed::SAMPLE as u64) as usize;
            match read_up_to(&mut source.reader, &mut sample_buf, sample).await {
                Ok(_) if sample_buf.len() as u64 > len => start = Err(NotSent),
                Ok(eof) => {
                    first_eof = eof;
                    first = sample_buf.freeze();
                    pack = probe_pack(&item.path, first.clone(), len).await;
                }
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
                    sent = send_body(out, body_len, start, (first, first_eof, pack), meter) => sent,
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

/// Sends a short `mode = 0` stream (header + FIN) so the receiver learns at
/// once that `item` could not be read (§7.6, §11.9 rule 7).
async fn send_short_whole(
    conn: &Connection,
    transfer_id: &str,
    item: &Item,
    stop: &control::Cancel,
) {
    let mut stream = Unfinished(None);
    let sending = async {
        let opened = conn.open_uni().await.ok()?;
        let out = stream.0.insert(opened);
        let header = DataHeader {
            mode: Mode::Whole,
            zstd: false,
            transfer_id: transfer_id.to_owned(),
            item_id: item.id.clone(),
            offset: 0,
            body_len: item.size,
        };
        out.write_all(&header.encode()).await.ok()?;
        let _ = out.finish();
        Some(())
    };
    tokio::select! {
        biased;
        () = stop.halted_all() => return,
        _ = sending => {}
    }
    stream.0.take();
}

/// Reads an entire small file (exact offered `size`, `<= MAX_BATCH_ITEM`) into
/// `buf`, failing if the file cannot be read or its size changed.
async fn read_small_file(
    source: Option<&Source>,
    size: u64,
    buf: &mut bytes::BytesMut,
) -> Result<(), NotSent> {
    let source = source.ok_or(NotSent)?;
    let mut reader = source.open().await.map_err(|_| NotSent)?;
    buf.clear();
    let want = size as usize + 1;
    let eof = read_up_to(&mut reader, buf, want).await?;
    if !eof || buf.len() as u64 != size {
        return Err(NotSent);
    }
    Ok(())
}

/// Sends a batch of small whole files sequentially on a `mode = 2` stream (§11.9).
async fn send_batch(
    conn: &Connection,
    transfer_id: &str,
    batch_id: &str,
    items: Vec<(Item, Option<Source>)>,
    way: &Way<'_>,
) -> Vec<(String, bool)> {
    let mut outcomes = Vec::with_capacity(items.len());
    let mut short_failures: Vec<Item> = Vec::new();
    let mut stream = Unfinished(None);
    let mut body = bytes::BytesMut::new();
    let mut record = bytes::BytesMut::new();
    for (item, source) in items {
        if way.stop.halt().is_some() {
            stream = Unfinished(None);
            break;
        }
        if way.stop.halt_of(&item.id).is_some() {
            way.board.ended(&item.id);
            continue;
        }
        if way.skip.halt_of(&item.id).is_some() {
            way.board.ended(&item.id);
            outcomes.push((item.id.clone(), false));
            short_failures.push(item);
            continue;
        }
        let size = item.size.unwrap_or(0);
        let read = tokio::select! {
            biased;
            () = way.stop.halted(&item.id) => Err(None),
            () = way.skip.halted(&item.id) => Err(Some(true)),
            res = read_small_file(source.as_ref(), size, &mut body) => res.map_err(|_| Some(false)),
        };
        match read {
            Ok(()) => {}
            Err(None) => {
                way.board.ended(&item.id);
                if way.stop.halt().is_some() {
                    stream = Unfinished(None);
                    break;
                }
                continue;
            }
            Err(Some(_)) => {
                way.board.ended(&item.id);
                outcomes.push((item.id.clone(), false));
                short_failures.push(item);
                continue;
            }
        }
        let digest = blake3::hash(&body);
        batch::encode_record_into(&mut record, &item.id, &body, digest.as_bytes());
        if stream.0.is_none() {
            let opened = tokio::select! {
                biased;
                () = way.stop.halted(&item.id) => Err(None),
                opened = conn.open_uni() => opened.map_err(|_| Some(())),
            };
            let Ok(mut out) = opened else {
                way.board.ended(&item.id);
                if way.stop.halt().is_some() {
                    break;
                }
                if way.stop.halt_of(&item.id).is_some() {
                    continue;
                }
                outcomes.push((item.id, false));
                break;
            };
            let header = DataHeader {
                mode: Mode::SmallBatch,
                zstd: false,
                transfer_id: transfer_id.to_owned(),
                item_id: batch_id.to_owned(),
                offset: 0,
                body_len: None,
            };
            let encoded = header.encode();
            let wrote_hdr = tokio::select! {
                biased;
                () = way.stop.halted_all() => Err(true),
                res = out.write_all(&encoded) => res.map_err(|_| false),
            };
            if let Err(stopped) = wrote_hdr {
                let _ = out.reset(Close::Done.into());
                way.board.ended(&item.id);
                if !stopped {
                    outcomes.push((item.id, false));
                }
                break;
            }
            stream.0 = Some(out);
        }
        let out = stream.0.as_mut().expect("batch stream opened above");
        let chunk = record.split().freeze();
        // On a per-item pause/cancel, finish writing this bounded record
        // (<= 256 KiB + header/trailer) so the batch stream stays framed and
        // earlier/later unstopped files are never lost (§11.9 rule 7).
        // Only a whole-transfer stop resets the batch stream.
        let wrote = tokio::select! {
            biased;
            () = way.stop.halted_all() => Err(true),
            res = way.meter.write_as(out, chunk, size) => res.map_err(|_| false),
        };
        way.board.ended(&item.id);
        match wrote {
            Ok(()) => outcomes.push((item.id, true)),
            Err(true) => {
                stream = Unfinished(None);
                break;
            }
            Err(false) => {
                stream = Unfinished(None);
                outcomes.push((item.id, false));
                break;
            }
        }
    }
    // Finish and drop the batch stream before opening any short mode-0 failure
    // streams so this slot never holds more than one open stream (§11.9 rule 7).
    if let Some(mut out) = stream.0.take() {
        let _ = out.write_all(&batch::SENTINEL).await;
        let _ = out.finish();
    }
    for item in short_failures {
        if way.stop.halt().is_some() {
            break;
        }
        if way.stop.halt_of(&item.id).is_some() {
            continue;
        }
        send_short_whole(conn, transfer_id, &item, &way.stop).await;
    }
    outcomes
}

/// Runs the zstd compression probe and encoder setup off Tokio's async worker
/// threads so heavy CPU work does not stall QUIC ACKs.
async fn probe_pack(path: &str, sample: Bytes, len: u64) -> Option<Pack> {
    #[cfg(not(target_family = "wasm"))]
    {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            worth_packing(Some(&path), &sample)
                .then(|| Pack::new(len).ok())
                .flatten()
        })
        .await
        .unwrap_or(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (path, sample, len);
        None
    }
}

async fn hash_and_pack_bytes(
    mut pack: Pack,
    mut hasher: blake3::Hasher,
    bytes: Bytes,
) -> Result<(Pack, blake3::Hasher, Bytes), NotSent> {
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || {
            hasher.update(&bytes);
            let packed = pack.push(&bytes).map_err(|_| NotSent)?;
            Ok((pack, hasher, packed.into()))
        })
        .await
        .map_err(|_| NotSent)?
    }
    #[cfg(target_family = "wasm")]
    {
        hasher.update(&bytes);
        let packed = pack.push(&bytes).map_err(|_| NotSent)?;
        Ok((pack, hasher, packed.into()))
    }
}

async fn finish_pack(pack: Pack) -> Result<Vec<u8>, NotSent> {
    #[cfg(not(target_family = "wasm"))]
    {
        tokio::task::spawn_blocking(move || pack.end().map_err(|_| NotSent))
            .await
            .map_err(|_| NotSent)?
    }
    #[cfg(target_family = "wasm")]
    {
        pack.end().map_err(|_| NotSent)
    }
}

/// Reads until `into` holds `len` bytes, or the source ends (`Ok(true)`).
async fn read_up_to(
    reader: &mut crate::send::SourceReader,
    into: &mut bytes::BytesMut,
    len: usize,
) -> Result<bool, NotSent> {
    into.reserve(len.saturating_sub(into.len()));
    while into.len() < len {
        if reader.read_buf(into).await.map_err(|_| NotSent)? == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reads, hashes, and optionally compresses the next chunk of a body so that
/// preparing chunk `n + 1` overlaps with transmitting chunk `n`.
struct BodyPrep {
    reader: crate::send::SourceReader,
    size: Option<u64>,
    sent: u64,
    eof: bool,
    hasher: Option<blake3::Hasher>,
    pack: Option<Pack>,
    buf: bytes::BytesMut,
}

impl BodyPrep {
    async fn next(&mut self, initial: Option<Bytes>) -> Result<Option<(Bytes, u64)>, NotSent> {
        if let Some(first) = initial.filter(|bytes| !bytes.is_empty()) {
            let len = first.len() as u64;
            self.sent += len;
            if self.size.is_some_and(|size| self.sent > size) {
                return Err(NotSent);
            }
            return self.encode_bytes(first, len).await;
        }
        if self.eof {
            return Ok(None);
        }
        // Even after the announced end, read once more to detect a growing file.
        // For known-size remainders below CHUNK, reserve `remaining + 1` so a
        // single read captures the tail and confirms EOF or detects growth.
        let capacity = if self.size.is_none() && self.buf.capacity() > 0 {
            self.buf.capacity().min(CHUNK)
        } else {
            body_capacity(self.size, self.sent)
        };
        self.buf.reserve(capacity.saturating_sub(self.buf.len()));
        // A pipe or interactive producer can wait for the receiver before
        // it writes again. Forward the first available bytes immediately.
        let minimum = if self.size.is_none() || self.sent == 0 {
            1
        } else {
            capacity.min(CHUNK / 2)
        };
        let mut eof = read_up_to(&mut self.reader, &mut self.buf, minimum).await?;
        if self.buf.is_empty() {
            self.eof = true;
            return Ok(None);
        }
        // Coalesce already available fragments without blocking slow producers.
        // For known-size tails under CHUNK, poll up to `remaining + 1` so
        // ready/in-memory readers confirm EOF in the same pass.
        let small_tail = self
            .size
            .is_some_and(|n| n.saturating_sub(self.sent) < CHUNK as u64);
        let goal = if small_tail {
            capacity
        } else {
            capacity.min(16 * 1024)
        };
        if !eof
            && self.buf.len() < goal
            && let Some(ended) =
                n0_future::future::poll_once(read_up_to(&mut self.reader, &mut self.buf, goal))
                    .await
                    .transpose()?
        {
            eof = ended;
        }
        self.eof = eof;
        let len = self.buf.len() as u64;
        self.sent += len;
        // The file grew since it was offered.
        if self.size.is_some_and(|size| self.sent > size) {
            return Err(NotSent);
        }
        let bytes = self.buf.split().freeze();
        self.encode_bytes(bytes, len).await
    }

    async fn encode_bytes(
        &mut self,
        bytes: Bytes,
        len: u64,
    ) -> Result<Option<(Bytes, u64)>, NotSent> {
        if let Some(pack) = self.pack.take() {
            let hasher = self.hasher.take().ok_or(NotSent)?;
            let (pack, hasher, wire) = hash_and_pack_bytes(pack, hasher, bytes).await?;
            self.pack = Some(pack);
            self.hasher = Some(hasher);
            return Ok(Some((wire, len)));
        }
        self.hasher.as_mut().ok_or(NotSent)?.update(&bytes);
        Ok(Some((bytes, len)))
    }
}

/// `first` is the start of the file, read already. With `pack`, the stream
/// carries one zstd frame of the file in place of its bytes (§11.6).
async fn send_body(
    out: &mut SendStream,
    size: Option<u64>,
    start: Start,
    (first, first_eof, pack): (Bytes, bool, Option<Pack>),
    meter: &Meter,
) -> Result<(), NotSent> {
    let mut prep = BodyPrep {
        reader: start.reader,
        size,
        sent: 0,
        eof: first_eof,
        hasher: Some(start.hasher),
        pack,
        buf: bytes::BytesMut::new(),
    };
    let mut current = prep.next(Some(first)).await?;
    while let Some((wire, len)) = current {
        if prep.eof {
            meter.write_as(out, wire, len).await.map_err(|_| NotSent)?;
            break;
        }
        let write = async { meter.write_as(out, wire, len).await.map_err(|_| NotSent) };
        let read_next = prep.next(None);
        let ((), next) = tokio::try_join!(write, read_next)?;
        current = next;
    }
    if size.is_some_and(|size| prep.sent != size) {
        return Err(NotSent);
    }
    if let Some(pack) = prep.pack.take() {
        let rest = finish_pack(pack).await?;
        meter
            .write_as(out, rest.into(), 0)
            .await
            .map_err(|_| NotSent)?;
    }
    let hasher = prep.hasher.take().ok_or(NotSent)?;
    let digest = Bytes::copy_from_slice(hasher.finalize().as_bytes());
    out.write_chunk(digest).await.map_err(|_| NotSent)
}

fn body_capacity(size: Option<u64>, sent: u64) -> usize {
    size.map_or(CHUNK, |n| {
        n.saturating_sub(sent).saturating_add(1).min(CHUNK as u64) as usize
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
    assert_eq!(body_capacity(Some(1024), 0), 1025);
    assert_eq!(body_capacity(Some(1024), 1024), 1);
    assert_eq!(body_capacity(Some(0), 0), 1);
    assert_eq!(body_capacity(Some(CHUNK as u64 - 1), 0), CHUNK);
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

#[test]
fn private_upload_keeps_its_marker_in_the_fast_frame() {
    let offer: Offer = serde_json::from_value(serde_json::json!({
        "transfer_id":"t","delivery_id":"u","x-peerdrop-hold":"h",
        "items":[{"id":"0","kind":"file","path":"0","size":16}]
    }))
    .unwrap();
    let frame = single_frame(&offer, &Limits::OURS).unwrap();
    assert_eq!(
        frame,
        Message::Offer(offer)
            .frame(FrameLimits::of(&Limits::OURS))
            .unwrap()
    );
}

#[test]
fn single_frame_fast_rejects_over_item_limit_and_matches_complete_sizing() {
    let items: Vec<Item> = (0..5)
        .map(|n| {
            serde_json::from_value(serde_json::json!({
                "id": format!("id-{n}"),
                "kind": "dir",
                "path": format!("d/{n}")
            }))
            .unwrap()
        })
        .collect();
    let offer = Offer::new("t".into(), Some("d".into()), items);
    let mut limits = Limits::OURS;
    limits.max_items_per_page = 4;
    assert!(matches!(
        single_frame(&offer, &limits),
        Err(Error::Invalid(_))
    ));

    // Exact boundary check against real Message::Complete framing.
    let worst: Vec<_> = offer
        .items
        .iter()
        .map(|i| ItemResult::failed(&i.id, FailReason::HashMismatch))
        .collect();
    let complete_len = Message::Complete(Complete::new(&offer.transfer_id, worst))
        .frame(FrameLimits::of(&Limits::OURS))
        .unwrap()
        .len()
        - 4;
    assert!(reply_fits(
        &offer,
        FrameLimits {
            list: complete_len,
            control: 4096
        }
    ));
    assert!(!reply_fits(
        &offer,
        FrameLimits {
            list: complete_len - 1,
            control: 4096
        }
    ));
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread")]
async fn body_prep_small_file_single_pass_growth_and_off_thread_zstd() {
    use std::io::Cursor;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::task::{Context, Poll};

    struct CountingReader {
        inner: Cursor<Vec<u8>>,
        reads: Arc<AtomicUsize>,
    }

    impl tokio::io::AsyncRead for CountingReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            self.reads.fetch_add(1, Relaxed);
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    // 1. Small file: one BodyPrep::next call reads the file and confirms EOF.
    let data = vec![b'x'; 1024];
    let reads = Arc::new(AtomicUsize::new(0));
    let mut prep = BodyPrep {
        reader: Box::pin(CountingReader {
            inner: Cursor::new(data.clone()),
            reads: Arc::clone(&reads),
        }),
        size: Some(data.len() as u64),
        sent: 0,
        eof: false,
        hasher: Some(blake3::Hasher::new()),
        pack: None,
        buf: bytes::BytesMut::new(),
    };
    let (wire, len) = prep.next(Some(Bytes::new())).await.ok().flatten().unwrap();
    assert_eq!(len, 1024);
    assert_eq!(wire.as_ref(), data.as_slice());
    assert!(prep.eof, "EOF must be confirmed in the same pass");
    assert_eq!(prep.hasher.unwrap().finalize(), blake3::hash(&data));

    // 2. Growth detection: a file with 1 extra byte fails on the first pass.
    let mut grown = data.clone();
    grown.push(b'!');
    let mut prep = BodyPrep {
        reader: Box::pin(Cursor::new(grown)),
        size: Some(data.len() as u64),
        sent: 0,
        eof: false,
        hasher: Some(blake3::Hasher::new()),
        pack: None,
        buf: bytes::BytesMut::new(),
    };
    assert!(prep.next(Some(Bytes::new())).await.is_err());

    // 3. Tiny files skip zstd probing; larger compressible files pack off-thread.
    let tiny = Bytes::from(vec![b'a'; super::packed::MIN_PACK - 1]);
    assert!(
        probe_pack("tiny.txt", tiny.clone(), tiny.len() as u64)
            .await
            .is_none()
    );

    let bulk: Vec<u8> = b"peerdrop compressible log line 0123456789\n"
        .iter()
        .copied()
        .cycle()
        .take(3 * CHUNK + 777)
        .collect();
    let first = Bytes::copy_from_slice(&bulk[..super::packed::SAMPLE]);
    let pack = probe_pack("app.log", first.clone(), bulk.len() as u64)
        .await
        .expect("compressible bulk file should pack");
    let rest = bulk[super::packed::SAMPLE..].to_vec();
    let mut prep = BodyPrep {
        reader: Box::pin(Cursor::new(rest)),
        size: Some(bulk.len() as u64),
        sent: 0,
        eof: false,
        hasher: Some(blake3::Hasher::new()),
        pack: Some(pack),
        buf: bytes::BytesMut::new(),
    };
    let mut packed_wire = Vec::new();
    let mut initial = Some(first);
    while let Some((wire, _)) = prep.next(initial.take()).await.ok().flatten() {
        packed_wire.extend_from_slice(&wire);
    }
    assert_eq!(prep.sent, bulk.len() as u64);
    packed_wire.extend_from_slice(&finish_pack(prep.pack.take().unwrap()).await.ok().unwrap());
    assert!(packed_wire.len() < bulk.len() / 5);
    assert_eq!(prep.hasher.unwrap().finalize(), blake3::hash(&bulk));

    // Unpack and confirm byte-for-byte identity.
    let mut unpack = super::Unpack::new().unwrap();
    let (mut out, mut used) = (Vec::new(), 0);
    while let Some(piece) = unpack.next(&packed_wire, &mut used).unwrap() {
        out.extend_from_slice(&piece);
    }
    assert!(unpack.done());
    assert_eq!(out, bulk);
}
