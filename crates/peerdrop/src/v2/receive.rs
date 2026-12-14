//! The file receiver's side of a transfer (§6.2, §7.3), whoever connected.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use iroh::endpoint::Connection;
use n0_future::{FuturesUnordered, StreamExt};

use super::frame::data_deadline;
use super::route::{Ours, Permissions, lost};
use super::session::{Control, Quiet, broken};
use super::streams::{Arrived, Streams};
use super::{Accept, CancelReason, Complete, Message, Mode, Offer};
use crate::control::{Cancel, Canceller, Error, Event, Events, LAST_WORD, Meter};
use crate::receive::{Body, Cut, Destination};
use crate::wire::{FailReason, Item, ItemKind, ItemResult, Status};

pub(crate) struct Run<'a> {
    pub(crate) conn: &'a Connection,
    /// What both policies allow.
    pub(crate) routes: Permissions,
    pub(crate) ours: &'a Ours,
    pub(crate) control: &'a mut Control,
    pub(crate) streams: &'a mut Streams,
    pub(crate) offer: &'a Offer,
    /// The items to take.
    pub(crate) take: &'a [Item],
    pub(crate) destination: &'a dyn Destination,
    pub(crate) cancel: Cancel,
    pub(crate) events: Events,
}

/// How a run ended.
pub(crate) struct Outcome {
    /// Every offered item's, in the order of the offer.
    pub(crate) results: Vec<ItemResult>,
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

impl Run<'_> {
    /// Accepts the items and takes their bytes. Telling the sender is the
    /// caller's.
    ///
    /// shortcut: every file is asked for whole, also when a part of it stayed
    /// from a connection that was lost; ask for the rest once v2 remembers
    /// deliveries.
    pub(crate) async fn go(mut self) -> Outcome {
        let ids = self.take.iter().map(|item| item.id.as_str());
        let accept = Accept::new(&self.offer.transfer_id, ids);
        let mut results = HashMap::new();
        let stop = match self.control.say(&Message::Accept(accept)).await {
            Ok(()) => {
                self.events.emit(Event::Accepted);
                for item in self.take.iter().filter(|i| i.kind == ItemKind::Dir) {
                    let mut made = self.destination.dir(item).await;
                    made.id.clone_from(&item.id);
                    results.insert(item.id.clone(), made);
                }
                self.files(&mut results).await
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
        for item in self.take {
            let missing = || unfinished(&item.id);
            results.entry(item.id.clone()).or_insert_with(missing);
        }
        if cancelled {
            self.destination.discard_partials().await;
        }
        // An empty folder it has no way to make is left out, not missing.
        let whole = |r: &ItemResult| r.arrived() || r.status == Status::Skipped;
        let whole = results.values().all(whole);
        if let Err(reason) = self.destination.finish(whole).await {
            for result in results.values_mut().filter(|r| r.arrived()) {
                *result = if cancelled {
                    ItemResult::new(&result.id, Status::Cancelled)
                } else {
                    ItemResult::failed(&result.id, reason)
                };
            }
        }
        let of = |item: &super::Item| {
            let known = results.remove(&item.id);
            known.unwrap_or_else(|| ItemResult::new(&item.id, Status::Skipped))
        };
        Outcome {
            results: self.offer.items.iter().map(of).collect(),
            cancelled,
            lost: match stop {
                Some(Stop::Lost(error)) => Some(error),
                _ => None,
            },
        }
    }

    /// Takes the files' streams until each one has ended, or something stops
    /// them all.
    async fn files(&mut self, results: &mut HashMap<String, ItemResult>) -> Option<Stop> {
        let files = self.take.iter().filter(|i| i.kind == ItemKind::File);
        let mut waiting: HashMap<&str, &Item> = files.map(|i| (i.id.as_str(), i)).collect();
        let total = waiting.values().map(|i| i.size).sum::<Option<u64>>();
        let meter = Meter::new(self.events.clone(), total.filter(|t| *t > 0));
        let stop = Canceller::default();
        let cut_off = AtomicBool::new(false);
        let (conn, routes) = (self.conn, self.routes);
        let lost = lost(conn, self.ours, |path| routes.payload_on(path));
        tokio::pin!(lost);
        let mut stopped = None;
        let mut jobs = FuturesUnordered::new();
        // What each running stream moves, and each one that starts or ends,
        // breaks the silence.
        let mut turns = 0;
        let mut quiet = Quiet::new();
        let mut look = n0_future::time::interval(Quiet::STEP);
        let cancel = self.cancel.clone();
        loop {
            let open = stopped.is_none();
            if jobs.is_empty() && (!open || waiting.is_empty()) {
                return stopped;
            }
            let now = tokio::select! {
                error = &mut lost, if open => Stop::Lost(error),
                arrived = self.streams.next(), if open => match arrived {
                    Ok(arrived) => {
                        turns += 1;
                        let ours = arrived.header.transfer_id == self.offer.transfer_id
                            && arrived.header.mode == Mode::Whole;
                        // Taken out: a second stream for a file finds nothing.
                        let item = arrived.header.item_id.as_str();
                        match ours.then(|| waiting.remove(item)).flatten() {
                            Some(item) => jobs.push(receive_file(
                                arrived,
                                item,
                                self.destination,
                                stop.token(),
                                (conn, &cut_off),
                                &meter,
                            )),
                            None => arrived.refuse(),
                        }
                        continue;
                    }
                    Err(error) => Stop::Lost(error),
                },
                Some((id, result)) = jobs.next() => {
                    turns += 1;
                    if let Some(result) = result {
                        results.insert(id, result);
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
                    if quiet.at(meter.done() + turns) < data_deadline() {
                        continue;
                    }
                    Stop::Silent
                }
            };
            // A file that is being given its name still gets it.
            cut_off.store(
                matches!(&now, Stop::Lost(error) if !broken(error)),
                Ordering::Relaxed,
            );
            stop.cancel();
            stopped = Some(now);
        }
    }
}

/// Takes one file's stream. `None` when it was stopped. What came of it stays
/// when the connection is over, or when it was stopped because it is `cut_off`.
async fn receive_file(
    arrived: Arrived,
    item: &Item,
    destination: &dyn Destination,
    stop: Cancel,
    (conn, cut_off): (&Connection, &AtomicBool),
    meter: &Meter,
) -> (String, Option<ItemResult>) {
    let failed = |reason| Some(ItemResult::failed(&item.id, reason));
    let id = item.id.clone();
    // Only a whole file was asked for (§7.3).
    let agreed = arrived.header.offset == 0 && arrived.header.body_len == item.size;
    if !agreed {
        arrived.refuse();
        return (id, failed(FailReason::NotReceived));
    }
    let mut writer = match destination.open(item, 0).await {
        Ok(writer) => writer,
        Err(reason) => {
            arrived.refuse();
            return (id, failed(reason));
        }
    };
    let Arrived {
        header,
        mut stream,
        first,
    } = arrived;
    let body = Body::new(&mut *writer, blake3::Hasher::new(), header.body_len, meter);
    let read = tokio::select! {
        biased;
        () = stop.cancelled() => Err(Cut::Stopped),
        read = body.read(&mut stream, first) => read,
    };
    let keep = match &read {
        Err(Cut::Stopped) => cut_off.load(Ordering::Relaxed),
        Err(Cut::Short) => conn.close_reason().is_some(),
        _ => false,
    };
    // Dropping it asks the sender to stop, with code 0.
    drop(stream);
    let reason = match read {
        Ok(digest) => {
            let offered = item.blake3.as_deref();
            if offered.is_none_or(|b| b == digest.to_hex().as_str()) {
                let mut result = writer.commit().await;
                result.id.clone_from(&item.id);
                return (id, Some(result));
            }
            Some(FailReason::HashMismatch)
        }
        Err(Cut::Stopped) => None,
        Err(Cut::Short | Cut::TooMuch) => Some(FailReason::NotReceived),
        Err(Cut::Damaged) => Some(FailReason::HashMismatch),
        Err(Cut::Storage(reason)) => Some(reason),
    };
    if keep {
        writer.keep().await;
    } else {
        writer.discard().await;
    }
    (id, reason.and_then(failed))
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
