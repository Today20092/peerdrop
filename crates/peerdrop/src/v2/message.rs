//! Every control message this peer knows (§3). The type of a capability it does
//! not have is as malformed as an unknown one (§4.3), so it is not here. One that
//! only the other peer lacks is refused by `session`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::frame::code;
use super::{
    Accept, Cancel, Complete, Decline, DeliveryCheck, DeliveryStatus, Fetch, Hello, Offer, Pair,
    PakeConfirm, PakeShare, Pause, PreviewData, PreviewRequest, Profile, Progress, RangeRequest,
    capability,
};
#[cfg(feature = "unstable-striped")]
use super::{StripeDone, StripeRetry};
use crate::wire::{MAX_INTEGER, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Message {
    Probe,
    Profile(Profile),
    Refused(Refused),
    Hello(Hello),
    Offer(Offer),
    Fetch(Fetch),
    ManifestAck(ManifestAck),
    Accept(Accept),
    Decline(Decline),
    Progress(Progress),
    RangeRequest(RangeRequest),
    Pause(Pause),
    Cancel(Cancel),
    Complete(Complete),
    DeliveryCheck(DeliveryCheck),
    DeliveryStatus(DeliveryStatus),
    /// Only with an experiment of §11.2. Elsewhere it is out of place.
    #[serde(rename = "x-pake-share")]
    PakeShare(PakeShare),
    #[serde(rename = "x-pake-confirm")]
    PakeConfirm(PakeConfirm),
    /// Only in a pairing (§11.3).
    #[serde(rename = "x-pair")]
    Pair(Pair),
    /// Only with `x-preview`, in a fetch (§11.5).
    #[serde(rename = "x-preview_request")]
    PreviewRequest(PreviewRequest),
    #[serde(rename = "x-preview_data")]
    PreviewData(PreviewData),
    /// Only with `x-peerdrop-hold` (§11.11).
    #[cfg(feature = "unstable-hold")]
    #[serde(rename = "x-peerdrop-hold")]
    Hold(super::hold::HoldMessage),
    /// Only with `x-striped` (draft extension).
    #[cfg(feature = "unstable-striped")]
    #[serde(rename = "x-stripe_done")]
    StripeDone(StripeDone),
    /// Only with `x-striped` (draft extension).
    #[cfg(feature = "unstable-striped")]
    #[serde(rename = "x-stripe_retry")]
    StripeRetry(StripeRetry),
    /// Only with an app's own experiment (§11.7), whose name is its `type`.
    #[serde(skip)]
    Extension(Extension),
}

/// A message of an app's own experiment (§11.7). Its `type` is `kind`, and the
/// rest of its fields are `body`, which the app checks itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Extension {
    pub kind: String,
    pub body: Map<String, Value>,
}

impl Extension {
    #[must_use]
    pub fn new(kind: impl Into<String>, body: Map<String, Value>) -> Self {
        Self {
            kind: kind.into(),
            body,
        }
    }

    /// The fields beside `type`, of a message whose type no variant knows.
    pub(crate) fn read(json: &[u8]) -> Option<Self> {
        let mut body = serde_json::from_slice::<super::frame::Fields>(json).ok()?.0;
        let Some(Value::String(kind)) = body.remove("type") else {
            return None;
        };
        Some(Self { kind, body })
    }
}

/// The receiver holds the first `next_item` items of a paged offer (§6.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ManifestAck {
    pub transfer_id: String,
    pub page_index: u64,
    pub next_item: u64,
}

impl ManifestAck {
    fn valid(&self) -> bool {
        valid_id(&self.transfer_id)
            && self.page_index <= MAX_INTEGER
            && (1..=MAX_INTEGER).contains(&self.next_item)
    }
}

/// The answer to a `probe`, of a peer that does not show itself (§10.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Refused {
    #[serde(deserialize_with = "code")]
    pub reason: RefusedReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RefusedReason {
    Busy,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    NotDiscoverable,
}

impl Message {
    /// Whether it may be as long as a list (§3.1).
    pub(crate) fn is_list(&self) -> bool {
        matches!(
            self,
            Self::Offer(_)
                | Self::Accept(_)
                | Self::Complete(_)
                | Self::DeliveryStatus(_)
                | Self::PreviewData(_)
        )
    }

    /// How many items it lists.
    pub(crate) fn listed(&self) -> usize {
        match self {
            Self::Offer(offer) => offer.items.len(),
            Self::Accept(accept) => accept.items.len(),
            Self::Complete(complete) => complete.items.len(),
            Self::DeliveryStatus(status) => status.items.as_ref().map_or(0, Vec::len),
            _ => 0,
        }
    }

    /// The capabilities without which it is malformed (§4.3). A proof in an
    /// `offer` or a `fetch` is not one of them: it has an answer.
    #[must_use]
    pub fn needs(&self) -> Vec<&str> {
        if let Self::Extension(extension) = self {
            return vec![extension.kind.as_str()];
        }
        #[cfg(feature = "unstable-hold")]
        if let Self::Hold(_) = self {
            return vec![capability::X_PEERDROP_HOLD];
        }
        let paged = match self {
            Self::ManifestAck(_) => true,
            Self::Offer(offer) => offer.page_index.is_some(),
            Self::Accept(accept) => accept.paging() != Ok(None),
            Self::Complete(complete) => complete.paging() != Ok(None),
            Self::DeliveryStatus(status) => status.paging() != Ok(None),
            _ => false,
        };
        let delivery = matches!(self, Self::DeliveryCheck(_) | Self::DeliveryStatus(_));
        let ranges = match self {
            Self::Accept(accept) => accept.items.iter().any(|i| i.ranges.is_some()),
            Self::RangeRequest(_) => true,
            _ => false,
        };
        let pause = match self {
            Self::Pause(_) => true,
            Self::Cancel(cancel) => cancel.item_ids.is_some(),
            _ => false,
        };
        let items = match self {
            Self::Offer(offer) => offer.items.as_slice(),
            _ => &[],
        };
        let mut experiments: Vec<_> = items.iter().flat_map(super::offer::Item::needs).collect();
        if matches!(self,Self::Offer(offer) if offer.hold_id.is_some()) {
            experiments.push(capability::X_PEERDROP_HOLD);
        }
        experiments.sort_unstable();
        experiments.dedup();
        let needs = [
            (capability::FETCH, matches!(self, Self::Fetch(_))),
            (capability::PAGED_MANIFEST, paged),
            (capability::DELIVERY, delivery),
            (capability::BAO_RANGES, ranges),
            (capability::PAUSE, pause),
            (
                capability::X_PREVIEW,
                matches!(self, Self::PreviewRequest(_) | Self::PreviewData(_)),
            ),
            #[cfg(feature = "unstable-striped")]
            (
                capability::X_STRIPED,
                matches!(self, Self::StripeDone(_) | Self::StripeRetry(_)),
            ),
        ];
        let needs = needs.iter().filter(|(_, needed)| *needed);
        needs.map(|(name, _)| *name).chain(experiments).collect()
    }

    /// Whether it keeps the rules that its types do not hold.
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Probe | Self::Refused(_) => true,
            Self::Profile(profile) => profile.valid(),
            Self::Hello(hello) => hello.valid(),
            Self::Offer(offer) => offer.valid(),
            Self::Fetch(fetch) => fetch.valid(),
            Self::Accept(accept) => accept.valid(),
            Self::Decline(decline) => decline.valid(),
            Self::Progress(progress) => progress.valid(),
            Self::RangeRequest(request) => request.valid(),
            Self::Pause(pause) => pause.valid(),
            Self::Cancel(cancel) => cancel.valid(),
            Self::Complete(complete) => complete.valid(),
            Self::ManifestAck(ack) => ack.valid(),
            Self::DeliveryCheck(check) => check.valid(),
            Self::DeliveryStatus(status) => status.valid(),
            Self::PakeShare(share) => share.valid(),
            Self::PakeConfirm(confirm) => confirm.valid(),
            Self::Pair(pair) => pair.valid(),
            Self::PreviewRequest(request) => request.valid(),
            Self::PreviewData(data) => data.valid(),
            #[cfg(feature = "unstable-hold")]
            Self::Hold(hold) => hold.valid(),
            #[cfg(feature = "unstable-striped")]
            Self::StripeDone(done) => done.valid(),
            #[cfg(feature = "unstable-striped")]
            Self::StripeRetry(retry) => retry.valid(),
            Self::Extension(extension) => {
                capability::is_app(&extension.kind) && !extension.body.contains_key("type")
            }
        }
    }
}
