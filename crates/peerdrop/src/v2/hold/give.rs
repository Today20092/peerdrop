//! Giving a permission and taking it back (§11.11), and what both peers keep.
//!
//! The recipient's person chooses with [`State::choose_holders`]. The app calls
//! [`Persistent::settle_holding`] whenever a session with that sender starts,
//! and after a new choice. The sender's library answers by itself.

use std::collections::BTreeMap;

use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use super::{Holder, Invalid, MAX_AHEAD_MS, MAX_INT, MAX_LIFE_MS, Permission, Statement, hex};
use crate::control::Error;
use crate::now_ms;
use crate::state::{Result, State, StateError};
use crate::v2::{PairedPeer, Trust};
#[cfg(not(target_family = "wasm"))]
use crate::wire::Item;
use crate::wire::valid_id;

/// The most holders that a person can name for one sender. With `any`, the
/// newest permission for each and the one before it, under which a file may be
/// on its way, fit the 32 that a sender keeps.
pub const MAX_HOLDERS: usize = 15;
/// The most live permissions of one recipient that a sender keeps, so also the
/// most that a recipient keeps live for one sender.
const MAX_TAKEN: usize = 32;
/// The most ids of one recipient that a sender remembers as taken back.
const MAX_REVOKED: usize = 64;

/// Every choice and permission that this recipient gave. One record, so that
/// each act of its person is one stored step.
const GIVEN: &str = "hold-given";

fn taken_from(recipient: &str) -> String {
    format!("hold-from-{recipient}")
}

/// The files of `sender` that this peer's person refused.
#[cfg(not(target_family = "wasm"))]
fn refused_of(sender: &str) -> String {
    format!("hold-refused-{sender}")
}

const ALLOW: &str = "allow";
const REVOKE: &str = "revoke";
const STORED: &str = "stored";
pub(super) const DENIED: &str = "denied";
const REVOKED: &str = "revoked";
pub(super) const RESERVE: &str = "reserve";
pub(super) const STATUS: &str = "status";
pub(super) const STOP: &str = "stop";
pub(super) const RESERVED: &str = "reserved";
#[cfg(not(target_family = "wasm"))]
pub(super) const PRESENT: &str = "present";
#[cfg(not(target_family = "wasm"))]
pub(super) const READY: &str = "ready";
#[cfg(not(target_family = "wasm"))]
pub(super) const LATER: &str = "later";
pub(super) const ENDED: &str = "ended";

/// Whether a holder answers this one, and not a sender.
pub(crate) fn is_for_a_holder(message: &HoldMessage) -> bool {
    [RESERVE, STATUS, STOP, "commit"].contains(&message.op.as_str())
}

/// A message of `x-peerdrop-hold`: a request, or the reply to one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HoldMessage {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<Statement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Statement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// What the recipient signed. An [`Outcome`](super::Outcome) reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Statement>,
}

impl HoldMessage {
    fn allow(permission: Statement) -> Self {
        Self {
            op: ALLOW.into(),
            permission: Some(permission),
            ..Self::default()
        }
    }

    fn revoke(permission_id: String) -> Self {
        Self {
            op: REVOKE.into(),
            permission_id: Some(permission_id),
            ..Self::default()
        }
    }

    fn reply(op: &str, state: &str) -> Self {
        Self {
            op: op.into(),
            state: Some(state.into()),
            ..Self::default()
        }
    }

    /// A question about the placement `hold_id` of `sender`.
    pub(super) fn ask(op: &str, hold_id: &str, sender: &str) -> Self {
        Self {
            op: op.into(),
            hold_id: Some(hold_id.into()),
            sender: Some(sender.into()),
            ..Self::default()
        }
    }

    /// Asks how it is.
    pub(crate) fn look(hold_id: &str, sender: &str) -> Self {
        Self::ask(STATUS, hold_id, sender)
    }

    /// The reply about it.
    pub(super) fn about(op: &str, hold_id: &str, sender: &str, state: &str) -> Self {
        Self {
            state: Some(state.into()),
            ..Self::ask(op, hold_id, sender)
        }
    }

    /// The reply that it is over, with what the recipient signed about it.
    pub(super) fn ended(op: &str, hold_id: &str, sender: &str, result: Statement) -> Self {
        Self {
            result: Some(result),
            ..Self::about(op, hold_id, sender, ENDED)
        }
    }

    pub(crate) fn valid(&self) -> bool {
        let code = |text: &str| {
            let part =
                |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-';
            (1..=64).contains(&text.len()) && text.bytes().all(part)
        };
        code(&self.op)
            && self.state.as_deref().is_none_or(code)
            && [
                &self.permission_id,
                &self.hold_id,
                &self.upload_id,
                &self.pickup_id,
            ]
            .iter()
            .all(|id| id.as_deref().is_none_or(valid_id))
            && [&self.sender, &self.recipient]
                .iter()
                .all(|id| id.as_deref().is_none_or(|id| hex::<32>(id).is_ok()))
            && self.sealed_bytes.is_none_or(|bytes| bytes > 0)
            && self
                .sealed_blake3
                .as_deref()
                .is_none_or(|s| hex::<32>(s).is_ok())
            && self
                .max_rate
                .is_none_or(|n| (16_384..=MAX_INT).contains(&n))
            && [self.sealed_bytes, self.reserve_until_ms, self.expires_at_ms]
                .iter()
                .all(|number| number.is_none_or(|number| number <= MAX_INT))
    }

    /// Whether the other peer said that it did what was asked.
    pub(crate) fn confirms(&self, asked: &Self) -> bool {
        let done = match asked.op.as_str() {
            ALLOW => STORED,
            _ => REVOKED,
        };
        self.op == asked.op && self.state.as_deref() == Some(done)
    }
}

/// What a sender keeps of one recipient. [`State`] does this for a session;
/// an app that carries the messages itself may use it too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    permissions: Vec<Statement>,
    /// The ids that were taken back, and until when each is remembered.
    revoked: Vec<(String, u64)>,
}

impl Taken {
    /// The reply of `me` to what the recipient `from`, whom its person knows,
    /// asks. `None`: this version does not know the `op`. An error: malformed.
    /// Store this record before the reply goes out.
    pub fn answer(
        &mut self,
        asked: &HoldMessage,
        me: &str,
        from: &str,
        now_ms: u64,
    ) -> std::result::Result<Option<HoldMessage>, Invalid> {
        let state = match asked.op.as_str() {
            ALLOW => {
                let statement = asked.permission.as_ref().ok_or(Invalid)?;
                match self.take(statement, me, from, now_ms) {
                    true => STORED,
                    false => DENIED,
                }
            }
            REVOKE => {
                let id = asked.permission_id.as_ref().ok_or(Invalid)?;
                self.forget(id, from, now_ms);
                REVOKED
            }
            _ => return Ok(None),
        };
        Ok(Some(HoldMessage::reply(&asked.op, state)))
    }

    fn take(&mut self, statement: &Statement, me: &str, from: &str, now_ms: u64) -> bool {
        let Ok(new) = Permission::read(statement, from) else {
            return false;
        };
        if new.sender != me
            || new.signed_ms > now_ms.saturating_add(MAX_AHEAD_MS)
            || new.expires_at_ms <= now_ms
            || self.revoked.iter().any(|(id, _)| *id == new.permission_id)
        {
            return false;
        }
        let known = self.usable(from, now_ms);
        let same = known
            .iter()
            .find(|(_, p)| p.permission_id == new.permission_id);
        if let Some((same, _)) = same {
            return same == statement;
        }
        if known.len() >= MAX_TAKEN {
            return false;
        }
        self.permissions = known.into_iter().map(|(statement, _)| statement).collect();
        self.permissions.push(statement.clone());
        true
    }

    fn forget(&mut self, id: &str, from: &str, now_ms: u64) {
        let left = self.usable(from, now_ms).into_iter();
        let left = left.filter(|(_, p)| p.permission_id != id);
        self.permissions = left.map(|(statement, _)| statement).collect();
        self.revoked
            .retain(|(old, until)| old != id && *until > now_ms);
        if self.revoked.len() >= MAX_REVOKED {
            self.revoked.remove(0);
        }
        let until = now_ms.saturating_add(MAX_LIFE_MS + MAX_AHEAD_MS);
        self.revoked.push((id.to_owned(), until));
    }

    /// The permissions of the recipient `from` that have not ended. Ask
    /// [`Permission::allows`] before a file is placed under one.
    #[must_use]
    pub fn usable(&self, from: &str, now_ms: u64) -> Vec<(Statement, Permission)> {
        let read = |statement: &Statement| {
            let permission = Permission::read(statement, from).ok()?;
            (now_ms < permission.expires_at_ms).then(|| (statement.clone(), permission))
        };
        self.permissions.iter().filter_map(read).collect()
    }
}

/// What a recipient's person lets one sender do while the recipient is away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderChoice {
    /// The peer ids of the holders that this sender may use, at most
    /// [`MAX_HOLDERS`].
    pub holders: Vec<String>,
    /// Also any holder that the sender picks. Ask for this with a switch of
    /// its own, that is off: devices that this peer never heard of then learn
    /// its peer id, its address and when it is online.
    pub any: bool,
    /// The largest sealed file of one placement.
    pub max_sealed_bytes: u64,
    /// When it ends, if the person set an end.
    pub ends_ms: Option<u64>,
}

impl HolderChoice {
    fn fits(&self, me: &str, sender: &str) -> bool {
        let peer = |id: &str| hex::<32>(id).is_ok() && id != me;
        peer(sender)
            && self.holders.len() <= MAX_HOLDERS
            && self.holders.iter().all(|id| peer(id) && id != sender)
            && (1..=MAX_INT).contains(&self.max_sealed_bytes)
    }

    fn covers(&self, given: &Given) -> bool {
        let holder = match given.holder.as_str() {
            super::ANY => self.any,
            id => self.holders.iter().any(|holder| holder == id),
        };
        holder
            && given.max_sealed_bytes <= self.max_sealed_bytes
            && self.ends_ms.is_none_or(|ends| given.expires_at_ms <= ends)
    }
}

/// A permission that this recipient gave. One that is not here is taken back.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Given {
    permission_id: String,
    sender: String,
    holder: String,
    max_sealed_bytes: u64,
    signed_ms: u64,
    expires_at_ms: u64,
    /// Taken back, and the sender has not confirmed it yet.
    ended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed: Option<Statement>,
}

impl Given {
    /// The same bytes each time, so a lost reply needs no second permission.
    fn sign(
        &self,
        key: &SecretKey,
        seal_key: Option<String>,
    ) -> std::result::Result<Statement, Invalid> {
        Permission {
            seal_key,
            permission_id: self.permission_id.clone(),
            recipient: key.public().to_string(),
            sender: self.sender.clone(),
            holder: match self.holder.as_str() {
                super::ANY => Holder::Any,
                id => Holder::Named(id.into()),
            },
            max_sealed_bytes: self.max_sealed_bytes,
            signed_ms: self.signed_ms,
            expires_at_ms: self.expires_at_ms,
        }
        .sign(key)
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Book {
    /// By sender.
    choices: BTreeMap<String, HolderChoice>,
    /// The oldest first.
    given: Vec<Given>,
    /// When this peer last declined held files of a sender, the oldest first.
    #[serde(default)]
    declined: BTreeMap<String, Vec<u64>>,
}

/// After so many refusals within a day, a sender's held files wait for a day.
#[cfg(not(target_family = "wasm"))]
const DECLINES: usize = 3;
#[cfg(not(target_family = "wasm"))]
const DAY_MS: u64 = 86_400_000;
/// The most refused files of one sender that are remembered, and for how long:
/// no copy from before the refusal lasts longer.
#[cfg(not(target_family = "wasm"))]
const MAX_REFUSED: usize = 64;
#[cfg(not(target_family = "wasm"))]
const REFUSED_MS: u64 = 30 * DAY_MS;

/// Each refused file and until when it is remembered, the oldest first.
#[cfg(not(target_family = "wasm"))]
type Refused = Vec<(String, u64)>;

/// One file of a sender, whichever way it comes.
#[cfg(not(target_family = "wasm"))]
fn file_of(delivery_id: &str, item: &Item) -> String {
    format!("{delivery_id} {}", item.identity())
}

impl Book {
    /// Ends every permission that allows more than the choices do now.
    fn enforce(&mut self) {
        for given in &mut self.given {
            let choice = self.choices.get(&given.sender);
            given.ended |= !choice.is_some_and(|choice| choice.covers(given))
                || (given.signed.is_some() && given.private.is_none());
            if given.ended {
                given.private = None;
            }
        }
    }

    /// The newest live permission of `sender` for `holder`.
    fn newest(&self, sender: &str, holder: &str) -> Option<&Given> {
        let live = |g: &&Given| !g.ended && g.sender == sender && g.holder == holder;
        self.given.iter().rfind(live)
    }

    /// Adds what the choice for `sender` lacks, for each of `holders`.
    fn renew(
        &mut self,
        key: &SecretKey,
        sender: &str,
        holders: &[String],
        choice: &HolderChoice,
        now_ms: u64,
    ) -> Result<()> {
        let end = choice.ends_ms.unwrap_or(MAX_INT);
        let expires_at_ms = end.min(now_ms.saturating_add(MAX_LIFE_MS));
        for holder in holders {
            let lasts = self.newest(sender, holder).is_some_and(|newest| {
                let left = newest.expires_at_ms.saturating_sub(now_ms);
                newest.signed.is_some() && newest.private.is_some() && newest.max_sealed_bytes == choice.max_sealed_bytes
                    // A clock that was set back would make a sender refuse it.
                    && newest.signed_ms <= now_ms.saturating_add(MAX_AHEAD_MS)
                    && (left >= MAX_LIFE_MS / 2 || newest.expires_at_ms >= expires_at_ms)
            });
            if !lasts && expires_at_ms > now_ms {
                let (private, public) = super::seal::new_key();
                let mut given = Given {
                    private: Some(private),
                    signed: None,
                    permission_id: crate::token::new_id(),
                    sender: sender.to_owned(),
                    holder: holder.clone(),
                    max_sealed_bytes: choice.max_sealed_bytes,
                    signed_ms: now_ms,
                    expires_at_ms,
                    ended: false,
                };
                given.signed = Some(given.sign(key, Some(public)).map_err(StateError::new)?);
                self.given.push(given);
                self.make_room(sender);
            }
        }
        Ok(())
    }

    /// Beyond what `sender` keeps, ends the oldest that a newer one replaced.
    fn make_room(&mut self, sender: &str) {
        let live = |g: &&mut Given| !g.ended && g.sender == sender;
        let mut live: Vec<_> = self.given.iter_mut().filter(live).collect();
        if live.len() > MAX_TAKEN {
            let replaced = |i: &usize| live[i + 1..].iter().any(|g| g.holder == live[*i].holder);
            if let Some(oldest) = (0..live.len()).find(replaced) {
                live[oldest].ended = true;
            }
        }
    }
}

/// What to tell a sender next, and about which permission.
pub(crate) struct Due {
    pub(crate) id: String,
    pub(crate) message: HoldMessage,
}

/// For the recipient.
impl State {
    /// Lets `sender` reach this peer, `me`, through holders, as its person
    /// chose. `None` turns it off. Every permission that allows more than that
    /// has ended when this returns, in one stored step. Then call
    /// [`Persistent::settle_holding`](crate::v2::Persistent::settle_holding)
    /// to tell the sender.
    pub fn choose_holders(
        &self,
        me: &str,
        sender: &str,
        choice: Option<HolderChoice>,
    ) -> Result<()> {
        if choice.as_ref().is_some_and(|c| !c.fits(me, sender)) {
            return Err(StateError::new(Invalid));
        }
        let _peers = self.alone()?;
        self.change_book(now_ms(), |book| {
            match choice {
                Some(choice) => book.choices.insert(sender.to_owned(), choice),
                None => book.choices.remove(sender),
            };
            Ok(())
        })?;
        Ok(())
    }

    /// What this peer's person chose for `sender`, if they turned it on.
    pub fn holder_choice(&self, sender: &str) -> Result<Option<HolderChoice>> {
        let book: Option<Book> = self.get(GIVEN)?;
        Ok(book.and_then(|mut book| book.choices.remove(sender)))
    }

    /// Whether this recipient still takes a file from `holder` under the
    /// permission with this id. Ask it beside [`Permission::allows`], which
    /// cannot know that a permission was taken back.
    pub fn is_permitted(&self, permission_id: &str, holder: &str) -> Result<bool> {
        let unpaired = |p: PairedPeer| p.trust == Trust::Revoked;
        let _peers = self.alone()?;
        let now = now_ms();
        let book = self.change_book(now, |_| Ok(()))?;
        let live = |g: &Given| {
            g.permission_id == permission_id
                && !g.ended
                && now < g.expires_at_ms
                && (g.holder == super::ANY || g.holder == holder)
        };
        let Some(given) = book.given.iter().find(|given| live(given)) else {
            return Ok(false);
        };
        for peer in [holder, &given.sender] {
            if self.peer(peer)?.is_some_and(unpaired) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Changes the record if `change` does, on disk before it returns. Hold
    /// `peers`.
    fn change_book(
        &self,
        now_ms: u64,
        change: impl FnOnce(&mut Book) -> Result<()>,
    ) -> Result<Book> {
        let old: Book = self.get(GIVEN)?.unwrap_or_default();
        let mut book = old.clone();
        book.given.retain(|given| now_ms < given.expires_at_ms);
        book.enforce();
        change(&mut book)?;
        book.enforce();
        if book != old {
            self.put(GIVEN, &book)?;
        }
        Ok(book)
    }

    /// What `sender` has to hear next, without the ids in `tried`: first what
    /// was taken back, then the newest permission for each holder. It hears
    /// that one each time they meet, as it may have lost it. `auto`: whether
    /// the route policy lets an unknown holder find this peer.
    pub(crate) fn holding_due(
        &self,
        key: &SecretKey,
        sender: &str,
        auto: bool,
        tried: &[String],
        now_ms: u64,
    ) -> std::result::Result<Option<Due>, Error> {
        let _peers = self.alone()?;
        let mut holders = Vec::new();
        let book = self.change_book(now_ms, |book| {
            let Some(choice) = book.choices.get(sender).cloned() else {
                return Ok(());
            };
            holders.clone_from(&choice.holders);
            if choice.any && auto {
                holders.push(super::ANY.into());
            }
            book.renew(key, sender, &holders, &choice, now_ms)
        })?;
        let new = |id: &String| !tried.contains(id);
        let mut ended = book.given.iter().filter(|g| g.ended && g.sender == sender);
        if let Some(ended) = ended.find(|g| new(&g.permission_id)) {
            let id = ended.permission_id.clone();
            let message = HoldMessage::revoke(id.clone());
            return Ok(Some(Due { id, message }));
        }
        let mut newest = holders.iter().filter_map(|h| book.newest(sender, h));
        let Some(live) = newest.find(|g| new(&g.permission_id)) else {
            return Ok(None);
        };
        let statement = live
            .signed
            .clone()
            .ok_or_else(|| StateError::new(Invalid))?;
        Ok(Some(Due {
            id: live.permission_id.clone(),
            message: HoldMessage::allow(statement),
        }))
    }

    /// Whether `holder` may bring anything here (§11.11), and then whether the
    /// person knows it. Hold `peers`.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn admits_holder(
        &self,
        holder: &str,
        auto: bool,
        now_ms: u64,
    ) -> Result<Option<bool>> {
        match self.peer(holder)?.map(|peer| peer.trust) {
            Some(Trust::Paired) => return Ok(Some(true)),
            Some(Trust::Revoked) => return Ok(None),
            None => {}
        }
        let book = self.change_book(now_ms, |_| Ok(()))?;
        let lets_in = |g: &Given| {
            !g.ended && now_ms > 0 && (g.holder == holder || (g.holder == super::ANY && auto))
        };
        Ok(book.given.iter().any(lets_in).then_some(false))
    }

    /// Whether this peer refused so many held files of `sender` that others wait
    /// now. Hold `peers`.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn declines_much(&self, sender: &str, now_ms: u64) -> Result<bool> {
        let book: Book = self.get(GIVEN)?.unwrap_or_default();
        // Never more than `DECLINES` are kept.
        let times = book.declined.get(sender).filter(|t| t.len() == DECLINES);
        Ok(times.is_some_and(|t| {
            // The clock can move back between refusals.
            let (first, latest) = t
                .iter()
                .fold((u64::MAX, 0), |(a, b), &at| (a.min(at), b.max(at)));
            latest.saturating_sub(first) < DAY_MS
                && latest <= now_ms.saturating_add(MAX_AHEAD_MS)
                && now_ms.saturating_sub(t[DECLINES - 1]) < DAY_MS
        }))
    }

    /// Counts a refusal of a held file of `sender`. Hold `peers`.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn note_declined(&self, sender: &str, now_ms: u64) -> Result<()> {
        self.change_book(now_ms, |book| {
            book.declined
                .retain(|_, times| times.last().is_some_and(|t| now_ms < t + DAY_MS));
            let times = book.declined.entry(sender.to_owned()).or_default();
            times.retain(|t| *t <= now_ms.saturating_add(MAX_AHEAD_MS));
            times.push(now_ms);
            let old = times.len().saturating_sub(DECLINES);
            times.drain(..old);
            Ok(())
        })?;
        Ok(())
    }

    /// Whether the person refused this file of `sender`, whichever way it came.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn has_refused(
        &self,
        sender: &str,
        delivery_id: &str,
        item: &Item,
        now_ms: u64,
    ) -> Result<bool> {
        let files: Refused = self.get(&refused_of(sender))?.unwrap_or_default();
        let file = file_of(delivery_id, item);
        Ok(files.iter().any(|(f, until)| *f == file && now_ms < *until))
    }

    /// Remembers a no of the person for every copy of this file, or that they
    /// took it after all. Only of a sender that may use a holder. Hold `peers`.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn note_answer(
        &self,
        sender: &str,
        delivery_id: &str,
        item: &Item,
        yes: bool,
        now_ms: u64,
    ) -> Result<()> {
        let name = refused_of(sender);
        let old: Refused = self.get(&name)?.unwrap_or_default();
        let file = file_of(delivery_id, item);
        let mut files = old.clone();
        files.retain(|(f, until)| *f != file && now_ms < *until);
        if !yes && self.holder_choice(sender)?.is_some() {
            files.push((file, now_ms.saturating_add(REFUSED_MS)));
            files.drain(..files.len().saturating_sub(MAX_REFUSED));
        }
        if files != old {
            self.put(&name, &files)?;
        }
        Ok(())
    }

    /// Gives a permission with keys from outside: for test vectors.
    #[doc(hidden)]
    pub fn give_as_vector(
        &self,
        me: &str,
        statement: &Statement,
        private: [u8; 32],
        now_ms: u64,
    ) -> Result<()> {
        let p = Permission::read(statement, me).map_err(StateError::new)?;
        let _peers = self.alone()?;
        self.change_book(now_ms, |book| {
            let any = p.holder == Holder::Any;
            let choice = HolderChoice {
                holders: (!any)
                    .then(|| p.holder.as_str().into())
                    .into_iter()
                    .collect(),
                any,
                max_sealed_bytes: p.max_sealed_bytes,
                ends_ms: None,
            };
            book.choices.insert(p.sender.clone(), choice);
            book.given.push(Given {
                permission_id: p.permission_id.clone(),
                sender: p.sender.clone(),
                holder: p.holder.as_str().into(),
                max_sealed_bytes: p.max_sealed_bytes,
                signed_ms: p.signed_ms,
                expires_at_ms: p.expires_at_ms,
                ended: false,
                private: Some(private),
                signed: Some(statement.clone()),
            });
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn invalidate_restored_permissions(&self) -> Result<()> {
        self.change_book(now_ms(), |book| {
            book.choices.clear();
            Ok(())
        })?;
        Ok(())
    }

    /// The caller holds peers and has verified the signed statement against this recipient.
    pub(super) fn opening_key(&self, permission: &Statement, now: u64) -> Result<Option<[u8; 32]>> {
        let book = self.change_book(now, |_| Ok(()))?;
        Ok(book
            .given
            .iter()
            .find(|g| !g.ended && g.signed.as_ref() == Some(permission))
            .and_then(|g| g.private))
    }

    /// The sender confirmed that it stopped using this permission.
    pub(crate) fn holding_ended(&self, permission_id: &str) -> Result<()> {
        let _peers = self.alone()?;
        let told = |g: &Given| g.ended && g.permission_id == permission_id;
        self.change_book(now_ms(), |book| {
            book.given.retain(|g| !told(g));
            Ok(())
        })?;
        Ok(())
    }

    /// Ends what depends on the trust in `peer`, on every side: as a sender, as
    /// a holder for every sender, as a recipient that gave permissions, and as a
    /// sender that this peer holds for. Hold `peers`. If one record fails, the
    /// others are changed all the same.
    pub(crate) fn end_holding(&self, peer: &str) -> Result<()> {
        let given = self.change_book(now_ms(), |book| {
            book.choices.remove(peer);
            for choice in book.choices.values_mut() {
                choice.holders.retain(|holder| holder != peer);
            }
            Ok(())
        });
        let taken = self.storage().remove(&taken_from(peer));
        let freed = self.free_holding(peer);
        given.and(taken).and(freed)
    }
}

/// For the sender.
impl State {
    /// The permissions that `recipient` gave this peer, and that have not ended.
    /// Ask [`Permission::allows`] before a file is placed under one.
    pub fn hold_permissions(&self, recipient: &str) -> Result<Vec<(Statement, Permission)>> {
        let taken: Option<Taken> = self.get(&taken_from(recipient))?;
        Ok(taken.unwrap_or_default().usable(recipient, now_ms()))
    }

    /// Only unpairing or an explicit withdrawal can stop a possible commit.
    pub(super) fn withdrawn(&self, recipient: &str, statement: &Statement) -> Result<bool> {
        let id = Permission::read(statement, recipient)
            .map_err(StateError::new)?
            .permission_id;
        let taken: Option<Taken> = self.get(&taken_from(recipient))?;
        Ok(taken.is_none_or(|t| t.revoked.iter().any(|(old, _)| old == &id)))
    }

    /// The reply of `me` to the request of `from`, stored before it returns, and
    /// whether it did what was asked. For a stranger it did nothing, whatever it
    /// replies.
    pub(crate) fn answer_holding(
        &self,
        asked: &HoldMessage,
        me: &str,
        from: &str,
    ) -> std::result::Result<Option<(HoldMessage, bool)>, Error> {
        let _peers = self.alone()?;
        let key = taken_from(from);
        // A stranger could fill the disk.
        let known = self.paired(from)?.is_some();
        let old: Taken = match known {
            true => self.get(&key)?.unwrap_or_default(),
            false => Taken::default(),
        };
        let mut taken = old.clone();
        let reply = taken.answer(asked, me, from, now_ms());
        let reply = reply.map_err(|_| Error::Unexpected)?;
        if !known {
            let denied = || HoldMessage::reply(ALLOW, DENIED);
            let reply = reply.map(|reply| if reply.op == ALLOW { denied() } else { reply });
            return Ok(reply.map(|reply| (reply, false)));
        }
        if taken != old {
            self.put(&key, &taken)?;
        }
        Ok(reply.map(|reply| {
            let done = reply.state.as_deref() != Some(DENIED);
            (reply, done)
        }))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::link::{Link, Mode};
    use crate::state::Memory;

    const DAY: u64 = 86_400_000;

    fn id(seed: u8) -> String {
        SecretKey::from_bytes(&[seed; 32]).public().to_string()
    }

    const R: u8 = 1;
    const S: u8 = 2;
    const OTHER: u8 = 3;
    const H: u8 = 4;
    const H2: u8 = 5;

    fn choice(holders: &[u8], any: bool) -> HolderChoice {
        HolderChoice {
            holders: holders.iter().map(|seed| id(*seed)).collect(),
            any,
            max_sealed_bytes: 1_000,
            ends_ms: None,
        }
    }

    /// The permissions that `sender` hears of at `now`, without an answer.
    fn hears(state: &State, sender: u8, auto: bool, now: u64) -> Vec<Permission> {
        let key = SecretKey::from_bytes(&[R; 32]);
        let mut tried = Vec::new();
        let mut heard = Vec::new();
        while let Some(due) = state
            .holding_due(&key, &id(sender), auto, &tried, now)
            .unwrap()
        {
            if let Some(statement) = &due.message.permission {
                heard.push(Permission::read(statement, &id(R)).unwrap());
            }
            tried.push(due.id);
        }
        heard
    }

    fn live(state: &State) -> Vec<(String, String)> {
        let book: Book = state.get(GIVEN).unwrap().unwrap_or_default();
        let live = book.given.into_iter().filter(|given| !given.ended);
        live.map(|given| (given.sender, given.holder)).collect()
    }

    /// Two senders, each with two holders and `any`, and two permissions for
    /// each: the older ones are still valid.
    fn all_on() -> State {
        let state = State::new(Memory::default());
        for sender in [S, OTHER] {
            let both = Some(choice(&[H, H2], true));
            state.choose_holders(&id(R), &id(sender), both).unwrap();
            let now = now_ms();
            assert_eq!(hears(&state, sender, true, now - 50 * DAY).len(), 3);
            assert_eq!(hears(&state, sender, true, now).len(), 3);
        }
        assert_eq!(live(&state).len(), 12);
        state
    }

    /// Runs itself again as other processes, which all change one record.
    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn processes_that_share_a_store_undo_nothing() {
        const STORE: &str = "PEERDROP_TEST_SHARED_STORE";
        const EACH: u8 = 25;
        let act = |dir: &std::path::Path, part: u8| {
            let state = State::new(crate::state::Files::open(dir).unwrap());
            for n in 0..EACH {
                let sender = id(100 + part * EACH + n);
                let chosen = Some(choice(&[H], false));
                state.choose_holders(&id(R), &sender, chosen).unwrap();
            }
        };
        if let Ok(store) = std::env::var(STORE) {
            let (part, dir) = store.split_once(' ').unwrap();
            return act(dir.as_ref(), part.parse().unwrap());
        }
        let dir = tempfile::tempdir().unwrap();
        let name = "v2::hold::give::tests::processes_that_share_a_store_undo_nothing";
        let run = |part: u8| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(STORE, format!("{part} {}", dir.path().display()))
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let children = [run(1), run(2), run(3)];
        act(dir.path(), 0);
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let state = State::new(crate::state::Files::open(dir.path()).unwrap());
        let book: Book = state.get(GIVEN).unwrap().unwrap();
        assert_eq!(book.choices.len(), 4 * usize::from(EACH));
    }

    #[test]
    fn each_act_ends_every_live_permission_in_its_row() {
        type Act = fn(&State);
        // What stays for S, and what stays for the other sender.
        let rows: [(&str, Act, &[&str], usize); 7] = [
            (
                "S off",
                |s| s.choose_holders(&id(R), &id(S), None).unwrap(),
                &[],
                6,
            ),
            (
                "any off",
                |s| {
                    let named = Some(choice(&[H, H2], false));
                    s.choose_holders(&id(R), &id(S), named).unwrap();
                },
                &["H", "H2"],
                6,
            ),
            (
                "one holder off",
                |s| {
                    let left = Some(choice(&[H2], true));
                    s.choose_holders(&id(R), &id(S), left).unwrap();
                },
                &["H2", "any"],
                6,
            ),
            (
                "S unpaired",
                |s| assert!(!s.unpair(&id(S)).unwrap()),
                &[],
                6,
            ),
            (
                "H unpaired",
                |s| assert!(!s.unpair(&id(H)).unwrap()),
                &["H2", "any"],
                4,
            ),
            (
                "smaller",
                |s| {
                    let mut less = choice(&[H, H2], true);
                    less.max_sealed_bytes -= 1;
                    s.choose_holders(&id(R), &id(S), Some(less)).unwrap();
                },
                &[],
                6,
            ),
            (
                "an earlier end",
                |s| {
                    // Between the ends of the older and the newer ones.
                    let mut less = choice(&[H, H2], true);
                    less.ends_ms = Some(now_ms() + 60 * DAY);
                    s.choose_holders(&id(R), &id(S), Some(less)).unwrap();
                },
                &["H", "H2", "any"],
                6,
            ),
        ];
        for (name, act, stays, others) in rows {
            let state = all_on();
            act(&state);
            let left = live(&state);
            let (ours, theirs): (Vec<_>, Vec<_>) =
                left.into_iter().partition(|(sender, _)| *sender == id(S));
            assert_eq!(theirs.len(), others, "{name}");
            let count = if name == "an earlier end" { 1 } else { 2 };
            assert_eq!(ours.len(), count * stays.len(), "{name}");
            for holder in stays {
                let holder = match *holder {
                    "H" => id(H),
                    "H2" => id(H2),
                    any => any.to_owned(),
                };
                let kept = ours.iter().filter(|(_, h)| *h == holder).count();
                assert_eq!(kept, count, "{name}: {holder}");
            }
        }
    }

    #[test]
    fn a_smaller_choice_is_signed_anew_and_ends_the_larger_one() {
        let state = all_on();
        let mut less = choice(&[H], false);
        (less.max_sealed_bytes, less.ends_ms) = (10, Some(now_ms() + DAY));
        let chosen = Some(less.clone());
        state.choose_holders(&id(R), &id(S), chosen).unwrap();
        let heard = hears(&state, S, true, now_ms());
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].holder, Holder::Named(id(H)));
        assert_eq!(heard[0].max_sealed_bytes, 10);
        assert_eq!(Some(heard[0].expires_at_ms), less.ends_ms);
        // Its end is the person's, so nothing is signed again before it.
        let later = less.ends_ms.unwrap() - 1;
        assert_eq!(hears(&state, S, true, later), heard);
        assert_eq!(hears(&state, S, true, later + 1), []);
    }

    #[test]
    fn it_signs_again_only_after_half_of_the_time() {
        let state = State::new(Memory::default());
        let on = Some(choice(&[H], false));
        state.choose_holders(&id(R), &id(S), on).unwrap();
        let start = now_ms();
        let first = hears(&state, S, true, start);
        assert_eq!(first[0].expires_at_ms, start + 90 * DAY);
        assert_eq!(hears(&state, S, true, start + 45 * DAY), first);
        let second = hears(&state, S, true, start + 45 * DAY + 1);
        assert_ne!(second, first);
        assert_eq!(second[0].holder, first[0].holder);
        // A clock that was set back: a sender would refuse the newest.
        let set_back = hears(&state, S, true, start + DAY);
        assert_eq!(set_back[0].signed_ms, start + DAY);
    }

    /// Else a clock that was ahead for a moment keeps a sender's held files away
    /// for as long as it was ahead. The Python peer asks again (#169).
    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn noes_from_a_clock_that_was_ahead_bring_no_quiet_now() {
        let state = State::new(Memory::default());
        let (now, ahead) = (now_ms(), 2 * DAY);
        for n in 0..3 {
            state.note_declined(&id(S), now + ahead + n).unwrap();
        }
        assert!(state.declines_much(&id(S), now + ahead + 3).unwrap());
        // The clock is right again.
        assert!(!state.declines_much(&id(S), now).unwrap());
        // Nor do they count with the next one.
        state.note_declined(&id(S), now).unwrap();
        assert!(!state.declines_much(&id(S), now).unwrap());
        // The clock went back in steps. Only the middle refusal is too far ahead.
        state.note_declined(&id(S), now + MAX_AHEAD_MS + 1).unwrap();
        state.note_declined(&id(S), now + 1).unwrap();
        assert!(state.declines_much(&id(S), now + 1).unwrap());
        assert!(!state.declines_much(&id(S), now).unwrap());
    }

    /// A sender can't fill this disk with files that the person refused.
    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn the_notes_of_refused_files_are_few_and_end() {
        let state = State::new(Memory::default());
        let now = now_ms();
        let file = |n: usize| Item {
            id: n.to_string(),
            ..Item::default()
        };
        let note = |n: usize, yes, at| state.note_answer(&id(S), "d", &file(n), yes, at).unwrap();
        let refused = |sender, delivery, n: usize, at| {
            let found = state.has_refused(&id(sender), delivery, &file(n), at);
            found.unwrap()
        };
        note(99, false, now);
        assert!(!refused(S, "d", 99, now), "it may use no holder");
        let on = Some(choice(&[H], false));
        state.choose_holders(&id(R), &id(S), on).unwrap();
        for n in 0..=MAX_REFUSED {
            note(n, false, now + n as u64);
        }
        assert!(!refused(S, "d", 0, now) && refused(S, "d", 1, now));
        assert!(!refused(S, "other", 1, now) && !refused(OTHER, "d", 1, now));
        assert!(!refused(S, "d", 1, now + 1 + 30 * DAY));
        note(1, true, now);
        assert!(!refused(S, "d", 1, now) && refused(S, "d", 2, now));
    }

    #[test]
    fn a_later_end_is_signed_at_once() {
        let state = State::new(Memory::default());
        let (mut on, start) = (choice(&[H], false), now_ms());
        on.ends_ms = Some(start + 2 * DAY);
        let short = Some(on.clone());
        state.choose_holders(&id(R), &id(S), short).unwrap();
        let ends = |heard: Vec<Permission>| heard[0].expires_at_ms;
        assert_eq!(ends(hears(&state, S, true, start)), start + 2 * DAY);
        on.ends_ms = None;
        state.choose_holders(&id(R), &id(S), Some(on)).unwrap();
        assert_eq!(ends(hears(&state, S, true, start)), start + 90 * DAY);
    }

    #[test]
    fn a_renewal_leaves_the_older_ones_valid() {
        let state = State::new(Memory::default());
        let (mut on, start) = (choice(&[H], false), now_ms());
        for (size, day) in [(1, 0), (2, 1), (2, 47)] {
            on.max_sealed_bytes = size;
            let chosen = Some(on.clone());
            state.choose_holders(&id(R), &id(S), chosen).unwrap();
            hears(&state, S, true, start + day * DAY);
        }
        assert_eq!(live(&state).len(), 3);
    }

    #[test]
    fn any_is_signed_only_where_an_unknown_holder_can_find_this_peer() {
        let state = State::new(Memory::default());
        let both = Some(choice(&[H], true));
        state.choose_holders(&id(R), &id(S), both).unwrap();
        let heard = hears(&state, S, false, now_ms());
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].holder, Holder::Named(id(H)));
        assert_eq!(hears(&state, S, true, now_ms()).len(), 2);
        // The policy changed later: the sender is not told of `any` again.
        assert_eq!(hears(&state, S, false, now_ms()), heard);
    }

    #[test]
    fn an_unpaired_holder_is_refused_under_any_too() {
        let state = State::new(Memory::default());
        let any = Some(choice(&[], true));
        state.choose_holders(&id(R), &id(S), any).unwrap();
        let given = hears(&state, S, true, now_ms()).remove(0).permission_id;
        let link = Link::new(id(H), Mode::Push);
        state.import_paired(link, "Desktop", 1).unwrap();
        assert!(state.is_permitted(&given, &id(H)).unwrap());
        state.unpair(&id(H)).unwrap();
        assert!(!state.is_permitted(&given, &id(H)).unwrap());
        assert!(state.is_permitted(&given, &id(H2)).unwrap());
        assert!(!state.is_permitted("another", &id(H2)).unwrap());
    }

    #[test]
    fn a_choice_that_no_permission_could_say_is_refused() {
        let state = State::new(Memory::default());
        let mut empty = choice(&[H], false);
        empty.max_sealed_bytes = 0;
        let many = HolderChoice {
            holders: vec![id(H); MAX_HOLDERS + 1],
            ..choice(&[], false)
        };
        let word = HolderChoice {
            holders: vec!["any".into()],
            ..choice(&[], false)
        };
        for bad in [choice(&[S], false), choice(&[R], false), empty, many, word] {
            assert!(state.choose_holders(&id(R), &id(S), Some(bad)).is_err());
        }
        assert_eq!(state.holder_choice(&id(S)).unwrap(), None);
    }

    #[test]
    fn a_sender_keeps_only_so_many() {
        let (key, now) = (SecretKey::from_bytes(&[R; 32]), now_ms());
        let allow = |n: usize, days: u64| {
            let given = Given {
                private: None,
                signed: None,
                permission_id: format!("p-{n}"),
                sender: id(S),
                holder: id(H),
                max_sealed_bytes: 1,
                signed_ms: now,
                expires_at_ms: now + days * DAY,
                ended: false,
            };
            HoldMessage::allow(given.sign(&key, None).unwrap())
        };
        let mut taken = Taken::default();
        let mut ask = |message: &HoldMessage, now| {
            let reply = taken.answer(message, &id(S), &id(R), now).unwrap().unwrap();
            (reply.state.unwrap(), taken.clone())
        };
        for n in 0..MAX_TAKEN {
            assert_eq!(ask(&allow(n, 1 + n as u64 / 31), now).0, STORED);
        }
        assert_eq!(ask(&allow(99, 2), now).0, DENIED);
        // Those that ended make room.
        assert_eq!(ask(&allow(99, 2), now + DAY).0, STORED);
        for n in 100..100 + MAX_REVOKED {
            ask(&HoldMessage::revoke(format!("p-{n}")), now);
        }
        let (_, full) = ask(&HoldMessage::revoke("p-99".into()), now);
        assert_eq!(full.revoked.len(), MAX_REVOKED);
        assert_eq!(ask(&allow(99, 2), now).0, DENIED);
    }

    #[test]
    fn retries_recheck_the_permission_and_old_placements_disappear() {
        let sender = State::new(Memory::default());
        let link = Link::new(id(R), Mode::Push);
        sender.import_paired(link, "Phone", 1).unwrap();
        let now = now_ms();
        let recipient = State::new(Memory::default());
        let key = SecretKey::from_bytes(&[R; 32]);
        let on = Some(choice(&[H], false));
        recipient.choose_holders(&id(R), &id(S), on).unwrap();
        let allow = recipient
            .holding_due(&key, &id(S), true, &[], now)
            .unwrap()
            .unwrap();
        sender
            .answer_holding(&allow.message, &id(S), &id(R))
            .unwrap();
        let ends = now + 2 * DAY;
        let mut placed = sender
            .place_hold(&id(S), &id(H), &id(R), 1, ends)
            .unwrap()
            .unwrap();
        let due = |at| sender.hold_due(&id(S), &placed.hold_id, at).unwrap();
        assert_eq!(due(now - MAX_AHEAD_MS).unwrap().1.unwrap().op, RESERVE);
        assert_eq!(due(now - MAX_AHEAD_MS - 1).unwrap().1.unwrap().op, STOP);
        assert!(due(ends + 30 * DAY - 1).is_some());
        assert!(due(ends + 30 * DAY).is_none());
        placed.expires_at_ms = now - 31 * DAY;
        sender.put("hold-sent", &[placed]).unwrap();
        assert!(sender.hold_placements().unwrap().is_empty());
    }

    #[test]
    fn a_stranger_leaves_nothing_on_the_disk() {
        let key = SecretKey::from_bytes(&[R; 32]);
        let recipient = State::new(Memory::default());
        let on = Some(choice(&[H], false));
        recipient.choose_holders(&id(R), &id(S), on).unwrap();
        let due = recipient.holding_due(&key, &id(S), true, &[], now_ms());
        let due = due.unwrap().unwrap();
        let sender = State::new(Memory::default());
        let ask = |message: &HoldMessage| {
            let reply = sender.answer_holding(message, &id(S), &id(R)).unwrap();
            let (reply, done) = reply.unwrap();
            (reply.state.unwrap(), done)
        };
        assert_eq!(ask(&due.message), (DENIED.into(), false));
        let revoke = HoldMessage::revoke(due.id);
        // Not a good request, so that a stranger can't go on with it for ever.
        assert_eq!(ask(&revoke), (REVOKED.into(), false));
        assert!(sender.storage().list("hold-").unwrap().is_empty());
        // Paired it is taken, and unpairing forgets it.
        let link = Link::new(id(R), Mode::Push);
        sender.import_paired(link, "Phone", 1).unwrap();
        assert_eq!(ask(&due.message), (STORED.into(), true));
        assert_eq!(sender.hold_permissions(&id(R)).unwrap().len(), 1);
        sender.unpair(&id(R)).unwrap();
        assert!(sender.hold_permissions(&id(R)).unwrap().is_empty());
    }

    #[test]
    fn a_record_that_cannot_be_read_does_not_stop_unpairing() {
        let state = State::new(Memory::default());
        let link = Link::new(id(S), Mode::Push);
        state.import_paired(link, "Phone", 1).unwrap();
        state.storage().save(&taken_from(&id(S)), "{}").unwrap();
        state.storage().save(GIVEN, "{").unwrap();
        assert!(state.unpair(&id(S)).is_err());
        assert_eq!(state.paired(&id(S)).unwrap(), None);
        assert_eq!(state.storage().load(&taken_from(&id(S))).unwrap(), None);
    }

    #[test]
    fn an_unpaired_sender_is_refused_whatever_the_record_says() {
        let state = State::new(Memory::default());
        let link = Link::new(id(S), Mode::Push);
        state.import_paired(link, "Phone", 1).unwrap();
        let on = Some(choice(&[H], false));
        state.choose_holders(&id(R), &id(S), on).unwrap();
        let given = hears(&state, S, true, now_ms()).remove(0).permission_id;
        assert!(state.is_permitted(&given, &id(H)).unwrap());
        // As if the record could not be changed as the person unpaired it.
        let old = state.storage().load(GIVEN).unwrap().unwrap();
        state.unpair(&id(S)).unwrap();
        state.storage().save(GIVEN, &old).unwrap();
        assert!(!state.is_permitted(&given, &id(H)).unwrap());
    }

    #[test]
    fn a_size_raised_again_and_again_always_fits_the_sender() {
        let state = State::new(Memory::default());
        let holders: Vec<u8> = (10..10 + MAX_HOLDERS as u8).collect();
        let (key, now) = (SecretKey::from_bytes(&[R; 32]), now_ms());
        let mut taken = Taken::default();
        for size in 1..=5 {
            let mut more = choice(&holders, true);
            more.max_sealed_bytes = size;
            state.choose_holders(&id(R), &id(S), Some(more)).unwrap();
            let mut tried = Vec::new();
            while let Some(due) = state.holding_due(&key, &id(S), true, &tried, now).unwrap() {
                let reply = taken.answer(&due.message, &id(S), &id(R), now);
                assert!(reply.unwrap().unwrap().confirms(&due.message), "{size}");
                if due.message.op == REVOKE {
                    state.holding_ended(&due.id).unwrap();
                }
                tried.push(due.id);
            }
            let usable = taken.usable(&id(R), now);
            let newest = usable.iter().filter(|(_, p)| p.max_sealed_bytes == size);
            assert_eq!(newest.count(), MAX_HOLDERS + 1);
            assert_eq!(usable.len(), MAX_TAKEN.min(size as usize * 16));
            assert_eq!(live(&state).len(), usable.len());
        }
    }
}
