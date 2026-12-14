//! What became of a delivery (§9.5), for a sender that did not hear it.
//!
//! The messages and their pages are here. This peer does not say yet that it
//! has `delivery`: it can't yet tell what a crash left unknown (#24).

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::frame::{code, optional_objects};
use super::paging::{Gathered, Paging, pages};
use super::{Limits, Message, Offer};
use crate::delivery::{Key, Side};
use crate::state::{Result as Stored, State, lock};
use crate::wire::{DeliveryState, ItemResult, WireError, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryCheck {
    pub delivery_id: String,
}

impl DeliveryCheck {
    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.delivery_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryStatus {
    pub delivery_id: String,
    #[serde(deserialize_with = "code")]
    pub state: DeliveryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_pages: Option<u64>,
    /// Only of a delivery that ended.
    #[serde(
        default,
        deserialize_with = "optional_objects",
        skip_serializing_if = "Option::is_none"
    )]
    pub items: Option<Vec<StatusItem>>,
}

/// What the receiver knows of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusItem {
    Known(ItemResult),
    /// The receiver can't prove what happened to the item with this id.
    Unknown(String),
}

impl StatusItem {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Known(result) => &result.id,
            Self::Unknown(id) => id,
        }
    }
}

impl Serialize for StatusItem {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Unknown<'a> {
            id: &'a str,
            status: &'static str,
        }
        match self {
            Self::Known(result) => result.serialize(to),
            Self::Unknown(id) => {
                let status = "unknown";
                Unknown { id, status }.serialize(to)
            }
        }
    }
}

impl<'de> Deserialize<'de> for StatusItem {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let raw = super::complete::RawResult::deserialize(from)?;
        if raw.is_unknown() {
            return Ok(Self::Unknown(raw.id));
        }
        raw.read().map(Self::Known).map_err(D::Error::custom)
    }
}

impl DeliveryStatus {
    pub(crate) fn paging(&self) -> Result<Option<Paging>, WireError> {
        let (snapshot, index, total) = (&self.snapshot_blake3, self.page_index, self.total_pages);
        Paging::read(Some(&self.delivery_id), snapshot.as_ref(), index, total)
    }

    pub(crate) fn valid(&self) -> bool {
        let Ok(paging) = self.paging() else {
            return false;
        };
        match &self.items {
            Some(items) => {
                self.state == DeliveryState::Ended
                    && !items.is_empty()
                    && items.iter().all(|i| valid_id(i.id()))
            }
            None => self.state != DeliveryState::Ended && paging.is_none(),
        }
    }

    /// Adds this page to what came before, and says whether it was the last:
    /// then every item of `offer` is named once. For an offer with a manifest.
    pub fn gather(self, offer: &Offer, into: &mut Gathered<StatusItem>) -> Result<bool, WireError> {
        let paging = self.paging()?.ok_or(WireError::Malformed)?;
        into.add(offer, &paging, self.items.unwrap_or_default())
    }
}

impl State {
    /// The answer to a `delivery_check` from `peer`, a message for each page.
    /// It names every item, and changes nothing.
    pub fn delivery_status(
        &self,
        peer: &str,
        delivery: &str,
        limits: &Limits,
    ) -> Stored<Vec<Message>> {
        let key = Key::new(Side::Receiver, peer, delivery);
        let answer = |state, paging: Option<Paging>, items| {
            let (snapshot, page) = paging
                .map(|p| (p.snapshot_blake3, (p.page_index, p.total_pages)))
                .unzip();
            let (page_index, total_pages) = page.unzip();
            Message::DeliveryStatus(DeliveryStatus {
                delivery_id: delivery.to_owned(),
                state,
                snapshot_blake3: snapshot,
                page_index,
                total_pages,
                items,
            })
        };
        if lock(&self.running).contains_key(key.name()) {
            return Ok(vec![answer(DeliveryState::Active, None, None)]);
        }
        let Some(record) = self.record(&key)? else {
            return Ok(vec![answer(DeliveryState::Unknown, None, None)]);
        };
        let ends = record.ends().map(|(id, result)| match result {
            Some(result) => StatusItem::Known(result.clone()),
            None => StatusItem::Unknown(id.to_owned()),
        });
        let ends: Vec<_> = ends.collect();
        let all = pages(delivery, record.snapshot.as_deref(), &ends, limits);
        let pages = all.into_iter();
        let pages = pages.map(|(paging, items)| answer(DeliveryState::Ended, paging, Some(items)));
        Ok(pages.collect())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::super::manifest::paged;
    use super::*;
    use crate::state::Memory;
    use crate::wire::{Item, Status};

    /// Every item has one state, and one without a result is `unknown`.
    #[test]
    fn a_status_in_pages_names_every_item() {
        let item = |n: usize| serde_json::json!({"id": format!("{n:03}"), "kind": "dir", "path": n.to_string()});
        let items = (0..10).map(|n| serde_json::from_value(item(n)).unwrap());
        let mut offer = Offer::new("t".into(), Some("d".into()), items.collect());
        paged(&mut offer, &Limits::OURS).unwrap();
        let state = Arc::new(State::new(Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let offered: Vec<_> = offer.items.iter().map(Item::from).collect();
        let snapshot = offer.snapshot().map(str::to_owned);
        let mut journal = state
            .journal_of(&key, "p", "d", &offered, None, snapshot)
            .unwrap();
        for n in 0..9 {
            let saved = ItemResult::new(&format!("{n:03}"), Status::Saved);
            journal.note(&saved).unwrap();
        }
        let limits = Limits {
            max_items_per_page: 4,
            ..Limits::OURS
        };
        let mut gathered = Gathered::default();
        let answer = state.delivery_status("p", "d", &limits).unwrap();
        assert_eq!(answer.len(), 3);
        for (n, message) in answer.into_iter().enumerate() {
            let bytes = serde_json::to_vec(&message).unwrap();
            let Ok(Message::DeliveryStatus(status)) = Message::parse(&bytes) else {
                panic!("no status");
            };
            assert_eq!(status.gather(&offer, &mut gathered), Ok(n == 2));
        }
        assert_eq!(gathered.entries().len(), 10);
        let known =
            |i: &&StatusItem| matches!(i, StatusItem::Known(r) if r.status == Status::Saved);
        assert_eq!(gathered.entries().iter().filter(known).count(), 9);
        assert_eq!(gathered.entries()[9], StatusItem::Unknown("009".into()));
        let none = state.delivery_status("p", "e", &limits).unwrap();
        let Message::DeliveryStatus(none) = &none[0] else {
            panic!("no status");
        };
        assert_eq!((none.state, &none.items), (DeliveryState::Unknown, &None));
    }
}
