//! What every control message shares (§3): frames, JSON rules, deadlines and
//! close codes. Pure: nothing here does I/O.

use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use bytes::{Buf, BytesMut};
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, Error as _, IntoDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::message::Extension;
use super::{Limits, Message};
use crate::wire::WireError;

/// For data that should arrive but does not (§3.4).
pub(crate) fn data_deadline() -> Duration {
    // Only debug builds listen: a released peer always waits the full time.
    #[cfg(debug_assertions)]
    if let Ok(quick) = std::env::var("PEERDROP_TEST_SILENCE") {
        return Duration::from_secs(quick.parse().expect("PEERDROP_TEST_SILENCE is in seconds"));
    }
    Duration::from_secs(60)
}
/// For the other side to hash bytes that are there already.
pub(crate) const HASHING: Duration = Duration::from_secs(5 * 60);
/// Without a change in any item.
pub(crate) const NO_CHANGE: Duration = Duration::from_secs(10 * 60);

/// What ends a connection, a stream, or the other side's stream (§3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Close {
    Done = 0,
    ProtocolError = 1,
}

impl From<Close> for iroh::endpoint::VarInt {
    fn from(code: Close) -> Self {
        (code as u32).into()
    }
}

/// The largest frames that are legal now (§3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameLimits {
    /// `offer`, `accept`, `complete` and `delivery_status`.
    pub list: usize,
    /// Everything else.
    pub control: usize,
}

/// Until both `hello`s are over.
pub const GREETING: FrameLimits = FrameLimits {
    list: 4096,
    control: 4096,
};

impl FrameLimits {
    /// Once both `hello`s said their limits.
    #[must_use]
    pub fn of(effective: &Limits) -> Self {
        Self {
            list: effective.max_list_bytes as usize,
            control: effective.max_control_bytes as usize,
        }
    }

    /// While no message with a list is a legal next one.
    #[must_use]
    pub fn without_lists(self) -> Self {
        Self {
            list: self.control,
            ..self
        }
    }

    fn for_message(self, message: &Message) -> usize {
        if message.is_list() {
            self.list
        } else {
            self.control
        }
    }
}

impl Message {
    /// The message as a frame, if it keeps to `limits`.
    pub fn frame(&self, limits: FrameLimits) -> Result<Vec<u8>, WireError> {
        let mut frame = vec![0; 4];
        let written = match self {
            Self::Extension(extension) if extension.body.contains_key("type") => {
                return Err(WireError::Malformed);
            }
            Self::Extension(extension) => serde_json::to_writer(&mut frame, &Tagged(extension)),
            message => serde_json::to_writer(&mut frame, message),
        };
        written.map_err(|_| WireError::Malformed)?;
        let len = frame.len() - 4;
        if len > limits.for_message(self) {
            return Err(WireError::TooLong(len));
        }
        frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
        Ok(frame)
    }

    pub fn parse(json: &[u8]) -> Result<Self, WireError> {
        let read = serde_json::from_slice::<Object<Self>>(json).map(|read| read.0);
        // A type that no variant knows may be an app's own (§11.7): `valid`
        // says whether, and `Control` whether it was negotiated.
        let read = read.or_else(|_| Extension::read(json).map(Message::Extension).ok_or(()));
        let message = read.map_err(|()| WireError::Malformed)?;
        if message.valid() {
            Ok(message)
        } else {
            Err(WireError::Malformed)
        }
    }
}

/// Cuts a control stream's bytes into messages, however they arrive.
#[derive(Debug, Default)]
pub struct Frames {
    buf: BytesMut,
}

impl Frames {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message. A frame over the limit fails as soon as its
    /// length is known, before its bytes are kept.
    pub fn next(&mut self, limits: FrameLimits) -> Result<Option<Message>, WireError> {
        let Some(len) = self.buf.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*len) as usize;
        if len > limits.list.max(limits.control) {
            return Err(WireError::TooLong(len));
        }
        let Some(end) = len.checked_add(4) else {
            return Err(WireError::TooLong(len));
        };
        let Some(json) = self.buf.get(4..end) else {
            return Ok(None);
        };
        let message = Message::parse(json)?;
        if len > limits.for_message(&message) {
            return Err(WireError::TooLong(len));
        }
        self.buf.advance(end);
        Ok(Some(message))
    }

    /// Whether what came so far ends between two frames.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// An app's message as it is written: its `type`, then its fields.
struct Tagged<'a>(&'a Extension);

impl serde::Serialize for Tagged<'_> {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = to.serialize_map(Some(1 + self.0.body.len()))?;
        map.serialize_entry("type", &self.0.kind)?;
        for (name, value) in &self.0.body {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

/// The fields of a JSON object, each named once (§3.2).
pub(crate) struct Fields(pub(crate) serde_json::Map<String, serde_json::Value>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Once;
        impl<'de> Visitor<'de> for Once {
            type Value = Fields;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some((name, value)) = map.next_entry::<String, serde_json::Value>()? {
                    if fields.insert(name, value).is_some() {
                        return Err(A::Error::custom("a field given twice"));
                    }
                }
                Ok(Fields(fields))
            }
        }
        from.deserialize_map(Once)
    }
}

/// A JSON object. serde also reads a struct from a list of its fields, which
/// no message may be.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        from.deserialize_map(Fields(PhantomData))
    }
}

pub(crate) fn object<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Object::deserialize(from).map(|object| object.0)
}

pub(crate) fn optional_object<'de, D, T>(from: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<Object<T>>::deserialize(from).map(|object| object.map(|o| o.0))
}

pub(crate) fn objects<'de, D, T>(from: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let all = Vec::<Object<T>>::deserialize(from)?;
    Ok(all.into_iter().map(|object| object.0).collect())
}

pub(crate) fn optional_objects<'de, D, T>(from: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let all = Option::<Vec<Object<T>>>::deserialize(from)?;
    Ok(all.map(|all| all.into_iter().map(|object| object.0).collect()))
}

/// A code: an unknown one of the right form reads as the fallback of `T`, its
/// `#[serde(other)]` (§3.2, rule 8).
pub(crate) fn code<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    T::deserialize(code_text(from)?.into_deserializer())
}

pub(crate) fn code_text<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    let text = String::deserialize(from)?;
    let part = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=64).contains(&text.len()) && text.bytes().all(part) {
        Ok(text)
    } else {
        Err(D::Error::custom("not a code"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::v2::{Cancel, CancelReason, Offer};

    #[test]
    fn frames_parse_split_and_back_to_back_messages() {
        let limits = FrameLimits::of(&Limits::OURS);
        let m1 = Message::Probe;
        let m2 = Message::Cancel(Cancel::new("t1", CancelReason::UserCancelled));
        let m3 = Message::Probe;
        let mut wire = m1.frame(limits).unwrap();
        wire.extend_from_slice(&m2.frame(limits).unwrap());
        wire.extend_from_slice(&m3.frame(limits).unwrap());

        // Feed byte-by-byte and verify every split boundary.
        let mut frames = Frames::default();
        let mut decoded = Vec::new();
        for &byte in &wire {
            frames.push(&[byte]);
            while let Some(msg) = frames.next(limits).unwrap() {
                decoded.push(msg);
            }
        }
        assert!(frames.is_empty());
        assert_eq!(decoded, vec![m1.clone(), m2.clone(), m3.clone()]);

        // Feed all back-to-back at once and verify O(1) advancing drains cleanly.
        let mut frames = Frames::default();
        frames.push(&wire);
        let mut decoded = Vec::new();
        while let Some(msg) = frames.next(limits).unwrap() {
            decoded.push(msg);
        }
        assert!(frames.is_empty());
        assert_eq!(decoded, vec![m1, m2, m3]);
    }

    #[test]
    fn frames_reject_oversized_header_and_control_exceeding_control_limit() {
        let limits = FrameLimits {
            list: 1024,
            control: 32,
        };
        // Length prefix exceeds max(list, control) before payload arrives.
        let mut frames = Frames::default();
        frames.push(&(1025u32).to_be_bytes());
        assert_eq!(frames.next(limits), Err(WireError::TooLong(1025)));

        // Non-list message within `list` limit but over `control` limit fails once parsed.
        let cancel = Message::Cancel(Cancel::new("transfer-with-long-id", CancelReason::Timeout));
        let raw = cancel.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        let payload_len = raw.len() - 4;
        assert!(payload_len > limits.control && payload_len <= limits.list);
        let mut frames = Frames::default();
        frames.push(&raw);
        assert_eq!(frames.next(limits), Err(WireError::TooLong(payload_len)));

        // List message within `list` limit succeeds even though it exceeds `control`.
        let item: crate::v2::Item =
            serde_json::from_value(serde_json::json!({"id":"1","kind":"dir","path":"a"})).unwrap();
        let offer = Message::Offer(Offer::new("t".into(), None, vec![item]));
        let raw = offer.frame(limits).unwrap();
        let mut frames = Frames::default();
        frames.push(&raw);
        assert_eq!(frames.next(limits).unwrap(), Some(offer));
        assert!(frames.is_empty());
    }
}
