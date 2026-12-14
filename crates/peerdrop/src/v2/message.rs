//! Every control message this peer knows (§3). The type of a capability it does
//! not have is as malformed as an unknown one (§4.3), so it is not here. One that
//! only the other peer lacks is refused by `session`.

use serde::{Deserialize, Serialize};

use super::frame::code;
use super::{
    Accept, Cancel, Complete, Decline, Hello, Offer, PakeConfirm, PakeShare, Pause, Progress,
    RangeRequest, capability,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Probe,
    Refused(Refused),
    Hello(Hello),
    Offer(Offer),
    Accept(Accept),
    Decline(Decline),
    Progress(Progress),
    RangeRequest(RangeRequest),
    Pause(Pause),
    Cancel(Cancel),
    Complete(Complete),
    /// Only with an experiment of §11.2. Elsewhere it is out of place.
    #[serde(rename = "x-pake-share")]
    PakeShare(PakeShare),
    #[serde(rename = "x-pake-confirm")]
    PakeConfirm(PakeConfirm),
}

/// The answer to a `probe`, of a peer that does not show itself (§10.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    #[serde(deserialize_with = "code")]
    pub reason: RefusedReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusedReason {
    Busy,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    NotDiscoverable,
}

impl Message {
    /// Whether it may be as long as a list (§3.1).
    pub(crate) fn is_list(&self) -> bool {
        matches!(self, Self::Offer(_) | Self::Accept(_) | Self::Complete(_))
    }

    /// The capabilities without which it is malformed (§4.3). A proof in an
    /// `offer` is not one of them: it has an answer.
    #[must_use]
    pub fn needs(&self) -> Vec<&'static str> {
        let (ranges, pause) = match self {
            Self::Accept(accept) => (accept.items.iter().any(|i| i.ranges.is_some()), false),
            Self::RangeRequest(_) => (true, false),
            Self::Pause(_) => (false, true),
            Self::Cancel(cancel) => (false, cancel.item_ids.is_some()),
            _ => (false, false),
        };
        let needs = [(capability::BAO_RANGES, ranges), (capability::PAUSE, pause)];
        let needs = needs.iter().filter(|(_, needed)| *needed);
        needs.map(|(name, _)| *name).collect()
    }

    /// Whether it keeps the rules that its types do not hold.
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Probe | Self::Refused(_) => true,
            Self::Hello(hello) => hello.valid(),
            Self::Offer(offer) => offer.valid(),
            Self::Accept(accept) => accept.valid(),
            Self::Decline(decline) => decline.valid(),
            Self::Progress(progress) => progress.valid(),
            Self::RangeRequest(request) => request.valid(),
            Self::Pause(pause) => pause.valid(),
            Self::Cancel(cancel) => cancel.valid(),
            Self::Complete(complete) => complete.valid(),
            Self::PakeShare(share) => share.valid(),
            Self::PakeConfirm(confirm) => confirm.valid(),
        }
    }
}
