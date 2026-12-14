//! The greeting, and what both peers can do (§4.1, §4.3).

use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use super::frame::object;
use super::{Limits, PROTOCOL, RoutePolicy};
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
    /// This peer's own. An acceptor gives no profile, unless it would also
    /// answer this peer's `probe` with one.
    #[must_use]
    pub fn ours(profile: Option<&Profile>) -> Self {
        let label = |text: &String| text.chars().take(256).collect();
        Self {
            protocol: PROTOCOL,
            app: profile.map(|p| label(&p.app)),
            app_version: None,
            device_name: profile.map(|p| label(&p.device_name)),
            device_kind: profile.map(|p| kind_name(p.device_kind).to_owned()),
            capabilities: Vec::new(),
            limits: Limits::OURS,
            route_policy: RoutePolicy::Auto,
            challenge: None,
        }
    }

    /// How the peer describes itself, fit to show.
    #[must_use]
    pub fn profile(&self) -> Profile {
        let kind = self.device_kind.as_deref().unwrap_or_default();
        let kind = DeviceKind::deserialize(IntoDeserializer::<ValueError>::into_deserializer(kind));
        Profile {
            app: self.app.clone().unwrap_or_default(),
            device_name: self.device_name.clone().unwrap_or_default(),
            device_kind: kind.unwrap_or_default(),
        }
        .cleaned()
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
            && (!has("token") || self.challenge.is_some())
            && (!has("multi_transfer") || self.limits.max_concurrent_transfers.is_some())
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
