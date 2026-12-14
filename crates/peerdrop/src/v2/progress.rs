//! `progress`: advice that this peer takes and passes over (§6.6).

use serde::{Deserialize, Serialize};

use super::frame::{code, optional_objects};
use crate::wire::{MAX_INTEGER, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub transfer_id: String,
    #[serde(
        default,
        deserialize_with = "optional_objects",
        skip_serializing_if = "Option::is_none"
    )]
    pub items: Option<Vec<ProgressItem>>,
    /// In place of `items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Waiting>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Waiting {
    /// A person is being asked.
    #[serde(rename = "waiting_consent")]
    Consent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressItem {
    pub id: String,
    #[serde(deserialize_with = "code")]
    pub phase: Phase,
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_verified: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    VerifyingExisting,
    Committing,
    Paused,
    /// Also what a phase this version does not know reads as.
    #[serde(other)]
    Transferring,
}

impl Progress {
    pub(crate) fn valid(&self) -> bool {
        let item = |i: &ProgressItem| {
            valid_id(&i.id)
                && i.bytes_done <= MAX_INTEGER
                && i.bytes_verified.is_none_or(|n| n <= MAX_INTEGER)
        };
        let items = self.items.as_ref();
        valid_id(&self.transfer_id)
            && (items.is_some() || self.phase.is_some())
            && items.is_none_or(|all| (1..=64).contains(&all.len()) && all.iter().all(item))
    }
}
