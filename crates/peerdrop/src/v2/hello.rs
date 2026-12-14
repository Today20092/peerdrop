//! The greeting (§4.1).

use data_encoding::HEXLOWER;
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use super::frame::object;
use super::identity::shown;
use super::{Labels, Limits, PROTOCOL, RoutePolicy, capability};
use crate::token::random;
use crate::wire::{DeviceKind, Profile, valid_digest};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    /// How the peer describes itself, fit to show.
    #[must_use]
    pub fn labels(&self) -> Labels {
        let kind = |kind: &str| {
            let kind = IntoDeserializer::<ValueError>::into_deserializer(kind);
            DeviceKind::deserialize(kind).unwrap_or_default()
        };
        Labels {
            app: shown(self.app.as_ref()),
            app_version: shown(self.app_version.as_ref()),
            device_name: shown(self.device_name.as_ref()),
            device_kind: self.device_kind.as_deref().map(kind),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        let has = |capability| self.capabilities.iter().any(|c| c == capability);
        let short = |text: &Option<String>, most| {
            let text = text.as_ref();
            text.is_none_or(|text| text.chars().count() <= most)
        };
        let capability = |c: &String| (1..=64).contains(&c.chars().count());
        self.protocol == PROTOCOL
            && [&self.app, &self.app_version, &self.device_name]
                .iter()
                .all(|text| short(text, 256))
            && short(&self.device_kind, 64)
            && self.capabilities.len() <= 64
            && self.capabilities.iter().all(capability)
            && self.limits.valid()
            && self.challenge.as_deref().is_none_or(valid_digest)
            && (!has(capability::TOKEN) || self.challenge.is_some())
            && (!has(capability::MULTI_TRANSFER) || self.limits.max_concurrent_transfers.is_some())
    }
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
