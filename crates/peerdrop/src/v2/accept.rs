//! The receiver's answer to an offer (§6.4).

use std::collections::{HashMap, HashSet};

use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize};

use super::Offer;
use super::frame::{Never, code_text, objects};
use super::ranges::{self, GroupRange};
use crate::wire::{DeclineReason, MAX_INTEGER, WireError, valid_digest, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub transfer_id: String,
    #[serde(deserialize_with = "objects")]
    pub items: Vec<AcceptItem>,
    /// These three need `paged_manifest`.
    #[serde(default, skip_serializing)]
    snapshot_blake3: Option<Never>,
    #[serde(default, skip_serializing)]
    page_index: Option<Never>,
    #[serde(default, skip_serializing)]
    total_pages: Option<Never>,
}

/// One item the receiver wants, and where its bytes start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_blake3: Option<String>,
    /// Asks for these parts and no others. Needs `bao_ranges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Vec<GroupRange>>,
}

impl Accept {
    /// Asks for these items, whole.
    pub fn new<'a>(transfer_id: &str, ids: impl IntoIterator<Item = &'a str>) -> Self {
        let item = |id: &str| AcceptItem {
            id: id.to_owned(),
            ..AcceptItem::default()
        };
        Self {
            transfer_id: transfer_id.to_owned(),
            items: ids.into_iter().map(item).collect(),
            snapshot_blake3: None,
            page_index: None,
            total_pages: None,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        let item = |i: &AcceptItem| {
            let digest = i.prefix_blake3.as_deref();
            let offset = i.offset.unwrap_or(0);
            valid_id(&i.id)
                && offset <= MAX_INTEGER
                && (offset == 0 || digest.is_some())
                && digest.is_none_or(valid_digest)
                && i.ranges.as_ref().is_none_or(|ranges| {
                    i.offset.is_none() && digest.is_none() && ranges::valid(ranges)
                })
        };
        valid_id(&self.transfer_id) && !self.items.is_empty() && self.items.iter().all(item)
    }

    /// Whether it asks only for what `offer` has, once each.
    pub fn check(&self, offer: &Offer) -> Result<(), WireError> {
        let offered: HashMap<_, _> = offer.items.iter().map(|i| (&i.id, i)).collect();
        let mut seen = HashSet::new();
        let fits = |want: &AcceptItem| {
            let offset = want.offset.unwrap_or(0);
            offered.get(&want.id).is_some_and(|item| {
                let inside = item.seekable() && item.size.is_some_and(|size| offset <= size);
                let ranges = want.ranges.as_ref();
                (offset == 0 || inside) && ranges.is_none_or(|ranges| ranges::fit(ranges, item))
            })
        };
        let good = self.transfer_id == offer.transfer_id
            && self.items.iter().all(|i| seen.insert(&i.id) && fits(i));
        good.then_some(()).ok_or(WireError::Malformed)
    }
}

/// Refuses an offer, or without `transfer_id` a `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    #[serde(deserialize_with = "reason")]
    pub reason: DeclineReason,
}

impl Decline {
    pub(crate) fn valid(&self) -> bool {
        self.transfer_id.as_deref().is_none_or(valid_id)
    }
}

/// v1 does not know two of these codes, so its own reading skips them.
fn reason<'de, D: Deserializer<'de>>(from: D) -> Result<DeclineReason, D::Error> {
    let code = code_text(from)?;
    match code.as_str() {
        "manifest_invalid" => Ok(DeclineReason::ManifestInvalid),
        "route_policy" => Ok(DeclineReason::RoutePolicy),
        code => DeclineReason::deserialize(code.into_deserializer()),
    }
}
