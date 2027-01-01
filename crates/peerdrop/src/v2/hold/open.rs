//! Local checks after admission. The application controls trust, route and space.
//! No operation here publishes a file or signs a saved result.

use super::{
    Held, Invalid, Outcome, Placement, Statement,
    seal::{Context, Evidence, Item, Verified},
};
use crate::now_ms;
use crate::state::{Result, State, StateError, lock};
use crate::v2::Trust;
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// The authenticated holder and the fields to check against the recipient's own identity.
pub struct Presented<'a> {
    pub holder: &'a str,
    pub hold_id: &'a str,
    pub sender: &'a str,
    pub permission: &'a Statement,
    pub evidence: &'a Evidence,
}

#[non_exhaustive]
pub enum Opening {
    /// Only metadata and a verified private partial. Publication requires separate consent.
    Verified(Item),
    /// Repeat these exact signed bytes. No file was opened.
    Result(Statement),
}

const ACCEPTED: &str = "hold-accepted-";
/// How long a placement stays bound after its deadline: 30 days.
const REMEMBERED_MS: u64 = 2_592_000_000;
const HOUR_MS: u64 = 3_600_000;
/// The latest deadline among the placements that it forgot.
const FORGOTTEN: &str = "hold-forgotten";

/// What this recipient keeps of a placement: digests and ids, and no name, path
/// or key. While it is there, no other placement has this pair of sender and
/// `hold_id`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    placement: [u8; 32],
    sealed: [u8; 32],
    envelope: [u8; 32],
    expires_at_ms: u64,
    /// Set before the first byte is accepted.
    #[serde(default)]
    pub(super) original: Option<Original>,
    pub(super) result: Option<Statement>,
}

/// The delivery and item that the sender sealed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Original {
    pub(super) delivery_id: String,
    pub(super) item_id: String,
    pub(super) blake3: String,
}

/// Where the record of this pair is.
pub(super) fn accepted(sender: &str, hold_id: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(sender.as_bytes()).update(hold_id.as_bytes());
    format!("{ACCEPTED}{}", hash.finalize().to_hex())
}

/// Where the digests of the segments that are here are.
pub(super) fn parts(accepted: &str) -> String {
    accepted.replace(ACCEPTED, "hold-parts-")
}

impl Verified {
    /// An error if the pair belongs to another placement.
    pub(super) fn record(&self, state: &State) -> Result<(String, Record)> {
        let name = accepted(&self.p.sender, &self.ctx.hold_id);
        let new = Record {
            placement: self.c,
            sealed: self.t,
            envelope: blake3::hash(&self.e).into(),
            expires_at_ms: self.ctx.expires_at_ms,
            original: None,
            result: None,
        };
        let Some(record) = state.get::<Record>(&name)? else {
            return Ok((name, new));
        };
        let same = Record {
            original: record.original.clone(),
            result: record.result.clone(),
            ..new
        } == record;
        same.then_some((name, record))
            .ok_or_else(|| StateError::new(Invalid))
    }

    /// The key to open it with, if that still may happen. `None`: the person
    /// took the permission back. An error: nothing may happen now.
    pub(super) fn current(&self, state: &State, now: u64) -> Result<Option<[u8; 32]>> {
        // A clock that was ahead may have made it forget this very pair. Before
        // that deadline it could sign a second result, so it knows no time.
        if now < state.forgotten()? {
            return Err(StateError::new(Invalid));
        }
        let place = Placement {
            sender: &self.p.sender,
            holder: &self.ctx.holder,
            sealed_bytes: self.ctx.sealed_bytes,
            now_ms: now,
        };
        let private = state.opening_key(&self.ctx.permission, now)?;
        if now == 0 || now >= self.ctx.expires_at_ms || !self.p.allows(&place) || !self.p.can_seal()
        {
            return Err(StateError::new(Invalid));
        }
        for peer in [&self.ctx.holder, &self.p.sender] {
            if state.peer(peer)?.is_some_and(|p| p.trust == Trust::Revoked) {
                return Err(StateError::new(Invalid));
            }
        }
        Ok(private)
    }
}

impl State {
    /// Writes the record of a placement. Hold `peers`.
    pub(super) fn keep_accepted(&self, name: &str, record: &Record, now_ms: u64) -> Result<()> {
        if self.storage().load(name)?.is_none() {
            self.forget_accepted(now_ms)?;
        }
        self.put(name, record)?;
        if record.result.is_some() {
            self.storage().remove(&parts(name))?;
        }
        Ok(())
    }

    /// An error if it can't be read. Hold `peers`.
    pub(super) fn forgotten(&self) -> Result<u64> {
        match self.get(FORGOTTEN)? {
            None => Ok(0),
            Some(at @ 1..=super::MAX_INT) => Ok(at),
            Some(_) => Err(StateError::new(Invalid)),
        }
    }

    /// Forgets the placements whose deadline is 30 days over, at most once an
    /// hour, as it reads the record of each. Hold `peers`.
    pub(super) fn forget_accepted(&self, now_ms: u64) -> Result<()> {
        {
            let mut last = lock(&self.forgot_ms);
            if now_ms == 0 || (*last..last.saturating_add(HOUR_MS)).contains(&now_ms) {
                return Ok(());
            }
            *last = now_ms;
        }
        let before = self.forgotten()?;
        let (mut old, mut latest) = (Vec::new(), before);
        for name in self.storage().list(ACCEPTED)? {
            // One that can't be read binds its pair for good.
            let Ok(Some(record)) = self.get::<Record>(&name) else {
                continue;
            };
            if now_ms >= record.expires_at_ms.saturating_add(REMEMBERED_MS) {
                latest = latest.max(record.expires_at_ms);
                old.push(name);
            }
        }
        // First, so that a crash leaves no pair forgotten without it.
        if latest > before {
            self.put(FORGOTTEN, &latest)?;
        }
        for name in old {
            self.storage().remove(&parts(&name))?;
            self.storage().remove(&name)?;
        }
        Ok(())
    }

    /// After admission, recover a lost reply without a clock or either private key.
    pub fn stored_hold_result(
        &self,
        recipient: &str,
        shown: &Presented<'_>,
    ) -> Result<Option<Statement>> {
        let v = shown
            .evidence
            .verify(
                recipient,
                shown.holder,
                shown.hold_id,
                shown.sender,
                shown.permission,
            )
            .map_err(StateError::new)?;
        let _peers = self.alone()?;
        Ok(v.record(self)?.1.result)
    }

    /// Only call for an admitted holder. The caller checks admission before every attempt,
    /// including retries. Supply live route, consent and quota checks in allowed. Decline
    /// only on an explicit refusal. Use a new private partial and discard it on any error.
    pub fn open_hold_file(
        &self,
        key: &SecretKey,
        shown: &Presented<'_>,
        allowed: impl Fn(&Context) -> bool,
        decline: bool,
        source: &mut impl Read,
        partial: &mut impl Write,
    ) -> Result<Opening> {
        let recipient = key.public().to_string();
        let v = shown
            .evidence
            .verify(
                &recipient,
                shown.holder,
                shown.hold_id,
                shown.sender,
                shown.permission,
            )
            .map_err(StateError::new)?;
        // A lost reply can outlive the key, clock or deadline. No policy callback under peers.
        {
            let _peers = self.alone()?;
            if let Some(result) = v.record(self)?.1.result {
                return Ok(Opening::Result(result));
            }
        }
        if !allowed(&v.ctx) {
            return Err(StateError::new(Invalid));
        }
        let private = {
            let _peers = self.alone()?;
            let (name, mut record) = v.record(self)?;
            if let Some(result) = record.result {
                return Ok(Opening::Result(result));
            }
            let now = now_ms();
            let private = v.current(self, now)?;
            if decline || private.is_none() {
                let outcome = if private.is_none() {
                    Outcome::Withdrawn
                } else {
                    Outcome::Declined
                };
                let digest = data_encoding::HEXLOWER.encode(&v.t);
                let held = Held {
                    hold_id: shown.hold_id,
                    recipient: &recipient,
                    sender: shown.sender,
                    sealed_blake3: &digest,
                };
                let result = outcome.sign(key, &held, now).map_err(StateError::new)?;
                record.result = Some(result.clone());
                self.keep_accepted(&name, &record, now)?;
                return Ok(Opening::Result(result));
            }
            self.keep_accepted(&name, &record, now)?;
            zeroize::Zeroizing::new(private.ok_or_else(|| StateError::new(Invalid))?)
        };
        let item = v.open(&private, source, partial).map_err(StateError::new)?;
        if !allowed(&v.ctx) {
            return Err(StateError::new(Invalid));
        }
        let _peers = self.alone()?;
        if v.record(self)?.1.result.is_some() || v.current(self, now_ms())? != Some(*private) {
            return Err(StateError::new(Invalid));
        }
        Ok(Opening::Verified(item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Memory;

    /// Else each new placement would read all the others while pairing waits.
    #[test]
    fn it_looks_for_old_placements_once_an_hour() {
        const NOW: u64 = 1_800_000_000_000;
        let state = State::new(Memory::default());
        let keep = |id: &str, ends: u64, now| {
            let record = Record {
                placement: [0; 32],
                sealed: [0; 32],
                envelope: [0; 32],
                expires_at_ms: ends,
                original: None,
                result: None,
            };
            state
                .keep_accepted(&accepted("s", id), &record, now)
                .unwrap();
        };
        let has = |id: &str| state.get::<Record>(&accepted("s", id)).unwrap().is_some();
        // It doesn't know the time, and that is no look.
        keep("old", NOW - REMEMBERED_MS, 0);
        keep("new", NOW, NOW);
        assert!(!has("old"));
        keep("old", NOW - REMEMBERED_MS, NOW);
        keep("second", NOW, NOW + HOUR_MS - 1);
        assert!(has("old"));
        keep("third", NOW, NOW + HOUR_MS);
        assert!(!has("old") && has("new") && has("second"));
        // The clock was right, so what it forgot keeps it from nothing.
        assert_eq!(state.forgotten().unwrap(), NOW - REMEMBERED_MS);
        let later = NOW + REMEMBERED_MS + HOUR_MS;
        keep("fourth", later, later);
        assert!(!has("new") && state.forgotten().unwrap() == NOW);
    }
}
