//! `pause`, and how items are selected, for it and for `cancel` (§6.6, §6.7).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::frame::code;
use super::{Cancel, CancelReason, FrameLimits, Message, Offer};
use crate::control::{Error, Halt, Stop};
use crate::wire::valid_id;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Pause {
    pub transfer_id: String,
    /// `None` is the whole transfer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_ids: Option<Vec<String>>,
    #[serde(deserialize_with = "code")]
    pub reason: PauseReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PauseReason {
    RoutePolicy,
    Backgrounded,
    NetworkChanging,
    StoragePressure,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    UserPaused,
}

impl Pause {
    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id) && valid_selection(self.item_ids.as_deref())
    }
}

/// An empty list is malformed: it must not read as the whole transfer.
pub(super) fn valid_selection(ids: Option<&[String]>) -> bool {
    ids.is_none_or(|ids| !ids.is_empty() && ids.iter().all(|id| valid_id(id)))
}

/// The most bytes of a `pause` or `cancel` around its ids: a `transfer_id` of
/// 64, the longest reason and the names of the fields.
const AROUND: usize = 256;
/// Of one id in the list: 64, its quotes and a comma.
const EACH: usize = 67;

/// The ids of what `offer` has, made once for each transfer: the other peer
/// may send a `pause` or `cancel` for ever.
pub(super) fn offered(offer: &Offer) -> HashSet<String> {
    offer.items.iter().map(|i| i.id.clone()).collect()
}

impl Stop {
    /// What the other peer sent about transfer `transfer_id`, if it names only
    /// what was `offered`.
    pub(super) fn heard(
        message: Message,
        transfer_id: &str,
        offered: &HashSet<String>,
    ) -> Result<Self, Error> {
        let (id, halt, items) = match message {
            Message::Pause(p) => (p.transfer_id, Halt::Pause(p.reason), p.item_ids),
            Message::Cancel(c) => (c.transfer_id, Halt::Cancel, c.item_ids),
            _ => return Err(Error::Unexpected),
        };
        let known = |ids: &Vec<String>| ids.iter().all(|id| offered.contains(id));
        if id != transfer_id || !items.as_ref().is_none_or(known) {
            return Err(Error::Unexpected);
        }
        Ok(Self {
            halt,
            items: items.map(|ids| ids.into_iter().collect()),
        })
    }

    /// Without the ids that were not `offered`. `None` if none is left.
    pub(super) fn within(&self, offered: &HashSet<String>) -> Option<Self> {
        let mut stop = self.clone();
        if let Some(ids) = &mut stop.items {
            ids.retain(|id| offered.contains(id));
            if ids.is_empty() {
                return None;
            }
        }
        Some(stop)
    }

    /// The messages that say it, each within `limits`.
    pub(super) fn messages(&self, transfer_id: &str, limits: FrameLimits) -> Vec<Message> {
        let say = |item_ids: Option<Vec<String>>| match self.halt {
            Halt::Pause(reason) => Message::Pause(Pause {
                transfer_id: transfer_id.to_owned(),
                item_ids,
                reason,
            }),
            Halt::Cancel => Message::Cancel(Cancel {
                item_ids,
                ..Cancel::new(transfer_id, CancelReason::UserCancelled)
            }),
        };
        let Some(ids) = &self.items else {
            return vec![say(None)];
        };
        let ids: Vec<_> = ids.iter().cloned().collect();
        let most = limits.control.saturating_sub(AROUND) / EACH;
        let frames = ids.chunks(most.max(1));
        frames.map(|ids| say(Some(ids.to_vec()))).collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_long_selection_goes_in_frames_that_fit() {
        let ids: std::collections::BTreeSet<_> = (0..10_000).map(|n| format!("{n:064}")).collect();
        let transfer = "t".repeat(64);
        for control in [4096, 65_536] {
            let limits = FrameLimits {
                list: 2_097_152,
                control,
            };
            for halt in [Halt::Cancel, Halt::Pause(PauseReason::StoragePressure)] {
                let stop = Stop {
                    halt,
                    items: Some(ids.clone()),
                };
                let messages = stop.messages(&transfer, limits);
                assert!(messages.len() >= 10_000 * 67 / control);
                let mut named = Vec::new();
                for message in messages {
                    let frame = message.frame(limits).unwrap();
                    assert_eq!(Message::parse(&frame[4..]), Ok(message.clone()));
                    match message {
                        Message::Pause(Pause { item_ids, .. })
                        | Message::Cancel(Cancel { item_ids, .. }) => {
                            named.extend(item_ids.unwrap())
                        }
                        other => panic!("{other:?}"),
                    }
                }
                assert!(named.iter().eq(&ids), "each one once");
            }
        }
    }
}
