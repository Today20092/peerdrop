//! §11.11 holding on a chosen device, `x-peerdrop-hold`: permissions, results
//! and sender proofs, and how a recipient gives a
//! sender its permission and takes it back, and how a sender asks a holder for
//! room and hands over an encrypted file, which the recipient picks up there.
//!
//! **An experiment.** The signing and the sealing have had no outside review. This module is
//! behind the feature `unstable-hold` and may change in any release.
//!
//! A peer takes part only where its app lists
//! [`X_PEERDROP_HOLD`](super::capability::X_PEERDROP_HOLD) in
//! [`Host::experiments`](crate::Host::experiments) and
//! [`Session::open_with`](super::Session::open_with). As the recipient it calls
//! [`State::choose_holders`](crate::state::State::choose_holders) and
//! [`Persistent::settle_holding`](super::Persistent::settle_holding). As the
//! sender it finds what it was given in
//! [`State::hold_permissions`](crate::state::State::hold_permissions).
//!
//! For an immutable file, use [`State::place_hold_file`](crate::state::State::place_hold_file)
//! and [`Persistent::upload_hold`](super::Persistent::upload_hold) with the same snapshot.
//! On resume the sender rereads and seals the prefix to check it. Only [`HoldState::Held`]
//! and [`HoldState::Standby`] confirm custody. H checks [`seal::Evidence::check`].
//!
//! Several holders can keep the same file, each by a placement of its own: call
//! [`State::place_hold_file`](crate::state::State::place_hold_file) once for each holder that the
//! person chose, with the same delivery and item ids. This library adds no copy by itself.
//! [`State::hold_copies`](crate::state::State::hold_copies) has the state of each, and
//! [`State::stop_hold_copies`](crate::state::State::stop_hold_copies) stops them all. R asks its
//! person once and saves one file. Every holder learns which two devices exchange a file, so each
//! copy tells one more.
//!
//! S can try R itself meanwhile, with the copy on standby. Then
//! [`Persistent::commit_hold`](super::Persistent::commit_hold) renews that and ends it.
//!
//! When H meets R, it brings each file of [`State::held_for`](crate::state::State::held_for)
//! with [`Persistent::deliver_hold`](super::Persistent::deliver_hold). R answers
//! [`Host::held`](crate::Host::held) and gives its key with
//! [`Host::hold_key`](crate::Host::hold_key). S hears the signed result from H, or from R with
//! [`Persistent::hold_result`](super::Persistent::hold_result). An app that moves the sealed
//! bytes itself uses [`State::open_hold_file`](crate::state::State::open_hold_file) with a
//! private partial.
//!
//! Report a detected backup restore with [`State::invalidate_restored_holds`](crate::state::State::invalidate_restored_holds)
//! before any further use.
//!
//! A holder opens its room with
//! [`State::open_hold_room`](crate::state::State::open_hold_room) and answers
//! [`Host::hold`](crate::Host::hold). A sender asks for it with
//! [`State::place_hold`](crate::state::State::place_hold) and
//! [`Persistent::settle_hold`](super::Persistent::settle_hold).
//!
//! An app that carries its own messages through a holder can use it now: ask
//! [`Permission::allows`] before a file goes to a holder, and end a send only
//! on a `Saved` or `Declined` that [`Outcome::read`] gave. `Withdrawn` ends
//! only that placement.

use std::fmt;

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::frame::{Fields, object};

mod give;
mod open;
#[cfg(not(target_family = "wasm"))]
mod pickup;
mod place;
pub use open::{Opening, Presented};
mod room;
pub mod seal;
#[cfg(test)]
mod seal_tests;
pub(crate) use give::is_for_a_holder;
pub use give::{HoldMessage, HolderChoice, MAX_HOLDERS, Taken};
#[cfg(not(target_family = "wasm"))]
pub use pickup::HeldOffer;
#[cfg(not(target_family = "wasm"))]
pub(crate) use pickup::{Pickups, is_present};
pub use place::{HoldPlacement, HoldState, Snapshot};
pub use room::{HoldAnswer, HoldRequest, HoldRoom, HoldUsage, RESERVE_MS, StrangerLimits};
pub(crate) use room::{Step, Strangers, Uploads};

/// What a recipient signs before the bytes of a permission.
pub const PERMISSION_PREFIX: &[u8] = b"peerdrop x-peerdrop-hold permission v1\0";
/// What a recipient signs before the bytes of a result.
pub const RESULT_PREFIX: &[u8] = b"peerdrop x-peerdrop-hold result v1\0";
/// The most bytes of a decoded body.
pub const MAX_BODY: usize = 512;
/// The most milliseconds between `signed_ms` and `expires_at_ms`: 90 days.
pub const MAX_LIFE_MS: u64 = 7_776_000_000;
/// How far after this peer's clock `signed_ms` may be, in milliseconds.
pub const MAX_AHEAD_MS: u64 = 600_000;

const MAX_INT: u64 = (1 << 53) - 1;
const ANY: &str = "any";

/// A statement that this peer does not take, or would not sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not valid by §11.11")
    }
}

impl std::error::Error for Invalid {}

/// A signed statement as it travels. Pass both fields on as they came: the
/// signature is over the exact bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Statement {
    pub body: String,
    pub sig: String,
}

/// By hand, because the derived one also reads a list of the two values.
impl<'de> Deserialize<'de> for Statement {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Both {
            body: String,
            sig: String,
        }
        let Both { body, sig } = object(from)?;
        Ok(Self { body, sig })
    }
}

impl Statement {
    fn sign(secret: &SecretKey, prefix: &[u8], body: &impl Serialize) -> Result<Self, Invalid> {
        let raw = serde_json::to_vec(body).map_err(|_| Invalid)?;
        let sig = secret.sign(&[prefix, &raw].concat());
        Ok(Self {
            body: BASE64URL_NOPAD.encode(&raw),
            sig: HEXLOWER.encode(&sig.to_bytes()),
        })
    }

    /// The fields of the body, if `signer` signed them under `prefix`.
    fn open(&self, signer: &str, prefix: &[u8]) -> Result<Body, Invalid> {
        // `decode` refuses padding, another alphabet, and bits after the bytes.
        let raw = BASE64URL_NOPAD.decode(self.body.as_bytes());
        let raw = raw.map_err(|_| Invalid)?;
        if raw.len() > MAX_BODY {
            return Err(Invalid);
        }
        let key = PublicKey::from_bytes(&hex(signer)?).map_err(|_| Invalid)?;
        let sig = Signature::from_bytes(&hex(&self.sig)?);
        // The strict check of §11.11: iroh refuses an `S` that is not reduced
        // and points of small order, and does not multiply by the cofactor.
        key.verify(&[prefix, &raw].concat(), &sig)
            .map_err(|_| Invalid)?;
        let Fields(fields) = serde_json::from_slice(&raw).map_err(|_| Invalid)?;
        let flat = |value: &Value| match value {
            Value::Null | Value::String(_) => true,
            Value::Number(number) => number.as_u64().is_some_and(|n| n <= MAX_INT),
            _ => false,
        };
        fields.values().all(flat).then_some(()).ok_or(Invalid)?;
        Ok(Body(fields))
    }
}

struct Body(serde_json::Map<String, Value>);

impl Body {
    fn text(&self, name: &str) -> Result<&str, Invalid> {
        self.0.get(name).and_then(Value::as_str).ok_or(Invalid)
    }

    fn number(&self, name: &str) -> Result<u64, Invalid> {
        self.0.get(name).and_then(Value::as_u64).ok_or(Invalid)
    }

    fn id(&self, name: &str) -> Result<&str, Invalid> {
        let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let text = self.text(name)?;
        let fits = (1..=64).contains(&text.len()) && text.bytes().all(part);
        fits.then_some(text).ok_or(Invalid)
    }

    /// A peer id or a digest.
    fn hex(&self, name: &str) -> Result<&str, Invalid> {
        let text = self.text(name)?;
        hex::<32>(text).map(|_| text)
    }
}

fn hex<const N: usize>(text: &str) -> Result<[u8; N], Invalid> {
    let bytes = HEXLOWER.decode(text.as_bytes()).map_err(|_| Invalid)?;
    bytes.try_into().map_err(|_| Invalid)
}

/// Who may hold under a [`Permission`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// The holder with this peer id.
    Named(String),
    /// Any holder that the sender picks, also one that the recipient never
    /// heard of. Such a holder learns the recipient's address and when it is
    /// online, so ask the person for this apart from a named holder.
    Any,
}

impl Holder {
    fn as_str(&self) -> &str {
        match self {
            Self::Named(id) => id,
            Self::Any => ANY,
        }
    }
}

impl Serialize for Holder {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(self.as_str())
    }
}

/// What a recipient allows one sender: to reach it through a holder. Whether
/// the recipient took it back is in the recipient's own records, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Permission {
    /// At least 128 random bits as an id (§3.2). It gives no access.
    pub permission_id: String,
    /// Who signs. Peer ids are 64 lowercase hex characters.
    pub recipient: String,
    pub sender: String,
    pub holder: Holder,
    /// The largest sealed file of one placement.
    pub max_sealed_bytes: u64,
    pub signed_ms: u64,
    pub expires_at_ms: u64,
    /// The public X25519 key for this permission alone. Missing in older permissions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seal_key: Option<String>,
}

/// One file that a sender wants to place, for [`Permission::allows`].
#[derive(Debug, Clone, Copy)]
pub struct Placement<'a> {
    /// The sender, as the connection proved it.
    pub sender: &'a str,
    /// The peer id of the holder that would take it.
    pub holder: &'a str,
    pub sealed_bytes: u64,
    /// This peer's clock, in Unix milliseconds. Refuse if it is not known.
    pub now_ms: u64,
}

impl Permission {
    /// Signs it with the recipient's key. Refuses one that a reader would not
    /// take, such as one for longer than 90 days.
    pub fn sign(&self, recipient: &SecretKey) -> Result<Statement, Invalid> {
        let signed = Statement::sign(recipient, PERMISSION_PREFIX, self)?;
        let signer = recipient.public().to_string();
        // Equal, because `Named("any")` would read as `Any`.
        let same = Self::read(&signed, &signer)? == *self;
        same.then_some(signed).ok_or(Invalid)
    }

    /// The permission in `statement`, if `recipient` signed it. This says
    /// nothing about who uses it, or when: ask [`allows`](Self::allows) too.
    pub fn read(statement: &Statement, recipient: &str) -> Result<Self, Invalid> {
        let body = statement.open(recipient, PERMISSION_PREFIX)?;
        let holder = match body.text("holder")? {
            ANY => Holder::Any,
            _ => Holder::Named(body.hex("holder")?.into()),
        };
        let read = Self {
            permission_id: body.id("permission_id")?.into(),
            recipient: body.hex("recipient")?.into(),
            sender: body.hex("sender")?.into(),
            holder,
            max_sealed_bytes: body.number("max_sealed_bytes")?,
            signed_ms: body.number("signed_ms")?,
            expires_at_ms: body.number("expires_at_ms")?,
            // An explicit null in the signed body is invalid, unlike an omitted key.
            seal_key: body
                .0
                .contains_key("seal_key")
                .then(|| body.hex("seal_key").map(str::to_owned))
                .transpose()?,
        };
        let peers = read.recipient == recipient
            && read.recipient != read.sender
            && read.holder.as_str() != read.recipient
            && read.holder.as_str() != read.sender;
        let life = read.expires_at_ms.checked_sub(read.signed_ms);
        let lasts = life.is_some_and(|life| (1..=MAX_LIFE_MS).contains(&life));
        let fits = peers && lasts && read.max_sealed_bytes > 0;
        fits.then_some(read).ok_or(Invalid)
    }

    /// Whether it covers `placement` at this moment. A holder asks this with
    /// the recipient offline, and a sender before it connects.
    #[must_use]
    pub fn allows(&self, placement: &Placement<'_>) -> bool {
        let holder = match &self.holder {
            Holder::Named(id) => id == placement.holder,
            Holder::Any => placement.holder != self.sender && placement.holder != self.recipient,
        };
        holder
            && self.sender == placement.sender
            && placement.sealed_bytes <= self.max_sealed_bytes
            && self.signed_ms <= placement.now_ms.saturating_add(MAX_AHEAD_MS)
            && placement.now_ms < self.expires_at_ms
    }
}

/// How a held file ended for its recipient. Only the recipient can say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Outcome {
    /// Verified and durably saved.
    Saved,
    /// The recipient's person, or a rule they set, does not want this file.
    Declined,
    /// The recipient takes no copies under this permission any more. It says
    /// nothing about the file, so the send stays open.
    Withdrawn,
}

/// The one held file that a result is about.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Held<'a> {
    pub hold_id: &'a str,
    pub recipient: &'a str,
    pub sender: &'a str,
    /// The BLAKE3 digest of the sealed bytes, 64 lowercase hex characters.
    pub sealed_blake3: &'a str,
}

#[derive(Serialize)]
struct Said<'a> {
    #[serde(flatten)]
    held: &'a Held<'a>,
    outcome: Outcome,
    signed_ms: u64,
}

impl Outcome {
    /// Signs it with the recipient's key. Sign only for a file whose sender is
    /// proved, and store the result before it is sent: a recipient never gives
    /// two for one (`sender`, `hold_id`).
    pub fn sign(
        self,
        recipient: &SecretKey,
        held: &Held<'_>,
        now_ms: u64,
    ) -> Result<Statement, Invalid> {
        let said = Said {
            held,
            outcome: self,
            signed_ms: now_ms,
        };
        let signed = Statement::sign(recipient, RESULT_PREFIX, &said)?;
        let signer = recipient.public().to_string();
        (signer == held.recipient).then_some(()).ok_or(Invalid)?;
        Self::read(&signed, held).map(|_| signed)
    }

    /// What the recipient of `held` said about exactly this file, whoever
    /// brought the statement. An error is no result: the send stays open.
    pub fn read(statement: &Statement, held: &Held<'_>) -> Result<Self, Invalid> {
        let body = statement.open(held.recipient, RESULT_PREFIX)?;
        let same = body.id("hold_id")? == held.hold_id
            && body.hex("recipient")? == held.recipient
            && body.hex("sender")? == held.sender
            && body.hex("sealed_blake3")? == held.sealed_blake3;
        body.number("signed_ms")?;
        let outcome = match body.text("outcome")? {
            "saved" => Self::Saved,
            "declined" => Self::Declined,
            "withdrawn" => Self::Withdrawn,
            _ => return Err(Invalid),
        };
        same.then_some(outcome).ok_or(Invalid)
    }
}
