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

#[derive(Serialize, Deserialize)]
struct Record {
    ctx: Context,
    digest: [u8; 32],
    sealed: [u8; 32],
    envelope: [u8; 32],
    result: Option<Statement>,
}

impl Verified {
    fn record(&self, state: &State) -> Result<(String, Record)> {
        let mut hash = blake3::Hasher::new();
        hash.update(self.p.sender.as_bytes())
            .update(self.ctx.hold_id.as_bytes());
        let name = format!("hold-accepted-{}", hash.finalize().to_hex());
        let envelope = blake3::hash(&self.e).into();
        let record: Record = state.get(&name)?.unwrap_or_else(|| Record {
            ctx: self.ctx.clone(),
            digest: self.c,
            sealed: self.t,
            envelope,
            result: None,
        });
        if record.ctx != self.ctx
            || record.digest != self.c
            || record.sealed != self.t
            || record.envelope != envelope
        {
            return Err(StateError::new(Invalid));
        }
        Ok((name, record))
    }

    fn current(&self, state: &State, now: u64) -> Result<Option<[u8; 32]>> {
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
        let _peers = lock(&self.peers);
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
            let _peers = lock(&self.peers);
            if let Some(result) = v.record(self)?.1.result {
                return Ok(Opening::Result(result));
            }
        }
        if !allowed(&v.ctx) {
            return Err(StateError::new(Invalid));
        }
        let private = {
            let _peers = lock(&self.peers);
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
                self.put(&name, &record)?;
                return Ok(Opening::Result(result));
            }
            self.put(&name, &record)?;
            zeroize::Zeroizing::new(private.ok_or_else(|| StateError::new(Invalid))?)
        };
        let item = v.open(&private, source, partial).map_err(StateError::new)?;
        if !allowed(&v.ctx) {
            return Err(StateError::new(Invalid));
        }
        let _peers = lock(&self.peers);
        if v.record(self)?.1.result.is_some() || v.current(self, now_ms())? != Some(*private) {
            return Err(StateError::new(Invalid));
        }
        Ok(Opening::Verified(item))
    }
}
