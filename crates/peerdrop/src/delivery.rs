//! What a peer remembers of deliveries (spec §3.7) and of the token uses they
//! spent (§3.4): one attempt at a time, saved once, and no names kept.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use n0_future::time::Instant;
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::connection::{Connection, WeakConnection};
use crate::state::{Result, Running, State, StateError, lock};
use crate::token::Token;
use crate::v2::Close;
use crate::wire::{DeclineReason, DeliveryState, Item, ItemKind, ItemResult, Status};

/// How many ended deliveries are kept, and for how long. One that spent a
/// limited token's use is kept as long as the token (§3.4).
const KEEP: usize = 500;
const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// With more items than this, results without a durable [`Intent`] are written
/// at most once a second.
const WRITE_EACH: usize = 200;
/// Results already backed by a durable [`Intent`] in a multi-item delivery are
/// batched up to this interval, and always flushed in [`Journal::finish`].
const NOTE_BATCH: Duration = Duration::from_millis(250);
/// How often a retry that waits looks for a sign of life from the attempt
/// before it, and how long that one is silent before it counts as dead. Far
/// away, that takes [`ROUND_TRIPS`].
const PROBE: Duration = Duration::from_millis(500);
const DEAD: Duration = Duration::from_secs(4);
const ROUND_TRIPS: u32 = 8;
/// How much a file of unknown length books ahead of what arrived.
const STEP: u64 = 16 << 20;

/// Which end of the delivery this peer is: it may be both with one other peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Receiver,
    Sender,
}

/// Names one delivery in the store: the other peer, whose id the transport
/// proved, and the delivery id together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Key(String);

impl Key {
    pub(crate) fn new(side: Side, peer: &str, delivery: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(peer.as_bytes()).update(b"\0");
        hasher.update(delivery.as_bytes());
        let side = match side {
            Side::Receiver => "got",
            Side::Sender => "gave",
        };
        let hash = data_encoding::HEXLOWER.encode(&hasher.finalize().as_bytes()[..16]);
        Self(format!("{side}-{hash}"))
    }

    fn is_of_sender(&self) -> bool {
        self.0.starts_with("gave-")
    }

    /// Of the pages of an offer (v2 §6.5).
    pub(crate) fn pages(name: &str) -> Self {
        Self(name.to_owned())
    }

    /// Where [`Intent`]s of this delivery are.
    fn intents(&self) -> String {
        format!("will-{}", self.0)
    }

    fn use_of(&self, token: &str) -> String {
        format!("use-{token}-{}", self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    /// [`Item::identity`]: no path or text.
    identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blake3: Option<String>,
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<ItemResult>,
    /// Cancelled by name (v2 §6.7): no later attempt takes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dropped: bool,
    /// Where it was saved ([`place`]), so that no later file of the delivery
    /// replaces it. Records of earlier versions have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
}

/// What a path is remembered by. Two that some system takes for one have the
/// same.
fn place(path: &Path) -> String {
    #[cfg(not(target_family = "wasm"))]
    let path = crate::path::fold(&path.to_string_lossy());
    // A page gives its files names of its own, which never meet.
    #[cfg(target_family = "wasm")]
    let path = path.to_string_lossy();
    data_encoding::HEXLOWER.encode(&blake3::hash(path.as_bytes()).as_bytes()[..16])
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    peer: String,
    pub(crate) delivery: String,
    touched_ms: u64,
    /// What it belongs to: the token's id for a share that was fetched, the
    /// grant ([`Grant::digest`](crate::token::Grant)) for one that came in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<String>,
    /// Whether the receiver ever answered this offer (§3.4, inline text).
    #[serde(default)]
    pub(crate) answered: bool,
    /// The digest of the items, of a delivery that came in pages (v2 §6.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) snapshot: Option<String>,
    /// A receive grant accepted it, and no person did. A program that does not
    /// know this drops it, and then it counts as a person's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) by_grant: bool,
    /// In the order of their ids, so that each one is found at once.
    items: Vec<Kept>,
}

/// What changed in a [`Record`] since its last write: a line behind it.
#[derive(Serialize, Deserialize)]
struct Change {
    touched_ms: u64,
    answered: bool,
    items: Vec<Noted>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Noted {
    id: String,
    result: Option<ItemResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blake3: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dropped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
}

impl Record {
    /// Whether every offered item is one of this delivery's, unchanged (§3.7).
    pub(crate) fn matches<'a>(&self, items: impl IntoIterator<Item = &'a Item>) -> bool {
        items.into_iter().all(|item| {
            self.kept(&item.id).is_some_and(|kept| {
                let same_bytes = match (&kept.blake3, &item.blake3) {
                    (Some(before), Some(now)) => before == now,
                    _ => true,
                };
                same_bytes && kept.identity == item.identity()
            })
        })
    }

    /// Whether an offer with the digest `snapshot`, or without one, can be a
    /// retry. One in pages offers every item, as it did before (v2 §9.4).
    pub(crate) fn is_of(&self, snapshot: Option<&str>, items: usize) -> bool {
        match (self.snapshot.as_deref(), snapshot) {
            (_, None) => true,
            (None, Some(_)) => self.items.len() == items,
            (before, now) => before == now,
        }
    }

    /// Whether the delivery has this many items.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    pub(crate) fn holds(&self, items: usize) -> bool {
        self.items.len() == items
    }

    fn kept(&self, id: &str) -> Option<&Kept> {
        let at = self.items.binary_search_by(|k| k.id.as_str().cmp(id));
        at.ok().map(|at| &self.items[at])
    }

    fn kept_mut(&mut self, id: &str) -> Option<&mut Kept> {
        let at = self.items.binary_search_by(|k| k.id.as_str().cmp(id));
        at.ok().map(|at| &mut self.items[at])
    }

    /// Every item's id and result, in the order of the ids.
    pub(crate) fn ends(&self) -> impl Iterator<Item = (&str, Option<&ItemResult>)> {
        self.items
            .iter()
            .map(|k| (k.id.as_str(), k.result.as_ref()))
    }

    /// Reads what [`Journal`] wrote.
    fn read(text: &str) -> Result<Self> {
        let mut lines = text.split('\n');
        let first = lines.next().unwrap_or_default();
        let mut record: Self = serde_json::from_str(first).map_err(StateError::new)?;
        // Those of an earlier version are in the order of the offer.
        record.items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        // A line that a crash cut short is passed over.
        for change in lines.flat_map(serde_json::from_str::<Change>) {
            record.touched_ms = change.touched_ms;
            record.answered |= change.answered;
            for noted in change.items {
                if let Some(kept) = record.kept_mut(&noted.id) {
                    kept.result = noted.result;
                    kept.blake3 = noted.blake3.or(kept.blake3.take());
                    kept.dropped |= noted.dropped;
                    kept.place = noted.place;
                }
            }
        }
        Ok(record)
    }

    pub(crate) fn result(&self, id: &str) -> Option<&ItemResult> {
        self.kept(id)?.result.as_ref()
    }

    /// The digest an item was offered with, or was saved with over v2.
    pub(crate) fn digest(&self, id: &str) -> Option<&str> {
        self.kept(id)?.blake3.as_deref()
    }

    /// Whether some of a file this side sent may be there in ranges, which need
    /// its digest to count (v2 §7.4): it had one, and is not known to have
    /// arrived.
    pub(crate) fn in_ranges(&self, id: &str) -> bool {
        self.kept(id).is_some_and(|kept| {
            let arrived = kept.result.as_ref().is_some_and(ItemResult::arrived);
            kept.blake3.is_some() && !arrived
        })
    }

    /// Whether the item was cancelled for good.
    pub(crate) fn dropped(&self, id: &str) -> bool {
        self.kept(id).is_some_and(|kept| kept.dropped)
    }

    /// For version 1, which has no word for a pause.
    fn results(&self) -> Vec<ItemResult> {
        let results = self.items.iter().filter_map(|k| k.result.clone());
        results.filter(|r| r.status != Status::Paused).collect()
    }
}

/// The one running attempt at a delivery; the next one waits for its end, and
/// for each of its files to get its name.
pub(crate) struct Attempt {
    state: Arc<State>,
    key: Key,
    /// What it runs on. Weak, as a file on its way keeps the attempt.
    conn: Option<WeakConnection>,
    guard: Option<OwnedMutexGuard<()>>,
    /// The same turn among all processes on this store.
    running: Option<Running>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if self.guard.is_some() {
            lock(&self.state.attempts).remove(&self.key.0);
        }
        // First, or the next one here would meet this lock.
        self.running.take();
        self.guard.take();
        let mut running = lock(&self.state.running);
        // Nobody else waits for it: forget the lock.
        if running
            .get(&self.key.0)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            running.remove(&self.key.0);
        }
    }
}

/// The name that a file is about to get. It is not in the [`Record`], as that
/// stays for a month and holds no names.
#[derive(Serialize, Deserialize)]
struct Intended {
    id: String,
    blake3: String,
    path: String,
}

impl Intended {
    /// Whether the file is there, whole.
    #[cfg(not(target_family = "wasm"))]
    async fn done(self) -> bool {
        let check = move || {
            let path = Path::new(&self.path);
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return false;
            };
            let mut hasher = blake3::Hasher::new();
            // A link, or a pipe that could keep it waiting, in the file's place is no file.
            let file = crate::dir::Dir::open(folder).and_then(|dir| {
                let name = name.to_str().ok_or(std::io::ErrorKind::InvalidInput)?;
                dir.read(name)
            });
            let read = file.and_then(|file| hasher.update_reader(file).map(drop));
            read.is_ok() && hasher.finalize().to_hex().as_str() == self.blake3
        };
        tokio::task::spawn_blocking(check).await.unwrap_or(false)
    }
}

/// The intentions of one attempt on their way to the disk. Files end at the
/// same time, so one write takes all that wait for it.
pub(crate) struct Intents {
    state: Arc<State>,
    key: String,
    /// Those not written yet, and how many there ever were.
    waiting: Mutex<(Vec<String>, u64)>,
    /// How many are on disk. Held while writing.
    written: Mutex<u64>,
    /// The [`place`]s of what earlier attempts saved, and the last one that each
    /// item of this attempt was about to get.
    before: HashSet<String>,
    now: Mutex<HashMap<String, String>>,
    /// A file on its way can get its name after its attempt broke off: until
    /// then, what it did can't be found out.
    _turn: Option<Arc<Attempt>>,
}

impl Intents {
    /// For the item `id`, whose bytes were checked and have this digest.
    pub(crate) fn of(self: &Arc<Self>, id: &str, digest: blake3::Hash) -> Intent {
        Intent(Some((self.clone(), id.to_owned(), digest)))
    }

    fn add(&self, line: String) -> Result<()> {
        let mine = {
            let mut waiting = lock(&self.waiting);
            waiting.0.push(line);
            waiting.1 += 1;
            waiting.1
        };
        let mut written = lock(&self.written);
        if *written >= mine {
            return Ok(());
        }
        let (lines, count) = {
            let mut waiting = lock(&self.waiting);
            (std::mem::take(&mut waiting.0), waiting.1)
        };
        let text = lines.join("\n");
        let done = self.state.storage().append_or_create(&self.key, &text);
        match done {
            Ok(()) => *written = count,
            Err(_) => drop(lock(&self.waiting).0.splice(0..0, lines)),
        }
        done
    }
}

/// Lets a destination store which name a finished file is about to get (v2
/// §9.3). Only this tells, after a crash, whether the file was saved.
///
/// The default one stores nothing, for files that belong to no delivery.
#[derive(Default)]
pub struct Intent(Option<(Arc<Intents>, String, blake3::Hash)>);

impl std::fmt::Debug for Intent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Intent")
    }
}

impl Intent {
    /// On disk when it returns: give the file this name only then. A second
    /// name may follow, if the first one turns out to be taken.
    ///
    /// shortcut: a path that is no Unicode is not found again, so such a file
    /// is `unknown` after a crash; store its bytes if that ever matters.
    pub fn publish_as(&self, path: &Path) -> Result<()> {
        let Some((intents, id, digest)) = &self.0 else {
            return Ok(());
        };
        let line = serde_json::to_string(&Intended {
            id: id.clone(),
            blake3: digest.to_hex().to_string(),
            path: path.to_string_lossy().into_owned(),
        });
        lock(&intents.now).insert(id.clone(), place(path));
        intents.add(line.map_err(StateError::new)?)
    }

    /// The digest of the file that is about to get its name.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn digest(&self) -> Option<blake3::Hash> {
        self.0.as_ref().map(|(.., digest)| *digest)
    }

    /// Whether an earlier attempt at this delivery saved another of its files
    /// under this name. Then it must not be replaced (v2 §6.3).
    #[must_use]
    pub fn saved_before(&self, path: &Path) -> bool {
        let before = self.0.as_ref().map(|(intents, ..)| &intents.before);
        before.is_some_and(|before| !before.is_empty() && before.contains(&place(path)))
    }
}

/// A delivery being received or sent: what is remembered of it on disk
/// follows what happens.
pub(crate) struct Journal {
    state: Arc<State>,
    key: Key,
    pub(crate) intents: Arc<Intents>,
    pub(crate) record: Record,
    /// What is not on disk yet.
    unwritten: Vec<Noted>,
    /// Value of `record.answered` as of the last write to disk.
    written_answered: bool,
    /// When the last incremental [`write`](Self::write) happened, if any.
    written: Option<Instant>,
}

impl Journal {
    fn new(state: &Arc<State>, key: &Key, record: Record) -> Self {
        let places = record.items.iter().filter_map(|kept| kept.place.clone());
        let answered = record.answered;
        Self {
            state: state.clone(),
            key: key.clone(),
            intents: Arc::new(Intents {
                state: state.clone(),
                key: key.intents(),
                waiting: Mutex::default(),
                written: Mutex::default(),
                before: places.collect(),
                now: Mutex::default(),
                _turn: lock(&state.attempts).get(&key.0).and_then(Weak::upgrade),
            }),
            record,
            unwritten: Vec::new(),
            written_answered: answered,
            written: None,
        }
    }

    /// Remembers how an item ended. One that arrived keeps that end.
    pub(crate) fn note(&mut self, result: &ItemResult) -> Result<()> {
        let Some(has_intent) = self.keep(result) else {
            return Ok(());
        };
        let recent = |every| self.written.is_some_and(|at| at.elapsed() < every);
        if self.record.items.len() > WRITE_EACH && recent(Duration::from_secs(1)) {
            return Ok(());
        }
        if has_intent && self.record.items.len() > 1 && recent(NOTE_BATCH) {
            return Ok(());
        }
        self.write()
    }

    /// [`note`](Self::note), and the next write brings it to the disk. Returns
    /// `Some(has_intent)` when there is something to write, where `has_intent`
    /// is whether a durable [`Intent`] already backs this item on disk.
    fn keep(&mut self, result: &ItemResult) -> Option<bool> {
        let kept = self.record.kept_mut(&result.id)?;
        if kept.result.as_ref().is_some_and(ItemResult::arrived) {
            return None;
        }
        kept.result = Some(result.clone());
        kept.place = lock(&self.intents.now)
            .remove(&result.id)
            .filter(|_| result.arrived());
        let has_intent = kept.place.is_some();
        self.unwritten.push(Noted {
            place: kept.place.clone(),
            id: result.id.clone(),
            result: kept.result.clone(),
            blake3: kept.blake3.clone(),
            dropped: kept.dropped,
        });
        Some(has_intent)
    }

    /// [`note`](Self::note) for a file that arrived with this digest. A later
    /// offer of other content then does not match (v2 §9.4).
    pub(crate) fn note_file(&mut self, result: &ItemResult, digest: &blake3::Hash) -> Result<()> {
        let kept = self.record.kept_mut(&result.id);
        if let Some(kept) = kept.filter(|_| result.arrived()) {
            kept.blake3 = Some(digest.to_hex().to_string());
        }
        self.note(result)
    }

    /// Remembers that an item was cancelled for good.
    pub(crate) fn drop_item(&mut self, id: &str) -> Result<()> {
        if let Some(kept) = self.record.kept_mut(id) {
            kept.dropped = true;
        }
        if self.keep(&ItemResult::new(id, Status::Cancelled)).is_some() {
            self.write()?;
        }
        Ok(())
    }

    /// Takes back an item's arrival: its destination never handed it over.
    pub(crate) fn withdraw(&mut self, result: &ItemResult) -> Result<()> {
        if let Some(kept) = self.record.kept_mut(&result.id) {
            kept.result = None;
        }
        self.note(result)
    }

    /// [Finishes](Self::finish) an attempt, with how all of it ended: the sender
    /// may ask about what did not arrive too (v2 §9.5).
    pub(crate) fn close(&mut self, results: &[ItemResult]) -> Result<()> {
        for result in results {
            if self.record.result(&result.id) != Some(result) {
                self.keep(result);
            }
        }
        self.finish()
    }

    /// The last [`write`](Self::write) of an attempt, once none of its files is
    /// on its way any more: nothing is left to find out after a crash.
    pub(crate) fn finish(&mut self) -> Result<()> {
        if !self.unwritten.is_empty() || self.record.answered != self.written_answered {
            self.write()?;
        }
        self.state.storage().remove(&self.key.intents())
    }

    pub(crate) fn write(&mut self) -> Result<()> {
        self.record.touched_ms = crate::now_ms();
        let change = Change {
            touched_ms: self.record.touched_ms,
            answered: self.record.answered,
            items: std::mem::take(&mut self.unwritten),
        };
        let line = serde_json::to_string(&change).map_err(StateError::new)?;
        // Where the record is gone meanwhile, all of it is written again.
        if self.state.storage().append(&self.key.0, &line).is_err() {
            self.state.put(&self.key.0, &self.record)?;
        }
        self.written_answered = self.record.answered;
        self.written = Some(Instant::now());
        Ok(())
    }
}

/// What a delivery is promised of a token until it is accepted (§3.4).
#[derive(Debug)]
pub(crate) struct Held {
    delivery: Key,
    /// Whether it needs a use that it did not spend before.
    new_use: bool,
    bytes: u64,
}

/// The bytes that a delivery spent, by item.
type Spent = BTreeMap<String, u64>;

/// The limits of one token, for one delivery.
#[derive(Debug, Clone)]
struct Limit {
    token: String,
    delivery: Key,
    max_bytes: Option<u64>,
}

impl Limit {
    fn use_key(&self) -> String {
        self.delivery.use_of(&self.token)
    }

    fn release(&self, held: &mut HashMap<String, Vec<Held>>) {
        if let Some(all) = held.get_mut(&self.token) {
            all.retain(|h| h.delivery != self.delivery);
            if all.is_empty() {
                held.remove(&self.token);
            }
        }
    }
}

/// A token use and its bytes, held for one delivery until it is accepted
/// (§3.4). Dropped before that, they are given back.
pub(crate) struct Reservation {
    state: Arc<State>,
    /// `None`: the token has no limit.
    limit: Option<Limit>,
}

impl Reservation {
    /// The use and the bytes of `items` are gone for good. On disk before the
    /// peer hears of it, in one write: a crash leaves all of it or nothing.
    pub(crate) fn spend(&mut self, items: &[Item]) -> Result<()> {
        let Some(limit) = &self.limit else {
            return Ok(());
        };
        // Until it counts as spent, so that nobody counts it twice.
        let mut held = lock(&self.state.reserved);
        let key = limit.use_key();
        if limit.max_bytes.is_some() {
            let mut spent = self.state.spent(&key)?;
            for item in items {
                let bytes = spent.entry(item.id.clone()).or_default();
                *bytes = size(item).unwrap_or(0).max(*bytes);
            }
            self.state.put(&key, &spent)?;
        } else {
            self.state.storage().save(&key, "true")?;
        }
        limit.release(&mut held);
        Ok(())
    }

    /// Counts the files whose length nobody knew when they were accepted.
    pub(crate) fn allowance(&self) -> Option<Allowance> {
        let limit = self.limit.clone()?;
        Some(Allowance {
            state: self.state.clone(),
            max: limit.max_bytes?,
            limit,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(limit) = &self.limit {
            limit.release(&mut lock(&self.state.reserved));
        }
    }
}

/// What an accepted delivery may still spend, as it arrives (v2 §8.4).
#[derive(Clone)]
pub(crate) struct Allowance {
    state: Arc<State>,
    limit: Limit,
    max: u64,
}

impl Allowance {
    /// Books the first `bytes` of an item, and some ahead, on disk before they
    /// are kept. Returns how many it may bring by now: fewer than `bytes` if
    /// the token has no more.
    pub(crate) fn book(&self, item: &str, bytes: u64) -> Result<u64> {
        let held = lock(&self.state.reserved);
        let key = self.limit.use_key();
        let mut spent = self.state.charged(&key)?;
        let booked = spent
            .get(item)
            .copied()
            .ok_or_else(|| StateError::new("missing item charge"))?;
        let more = bytes.saturating_sub(booked);
        if more == 0 {
            return Ok(booked);
        }
        let others = held.get(&self.limit.token).into_iter().flatten();
        let others = others.map(|h| h.bytes).fold(0, u64::saturating_add);
        let uses = self.state.use_keys(&self.limit.token)?;
        let all = self.state.total(&uses, Some((&key, &spent)))?;
        let left = self.max.saturating_sub(all.saturating_add(others));
        if more > left {
            return Ok(booked);
        }
        let booked = booked + more.max(STEP.min(left));
        spent.insert(item.to_owned(), booked);
        self.state.put(&key, &spent)?;
        Ok(booked)
    }

    /// Gives back what was booked and did not come. `before` is what an
    /// earlier attempt spent on the item.
    pub(crate) fn settle(&self, item: &str, before: u64, came: u64) -> Result<()> {
        let _held = lock(&self.state.reserved);
        let key = self.limit.use_key();
        let mut spent = self.state.charged(&key)?;
        let booked = spent
            .get_mut(item)
            .ok_or_else(|| StateError::new("missing item charge"))?;
        *booked = came.max(before);
        self.state.put(&key, &spent)
    }
}

/// Prefer times up to now over future times left by a clock correction.
/// shortcut: timestamps can overlap after a reset, store write order if exact ordering is needed.
fn when(touched_ms: u64, now: u64) -> (bool, u64) {
    (touched_ms <= now, touched_ms)
}

/// What an item counts for; `None` if nobody knows yet.
fn size(item: &Item) -> Option<u64> {
    match item.kind {
        ItemKind::File => item.size,
        ItemKind::Text => Some(item.text.as_ref().map_or(0, |text| text.len() as u64)),
        ItemKind::Dir | ItemKind::Link | ItemKind::Unknown => Some(0),
    }
}

/// How often an attempt looks whether that of another process is over.
const ASK_AGAIN: Duration = Duration::from_millis(100);

impl State {
    /// Takes the delivery's turn, waiting up to `wait` for a running attempt
    /// to end. `None`: still running, or what it did can't be found out.
    ///
    /// `conn` is what the new attempt came on. The peer behind it is the one
    /// whose delivery this is, so if its earlier connection is dead, that one
    /// is ended, and its attempt with it.
    pub(crate) async fn attempt(
        self: &Arc<Self>,
        key: &Key,
        wait: Duration,
        conn: Option<&Connection>,
    ) -> Option<Arc<Attempt>> {
        let turn = lock(&self.running)
            .entry(key.0.clone())
            .or_default()
            .clone();
        // Made first: also one that gives up may be the last to want the lock.
        let mut attempt = Attempt {
            state: self.clone(),
            key: key.clone(),
            conn: conn.map(Connection::weak_handle),
            guard: None,
            running: None,
        };
        // Only the end of the earlier attempt gives the turn, so by then it
        // has stopped writing.
        let turn = async {
            let turn = turn.lock_owned();
            let guard = match conn {
                None => turn.await,
                Some(conn) => tokio::select! {
                    biased;
                    guard = turn => guard,
                    never = self.end_the_dead(key, conn) => match never {},
                },
            };
            // Then from the other processes, within the same time.
            loop {
                if let Some(running) = self.storage().run(&key.0)? {
                    return Ok::<_, StateError>((guard, running));
                }
                n0_future::time::sleep(ASK_AGAIN).await;
            }
        };
        let (guard, running) = n0_future::time::timeout(wait, turn).await.ok()?.ok()?;
        (attempt.guard, attempt.running) = (Some(guard), Some(running));
        let attempt = Arc::new(attempt);
        lock(&self.attempts).insert(key.0.clone(), Arc::downgrade(&attempt));
        self.reconcile(key).await.ok()?;
        Some(attempt)
    }

    /// Ends the connection of the attempt that has the turn, once its peer is
    /// silent although the same peer answers on `ours`. Time in which that one
    /// is silent too does not count: then the network is at fault.
    async fn end_the_dead(&self, key: &Key, ours: &Connection) -> Infallible {
        let mut before = None;
        let mut silent = Duration::ZERO;
        loop {
            // In two steps: the end of an attempt takes this lock.
            let holder = lock(&self.attempts).get(&key.0).and_then(Weak::upgrade);
            let old = holder.and_then(|holder| holder.conn.as_ref()?.upgrade());
            let old = old.filter(|old| {
                old.remote_id() == ours.remote_id() && old.stable_id() != ours.stable_id()
            });
            let now = old
                .as_ref()
                .and_then(|old| Some(((old.stable_id(), old.probe()?), ours.probe()?)));
            match (before, now) {
                (Some((theirs, mine)), Some((still, more))) if theirs == still => {
                    if mine != more {
                        silent += PROBE;
                    }
                }
                _ => silent = Duration::ZERO,
            }
            if let Some(old) = old {
                let paths = old.paths().into_iter();
                let far = paths.map(|path| path.rtt).max().unwrap_or_default();
                if silent >= DEAD.max(far * ROUND_TRIPS) {
                    old.close(Close::Done.into(), b"");
                }
            }
            before = now;
            n0_future::time::sleep(PROBE).await;
        }
    }

    /// Finds out which files an attempt that broke off did save (v2 §9.3).
    /// What the disk does not prove stays without a result, so it is unknown.
    async fn reconcile(self: &Arc<Self>, key: &Key) -> Result<()> {
        let Some(text) = self.storage().load(&key.intents())? else {
            return Ok(());
        };
        let Some(record) = self.record(key)? else {
            return self.storage().remove(&key.intents());
        };
        let mut journal = Journal::new(self, key, record);
        // A line that a crash cut short is passed over: nothing followed it.
        for intended in text.lines().flat_map(serde_json::from_str::<Intended>) {
            let record = &journal.record;
            let known = record.result(&intended.id).is_some_and(ItemResult::arrived);
            let Ok(digest) = blake3::Hash::from_hex(&intended.blake3) else {
                continue;
            };
            if known || record.dropped(&intended.id) {
                continue;
            }
            let saved = ItemResult::new(&intended.id, Status::Saved);
            let place = place(Path::new(&intended.path));
            #[cfg(target_family = "wasm")]
            let done = self.storage().published_digest(intended.path).await == Some(digest);
            #[cfg(not(target_family = "wasm"))]
            let done = intended.done().await;
            if done {
                lock(&journal.intents.now).insert(saved.id.clone(), place);
                journal.note_file(&saved, &digest)?;
            }
        }
        journal.finish()
    }

    /// [Reconciles](Self::reconcile) every delivery that needs it. Soon after a
    /// start, as a person may move or change a file later.
    pub(crate) async fn recover(self: Arc<Self>) {
        #[cfg(feature = "unstable-hold")]
        self.recover_uploads();
        for intents in self.storage().list("will-").unwrap_or_default() {
            if let Some(key) = intents.strip_prefix("will-") {
                self.recover_one(&Key(key.to_owned())).await;
            }
        }
    }

    /// Before a delivery is asked about. One that runs needs nothing.
    pub(crate) async fn recover_one(self: &Arc<Self>, key: &Key) {
        if let Ok(Some(_)) = self.storage().load(&key.intents()) {
            drop(self.attempt(key, Duration::ZERO, None).await);
        }
    }

    pub(crate) fn record(&self, key: &Key) -> Result<Option<Record>> {
        self.read_record(&key.0)
    }

    fn read_record(&self, key: &str) -> Result<Option<Record>> {
        let text = self.storage().load(key)?;
        text.map(|text| Record::read(&text)).transpose()
    }

    /// Starts or carries on the record of a delivery with these items, and
    /// writes it: a retry must match even after a crash.
    pub(crate) fn journal(
        self: &Arc<Self>,
        key: &Key,
        peer: &str,
        delivery: &str,
        items: &[Item],
        scope: Option<String>,
    ) -> Result<Journal> {
        self.journal_of(key, peer, delivery, items, (scope, None), Some(false))
    }

    /// [`journal`](Self::journal), with the digest of items that came in pages,
    /// and whether a grant accepted them (`Some(false)`: a person or a token did,
    /// and no grant ever will again). `None`: nobody was asked.
    pub(crate) fn journal_of(
        self: &Arc<Self>,
        key: &Key,
        peer: &str,
        delivery: &str,
        items: &[Item],
        (scope, snapshot): (Option<String>, Option<String>),
        by_grant: Option<bool>,
    ) -> Result<Journal> {
        let mut record = match self.record(key)? {
            Some(mut known) => {
                // How the last attempt failed says nothing about this one. If
                // it crashes after a save, the item is unknown, not failed.
                let offered: HashMap<_, _> = items.iter().map(|i| (&i.id, &i.blake3)).collect();
                for kept in &mut known.items {
                    let Some(blake3) = offered.get(&kept.id) else {
                        continue;
                    };
                    kept.result.take_if(|result| !result.arrived());
                    // A share may get its digest only on a retry.
                    if key.is_of_sender() && kept.blake3.is_none() {
                        kept.blake3.clone_from(blake3);
                    }
                }
                let snapshot = snapshot.or(known.snapshot.take());
                Record {
                    scope,
                    snapshot,
                    by_grant: by_grant.unwrap_or(known.by_grant),
                    ..known
                }
            }
            None => {
                self.prune()?;
                Record {
                    peer: peer.to_owned(),
                    delivery: delivery.to_owned(),
                    touched_ms: 0,
                    scope,
                    answered: false,
                    snapshot,
                    by_grant: by_grant.unwrap_or(false),
                    items: items
                        .iter()
                        .map(|item| Kept {
                            identity: item.identity(),
                            blake3: item.blake3.clone(),
                            id: item.id.clone(),
                            result: None,
                            dropped: false,
                            place: None,
                        })
                        .collect(),
                }
            }
        };
        record.items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        record.touched_ms = crate::now_ms();
        self.put(&key.0, &record)?;
        Ok(Journal::new(self, key, record))
    }

    /// Holds a use of `token`, and the bytes of `items`, for this delivery
    /// (§3.4).
    pub(crate) fn reserve(
        self: &Arc<Self>,
        token: &Token,
        key: &Key,
        items: &[Item],
    ) -> std::result::Result<Reservation, DeclineReason> {
        let internal = |_| DeclineReason::Internal;
        let state = self.clone();
        if token.max_uses.is_none() && token.max_total_bytes.is_none() {
            return Ok(Reservation { state, limit: None });
        }
        let limit = Limit {
            token: token.id(),
            delivery: key.clone(),
            max_bytes: token.max_total_bytes,
        };
        // Held while counting, so two deliveries can't both see the last use.
        let mut reserved = lock(&self.reserved);
        let held = reserved.get(&limit.token).map_or(&[][..], Vec::as_slice);
        let uses = self.use_keys(&limit.token).map_err(internal)?;
        let use_key = limit.use_key();
        let new_use = !uses.contains(&use_key);
        if let Some(max) = token.max_uses.filter(|_| new_use) {
            if uses.len() >= max as usize {
                return Err(DeclineReason::TokenUsedUp);
            }
            let waiting = held.iter().filter(|h| h.new_use).count();
            if uses.len() + waiting >= max as usize {
                return Err(DeclineReason::Busy);
            }
        }
        let mut bytes = 0u64;
        if let Some(max) = token.max_total_bytes {
            let spent = if new_use {
                Spent::new()
            } else {
                self.charged(&use_key).map_err(internal)?
            };
            // A length nobody knows needs something left to start with.
            let mut open = false;
            for item in items {
                let before = spent.get(&item.id).copied().unwrap_or(0);
                match size(item) {
                    Some(size) => bytes = bytes.saturating_add(size.saturating_sub(before)),
                    None => open |= before == 0,
                }
            }
            let short = |left: u64| bytes > left || (open && left == 0);
            let all = self
                .total(&uses, Some((&use_key, &spent)))
                .map_err(internal)?;
            let left = max.saturating_sub(all);
            if short(left) {
                return Err(DeclineReason::TokenUsedUp);
            }
            let waiting = held.iter().map(|h| h.bytes);
            if short(left.saturating_sub(waiting.fold(0, u64::saturating_add))) {
                return Err(DeclineReason::Busy);
            }
        }
        reserved.entry(limit.token.clone()).or_default().push(Held {
            delivery: key.clone(),
            new_use,
            bytes,
        });
        Ok(Reservation {
            state,
            limit: Some(limit),
        })
    }

    fn use_keys(&self, token_id: &str) -> Result<Vec<String>> {
        self.storage().list(&format!("use-{token_id}-"))
    }

    fn spent(&self, use_key: &str) -> Result<Spent> {
        Ok(self.get(use_key)?.unwrap_or_default())
    }

    /// A listed or already spent use must still exist. A missing record
    /// cannot safely be counted as zero.
    fn charged(&self, key: &str) -> Result<Spent> {
        self.get(key)?
            .ok_or_else(|| StateError::new("missing token charge"))
    }

    /// Count the durable records once per decision. The current use, if
    /// already read under the reservation lock, is included exactly once.
    fn total(&self, keys: &[String], current: Option<(&str, &Spent)>) -> Result<u64> {
        let sum = |total, spent: &Spent| spent.values().copied().fold(total, u64::saturating_add);
        let mut all = current.map_or(0, |(_, spent)| sum(0, spent));
        for key in keys {
            if current.is_none_or(|(this, _)| this != key) {
                all = sum(all, &self.charged(key)?);
            }
        }
        Ok(all)
    }

    /// How many uses of a limited token are gone.
    pub fn uses(&self, token_id: &str) -> Result<usize> {
        Ok(self.use_keys(token_id)?.len())
    }

    /// How many bytes of a token with a `max_total_bytes` are gone.
    ///
    /// shortcut: reads every delivery of the token, so that one write spends
    /// and no total can be wrong after a crash; keep a total beside them once
    /// tokens have thousands of deliveries.
    pub fn bytes_used(&self, token_id: &str) -> Result<u64> {
        self.total(&self.use_keys(token_id)?, None)
    }

    /// The delivery offered to `peer` on this token that it never answered: it
    /// may not know the delivery's id (§3.4).
    pub(crate) fn unanswered(&self, token: &str, peer: &str) -> Result<Option<Record>> {
        let mut last: Option<Record> = None;
        let now = crate::now_ms();
        for key in self.storage().list("gave-")? {
            let Some(record) = self.read_record(&key)? else {
                continue;
            };
            let ours = record.scope.as_deref() == Some(token) && record.peer == peer;
            if ours
                && last
                    .as_ref()
                    .is_none_or(|l| when(l.touched_ms, now) < when(record.touched_ms, now))
            {
                last = Some(record);
            }
        }
        Ok(last.filter(|r| !r.answered))
    }

    /// Answers `delivery_check`: a read that changes nothing (§3.7).
    pub(crate) fn status(
        &self,
        peer: &str,
        delivery: &str,
    ) -> Result<(DeliveryState, Option<Vec<ItemResult>>)> {
        let key = Key::new(Side::Receiver, peer, delivery);
        if self.runs(&key)? {
            return Ok((DeliveryState::Active, None));
        }
        Ok(match self.record(&key)? {
            Some(record) => (DeliveryState::Ended, Some(record.results())),
            None => (DeliveryState::Unknown, None),
        })
    }

    /// Whether an attempt at this delivery runs, in any process.
    pub(crate) fn runs(&self, key: &Key) -> Result<bool> {
        Ok(lock(&self.running).contains_key(&key.0) || self.storage().is_running(&key.0)?)
    }

    /// Forgets the oldest deliveries, but for those that run or that a live
    /// token needs.
    fn prune(&self) -> Result<()> {
        for side in ["got-", "gave-"] {
            let keys = self.storage().list(side)?;
            // Reads every record, so not for each new delivery.
            if keys.len() < KEEP + 50 {
                continue;
            }
            // A person may still be asked about one.
            let mut pinned: HashSet<_> = lock(&self.running).keys().cloned().collect();
            for spent in self.storage().list("use-")? {
                // "use-<16 hex>-<key>"
                let (token, key) = (spent.get(4..20), spent.get(21..));
                if let (Some(token), Some(key)) = (token, key) {
                    if self.token(token)?.is_some() {
                        pinned.insert(key.to_owned());
                    } else {
                        self.storage().remove(&spent)?;
                    }
                }
            }
            let mut old: Vec<(u64, String)> = Vec::new();
            for key in keys {
                if !pinned.contains(&key) {
                    let touched = self.read_record(&key).ok().flatten();
                    old.push((touched.map_or(0, |r| r.touched_ms), key));
                }
            }
            let now = crate::now_ms();
            old.sort_unstable_by(|a, b| (when(b.0, now), &b.1).cmp(&(when(a.0, now), &a.1)));
            let limit = now.saturating_sub(KEEP_MS);
            let mut kept = 0;
            for (touched, key) in old {
                if touched < limit || kept >= KEEP {
                    self.forget_if_unchanged(Key(key), touched)?;
                } else {
                    kept += 1;
                }
            }
        }
        Ok(())
    }

    fn forget_if_unchanged(&self, key: Key, touched: u64) -> Result<()> {
        // A retry may have started or finished since we listed the records.
        let Some(_turn) = self.storage().run(&key.0)? else {
            return Ok(());
        };
        if let Ok(Some(text)) = self.storage().load(&key.0)
            && Record::read(&text).map_or(0, |r| r.touched_ms) == touched
        {
            self.storage().remove(&key.intents())?;
            self.storage().remove(&key.0)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Memory, Storage};
    use crate::token::{Grant, Policy};
    use crate::wire::{ItemKind, Status};

    fn file(id: &str, path: &str) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::File,
            path: Some(path.into()),
            size: Some(3),
            ..Item::default()
        }
    }

    fn one_use(state: &State) -> Token {
        let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
        token.max_uses = Some(1);
        state.issue(&token).unwrap();
        token
    }

    #[test]
    fn two_deliveries_race_for_one_use() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_use(&state);
        let (a, b) = (
            Key::new(Side::Receiver, "p", "a"),
            Key::new(Side::Receiver, "p", "b"),
        );
        let mut first = state.reserve(&token, &a, &[]).ok().unwrap();
        assert_eq!(
            state.reserve(&token, &b, &[]).err(),
            Some(DeclineReason::Busy)
        );
        first.spend(&[]).unwrap();
        assert_eq!(
            state.reserve(&token, &b, &[]).err(),
            Some(DeclineReason::TokenUsedUp)
        );
        assert!(
            state.reserve(&token, &a, &[]).is_ok(),
            "the same delivery again"
        );
        assert_eq!(state.uses(&token.id()).unwrap(), 1);
    }

    #[test]
    fn a_use_comes_back_when_its_offer_is_not_accepted() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_use(&state);
        let (a, b) = (
            Key::new(Side::Receiver, "p", "a"),
            Key::new(Side::Receiver, "p", "b"),
        );
        drop(state.reserve(&token, &a, &[]));
        assert!(state.reserve(&token, &b, &[]).is_ok());
    }

    const MB: u64 = 1_000_000;

    fn sized(id: &str, size: impl Into<Option<u64>>) -> Item {
        Item {
            size: size.into(),
            ..file(id, id)
        }
    }

    fn one_gigabyte(state: &State) -> Token {
        let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
        token.max_total_bytes = Some(1000 * MB);
        state.issue(&token).unwrap();
        token
    }

    fn got(delivery: &str) -> Key {
        Key::new(Side::Receiver, "p", delivery)
    }

    #[test]
    fn two_large_deliveries_cannot_both_have_the_last_bytes() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_gigabyte(&state);
        let large = [sized("1", 700 * MB)];
        let start = std::sync::Barrier::new(2);
        let race = |delivery| {
            start.wait();
            let reserved = state.reserve(&token, &got(delivery), &large);
            // Both have their answer before one spends.
            start.wait();
            reserved.map(|mut r| r.spend(&large).unwrap())
        };
        let ends = std::thread::scope(|scope| {
            let race = &race;
            let both = ["a", "b"].map(|delivery| scope.spawn(move || race(delivery)));
            both.map(|t| t.join().unwrap())
        });
        assert!(ends.contains(&Ok(())), "{ends:?}");
        assert!(ends.contains(&Err(DeclineReason::Busy)), "{ends:?}");
        assert_eq!(state.bytes_used(&token.id()).unwrap(), 700 * MB);
        // Exactly the rest fits, and one byte more never will.
        let more = |size| state.reserve(&token, &got("c"), &[sized("1", size)]).err();
        assert_eq!(more(300 * MB + 1), Some(DeclineReason::TokenUsedUp));
        assert_eq!(more(300 * MB), None);
        assert_eq!(more(300 * MB), None, "dropped, so given back");
    }

    #[test]
    fn a_delivery_pays_for_each_item_once() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_gigabyte(&state);
        let all = [sized("1", 600 * MB), sized("2", 400 * MB)];
        let used = || state.bytes_used(&token.id()).unwrap();
        let mut first = state.reserve(&token, &got("a"), &all).ok().unwrap();
        // Only what was accepted counts.
        first.spend(&all[..1]).unwrap();
        drop(first);
        assert_eq!(used(), 600 * MB);
        let mut retry = state.reserve(&token, &got("a"), &all).ok().unwrap();
        retry.spend(&all).unwrap();
        assert_eq!(used(), 1000 * MB);
        assert!(state.reserve(&token, &got("a"), &all).is_ok());
        let more = |item| state.reserve(&token, &got("b"), &[item]).err();
        assert_eq!(more(sized("1", 1)), Some(DeclineReason::TokenUsedUp));
        assert_eq!(more(sized("1", None)), Some(DeclineReason::TokenUsedUp));
        assert_eq!(more(sized("1", 0)), None, "an empty file");
    }

    #[test]
    fn a_missing_charge_cannot_reopen_an_unknown_length_budget() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_gigabyte(&state);
        let pipe = [sized("1", None)];
        let mut reserved = state.reserve(&token, &got("a"), &pipe).ok().unwrap();
        reserved.spend(&pipe).unwrap();
        let allowance = reserved.allowance().unwrap();
        assert_eq!(allowance.book("1", 1).unwrap(), STEP);
        let keys = state.use_keys(&token.id()).unwrap();
        state.storage().remove(&keys[0]).unwrap();
        assert!(state.total(&keys, None).is_err());
        assert!(allowance.book("1", STEP + 1).is_err());
        assert!(allowance.settle("1", 0, 1).is_err());
    }

    #[test]
    fn an_unknown_length_counts_as_it_arrives() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_gigabyte(&state);
        let pipe = [sized("1", None)];
        let used = || state.bytes_used(&token.id()).unwrap();
        let mut one = state.reserve(&token, &got("a"), &pipe).ok().unwrap();
        one.spend(&pipe).unwrap();
        let one = one.allowance().unwrap();
        assert_eq!(one.book("1", 1).unwrap(), STEP);
        assert_eq!(used(), STEP, "ahead, so that a crash can't undercount");
        let large = [sized("1", 900 * MB)];
        let other = state.reserve(&token, &got("b"), &large);
        assert_eq!(one.book("1", 200 * MB).unwrap(), STEP, "the other has it");
        drop(other);
        assert_eq!(one.book("1", 1000 * MB).unwrap(), 1000 * MB);
        assert_eq!(one.book("1", 1000 * MB + 1).unwrap(), 1000 * MB);
        one.settle("1", 0, 250 * MB).unwrap();
        assert_eq!(used(), 250 * MB);
        // A shorter second attempt does not give back what the first one took.
        assert_eq!(one.book("1", 5).unwrap(), 250 * MB);
        one.settle("1", 250 * MB, 5).unwrap();
        assert_eq!(used(), 250 * MB);
    }

    #[test]
    fn a_crash_around_the_spending_keeps_the_count_right() {
        let dir = tempfile::tempdir().unwrap();
        let start = || {
            let files = crate::state::Files::open(dir.path().join("state")).unwrap();
            Arc::new(State::new(files))
        };
        let state = start();
        let mut token = one_gigabyte(&state);
        token.max_uses = Some(2);
        state.issue(&token).unwrap();
        let items = [sized("1", 700 * MB)];
        // A process that dies drops nothing.
        std::mem::forget(state.reserve(&token, &got("a"), &items).ok().unwrap());
        let state = start();
        assert_eq!(state.uses(&token.id()).unwrap(), 0, "only reserved");
        let mut spent = state.reserve(&token, &got("a"), &items).ok().unwrap();
        spent.spend(&items).unwrap();
        std::mem::forget(spent);
        let state = start();
        assert_eq!(state.uses(&token.id()).unwrap(), 1);
        assert_eq!(state.bytes_used(&token.id()).unwrap(), 700 * MB);
        let other = state.reserve(&token, &got("b"), &items).err();
        assert_eq!(other, Some(DeclineReason::TokenUsedUp));
        assert!(state.reserve(&token, &got("a"), &items).is_ok(), "goes on");
    }

    #[test]
    fn arrived_is_final_and_no_name_is_kept() {
        let storage = Arc::new(Memory::default());
        struct Shared(Arc<Memory>);
        impl Storage for Shared {
            fn load(&self, key: &str) -> Result<Option<String>> {
                self.0.load(key)
            }
            fn save(&self, key: &str, value: &str) -> Result<()> {
                self.0.save(key, value)
            }
            fn remove(&self, key: &str) -> Result<()> {
                self.0.remove(key)
            }
            fn list(&self, prefix: &str) -> Result<Vec<String>> {
                self.0.list(prefix)
            }
        }
        let state = Arc::new(State::new(Shared(storage.clone())));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = [file("1", "secret-plan.txt"), file("2", "b.txt")];
        let mut journal = state.journal(&key, "p", "d", &items, None).unwrap();
        journal.note(&ItemResult::new("1", Status::Saved)).unwrap();
        journal
            .note(&ItemResult::new("1", Status::Cancelled))
            .unwrap();
        let record = state.record(&key).unwrap().unwrap();
        assert_eq!(record.result("1").unwrap().status, Status::Saved);
        assert!(record.matches(&items[1..]), "some of the items");
        let mut changed = items[1].clone();
        changed.size = Some(4);
        assert!(!record.matches(&[changed]));
        assert!(!record.matches(&[file("3", "new.txt")]));
        let saved = storage.load(&key.0).unwrap().unwrap();
        assert!(!saved.contains("secret-plan"), "{saved}");
        assert_eq!(
            state.status("p", "d").unwrap().0,
            DeliveryState::Ended,
            "the sender may ask"
        );
        assert_eq!(state.status("q", "d").unwrap().0, DeliveryState::Unknown);
    }

    #[test]
    fn a_new_attempt_forgets_how_the_last_one_failed() {
        let state = Arc::new(State::new(Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = [file("1", "a"), file("2", "b")];
        let mut first = state.journal(&key, "p", "d", &items, None).unwrap();
        first.note(&ItemResult::new("1", Status::Saved)).unwrap();
        let lost = ItemResult::failed("2", crate::wire::FailReason::NotReceived);
        first.note(&lost).unwrap();
        // The second attempt crashes: nobody knows whether it saved "2".
        drop(state.journal(&key, "p", "d", &items, None).unwrap());
        let (_, known) = state.status("p", "d").unwrap();
        let known: Vec<_> = known.unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(known, ["1"]);
        // What was cancelled by name stays so, in every later attempt.
        let mut third = state.journal(&key, "p", "d", &items, None).unwrap();
        third.drop_item("2").unwrap();
        for _ in 0..2 {
            let record = state.record(&key).unwrap().unwrap();
            assert!(record.dropped("2") && !record.dropped("1"));
            drop(state.journal(&key, "p", "d", &items, None).unwrap());
        }
    }

    /// Files that came in ranges need their digest again, also if a retry was
    /// the first to have it (#440).
    #[test]
    fn a_sender_remembers_the_digest_that_a_retry_brought() {
        let state = Arc::new(State::new(Memory::default()));
        for side in [Side::Sender, Side::Receiver] {
            let key = Key::new(side, "p", "d");
            let mut items = [file("1", "a"), file("2", "b"), file("3", "c")];
            drop(state.journal(&key, "p", "d", &items, None).unwrap());
            assert!(!state.record(&key).unwrap().unwrap().in_ranges("1"));
            for item in &mut items[..2] {
                item.blake3 = Some(blake3::hash(b"new").to_hex().to_string());
            }
            let mut second = state.journal(&key, "p", "d", &items, None).unwrap();
            second.note(&ItemResult::new("2", Status::Saved)).unwrap();
            drop(second);
            // An offer without them takes nothing back.
            drop(state.journal(&key, "p", "d", &items[2..], None).unwrap());
            let record = state.record(&key).unwrap().unwrap();
            assert_eq!(record.in_ranges("1"), side == Side::Sender);
            assert!(!record.in_ranges("2") && !record.in_ranges("3"));
        }
    }

    /// What earlier versions wrote still loads.
    #[test]
    fn a_record_of_an_earlier_version_still_counts() {
        let state = Arc::new(State::new(Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = ["1", "2", "3"].map(|id| file(id, id));
        let [one, two, three] = items.each_ref().map(Item::identity);
        let first = format!(
            r#"{{"peer":"p","delivery":"d","touched_ms":1,"answered":false,"items":[{{"identity":"{one}","id":"1"}},{{"identity":"{two}","id":"2"}},{{"identity":"{three}","id":"3"}}]}}"#
        );
        state.storage().save(&key.0, &first).unwrap();
        let next = r#"{"touched_ms":2,"answered":true,"items":[{"id":"1","result":{"id":"1","status":"saved"}}]}"#;
        state.storage().append(&key.0, next).unwrap();
        let record = state.record(&key).unwrap().unwrap();
        assert!(record.matches(&items) && record.answered);
        let mut journal = state.journal(&key, "p", "d", &items, None).unwrap();
        let ends = [Status::Saved, Status::Paused, Status::Skipped];
        let ends = [0, 1, 2].map(|n| ItemResult::new(&items[n].id, ends[n]));
        journal.close(&ends).unwrap();
        let record = state.record(&key).unwrap().unwrap();
        assert!(record.ends().map(|(_, end)| end.unwrap()).eq(&ends));
        // Version 1 has no word for a pause.
        let (_, told) = state.status("p", "d").unwrap();
        assert_eq!(told.unwrap(), [ends[0].clone(), ends[2].clone()]);
    }

    /// What a crash left is judged by the disk alone (v2 §9.3).
    #[tokio::test]
    async fn a_file_is_saved_if_the_disk_proves_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(State::new(Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = ["1", "2", "3", "4"].map(|id| file(id, id));
        let mut journal = state.journal(&key, "p", "d", &items, None).unwrap();
        for id in ["1", "2", "3", "4"] {
            let intent = journal.intents.of(id, blake3::hash(b"new"));
            intent.publish_as(&dir.path().join(id)).unwrap();
        }
        let intents = state.storage().load(&key.intents()).unwrap().unwrap();
        assert_eq!(intents.matches("blake3").count(), 4);
        state.storage().append(&key.intents(), "{\"id\":").unwrap();
        std::fs::write(dir.path().join("1"), "new").unwrap();
        std::fs::write(dir.path().join("2"), "old").unwrap();
        // A cancel by name is final, whatever is there.
        journal.drop_item("4").unwrap();
        std::fs::write(dir.path().join("4"), "new").unwrap();
        drop(journal);
        drop(state.attempt(&key, Duration::ZERO, None).await.unwrap());
        let record = state.record(&key).unwrap().unwrap();
        assert_eq!(record.result("1").unwrap().status, Status::Saved);
        let digest = blake3::hash(b"new").to_hex();
        assert_eq!(record.digest("1"), Some(digest.as_str()));
        assert!(record.result("2").is_none() && record.result("3").is_none());
        assert_eq!(record.result("4").unwrap().status, Status::Cancelled);
        assert!(record.dropped("4") && !record.dropped("1"));
        assert!(state.storage().load(&key.intents()).unwrap().is_none());
    }

    /// A file whose attempt was dropped can still get its name: the next
    /// attempt waits for that, or it would call the file unknown.
    #[tokio::test]
    async fn a_file_on_its_way_holds_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(State::new(Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = [file("1", "1")];
        let turn = state.attempt(&key, Duration::ZERO, None).await.unwrap();
        let journal = state.journal(&key, "p", "d", &items, None).unwrap();
        let intent = journal.intents.of("1", blake3::hash(b"new"));
        intent.publish_as(&dir.path().join("1")).unwrap();
        drop((journal, turn));
        assert!(state.attempt(&key, Duration::ZERO, None).await.is_none());
        std::fs::write(dir.path().join("1"), "new").unwrap();
        drop(intent);
        drop(state.attempt(&key, Duration::ZERO, None).await.unwrap());
        let record = state.record(&key).unwrap().unwrap();
        assert_eq!(record.result("1").unwrap().status, Status::Saved);
    }

    /// The states of two processes on one store.
    fn two_on_one(dir: &Path) -> [Arc<State>; 2] {
        [(); 2].map(|()| Arc::new(State::new(crate::state::Files::open(dir).unwrap())))
    }

    #[tokio::test]
    async fn an_attempt_waits_once_for_this_process_and_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = two_on_one(dir.path());
        let (key, other) = (got("d"), Key::new(Side::Receiver, "q", "d"));
        let first = one.attempt(&key, Duration::ZERO, None).await.unwrap();
        assert_eq!(two.status("p", "d").unwrap().0, DeliveryState::Active);
        // That of another peer with the same id is another delivery.
        drop(two.attempt(&other, Duration::ZERO, None).await.unwrap());
        assert_eq!(two.status("q", "d").unwrap().0, DeliveryState::Unknown);
        // Half of its time it waits for an attempt here, and the rest for there.
        let wait = Duration::from_millis(1000);
        let here = two.attempt(&key, wait / 2, None);
        let start = Instant::now();
        let (here, late) = tokio::join!(here, two.attempt(&key, wait, None));
        assert!(here.is_none() && late.is_none());
        assert!(start.elapsed() < wait * 3 / 2, "{:?}", start.elapsed());
        // One that is dropped while it waits, or later, leaves nothing locked.
        drop(tokio::time::timeout(wait / 4, two.attempt(&key, wait, None)).await);
        let waits = two.attempt(&key, wait * 5, None);
        let (next, ()) = tokio::join!(waits, async {
            tokio::time::sleep(wait / 4).await;
            drop(first);
        });
        drop(next.unwrap());
        drop(one.attempt(&key, Duration::ZERO, None).await.unwrap());
        let mut names = std::fs::read_dir(dir.path()).unwrap().flatten();
        assert!(!names.any(|name| name.path().extension().is_some_and(|e| e == "lock")));
    }

    /// Looks of another process, as for a `delivery_check`, only delay it.
    #[tokio::test(flavor = "multi_thread")]
    async fn looks_never_keep_an_attempt_out() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = two_on_one(dir.path());
        let over = std::sync::atomic::AtomicBool::new(false);
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        let (started, start) = std::sync::mpsc::channel();
        tokio::task::block_in_place(|| {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !over.load(relaxed) {
                        two.status("p", "d").unwrap();
                        let _ = started.send(());
                        std::thread::sleep(Duration::from_micros(200));
                    }
                });
                start.recv().unwrap();
                let took = tokio::runtime::Handle::current().block_on(async {
                    for _ in 0..100 {
                        // As a pick-up waits, which waits the least.
                        let wait = Duration::from_millis(500);
                        one.attempt(&got("d"), wait, None).await?;
                    }
                    Some(())
                });
                over.store(true, relaxed);
                assert!(took.is_some());
            });
        });
    }

    #[tokio::test]
    async fn a_delivery_that_runs_in_another_process_is_not_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let [one, two] = two_on_one(dir.path());
        let items = [file("1", "a")];
        for n in 0..KEEP + 50 {
            let id = format!("d{n}");
            let mut journal = one.journal(&got(&id), "p", &id, &items, None).unwrap();
            journal.record.touched_ms = 1;
            one.put(&got(&id).0, &journal.record).unwrap();
        }
        let turn = two.attempt(&got("d0"), Duration::ZERO, None).await.unwrap();
        one.prune().unwrap();
        assert!(one.record(&got("d0")).unwrap().is_some());
        assert_eq!(one.storage().list("got-").unwrap().len(), 1);
        // A retry finished between listing the records and taking the turn.
        two.journal(&got("d0"), "p", "d0", &items, None).unwrap();
        drop(turn);
        one.forget_if_unchanged(got("d0"), 1).unwrap();
        assert!(one.record(&got("d0")).unwrap().is_some());
    }

    /// A person may take minutes to answer a retry, and many other deliveries
    /// can come meanwhile.
    #[tokio::test]
    async fn a_delivery_that_runs_is_not_forgotten() {
        let state = Arc::new(State::new(Memory::default()));
        let items = [file("1", "a")];
        let key = Key::new(Side::Receiver, "p", "asked about");
        let mut first = state
            .journal(&key, "p", "asked about", &items, None)
            .unwrap();
        first.note(&ItemResult::new("1", Status::Saved)).unwrap();
        // Old enough to be forgotten if the running attempt did not protect it.
        first.record.touched_ms = 1;
        state.put(&key.0, &first.record).unwrap();
        let turn = state.attempt(&key, Duration::ZERO, None).await.unwrap();
        for n in 0..KEEP + 60 {
            let id = format!("d{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            state.journal(&key, "p", &id, &items, None).unwrap();
        }
        let retried = state
            .journal(&key, "p", "asked about", &items, None)
            .unwrap();
        assert_eq!(retried.record.result("1").unwrap().status, Status::Saved);
        drop(turn);
    }

    #[test]
    fn old_deliveries_go_but_not_those_a_token_counts() {
        let state = Arc::new(State::new(Memory::default()));
        let token = one_use(&state);
        let pinned = Key::new(Side::Receiver, "p", "pinned");
        state
            .reserve(&token, &pinned, &[])
            .ok()
            .unwrap()
            .spend(&[])
            .unwrap();
        let items = [file("1", "a")];
        state.journal(&pinned, "p", "pinned", &items, None).unwrap();
        for n in 0..KEEP + 60 {
            let id = format!("d{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            state.journal(&key, "p", &id, &items, None).unwrap();
        }
        assert!(state.storage().list("got-").unwrap().len() <= KEEP + 51);
        assert!(state.record(&pinned).unwrap().is_some());
        state.revoke(&token.id()).unwrap();
        for n in 0..60 {
            let id = format!("later{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            state.journal(&key, "p", &id, &items, None).unwrap();
        }
        assert!(state.storage().list("use-").unwrap().is_empty());
    }

    #[test]
    fn journal_finish_skips_redundant_write_and_batches_intent_backed_notes() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

        #[derive(Default)]
        struct Counting {
            inner: Memory,
            appends: AtomicUsize,
            removes: AtomicUsize,
        }

        impl Storage for Counting {
            fn load(&self, key: &str) -> Result<Option<String>> {
                self.inner.load(key)
            }
            fn save(&self, key: &str, value: &str) -> Result<()> {
                self.inner.save(key, value)
            }
            fn append(&self, key: &str, line: &str) -> Result<()> {
                if !key.starts_with("will-") {
                    self.appends.fetch_add(1, Relaxed);
                }
                self.inner.append(key, line)
            }
            fn remove(&self, key: &str) -> Result<()> {
                self.removes.fetch_add(1, Relaxed);
                self.inner.remove(key)
            }
            fn list(&self, prefix: &str) -> Result<Vec<String>> {
                self.inner.list(prefix)
            }
        }

        struct Ref(Arc<Counting>);
        impl Storage for Ref {
            fn load(&self, key: &str) -> Result<Option<String>> {
                self.0.load(key)
            }
            fn save(&self, key: &str, value: &str) -> Result<()> {
                self.0.save(key, value)
            }
            fn append(&self, key: &str, line: &str) -> Result<()> {
                self.0.append(key, line)
            }
            fn remove(&self, key: &str) -> Result<()> {
                self.0.remove(key)
            }
            fn list(&self, prefix: &str) -> Result<Vec<String>> {
                self.0.list(prefix)
            }
        }

        // 1. Single item: note writes once, finish skips redundant append.
        let counting = Arc::new(Counting::default());
        let state = Arc::new(State::new(Ref(counting.clone())));
        let key = Key::new(Side::Receiver, "p", "one");
        let items = [file("1", "a.txt")];
        let mut journal = state.journal(&key, "p", "one", &items, None).unwrap();
        journal.note(&ItemResult::new("1", Status::Saved)).unwrap();
        assert_eq!(counting.appends.load(Relaxed), 1);
        journal.finish().unwrap();
        assert_eq!(
            counting.appends.load(Relaxed),
            1,
            "finish must skip write when unwritten is empty"
        );
        assert_eq!(counting.removes.load(Relaxed), 1);

        // 2. Changing `answered` still flushes in `finish`.
        let mut journal = state.journal(&key, "p", "one", &items, None).unwrap();
        journal.record.answered = true;
        journal.finish().unwrap();
        assert_eq!(counting.appends.load(Relaxed), 2);
        assert!(state.record(&key).unwrap().unwrap().answered);

        // 3. Multi-item delivery with Intents batches notes until finish.
        let dir = tempfile::tempdir().unwrap();
        let counting = Arc::new(Counting::default());
        let state = Arc::new(State::new(Ref(counting.clone())));
        let key = Key::new(Side::Receiver, "p", "many");
        let items: Vec<Item> = (0..10)
            .map(|n| file(&n.to_string(), &format!("{n}.txt")))
            .collect();
        let mut journal = state.journal(&key, "p", "many", &items, None).unwrap();
        let digest = blake3::hash(b"abc");
        for item in &items {
            let intent = journal.intents.of(&item.id, digest);
            intent.publish_as(&dir.path().join(&item.id)).unwrap();
            journal
                .note_file(&ItemResult::new(&item.id, Status::Saved), &digest)
                .unwrap();
        }
        assert_eq!(
            counting.appends.load(Relaxed),
            1,
            "first item writes once, remaining intent-backed multi-item notes batch"
        );
        journal.finish().unwrap();
        assert_eq!(counting.appends.load(Relaxed), 2);
        let record = state.record(&key).unwrap().unwrap();
        for item in &items {
            assert_eq!(record.result(&item.id).unwrap().status, Status::Saved);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn intents_create_private_file_in_one_pass() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let state = Arc::new(State::new(crate::state::Files::open(&state_dir).unwrap()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = [file("1", "a.txt"), file("2", "b.txt")];
        let journal = state.journal(&key, "p", "d", &items, None).unwrap();
        let digest = blake3::hash(b"hello");
        journal
            .intents
            .of("1", digest)
            .publish_as(&dir.path().join("a.txt"))
            .unwrap();
        let intent_path = state_dir.join(format!("{}.json", key.intents()));
        assert!(intent_path.exists());
        assert!(crate::owner_only::is_private(&intent_path).unwrap());
        journal
            .intents
            .of("2", digest)
            .publish_as(&dir.path().join("b.txt"))
            .unwrap();
        let raw = state.storage().load(&key.intents()).unwrap().unwrap();
        let parsed: Vec<Intended> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "1");
        assert_eq!(parsed[1].id, "2");
        assert!(
            std::fs::read_dir(&state_dir)
                .unwrap()
                .flatten()
                .all(|e| e.path().extension().is_none_or(|ext| ext != "tmp"))
        );
    }

    /// Puts `n` deliveries into the store as a clock an hour ahead left them.
    fn from_a_fast_clock(state: &Arc<State>, side: Side, n: usize, scope: Option<&str>) {
        for n in 0..n {
            let id = format!("early-{n}");
            let key = Key::new(side, "p", &id);
            let items = [file("1", "a")];
            let mut early = state
                .journal(&key, "p", &id, &items, scope.map(Into::into))
                .unwrap();
            early.record.touched_ms += 60 * 60 * 1000;
            early.record.answered = true;
            state.put(&key.0, &early.record).unwrap();
        }
    }

    #[test]
    fn expired_deliveries_leave_room_for_those_from_a_fast_clock() {
        let state = Arc::new(State::new(Memory::default()));
        let items = [file("1", "a")];
        for n in 0..KEEP {
            let id = format!("expired-{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            let mut old = state.journal(&key, "p", &id, &items, None).unwrap();
            old.record.touched_ms = 1;
            state.put(&key.0, &old.record).unwrap();
        }
        from_a_fast_clock(&state, Side::Receiver, 50, None);
        state.prune().unwrap();
        assert_eq!(state.storage().list("got-").unwrap().len(), 50);
    }

    #[test]
    fn a_clock_set_back_does_not_forget_the_newest_delivery() {
        let state = Arc::new(State::new(Memory::default()));
        from_a_fast_clock(&state, Side::Receiver, KEEP + 50, None);
        let items = [file("1", "a")];
        let mut last = None;
        for n in 0..60 {
            let id = format!("new-{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            state.journal(&key, "p", &id, &items, None).unwrap();
            if let Some(last) = last.replace(key) {
                assert!(state.record(&last).unwrap().is_some(), "before {id}");
            }
        }
    }

    #[test]
    fn a_clock_set_back_does_not_hide_an_unanswered_delivery() {
        let state = Arc::new(State::new(Memory::default()));
        from_a_fast_clock(&state, Side::Sender, 1, Some("token"));
        let key = Key::new(Side::Sender, "p", "new");
        let items = [file("1", "a")];
        drop(
            state
                .journal(&key, "p", "new", &items, Some("token".into()))
                .unwrap(),
        );
        let found = state.unanswered("token", "p").unwrap();
        assert_eq!(found.map(|r| r.delivery).as_deref(), Some("new"));
    }
}
