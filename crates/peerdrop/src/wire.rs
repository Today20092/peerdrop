//! The bytes on the wire (spec §3.1 to §3.3): control messages, their frames
//! and the header of a data stream. Pure: nothing here does I/O.

use serde::{Deserialize, Serialize};

use crate::path;

/// The major version, as `protocol` names it (§2.3).
pub const PROTOCOL: u32 = 1;
/// The most a control message may hold, but for the lists below (§3.1).
pub const MAX_CONTROL_MESSAGE: usize = 64 * 1024;
/// The most an `offer`, `accept`, `complete` or `delivery_status` may hold.
pub const MAX_LIST_MESSAGE: usize = 2 * 1024 * 1024;
/// The most items one offer may hold.
pub const MAX_ITEMS: usize = 10_000;
/// The most an inline text may hold.
pub const MAX_TEXT: usize = 64 * 1024;
/// The largest integer every JSON parser reads exactly (2^53 - 1).
pub const MAX_INTEGER: u64 = (1 << 53) - 1;

/// The optional features of §2.2 this crate implements.
pub mod capability {
    pub const RESUME: &str = "resume";
    pub const FETCH: &str = "fetch";
    pub const TOKEN: &str = "token";
    pub const DELIVERY: &str = "delivery";
    pub const TEXT: &str = "text";
    pub const ALL: [&str; 5] = [TEXT, RESUME, FETCH, TOKEN, DELIVERY];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("a message of {0} bytes is over the limit")]
    TooLong(usize),
    #[error("a message is not valid")]
    Malformed,
    #[error("a message has a type this version does not know")]
    UnknownType,
    #[error("a data stream has a bad header")]
    BadHeader,
}

/// What kind of device a peer says it is. Display only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Desktop,
    Phone,
    Tablet,
    Web,
    Cli,
    Service,
    #[default]
    #[serde(other)]
    Other,
}

/// How a peer describes itself. Never proof of who it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub app: String,
    pub device_name: String,
    pub device_kind: DeviceKind,
}

impl Profile {
    /// The names without control and invisible characters, cut to 64 characters.
    #[must_use]
    pub fn cleaned(&self) -> Self {
        Self {
            app: path::clean_text(&self.app),
            device_name: path::clean_text(&self.device_name),
            device_kind: self.device_kind,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    /// These three are left out by an acceptor that does not show itself to
    /// this peer (§3.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<DeviceKind>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
}

impl Hello {
    #[must_use]
    pub fn new(profile: Option<Profile>, capabilities: &[&str], challenge: Option<String>) -> Self {
        Self {
            protocol: PROTOCOL,
            device_kind: profile.as_ref().map(|p| p.device_kind),
            app: profile.as_ref().map(|p| p.app.clone()),
            device_name: profile.map(|p| p.device_name),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            challenge,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Auth {
    pub token_id: String,
    pub mac: String,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Auth({})", self.token_id)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    File,
    Dir,
    Text,
    /// A link of v2's `x-symlink` (§11.4). A v1 message carries it as a kind
    /// that v1 leaves out, and never reads one.
    #[serde(rename = "x-symlink", skip_deserializing)]
    Link,
    /// A kind this version does not know: left out of `accept` (§2.3).
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: ItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Give the file execute bits: v2's `x-exec-mode`, where the receiver
    /// allows it (§11.4). Never in a v1 message.
    #[serde(skip)]
    pub exec: bool,
    /// The target of a [`ItemKind::Link`], checked (§11.4). Never in a v1
    /// message.
    #[serde(skip)]
    pub link: Option<String>,
    /// What the sender's person suggests for this short text: v2's
    /// `x-text-intent`, where the receiver allows it (§11.10). Ask
    /// [`text_action`](Self::text_action) before showing a button. Never in a
    /// v1 message.
    #[serde(skip)]
    pub text_intent: Option<crate::v2::TextIntent>,
}

impl Item {
    /// The fields a retry must repeat (§3.7), as one digest. `blake3` is
    /// compared apart, as only some offers give it.
    #[must_use]
    pub fn identity(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"peerdrop/item/v1\0");
        let kind = match self.kind {
            ItemKind::File => "file",
            ItemKind::Dir => "dir",
            ItemKind::Text => "text",
            ItemKind::Link => "x-symlink",
            ItemKind::Unknown => "unknown",
        };
        let size = self.size.map(|n| n.to_string());
        let modified = self.modified_ms.map(|n| n.to_string());
        for field in [
            Some(self.id.as_str()),
            Some(kind),
            self.path.as_deref(),
            size.as_deref(),
            modified.as_deref(),
            self.text.as_deref(),
        ] {
            hasher.update(&[u8::from(field.is_some())]);
            let field = field.unwrap_or_default().as_bytes();
            hasher.update(&(field.len() as u64).to_be_bytes());
            hasher.update(field);
        }
        hasher.finalize().to_hex().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub protocol: u32,
    pub transfer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    pub items: Vec<Item>,
}

impl Offer {
    /// The delivery this attempt is for: its own id when it names none (§3.2).
    #[must_use]
    pub fn delivery(&self) -> &str {
        self.delivery_id.as_deref().unwrap_or(&self.transfer_id)
    }

    /// Whether the offer keeps the field rules of §3.2. Paths are judged one
    /// by one instead (`path::check`), so one bad name does not sink the rest.
    pub fn check(&self) -> Result<(), WireError> {
        let mut ids = std::collections::HashSet::new();
        let unique = self.items.iter().all(|i| ids.insert(i.id.as_str()));
        let item = |item: &Item| {
            let number = |n: Option<u64>| n.is_none_or(|n| n <= MAX_INTEGER);
            valid_id(&item.id)
                && number(item.size)
                && number(item.modified_ms)
                && item.blake3.as_deref().is_none_or(valid_digest)
                && match item.kind {
                    ItemKind::File | ItemKind::Dir => item.path.is_some(),
                    ItemKind::Text => item.text.as_ref().is_some_and(|t| t.len() <= MAX_TEXT),
                    ItemKind::Link | ItemKind::Unknown => true,
                }
        };
        let valid = valid_id(&self.transfer_id)
            && valid_id(self.delivery())
            && !self.items.is_empty()
            && self.items.len() <= MAX_ITEMS
            && unique
            && self.items.iter().all(item);
        valid.then_some(()).ok_or(WireError::Malformed)
    }
}

/// One item the receiver wants, and where its bytes start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_blake3: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclineReason {
    UserDeclined,
    Unauthorized,
    TokenInvalid,
    TokenExpired,
    TokenUsedUp,
    DeliveryConflict,
    Busy,
    TooLarge,
    StorageFull,
    Unsupported,
    /// Only v2 has this and the next two: v1 reads them as `Internal`.
    #[serde(skip_deserializing)]
    ManifestInvalid,
    #[serde(skip_deserializing)]
    RoutePolicy,
    /// The time to answer is over, and no person said yes or no. Only v2 has
    /// it: over v1 a peer says and hears [`UserDeclined`](Self::UserDeclined).
    #[serde(skip_deserializing)]
    NoAnswer,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    Internal,
}

impl DeclineReason {
    /// v1 is frozen, and has no word for `no_answer`.
    pub(crate) fn over_v1(self) -> Self {
        match self {
            Self::NoAnswer => Self::UserDeclined,
            reason => reason,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    NotReceived,
    HashMismatch,
    StorageFull,
    TooLarge,
    /// Also what a reason this version does not know reads as.
    #[serde(other)]
    NotSaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Saved,
    Received,
    Skipped,
    Cancelled,
    /// Stopped, and what arrived was kept. Only v2 has it (v2 §6.8).
    Paused,
    /// Also what a status this version does not know reads as.
    #[serde(other)]
    Failed,
}

/// How one item ended, as the receiver says it (§3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemResult {
    pub id: String,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<FailReason>,
}

impl ItemResult {
    #[must_use]
    pub fn new(id: &str, status: Status) -> Self {
        Self {
            id: id.to_owned(),
            status,
            reason: None,
        }
    }

    #[must_use]
    pub fn failed(id: &str, reason: FailReason) -> Self {
        Self {
            id: id.to_owned(),
            status: Status::Failed,
            reason: Some(reason),
        }
    }

    /// Whether the item is there for good: never asked for or saved again.
    #[must_use]
    pub fn arrived(&self) -> bool {
        matches!(self.status, Status::Saved | Status::Received)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Ended,
    Active,
    /// Also what a state this version does not know reads as.
    #[serde(other)]
    Unknown,
}

/// Every message of the control stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Probe,
    Profile {
        protocol: u32,
        #[serde(flatten)]
        profile: Profile,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    Refused {
        reason: String,
    },
    Hello(Hello),
    Offer(Offer),
    Accept {
        transfer_id: String,
        items: Vec<AcceptItem>,
    },
    Decline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transfer_id: Option<String>,
        reason: DeclineReason,
    },
    Fetch {
        protocol: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth: Option<Auth>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery_id: Option<String>,
    },
    Progress {
        transfer_id: String,
        bytes_done: u64,
    },
    Cancel {
        transfer_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Complete {
        transfer_id: String,
        items: Vec<ItemResult>,
    },
    DeliveryCheck {
        delivery_id: String,
    },
    DeliveryStatus {
        delivery_id: String,
        state: DeliveryState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        items: Option<Vec<ItemResult>>,
    },
}

const TYPES: [&str; 13] = [
    "probe",
    "profile",
    "refused",
    "hello",
    "offer",
    "accept",
    "decline",
    "fetch",
    "progress",
    "cancel",
    "complete",
    "delivery_check",
    "delivery_status",
];

impl Message {
    /// The message as a frame: its length, then its JSON (§3.1).
    pub fn frame(&self) -> Result<Vec<u8>, WireError> {
        let mut frame = vec![0; 4];
        serde_json::to_writer(&mut frame, self).map_err(|_| WireError::Malformed)?;
        let len = frame.len() - 4;
        if len > self.limit() {
            return Err(WireError::TooLong(len));
        }
        frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
        Ok(frame)
    }

    /// The most this message may hold.
    fn limit(&self) -> usize {
        match self {
            Self::Offer(_)
            | Self::Accept { .. }
            | Self::Complete { .. }
            | Self::DeliveryStatus { .. } => MAX_LIST_MESSAGE,
            _ => MAX_CONTROL_MESSAGE,
        }
    }

    /// Whether the ids outside an offer keep the rule of §3.1;
    /// [`Offer::check`] sees to its own.
    fn ids_valid(&self) -> bool {
        match self {
            Self::Accept { transfer_id, .. }
            | Self::Complete { transfer_id, .. }
            | Self::Cancel { transfer_id, .. } => valid_id(transfer_id),
            Self::Decline { transfer_id, .. } => transfer_id.as_deref().is_none_or(valid_id),
            Self::Fetch { delivery_id, .. } => delivery_id.as_deref().is_none_or(valid_id),
            Self::DeliveryCheck { delivery_id } | Self::DeliveryStatus { delivery_id, .. } => {
                valid_id(delivery_id)
            }
            _ => true,
        }
    }

    pub fn parse(json: &[u8]) -> Result<Self, WireError> {
        match serde_json::from_slice::<Self>(json) {
            Ok(message) if json.len() > message.limit() => Err(WireError::TooLong(json.len())),
            Ok(message) if message.ids_valid() => Ok(message),
            Ok(_) => Err(WireError::Malformed),
            Err(_) => Err(unknown_type(json)),
        }
    }
}

/// Why `json` did not parse: a type from a later version, or just wrong.
fn unknown_type(json: &[u8]) -> WireError {
    #[derive(Deserialize)]
    struct Tag {
        r#type: String,
    }
    match serde_json::from_slice::<Tag>(json) {
        Ok(tag) if !TYPES.contains(&tag.r#type.as_str()) => WireError::UnknownType,
        _ => WireError::Malformed,
    }
}

/// Cuts the control stream's bytes into messages, however they arrive.
#[derive(Debug, Default)]
pub struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message. A frame over `limit` fails as soon as its
    /// length is known, before its bytes are kept.
    pub fn next(&mut self, limit: usize) -> Result<Option<Message>, WireError> {
        let Some(len) = self.buf.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*len) as usize;
        if len > limit {
            return Err(WireError::TooLong(len));
        }
        let Some(json) = self.buf.get(4..4 + len) else {
            return Ok(None);
        };
        let message = Message::parse(json)?;
        self.buf.drain(..4 + len);
        Ok(Some(message))
    }

    /// Whether the stream ended inside a frame.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// 1 to 64 ASCII letters, digits, `-` or `_`: every id on the wire.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 64 lowercase hex characters.
#[must_use]
pub fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

const MAGIC: &[u8; 4] = b"PDD1";
/// What `body_len` says for a stream whose length nobody knows yet.
const UNKNOWN_LENGTH: u64 = u64::MAX;
/// The longest header: magic, flags, two ids of 64 bytes with their lengths,
/// offset and body length.
pub const MAX_HEADER: usize = 4 + 1 + 2 * (2 + 64) + 8 + 8;
/// The whole file's BLAKE3 digest, after its bytes.
pub const TRAILER: usize = 32;

/// The start of a data stream (§3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataHeader {
    pub transfer_id: String,
    pub item_id: String,
    pub offset: u64,
    /// `None` for a source of unknown length.
    pub body_len: Option<u64>,
}

impl DataHeader {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_HEADER);
        out.extend_from_slice(MAGIC);
        out.push(0);
        for id in [&self.transfer_id, &self.item_id] {
            out.extend_from_slice(&(id.len() as u16).to_be_bytes());
            out.extend_from_slice(id.as_bytes());
        }
        out.extend_from_slice(&self.offset.to_be_bytes());
        out.extend_from_slice(&self.body_len.unwrap_or(UNKNOWN_LENGTH).to_be_bytes());
        out
    }

    /// The header `bytes` start with and its length, or `None` while more
    /// bytes are needed.
    pub fn parse(bytes: &[u8]) -> Result<Option<(Self, usize)>, WireError> {
        let seen = bytes.len().min(4);
        if bytes[..seen] != MAGIC[..seen] || bytes.get(4).is_some_and(|flags| *flags != 0) {
            return Err(WireError::BadHeader);
        }
        let mut at = 5;
        let mut id = || -> Result<Option<String>, WireError> {
            let Some(len) = bytes.get(at..at + 2) else {
                return Ok(None);
            };
            let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
            if !(1..=64).contains(&len) {
                return Err(WireError::BadHeader);
            }
            let Some(id) = bytes.get(at + 2..at + 2 + len) else {
                return Ok(None);
            };
            at += 2 + len;
            let id = std::str::from_utf8(id).map_err(|_| WireError::BadHeader)?;
            if !valid_id(id) {
                return Err(WireError::BadHeader);
            }
            Ok(Some(id.to_owned()))
        };
        let Some(transfer_id) = id()? else {
            return Ok(None);
        };
        let Some(item_id) = id()? else {
            return Ok(None);
        };
        let Some(numbers) = bytes.get(at..at + 16) else {
            return Ok(None);
        };
        let number = |from: usize| {
            let mut eight = [0; 8];
            eight.copy_from_slice(&numbers[from..from + 8]);
            u64::from_be_bytes(eight)
        };
        let header = Self {
            transfer_id,
            item_id,
            offset: number(0),
            body_len: Some(number(8)).filter(|len| *len != UNKNOWN_LENGTH),
        };
        Ok(Some((header, at + 16)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_written_as_a_kind_v1_leaves_out_and_never_read() {
        let link = Item {
            id: "1".into(),
            kind: ItemKind::Link,
            path: Some("l".into()),
            link: Some("a".into()),
            ..Item::default()
        };
        let text = serde_json::to_string(&link).unwrap();
        assert!(text.contains(r#""kind":"x-symlink""#), "{text}");
        let read: Item = serde_json::from_str(&text).unwrap();
        assert_eq!((read.kind, read.link), (ItemKind::Unknown, None));
    }

    fn offer(items: Vec<Item>) -> Offer {
        Offer {
            protocol: PROTOCOL,
            transfer_id: "t1".into(),
            delivery_id: None,
            sender: None,
            auth: None,
            items,
        }
    }

    fn file(id: &str) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::File,
            path: Some("a.txt".into()),
            size: Some(3),
            ..Item::default()
        }
    }

    #[test]
    fn frames_come_out_whole_however_they_arrive() {
        let first = Message::Probe.frame().unwrap();
        let second = Message::Offer(offer(vec![file("1")])).frame().unwrap();
        let mut frames = Frames::default();
        let mut got = Vec::new();
        for byte in first.iter().chain(&second) {
            frames.push(&[*byte]);
            got.extend(frames.next(MAX_LIST_MESSAGE).unwrap());
        }
        assert_eq!(
            got,
            [Message::Probe, Message::Offer(offer(vec![file("1")]))]
        );
        assert!(frames.is_empty());
    }

    #[test]
    fn a_long_frame_fails_on_its_length_alone() {
        let mut frames = Frames::default();
        frames.push(&65_537u32.to_be_bytes());
        assert_eq!(
            frames.next(MAX_CONTROL_MESSAGE),
            Err(WireError::TooLong(65_537))
        );
    }

    #[test]
    fn a_full_offer_and_its_longest_answers_fit() {
        let digest = "a".repeat(64);
        let id = |n: usize| format!("{n:0>64}");
        let accept = Message::Accept {
            transfer_id: id(0),
            items: (0..MAX_ITEMS)
                .map(|n| AcceptItem {
                    id: id(n),
                    offset: Some(MAX_INTEGER),
                    prefix_blake3: Some(digest.clone()),
                })
                .collect(),
        };
        assert!(accept.frame().is_ok());
        let items = (0..MAX_ITEMS)
            .map(|n| ItemResult::failed(&id(n), FailReason::HashMismatch))
            .collect();
        let complete = Message::Complete {
            transfer_id: id(0),
            items,
        };
        assert!(complete.frame().is_ok());
        let items = (0..MAX_ITEMS)
            .map(|n| Item {
                modified_ms: Some(1_797_080_000_000),
                path: Some(format!("folder/with/a/usual/depth/picture-{n}.jpg")),
                ..file(&n.to_string())
            })
            .collect();
        assert!(Message::Offer(offer(items)).frame().is_ok());
    }

    #[test]
    fn offers_that_break_the_field_rules_are_refused() {
        assert!(offer(vec![file("1")]).check().is_ok());
        assert!(offer(vec![]).check().is_err(), "no items");
        assert!(
            offer(vec![file("1"), file("1")]).check().is_err(),
            "same id"
        );
        assert!(offer(vec![file("a/b")]).check().is_err(), "bad id");
        let huge = Item {
            size: Some(MAX_INTEGER + 1),
            ..file("1")
        };
        assert!(offer(vec![huge]).check().is_err(), "size past 2^53");
        let many = (0..=MAX_ITEMS).map(|n| file(&n.to_string())).collect();
        assert!(offer(many).check().is_err(), "too many");
    }

    #[test]
    fn a_header_parses_from_any_prefix_and_rejects_flags() {
        let header = DataHeader {
            transfer_id: "t".repeat(64),
            item_id: "i".repeat(64),
            offset: 7,
            body_len: None,
        };
        let bytes = header.encode();
        assert_eq!(bytes.len(), MAX_HEADER);
        for end in 0..bytes.len() {
            assert_eq!(DataHeader::parse(&bytes[..end]), Ok(None), "{end}");
        }
        assert_eq!(DataHeader::parse(&bytes), Ok(Some((header, bytes.len()))));
        let mut flagged = bytes.clone();
        flagged[4] = 1;
        assert_eq!(DataHeader::parse(&flagged), Err(WireError::BadHeader));
        let mut magic = bytes;
        magic[3] = b'2';
        assert_eq!(DataHeader::parse(&magic), Err(WireError::BadHeader));
    }
}
