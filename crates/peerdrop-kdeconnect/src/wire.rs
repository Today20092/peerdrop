//! What KDE Connect says: one JSON object on a line.

use std::ops::RangeInclusive;

use peerdrop::path::{check, clean_text};
use peerdrop::wire::DeviceKind;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::{Error, MAX_FILES, Profile};

pub(crate) const IDENTITY: &str = "kdeconnect.identity";
pub(crate) const PAIR: &str = "kdeconnect.pair";
pub(crate) const SHARE: &str = "kdeconnect.share.request";
pub(crate) const VERSION: u64 = 8;
/// How long a name may be.
const NAME: usize = 32;

#[derive(Debug, Deserialize)]
pub(crate) struct Packet {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub body: Value,
    #[serde(default, rename = "payloadSize")]
    size: Value,
    #[serde(default, rename = "payloadTransferInfo")]
    transfer: Value,
}

impl Packet {
    pub(crate) fn read(line: &[u8]) -> Result<Self, Error> {
        serde_json::from_slice(line).map_err(|_| Error::Unreadable)
    }
}

/// A whole number that is not negative. Android writes some of them as text.
pub(crate) fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

/// Whether `id` has the form of a device ID. An app keys devices by it.
pub(crate) fn is_id(id: &str) -> bool {
    (32..=38).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

/// A name without hidden characters and those that the protocol forbids.
fn name(text: &str) -> String {
    let allowed: String = clean_text(text)
        .chars()
        .filter(|c| !"\"',;:.!?()[]<>".contains(*c))
        .take(NAME)
        .collect();
    allowed.trim().to_owned()
}

/// Who a device says it is.
pub(crate) struct Claim {
    pub id: String,
    pub version: u64,
    /// The port in an announcement.
    pub port: Option<u16>,
    pub profile: Profile,
    target: (Value, Value),
}

impl Claim {
    /// `None`: no identity, or one of a device that speaks an older protocol.
    pub(crate) fn read(line: &[u8]) -> Option<Self> {
        let packet = Packet::read(line).ok()?;
        let body = &packet.body;
        let id = body["deviceId"].as_str()?;
        let version = number(&body["protocolVersion"])?;
        if packet.kind != IDENTITY || !is_id(id) || version < VERSION {
            return None;
        }
        let mut shown = name(body["deviceName"].as_str().unwrap_or_default());
        if shown.is_empty() {
            shown = id.chars().take(8).collect();
        }
        Some(Self {
            id: id.into(),
            version,
            port: number(&body["tcpPort"]).and_then(|port| port.try_into().ok()),
            profile: Profile {
                name: shown,
                kind: match body["deviceType"].as_str() {
                    Some("desktop" | "laptop") => DeviceKind::Desktop,
                    Some("phone") => DeviceKind::Phone,
                    Some("tablet") => DeviceKind::Tablet,
                    _ => DeviceKind::Other,
                },
            },
            target: (
                body["targetDeviceId"].clone(),
                body["targetProtocolVersion"].clone(),
            ),
        })
    }

    /// Whether it means the device `id`. KDE Connect 25.12 on Linux says neither
    /// field, which is allowed. Another device or version is not.
    pub(crate) fn is_for(&self, id: &str) -> bool {
        let (target, version) = &self.target;
        (target.is_null() || target == id)
            && (version.is_null() || number(version) == Some(VERSION))
    }
}

/// This device's identity, as a line. File sharing is the only thing it offers.
pub(crate) fn identity(id: &str, me: &Profile, port: Option<u16>, target: Option<&str>) -> String {
    let own = name(&me.name);
    let mut body = json!({
        "deviceId": id,
        "deviceName": if own.is_empty() { "PeerDrop" } else { &own },
        "deviceType": match me.kind {
            DeviceKind::Phone => "phone",
            DeviceKind::Tablet => "tablet",
            _ => "desktop",
        },
        "protocolVersion": VERSION,
        "incomingCapabilities": [SHARE],
        "outgoingCapabilities": [SHARE],
    });
    if let Some(port) = port {
        body["tcpPort"] = port.into();
    }
    if let Some(target) = target {
        body["targetDeviceId"] = target.into();
        body["targetProtocolVersion"] = VERSION.into();
    }
    line(IDENTITY, &body)
}

/// Asks to pair at `timestamp`, or answers.
pub(crate) fn pair(yes: bool, timestamp: Option<u64>) -> String {
    let mut body = json!({ "pair": yes });
    if let Some(timestamp) = timestamp {
        body["timestamp"] = timestamp.into();
    }
    line(PAIR, &body)
}

/// An empty file has no payload, as in KDE Connect 25.12.3.
pub(crate) fn share(name: &str, size: u64, port: Option<u16>, count: usize, total: u64) -> String {
    let mut packet = json!({
        "id": 0,
        "type": SHARE,
        "body": { "filename": name, "numberOfFiles": count, "totalPayloadSize": total },
    });
    if let Some(port) = port {
        packet["payloadSize"] = size.into();
        packet["payloadTransferInfo"] = json!({ "port": port });
    }
    format!("{packet}\n")
}

/// A file that a device offers. All of it is the device's word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Share {
    /// One checked name, not a path.
    pub name: String,
    pub size: u64,
    /// Where it waits. Only an empty file can have none.
    pub port: Option<u16>,
    /// How many files the device sends together, and their size.
    pub count: usize,
    pub total: u64,
}

impl Share {
    /// `None`: no file, such as a text or a link, or an offer that breaks a rule.
    pub(crate) fn read(packet: &Packet, ports: &RangeInclusive<u16>) -> Option<Self> {
        let body = &packet.body;
        let name = body["filename"].as_str()?;
        let port = &packet.transfer["port"];
        // KDE Connect 25.12.3 says neither for an empty file.
        let size = match &packet.size {
            Value::Null if port.is_null() => 0,
            size => number(size)?,
        };
        let port = match number(port) {
            Some(port) => Some(port.try_into().ok().filter(|port| ports.contains(port))?),
            None if size == 0 && port.is_null() => None,
            None => return None,
        };
        if packet.kind != SHARE || check(name).is_err() || name.contains('/') {
            return None;
        }
        // Without both numbers a file stands for itself.
        let claims = (&body["numberOfFiles"], &body["totalPayloadSize"]);
        let (count, total) = if claims.0.is_null() || claims.1.is_null() {
            (1, size)
        } else {
            (number(claims.0)?.try_into().ok()?, number(claims.1)?)
        };
        ((1..=MAX_FILES).contains(&count) && total >= size).then(|| Self {
            name: name.into(),
            size,
            port,
            count,
            total,
        })
    }
}

fn line(kind: &str, body: &Value) -> String {
    format!("{}\n", json!({ "id": 0, "type": kind, "body": body }))
}

/// What both screens show: from both public keys, the larger first, and the
/// time of the request in seconds. Seen with KDE Connect 25.12.3 on Linux and
/// 1.37.8 on Android (#564). The reference only says "alphabetical order".
pub(crate) fn code(a: &[u8], b: &[u8], timestamp: u64) -> String {
    let (larger, smaller) = if a > b { (a, b) } else { (b, a) };
    let mut hash = Sha256::new();
    hash.update(larger);
    hash.update(smaller);
    hash.update(timestamp.to_string());
    data_encoding::HEXUPPER.encode(&hash.finalize()[..4])
}

/// Reads lines of a bounded length.
#[derive(Default)]
pub(crate) struct Lines {
    buf: Vec<u8>,
    /// How much of it has no end of line.
    seen: usize,
}

impl Lines {
    /// The next line. `None` at the end. May be dropped and called again.
    pub(crate) async fn next(
        &mut self,
        from: &mut (impl AsyncRead + Unpin),
        most: usize,
    ) -> Result<Option<Vec<u8>>, Error> {
        loop {
            let end = self.buf[self.seen..].iter().position(|b| *b == b'\n');
            if let Some(end) = end.map(|end| end + self.seen)
                && end <= most
            {
                let rest = self.buf.split_off(end + 1);
                let mut line = std::mem::replace(&mut self.buf, rest);
                line.pop();
                self.seen = 0;
                return Ok(Some(line));
            }
            self.seen = self.buf.len();
            if self.seen > most {
                return Err(Error::Unreadable);
            }
            self.buf.reserve(4096);
            let read = from.read_buf(&mut self.buf).await;
            if read.map_err(|_| Error::Network)? == 0 {
                return Ok(None);
            }
        }
    }

    /// Whether everything that came was used.
    pub(crate) fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Made with `printf 'bbaaa1700000000' | sha256sum`.
    #[test]
    fn the_code_has_the_larger_key_first_whoever_asks() {
        assert_eq!(code(b"aaa", b"bb", 1_700_000_000), "EBDDEE33");
        assert_eq!(code(b"bb", b"aaa", 1_700_000_000), "EBDDEE33");
        // Bytes are compared unsigned.
        assert_eq!(code(b"\xff", b"\x01", 7), "9EC74F3B");
        assert_eq!(code(b"\x01", b"\xff", 7), "9EC74F3B");
    }

    fn claim(change: impl FnOnce(&mut Value)) -> Option<Claim> {
        let mut packet = json!({ "type": IDENTITY, "body": {
            "deviceId": "a".repeat(32), "protocolVersion": 8, "tcpPort": 1716,
            "deviceName": "My \u{202e}<b>phone</b>", "deviceType": "phone" }});
        change(&mut packet);
        Claim::read(packet.to_string().as_bytes())
    }

    #[test]
    fn an_identity_is_read_and_its_name_cleaned() {
        let read = claim(|_| ()).unwrap();
        assert_eq!(read.profile.name, "My bphone/b");
        assert_eq!((read.port, read.version), (Some(1716), 8));
        assert!(claim(|p| p["body"]["protocolVersion"] = "8".into()).is_some());
        let long = claim(|p| p["body"]["deviceName"] = "n".repeat(99).into());
        assert_eq!(long.unwrap().profile.name.len(), NAME);
        let none = claim(|p| p["body"]["deviceName"] = ":::".into()).unwrap();
        assert_eq!(none.profile.name, none.id[..8]);
    }

    #[test]
    fn a_wrong_identity_is_refused() {
        assert!(claim(|p| p["type"] = PAIR.into()).is_none());
        for version in [json!(7), json!("7"), json!(-8), json!(8.5), Value::Null] {
            assert!(claim(|p| p["body"]["protocolVersion"] = version).is_none());
        }
        for id in ["", "short", &"a".repeat(39), &"../".repeat(11)] {
            assert!(claim(|p| p["body"]["deviceId"] = id.into()).is_none());
        }
        assert!(claim(|p| p["body"] = json!([1])).is_none());
        assert!(Claim::read(b"{").is_none());
        assert!(Claim::read(&[b'['; 9000]).is_none());
        let port = claim(|p| p["body"]["tcpPort"] = 70000.into());
        assert_eq!(port.unwrap().port, None);
    }

    #[test]
    fn a_target_is_left_out_or_right() {
        let me = "b".repeat(32);
        let target = |id: Value, version: Value| {
            let read = claim(|p| {
                p["body"]["targetDeviceId"] = id;
                p["body"]["targetProtocolVersion"] = version;
            });
            read.unwrap().is_for(&me)
        };
        assert!(claim(|_| ()).unwrap().is_for(&me));
        assert!(target(me.clone().into(), 8.into()));
        assert!(target(me.clone().into(), "8".into()), "as Android says it");
        assert!(!target("c".repeat(32).into(), 8.into()));
        assert!(!target(5.into(), 8.into()));
        assert!(!target(me.clone().into(), 7.into()));
        assert!(!target(me.clone().into(), json!({})));
    }

    #[test]
    fn only_file_sharing_is_offered() {
        let me = Profile {
            name: "<>".into(),
            kind: DeviceKind::Cli,
        };
        let packet = Packet::read(identity("x", &me, None, None).as_bytes()).unwrap();
        for field in ["incomingCapabilities", "outgoingCapabilities"] {
            assert_eq!(packet.body[field], json!(["kdeconnect.share.request"]));
        }
        assert_eq!(packet.body["deviceName"], "PeerDrop");
    }

    fn offer(change: impl FnOnce(&mut Value)) -> Option<Share> {
        let mut packet = serde_json::from_str(&share("a.txt", 5, Some(1739), 2, 9)).unwrap();
        change(&mut packet);
        let packet = Packet::read(packet.to_string().as_bytes()).unwrap();
        Share::read(&packet, &crate::PORTS)
    }

    #[test]
    fn a_file_is_read() {
        let read = offer(|_| ()).unwrap();
        assert_eq!((read.name.as_str(), read.size), ("a.txt", 5));
        assert_eq!((read.port, read.count, read.total), (Some(1739), 2, 9));
        let text = offer(|p| {
            p["payloadSize"] = "5".into();
            p["body"]["numberOfFiles"] = "2".into();
        });
        assert_eq!(text, Some(read));
        for claim in ["numberOfFiles", "totalPayloadSize"] {
            let alone = offer(|p| p["body"][claim] = Value::Null).unwrap();
            assert_eq!((alone.count, alone.total), (1, 5));
        }
        let empty = offer(|p| {
            p["payloadSize"] = 0.into();
            p["payloadTransferInfo"] = Value::Null;
        });
        assert_eq!(empty.unwrap().port, None);
        let bare = offer(|p| {
            let packet = p.as_object_mut().unwrap();
            packet.remove("payloadSize");
            packet.remove("payloadTransferInfo");
        });
        let bare = bare.unwrap();
        assert_eq!((bare.size, bare.port), (0, None));
    }

    #[test]
    fn a_wrong_file_is_refused() {
        for name in [
            "", ".", "..", "../a", "a/b", "/a", "a\\b", "C:a", "a\nb", "a\0",
        ] {
            assert!(offer(|p| p["body"]["filename"] = name.into()).is_none());
        }
        assert!(offer(|p| p["body"]["filename"] = "a".repeat(1025).into()).is_none());
        for size in [json!(-1), json!(1.5), json!("x"), Value::Null, json!(10)] {
            assert!(offer(|p| p["payloadSize"] = size).is_none());
        }
        for port in [
            json!(22),
            json!(1715),
            json!(1765),
            json!(67_275),
            Value::Null,
        ] {
            assert!(offer(|p| p["payloadTransferInfo"]["port"] = port).is_none());
        }
        for count in [json!(0), json!(-1), json!(MAX_FILES + 1), json!("two")] {
            assert!(offer(|p| p["body"]["numberOfFiles"] = count).is_none());
        }
        for total in [json!(4), json!(-1), json!("x")] {
            assert!(offer(|p| p["body"]["totalPayloadSize"] = total).is_none());
        }
        // A text and a link have no file name.
        let text = |p: &mut Value| p["body"] = json!({ "text": "hello", "url": "http://a" });
        assert!(offer(text).is_none());
    }

    #[tokio::test]
    async fn lines_are_bounded_and_kept_apart() {
        let mut lines = Lines::default();
        let mut from = &b"one\n\ntwo\nrest"[..];
        for wanted in ["one", "", "two"] {
            let line = lines.next(&mut from, 4).await.unwrap().unwrap();
            assert_eq!(line, wanted.as_bytes());
        }
        assert!(!lines.is_empty());
        assert_eq!(lines.next(&mut from, 4).await, Ok(None));
        for long in [&b"12345"[..], b"12345\n"] {
            let read = Lines::default().next(&mut &*long, 4).await;
            assert_eq!(read, Err(Error::Unreadable));
        }
    }
}
