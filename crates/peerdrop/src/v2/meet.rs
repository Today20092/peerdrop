//! The exchange that two peers run over control stream 0 after their `hello`s,
//! to prove to each other that both know the code (§11.2).
//!
//! Experimental, like the cryptography under it.

use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};

use super::pake::{Exchange, Ids, Password, Role, Unconfirmed};
use super::session::Control;
use super::{Message, Negotiated};
use crate::control::Error;
use crate::state::State;
use crate::wire::valid_digest;

/// One side's public share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PakeShare {
    /// Which of the acceptor's codes this is about. Only the initiator says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u16>,
    pub share: String,
}

impl PakeShare {
    pub(crate) fn valid(&self) -> bool {
        self.slot.is_none_or(|slot| (1..=999).contains(&slot)) && valid_digest(&self.share)
    }
}

/// One side's proof that it knows the code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PakeConfirm {
    pub mac: String,
}

impl PakeConfirm {
    pub(crate) fn valid(&self) -> bool {
        valid_digest(&self.mac)
    }
}

fn share(slot: Option<u16>, exchange: &Exchange) -> Message {
    let share = blake3::Hash::from_bytes(exchange.share()).to_string();
    Message::PakeShare(PakeShare { slot, share })
}

fn confirm(proof: [u8; 32]) -> Message {
    let mac = blake3::Hash::from_bytes(proof).to_string();
    Message::PakeConfirm(PakeConfirm { mac })
}

fn bytes(hex: &str) -> Result<[u8; 32], Error> {
    let read = blake3::Hash::from_hex(hex).map_err(|_| Error::Unexpected)?;
    Ok(*read.as_bytes())
}

/// The other side's next message. The acceptor may decline in place of it.
#[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
async fn hear(control: &mut Control) -> Result<Message, Error> {
    match control.reply().await? {
        Message::Decline(d) if d.transfer_id.is_none() => Err(Error::Declined(d.reason)),
        message => Ok(message),
    }
}

/// The initiator's side. Returns the number that the people may compare.
#[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
pub(super) async fn join(
    conn: &Connection,
    me: &str,
    control: &mut Control,
    state: &State,
    slot: u16,
    password: Password,
) -> Result<String, Error> {
    if !state.may_try(&password)? {
        let spent = "this code was tried too often, or used already; ask for a new one";
        return Err(Error::Invalid(spent.into()));
    }
    let exchange = Exchange::start(Role::Initiator, password.clone());
    control.say(&share(Some(slot), &exchange)).await?;
    let Message::PakeShare(PakeShare { slot: None, share }) = hear(control).await? else {
        return Err(Error::Unexpected);
    };
    let acceptor = conn.remote_id().to_string();
    let ids = Ids {
        initiator: me,
        acceptor: &acceptor,
    };
    let finished = exchange.finish(&bytes(&share)?, ids);
    let finished = finished.ok_or(Error::Unexpected)?;
    control.say(&confirm(finished.proof())).await?;
    let Message::PakeConfirm(PakeConfirm { mac }) = hear(control).await? else {
        return Err(Error::Unexpected);
    };
    let number = finished.confirm(&bytes(&mac)?).ok_or(Error::Unexpected)?;
    state.tried_enough(&password)?;
    Ok(number)
}

/// The acceptor's side, from the initiator's share on: what the code is for, and
/// the number. `None` if the code is wrong, or may not be tried: the other peer
/// does not hear which.
pub(super) async fn answer(
    negotiated: &Negotiated,
    me: &str,
    control: &mut Control,
    state: &State,
    theirs: &PakeShare,
) -> Result<Option<(String, String)>, Error> {
    let slot = theirs.slot.ok_or(Error::Unexpected)?;
    let Some(admitted) = state.admit(slot)? else {
        return Ok(None);
    };
    if !negotiated.has(&admitted.extension) {
        return Ok(None);
    }
    let exchange = Exchange::start(Role::Acceptor, admitted.password.clone());
    let own = share(None, &exchange);
    let initiator = negotiated.peer().to_string();
    let ids = Ids {
        initiator: &initiator,
        acceptor: me,
    };
    let finished: Unconfirmed = exchange
        .finish(&bytes(&theirs.share)?, ids)
        .ok_or(Error::Unexpected)?;
    control.say(&own).await?;
    let Message::PakeConfirm(PakeConfirm { mac }) = control.reply().await? else {
        return Err(Error::Unexpected);
    };
    let proof = finished.proof();
    let Some(number) = finished.confirm(&bytes(&mac)?) else {
        return Ok(None);
    };
    // Before this side proves anything, and only for one peer.
    if !state.redeem(&admitted)? {
        return Ok(None);
    }
    control.say(&confirm(proof)).await?;
    Ok(Some((admitted.extension, number)))
}
