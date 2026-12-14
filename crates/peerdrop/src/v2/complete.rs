//! How each item ended, as the receiver says it, and what the sender may
//! claim (§6.8).

use std::collections::HashSet;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::frame::{Never, code, code_text, objects};
use super::{Item, Offer};
use crate::control::Halt;
use crate::send::SendEnd;
use crate::wire::{FailReason, ItemResult, Status, WireError, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Complete {
    pub transfer_id: String,
    #[serde(deserialize_with = "results")]
    pub items: Vec<ItemResult>,
    /// These three need `paged_manifest`.
    #[serde(default, skip_serializing)]
    snapshot_blake3: Option<Never>,
    #[serde(default, skip_serializing)]
    page_index: Option<Never>,
    #[serde(default, skip_serializing)]
    total_pages: Option<Never>,
}

impl Complete {
    #[must_use]
    pub fn new(transfer_id: &str, items: Vec<ItemResult>) -> Self {
        Self {
            transfer_id: transfer_id.to_owned(),
            items,
            snapshot_blake3: None,
            page_index: None,
            total_pages: None,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id)
            && !self.items.is_empty()
            && self.items.iter().all(|i| valid_id(&i.id))
    }

    /// Whether it names every item of `offer`, once each.
    pub fn check(&self, offer: &Offer) -> Result<(), WireError> {
        let mut missing: HashSet<_> = offer.items.iter().map(|i| &i.id).collect();
        let good = self.transfer_id == offer.transfer_id
            && self.items.iter().all(|i| missing.remove(&i.id))
            && missing.is_empty();
        good.then_some(()).ok_or(WireError::Malformed)
    }
}

#[derive(Deserialize)]
struct RawResult {
    id: String,
    #[serde(deserialize_with = "code_text")]
    status: String,
    #[serde(default)]
    reason: Option<Reason>,
}

#[derive(Deserialize)]
struct Reason(#[serde(deserialize_with = "code")] FailReason);

fn results<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<ItemResult>, D::Error> {
    let read = |raw: RawResult| {
        let status = match raw.status.as_str() {
            "saved" => Status::Saved,
            "received" => Status::Received,
            "skipped" => Status::Skipped,
            "cancelled" => Status::Cancelled,
            "paused" => Status::Paused,
            // A sender's own conclusion, and a word of `delivery_status`.
            "unconfirmed" | "unknown" => return Err(D::Error::custom("not a result")),
            "failed" if raw.reason.is_none() => return Err(D::Error::missing_field("reason")),
            _ => Status::Failed,
        };
        let failed = status == Status::Failed;
        Ok(ItemResult {
            id: raw.id,
            status,
            reason: raw.reason.map(|reason| reason.0).filter(|_| failed),
        })
    };
    objects(from)?.into_iter().map(read).collect()
}

/// What the file sender knows about one item.
pub(crate) struct Known<'a> {
    pub(crate) item: &'a Item,
    /// `None` when it was not accepted, else whether it was sent whole.
    pub(crate) whole: Option<bool>,
    pub(crate) result: Option<&'a ItemResult>,
    /// How either side stopped it.
    pub(crate) halt: Option<Halt>,
    /// An earlier attempt may have delivered it.
    pub(crate) retry: bool,
}

impl Known<'_> {
    pub(crate) fn claim(&self) -> SendEnd {
        let cut = self.whole == Some(false);
        let end = match (self.result, self.whole) {
            (Some(result), _) => match result.status {
                Status::Saved => SendEnd::Saved,
                Status::Received => SendEnd::Received,
                Status::Skipped => SendEnd::Skipped,
                Status::Cancelled => SendEnd::Cancelled,
                Status::Paused => SendEnd::Paused,
                // A stream of unknown length that this side cut short has a
                // wrong digest, and nothing else is wrong (§7.3).
                Status::Failed
                    if cut
                        && self.item.size.is_none()
                        && result.reason == Some(FailReason::HashMismatch) =>
                {
                    SendEnd::Failed(FailReason::NotReceived)
                }
                Status::Failed => SendEnd::Failed(result.reason.unwrap_or(FailReason::NotSaved)),
            },
            (None, Some(true)) => SendEnd::Unconfirmed,
            (None, Some(false)) => SendEnd::NotDelivered,
            // Left out of `accept`, and no word on why.
            (None, None) if self.retry => SendEnd::Unconfirmed,
            (None, None) => SendEnd::Skipped,
        };
        let undelivered = matches!(
            end,
            SendEnd::NotDelivered | SendEnd::Failed(FailReason::NotReceived)
        );
        // The reset of a stream can overtake the word that stopped it, and a
        // peer without `pause` gets no such word.
        match self.halt.filter(|_| undelivered) {
            Some(Halt::Cancel) => SendEnd::Cancelled,
            Some(Halt::Pause(_)) => SendEnd::Paused,
            None => end,
        }
    }
}
