//! What each peer can take (§4.5).

use serde::{Deserialize, Serialize};

use crate::wire::MAX_INTEGER;

/// The chunk group of every Bao tree is 16 KiB, for good: no limit, and not
/// negotiated.
pub const BAO_CHUNK_LOG: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_control_bytes: u64,
    pub max_list_bytes: u64,
    pub max_items_per_page: u64,
    pub max_total_items: u64,
    pub max_concurrent_streams: u64,
    /// Needed only with `multi_transfer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_transfers: Option<u64>,
    pub max_path_bytes: u64,
    /// `None` names no cap. Never this peer's free space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_transfer_bytes: Option<u64>,
}

impl Limits {
    /// This peer's own.
    pub const OURS: Self = Self {
        max_control_bytes: 65_536,
        max_list_bytes: 2_097_152,
        max_items_per_page: 10_000,
        max_total_items: 250_000,
        max_concurrent_streams: 4,
        max_concurrent_transfers: Some(4),
        max_path_bytes: 1024,
        max_file_bytes: None,
        max_transfer_bytes: None,
    };

    /// Whether every value is between its floor and its ceiling.
    #[must_use]
    pub fn valid(&self) -> bool {
        let cap = |value: Option<u64>, ceiling| value.is_none_or(|v| (1..=ceiling).contains(&v));
        (4096..=65_536).contains(&self.max_control_bytes)
            && (65_536..=2_097_152).contains(&self.max_list_bytes)
            && (1..=10_000).contains(&self.max_items_per_page)
            && (1..=250_000).contains(&self.max_total_items)
            && (1..=64).contains(&self.max_concurrent_streams)
            && cap(self.max_concurrent_transfers, 16)
            && (255..=1024).contains(&self.max_path_bytes)
            && cap(self.max_file_bytes, MAX_INTEGER)
            && cap(self.max_transfer_bytes, MAX_INTEGER)
    }

    /// The smaller of each pair, which binds both peers.
    #[must_use]
    pub fn effective(&self, other: &Self) -> Self {
        let least = |of: fn(&Self) -> u64| of(self).min(of(other));
        let cap = |of: fn(&Self) -> Option<u64>| of(self).into_iter().chain(of(other)).min();
        Self {
            max_control_bytes: least(|l| l.max_control_bytes),
            max_list_bytes: least(|l| l.max_list_bytes),
            max_items_per_page: least(|l| l.max_items_per_page),
            max_total_items: least(|l| l.max_total_items),
            max_concurrent_streams: least(|l| l.max_concurrent_streams),
            max_concurrent_transfers: cap(|l| l.max_concurrent_transfers),
            max_path_bytes: least(|l| l.max_path_bytes),
            max_file_bytes: cap(|l| l.max_file_bytes),
            max_transfer_bytes: cap(|l| l.max_transfer_bytes),
        }
    }
}
