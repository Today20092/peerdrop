//! Who the other peer is (§8.1), and what it says about itself (§4.1).

use iroh::EndpointId;
use serde::Serialize;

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
pub struct Labels {
    pub app: Option<String>,
    pub app_version: Option<String>,
    pub device_name: Option<String>,
    pub device_kind: Option<DeviceKind>,
}

/// `text` as it may be shown, or `None` if nothing is left of it.
pub(super) fn shown(text: Option<&String>) -> Option<String> {
    text.map(|text| clean_text(text)).filter(|t| !t.is_empty())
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
