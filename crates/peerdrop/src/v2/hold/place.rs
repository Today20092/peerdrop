//! The sender's side of asking for room (§11.11): what it asked of which
//! holder, on disk before it is sent.
//!
//! The app makes a placement with [`State::place_hold`], and calls
//! [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) for it
//! whenever it meets that holder or wants to know more.

use serde::{Deserialize, Serialize};

use super::give::{DENIED, HoldMessage, RESERVE, RESERVED, STATUS, STOP};
use super::{Invalid, MAX_INT, Placement, Statement};
use crate::now_ms;
use crate::state::{Result, State, StateError, lock};

const SENT: &str = "hold-sent";
/// How long a placement is remembered after its deadline: 30 days.
const REMEMBERED_MS: u64 = 2_592_000_000;

/// What a sender knows of a placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HoldState {
    /// Asked, or not even that. The holder has not answered.
    Reserving,
    /// Room is kept. Both times are by the holder's clock: ask again before
    /// something depends on them.
    Reserved {
        reserve_until_ms: u64,
        expires_at_ms: u64,
    },
    /// No room now. The same request may work later.
    Full,
    /// The holder does not take this request.
    Denied,
    /// This peer wants it stopped, and the holder has not confirmed.
    Stopping,
    /// The holder confirmed that it has nothing of it.
    Gone,
    /// The deadline is over.
    Expired,
}

/// A sealed file that this sender wants a holder to keep for a recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HoldPlacement {
    pub hold_id: String,
    pub holder: String,
    pub recipient: String,
    pub sealed_bytes: u64,
    /// The deadline that this sender asked for.
    pub expires_at_ms: u64,
    pub state: HoldState,
    /// When the holder last said something about it.
    pub confirmed_ms: Option<u64>,
    upload_id: String,
    permission: Statement,
}

impl HoldPlacement {
    fn is_over(&self) -> bool {
        use HoldState::{Denied, Expired, Gone};
        matches!(self.state, Denied | Expired | Gone)
    }

    fn at(mut self, now_ms: u64) -> Self {
        if !self.is_over() && self.expires_at_ms <= now_ms {
            self.state = HoldState::Expired;
        }
        self
    }

    /// Always the same bytes, so that a holder knows a repeat.
    fn reserve(&self, me: &str) -> HoldMessage {
        HoldMessage {
            recipient: Some(self.recipient.clone()),
            upload_id: Some(self.upload_id.clone()),
            sealed_bytes: Some(self.sealed_bytes),
            expires_at_ms: Some(self.expires_at_ms),
            permission: Some(self.permission.clone()),
            ..HoldMessage::ask(RESERVE, &self.hold_id, me)
        }
    }

    /// Takes the holder's `reply` to `op`. False if it counts as none.
    fn hear(&mut self, op: &str, reply: &HoldMessage, now_ms: u64) -> bool {
        use HoldState::{Denied, Expired, Full, Gone, Reserved, Reserving, Stopping};
        let state = reply.state.as_deref().unwrap_or_default();
        let next = match (op, state) {
            (RESERVE | STATUS, RESERVED) => {
                let times = reply.reserve_until_ms.zip(reply.expires_at_ms);
                let Some((reserve_until_ms, expires_at_ms)) =
                    times.filter(|(_, ends)| *ends <= self.expires_at_ms)
                else {
                    return false;
                };
                match self.state {
                    // It came late: a stop or another answer overtook it.
                    Stopping | Gone | Denied => Stopping,
                    Expired => Expired,
                    _ => Reserved {
                        reserve_until_ms,
                        expires_at_ms,
                    },
                }
            }
            (RESERVE, "full" | DENIED) => match self.state {
                Reserving | Full if state == DENIED => Denied,
                Reserving | Full => Full,
                now => now,
            },
            (STATUS, "unknown") => match self.state {
                Reserved { .. } => Gone,
                now => now,
            },
            (STOP, "stopped" | "unknown") => Gone,
            _ => return false,
        };
        self.state = next;
        self.confirmed_ms = Some(now_ms);
        true
    }
}

/// For the sender.
impl State {
    /// Writes down that this peer, `me`, wants `holder` to keep a sealed file of
    /// `sealed_bytes` for `recipient` until `expires_at_ms`. Then
    /// [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) asks for
    /// it. `None`: no permission of the recipient fits, so nobody is asked.
    pub fn place_hold(
        &self,
        me: &str,
        holder: &str,
        recipient: &str,
        sealed_bytes: u64,
        expires_at_ms: u64,
    ) -> Result<Option<HoldPlacement>> {
        let now = now_ms();
        if !(1..=MAX_INT).contains(&sealed_bytes) || !(now + 1..=MAX_INT).contains(&expires_at_ms) {
            return Err(StateError::new(Invalid));
        }
        let _peers = lock(&self.peers);
        let placement = Placement {
            sender: me,
            holder,
            sealed_bytes,
            now_ms: now,
        };
        let all = self.hold_permissions(recipient)?.into_iter();
        let fits = all.filter(|(_, permission)| permission.allows(&placement));
        let Some((permission, _)) = fits.max_by_key(|(_, p)| p.expires_at_ms) else {
            return Ok(None);
        };
        let new = HoldPlacement {
            hold_id: crate::token::new_id(),
            holder: holder.into(),
            recipient: recipient.into(),
            sealed_bytes,
            expires_at_ms,
            state: HoldState::Reserving,
            confirmed_ms: None,
            upload_id: crate::token::new_id(),
            permission,
        };
        let mut sent = self.holds_sent(now)?;
        sent.push(new.clone());
        self.put(SENT, &sent)?;
        Ok(Some(new))
    }

    fn holds_sent(&self, now_ms: u64) -> Result<Vec<HoldPlacement>> {
        let mut sent: Vec<HoldPlacement> = self.get(SENT)?.unwrap_or_default();
        sent.retain(|old| now_ms < old.expires_at_ms.saturating_add(REMEMBERED_MS));
        Ok(sent)
    }

    /// Every placement of this sender, until 30 days after its deadline.
    pub fn hold_placements(&self) -> Result<Vec<HoldPlacement>> {
        let now = now_ms();
        let all = self.holds_sent(now)?.into_iter();
        Ok(all.map(|placement| placement.at(now)).collect())
    }

    /// Wants this placement stopped, on disk when it returns. Then
    /// [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) tells the
    /// holder. False if it is over already, or not here.
    pub fn stop_hold(&self, hold_id: &str) -> Result<bool> {
        let _peers = lock(&self.peers);
        let stop = |placement: &mut HoldPlacement| {
            let on = !placement.is_over();
            if on {
                placement.state = HoldState::Stopping;
            }
            on
        };
        Ok(self.change_sent(hold_id, now_ms(), stop)?.unwrap_or(false))
    }

    /// Changes one placement if `change` does, on disk before it returns. Hold
    /// `peers`.
    fn change_sent<T>(
        &self,
        hold_id: &str,
        now_ms: u64,
        change: impl FnOnce(&mut HoldPlacement) -> T,
    ) -> Result<Option<T>> {
        let mut sent = self.holds_sent(now_ms)?;
        let Some(at) = sent.iter().position(|p| p.hold_id == hold_id) else {
            return Ok(None);
        };
        let old = sent[at].clone();
        let mut placement = old.clone().at(now_ms);
        let changed = change(&mut placement);
        if placement != old {
            sent[at] = placement;
            self.put(SENT, &sent)?;
        }
        Ok(Some(changed))
    }

    /// What `me` has to say to the holder of this placement, and who that is.
    /// `None`: there is no such placement.
    pub(crate) fn hold_due(
        &self,
        me: &str,
        hold_id: &str,
        now_ms: u64,
    ) -> Result<Option<(String, Option<HoldMessage>)>> {
        let _peers = lock(&self.peers);
        let sent = self.holds_sent(now_ms)?;
        let Some(placement) = sent.iter().find(|p| p.hold_id == hold_id) else {
            return Ok(None);
        };
        let proposed = Placement {
            sender: me,
            holder: &placement.holder,
            sealed_bytes: placement.sealed_bytes,
            now_ms,
        };
        let usable = self.hold_permissions(&placement.recipient)?;
        let usable = usable
            .iter()
            .any(|(s, p)| *s == placement.permission && p.allows(&proposed));
        self.change_sent(hold_id, now_ms, |placement| {
            if !placement.is_over() && !usable {
                placement.state = HoldState::Stopping;
            }
            let due = match placement.state {
                HoldState::Reserving | HoldState::Full => Some(placement.reserve(me)),
                HoldState::Reserved { .. } => Some(HoldMessage::ask(STATUS, hold_id, me)),
                HoldState::Stopping => Some(HoldMessage::ask(STOP, hold_id, me)),
                HoldState::Denied | HoldState::Gone | HoldState::Expired => None,
            };
            (placement.holder.clone(), due)
        })
    }

    /// Takes the holder's reply. `None`: it counts as no reply.
    pub(crate) fn hold_heard(
        &self,
        asked: &HoldMessage,
        reply: &HoldMessage,
        now_ms: u64,
    ) -> Result<Option<HoldPlacement>> {
        let _peers = lock(&self.peers);
        let same = |m: &HoldMessage| (m.op.clone(), m.hold_id.clone(), m.sender.clone());
        let Some(hold_id) = asked
            .hold_id
            .as_ref()
            .filter(|_| same(asked) == same(reply))
        else {
            return Ok(None);
        };
        let heard = self.change_sent(hold_id, now_ms, |placement| {
            let heard = placement.hear(&asked.op, reply, now_ms);
            heard.then(|| placement.clone())
        });
        Ok(heard?.flatten())
    }

    pub(crate) fn hold_placement(&self, hold_id: &str) -> Result<Option<HoldPlacement>> {
        let mut all = self.hold_placements()?.into_iter();
        Ok(all.find(|placement| placement.hold_id == hold_id))
    }
}
