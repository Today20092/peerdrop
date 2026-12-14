//! Answers over several frames (§6.5): `accept`, `complete` and
//! `delivery_status` of an offer that had a manifest.

use serde::Serialize;

use super::manifest::{Manifest, cut};
use super::{AcceptItem, Item, Limits, Offer, StatusItem};
use crate::wire::{ItemResult, MAX_INTEGER, WireError, valid_digest, valid_id};

/// Which page of which answer a message is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paging {
    pub delivery_id: String,
    pub snapshot_blake3: String,
    pub page_index: u64,
    pub total_pages: u64,
}

impl Paging {
    /// From the fields of a message: all of them, or none but the delivery.
    /// An `Err` has some of them, or numbers that can't be.
    pub(crate) fn read(
        delivery: Option<&String>,
        snapshot: Option<&String>,
        index: Option<u64>,
        total: Option<u64>,
    ) -> Result<Option<Self>, WireError> {
        match (delivery, snapshot, index, total) {
            (delivery, None, None, None) if delivery.is_none_or(|id| valid_id(id)) => Ok(None),
            (Some(delivery), Some(snapshot), Some(index), Some(total))
                if valid_id(delivery)
                    && valid_digest(snapshot)
                    && index < total
                    && total <= MAX_INTEGER =>
            {
                Ok(Some(Self {
                    delivery_id: delivery.clone(),
                    snapshot_blake3: snapshot.clone(),
                    page_index: index,
                    total_pages: total,
                }))
            }
            _ => Err(WireError::Malformed),
        }
    }
}

/// Cuts the entries of an answer into pages. Without a manifest there is one,
/// and it does not say so.
pub(crate) fn pages<T: Serialize + Clone>(
    delivery: &str,
    snapshot: Option<&str>,
    entries: &[T],
    limits: &Limits,
) -> Vec<(Option<Paging>, Vec<T>)> {
    let Some(snapshot) = snapshot else {
        return vec![(None, entries.to_vec())];
    };
    // An entry is an id, a number and a digest: it fits the smallest frame.
    let ranges = cut(entries, limits).unwrap_or_default();
    let total_pages = ranges.len() as u64;
    let page = |(index, range)| {
        let range: std::ops::Range<usize> = range;
        let paging = Paging {
            delivery_id: delivery.to_owned(),
            snapshot_blake3: snapshot.to_owned(),
            page_index: index,
            total_pages,
        };
        (Some(paging), entries[range].to_vec())
    };
    (0..).zip(ranges).map(page).collect()
}

/// One entry of an answer.
pub(crate) trait Entry {
    /// Whether an answer names every offered item, or only some.
    const EVERY: bool;
    fn id(&self) -> &str;
    /// Whether it is fine for this item.
    fn fits(&self, item: &Item) -> bool;
}

impl Entry for AcceptItem {
    const EVERY: bool = false;
    fn id(&self) -> &str {
        &self.id
    }
    fn fits(&self, item: &Item) -> bool {
        Self::fits(self, item)
    }
}

impl Entry for ItemResult {
    const EVERY: bool = true;
    fn id(&self) -> &str {
        &self.id
    }
    fn fits(&self, _: &Item) -> bool {
        true
    }
}

impl Entry for StatusItem {
    const EVERY: bool = true;
    fn id(&self) -> &str {
        self.id()
    }
    fn fits(&self, _: &Item) -> bool {
        true
    }
}

/// Puts the pages of one answer together. Each entry is checked against the
/// offer in one walk over both, as they have one order.
#[derive(Debug)]
pub struct Gathered<T> {
    /// The entries of the good pages. What is not here is not known.
    pub(crate) entries: Vec<T>,
    /// Where in the offer the next entry can be.
    at: usize,
    next: u64,
    total: u64,
}

impl<T> Default for Gathered<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            at: 0,
            next: 0,
            total: 0,
        }
    }
}

#[allow(private_bounds)]
impl<T: Entry> Gathered<T> {
    /// The entries of the pages that were good.
    #[must_use]
    pub fn entries(&self) -> &[T] {
        &self.entries
    }

    /// Whether no page came yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.next == 0
    }

    /// Adds a page, and says whether it was the last one.
    pub fn add(&mut self, offer: &Offer, paging: &Paging, page: Vec<T>) -> Result<bool, WireError> {
        let of = |m: &Manifest| m.snapshot_blake3 == paging.snapshot_blake3;
        let good = offer.manifest.as_ref().is_some_and(of)
            && paging.delivery_id == offer.delivery()
            && paging.page_index == self.next
            && (self.next == 0 || paging.total_pages == self.total);
        let mut at = self.at;
        let mut known = |entry: &T| {
            let mut left = offer.items[at..].iter();
            let passed = left.position(|item| item.id == entry.id());
            let Some(passed) = passed.filter(|n| !T::EVERY || *n == 0) else {
                return false;
            };
            at += passed + 1;
            entry.fits(&offer.items[at - 1])
        };
        if !good || !page.iter().all(&mut known) {
            return Err(WireError::Malformed);
        }
        let last = paging.page_index + 1 == paging.total_pages;
        if last && T::EVERY && at < offer.items.len() {
            return Err(WireError::Malformed);
        }
        (self.at, self.next, self.total) = (at, self.next + 1, paging.total_pages);
        self.entries.extend(page);
        Ok(last)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::wire::Status;

    fn offer(count: usize) -> Offer {
        let item = |n: usize| serde_json::json!({"id": format!("{n:03}"), "kind": "dir", "path": n.to_string()});
        let items = (0..count).map(|n| serde_json::from_value(item(n)).unwrap());
        let mut offer = Offer::new("t".into(), Some("d".into()), items.collect());
        super::super::manifest::paged(&mut offer, &Limits::OURS).unwrap();
        offer
    }

    fn answer(offer: &Offer, size: u64) -> Vec<(Paging, Vec<ItemResult>)> {
        let saved = offer.items.iter();
        let saved: Vec<_> = saved
            .map(|i| ItemResult::new(&i.id, Status::Saved))
            .collect();
        let limits = Limits {
            max_items_per_page: size,
            ..Limits::OURS
        };
        let all = pages("d", offer.snapshot(), &saved, &limits).into_iter();
        all.map(|(paging, page)| (paging.unwrap(), page)).collect()
    }

    /// How many results count, and how the last page ended.
    fn gather(
        offer: &Offer,
        all: Vec<(Paging, Vec<ItemResult>)>,
    ) -> (usize, Result<bool, WireError>) {
        let mut gathered = Gathered::default();
        let mut last = Ok(false);
        for (paging, page) in all {
            last = gathered.add(offer, &paging, page);
            if last != Ok(false) {
                break;
            }
        }
        (gathered.entries().len(), last)
    }

    #[test]
    fn a_result_counts_only_from_a_good_page() {
        let offer = offer(10);
        let bad = Err(WireError::Malformed);
        assert_eq!(gather(&offer, answer(&offer, 4)), (10, Ok(true)));
        let mut lost = answer(&offer, 4);
        lost.remove(1);
        assert_eq!(gather(&offer, lost), (4, bad.clone()), "a page is missing");
        let mut short = answer(&offer, 4);
        short[1].1.pop();
        assert_eq!(
            gather(&offer, short),
            (7, bad.clone()),
            "an item is missing"
        );
        let mut ends_early = answer(&offer, 4);
        ends_early[2].1.pop();
        assert_eq!(
            gather(&offer, ends_early),
            (8, bad.clone()),
            "the last is missing"
        );
        let mut twice = answer(&offer, 4);
        twice[1].1[0].id = "003".into();
        assert_eq!(
            gather(&offer, twice),
            (4, bad.clone()),
            "an item is there twice"
        );
        let mut other = answer(&offer, 4);
        other[1].0.snapshot_blake3 = "00".repeat(32);
        assert_eq!(gather(&offer, other), (4, bad.clone()), "of other items");
        let mut more = answer(&offer, 4);
        more[1].0.total_pages = 2;
        assert_eq!(gather(&offer, more), (4, bad), "another number of pages");
    }
}
