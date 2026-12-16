//! Who the other peer is (§8.1), and what it says about itself (§4.1).

use iroh::EndpointId;
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use crate::path::clean_text;
use crate::wire::{DeviceKind, Profile};

/// A peer's key in a form that two people can compare, such as
/// `0220-2344-0005`. It proves nothing about a session.
#[must_use]
pub fn fingerprint(peer: &EndpointId) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"peerdrop/fingerprint/v2\0");
    hasher.update(peer.as_bytes());
    let mut stream = hasher.finalize_xof();
    let mut groups = Vec::with_capacity(3);
    while groups.len() < 3 {
        let mut word = [0; 4];
        stream.fill(&mut word);
        let word = u32::from_be_bytes(word);
        // The words above are no whole round of 10000, and would favour the
        // low groups.
        if word < 4_294_960_000 {
            groups.push(format!("{:04}", word % 10_000));
        }
    }
    groups.join("-")
}

/// How a peer describes itself, fit to show. Never proof of who it is: show it
/// apart from the [`fingerprint`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Labels {
    pub app: Option<String>,
    pub app_version: Option<String>,
    pub device_name: Option<String>,
    pub device_kind: Option<DeviceKind>,
}

impl Labels {
    /// Of the app, its version and the device's name as a peer sent them. One
    /// that has nothing to show is left out.
    pub(super) fn shown(names: [&Option<String>; 3], kind: Option<&str>) -> Self {
        let text = |text: &Option<String>| {
            let text = text.as_ref().map(|text| clean_text(text));
            text.filter(|text| !text.is_empty())
        };
        let [app, app_version, device_name] = names.map(text);
        let device_kind = kind.map(|kind| {
            let kind = IntoDeserializer::<ValueError>::into_deserializer(kind);
            DeviceKind::deserialize(kind).unwrap_or_default()
        });
        Self {
            app,
            app_version,
            device_name,
            device_kind,
        }
    }
}

impl From<Labels> for Profile {
    fn from(labels: Labels) -> Self {
        Self {
            app: labels.app.unwrap_or_default(),
            device_name: labels.device_name.unwrap_or_default(),
            device_kind: labels.device_kind.unwrap_or_default(),
        }
    }
}
