//! What a peer remembers of deliveries (spec §3.7) and of the token uses they
//! spent (§3.4): one attempt at a time, saved once, and no names kept.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use n0_future::time::Instant;
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::state::{Result, State, StateError, lock};
use crate::token::Token;
use crate::wire::{DeclineReason, DeliveryState, Item, ItemResult, Status};

/// How many ended deliveries are kept, and for how long. One that spent a
/// limited token's use is kept as long as the token (§3.4).
const KEEP: usize = 500;
const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// With more items than this, results are written at most once a second.
const WRITE_EACH: usize = 200;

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

    pub(crate) fn name(&self) -> &str {
        &self.0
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
}

impl Record {
    /// Whether every offered item is one of this delivery's, unchanged (§3.7).
    pub(crate) fn matches(&self, items: &[Item]) -> bool {
        items.iter().all(|item| {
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

    /// Whether the item was cancelled for good.
    pub(crate) fn dropped(&self, id: &str) -> bool {
        self.kept(id).is_some_and(|kept| kept.dropped)
    }

    fn results(&self) -> Vec<ItemResult> {
        self.items.iter().filter_map(|k| k.result.clone()).collect()
    }
}

/// The one running attempt at a delivery; the next one waits for its end.
pub(crate) struct Attempt {
    state: Arc<State>,
    key: Key,
    guard: Option<OwnedMutexGuard<()>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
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
            // Opening anything else, such as a pipe, could wait for ever.
            let file = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
            let mut hasher = blake3::Hasher::new();
            let mut read = || hasher.update_reader(std::fs::File::open(path)?).map(drop);
            file && read().is_ok() && hasher.finalize().to_hex().as_str() == self.blake3
        };
        tokio::task::spawn_blocking(check).await.unwrap_or(false)
    }

    #[cfg(target_family = "wasm")]
    async fn done(self) -> bool {
        false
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
        let storage = self.state.storage();
        let done = storage.append(&self.key, &text).or_else(|error| {
            // The first ones make the value. Never over others.
            match storage.load(&self.key)? {
                None => storage.save(&self.key, &text),
                Some(_) => Err(error),
            }
        });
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
        intents.add(line.map_err(StateError::new)?)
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
    written: Instant,
}

impl Journal {
    fn new(state: &Arc<State>, key: &Key, record: Record) -> Self {
        Self {
            state: state.clone(),
            key: key.clone(),
            intents: Arc::new(Intents {
                state: state.clone(),
                key: key.intents(),
                waiting: Mutex::default(),
                written: Mutex::default(),
            }),
            record,
            unwritten: Vec::new(),
            written: Instant::now(),
        }
    }

    /// Remembers how an item ended. One that arrived keeps that end.
    pub(crate) fn note(&mut self, result: &ItemResult) -> Result<()> {
        let Some(kept) = self.record.kept_mut(&result.id) else {
            return Ok(());
        };
        if kept.result.as_ref().is_some_and(ItemResult::arrived) {
            return Ok(());
        }
        kept.result = Some(result.clone());
        self.unwritten.push(Noted {
            id: result.id.clone(),
            result: kept.result.clone(),
            blake3: kept.blake3.clone(),
            dropped: kept.dropped,
        });
        let recent = self.written.elapsed() < Duration::from_secs(1);
        if self.record.items.len() > WRITE_EACH && recent {
            return Ok(());
        }
        self.write()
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
        self.note(&ItemResult::new(id, Status::Cancelled))
    }

    /// Takes back an item's arrival: its destination never handed it over.
    pub(crate) fn withdraw(&mut self, result: &ItemResult) -> Result<()> {
        if let Some(kept) = self.record.kept_mut(&result.id) {
            kept.result = None;
        }
        self.note(result)
    }

    /// The last [`write`](Self::write) of an attempt, once none of its files is
    /// on its way any more: nothing is left to find out after a crash.
    pub(crate) fn finish(&mut self) -> Result<()> {
        self.write()?;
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
        self.written = Instant::now();
        Ok(())
    }
}

/// A token use held for one delivery until it is accepted (§3.4). Dropped
/// before that, it is given back.
pub(crate) struct Reservation {
    state: Arc<State>,
    /// `None`: the token has no limit, or this delivery spent its use before.
    held: Option<(String, Key)>,
}

impl Reservation {
    /// The use is gone for good. On disk before the peer hears of it.
    pub(crate) fn spend(&mut self) -> Result<()> {
        if let Some((token, key)) = &self.held {
            self.state.storage().save(&key.use_of(token), "true")?;
        }
        self.release();
        Ok(())
    }

    fn release(&mut self) {
        if let Some((token, key)) = self.held.take() {
            let mut reserved = lock(&self.state.reserved);
            if let Some(held) = reserved.get_mut(&token) {
                held.retain(|k| *k != key.0);
                if held.is_empty() {
                    reserved.remove(&token);
                }
            }
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.release();
    }
}

impl State {
    /// Takes the delivery's turn, waiting up to `wait` for a running attempt
    /// to end. `None`: still running, or what it did can't be found out.
    pub(crate) async fn attempt(self: &Arc<Self>, key: &Key, wait: Duration) -> Option<Attempt> {
        let turn = lock(&self.running)
            .entry(key.0.clone())
            .or_default()
            .clone();
        // Made first: also one that gives up may be the last to want the lock.
        let mut attempt = Attempt {
            state: self.clone(),
            key: key.clone(),
            guard: None,
        };
        let guard = n0_future::time::timeout(wait, turn.lock_owned()).await;
        attempt.guard = Some(guard.ok()?);
        self.reconcile(key).await.ok()?;
        Some(attempt)
    }

    /// Finds out which files an attempt that broke off did save (v2 §9.3).
    /// What the disk does not prove stays without a result, so it is unknown.
    ///
    /// shortcut: a file may get its name just after its attempt was dropped,
    /// and this can look a moment too early; let an [`Intent`] hold the turn
    /// if that is ever seen.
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
            if intended.done().await {
                journal.note_file(&saved, &digest)?;
            }
        }
        journal.finish()
    }

    /// [Reconciles](Self::reconcile) every delivery that needs it. Soon after a
    /// start, as a person may move or change a file later.
    pub(crate) async fn recover(self: Arc<Self>) {
        for intents in self.storage().list("will-").unwrap_or_default() {
            if let Some(key) = intents.strip_prefix("will-") {
                self.recover_one(&Key(key.to_owned())).await;
            }
        }
    }

    /// Before a delivery is asked about. One that runs needs nothing.
    pub(crate) async fn recover_one(self: &Arc<Self>, key: &Key) {
        if let Ok(Some(_)) = self.storage().load(&key.intents()) {
            drop(self.attempt(key, Duration::ZERO).await);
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
        self.journal_of(key, peer, delivery, items, scope, None)
    }

    /// [`journal`](Self::journal), with the digest of items that came in pages.
    pub(crate) fn journal_of(
        self: &Arc<Self>,
        key: &Key,
        peer: &str,
        delivery: &str,
        items: &[Item],
        scope: Option<String>,
        snapshot: Option<String>,
    ) -> Result<Journal> {
        let mut record = match self.record(key)? {
            Some(mut known) => {
                // How the last attempt failed says nothing about this one. If
                // it crashes after a save, the item is unknown, not failed.
                for kept in &mut known.items {
                    kept.result.take_if(|result| !result.arrived());
                }
                let snapshot = snapshot.or(known.snapshot.take());
                Record {
                    scope,
                    snapshot,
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
                    items: items
                        .iter()
                        .map(|item| Kept {
                            identity: item.identity(),
                            blake3: item.blake3.clone(),
                            id: item.id.clone(),
                            result: None,
                            dropped: false,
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

    /// Holds a use of `token` for this delivery (§3.4).
    pub(crate) fn reserve(
        self: &Arc<Self>,
        token: &Token,
        key: &Key,
    ) -> std::result::Result<Reservation, DeclineReason> {
        let internal = |_| DeclineReason::Internal;
        let id = token.id();
        let mut reservation = Reservation {
            state: self.clone(),
            held: None,
        };
        let Some(max) = token.max_uses else {
            return Ok(reservation);
        };
        // Held while counting, so two deliveries can't both see the last use.
        let mut reserved = lock(&self.reserved);
        let spent = self
            .storage()
            .list(&format!("use-{id}-"))
            .map_err(internal)?;
        if spent.contains(&key.use_of(&id)) {
            return Ok(reservation);
        }
        let held = reserved.entry(id.clone()).or_default();
        if spent.len() >= max as usize {
            return Err(DeclineReason::TokenUsedUp);
        }
        if spent.len() + held.len() >= max as usize {
            return Err(DeclineReason::Busy);
        }
        held.push(key.0.clone());
        reservation.held = Some((id, key.clone()));
        Ok(reservation)
    }

    /// How many uses of a token are gone.
    pub fn uses(&self, token_id: &str) -> Result<usize> {
        Ok(self.storage().list(&format!("use-{token_id}-"))?.len())
    }

    /// The delivery offered to `peer` on this token that it never answered: it
    /// may not know the delivery's id (§3.4).
    pub(crate) fn unanswered(&self, token: &str, peer: &str) -> Result<Option<Record>> {
        let mut last: Option<Record> = None;
        for key in self.storage().list("gave-")? {
            let Some(record) = self.read_record(&key)? else {
                continue;
            };
            let ours = record.scope.as_deref() == Some(token) && record.peer == peer;
            if ours
                && last
                    .as_ref()
                    .is_none_or(|l| l.touched_ms < record.touched_ms)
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
        if lock(&self.running).contains_key(&key.0) {
            return Ok((DeliveryState::Active, None));
        }
        Ok(match self.record(&key)? {
            Some(record) => (DeliveryState::Ended, Some(record.results())),
            None => (DeliveryState::Unknown, None),
        })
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
            old.sort_unstable_by(|a, b| b.cmp(a));
            let limit = crate::now_ms().saturating_sub(KEEP_MS);
            for (n, (touched, key)) in old.into_iter().enumerate() {
                if n >= KEEP || touched < limit {
                    self.storage().remove(&Key(key.clone()).intents())?;
                    self.storage().remove(&key)?;
                }
            }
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
        let mut first = state.reserve(&token, &a).ok().unwrap();
        assert_eq!(state.reserve(&token, &b).err(), Some(DeclineReason::Busy));
        first.spend().unwrap();
        assert_eq!(
            state.reserve(&token, &b).err(),
            Some(DeclineReason::TokenUsedUp)
        );
        assert!(state.reserve(&token, &a).is_ok(), "the same delivery again");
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
        drop(state.reserve(&token, &a));
        assert!(state.reserve(&token, &b).is_ok());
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
        drop(state.attempt(&key, Duration::ZERO).await.unwrap());
        let record = state.record(&key).unwrap().unwrap();
        assert_eq!(record.result("1").unwrap().status, Status::Saved);
        let digest = blake3::hash(b"new").to_hex();
        assert_eq!(record.digest("1"), Some(digest.as_str()));
        assert!(record.result("2").is_none() && record.result("3").is_none());
        assert_eq!(record.result("4").unwrap().status, Status::Cancelled);
        assert!(record.dropped("4") && !record.dropped("1"));
        assert!(state.storage().load(&key.intents()).unwrap().is_none());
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
        let turn = state.attempt(&key, Duration::ZERO).await.unwrap();
        for n in 0..KEEP + 60 {
            let id = format!("d{n}");
            let key = Key::new(Side::Receiver, "p", &id);
            let mut other = state.journal(&key, "p", &id, &items, None).unwrap();
            // Newer, whatever the clock says.
            other.record.touched_ms += 1000;
            state.put(&key.0, &other.record).unwrap();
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
            .reserve(&token, &pinned)
            .ok()
            .unwrap()
            .spend()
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
}
