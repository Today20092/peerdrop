//! The file receiver's side of a transfer (§6.2, §7.3), whoever connected.

use std::collections::HashMap;

use bytes::BytesMut;
use iroh::endpoint::Connection;
use n0_future::{FuturesUnordered, StreamExt};

use super::fetch::{Fetches, Next, work};
use super::frame::{HASHING, data_deadline};
use super::pieces::Recorded;
use super::ranges::GROUP;
use super::route::lost;
use super::session::{Control, Quiet};
use super::streams::{Arrived, Streams};
use super::{Accept, CancelReason, Complete, Message, Mode, Negotiated, Offer, capability};
use crate::control::{Cancel, Canceller, Error, Event, Events, LAST_WORD, Meter};
use crate::delivery::Journal;
use crate::receive::{Body, Cut, Destination, ItemWriter, kept};
use crate::wire::{FailReason, Item, ItemKind, ItemResult, Status, TRAILER};

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    pub(crate) negotiated: &'a Negotiated,
    pub(crate) control: &'a mut Control,
    pub(crate) streams: &'a mut Streams,
    pub(crate) offer: &'a Offer,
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
        /// Fed with the part that is here.
        hasher: Box<blake3::Hasher>,
    },
    /// Only to see whether the sender's file still has this digest.
    Prove(&'a str),
}

impl<'a> Run<'a> {
    /// Accepts the items, takes their bytes, and notes each one that arrived.
    /// Telling the sender is the caller's, once the journal is written.
    pub(crate) async fn go(mut self) -> Outcome {
        let mut fetches = Fetches::new(&self.offer.transfer_id, self.negotiated.limits());
        let (plans, accept) = self.plan(&mut fetches).await;
        let mut results = HashMap::new();
        let stop = match self.control.say(&Message::Accept(accept)).await {
            Ok(()) => {
                self.events.emit(Event::Accepted);
                match self.folders(&mut results).await {
                    Ok(()) => self.files(plans, fetches, &mut results).await,
                    Err(error) => Some(Stop::Lost(error)),
                }
            }
            Err(error) => Some(Stop::Lost(error)),
        };
        let cancelled = matches!(stop, Some(Stop::Cancelled));
        let unfinished = |id: &str| {
            if cancelled {
                ItemResult::new(id, Status::Cancelled)
            } else {
                ItemResult::failed(id, FailReason::NotReceived)
            }
        };
        let mut lost = match stop {
            Some(Stop::Lost(error)) => Some(error),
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

    /// What each file's stream must carry, and the `accept` that asks for it:
    /// the rest of what is here (§7.2), or no more than a proof (§9.4). Files
    /// that come in ranges go to `fetches`.
    async fn plan(&mut self, fetches: &mut Fetches<'a>) -> (HashMap<String, Plan<'a>>, Accept) {
        let record = self.negotiated.has(capability::BAO_RANGES);
        let ids = self.take.iter().map(|item| &item.id);
        let ids = ids.chain(self.prove.iter().map(|(item, _)| &item.id));
        let mut accept = Accept::new(&self.offer.transfer_id, ids.map(String::as_str));
        let mut plans = HashMap::new();
        let wants = &mut accept.items;
        for (item, want) in self.take.iter().zip(wants.iter_mut()) {
            let Some(to) = self.destination.filter(|_| item.kind == ItemKind::File) else {
                continue;
            };
            if record && fetches.plan(to, item, self.resume, want).await {
                continue;
            }
            let (offset, hasher) = if self.resume {
                kept(to, item).await
            } else {
                (0, blake3::Hasher::new())
            };
            if offset > 0 {
                want.offset = Some(offset);
                want.prefix_blake3 = Some(hasher.finalize().to_hex().to_string());
            }
            let hasher = Box::new(hasher);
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
        (plans, accept)
    }

    /// Makes the empty folders.
    async fn folders(&mut self, results: &mut HashMap<String, ItemResult>) -> Result<(), Error> {
        let Some(destination) = self.destination else {
            return Ok(());
        };
        for item in self.take.iter().filter(|i| i.kind == ItemKind::Dir) {
            let mut made = destination.dir(item).await;
            made.id.clone_from(&item.id);
            self.journal.note(&made)?;
            results.insert(item.id.clone(), made);
        }
        Ok(())
    }

    /// Takes the files' streams until each one has ended, or something stops
    /// them all.
    async fn files(
        &mut self,
        mut waiting: HashMap<String, Plan<'a>>,
        mut fetches: Fetches<'a>,
        results: &mut HashMap<String, ItemResult>,
    ) -> Option<Stop> {
        let total = waiting.values();
        let total = total.map(|plan| plan.item.size.map(|size| size - plan.offset));
        let total = total.sum::<Option<u64>>();
        let total = total.map(|total| total + fetches.missing());
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let stop = Canceller::default();
        let (conn, routes) = (self.conn, self.negotiated.routes());
        let lost = lost(conn, |path| routes.payload_on(path));
        tokio::pin!(lost);
        let mut stopped = None;
        let mut jobs = FuturesUnordered::new();
        let mut pieces = FuturesUnordered::new();
        // What each running stream moves, and each one that starts or ends,
        // breaks the silence.
        let mut turns = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let cancel = self.cancel.clone();
        loop {
            let open = stopped.is_none();
            let idle = jobs.is_empty() && pieces.is_empty();
            if idle && (!open || waiting.is_empty() && fetches.is_empty()) {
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
            if ended.is_some() {
                stop.cancel();
                stopped = ended;
                continue;
            }
            let now = tokio::select! {
                error = &mut lost, if open => Stop::Lost(error),
                arrived = self.streams.next(), if open => match arrived {
                    Ok(arrived) => {
                        turns += 1;
                        let ours = arrived.header.transfer_id == self.offer.transfer_id;
                        if ours && arrived.header.mode == Mode::Range {
                            match fetches.arrived(arrived, stop.token()) {
                                Ok(job) => pieces.push(work(job, &meter)),
                                Err(arrived) => arrived.refuse(),
                            }
                            continue;
                        }
                        // Taken out: a second stream for a file finds nothing.
                        let item = arrived.header.item_id.as_str();
                        match ours.then(|| waiting.remove(item)).flatten() {
                            Some(plan) => {
                                jobs.push(receive_file(arrived, plan, stop.token(), &meter));
                            }
                            None => arrived.refuse(),
                        }
                        continue;
                    }
                    Err(error) => Stop::Lost(error),
                },
                Some(ended) = jobs.next() => {
                    turns += 1;
                    match self.note(ended, results) {
                        Ok(()) => continue,
                        Err(error) => Stop::Lost(error),
                    }
                }
                Some(done) = pieces.next() => {
                    turns += 1;
                    match fetches.done(done) {
                        // After a stop, nothing new starts.
                        Next::Work(job) if open => pieces.push(work(job, &meter)),
                        Next::Work(_) | Next::Nothing => {}
                        Next::Over(result, digest) => {
                            let ended = Ended {
                                id: result.id.clone(),
                                result: Some(result),
                                digest,
                            };
                            if let Err(error) = self.note(ended, results) {
                                stop.cancel();
                                stopped = Some(Stop::Lost(error));
                            }
                        }
                    }
                    continue;
                }
                heard = self.control.hear_short(), if open => match heard {
                    Ok(Message::Cancel(c)) if c.transfer_id == self.offer.transfer_id => {
                        Stop::Cancelled
                    }
                    Ok(Message::Progress(p)) if p.transfer_id == self.offer.transfer_id => continue,
                    Ok(_) => Stop::Lost(Error::Unexpected),
                    Err(error) => Stop::Lost(error),
                },
                () = cancel.cancelled(), if open => {
                    let id = &self.offer.transfer_id;
                    let said = super::Cancel::new(id, CancelReason::UserCancelled);
                    let _ = self.control.say(&Message::Cancel(said)).await;
                    Stop::Cancelled
                }
                _ = look.tick(), if open => {
                    // shortcut: one clock for the whole transfer, so a file
                    // that stalls beside one that moves waits for that one;
                    // give each its own if that keeps anyone waiting.
                    //
                    // The same for a sender that hashes: it could say so in
                    // `progress`, which nobody reads yet (#23).
                    if fetches.busy() {
                        turns += 1;
                    }
                    let hashes = waiting.values().any(|plan| plan.offset > 0);
                    let patience = if hashes { HASHING } else { data_deadline() };
                    if quiet.at(meter.done() + turns) < patience {
                        continue;
                    }
                    Stop::Silent
                }
            };
            // A file that is being given its name still gets it.
            stop.cancel();
            stopped = Some(now);
        }
    }

    /// Remembers how a file ended. One that can't be remembered is not told
    /// either (§9.3).
    fn note(
        &mut self,
        ended: Ended,
        results: &mut HashMap<String, ItemResult>,
    ) -> Result<(), Error> {
        let Some(result) = ended.result else {
            return Ok(());
        };
        let noted = match &ended.digest {
            Some(digest) => self.journal.note_file(&result, digest),
            None => self.journal.note(&result),
        };
        results.insert(ended.id, result);
        Ok(noted?)
    }
}

/// How one file's stream ended.
struct Ended {
    id: String,
    /// `None` when it was stopped.
    result: Option<ItemResult>,
    /// Of a file that this attempt saved.
    digest: Option<blake3::Hash>,
}

async fn receive_file(arrived: Arrived, plan: Plan<'_>, stop: Cancel, meter: &Meter) -> Ended {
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
    if !agreed || body_len != item.size.map(|size| size - offset) {
        arrived.refuse();
        return failed(FailReason::NotReceived);
    }
    let (to, record, hasher) = match plan.way {
        Way::Save { to, record, hasher } => (to, record, *hasher),
        Way::Prove(digest) => {
            let proved = tokio::select! {
                biased;
                () = stop.cancelled() => return ended(None, None),
                proved = prove(arrived, digest, meter) => proved,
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
        Some(size) => to.parts(item, false).await.map(|opened| {
            let writer: Box<dyn ItemWriter> = Box::new(Recorded::new(opened.file, size));
            writer
        }),
        None => None,
    };
    let opened = match recorded {
        Some(writer) => Ok(writer),
        None => to.open(item, offset).await,
    };
    let mut writer = match opened {
        Ok(writer) => writer,
        Err(reason) => {
            arrived.refuse();
            return failed(reason);
        }
    };
    meter.resumed(offset);
    let hasher = if offset == plan.offset {
        hasher
    } else {
        blake3::Hasher::new()
    };
    let Arrived {
        mut stream, first, ..
    } = arrived;
    let body = Body::new(&mut *writer, hasher, body_len, meter);
    let read = tokio::select! {
        biased;
        () = stop.cancelled() => Err(Cut::Stopped),
        read = body.read(&mut stream, first) => read,
    };
    // Dropping it asks the sender to stop, with code 0.
    drop(stream);
    let reason = match read {
        Ok(digest) => {
            let offered = item.blake3.as_deref();
            if offered.is_none_or(|b| b == digest.to_hex().as_str()) {
                let mut result = writer.commit().await;
                result.id.clone_from(&item.id);
                return ended(Some(result), Some(digest));
            }
            FailReason::HashMismatch
        }
        // A pipe can't be read again from inside.
        Err(cut @ (Cut::Stopped | Cut::Short)) => {
            if item.size.is_some() {
                writer.keep().await;
            } else {
                writer.discard().await;
            }
            return match cut {
                Cut::Stopped => ended(None, None),
                _ => failed(FailReason::NotReceived),
            };
        }
        Err(Cut::TooMuch) => FailReason::NotReceived,
        Err(Cut::Damaged) => FailReason::HashMismatch,
        Err(Cut::Storage(reason)) => reason,
    };
    writer.discard().await;
    failed(reason)
}

/// Whether the sender's file still has `digest`, from a stream with only that
/// or with the whole file. Nothing is written.
async fn prove(arrived: Arrived, digest: &str, meter: &Meter) -> Result<(), FailReason> {
    let Arrived {
        header,
        mut stream,
        first,
    } = arrived;
    let mut hasher = blake3::Hasher::new();
    let mut tail = BytesMut::from(first);
    let (mut seen, expected) = (0, header.body_len.unwrap_or(0));
    let mut buf = vec![0; 64 * 1024];
    loop {
        // The last 32 bytes can be the digest.
        let body = tail.split_to(tail.len().saturating_sub(TRAILER));
        hasher.update(&body);
        seen += body.len() as u64;
        meter.add(body.len() as u64);
        if seen > expected {
            return Err(FailReason::NotReceived);
        }
        match stream.read(&mut buf).await {
            Ok(Some(len)) => tail.extend_from_slice(&buf[..len]),
            Ok(None) if seen == expected && tail.len() == TRAILER => break,
            _ => return Err(FailReason::NotReceived),
        }
    }
    let told = data_encoding::HEXLOWER.encode(&tail);
    let whole = header.offset > 0 || hasher.finalize().as_bytes()[..] == tail[..];
    let same = told == digest && whole;
    same.then_some(()).ok_or(FailReason::HashMismatch)
}

/// Tells the sender the results, and stays until it ends the connection
/// (§4.2, rule 3).
pub(crate) async fn tell(
    conn: &Connection,
    control: &mut Control,
    offer: &Offer,
    results: Vec<ItemResult>,
) -> Result<(), Error> {
    let complete = Complete::new(&offer.transfer_id, results);
    control.say(&Message::Complete(complete)).await?;
    let stay = async {
        loop {
            // Both were on their way: too late to change a result (§6.2).
            match control.hear_short().await {
                Ok(Message::Cancel(c)) if c.transfer_id == offer.transfer_id => {}
                Ok(Message::Progress(p)) if p.transfer_id == offer.transfer_id => {}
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
