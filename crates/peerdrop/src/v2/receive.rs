//! The file receiver's side of a transfer (§6.2, §7.3), whoever connected.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::connection::Connection;
use bytes::BytesMut;
use n0_future::{FuturesUnordered, StreamExt, join_all};
use tokio::io::AsyncReadExt;

use super::batch::{self, BatchBodyError, BatchNext, BatchReader};
use super::fetch::{Fetches, Next, work};
use super::frame::{HASHING, data_deadline};
use super::progress::{Board, Told};
use super::ranges::GROUP;
use super::route::{Ours, lost, why_closed};
use super::send::CROSSING;
use super::session::{Control, Quiet, Stall};
use super::streams::{Arrived, Streams};
#[cfg(feature = "unstable-striped")]
use super::striped::{self, HaltOutcome, RecvNext, StripedItems};
use super::{
    Accept, AcceptItem, Complete, Limits, Message, Mode, Negotiated, Offer, Unpack, capability,
    paging,
};
use crate::control::{self, Cancel, Canceller, Error, Event, Events, Halt, LAST_WORD, Meter};
use crate::delivery::{Intents, Journal};
use crate::parts::PartWriter;
use crate::receive::{Body, Cut, Destination, ItemWriter, kept};
use crate::wire::{FailReason, Item, ItemKind, ItemResult, Status, TRAILER};

/// How many empty folders or links are made at once.
const FOLDERS_AT_ONCE: usize = 64;

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) negotiated: &'a Negotiated,
    pub(crate) ours: &'a Ours,
    pub(crate) control: &'a mut Control,
    pub(crate) streams: &'a mut Streams,
    pub(crate) offer: &'a Offer,
    /// What binds both peers.
    pub(crate) limits: Limits,
    /// The items to take.
    pub(crate) take: &'a [Item],
    /// Files that an earlier attempt saved, with their digests: the sender
    /// has to show that its files are still these (§9.4).
    pub(crate) prove: &'a [(Item, String)],
    /// Where `take` goes; `None` when there is nothing to take.
    pub(crate) destination: Option<&'a dyn Destination>,
    /// What is remembered of this delivery. It holds every offered item.
    pub(crate) journal: &'a mut Journal,
    /// An earlier attempt at this delivery is remembered, so what it left is
    /// this sender's, for this target.
    pub(crate) resume: bool,
    pub(crate) cancel: Cancel,
    pub(crate) events: Events,
}

/// How a run ended.
pub(crate) struct Outcome {
    /// Those of the items to take and to prove.
    pub(crate) results: HashMap<String, ItemResult>,
    pub(crate) cancelled: bool,
    /// Why the sender can't be told.
    pub(crate) lost: Option<Error>,
}

/// Why no more data is taken.
enum Stop {
    Cancelled,
    Paused,
    /// Paused by this side, which can't say so to a peer without `pause`.
    Left,
    /// Nothing came for too long.
    Silent,
    Lost(Error),
}

/// An accepted file that has not started: what its stream must carry.
struct Plan<'a> {
    item: &'a Item,
    /// What was asked for: the rest from here on.
    offset: u64,
    way: Way<'a>,
}

enum Way<'a> {
    Save {
        to: &'a dyn Destination,
        /// So that a break can be mended group by group later.
        record: bool,
        /// Fed with the part that is here, if there is one: it is large, and
        /// there can be very many files.
        hasher: Option<Box<blake3::Hasher>>,
    },
    /// Only to see whether the sender's file still has this digest.
    Prove(&'a str),
}

enum Writer {
    Stream(Box<dyn ItemWriter>),
    Record(Arc<dyn PartWriter>, u64),
}

impl Writer {
    async fn discard(self) {
        match self {
            Self::Stream(writer) => writer.discard().await,
            Self::Record(file, _) => file.discard().await,
        }
    }
}

impl<'a> Run<'a> {
    /// Accepts the items, takes their bytes, and notes each one that arrived.
    /// Telling the sender is the caller's, once the journal is written.
    pub(crate) async fn go(mut self) -> Outcome {
        let board = Board::new(&self.offer.transfer_id);
        let mut fetches = Fetches::new(&self.offer.transfer_id, self.negotiated.limits());
        let (plans, wants) = self.plan(&mut fetches, &board).await;
        // Send and drop `wants` before allocating the results map.
        let accepted = self.accept(wants).await;
        let mut results = HashMap::with_capacity(self.take.len() + self.prove.len());
        let stop = match accepted {
            Ok(()) => {
                self.events.emit(Event::Accepted);
                match fetches.there() {
                    0 => {}
                    there => self.events.emit(Event::Resumed(there)),
                }
                match self.folders(&mut results).await {
                    Ok(()) => self.files(plans, fetches, &board, &mut results).await,
                    Err(error) => Some(Stop::Lost(error)),
                }
            }
            Err(error) => Some(Stop::Lost(error)),
        };
        let cancelled = matches!(stop, Some(Stop::Cancelled));
        let paused = matches!(stop, Some(Stop::Paused | Stop::Left));
        if cancelled {
            // It wins over an earlier pause (§6.7, rule 1).
            results.retain(|_, result| result.status != Status::Paused);
        }
        let unfinished = |id: &str| {
            if cancelled {
                ItemResult::new(id, Status::Cancelled)
            } else if paused {
                ItemResult::new(id, Status::Paused)
            } else {
                ItemResult::failed(id, FailReason::NotReceived)
            }
        };
        let mut lost = match stop {
            Some(Stop::Lost(error)) => Some(why_closed(self.conn, self.ours, error)),
            Some(Stop::Left) => Some(Error::Paused),
            _ => None,
        };
        let proved = self.prove.iter().map(|(item, _)| item);
        for item in self.take.iter().chain(proved) {
            let missing = || unfinished(&item.id);
            results.entry(item.id.clone()).or_insert_with(missing);
        }
        if let Some(destination) = self.destination {
            if cancelled {
                destination.discard_partials().await;
            }
            // An empty folder it has no way to make is left out, not missing.
            let whole = |r: &ItemResult| r.arrived() || r.status == Status::Skipped;
            let whole = self.take.iter().all(|item| whole(&results[&item.id]));
            if let Err(reason) = destination.finish(whole).await {
                for item in self.take {
                    let Some(result) = results.get_mut(&item.id).filter(|r| r.arrived()) else {
                        continue;
                    };
                    *result = if cancelled {
                        ItemResult::new(&item.id, Status::Cancelled)
                    } else {
                        ItemResult::failed(&item.id, reason)
                    };
                    if let Err(error) = self.journal.withdraw(result) {
                        lost = Some(error.into());
                    }
                }
            }
        }
        Outcome {
            results,
            cancelled,
            lost,
        }
    }

    async fn accept(&mut self, mut wants: Vec<AcceptItem>) -> Result<(), Error> {
        let snapshot = self.offer.snapshot();
        if snapshot.is_some() {
            wants.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        }
        for (page, items) in paging::pages(self.offer.delivery(), snapshot, &wants, &self.limits) {
            let accept = Accept::new(&self.offer.transfer_id, items).paged(page);
            self.control.say(&Message::Accept(accept)).await?;
        }
        Ok(())
    }

    /// What each file's stream must carry, and what to ask for: the rest of
    /// what is here (§7.2), or no more than a proof (§9.4). Files that come in
    /// ranges go to `fetches`.
    async fn plan(
        &mut self,
        fetches: &mut Fetches<'a>,
        board: &Board,
    ) -> (HashMap<String, Plan<'a>>, Vec<AcceptItem>) {
        let record = self.offer.hold_id.is_none() && self.negotiated.has(capability::BAO_RANGES);
        let mut wants = Vec::with_capacity(self.take.len() + self.prove.len());
        wants.extend(self.take.iter().map(|item| AcceptItem::whole(&item.id)));
        wants.extend(
            self.prove
                .iter()
                .map(|(item, _)| AcceptItem::whole(&item.id)),
        );
        let mut plans = HashMap::new();
        for (item, want) in self.take.iter().zip(wants.iter_mut()) {
            let Some(to) = self.destination.filter(|_| item.kind == ItemKind::File) else {
                continue;
            };
            let hashed = |n| board.hashed(&item.id, n, n);
            // An older copy goes where an earlier attempt's part would (§9.6).
            let reuse = self.telling(board, &item.id, to.reuse(item)).await;
            let resume = self.resume || reuse;
            if record {
                let planning = fetches.plan(to, item, (resume, reuse), want, &hashed);
                if self.telling(board, &item.id, planning).await {
                    continue;
                }
            }
            let (offset, hasher) = if resume {
                let keeping = kept(to, item, &hashed);
                let (offset, hasher) = self.telling(board, &item.id, keeping).await;
                (offset, (offset > 0).then(|| Box::new(hasher)))
            } else {
                (0, None)
            };
            if let Some(hasher) = &hasher {
                want.offset = Some(offset);
                want.prefix_blake3 = Some(hasher.finalize().to_hex().to_string());
            }
            let way = Way::Save { to, record, hasher };
            plans.insert(item.id.clone(), Plan { item, offset, way });
        }
        for ((item, digest), want) in self.prove.iter().zip(&mut wants[self.take.len()..]) {
            want.offset = item.size;
            want.prefix_blake3 = Some(digest.clone());
            let plan = Plan {
                item,
                offset: item.size.unwrap_or(0),
                way: Way::Prove(digest),
            };
            plans.insert(item.id.clone(), plan);
        }
        (plans, wants)
    }

    /// Does `work` that hashes what is here of an item, while the sender hears
    /// how far that is.
    async fn telling<T>(&mut self, board: &Board, id: &str, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        // With no local copy to check this usually finishes at once.
        // Set up a progress timer only for work that actually waits.
        if let Some(done) = n0_future::future::poll_once(work.as_mut()).await {
            board.ended(id);
            return done;
        }
        let mut look = n0_future::time::interval(Quiet::STEP);
        let done = loop {
            tokio::select! {
                done = &mut work => break done,
                // Where it can't be said, `accept` fails next.
                _ = look.tick() => drop(self.control.advise(board).await),
            }
        };
        board.ended(id);
        done
    }

    /// Makes the empty folders and the links. Several at once share the disk's
    /// syncs: one by one, 249,000 folders outlast the sender's patience
    /// (§3.4). A group is told only when all of it is on disk, as one of them
    /// may have made the folder another one is in.
    async fn folders(&mut self, results: &mut HashMap<String, ItemResult>) -> Result<(), Error> {
        let Some(destination) = self.destination else {
            return Ok(());
        };
        let empty = |item: &&Item| matches!(item.kind, ItemKind::Dir | ItemKind::Link);
        let empty: Vec<&Item> = self.take.iter().filter(empty).collect();
        for group in empty.chunks(FOLDERS_AT_ONCE) {
            let making = group.iter().map(|item| match item.kind {
                ItemKind::Dir => destination.dir(item),
                _ => destination.link(item),
            });
            for (item, mut made) in group.iter().zip(join_all(making).await) {
                made.id.clone_from(&item.id);
                self.journal.note(&made)?;
                results.insert(item.id.clone(), made);
            }
        }
        Ok(())
    }

    /// Takes the files' streams until each one has ended, or something stops
    /// them all.
    async fn files(
        &mut self,
        mut waiting: HashMap<String, Plan<'a>>,
        mut fetches: Fetches<'a>,
        board: &Board,
        results: &mut HashMap<String, ItemResult>,
    ) -> Option<Stop> {
        let total = waiting.values();
        let total = total.map(|plan| plan.item.size.map(|size| size - plan.offset));
        let total = total.sum::<Option<u64>>();
        let total = total.map(|total| total + fetches.missing());
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let offered = super::pause::offered(self.offer);
        let stops = Canceller::default();
        let mut settle = Settle {
            taken: self.take.iter().map(|i| (i.id.as_str(), i)).collect(),
            stops: &stops,
            results,
        };
        let can_pause = self.negotiated.has(capability::PAUSE);
        let hashed = waiting.values().filter(|plan| plan.offset > 0);
        let mut told = Told::of(hashed.map(|plan| (plan.item.id.clone(), Some(plan.offset))));
        let (conn, routes) = (self.conn, self.negotiated.routes());
        let lost = lost(
            conn,
            self.ours,
            |path| routes.payload_on(path),
            can_pause.then_some(routes),
        );
        tokio::pin!(lost);
        let mut stopped = None;
        let intents = self.journal.intents.clone();
        let mut jobs = FuturesUnordered::new();
        let mut pieces = FuturesUnordered::new();
        let mut batch_headers = FuturesUnordered::new();
        let mut batch_bodies = FuturesUnordered::new();
        let mut batch_drains = FuturesUnordered::new();
        #[cfg(feature = "unstable-striped")]
        let mut stripe_jobs = FuturesUnordered::new();
        #[cfg(feature = "unstable-striped")]
        let mut stripe_commits = FuturesUnordered::new();
        #[cfg(feature = "unstable-striped")]
        let mut striped = StripedItems::new(&self.offer.transfer_id, self.offer);
        #[cfg(feature = "unstable-striped")]
        for (id, plan) in &waiting {
            let is_prove = matches!(plan.way, Way::Prove(_));
            striped.note_plan(id, plan.offset, is_prove);
        }
        // Eligible batch items stopped by name before their record arrived:
        // maps `item_id` -> offered `size` so one in-flight record can be
        // drained cleanly without aborting the rest of the batch (§11.9).
        let mut stopped_batch: HashMap<String, u64> = HashMap::new();
        // What each running stream moves, and each one that starts or ends,
        // breaks the silence.
        let mut turns = 0;
        let mut seen = 0;
        let mut stall = Stall::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let cancel = self.cancel.clone();
        loop {
            let open = stopped.is_none();
            // A cancel still comes through behind a pause.
            let hears = open || matches!(stopped, Some(Stop::Paused));
            #[cfg(feature = "unstable-striped")]
            let stripes_idle = stripe_jobs.is_empty() && stripe_commits.is_empty();
            #[cfg(not(feature = "unstable-striped"))]
            let stripes_idle = true;
            let idle = jobs.is_empty()
                && pieces.is_empty()
                && batch_headers.is_empty()
                && batch_bodies.is_empty()
                && batch_drains.is_empty()
                && stripes_idle;
            #[cfg(feature = "unstable-striped")]
            let striped_empty = striped.is_empty();
            #[cfg(not(feature = "unstable-striped"))]
            let striped_empty = true;
            if idle && (!open || waiting.is_empty() && fetches.is_empty() && striped_empty) {
                #[cfg(feature = "unstable-striped")]
                {
                    drop((stripe_jobs, stripe_commits));
                    striped
                        .cleanup(matches!(stopped, Some(Stop::Cancelled)))
                        .await;
                }
                return stopped;
            }
            let mut ended = None;
            if open {
                for request in fetches.ask() {
                    if let Err(error) = self.control.say(&Message::RangeRequest(request)).await {
                        ended = Some(Stop::Lost(error));
                        break;
                    }
                }
            }
            #[cfg(feature = "unstable-striped")]
            if open && ended.is_none() {
                for retry in striped.take_retries() {
                    if let Err(error) = self.control.say(&Message::StripeRetry(retry)).await {
                        ended = Some(Stop::Lost(error));
                        break;
                    }
                }
            }
            if ended.is_some() {
                stops.cancel();
                stopped = ended;
                continue;
            }
            let now = tokio::select! {
                error = &mut lost, if open => {
                    if matches!(error, Error::Paused) {
                        let stop = crate::control::Stop { halt: Halt::Pause(super::PauseReason::RoutePolicy), items: None };
                        stops.stop(stop.clone());
                        let saying = self.control.say_stop(&self.offer.transfer_id, &stop);
                        let _ = n0_future::time::timeout(LAST_WORD, saying).await;
                        Stop::Paused
                    } else {
                        Stop::Lost(error)
                    }
                },
                arrived = self.streams.next(), if open => match arrived {
                    Ok(arrived)
                        if (self.offer.hold_id.is_some() && (arrived.header.zstd || arrived.header.mode != Mode::Whole))
                            || (arrived.header.zstd
                            && !self.negotiated.has(capability::X_COMPRESS_ZSTD))
                            || (arrived.header.mode == Mode::SmallBatch
                                && !self.negotiated.has(capability::X_SMALL_BATCH)) =>
                    {
                        if self.negotiated.has(capability::MULTI_TRANSFER) {
                            super::client::protocol_error(self.conn);
                        }
                        Stop::Lost(crate::wire::WireError::BadHeader.into())
                    }
                    #[cfg(feature = "unstable-striped")]
                    Ok(arrived)
                        if arrived.header.mode == Mode::Striped
                            && !self.negotiated.has(capability::X_STRIPED) =>
                    {
                        if self.negotiated.has(capability::MULTI_TRANSFER) {
                            super::client::protocol_error(self.conn);
                        }
                        Stop::Lost(crate::wire::WireError::BadHeader.into())
                    }
                    Ok(arrived) => {
                        turns += 1;
                        let ours = arrived.header.transfer_id == self.offer.transfer_id;
                        if ours && arrived.header.mode == Mode::SmallBatch {
                            let reader = BatchReader::new(arrived.stream, arrived.first);
                            batch_headers.push(read_batch_header(reader, stops.token()));
                            continue;
                        }
                        if ours && arrived.header.mode == Mode::Range {
                            match fetches.arrived(arrived, stops.token()) {
                                Ok(job) => pieces.push(work(job, &intents, &meter, board)),
                                Err(arrived) => arrived.refuse(),
                            }
                            continue;
                        }
                        #[cfg(feature = "unstable-striped")]
                        if ours && arrived.header.mode == Mode::Striped {
                            let take_waiting = |id: &str| {
                                let plan = waiting.remove(id)?;
                                let Way::Save { to, .. } = plan.way else {
                                    waiting.insert(id.to_owned(), plan);
                                    return None;
                                };
                                Some((plan.item, to, plan.offset))
                            };
                            match striped
                                .arrived(
                                    arrived,
                                    take_waiting,
                                    &fetches,
                                    &mut told,
                                    stops.token(),
                                    &meter,
                                )
                                .await
                            {
                                Ok(job) => {
                                    stripe_jobs.push(striped::receive_stripe(job, &meter, board));
                                    continue;
                                }
                                Err(None) => continue,
                                Err(Some((id, reason))) => {
                                    let ended = Ended {
                                        id: id.clone(),
                                        result: Some(ItemResult::failed(&id, reason)),
                                        digest: None,
                                    };
                                    match self.note(ended, &mut settle).await {
                                        Ok(()) => continue,
                                        Err(error) => {
                                            stops.cancel();
                                            stopped = Some(Stop::Lost(error));
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        // Taken out: a second stream for a file finds nothing.
                        let item = arrived.header.item_id.as_str();
                        told.forget(item);
                        match ours.then(|| waiting.remove(item)).flatten() {
                            Some(plan) => {
                                #[cfg(feature = "unstable-striped")]
                                striped.mark_other_mode(&plan.item.id);
                                let stop = stops.token();
                                jobs.push(receive_file(arrived, plan, &intents, stop, &meter, board));
                            }
                            None => arrived.refuse(),
                        }
                        continue;
                    }
                    Err(error) => Stop::Lost(error),
                },
                Some((reader, next)) = batch_headers.next() => {
                    turns += 1;
                    match next {
                        BatchNext::Done => continue,
                        BatchNext::Truncated => {
                            reader.stop();
                            continue;
                        }
                        BatchNext::ProtocolError => {
                            reader.stop();
                            if self.negotiated.has(capability::MULTI_TRANSFER) {
                                super::client::protocol_error(self.conn);
                            }
                            Stop::Lost(crate::wire::WireError::BadHeader.into())
                        }
                        BatchNext::Record { item_id, file_len } => {
                            if !open {
                                reader.stop();
                                continue;
                            }
                            if let Some(plan) = waiting.remove(&item_id) {
                                let is_prove = matches!(plan.way, Way::Prove(_));
                                let ok = batch::eligible_receive(plan.item, plan.offset, is_prove)
                                    && plan.item.size == Some(file_len);
                                if !ok {
                                    reader.stop();
                                    let ended = Ended {
                                        id: item_id.clone(),
                                        result: Some(ItemResult::failed(
                                            &item_id,
                                            FailReason::NotReceived,
                                        )),
                                        digest: None,
                                    };
                                    match self.note(ended, &mut settle).await {
                                        Ok(()) => continue,
                                        Err(error) => {
                                            stops.cancel();
                                            stopped = Some(Stop::Lost(error));
                                            continue;
                                        }
                                    }
                                } else {
                                    told.forget(&item_id);
                                    #[cfg(feature = "unstable-striped")]
                                    striped.mark_other_mode(&item_id);
                                    let stop = stops.token();
                                    batch_bodies.push(receive_batch_item(
                                        reader,
                                        plan,
                                        file_len,
                                        &intents,
                                        stop,
                                        &meter,
                                        board,
                                    ));
                                    continue;
                                }
                            } else if let Some(expected_size) = stopped_batch.remove(&item_id) {
                                if file_len == expected_size {
                                    batch_drains.push(drain_batch_item(reader, stops.token()));
                                } else {
                                    reader.stop();
                                }
                                continue;
                            } else if fetches.contains(&item_id) {
                                reader.stop();
                                if fetches.halt(&item_id) {
                                    let ended = Ended {
                                        id: item_id.clone(),
                                        result: Some(ItemResult::failed(
                                            &item_id,
                                            FailReason::NotReceived,
                                        )),
                                        digest: None,
                                    };
                                    match self.note(ended, &mut settle).await {
                                        Ok(()) => continue,
                                        Err(error) => {
                                            stops.cancel();
                                            stopped = Some(Stop::Lost(error));
                                            continue;
                                        }
                                    }
                                } else {
                                    continue;
                                }
                            } else {
                                reader.stop();
                                continue;
                            }
                        }
                    }
                },
                Some((reader, ended, cont)) = batch_bodies.next() => {
                    turns += 1;
                    board.ended(&ended.id);
                    match self.note(ended, &mut settle).await {
                        Ok(()) => {
                            if cont && open {
                                batch_headers.push(read_batch_header(reader, stops.token()));
                            } else {
                                reader.stop();
                            }
                            continue;
                        }
                        Err(error) => {
                            reader.stop();
                            Stop::Lost(error)
                        }
                    }
                },
                Some((reader, drained)) = batch_drains.next() => {
                    turns += 1;
                    if drained && open {
                        batch_headers.push(read_batch_header(reader, stops.token()));
                    } else {
                        reader.stop();
                    }
                    continue;
                },
                Some(ended) = jobs.next() => {
                    turns += 1;
                    board.ended(&ended.id);
                    match self.note(ended, &mut settle).await {
                        Ok(()) => continue,
                        Err(error) => Stop::Lost(error),
                    }
                }
                Some(done) = pieces.next() => {
                    turns += 1;
                    let ended = match fetches.done(done) {
                        // After a stop, nothing new starts.
                        Next::Work(job) if open => {
                            pieces.push(work(job, &intents, &meter, board));
                            continue;
                        }
                        Next::Work(_) | Next::Nothing => continue,
                        Next::Stopped(id) => Ended { id, result: None, digest: None },
                        Next::Over(result, digest) => Ended {
                            id: result.id.clone(),
                            result: Some(result),
                            digest,
                        },
                    };
                    board.ended(&ended.id);
                    match self.note(ended, &mut settle).await {
                        Ok(()) => continue,
                        Err(error) => Stop::Lost(error),
                    }
                }
                #[cfg(feature = "unstable-striped")]
                Some(done) = stripe_jobs.next() => {
                    turns += 1;
                    let cancel_of = |id: &str| stops.halt_of(id) == Some(Halt::Cancel);
                    match striped.on_stripe_done(done, cancel_of).await {
                        RecvNext::Continue => continue,
                        RecvNext::Commit(commit) => {
                            stripe_commits.push(striped::commit_striped(commit, &intents));
                            continue;
                        }
                        RecvNext::Stopped(id) => {
                            board.ended(&id);
                            let ended = Ended {
                                id,
                                result: None,
                                digest: None,
                            };
                            match self.note(ended, &mut settle).await {
                                Ok(()) => continue,
                                Err(error) => Stop::Lost(error),
                            }
                        }
                        RecvNext::Settled { id, result } => {
                            board.ended(&id);
                            let ended = Ended {
                                id,
                                result: Some(result),
                                digest: None,
                            };
                            match self.note(ended, &mut settle).await {
                                Ok(()) => continue,
                                Err(error) => Stop::Lost(error),
                            }
                        }
                    }
                }
                #[cfg(feature = "unstable-striped")]
                Some(commit) = stripe_commits.next() => {
                    turns += 1;
                    striped.on_commit_done(&commit.id);
                    board.ended(&commit.id);
                    let ended = Ended {
                        id: commit.id,
                        result: Some(commit.result),
                        digest: commit.digest,
                    };
                    match self.note(ended, &mut settle).await {
                        Ok(()) => continue,
                        Err(error) => Stop::Lost(error),
                    }
                }
                heard = self.control.hear_short(), if hears => match heard {
                    Ok(Message::Progress(p)) if p.transfer_id == self.offer.transfer_id => {
                        told.hear(&p);
                        continue;
                    }
                    #[cfg(feature = "unstable-striped")]
                    Ok(Message::StripeDone(done)) => {
                        let take_waiting = |id: &str| {
                            let plan = waiting.remove(id)?;
                            let Way::Save { to, .. } = plan.way else {
                                waiting.insert(id.to_owned(), plan);
                                return None;
                            };
                            Some((plan.item, to, plan.offset))
                        };
                        match striped.on_done(done, take_waiting, &fetches, &mut told) {
                            Ok(Some(commit)) if open => {
                                stripe_commits.push(striped::commit_striped(commit, &intents));
                                continue;
                            }
                            Ok(Some(_)) | Ok(None) => continue,
                            Err(error) => Stop::Lost(error),
                        }
                    }
                    Ok(stop) => match control::Stop::heard(stop, &self.offer.transfer_id, &offered) {
                        Ok(stop) => {
                            #[cfg(feature = "unstable-striped")]
                            let halted = self.halt(stop, (&mut waiting, &mut fetches, &mut stopped_batch, &mut striped), &mut settle).await;
                            #[cfg(not(feature = "unstable-striped"))]
                            let halted = self.halt(stop, (&mut waiting, &mut fetches, &mut stopped_batch), &mut settle).await;
                            match halted {
                                Ok(None) => continue,
                                Ok(Some(stop)) => stop,
                                Err(error) => Stop::Lost(error),
                            }
                        },
                        Err(error) => Stop::Lost(error),
                    },
                    Err(error) => Stop::Lost(error),
                },
                stop = cancel.next(&mut seen), if hears => {
                    let late = !open && stop.halt != Halt::Cancel;
                    let Some(stop) = stop.within(&offered).filter(|_| !late) else {
                        continue;
                    };
                    let whole = stop.items.is_none();
                    let mut said = Ok(());
                    if can_pause || (whole && stop.halt == Halt::Cancel) {
                        let saying = self.control.say_stop(&self.offer.transfer_id, &stop);
                        let saying = n0_future::time::timeout(LAST_WORD, saying).await;
                        said = saying.map(drop).map_err(|_| Error::Timeout);
                    }
                    #[cfg(feature = "unstable-striped")]
                    let halted = self.halt(stop, (&mut waiting, &mut fetches, &mut stopped_batch, &mut striped), &mut settle).await;
                    #[cfg(not(feature = "unstable-striped"))]
                    let halted = self.halt(stop, (&mut waiting, &mut fetches, &mut stopped_batch), &mut settle).await;
                    match halted {
                        Err(error) => Stop::Lost(error),
                        Ok(Some(Stop::Paused)) if !can_pause => Stop::Left,
                        Ok(Some(stop)) => stop,
                        // Half a message may be on its way.
                        Ok(None) => match said {
                            Err(error) => Stop::Lost(error),
                            // A connection that is gone says so itself.
                            Ok(_) => continue,
                        },
                    }
                }
                _ = look.tick(), if open => {
                    meter.flush();
                    // shortcut: one clock for the whole transfer, so a file
                    // that stalls beside one that moves waits for that one;
                    // give each its own if that keeps anyone waiting.
                    //
                    // A sender that hashes first tells how far it is. One that
                    // never did has longer (§3.4).
                    #[cfg(feature = "unstable-striped")]
                    if fetches.busy() || striped.busy() {
                        turns += 1;
                    }
                    #[cfg(not(feature = "unstable-striped"))]
                    if fetches.busy() {
                        turns += 1;
                    }
                    let hashes = waiting.values().any(|plan| plan.offset > 0);
                    let mute = hashes && told.total() == 0;
                    let patience = if mute { HASHING } else { data_deadline() };
                    let advised = self.control.advise(board).await;
                    let stuck = matches!(advised, Err(Error::Timeout));
                    let items = meter.done() + board.changes();
                    if !stuck && !stall.over(items, turns + told.total(), patience) {
                        continue;
                    }
                    Stop::Silent
                }
            };
            // A file that is being given its name still gets it.
            stops.cancel();
            stopped = Some(now);
        }
    }

    /// Remembers how a file ended. One that can't be remembered is not told
    /// either (§9.3).
    async fn note(&mut self, ended: Ended, settle: &mut Settle<'_, 'a>) -> Result<(), Error> {
        let Some(result) = ended.result else {
            return self.halted(&ended.id, settle).await;
        };
        let noted = match &ended.digest {
            Some(digest) => self.journal.note_file(&result, digest),
            None => self.journal.note(&result),
        };
        settle.results.insert(ended.id, result);
        Ok(noted?)
    }

    /// Stops what `stop` names. `Some` if that is all of the transfer.
    #[cfg(feature = "unstable-striped")]
    async fn halt(
        &mut self,
        stop: control::Stop,
        (waiting, fetches, stopped_batch, striped): (
            &mut HashMap<String, Plan<'a>>,
            &mut Fetches<'a>,
            &mut HashMap<String, u64>,
            &mut StripedItems<'a>,
        ),
        settle: &mut Settle<'_, 'a>,
    ) -> Result<Option<Stop>, Error> {
        let Some(ids) = stop.items.clone() else {
            return Ok(Some(match stop.halt {
                Halt::Cancel => Stop::Cancelled,
                Halt::Pause(_) => Stop::Paused,
            }));
        };
        let is_cancel = stop.halt == Halt::Cancel;
        // A running one ends itself, unless it is being given its name.
        settle.stops.stop(stop);
        for id in &ids {
            let paused = settle
                .results
                .get(id)
                .is_some_and(|r| r.status == Status::Paused);
            if let Some(plan) = waiting.remove(id) {
                let is_prove = matches!(plan.way, Way::Prove(_));
                if batch::eligible_receive(plan.item, plan.offset, is_prove)
                    && let Some(size) = plan.item.size
                {
                    stopped_batch.insert(id.clone(), size);
                }
                self.halted(id, settle).await?;
            } else if fetches.halt(id)
                || matches!(striped.halt(id, is_cancel).await, HaltOutcome::SettledNow)
                || paused
            {
                self.halted(id, settle).await?;
            }
        }
        Ok(None)
    }

    #[cfg(not(feature = "unstable-striped"))]
    async fn halt(
        &mut self,
        stop: control::Stop,
        (waiting, fetches, stopped_batch): (
            &mut HashMap<String, Plan<'a>>,
            &mut Fetches<'a>,
            &mut HashMap<String, u64>,
        ),
        settle: &mut Settle<'_, 'a>,
    ) -> Result<Option<Stop>, Error> {
        let Some(ids) = stop.items.clone() else {
            return Ok(Some(match stop.halt {
                Halt::Cancel => Stop::Cancelled,
                Halt::Pause(_) => Stop::Paused,
            }));
        };
        // A running one ends itself, unless it is being given its name.
        settle.stops.stop(stop);
        for id in &ids {
            let paused = settle
                .results
                .get(id)
                .is_some_and(|r| r.status == Status::Paused);
            if let Some(plan) = waiting.remove(id) {
                let is_prove = matches!(plan.way, Way::Prove(_));
                if batch::eligible_receive(plan.item, plan.offset, is_prove)
                    && let Some(size) = plan.item.size
                {
                    stopped_batch.insert(id.clone(), size);
                }
                self.halted(id, settle).await?;
            } else if fetches.halt(id) || paused {
                self.halted(id, settle).await?;
            }
        }
        Ok(None)
    }

    /// Settles an item that was stopped by name, and runs no more.
    async fn halted(&mut self, id: &str, settle: &mut Settle<'_, 'a>) -> Result<(), Error> {
        let status = match settle.stops.halt_by_name(id) {
            Some(Halt::Cancel) => Status::Cancelled,
            Some(Halt::Pause(_)) => Status::Paused,
            // All of it was stopped, and that decides.
            None => return Ok(()),
        };
        // A file that only has to be proved is saved, and stays.
        let taken = settle.taken.get(id);
        if let (Status::Cancelled, Some(item), Some(to)) = (status, taken, self.destination) {
            // `open` from 0 throws away what is there.
            if to.partial(item).await.is_some()
                && let Ok(part) = to.open(item, 0).await
            {
                part.discard().await;
            }
            self.journal.drop_item(id)?;
        }
        settle
            .results
            .insert(id.to_owned(), ItemResult::new(id, status));
        Ok(())
    }
}

/// What `files` needs to settle an item that ended or was stopped.
struct Settle<'s, 'a> {
    taken: HashMap<&'a str, &'a Item>,
    stops: &'s Canceller,
    results: &'s mut HashMap<String, ItemResult>,
}

/// How one file's stream ended.
struct Ended {
    id: String,
    /// `None` when it was stopped.
    result: Option<ItemResult>,
    /// Of a file that this attempt saved.
    digest: Option<blake3::Hash>,
}

async fn receive_file(
    arrived: Arrived,
    plan: Plan<'_>,
    intents: &Arc<Intents>,
    stop: Cancel,
    meter: &Meter,
    board: &Board,
) -> Ended {
    let item = plan.item;
    let ended = |result, digest| Ended {
        id: item.id.clone(),
        result,
        digest,
    };
    let failed = |reason| ended(Some(ItemResult::failed(&item.id, reason)), None);
    let (offset, body_len) = (arrived.header.offset, arrived.header.body_len);
    // The rest that was asked for, or the whole file (§7.3).
    let agreed = offset == plan.offset || offset == 0;
    let unpack = arrived.header.zstd.then(Unpack::new).transpose();
    let fits = agreed && body_len == item.size.map(|size| size - offset);
    let (true, Ok(unpack)) = (fits, unpack) else {
        arrived.refuse();
        return failed(FailReason::NotReceived);
    };
    let (to, record, hasher) = match plan.way {
        Way::Save { to, record, hasher } => (to, record, hasher),
        Way::Prove(digest) => {
            let proved = tokio::select! {
                biased;
                () = stop.halted(&item.id) => return ended(None, None),
                proved = prove(arrived, digest, meter, unpack) => proved,
            };
            return match proved {
                Ok(()) => ended(Some(ItemResult::new(&item.id, Status::Saved)), None),
                Err(reason) => failed(reason),
            };
        }
    };
    let size = item
        .size
        .filter(|size| record && offset == 0 && *size > GROUP);
    let recorded = match size {
        Some(size) => to
            .parts(item, false)
            .await
            .map(|opened| Writer::Record(opened.file, size)),
        None => None,
    };
    let opened = match recorded {
        Some(writer) => Ok(writer),
        None => to.open(item, offset).await.map(Writer::Stream),
    };
    let mut writer = match opened {
        Ok(writer) => writer,
        Err(reason) => {
            arrived.refuse();
            return failed(reason);
        }
    };
    meter.resumed(offset);
    let Arrived {
        mut stream, first, ..
    } = arrived;
    let here = AtomicU64::new(offset);
    let moved = |len| {
        meter.add(len);
        board.moved(&item.id, here.fetch_add(len, Relaxed) + len);
    };
    let packed = unpack.is_some();
    let mut digest;
    let mut body = match &mut writer {
        Writer::Stream(stream) => {
            digest = hasher
                .filter(|_| offset == plan.offset)
                .map(|boxed| *boxed)
                .unwrap_or_default();
            Body::new(&mut **stream, &mut digest, body_len, &moved)
        }
        Writer::Record(file, size) => Body::recording(&**file, *size, &moved),
    };
    if let Some(unpack) = unpack {
        body = body.unpacked(unpack);
    }
    let read = body.read(&mut stream, first, stop.halted(&item.id)).await;
    // Dropping it asks the sender to stop, with code 0.
    drop(stream);
    let reason = match read {
        Ok(digest) => {
            let offered = item.blake3.as_deref();
            if offered.is_none_or(|b| b == digest.to_hex().as_str()) {
                let intent = intents.of(&item.id, digest);
                let mut result = match writer {
                    Writer::Stream(stream) => stream.commit(intent).await,
                    Writer::Record(file, _) => file.commit(intent).await,
                };
                result.id.clone_from(&item.id);
                return ended(Some(result), Some(digest));
            }
            FailReason::HashMismatch
        }
        // A pipe can't be read again from inside.
        Err(cut @ (Cut::Stopped | Cut::Short)) => {
            // A few bytes of a packed stream can make most of the file (§11.6).
            if item.size.is_some() && !packed {
                // A part writer keeps its bytes when dropped.
                if let Writer::Stream(stream) = writer {
                    stream.keep().await;
                }
            } else {
                writer.discard().await;
            }
            // The reset of a stream can overtake the word that says why.
            let why = n0_future::time::timeout(CROSSING, stop.halted(&item.id));
            return match cut {
                Cut::Short if why.await.is_err() => failed(FailReason::NotReceived),
                _ => ended(None, None),
            };
        }
        Err(Cut::TooMuch) => FailReason::NotReceived,
        Err(Cut::Damaged) => FailReason::HashMismatch,
        Err(Cut::Storage(reason)) => reason,
    };
    writer.discard().await;
    failed(reason)
}

async fn read_batch_header(mut reader: BatchReader, stop: Cancel) -> (BatchReader, BatchNext) {
    let next = tokio::select! {
        biased;
        () = stop.halted_all() => BatchNext::Truncated,
        next = reader.next_header() => next,
    };
    (reader, next)
}

async fn drain_record_unless(reader: &mut BatchReader, stop: &Cancel) -> bool {
    tokio::select! {
        biased;
        () = stop.halted_all() => false,
        ok = reader.drain_record() => ok,
    }
}

async fn drain_batch_item(mut reader: BatchReader, stop: Cancel) -> (BatchReader, bool) {
    let drained = drain_record_unless(&mut reader, &stop).await;
    (reader, drained)
}

/// Receives, verifies, and commits one item record from a `mode = 2` batch
/// stream (§11.9). Returns `(reader, ended, continue_reading)`.
async fn receive_batch_item(
    mut reader: BatchReader,
    plan: Plan<'_>,
    file_len: u64,
    intents: &Arc<Intents>,
    stop: Cancel,
    meter: &Meter,
    board: &Board,
) -> (BatchReader, Ended, bool) {
    let item = plan.item;
    let ended = |result, digest| Ended {
        id: item.id.clone(),
        result,
        digest,
    };
    let failed = |reason| ended(Some(ItemResult::failed(&item.id, reason)), None);
    let Way::Save { to, .. } = plan.way else {
        return (reader, failed(FailReason::NotReceived), false);
    };
    if stop.halt_of(&item.id).is_some() {
        let cont = drain_record_unless(&mut reader, &stop).await;
        return (reader, ended(None, None), cont);
    }
    let mut writer = match to.open(item, 0).await {
        Ok(writer) => writer,
        Err(reason) => {
            let cont = drain_record_unless(&mut reader, &stop).await;
            return (reader, failed(reason), cont);
        }
    };
    let here = AtomicU64::new(0);
    let moved = |len| {
        meter.add(len);
        board.moved(&item.id, here.fetch_add(len, Relaxed) + len);
    };
    let read = tokio::select! {
        biased;
        () = stop.halted(&item.id) => Err(None),
        read = reader.read_body(file_len, &mut *writer, &moved) => read.map_err(Some),
    };
    match read {
        Ok(digest) => {
            let offered = item.blake3.as_deref();
            if offered.is_none_or(|b| b == digest.to_hex().as_str()) {
                let intent = intents.of(&item.id, digest);
                let mut result = writer.commit(intent).await;
                result.id.clone_from(&item.id);
                let digest = result.arrived().then_some(digest);
                return (reader, ended(Some(result), digest), true);
            }
            writer.discard().await;
            (reader, failed(FailReason::HashMismatch), true)
        }
        Err(Some(BatchBodyError::HashMismatch)) => {
            writer.discard().await;
            (reader, failed(FailReason::HashMismatch), true)
        }
        Err(Some(BatchBodyError::Storage { reason, drained })) => {
            writer.discard().await;
            (reader, failed(reason), drained)
        }
        Err(Some(BatchBodyError::Truncated)) => {
            // Batch items keep no partial file (§11.9 rule 6).
            writer.discard().await;
            let why = n0_future::time::timeout(CROSSING, stop.halted(&item.id));
            if why.await.is_err() {
                (reader, failed(FailReason::NotReceived), false)
            } else {
                (reader, ended(None, None), false)
            }
        }
        Err(None) => {
            writer.discard().await;
            let cont = if stop.halt().is_some() {
                false
            } else {
                drain_record_unless(&mut reader, &stop).await
            };
            (reader, ended(None, None), cont)
        }
    }
}

/// Whether the sender's file still has `digest`, from a stream with only that
/// or with the whole file. Nothing is written.
async fn prove(
    arrived: Arrived,
    digest: &str,
    meter: &Meter,
    mut unpack: Option<Unpack>,
) -> Result<(), FailReason> {
    let Arrived {
        header,
        mut stream,
        first,
    } = arrived;
    let mut hasher = blake3::Hasher::new();
    let mut tail = BytesMut::from(first);
    let (mut seen, expected) = (0, header.body_len.unwrap_or(0));
    // Proving an earlier receipt usually needs only the trailer and FIN.
    let capacity = expected.min(64 * 1024) as usize + TRAILER;
    loop {
        // The last 32 bytes can be the digest.
        let body = tail.split_to(tail.len().saturating_sub(TRAILER));
        let mut take = |bytes: &[u8]| {
            hasher.update(bytes);
            seen += bytes.len() as u64;
            meter.add(bytes.len() as u64);
            (seen <= expected)
                .then_some(())
                .ok_or(FailReason::NotReceived)
        };
        match &mut unpack {
            None => take(&body)?,
            Some(unpack) => {
                let mut used = 0;
                let bad = |_| FailReason::NotReceived;
                while let Some(piece) = unpack.next(&body, &mut used).map_err(bad)? {
                    take(&piece)?;
                }
            }
        }
        let ended = unpack.as_ref().is_none_or(Unpack::done);
        drop(body);
        if tail.capacity() - tail.len() < capacity.min(16 * 1024) {
            tail.reserve(capacity);
        }
        match stream.read_buf(&mut tail).await {
            Ok(0) if seen == expected && tail.len() == TRAILER && ended => break,
            Ok(0) | Err(_) => return Err(FailReason::NotReceived),
            Ok(_) => {}
        }
    }
    let told = data_encoding::HEXLOWER.encode(&tail);
    let whole = header.offset > 0 || hasher.finalize().as_bytes()[..] == tail[..];
    let same = told == digest && whole;
    same.then_some(()).ok_or(FailReason::HashMismatch)
}

/// Tells the sender the results. If the session has only this transfer, stays
/// until the sender ends the connection (§4.2, rule 3).
pub(crate) async fn tell(
    conn: &Connection,
    control: &mut Control,
    offer: &Offer,
    limits: &Limits,
    results: &[ItemResult],
) -> Result<(), Error> {
    for (page, items) in paging::pages(offer.delivery(), offer.snapshot(), results, limits) {
        let complete = Complete::new(&offer.transfer_id, items).paged(page);
        control.say(&Message::Complete(complete)).await?;
    }
    if control.has(capability::MULTI_TRANSFER) {
        return Ok(());
    }
    let stay = async {
        loop {
            // These were on their way: too late to change a result (§6.2).
            match control.hear_short().await {
                Ok(Message::Cancel(c)) if c.transfer_id == offer.transfer_id => {}
                Ok(Message::Pause(p)) if p.transfer_id == offer.transfer_id => {}
                Ok(Message::Progress(p)) if p.transfer_id == offer.transfer_id => {}
                #[cfg(feature = "unstable-striped")]
                Ok(ref msg) if striped::is_crossing_done(msg, &offer.transfer_id) => {}
                Ok(_) => return Err(Error::Unexpected),
                Err(error @ Error::Protocol(_)) => return Err(error),
                Err(_) => {
                    conn.closed().await;
                    return Ok(());
                }
            }
        }
    };
    n0_future::time::timeout(LAST_WORD, stay)
        .await
        .unwrap_or(Ok(()))
}
