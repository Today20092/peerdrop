//! Which parts of a file are asked for (§7.4). Pure: nothing here does I/O.

use serde::{Deserialize, Serialize};

use super::{FrameLimits, Item, Message};
use crate::wire::{valid_digest, valid_id};

/// The bytes of a chunk group.
pub const GROUP: u64 = 16 * 1024;
/// The most ranges of one message, and of one item at a time.
pub const MAX_RANGES: usize = 1024;

/// `[start, end)` in chunk groups.
pub type GroupRange = (u64, u64);

/// How many chunk groups a file has. An empty one has one, of 0 bytes.
#[must_use]
pub fn groups(size: u64) -> u64 {
    size.div_ceil(GROUP).max(1)
}

/// The bytes of `range` in a file: where they start, and how many.
pub(crate) fn span((start, end): GroupRange, size: u64) -> (u64, u64) {
    let offset = start * GROUP;
    (offset, size.min(end.saturating_mul(GROUP)) - offset)
}

/// The range whose stream says this.
pub(crate) fn range_of(offset: u64, body_len: Option<u64>, size: u64) -> Option<GroupRange> {
    let range = (
        offset / GROUP,
        groups(offset.checked_add(body_len?)?).max(offset / GROUP + 1),
    );
    let fits = range.1 <= groups(size) && span(range, size) == (offset, body_len?);
    fits.then_some(range)
}

/// Whether one message may carry these ranges.
pub(crate) fn valid(ranges: &[GroupRange]) -> bool {
    (1..=MAX_RANGES).contains(&ranges.len())
        && ranges.iter().all(|(start, end)| start < end)
        && ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0)
}

/// Whether `item` can be fetched by these ranges, which are [`valid`].
pub(crate) fn fit(ranges: &[GroupRange], item: &Item) -> bool {
    let last = ranges.last().map_or(0, |range| range.1);
    item.seekable() && item.blake3.is_some() && item.size.is_some_and(|size| last <= groups(size))
}

/// The receiver asks for more of an item that it accepted with ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RangeRequest {
    pub transfer_id: String,
    pub item_id: String,
    pub ranges: Vec<GroupRange>,
}

impl RangeRequest {
    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id) && valid_id(&self.item_id) && valid(&self.ranges)
    }

    /// How many ranges up to group `last` fit every message about an item.
    pub(crate) fn room(transfer_id: &str, item_id: &str, last: u64, limits: FrameLimits) -> usize {
        let with = |ranges: Vec<GroupRange>| {
            let message = Message::RangeRequest(Self {
                transfer_id: transfer_id.to_owned(),
                item_id: item_id.to_owned(),
                ranges,
            });
            serde_json::to_vec(&message).map_or(usize::MAX, |json| json.len())
        };
        let empty = with(Vec::new());
        let each = with(vec![(last, last)]).saturating_sub(empty) + 1;
        (limits.control.saturating_sub(empty) / each).clamp(1, MAX_RANGES)
    }
}

/// Whether `blake3` is there and can be the root of a file's tree.
pub(crate) fn root(blake3: Option<&str>) -> Option<blake3::Hash> {
    let digest = blake3.filter(|digest| valid_digest(digest))?;
    blake3::Hash::from_hex(digest).ok()
}
