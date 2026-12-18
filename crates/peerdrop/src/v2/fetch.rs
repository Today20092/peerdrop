//! The files that a receiver takes in ranges (§7.4): what it asks for, and
//! when a file is whole. `receive` runs the streams.
//!
//! Nothing is remembered of which groups are there. An attempt looks at the
//! disk and believes what fits the digest.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use super::pieces::{Claim, PROBES, Torn, missing, take};
use super::progress::Board;
use super::ranges::{self, GROUP, GroupRange, MAX_RANGES, groups, range_of};
use super::streams::Arrived;
use super::{AcceptItem, FrameLimits, Limits, RangeRequest};
use crate::control::{Cancel, Canceller, Meter};
use crate::delivery::Intents;
use crate::parts::PartWriter;
use crate::receive::Destination;
use crate::wire::{FailReason, Item, ItemResult};

/// The least and the most groups of one range: 1 MiB and 64 MiB.
const PIECE: (u64, u64) = (64, 4096);

/// One file that comes in ranges.
struct Fetch<'a> {
    item: &'a Item,
    claim: Claim,
    file: Handle<'a>,
    /// Not asked for yet, in order.
    want: VecDeque<GroupRange>,
    /// Asked for, and no stream came yet.
    open: Vec<GroupRange>,
    running: usize,
    /// To check once every range is here: the first groups, which an earlier
    /// attempt wrote in order, as their hashes hang on those of the rest, or
    /// the parts of an older file that a probe was asked for (§9.6).
    check: Vec<GroupRange>,
    /// The bytes here may be those of an older file.
    reuse: bool,
    /// How many times it was probed (§9.6).
    probed: u8,
    /// This side checks or saves the file, so the sender has nothing to send.
    busy: bool,
    /// Someone paused or cancelled the file: nothing new starts.
    halted: bool,
    /// How often a range failed, by the group where it did.
    failed: HashMap<u64, u8>,
    /// How many ranges fit one message.
    room: usize,
    /// For the streams of this file.
    stop: Canceller,
}

/// Opens a file only while something works on it, so that thousands of
/// accepted files are not all open.
#[derive(Clone)]
struct Handle<'a> {
    to: &'a dyn Destination,
    open: Arc<tokio::sync::Mutex<Option<Weak<dyn PartWriter>>>>,
}

impl Handle<'_> {
    async fn get(&self, item: &Item) -> Option<Arc<dyn PartWriter>> {
        let mut open = self.open.lock().await;
        if let Some(file) = open.as_ref().and_then(Weak::upgrade) {
            return Some(file);
        }
        let file = self.to.parts(item, true).await?.file;
        *open = Some(Arc::downgrade(&file));
        Some(file)
    }
}

/// Work on one file, for [`work`].
pub(super) struct Job<'a> {
    item: &'a Item,
    claim: Claim,
    file: Handle<'a>,
    /// Whether the bytes here may be an older file's, and may be probed.
    reuse: (bool, bool),
    what: Work,
}

enum Work {
    Take(Box<Arrived>, GroupRange, [Cancel; 2]),
    Check(Vec<GroupRange>),
    Commit,
}

pub(super) struct Done {
    id: String,
    how: How,
}

enum How {
    Took(GroupRange, u64, Result<(), Torn>),
    /// What to ask for, and what to check again once it is here.
    Missing(Vec<GroupRange>, Vec<GroupRange>),
    Saved(ItemResult),
}

pub(super) async fn work(
    job: Job<'_>,
    intents: &Arc<Intents>,
    meter: &Meter,
    board: &Board,
) -> Done {
    let (item, claim) = (job.item, job.claim);
    let file = job.file.get(item).await;
    let how = match (job.what, file) {
        (Work::Take(arrived, range, stop), Some(file)) => {
            let (upto, end) = take(*arrived, &*file, claim, range, &stop, meter).await;
            How::Took(range, upto, end)
        }
        (Work::Take(_, range, _), None) => {
            How::Took(range, range.0, Err(Torn::Storage(FailReason::NotSaved)))
        }
        (Work::Check(ranges), Some(file)) => {
            let hashed = |n| board.hashed(&item.id, claim.1, n);
            let (mut want, mut again) = (Vec::new(), Vec::new());
            for range in ranges {
                let (missing, probes) = missing(&*file, claim, range, &hashed, job.reuse).await;
                want.extend(missing);
                again.extend(probes);
            }
            want.sort_unstable();
            How::Missing(want, again)
        }
        (Work::Check(ranges), None) => How::Missing(ranges, Vec::new()),
        (Work::Commit, Some(file)) => How::Saved(file.commit(intents.of(&item.id, claim.0)).await),
        (Work::Commit, None) => How::Saved(ItemResult::failed(&item.id, FailReason::NotSaved)),
    };
    Done {
        id: item.id.clone(),
        how,
    }
}

/// What to do after [`Fetches::done`].
pub(super) enum Next<'a> {
    Nothing,
    Work(Job<'a>),
    /// Nothing of this file runs any more, as [`Fetches::halt`] wanted.
    Stopped(String),
    /// The file is over, with its digest if it was saved.
    Over(ItemResult, Option<blake3::Hash>),
}

pub(super) struct Fetches<'a> {
    transfer_id: &'a str,
    limits: FrameLimits,
    /// How many streams run at once.
    streams: u64,
    files: HashMap<String, Fetch<'a>>,
    /// Those that may have something to ask for.
    ready: Vec<String>,
}

impl<'a> Fetches<'a> {
    pub(super) fn new(transfer_id: &'a str, limits: &Limits) -> Self {
        Self {
            transfer_id,
            limits: FrameLimits::of(limits),
            streams: limits.max_concurrent_streams,
            files: HashMap::new(),
            ready: Vec::new(),
        }
    }

    /// Plans to take `item` in ranges and puts the first one in `want`, if
    /// that is the way to get what is missing. `resume` says whether what an
    /// earlier attempt left may be used, and `reuse` that it is an older file
    /// (§9.6); `hashed` hears how much of it was checked.
    pub(super) async fn plan(
        &mut self,
        to: &'a dyn Destination,
        item: &'a Item,
        (resume, reuse): (bool, bool),
        want: &mut AcceptItem,
        hashed: &(dyn Fn(u64) + Sync),
    ) -> bool {
        let (Some(size), Some(root)) = (item.size, ranges::root(item.blake3.as_deref())) else {
            return false;
        };
        if size <= GROUP {
            return false;
        }
        let (claim, all) = ((root, size), groups(size));
        let old = if resume {
            to.parts(item, true).await
        } else {
            None
        };
        let (mut missing, check) = match old {
            Some(old) if reuse && old.len > 0 => {
                missing(&*old.file, claim, (0, all), hashed, (true, true)).await
            }
            Some(old) if old.outboard && old.len > 0 => {
                if old.len >= size {
                    (
                        missing(&*old.file, claim, (0, all), hashed, (false, false))
                            .await
                            .0,
                        vec![],
                    )
                } else {
                    let there = old.len / GROUP;
                    (vec![(there, all)], vec![(0, there)])
                }
            }
            // Only its whole start can be checked (§7.2).
            Some(old) if old.len > 0 => return false,
            _ if to.parts(item, false).await.is_none() => return false,
            _ => (vec![(0, all)], vec![]),
        };
        if missing.is_empty() {
            // All is here, and a request has to ask for something.
            missing.push((all - 1, all));
        }
        let mut pieces = self.cut(&missing, all);
        // The size is only a claim until the last group is checked (§7.5).
        let first = match pieces.last() {
            Some(last) if last.1 == all => pieces.len() - 1,
            _ => 0,
        };
        let open = vec![pieces.remove(first)];
        want.ranges = Some(open.clone());
        let fetch = Fetch {
            item,
            claim,
            file: Handle {
                to,
                open: Arc::default(),
            },
            want: pieces.into(),
            open,
            running: 0,
            check,
            reuse,
            probed: 0,
            busy: false,
            halted: false,
            failed: HashMap::new(),
            room: RangeRequest::room(self.transfer_id, &item.id, all, self.limits),
            stop: Canceller::default(),
        };
        self.files.insert(item.id.clone(), fetch);
        self.ready.push(item.id.clone());
        true
    }

    /// Cuts ranges so that as many streams as may run share the work, and
    /// group `all - 1` comes by itself.
    fn cut(&self, missing: &[GroupRange], all: u64) -> Vec<GroupRange> {
        let total: u64 = missing.iter().map(|(start, end)| end - start).sum();
        let piece = total.div_ceil(self.streams.max(1));
        let piece = piece.clamp(PIECE.0, PIECE.1);
        let mut pieces = Vec::new();
        for &(mut start, end) in missing {
            let last = if end == all { end - 1 } else { end };
            while start < last {
                let to = last.min(start + piece);
                pieces.push((start, to));
                start = to;
            }
            if start < end {
                pieces.push((start, end));
            }
        }
        pieces
    }

    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Starts nothing more of a file that was paused or cancelled. Returns
    /// whether it is over with that: otherwise [`Fetches::done`] says when, or
    /// the file is being given its name and is saved.
    pub(super) fn halt(&mut self, id: &str) -> bool {
        let Some(fetch) = self.files.get_mut(id) else {
            return false;
        };
        fetch.halted = true;
        fetch.want.clear();
        fetch.open.clear();
        let idle = fetch.running == 0 && !fetch.busy;
        if idle {
            self.files.remove(id);
        }
        idle
    }

    /// Whether this side works on a file that the sender waits for.
    pub(super) fn busy(&self) -> bool {
        self.files.values().any(|fetch| fetch.busy)
    }

    /// The bytes that are still to come.
    pub(super) fn missing(&self) -> u64 {
        let bytes = self.files.values().flat_map(|fetch| {
            let ranges = fetch.want.iter().chain(&fetch.open);
            ranges.map(|range| ranges::span(*range, fetch.claim.1).1)
        });
        bytes.sum()
    }

    /// What to ask for now. No item has more than [`MAX_RANGES`] open, and the
    /// next ones are asked for in good time.
    pub(super) fn ask(&mut self) -> Vec<RangeRequest> {
        let mut requests = Vec::new();
        for id in std::mem::take(&mut self.ready) {
            let Some(fetch) = self.files.get_mut(&id) else {
                continue;
            };
            loop {
                let open = fetch.open.len() + fetch.running;
                if fetch.want.is_empty() || open > MAX_RANGES / 2 {
                    break;
                }
                let most = fetch.room.min(MAX_RANGES - open);
                let ranges: Vec<_> = fetch.want.drain(..fetch.want.len().min(most)).collect();
                fetch.open.extend(&ranges);
                requests.push(RangeRequest {
                    transfer_id: self.transfer_id.to_owned(),
                    item_id: id.clone(),
                    ranges,
                });
            }
        }
        requests
    }

    /// The work for a stream, or the stream itself if it fits no open range.
    /// `all` stops every stream of the transfer.
    pub(super) fn arrived(
        &mut self,
        arrived: Arrived,
        all: Cancel,
    ) -> Result<Job<'a>, Box<Arrived>> {
        let header = &arrived.header;
        let fetch = self.files.get_mut(&header.item_id);
        let found = fetch.and_then(|fetch| {
            let range = range_of(header.offset, header.body_len, fetch.claim.1)?;
            let at = fetch.open.iter().position(|open| *open == range)?;
            fetch.open.swap_remove(at);
            fetch.running += 1;
            Some((fetch, range))
        });
        let arrived = Box::new(arrived);
        let Some((fetch, range)) = found else {
            return Err(arrived);
        };
        let stop = [fetch.stop.token(), all];
        Ok(fetch.job(Work::Take(arrived, range, stop)))
    }

    pub(super) fn done(&mut self, done: Done) -> Next<'a> {
        self.ready.push(done.id.clone());
        // It may have been given up meanwhile.
        let Some(fetch) = self.files.get_mut(&done.id) else {
            return Next::Nothing;
        };
        if fetch.halted && !matches!(done.how, How::Saved(_)) {
            fetch.running = fetch.running.saturating_sub(1);
            if fetch.running > 0 {
                return Next::Nothing;
            }
            self.files.remove(&done.id);
            return Next::Stopped(done.id);
        }
        let give_up = match done.how {
            How::Saved(mut result) => {
                let digest = result.arrived().then_some(fetch.claim.0);
                self.files.remove(&done.id);
                result.id = done.id;
                return Next::Over(result, digest);
            }
            How::Missing(missing, again) => {
                let pieces = self.cut(&missing, u64::MAX);
                let Some(fetch) = self.files.get_mut(&done.id) else {
                    return Next::Nothing;
                };
                fetch.want = pieces.into();
                fetch.probed += u8::from(!again.is_empty());
                fetch.check = again;
                fetch.busy = false;
                return fetch.next();
            }
            How::Took(range, upto, end) => {
                fetch.running -= 1;
                match end {
                    Ok(()) => None,
                    Err(Torn::Stopped) => return Next::Nothing,
                    Err(Torn::Storage(reason)) => Some(reason),
                    Err(torn) => fetch.again(range, upto, torn),
                }
            }
        };
        let Some(reason) = give_up else {
            return fetch.next();
        };
        // What was checked stays for another attempt.
        fetch.stop.cancel();
        self.files.remove(&done.id);
        Next::Over(ItemResult::failed(&done.id, reason), None)
    }
}

impl<'a> Fetch<'a> {
    fn job(&self, what: Work) -> Job<'a> {
        Job {
            item: self.item,
            claim: self.claim,
            file: self.file.clone(),
            reuse: (self.reuse, self.probed < PROBES),
            what,
        }
    }

    /// Wants what is missing of a range again, unless it failed there twice.
    fn again(&mut self, range: GroupRange, upto: u64, torn: Torn) -> Option<FailReason> {
        // With bytes behind it, a range did not arrive, though all of it came.
        let from = if upto == range.1 { range.0 } else { upto };
        let failures = self.failed.entry(from).or_default();
        *failures += 1;
        if *failures >= 2 {
            return Some(match torn {
                Torn::Differs => FailReason::HashMismatch,
                _ => FailReason::NotReceived,
            });
        }
        let at = self.want.partition_point(|want| want.0 < from);
        self.want.insert(at, (from, range.1));
        None
    }

    /// Once every range arrived: checks what was here before, then saves.
    fn next(&mut self) -> Next<'a> {
        if !self.want.is_empty() || !self.open.is_empty() || self.running > 0 {
            return Next::Nothing;
        }
        self.busy = true;
        let check = std::mem::take(&mut self.check);
        match check.is_empty() {
            true => Next::Work(self.job(Work::Commit)),
            false => Next::Work(self.job(Work::Check(check))),
        }
    }
}
