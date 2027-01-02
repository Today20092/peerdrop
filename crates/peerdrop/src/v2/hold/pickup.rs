//! The recipient's side of a pick-up (§11.11): what it answers a holder that
//! brings a sealed file, and the way of its bytes into the app's folder.
//!
//! The library asks [`Host::held`](crate::Host::held) about each file. It signs `saved` only for
//! what its own records say was saved.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use iroh::SecretKey;
use n0_future::boxed::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

use super::give::{HoldMessage, LATER, PRESENT, READY, STATUS};
use super::open::{Original, Record, accepted, parts};
use super::seal::{BLOCK, Evidence, Opened, Verified};
use super::{Held, Invalid, Outcome, Statement};
use crate::control::{Canceller, Error, follow, unless};
use crate::delivery::{Intent, Journal, Key, Side};
use crate::receive::{self, Destination, ItemWriter, ReceiveReport, Received};
use crate::send::SourceReader;
use crate::serve::Accepted;
use crate::state::{Memory, Result, State, StateError, lock};
use crate::v2::persistent::Hub;
use crate::v2::route::{CONTROL_PATH, reached};
use crate::v2::serve::{Asked, FETCHED, Handled, Serving, Ways};
use crate::v2::{Offer, receive as v2_receive};
use crate::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};

/// What one sender may have here, over all its holders: files that wait for
/// their bytes, and how long one counts without a new byte.
const WAITING: usize = 8;
const IDLE_MS: u64 = 900_000;
/// How long an offer waits for the turn at its delivery: no attempt ends within
/// it, but another process that only looks at the lock does.
const A_LOOK: Duration = Duration::from_millis(500);
/// Files of one sender that are looked at in an hour.
const PLACEMENTS: usize = 60;
const HOUR_MS: u64 = 3_600_000;
/// With the tag of a full segment.
const SEALED: u64 = BLOCK + 16;
/// The digests of this many segments go to the disk together.
const DIGESTS: usize = 8;

/// What runs and what counts against the senders, until this process ends.
#[derive(Default)]
pub(crate) struct Pickups {
    /// The records of the placements that are being picked up.
    running: HashSet<String>,
    /// Only senders to whom the person gave a permission.
    senders: HashMap<String, Counted>,
}

#[derive(Default)]
struct Counted {
    since_ms: u64,
    seen: HashSet<String>,
    /// When something last came of each.
    waiting: HashMap<String, u64>,
    asking: bool,
}

impl Counted {
    /// Counts `hold_id` in this hour. False if there were too many others.
    fn looks_at(&mut self, hold_id: &str, now_ms: u64) -> bool {
        if over(self.since_ms, HOUR_MS, now_ms) {
            self.since_ms = now_ms;
            self.seen.clear();
        }
        self.seen.contains(hold_id)
            || self.seen.len() < PLACEMENTS && self.seen.insert(hold_id.to_owned())
    }

    /// Whether one more pick-up of `hold_id` may start.
    fn admits(&mut self, hold_id: &str, now_ms: u64) -> bool {
        self.waiting.retain(|_, last| !over(*last, IDLE_MS, now_ms));
        self.waiting.contains_key(hold_id) || self.waiting.len() < WAITING
    }
}

fn over(since_ms: u64, long_ms: u64, now_ms: u64) -> bool {
    since_ms > now_ms || now_ms - since_ms >= long_ms
}

/// Holds one placement, so that no second pick-up of it runs.
struct Running(Arc<State>, String);

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.0.pickups).running.remove(&self.1);
    }
}

/// Holds a sender's one open question.
struct Question(Arc<State>, String);

impl Drop for Question {
    fn drop(&mut self) {
        let mut pickups = lock(&self.0.pickups);
        if let Some(counted) = pickups.senders.get_mut(&self.1) {
            counted.asking = false;
        }
    }
}

/// A sealed file that a holder brings, for [`Host::held`](crate::Host::held).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeldOffer {
    /// Who sealed it. Its person gave this file its name.
    pub sender: String,
    /// Who brings it. It can't read any of this.
    pub holder: String,
    /// The delivery of the sender that it belongs to, as if it came straight
    /// from there: for [`Folder::delivery`](crate::Folder::delivery).
    pub delivery_id: String,
    /// The one file. Its name is untrusted.
    pub item: Item,
    /// Until when the holder keeps it, in Unix milliseconds.
    pub expires_at_ms: u64,
    /// This peer took it before, by any way, and that attempt ended early. Don't
    /// ask the person again. If it was the person who cancelled it, say
    /// [`DeclineReason::UserDeclined`], or the holder brings it again.
    pub accepted_before: bool,
}

/// A `present` with every field that it needs.
struct Shown<'a> {
    hold_id: &'a str,
    sender: &'a str,
    permission: &'a Statement,
    evidence: Evidence,
}

impl<'a> Shown<'a> {
    fn of(asked: &'a HoldMessage) -> Option<Self> {
        asked.pickup_id.as_ref()?;
        Some(Self {
            hold_id: asked.hold_id.as_deref()?,
            sender: asked.sender.as_deref()?,
            permission: asked.permission.as_ref()?,
            evidence: Evidence {
                envelope: asked.envelope.clone()?,
                proof: asked.proof.clone()?,
            },
        })
    }

    fn verify(&self, me: &str, holder: &str) -> std::result::Result<Verified, Invalid> {
        let (hold_id, sender) = (self.hold_id, self.sender);
        self.evidence
            .verify(me, holder, hold_id, sender, self.permission)
    }
}

impl State {
    /// Signs how a placement ended, on disk before it returns. Hold `peers`.
    fn end_accepted(
        &self,
        key: &SecretKey,
        v: &Verified,
        (name, mut record): (String, Record),
        outcome: Outcome,
        now_ms: u64,
    ) -> Result<Statement> {
        if let Some(result) = record.result {
            return Ok(result);
        }
        // Another process may have signed and forgotten it while we checked the file.
        if outcome == Outcome::Saved
            && record.original.is_none()
            && v.ctx.expires_at_ms <= self.forgotten()?
        {
            return Err(StateError::new(Invalid));
        }
        let held = Held {
            hold_id: &v.ctx.hold_id,
            recipient: &v.p.recipient,
            sender: &v.p.sender,
            sealed_blake3: &data_encoding::HEXLOWER.encode(&v.t),
        };
        let result = outcome.sign(key, &held, now_ms).map_err(StateError::new)?;
        record.result = Some(result.clone());
        self.keep_accepted(&name, &record, now_ms)?;
        if let Some(counted) = lock(&self.pickups).senders.get_mut(&v.p.sender) {
            counted.waiting.remove(&v.ctx.hold_id);
        }
        Ok(result)
    }

    /// Whether the record of the sender's own delivery says that it was saved.
    async fn saved_original(self: &Arc<Self>, sender: &str, original: &Original) -> Result<bool> {
        let key = Key::new(Side::Receiver, sender, &original.delivery_id);
        self.recover_one(&key).await;
        let record = self.record(&key)?;
        Ok(record.is_some_and(|r| {
            r.scope.as_deref() != Some(FETCHED)
                && r.result(&original.item_id).is_some_and(ItemResult::arrived)
                && r.digest(&original.item_id) == Some(&original.blake3)
        }))
    }

    /// The answer to the `present` of the holder `from`, which connected from
    /// `address`. `None`: it may do nothing here, and learns no reason.
    /// [`Error::Unexpected`]: malformed. `auto` is this peer's route policy.
    pub(crate) async fn hold_presented(
        self: &Arc<Self>,
        key: &SecretKey,
        auto: bool,
        asked: &HoldMessage,
        (from, address): (&str, Option<IpAddr>),
        clock: impl Fn() -> u64,
    ) -> std::result::Result<Option<HoldMessage>, Error> {
        let shown = Shown::of(asked).ok_or(Error::Unexpected)?;
        let (hold_id, sender) = (shown.hold_id, shown.sender);
        let say = |state| Ok(Some(HoldMessage::about(PRESENT, hold_id, sender, state)));
        let ended = |result| Ok(Some(HoldMessage::ended(PRESENT, hold_id, sender, result)));
        {
            let _peers = self.alone()?;
            let now = clock();
            match self.admits_holder(from, auto, now)? {
                None => return Ok(None),
                Some(true) => {}
                // Before the signatures, so that a refused one costs next to nothing.
                Some(false) => {
                    if !lock(&self.strangers).count(PRESENT, address, now) {
                        return say(LATER);
                    }
                }
            }
        }
        let Ok(v) = shown.verify(&key.public().to_string(), from) else {
            return Ok(None);
        };
        let original = {
            let _peers = self.alone()?;
            let Ok((name, record)) = v.record(self) else {
                return Ok(None);
            };
            if let Some(result) = record.result {
                return ended(result);
            }
            if lock(&self.pickups).running.contains(&name) {
                return say(LATER);
            }
            record.original
        };
        let saved = match &original {
            Some(original) => self.saved_original(sender, original).await?,
            None => false,
        };
        let _peers = self.alone()?;
        let now = clock();
        let known = v.record(self)?;
        if saved && known.1.original.is_some() {
            return ended(self.end_accepted(key, &v, known, Outcome::Saved, now)?);
        }
        let Ok(private) = v.current(self, now) else {
            return Ok(None);
        };
        // Before the signature, so that a sender can't fill this disk with results.
        let looked = {
            let mut pickups = lock(&self.pickups);
            let counted = pickups.senders.entry(sender.to_owned()).or_default();
            counted.looks_at(hold_id, now)
        };
        if !looked {
            return say(LATER);
        }
        if private.is_none() {
            return ended(self.end_accepted(key, &v, known, Outcome::Withdrawn, now)?);
        }
        let much = self.declines_much(sender, now)?;
        let mut pickups = lock(&self.pickups);
        let counted = pickups.senders.entry(sender.to_owned()).or_default();
        if !counted.admits(hold_id, now) || much {
            return say(LATER);
        }
        counted.waiting.entry(hold_id.to_owned()).or_insert(now);
        say(READY)
    }

    /// What this recipient signed about a file of the sender `from`, which asks.
    pub(crate) fn hold_told(&self, asked: &HoldMessage, from: &str) -> Result<Option<HoldMessage>> {
        let (Some(hold_id), Some(sender)) = (&asked.hold_id, &asked.sender) else {
            return Ok(None);
        };
        if asked.op != STATUS || sender != from {
            return Ok(None);
        }
        let _peers = self.alone()?;
        let record: Option<Record> = self.get(&accepted(sender, hold_id))?;
        let result = record.and_then(|record| record.result);
        Ok(result.map(|result| HoldMessage::ended(STATUS, hold_id, sender, result)))
    }

    /// One answer to `present` or `status` at `now_ms`: for test vectors.
    #[doc(hidden)]
    pub async fn answer_pickup_at(
        self: &Arc<Self>,
        key: &SecretKey,
        auto: bool,
        asked: &HoldMessage,
        from: &str,
        now_ms: u64,
    ) -> std::result::Result<Option<HoldMessage>, Error> {
        if asked.op == PRESENT {
            let from = (from, None);
            return self.hold_presented(key, auto, asked, from, || now_ms).await;
        }
        Ok(self.hold_told(asked, from)?)
    }
}

/// Whether a holder starts a pick-up with it.
pub(crate) fn is_present(message: &HoldMessage) -> bool {
    message.op == PRESENT
}

/// One pick-up from its consent to its end.
struct Pickup {
    state: Arc<State>,
    v: Verified,
    opened: Opened,
    private: Zeroizing<[u8; 32]>,
    /// The file as the sender sealed it.
    item: Item,
    /// Where the app wants it.
    to: Arc<dyn Destination>,
    /// Of the sender's own delivery.
    journal: Mutex<Journal>,
    /// The plain prefix that was compared and sealed again: how many segments,
    /// and its digest so far.
    prefix: Mutex<Option<(u64, blake3::Hasher)>>,
    parts: String,
}

impl Pickup {
    async fn on_disk<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> std::result::Result<T, FailReason> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || work(&this))
            .await
            .map_err(|_| FailReason::NotSaved)?
            .map_err(|_| FailReason::NotSaved)
    }

    /// An error once the permission, the trust or the time is over.
    fn stands(&self) -> Result<()> {
        let _peers = self.state.alone()?;
        let now = crate::now_ms();
        let same = self.v.current(&self.state, now)? == Some(*self.private);
        let open = self.v.record(&self.state)?.1.result.is_none();
        (same && open)
            .then_some(())
            .ok_or_else(|| StateError::new(Invalid))
    }

    /// Something came: it counts as running for a while again.
    fn moved(&self) {
        let mut pickups = lock(&self.state.pickups);
        if let Some(counted) = pickups.senders.get_mut(&self.v.p.sender) {
            let hold_id = self.v.ctx.hold_id.clone();
            counted.waiting.insert(hold_id, crate::now_ms());
        }
    }

    /// The digests of the segments that an earlier attempt wrote for this very
    /// placement.
    fn digests(&self) -> Result<Vec<blake3::Hash>> {
        let text = self.state.storage().load(&self.parts)?.unwrap_or_default();
        let mut lines = text.lines();
        if lines.next() != Some(&data_encoding::HEXLOWER.encode(&self.v.c)) {
            return Ok(Vec::new());
        }
        // A crash can cut the last line.
        let hashes = lines.flat_map(|line| line.as_bytes().chunks(64));
        let hashes = hashes.map_while(|hex| blake3::Hash::from_hex(hex).ok());
        Ok(hashes.collect())
    }

    /// Keeps only the first `count` of them.
    fn keep_digests(&self, count: u64) -> Result<()> {
        let mut text = data_encoding::HEXLOWER.encode(&self.v.c);
        for digest in self.digests()?.iter().take(count as usize) {
            text.push('\n');
            text.push_str(&digest.to_hex());
        }
        self.state.storage().save(&self.parts, &text)
    }

    fn add_digests(&self, digests: &[blake3::Hash]) -> Result<()> {
        let line: String = digests.iter().map(|d| d.to_hex().to_string()).collect();
        self.state.storage().append(&self.parts, &line)
    }

    /// The sealed bytes that an earlier attempt opened: how many, and those
    /// bytes, sealed again from what is on disk.
    ///
    /// shortcut: it reads the partial twice, once to see how much of it is right
    /// and once to seal that; one pass would need `kept` to take a length that
    /// only shows at the end.
    async fn prefix(self: Arc<Self>) -> Option<(u64, SourceReader)> {
        let digests = self.on_disk(Self::digests).await.ok()?;
        let (len, mut plain) = self.to.partial(&self.item).await?;
        // Never the last one, so that something is left to come.
        let most = (self.opened.segments.count() - 1).min(len / BLOCK);
        let mut count = 0;
        let mut block = vec![0; BLOCK as usize];
        for digest in digests.iter().take(most as usize) {
            if plain.read_exact(&mut block).await.is_err() || blake3::hash(&block) != *digest {
                break;
            }
            count += 1;
        }
        if count == 0 {
            return None;
        }
        let (_, mut plain) = self.to.partial(&self.item).await?;
        let (mut sealed, reader) = tokio::io::duplex(SEALED as usize);
        // One that ends early counts as no prefix at all.
        n0_future::task::spawn(async move {
            let mut m = blake3::Hasher::new();
            for (i, digest) in (0..count).zip(&digests) {
                // Never seals bytes that were not compared.
                if plain.read_exact(&mut block).await.is_err() || blake3::hash(&block) != *digest {
                    return;
                }
                m.update(&block);
                let Ok(bytes) = self.opened.segments.transform(i, &block, false) else {
                    return;
                };
                if i + 1 == count {
                    *lock(&self.prefix) = Some((count, m.clone()));
                }
                if sealed.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        });
        Some((count * SEALED, Box::pin(reader)))
    }

    async fn clear(self: Arc<Self>) {
        let _ = self.on_disk(|p| p.state.storage().remove(&p.parts)).await;
        // `open` from 0 throws away what is there.
        if self.to.partial(&self.item).await.is_some()
            && let Ok(part) = self.to.open(&self.item, 0).await
        {
            part.discard().await;
        }
    }
}

/// Takes the sealed bytes, and hands the plain ones to the app's destination.
struct Unsealing(Arc<Pickup>);

impl Destination for Unsealing {
    fn prepare(&self, _: &[Item]) -> BoxFuture<std::result::Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }

    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(self.0.clone().prefix())
    }

    fn open(
        &self,
        _: &Item,
        offset: u64,
    ) -> BoxFuture<std::result::Result<Box<dyn ItemWriter>, FailReason>> {
        let pickup = self.0.clone();
        Box::pin(async move {
            let (at, m) = match offset {
                0 => Default::default(),
                _ => {
                    let prefix = lock(&pickup.prefix).take();
                    let same = prefix.filter(|(count, _)| count * SEALED == offset);
                    same.ok_or(FailReason::NotSaved)?
                }
            };
            // First: a digest must never outlive its segment.
            pickup.on_disk(move |p| p.keep_digests(at)).await?;
            let inner = pickup.to.open(&pickup.item, at * BLOCK).await?;
            Ok(Box::new(Unsealer {
                pickup,
                inner,
                sealed: BytesMut::new(),
                at,
                m,
                digests: Vec::new(),
            }) as Box<dyn ItemWriter>)
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.link(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.link(item)
    }

    /// Only this file: the sender's own delivery may have left others.
    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(self.0.clone().clear())
    }

    fn finish(&self, whole: bool) -> BoxFuture<std::result::Result<(), FailReason>> {
        let pickup = self.0.clone();
        Box::pin(async move {
            let finished = pickup.to.finish(whole).await;
            if let Err(reason) = finished {
                let failed = ItemResult::failed(&pickup.item.id, reason);
                let withdraw = move |p: &Pickup| lock(&p.journal).withdraw(&failed);
                pickup.on_disk(withdraw).await?;
            }
            finished
        })
    }
}

struct Unsealer {
    pickup: Arc<Pickup>,
    inner: Box<dyn ItemWriter>,
    /// The part of a segment that came so far.
    sealed: BytesMut,
    /// The segment that comes now.
    at: u64,
    m: blake3::Hasher,
    /// Of segments that are written, and whose digests are not on disk yet.
    digests: Vec<blake3::Hash>,
}

impl ItemWriter for Unsealer {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<std::result::Result<(), FailReason>> {
        self.sealed.extend_from_slice(&bytes);
        let segments = &self.pickup.opened.segments;
        let mut plain = BytesMut::new();
        while let Ok(len) = segments.length(self.at)
            && self.sealed.len() >= len + 16
        {
            let sealed = self.sealed.split_to(len + 16);
            let Ok(segment) = segments.transform(self.at, &sealed, true) else {
                return Box::pin(async { Err(FailReason::HashMismatch) });
            };
            self.m.update(&segment);
            self.digests.push(blake3::hash(&segment));
            plain.extend_from_slice(&segment);
            self.at += 1;
        }
        self.pickup.moved();
        if plain.is_empty() {
            return Box::pin(async { Ok(()) });
        }
        let write = self.inner.write(plain.freeze());
        let digests = match self.digests.len() >= DIGESTS {
            true => std::mem::take(&mut self.digests),
            false => Vec::new(),
        };
        let pickup = self.pickup.clone();
        Box::pin(async move {
            write.await?;
            if !digests.is_empty() {
                pickup.on_disk(move |p| p.add_digests(&digests)).await?;
            }
            Ok(())
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let Self {
            pickup,
            inner,
            sealed,
            at,
            m,
            ..
        } = *self;
        let m = m.finalize();
        let whole = sealed.is_empty()
            && at == pickup.opened.segments.count()
            && m == pickup.opened.m
            && intent.digest().is_some_and(|t| *t.as_bytes() == pickup.v.t);
        Box::pin(async move {
            let failed = ItemResult::failed("0", FailReason::NotSaved);
            if !whole || pickup.on_disk(Pickup::stands).await.is_err() {
                inner.discard().await;
                pickup.clear().await;
                return failed;
            }
            let intent = lock(&pickup.journal).intents.of(&pickup.item.id, m);
            let mut result = inner.commit(intent).await;
            result.id.clone_from(&pickup.item.id);
            let noted = result.clone();
            let note = move |p: &Pickup| lock(&p.journal).note_file(&noted, &m);
            if pickup.on_disk(note).await.is_err() {
                // The next look at the record finds it on the disk.
                return failed;
            }
            result.id = "0".into();
            result
        })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        let Self {
            pickup,
            inner,
            digests,
            ..
        } = *self;
        Box::pin(async move {
            inner.keep().await;
            if !digests.is_empty() {
                let _ = pickup.on_disk(move |p| p.add_digests(&digests)).await;
            }
        })
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        let Self { pickup, inner, .. } = *self;
        Box::pin(async move {
            inner.discard().await;
            let _ = pickup.on_disk(|p| p.state.storage().remove(&p.parts)).await;
        })
    }
}

impl Hub {
    /// Takes the one offer that follows `ready` (§11.11).
    pub(in crate::v2) async fn receive_pickup(
        &self,
        mut serving: Serving<'_>,
        offer: &Offer,
        asked: &HoldMessage,
    ) -> std::result::Result<Handled, Error> {
        let no = |reason| Ok(Handled::Declined(reason));
        let holder = self.negotiated.peer().to_string();
        let host = serving.host;
        let [sealed] = offer.items.as_slice() else {
            return Err(Error::Unexpected);
        };
        let Some(key) = host
            .hold_key()
            .filter(|k| k.public().to_string() == self.me)
        else {
            return no(DeclineReason::Unauthorized);
        };
        let shown = Shown::of(asked).ok_or(Error::Unexpected)?;
        let Ok(v) = shown.verify(&self.me, &holder) else {
            return no(DeclineReason::Unauthorized);
        };
        if !offer.valid()
            || offer.hold_id != asked.hold_id
            || offer.delivery_id != asked.pickup_id
            || sealed.size != Some(v.ctx.sealed_bytes)
        {
            return no(DeclineReason::Unauthorized);
        }
        // As for any offer, and before anything is opened (§4.5, §5.2).
        if offer.over_a_cap(self.negotiated.limits()) {
            return no(DeclineReason::TooLarge);
        }
        let routes = self.negotiated.routes();
        let payload_on = |path| routes.payload_on(path);
        if !reached(&self.conn, &self.ours, CONTROL_PATH, payload_on).await {
            return no(DeclineReason::RoutePolicy);
        }
        let state = host.state().clone();
        let sender = v.p.sender.clone();
        let name = accepted(&sender, &v.ctx.hold_id);
        if !lock(&state.pickups).running.insert(name.clone()) {
            return no(DeclineReason::Busy);
        }
        let _running = Running(state.clone(), name.clone());
        let (private, accepted_before) = {
            let _peers = state.alone()?;
            let record = v.record(&state).ok().filter(|(_, r)| r.result.is_none());
            let private = v.current(&state, crate::now_ms()).ok().flatten();
            let Some(((_, record), private)) = record.zip(private) else {
                return no(DeclineReason::Unauthorized);
            };
            (Zeroizing::new(private), record.original.is_some())
        };
        let Ok(opened) = v.envelope(&private) else {
            return no(DeclineReason::Unauthorized);
        };
        let m = opened.m;
        let item = Item {
            id: opened.item.item_id.clone(),
            kind: ItemKind::File,
            path: Some(opened.item.name.clone()),
            size: Some(opened.segments.size),
            blake3: Some(m.to_hex().to_string()),
            modified_ms: opened.item.modified_ms,
            ..Item::default()
        };
        if !receive::acceptable(&item) {
            return no(DeclineReason::Unauthorized);
        }
        // The record of the sender's own delivery, so that the file comes once,
        // whichever way (§9.4).
        let delivery = opened.item.delivery_id.clone();
        let original = Key::new(Side::Receiver, &sender, &delivery);
        let Some(_turn) = state.attempt(&original, A_LOOK, None).await else {
            return no(DeclineReason::Busy);
        };
        let known = state.record(&original)?;
        // Whichever way it was accepted, also by another holder.
        let accepted_before = accepted_before || known.is_some();
        if let Some(known) = &known {
            if known.scope.as_deref() == Some(FETCHED) {
                return no(DeclineReason::Unauthorized);
            }
            let arrived = known.result(&item.id).is_some_and(ItemResult::arrived);
            if arrived && known.digest(&item.id) == item.blake3.as_deref() {
                {
                    let _peers = state.alone()?;
                    let record = v.record(&state)?;
                    let now = crate::now_ms();
                    state.end_accepted(&key, &v, record, Outcome::Saved, now)?;
                }
                let saved = [ItemResult::new("0", Status::Saved)];
                let limits = self.negotiated.limits();
                v2_receive::tell(&self.conn, serving.control, offer, limits, &saved).await?;
                return Ok(Handled::Over);
            }
            if arrived || known.dropped(&item.id) || !known.matches([&item]) {
                return no(DeclineReason::Unauthorized);
            }
        }
        // `again`: the person said it to another copy of this file, and it counts once.
        let declined = |again: bool| {
            let _peers = state.alone()?;
            let now = crate::now_ms();
            // The person may have ended all of it meanwhile.
            if !matches!(v.current(&state, now), Ok(Some(_))) {
                return no(DeclineReason::Unauthorized);
            }
            if !again {
                state.note_declined(&sender, now)?;
                state.note_answer(&sender, &delivery, &item, false, now)?;
            }
            let record = v.record(&state)?;
            state.end_accepted(&key, &v, record, Outcome::Declined, now)?;
            no(DeclineReason::UserDeclined)
        };
        if state.has_refused(&sender, &delivery, &item, crate::now_ms())? {
            return declined(true);
        }
        let accepted = {
            {
                let mut pickups = lock(&state.pickups);
                let counted = pickups.senders.entry(sender.clone()).or_default();
                if std::mem::replace(&mut counted.asking, true) {
                    return no(DeclineReason::Busy);
                }
            }
            let _question = Question(state.clone(), sender.clone());
            let asking = host.held(HeldOffer {
                sender: sender.clone(),
                holder: holder.clone(),
                delivery_id: delivery.clone(),
                item: item.clone(),
                expires_at_ms: v.ctx.expires_at_ms,
                accepted_before,
            });
            let ways = Ways {
                token: None,
                paired: None,
            };
            match serving.ask(&offer.transfer_id, asking, ways).await? {
                Asked::Yes(accepted) => accepted,
                Asked::Withdrawn => return Ok(Handled::Refused),
                Asked::Lost => return Ok(Handled::Lost),
                Asked::No(DeclineReason::UserDeclined) => return declined(false),
                Asked::No(reason @ (DeclineReason::NoAnswer | DeclineReason::StorageFull)) => {
                    return no(reason);
                }
                Asked::No(_) => return no(DeclineReason::Busy),
            }
        };
        let Accepted {
            destination,
            cancel,
            events,
            ..
        } = accepted;
        let to: Arc<dyn Destination> = destination.into();
        if let Err(reason) = to.prepare(std::slice::from_ref(&item)).await {
            host.refused(reason);
            return no(reason);
        }
        // Both on disk before `accept` leaves (§9.3).
        {
            let _peers = state.alone()?;
            let now = crate::now_ms();
            if v.current(&state, now).ok().flatten() != Some(*private) {
                return no(DeclineReason::Unauthorized);
            }
            let (_, mut record) = v.record(&state)?;
            record.original = Some(Original {
                delivery_id: delivery.clone(),
                item_id: item.id.clone(),
                blake3: m.to_hex().to_string(),
            });
            state.keep_accepted(&name, &record, now)?;
        }
        // A token of the sender's own delivery keeps its say about that one.
        let scope = known.and_then(|known| known.scope);
        let one = std::slice::from_ref(&item);
        let journal = state.journal(&original, &sender, &delivery, one, scope)?;
        serving.slot.keep();
        let mut take = Item::from(sealed);
        take.blake3 = Some(data_encoding::HEXLOWER.encode(&v.t));
        let take = [take];
        let pickup = Arc::new(Pickup {
            state: state.clone(),
            v,
            opened,
            private,
            item,
            to,
            journal: Mutex::new(journal),
            prefix: Mutex::default(),
            parts: parts(&name),
        });
        let unsealing = Unsealing(pickup.clone());
        // Of the push itself nothing is remembered: `present` finds out how it is.
        let push = Key::new(Side::Receiver, &holder, offer.delivery());
        let mut outer = Arc::new(State::new(Memory::default())).journal(
            &push,
            &holder,
            offer.delivery(),
            &take,
            None,
        )?;
        let limits = *self.negotiated.limits();
        let canceller = Canceller::default();
        let running = v2_receive::Run {
            conn: &self.conn,
            negotiated: &self.negotiated,
            ours: &self.ours,
            control: serving.control,
            streams: &mut serving.streams,
            offer,
            limits,
            take: &take,
            prove: &[],
            destination: Some(&unsealing),
            journal: &mut outer,
            resume: true,
            local: false,
            cancel: canceller.token(),
            events: events.clone(),
        }
        .go();
        let running = Box::pin(follow(&self.conn, &events, running));
        let watched = pickup.clone();
        let over = async move {
            let mut tick = n0_future::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                if watched.on_disk(Pickup::stands).await.is_err() {
                    return;
                }
            }
        };
        let (outcome, path) = unless(&cancel, over, &canceller, running).await;
        let result = outcome.results.into_values().next();
        let result = result.unwrap_or_else(|| ItemResult::failed("0", FailReason::NotReceived));
        let ended = pickup
            .on_disk({
                let saved = result.arrived();
                move |p| {
                    let _peers = p.state.alone()?;
                    if saved {
                        let record = p.v.record(&p.state)?;
                        let now = crate::now_ms();
                        p.state
                            .end_accepted(&key, &p.v, record, Outcome::Saved, now)?;
                    }
                    lock(&p.journal).finish()
                }
            })
            .await;
        // The file is there all the same, and the next `present` signs it.
        let lost = outcome.lost.or(ended
            .err()
            .map(|_| Error::from(StateError::new("the result of a held file was not stored"))));
        host.received(ReceiveReport {
            peer: sender,
            transfer_id: offer.transfer_id.clone(),
            delivery_id: delivery,
            items: vec![Received {
                path: pickup.item.path.clone(),
                result: ItemResult {
                    id: pickup.item.id.clone(),
                    ..result.clone()
                },
            }],
            cancelled: outcome.cancelled,
            error: lost.clone(),
            path,
            // The sealed description has no field for it (§11.11).
            executables: 0,
            exec_dropped: 0,
        });
        if let Some(error) = lost {
            return Err(error);
        }
        let saved = result.arrived();
        v2_receive::tell(&self.conn, serving.control, offer, &limits, &[result]).await?;
        Ok(match saved {
            true => Handled::Over,
            false => Handled::Refused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presented() -> (Arc<State>, SecretKey, HoldMessage, String, u64) {
        const ALL: &str = include_str!("../../../../../docs/protocol/fixtures/hold-v2.json");
        let all: serde_json::Value = serde_json::from_str(ALL).unwrap();
        let seed = all["keys"]["recipient"]["secret_seed"].as_str().unwrap();
        let seed = data_encoding::HEXLOWER.decode(seed.as_bytes()).unwrap();
        let key = SecretKey::from_bytes(&seed.try_into().unwrap());
        let shown = |c: &&serde_json::Value| c["steps"][0]["reply"]["state"] == "ready";
        let cases = all["pickups"].as_array().unwrap();
        let step = &cases.iter().find(shown).unwrap()["steps"][0];
        let asked: HoldMessage = serde_json::from_value(step["message"].clone()).unwrap();
        let (from, now) = (
            step["from"].as_str().unwrap(),
            step["now_ms"].as_u64().unwrap(),
        );
        let state = Arc::new(State::new(Memory::default()));
        for id in [from, asked.sender.as_deref().unwrap()] {
            let link = crate::link::Link::new(id.into(), crate::link::Mode::Push);
            state.import_paired(link, id, 1).unwrap();
        }
        (state, key, asked, from.to_owned(), now)
    }

    /// Else a sender could fill this disk with results for a permission that is gone.
    #[tokio::test]
    async fn a_sender_gets_only_so_many_results_in_an_hour() {
        let (state, key, asked, from, now) = presented();
        let sender = asked.sender.clone().unwrap();
        let mut full = Counted::default();
        assert!((0..PLACEMENTS).all(|n| full.looks_at(&n.to_string(), now)));
        lock(&state.pickups).senders.insert(sender, full);
        for (later, says) in [(0, LATER), (HOUR_MS, "ended")] {
            let reply = state.answer_pickup_at(&key, true, &asked, &from, now + later);
            assert_eq!(reply.await.unwrap().unwrap().state.as_deref(), Some(says));
        }
    }

    /// A pair of sender and `hold_id` gets one result (§11.11, "At R"), also if
    /// the clock ran ahead once and the record of the pair went with that (#169).
    #[tokio::test]
    async fn a_clock_that_ran_ahead_once_signs_no_second_result() {
        let (state, key, asked, from, now) = presented();
        let from = from.as_str();
        // The permission is not in these records, so the first answer is `withdrawn`.
        let first = state.answer_pickup_at(&key, true, &asked, from, now);
        let first = first.await.unwrap().unwrap();
        assert_eq!(first.state.as_deref(), Some("ended"));
        // One look with a clock that is far ahead, as a start or a new placement makes it.
        state.forget_accepted(now + 400 * 86_400_000).unwrap();
        // Another process was checking the original delivery when the record went.
        let v = Shown::of(&asked)
            .unwrap()
            .verify(&key.public().to_string(), from)
            .unwrap();
        {
            let _peers = state.alone().unwrap();
            let known = v.record(&state).unwrap();
            assert!(
                state
                    .end_accepted(&key, &v, known, Outcome::Saved, now)
                    .is_err()
            );
        }
        // The clock is right again, and the holder brings the file once more.
        let again = state.answer_pickup_at(&key, true, &asked, from, now + 1);
        let second = again.await.unwrap().and_then(|reply| reply.result);
        assert!(second.is_none() || second == first.result);
        // So does a later look, with a right clock: the time never moves back.
        let ends = state
            .get::<u64>("hold-forgotten")
            .unwrap()
            .expect("it is stored");
        state.forget_accepted(now + 1).unwrap();
        for at in [ends - 1, ends] {
            let over = state.answer_pickup_at(&key, true, &asked, from, at).await;
            assert!(over.unwrap().is_none());
        }
        // Without that time it can't know whether it forgot a pair.
        for damaged in ["?", "0", "null", "false", "1.5", "-1"] {
            state.storage().save("hold-forgotten", damaged).unwrap();
            let unread = state.answer_pickup_at(&key, true, &asked, from, now);
            assert!(unread.await.unwrap().is_none());
        }
    }
}
