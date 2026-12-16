//! `cancel` (§6.7).

use serde::{Deserialize, Serialize};

use super::frame::code;
use super::pause::valid_selection;
use crate::wire::valid_id;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Cancel {
    pub transfer_id: String,
    #[serde(deserialize_with = "code")]
    pub reason: CancelReason,
    /// `None` is the whole transfer. Anything else needs `pause`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CancelReason {
    UserCancelled,
    Timeout,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    Internal,
}

impl Cancel {
    #[must_use]
    pub fn new(transfer_id: &str, reason: CancelReason) -> Self {
        Self {
            transfer_id: transfer_id.to_owned(),
            reason,
            item_ids: None,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id) && valid_selection(self.item_ids.as_deref())
    }
}
