//! §11.5 previews, `x-preview`: the two messages, and the header rules that a
//! picture passes before it is sent or shown. Nothing here decodes a picture.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::wire::{DeclineReason, Item, valid_id};

/// The most bytes of a file that is sent as its own preview.
pub const MAX_BYTES: usize = 40_960;
/// The most pixels of either side.
pub const MAX_SIDE: u64 = 8_192;
/// Width × height: 32 MiB for a decoder, at 8 bytes a pixel of 16-bit RGBA.
pub const MAX_PIXELS: u64 = 4_194_304;
/// The most ids of one request.
pub const MAX_ITEMS: usize = 8;
/// Files that one session gets read for previews, whatever their answer.
pub const PER_SESSION: usize = 64;
/// How long a read may hold one of the places to prepare a preview.
const READ_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);
/// Previews that a sender prepares at once, over all its sessions.
const AT_ONCE: usize = 2;

static PREPARING: Semaphore = Semaphore::const_new(AT_ONCE);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Format {
    Jpeg,
    Png,
    Webp,
}

/// What a header shows of a picture that passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Picture {
    pub format: Format,
    pub width: u64,
    pub height: u64,
}

/// Picks the items of a fetched offer to see previews of, before the app
/// chooses what to take (§11.5). Ids that are not in the offer are refused.
#[derive(Clone)]
pub struct Wanted(pub Arc<Pick>);

/// The ids to see, of the items that may be taken.
pub type Pick = dyn Fn(&[Item]) -> Vec<String> + Send + Sync;

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wanted")
    }
}

/// A preview as the receiver got it: the picture and its bytes, or why there
/// is none. One that failed the receiver's own check is `Internal`.
pub type Shown = Result<(Picture, Vec<u8>), DeclineReason>;

/// Receiver to file sender: pictures of these items of the offer, please.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PreviewRequest {
    pub transfer_id: String,
    pub items: Vec<String>,
}

impl PreviewRequest {
    pub(crate) fn valid(&self) -> bool {
        let mut unique = self.items.iter().enumerate();
        let unique = unique.all(|(i, id)| !self.items[..i].contains(id));
        valid_id(&self.transfer_id)
            && (1..=MAX_ITEMS).contains(&self.items.len())
            && self.items.iter().all(|id| valid_id(id))
            && unique
    }
}

/// One answer to one id of a request: the picture, or why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PreviewData {
    pub transfer_id: String,
    pub item_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u64>,
    /// Standard base64, with padding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PreviewData {
    pub(crate) fn picture(
        transfer_id: &str,
        item_id: &str,
        picture: Picture,
        bytes: &[u8],
    ) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            item_id: item_id.into(),
            format: Some(picture.format),
            width: Some(picture.width),
            height: Some(picture.height),
            data: Some(data_encoding::BASE64.encode(bytes)),
            reason: None,
        }
    }

    pub(crate) fn refusal(transfer_id: &str, item_id: &str, reason: DeclineReason) -> Self {
        let code = serde_json::to_value(reason).ok();
        Self {
            transfer_id: transfer_id.into(),
            item_id: item_id.into(),
            format: None,
            width: None,
            height: None,
            data: None,
            reason: code.and_then(|code| code.as_str().map(str::to_owned)),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        let side = |n: Option<u64>| n.is_some_and(|n| (1..=MAX_SIDE).contains(&n));
        let picture = self.reason.is_none()
            && self.format.is_some()
            && side(self.width)
            && side(self.height)
            && self.data.as_ref().is_some_and(|d| self.decode(d).is_some());
        let refusal = self.reason.as_deref().is_some_and(is_code)
            && self.format.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.data.is_none();
        valid_id(&self.transfer_id) && valid_id(&self.item_id) && (picture || refusal)
    }

    fn decode(&self, data: &str) -> Option<Vec<u8>> {
        // Checked before it is decoded: 4 characters for 3 bytes.
        if data.len() > MAX_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let bytes = data_encoding::BASE64.decode(data.as_bytes()).ok()?;
        (!bytes.is_empty() && bytes.len() <= MAX_BYTES).then_some(bytes)
    }

    /// The picture, if it is one that its header shows as the message says.
    /// Otherwise the reason, or `Internal` for a preview that fails: the
    /// receiver drops it.
    pub fn shown(&self) -> Shown {
        if let Some(code) = &self.reason {
            let code: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
                code.as_str().into_deserializer();
            let reason = DeclineReason::deserialize(code);
            return Err(reason.unwrap_or(DeclineReason::Internal));
        }
        let bytes = self.data.as_deref().and_then(|d| self.decode(d));
        let bytes = bytes.ok_or(DeclineReason::Internal)?;
        let picture = check(&bytes).map_err(|_| DeclineReason::Internal)?;
        let said = (self.format, self.width, self.height);
        if said
            != (
                Some(picture.format),
                Some(picture.width),
                Some(picture.height),
            )
        {
            return Err(DeclineReason::Internal);
        }
        Ok((picture, bytes))
    }
}

fn is_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Whether `bytes` may be a preview (§11.5): what its header shows, or why
/// not. Reads only the header, and decodes nothing.
pub fn check(bytes: &[u8]) -> Result<Picture, DeclineReason> {
    let (format, read): (Format, Reader) = if bytes.starts_with(PNG) {
        (Format::Png, png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        (Format::Jpeg, jpeg)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        (Format::Webp, webp)
    } else {
        return Err(DeclineReason::Unsupported);
    };
    let header = read(bytes).ok_or(DeclineReason::Unsupported)?;
    if header.width == 0 || header.height == 0 {
        return Err(DeclineReason::Unsupported);
    }
    let too_large = header.animated
        || header.width > MAX_SIDE
        || header.height > MAX_SIDE
        || header.width * header.height > MAX_PIXELS
        || bytes.len() > MAX_BYTES;
    if too_large {
        return Err(DeclineReason::TooLarge);
    }
    Ok(Picture {
        format,
        width: header.width,
        height: header.height,
    })
}

type Reader = fn(&[u8]) -> Option<Header>;

struct Header {
    width: u64,
    height: u64,
    animated: bool,
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn be32(bytes: &[u8], at: usize) -> Option<u64> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u64::from(u32::from_be_bytes(four.try_into().ok()?)))
}

fn le(bytes: &[u8], at: usize, len: usize) -> Option<u64> {
    let some = bytes.get(at..at.checked_add(len)?)?;
    Some(some.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b)))
}

fn png(bytes: &[u8]) -> Option<Header> {
    let rest = &bytes[PNG.len()..];
    if be32(rest, 0)? != 13 || rest.get(4..8)? != b"IHDR" {
        return None;
    }
    let (width, height) = (be32(rest, 8)?, be32(rest, 12)?);
    let mut at = 8 + 13 + 4;
    let mut animated = false;
    loop {
        let len = usize::try_from(be32(rest, at)?).ok()?;
        let kind = rest.get(at + 4..at + 8)?;
        let end = (at + 8).checked_add(len)?.checked_add(4)?;
        if end > rest.len() {
            return None;
        }
        match kind {
            b"IDAT" => break,
            b"IEND" => return None,
            b"acTL" => animated = true,
            _ => {}
        }
        at = end;
    }
    Some(Header {
        width,
        height,
        animated,
    })
}

fn jpeg(bytes: &[u8]) -> Option<Header> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        while *bytes.get(at + 1)? == 0xFF {
            at += 1;
        }
        let code = *bytes.get(at + 1)?;
        at += 2;
        if code == 0x01 || (0xD0..=0xD7).contains(&code) {
            continue;
        }
        if code == 0xDA {
            return None;
        }
        let len = usize::from(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
        if len < 2 || at + len > bytes.len() {
            return None;
        }
        if (0xC0..=0xCF).contains(&code) && ![0xC4, 0xC8, 0xCC].contains(&code) {
            // Its size, and the number of components, lie inside the segment.
            if len < 8 {
                return None;
            }
            let height = u64::from(u16::from_be_bytes(
                bytes.get(at + 3..at + 5)?.try_into().ok()?,
            ));
            let width = u64::from(u16::from_be_bytes(
                bytes.get(at + 5..at + 7)?.try_into().ok()?,
            ));
            return Some(Header {
                width,
                height,
                animated: false,
            });
        }
        at += len;
    }
}

fn webp(bytes: &[u8]) -> Option<Header> {
    let chunk = |at: usize| -> Option<(&[u8], &[u8], usize)> {
        let kind = bytes.get(at..at + 4)?;
        let len = usize::try_from(le(bytes, at + 4, 4)?).ok()?;
        let data = bytes.get(at + 8..(at + 8).checked_add(len)?)?;
        Some((kind, data, at + 8 + len + len % 2))
    };
    let (kind, data, mut next) = chunk(12)?;
    if kind != b"VP8X" {
        let (width, height) = webp_frame(kind, data)?;
        return Some(Header {
            width,
            height,
            animated: false,
        });
    }
    let mut animated = *data.first()? & 0x02 != 0;
    let (width, height) = (1 + le(data, 4, 3)?, 1 + le(data, 7, 3)?);
    // The size of the first picture in it.
    let mut inside = None;
    // A chunk that does not fit ends the walk: what came is checked.
    while let Some((kind, data, after)) = chunk(next) {
        animated |= kind == b"ANIM" || kind == b"ANMF";
        if inside.is_none() && (kind == b"VP8 " || kind == b"VP8L") {
            inside = Some(webp_frame(kind, data)?);
        }
        next = after;
    }
    // A decoder may go by the picture, not by the canvas.
    if !animated && inside != Some((width, height)) {
        return None;
    }
    Some(Header {
        width,
        height,
        animated,
    })
}

/// Width and height of a `VP8 ` or `VP8L` chunk.
fn webp_frame(kind: &[u8], data: &[u8]) -> Option<(u64, u64)> {
    match kind {
        b"VP8 " => {
            if data.get(3..6)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((le(data, 6, 2)? & 0x3FFF, le(data, 8, 2)? & 0x3FFF))
        }
        b"VP8L" => {
            if *data.first()? != 0x2F {
                return None;
            }
            let bits = le(data, 1, 4)?;
            Some((1 + (bits & 0x3FFF), 1 + (bits >> 14 & 0x3FFF)))
        }
        _ => None,
    }
}

/// What one session may still ask for.
#[derive(Debug)]
pub(crate) struct Budget {
    given: AtomicUsize,
    preparing: &'static Semaphore,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            given: AtomicUsize::new(0),
            preparing: &PREPARING,
        }
    }
}

impl Budget {
    /// The answer to `id` of `transfer_id`, from `read`, which returns at most
    /// as many bytes as it is asked for. `offered`: `None` if it is not a file
    /// of this offer; `Some(None)` if it can't be read apart from its transfer,
    /// as a stream, or has no size; else its size.
    pub(crate) async fn answer<F, R>(
        &self,
        transfer_id: &str,
        id: &str,
        offered: Option<Option<u64>>,
        read: F,
    ) -> PreviewData
    where
        F: FnOnce(usize) -> R,
        R: Future<Output = std::io::Result<Vec<u8>>>,
    {
        let refuse = |reason| PreviewData::refusal(transfer_id, id, reason);
        let Some(size) = offered else {
            return refuse(DeclineReason::Unauthorized);
        };
        let Some(size) = size else {
            return refuse(DeclineReason::Unsupported);
        };
        if self.given.load(Ordering::Relaxed) >= PER_SESSION {
            return refuse(DeclineReason::Busy);
        }
        let Ok(_preparing) = self.preparing.try_acquire() else {
            return refuse(DeclineReason::Busy);
        };
        if size > MAX_BYTES as u64 {
            return refuse(DeclineReason::TooLarge);
        }
        // Every read counts, whatever it shows.
        self.given.fetch_add(1, Ordering::Relaxed);
        // One byte more shows a file that is too long.
        let read = n0_future::time::timeout(READ_WITHIN, read(MAX_BYTES + 1)).await;
        let Ok(Ok(bytes)) = read else {
            return refuse(DeclineReason::Internal);
        };
        match check(&bytes) {
            Ok(picture) => PreviewData::picture(transfer_id, id, picture, &bytes),
            Err(reason) => refuse(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_pixel() -> Vec<u8> {
        let mut png = PNG.to_vec();
        png.extend([0, 0, 0, 13]);
        png.extend(b"IHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0");
        png.extend([0; 4]);
        png.extend([0, 0, 0, 0]);
        png.extend(b"IDAT");
        png.extend([0; 4]);
        png
    }

    /// Its own, so that tests beside it find room.
    fn budget() -> Budget {
        let room = Box::leak(Box::new(Semaphore::new(AT_ONCE)));
        Budget {
            preparing: room,
            ..Budget::default()
        }
    }

    async fn ask(budget: &Budget, offered: Option<Option<u64>>) -> PreviewData {
        let read = |_| async { Ok(one_pixel()) };
        let offered = offered.map(|size| size.or(Some(one_pixel().len() as u64)));
        budget.answer("t", "1", offered, read).await
    }

    fn reason(answer: &PreviewData) -> Option<&str> {
        answer.reason.as_deref()
    }

    #[tokio::test]
    async fn only_items_of_the_offer_are_shown() {
        let budget = budget();
        assert_eq!(reason(&ask(&budget, None).await), Some("unauthorized"));
        assert_eq!(reason(&ask(&budget, Some(Some(50))).await), None);
    }

    #[tokio::test]
    async fn an_item_without_a_size_is_not_read() {
        let read = |_| async { panic!("read") };
        let answer = budget().answer("t", "1", Some(None), read).await;
        assert_eq!(reason(&answer), Some("unsupported"));
    }

    #[tokio::test]
    async fn every_read_counts_whatever_it_shows() {
        let budget = budget();
        for _ in 0..PER_SESSION {
            let read = |_| async { Ok(b"GIF89a".to_vec()) };
            let answer = budget.answer("t", "1", Some(Some(6)), read).await;
            assert_eq!(reason(&answer), Some("unsupported"));
        }
        assert_eq!(reason(&ask(&budget, Some(None)).await), Some("busy"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_that_hangs_gives_its_place_back() {
        let budget = budget();
        for _ in 0..AT_ONCE {
            let read = |_| std::future::pending();
            let answer = budget.answer("t", "1", Some(Some(6)), read).await;
            assert_eq!(reason(&answer), Some("internal"));
        }
        assert_eq!(reason(&ask(&budget, Some(None)).await), None);
    }

    #[tokio::test]
    async fn a_file_larger_than_the_cap_is_not_read() {
        let budget = budget();
        let read = |_| async { panic!("read") };
        let big = Some(Some(MAX_BYTES as u64 + 1));
        let answer = budget.answer("t", "1", big, read).await;
        assert_eq!(reason(&answer), Some("too_large"));
    }

    #[tokio::test]
    async fn previews_wait_for_none_beyond_two_at_once() {
        static ALONE: Semaphore = Semaphore::const_new(AT_ONCE);
        let budget = Budget {
            preparing: &ALONE,
            ..Budget::default()
        };
        let held = ALONE.try_acquire_many(AT_ONCE as u32).unwrap();
        assert_eq!(reason(&ask(&budget, Some(None)).await), Some("busy"));
        drop(held);
        assert_eq!(reason(&ask(&budget, Some(None)).await), None);
    }

    #[tokio::test]
    async fn a_session_gets_so_many_and_no_more() {
        let budget = budget();
        for _ in 0..PER_SESSION {
            assert_eq!(reason(&ask(&budget, Some(None)).await), None);
        }
        assert_eq!(reason(&ask(&budget, Some(None)).await), Some("busy"));
        let refused = ask(&budget, None).await;
        assert_eq!(
            reason(&refused),
            Some("unauthorized"),
            "refusals are not counted"
        );
    }

    #[test]
    fn a_preview_that_is_not_what_it_says_is_dropped() {
        let picture = check(&one_pixel()).unwrap();
        let mut data = PreviewData::picture("t", "1", picture, &one_pixel());
        assert!(data.shown().is_ok());
        data.width = Some(2);
        assert_eq!(data.shown().err(), Some(DeclineReason::Internal));
    }
}
