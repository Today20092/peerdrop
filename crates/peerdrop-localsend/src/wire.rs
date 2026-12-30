//! What LocalSend says in JSON and in query strings.

use std::net::{IpAddr, SocketAddr};

use peerdrop::path::clean_text;
use peerdrop::wire::DeviceKind;
use serde::{Deserialize, Serialize};

use crate::{PORT, Peer, Profile, Seen};

pub(crate) const API: &str = "/api/localsend/v2";

/// A device's self-description: announcements, `/register`, `/info` and
/// `/prepare-upload`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Info {
    pub alias: String,
    pub version: String,
    pub device_model: Option<String>,
    pub device_type: Option<String>,
    pub fingerprint: String,
    pub port: Option<u16>,
    pub protocol: Option<String>,
    pub download: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
}

impl Info {
    pub(crate) fn of(profile: &Profile, fingerprint: &str, port: Option<u16>) -> Self {
        let kind = match profile.kind {
            DeviceKind::Phone | DeviceKind::Tablet => Some("mobile"),
            DeviceKind::Desktop => Some("desktop"),
            DeviceKind::Web => Some("web"),
            DeviceKind::Cli => Some("headless"),
            DeviceKind::Service => Some("server"),
            _ => None,
        };
        Self {
            alias: profile.alias.clone(),
            version: "2.1".into(),
            device_model: profile.model.clone(),
            device_type: kind.map(Into::into),
            fingerprint: fingerprint.into(),
            port: Some(port.unwrap_or(PORT)),
            protocol: Some("https".into()),
            download: false,
            announce: None,
        }
    }

    /// Whether the fingerprint is a SHA-256 in hex: an app keys devices by it.
    pub(crate) fn has_fingerprint(&self) -> bool {
        self.fingerprint.len() == 64 && self.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// `proven` is the certificate's fingerprint, which counts over the body's
    /// claim. `None`: no usable fingerprint.
    pub(crate) fn seen(mut self, ip: IpAddr, proven: Option<String>) -> Option<Seen> {
        let is_proven = proven.is_some();
        if let Some(fingerprint) = proven {
            self.fingerprint = fingerprint;
        }
        if !self.has_fingerprint() {
            return None;
        }
        let kind = match self.device_type.as_deref() {
            Some("mobile") => DeviceKind::Phone,
            Some("desktop") => DeviceKind::Desktop,
            Some("web") => DeviceKind::Web,
            Some("headless") => DeviceKind::Cli,
            Some("server") => DeviceKind::Service,
            _ => DeviceKind::Other,
        };
        Some(Seen {
            peer: Peer {
                addr: SocketAddr::new(ip, self.port.unwrap_or(PORT)),
                fingerprint: self.fingerprint.to_ascii_uppercase(),
            },
            info: Profile {
                alias: clean_text(&self.alias),
                model: self.device_model.as_deref().map(clean_text),
                kind,
            },
            proven: is_proven,
        })
    }

    pub(crate) fn is_http(&self) -> bool {
        self.protocol.as_deref() == Some("http")
    }
}

/// Whether `ip` is on a network of this device's kind: private, link-local or
/// loopback.
pub(crate) fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

/// Percent-encodes a query value (RFC 3986 unreserved characters pass).
pub(crate) fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(value.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            // As forms write a space, and LocalSend does in a PIN.
            out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The value of `name` in `a=b&c=d`.
pub(crate) fn param(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .and_then(|(_, value)| decode(value))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn query_values_round_trip() {
        let token = "a b/c%d";
        let raw = format!("sessionId=s1&token={}", encode(token));
        assert_eq!(param(Some(&raw), "sessionId").unwrap(), "s1");
        assert_eq!(param(Some(&raw), "token").unwrap(), token);
        assert_eq!(param(Some("x=%zz"), "x"), None);
        assert_eq!(param(Some("pin=a+b%2Bc"), "pin").unwrap(), "a b+c");
    }

    #[test]
    fn announcements_parse_with_missing_optional_fields() {
        let raw = br#"{"alias":"Nice Orange","version":"2.0","deviceModel":null,
            "deviceType":"mobile","fingerprint":"AB","port":53317,"protocol":"https",
            "download":true,"announce":true}"#;
        let info: Info = serde_json::from_slice(raw).unwrap();
        assert_eq!(info.announce, Some(true));
        // Too short for a fingerprint.
        assert!(info.clone().seen([192, 168, 1, 5].into(), None).is_none());
        // The legacy `/register` answer has no port or protocol.
        let answer: Info = serde_json::from_slice(br#"{"alias":"B"}"#).unwrap();
        let seen = answer
            .seen([192, 168, 1, 5].into(), Some("ab".repeat(32)))
            .unwrap();
        assert_eq!(seen.peer.addr.port(), PORT);
        assert_eq!(seen.peer.fingerprint, "AB".repeat(32));
        assert!(seen.proven);
    }
}
