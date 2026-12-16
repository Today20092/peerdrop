//! The greeting (§4.1).

use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};

use super::frame::object;
use super::{Labels, Limits, PROTOCOL, RoutePolicy, capability};
use crate::token::random;
use crate::wire::{DeviceKind, Profile, valid_digest};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Hello {
    pub protocol: u32,
    /// The four labels are for people, and prove nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    pub capabilities: Vec<String>,
    #[serde(deserialize_with = "object")]
    pub limits: Limits,
    pub route_policy: RoutePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
}

impl Hello {
    /// This peer's own. `None` leaves every label out: an acceptor does, unless
    /// it would also answer this peer's `probe` with a profile, and so do both
    /// sides of a meeting by code until the code is confirmed.
    #[must_use]
    pub fn ours(profile: Option<&Profile>) -> Self {
        let label = |text: &String| text.chars().take(256).collect();
        Self {
            protocol: PROTOCOL,
            app: profile.map(|p| label(&p.app)),
            app_version: None,
            device_name: profile.map(|p| label(&p.device_name)),
            device_kind: profile.map(|p| kind_name(p.device_kind).to_owned()),
            capabilities: capability::ours(),
            limits: Limits::OURS,
            route_policy: RoutePolicy::Auto,
            // For `token`, and new for every session (§8.3).
            challenge: Some(HEXLOWER.encode(&random::<32>())),
        }
    }

    /// For a peer that keeps no part of a file for the next attempt.
    pub(crate) fn without_storage(mut self) -> Self {
        let recovers = |c: &String| c == capability::BAO_RANGES || c == capability::PAUSE;
        self.capabilities.retain(|c| !recovers(c));
        self
    }

    /// How the peer describes itself, fit to show.
    #[must_use]
    pub fn labels(&self) -> Labels {
        let names = [&self.app, &self.app_version, &self.device_name];
        Labels::shown(names, self.device_kind.as_deref())
    }

    pub(crate) fn valid(&self) -> bool {
        let has = |capability| self.capabilities.iter().any(|c| c == capability);
        let names = [&self.app, &self.app_version, &self.device_name];
        self.protocol == PROTOCOL
            && described(names, self.device_kind.as_ref(), &self.capabilities)
            && self.limits.valid()
            && self.challenge.as_deref().is_none_or(valid_digest)
            && (!has(capability::TOKEN) || self.challenge.is_some())
            && (!has(capability::MULTI_TRANSFER) || self.limits.max_concurrent_transfers.is_some())
    }
}

/// Whether a peer describes itself within the lengths of §4.1.
pub(super) fn described(
    names: [&Option<String>; 3],
    kind: Option<&String>,
    capabilities: &[String],
) -> bool {
    let len = |text: &String| text.chars().count();
    names.into_iter().flatten().all(|name| len(name) <= 256)
        && kind.is_none_or(|kind| len(kind) <= 64)
        && capabilities.len() <= 64
        && capabilities.iter().all(|c| (1..=64).contains(&len(c)))
}

fn kind_name(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Desktop => "desktop",
        DeviceKind::Phone => "phone",
        DeviceKind::Tablet => "tablet",
        DeviceKind::Web => "web",
        DeviceKind::Cli => "cli",
        DeviceKind::Service => "service",
        DeviceKind::Other => "other",
    }
}
