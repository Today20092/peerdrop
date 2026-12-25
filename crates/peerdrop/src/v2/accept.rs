//! The receiver's answer to an offer (§6.4).

use std::collections::{HashMap, HashSet};

use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer, Serialize};

use super::frame::{code_text, objects};
use super::paging::Paging;
use super::ranges::{self, GroupRange};
use super::{Item, Offer};
use crate::wire::{DeclineReason, MAX_INTEGER, WireError, valid_digest, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub transfer_id: String,
    #[serde(deserialize_with = "objects")]
    pub items: Vec<AcceptItem>,
    /// Of an answer in pages, which needs `paged_manifest` (§6.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_pages: Option<u64>,
}

/// One item the receiver wants, and where its bytes start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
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

impl AcceptItem {
    /// Asks for the whole item.
    #[must_use]
    pub fn whole(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            ..Self::default()
        }
    }

    /// Whether `item` has the bytes that it asks for.
    pub(crate) fn fits(&self, item: &Item) -> bool {
        let offset = self.offset.unwrap_or(0);
        let inside = item.seekable() && item.size.is_some_and(|size| offset <= size);
        let ranges = self.ranges.as_ref();
        (offset == 0 || inside) && ranges.is_none_or(|ranges| ranges::fit(ranges, item))
    }
}

impl Accept {
    #[must_use]
    pub fn new(transfer_id: &str, items: Vec<AcceptItem>) -> Self {
        Self {
            transfer_id: transfer_id.to_owned(),
            items,
            delivery_id: None,
            snapshot_blake3: None,
            page_index: None,
            total_pages: None,
        }
    }

    pub(crate) fn paging(&self) -> Result<Option<Paging>, WireError> {
        Paging::read(
            self.delivery_id.as_ref(),
            self.snapshot_blake3.as_ref(),
            self.page_index,
            self.total_pages,
        )
    }

    /// This as a page of its answer.
    pub(crate) fn paged(mut self, paging: Option<Paging>) -> Self {
        if let Some(paging) = paging {
            self.delivery_id = Some(paging.delivery_id);
            self.snapshot_blake3 = Some(paging.snapshot_blake3);
            self.page_index = Some(paging.page_index);
            self.total_pages = Some(paging.total_pages);
        }
        self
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
        valid_id(&self.transfer_id)
            && self.paging().is_ok()
            && !self.items.is_empty()
            && self.items.iter().all(item)
    }

    /// Whether it asks only for what `offer` has, once each. For one that is
    /// not in pages.
    pub fn check(&self, offer: &Offer) -> Result<(), WireError> {
        let offered: HashMap<_, _> = offer.items.iter().map(|i| (&i.id, i)).collect();
        let mut seen = HashSet::new();
        let fits = |want: &AcceptItem| offered.get(&want.id).is_some_and(|item| want.fits(item));
        let good = self.transfer_id == offer.transfer_id
            && self.paging() == Ok(None)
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

/// v1 does not know three of these codes, so its own reading skips them.
fn reason<'de, D: Deserializer<'de>>(from: D) -> Result<DeclineReason, D::Error> {
    let code = code_text(from)?;
    match code.as_str() {
        "manifest_invalid" => Ok(DeclineReason::ManifestInvalid),
        "route_policy" => Ok(DeclineReason::RoutePolicy),
        "no_answer" => Ok(DeclineReason::NoAnswer),
        code => DeclineReason::deserialize(code.into_deserializer()),
    }
}
