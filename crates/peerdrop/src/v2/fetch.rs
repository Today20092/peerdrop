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
/// Matches `manifest::PAGE_BYTES` minus frame overhead so no single paged
/// `accept` entry exceeds a page.
const MAX_ACCEPT_RANGES_BYTES: usize = 512 * 1024 - 4096;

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
    /// Stopped before it was given its name.
    Stopped,
}

pub(super) async fn work(
    job: Job<'_>,
    intents: &Arc<Intents>,
    stop: Cancel,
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
        (Work::Commit, Some(_)) if stop.halt_of(&item.id).is_some() => How::Stopped,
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
    /// Remaining JSON byte budget for extra initial ranges across all items in
    /// `accept`, keeping both unpaged and paged `accept` frames within limits.
    accept_budget: usize,
    files: HashMap<String, Fetch<'a>>,
    /// Those that may have something to ask for.
    ready: Vec<String>,
}

impl<'a> Fetches<'a> {
    pub(super) fn new(transfer_id: &'a str, limits: &Limits) -> Self {
        let list = limits.max_list_bytes as usize;
        let accept_budget = (list / 4)
            .min(MAX_ACCEPT_RANGES_BYTES)
            .min(list.saturating_sub(4096));
        Self {
            transfer_id,
            limits: FrameLimits::of(limits),
            streams: limits.max_concurrent_streams,
            accept_budget,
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
        // No group shows what is behind the end, as in `kept`.
        let old = old.filter(|old| old.len <= size);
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
        let room = RangeRequest::room(self.transfer_id, &item.id, all, self.limits);
        // Worst-case JSON bytes for each additional `,[start,end]` entry.
        let each = 2 * (all.ilog10() as usize + 1) + 4;
        let limit = room.min(MAX_RANGES).min(1 + self.accept_budget / each);
        // The size is only a claim until the last group is checked (§7.5):
        // when the last group is still needed, ask for it alone in `accept` so
        // the sender starts it first (proving size and extending sparse/OPFS
        // partials early), while `ask()` immediately pipelines the remaining
        // ranges in a back-to-back `range_request` with zero extra RTT. When
        // resuming with the last group already verified on disk, batch initial
        // missing ranges directly into `accept` within the JSON byte budget.
        let has_last = pieces.last().is_some_and(|last| last.1 == all);
        let open = if has_last {
            vec![pieces.pop().expect("checked non-empty above")]
        } else if pieces.len() <= limit {
            std::mem::take(&mut pieces)
        } else {
            pieces.drain(..limit).collect()
        };
        let extra = open.len().saturating_sub(1);
        self.accept_budget = self
            .accept_budget
            .saturating_sub(extra.saturating_mul(each));
        want.ranges = Some(open.clone());
        let more = !pieces.is_empty();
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
            room,
            stop: Canceller::default(),
        };
        self.files.insert(item.id.clone(), fetch);
        if more {
            self.ready.push(item.id.clone());
        }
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

    /// Whether `id` is an unsettled ranged file in this transfer.
    pub(super) fn contains(&self, id: &str) -> bool {
        self.files.contains_key(id)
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

    /// The bytes that an earlier attempt left, as far as is known now.
    pub(super) fn there(&self) -> u64 {
        let sizes = self.files.values().map(|fetch| fetch.claim.1);
        sizes.sum::<u64>().saturating_sub(self.missing())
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
        if fetch.halted && !matches!(done.how, How::Saved(_) | How::Stopped) {
            fetch.running = fetch.running.saturating_sub(1);
            if fetch.running > 0 {
                return Next::Nothing;
            }
            self.files.remove(&done.id);
            return Next::Stopped(done.id);
        }
        let give_up = match done.how {
            How::Stopped => {
                self.files.remove(&done.id);
                return Next::Stopped(done.id);
            }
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bytes::Bytes;
    use n0_future::boxed::BoxFuture;

    use super::*;
    use crate::delivery::Intent;
    use crate::parts::{Opened, PartReader, Stored};
    use crate::receive::ItemWriter;
    use crate::v2::tree::{Pair, outboard_len};
    use crate::v2::{Accept, Message};
    use crate::wire::{DeclineReason, ItemKind, Status};

    struct DummyPart {
        file: Vec<u8>,
        outboard: Vec<u8>,
    }

    impl PartReader for DummyPart {
        fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>> {
            let src = match from {
                Stored::File => &self.file,
                Stored::Outboard => &self.outboard,
            };
            let start = (at as usize).min(src.len());
            let end = src.len().min(start + len);
            let bytes = Bytes::copy_from_slice(&src[start..end]);
            Box::pin(async { Ok(bytes) })
        }
    }

    impl PartWriter for DummyPart {
        fn write(&self, _: u64, _: Bytes, _: Vec<Pair>) -> BoxFuture<Result<(), FailReason>> {
            Box::pin(async { Ok(()) })
        }

        fn commit(self: Arc<Self>, _: Intent) -> BoxFuture<ItemResult> {
            Box::pin(async { ItemResult::new("1", Status::Saved) })
        }

        fn discard(self: Arc<Self>) -> BoxFuture<()> {
            Box::pin(async {})
        }
    }

    struct MockDest {
        old: Option<Vec<u8>>,
    }

    impl Destination for MockDest {
        fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
            Box::pin(async { Ok(()) })
        }

        fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, crate::send::SourceReader)>> {
            Box::pin(async { None })
        }

        fn open(&self, _: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
            Box::pin(async { Err(FailReason::NotSaved) })
        }

        fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
            let id = item.id.clone();
            Box::pin(async move { ItemResult::new(&id, Status::Saved) })
        }

        fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
            let id = item.id.clone();
            Box::pin(async move { ItemResult::new(&id, Status::Saved) })
        }

        fn discard_partials(&self) -> BoxFuture<()> {
            Box::pin(async {})
        }

        fn parts(&self, item: &Item, existing: bool) -> BoxFuture<Option<Opened>> {
            let size = item.size.unwrap_or(0);
            let old = self.old.clone();
            Box::pin(async move {
                if existing {
                    let bytes = old?;
                    let len = bytes.len() as u64;
                    let part = Arc::new(DummyPart {
                        file: bytes,
                        outboard: vec![0; outboard_len(size) as usize],
                    });
                    return Some(Opened {
                        len,
                        outboard: false,
                        file: part,
                    });
                }
                let part = Arc::new(DummyPart {
                    file: Vec::new(),
                    outboard: Vec::new(),
                });
                Some(Opened {
                    len: 0,
                    outboard: false,
                    file: part,
                })
            })
        }
    }

    fn item(id: &str, size: u64, root: blake3::Hash) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::File,
            path: Some(format!("{id}.bin")),
            size: Some(size),
            blake3: Some(root.to_hex().to_string()),
            ..Item::default()
        }
    }

    #[tokio::test]
    async fn plan_asks_for_last_group_first_and_pipelines_rest_in_ask() {
        let size = 5 * (1 << 20);
        let all = groups(size);
        let item = item("1", size, blake3::hash(b"five-mib"));
        let dest = MockDest { old: None };
        let mut fetches = Fetches::new("t1", &Limits::OURS);
        let mut want = AcceptItem::whole(&item.id);
        assert!(
            fetches
                .plan(&dest, &item, (false, false), &mut want, &|_| {})
                .await
        );
        // Last group goes alone in `accept` so the sender verifies file size first.
        assert_eq!(want.ranges, Some(vec![(all - 1, all)]));
        // `ask()` immediately pipelines the remaining 5 pieces in one RangeRequest.
        let reqs = fetches.ask();
        assert_eq!(reqs.len(), 1);
        assert!(ranges::valid(&reqs[0].ranges));
        assert_eq!(reqs[0].ranges.len(), 5);
        assert_eq!(reqs[0].ranges.first(), Some(&(0, 64)));
    }

    #[tokio::test]
    async fn plan_caps_huge_file_at_max_ranges_across_accept_and_ask() {
        let size = 100u64 << 30;
        let all = groups(size);
        let item = item("huge", size, blake3::hash(b"hundred-gib"));
        let dest = MockDest { old: None };
        let mut fetches = Fetches::new("t1", &Limits::OURS);
        let mut want = AcceptItem::whole(&item.id);
        assert!(
            fetches
                .plan(&dest, &item, (false, false), &mut want, &|_| {})
                .await
        );
        assert_eq!(want.ranges, Some(vec![(all - 1, all)]));
        let reqs = fetches.ask();
        let total_open: usize = 1 + reqs.iter().map(|r| r.ranges.len()).sum::<usize>();
        assert_eq!(total_open, MAX_RANGES);
        assert!(reqs.iter().all(|r| ranges::valid(&r.ranges)));
        assert_eq!(reqs[0].ranges.first(), Some(&(0, PIECE.1)));
        // Open is now at MAX_RANGES, so ask() waits until half finish.
        assert!(fetches.ask().is_empty());
    }

    #[tokio::test]
    async fn plan_fits_many_ranged_items_within_max_list_bytes() {
        let limits = Limits {
            max_list_bytes: 65_536,
            ..Limits::OURS
        };
        let size = 50u64 << 30;
        let all = groups(size);
        let root = blake3::hash(b"fifty-gib");
        let items: Vec<_> = (0..50)
            .map(|n| item(&format!("f{n:02}"), size, root))
            .collect();
        let dest = MockDest { old: None };
        let mut fetches = Fetches::new("t1", &limits);
        let mut wants = Vec::with_capacity(items.len());
        for item in &items {
            let mut want = AcceptItem::whole(&item.id);
            assert!(
                fetches
                    .plan(&dest, item, (false, false), &mut want, &|_| {})
                    .await
            );
            let ranges = want.ranges.as_ref().expect("ranges");
            assert!(ranges::valid(ranges));
            assert_eq!(ranges.last(), Some(&(all - 1, all)));
            wants.push(want);
        }
        let accept = Message::Accept(Accept::new("t1", wants));
        assert!(
            accept.frame(FrameLimits::of(&limits)).is_ok(),
            "accept frame must fit max_list_bytes"
        );
    }

    #[tokio::test]
    async fn plan_does_not_over_request_during_content_reuse_probing() {
        let size = 4 * (1 << 20);
        let all = groups(size);
        let mut new = vec![0u8; size as usize];
        blake3::Hasher::new().finalize_xof().fill(&mut new);
        let mut old = new.clone();
        old[1 << 20] ^= 0xff;
        let item = item("reuse", size, blake3::hash(&new));
        let dest = MockDest { old: Some(old) };
        let mut fetches = Fetches::new("t1", &Limits::OURS);
        let mut want = AcceptItem::whole(&item.id);
        assert!(
            fetches
                .plan(&dest, &item, (true, true), &mut want, &|_| {})
                .await
        );
        // Reuse probing must only ask for the final group before inspecting
        // the returned proof pairs.
        assert_eq!(want.ranges, Some(vec![(all - 1, all)]));
        assert!(fetches.ask().is_empty());
    }

    /// The last range can arrive just before the stop, while nothing polls the
    /// work that gives the file its name.
    #[tokio::test]
    async fn a_whole_file_gets_no_name_after_a_stop() {
        let size = 2 * GROUP;
        let item = item("1", size, blake3::hash(b"whole"));
        let state = Arc::new(crate::state::State::new(crate::state::Memory::default()));
        let key = crate::delivery::Key::new(crate::delivery::Side::Receiver, "p", "d");
        let items = std::slice::from_ref(&item);
        let journal = state.journal(&key, "p", "d", items, None).unwrap();
        let meter = Meter::new(crate::Events::default(), None);
        for by_name in [false, true] {
            let dest = MockDest { old: Some(vec![]) };
            let mut fetches = Fetches::new("t1", &Limits::OURS);
            let mut want = AcceptItem::whole(&item.id);
            let board = Board::new("t1");
            let planned = fetches.plan(&dest, &item, (false, false), &mut want, &|_| {});
            assert!(planned.await);
            let fetch = fetches.files.get_mut("1").unwrap();
            fetch.want.clear();
            fetch.open.clear();
            let Next::Work(commit) = fetch.next() else {
                panic!("it is whole");
            };
            let stops = Canceller::default();
            let work = work(commit, &journal.intents, stops.token(), &meter, &board);
            if by_name {
                stops.cancel_items(["1".to_owned()]);
                assert!(!fetches.halt("1"), "its work still runs");
            } else {
                stops.cancel();
            }
            let next = fetches.done(work.await);
            assert!(matches!(next, Next::Stopped(id) if id == "1"), "{by_name}");
            assert!(fetches.is_empty());
        }
    }
}
