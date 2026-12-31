//! The start of a data stream (§7.1).

use crate::wire::{MAX_INTEGER, WireError, valid_id};

const MAGIC: &[u8; 4] = b"PDD2";
/// What `body_len` says for a stream whose length nobody knows yet.
const UNKNOWN_LENGTH: u64 = u64::MAX;
/// The fixed Bao chunk group, where a range may begin (§4.5).
const CHUNK_GROUP: u64 = 16 * 1024;
/// The longest header: the fixed part, and two ids of 64 bytes.
pub(crate) const MAX_HEADER: usize = 26 + 2 * 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A whole file, or its rest.
    Whole = 0,
    /// One verified range.
    Range = 1,
    /// Several small whole files sequentially (§11.9).
    SmallBatch = 2,
    /// One stripe of a large seekable file (`x-striped` draft extension).
    #[cfg(feature = "unstable-striped")]
    Striped = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataHeader {
    pub mode: Mode,
    /// `flags` 1: the body is one zstd frame (§11.6).
    pub zstd: bool,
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
        out.extend_from_slice(&[self.mode as u8, u8::from(self.zstd)]);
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
        if bytes[..seen] != MAGIC[..seen] {
            return Err(WireError::BadHeader);
        }
        let Some(&[mode, flags]) = bytes.get(4..6) else {
            return Ok(None);
        };
        let mode = match mode {
            0 => Mode::Whole,
            1 => Mode::Range,
            2 => Mode::SmallBatch,
            #[cfg(feature = "unstable-striped")]
            3 => Mode::Striped,
            _ => return Err(WireError::BadHeader),
        };
        // Whether both peers listed `x-compress-zstd`, `x-small-batch`, or
        // `x-striped` is the receiver's to check.
        if flags > 1 {
            return Err(WireError::BadHeader);
        }
        let zstd = flags == 1;
        let Some((transfer_id, at)) = id(bytes, 6)? else {
            return Ok(None);
        };
        let Some((item_id, at)) = id(bytes, at)? else {
            return Ok(None);
        };
        let Some((offset, body_len)) = number(bytes, at).zip(number(bytes, at + 8)) else {
            return Ok(None);
        };
        let body_len = Some(body_len).filter(|len| *len != UNKNOWN_LENGTH);
        let possible = match mode {
            Mode::SmallBatch => !zstd && offset == 0 && body_len.is_none(),
            #[cfg(feature = "unstable-striped")]
            Mode::Striped => {
                !zstd
                    && body_len.is_some_and(|len| {
                        len >= 1
                            && offset
                                .checked_add(len)
                                .is_some_and(|end| end <= MAX_INTEGER)
                    })
            }
            Mode::Whole => match body_len {
                Some(len) => offset
                    .checked_add(len)
                    .is_some_and(|end| end <= MAX_INTEGER),
                None => offset == 0 && !zstd,
            },
            Mode::Range => {
                !zstd
                    && offset % CHUNK_GROUP == 0
                    && body_len.is_some_and(|len| {
                        offset
                            .checked_add(len)
                            .is_some_and(|end| end <= MAX_INTEGER)
                    })
            }
        };
        if !possible {
            return Err(WireError::BadHeader);
        }
        let header = Self {
            mode,
            zstd,
            transfer_id,
            item_id,
            offset,
            body_len,
        };
        Ok(Some((header, at + 16)))
    }
}

/// The id at `at`, behind its length, and where it ends.
fn id(bytes: &[u8], at: usize) -> Result<Option<(String, usize)>, WireError> {
    let Some(&[high, low]) = bytes.get(at..at + 2) else {
        return Ok(None);
    };
    let len = usize::from(u16::from_be_bytes([high, low]));
    if !(1..=64).contains(&len) {
        return Err(WireError::BadHeader);
    }
    let end = at + 2 + len;
    let Some(id) = bytes.get(at + 2..end) else {
        return Ok(None);
    };
    match std::str::from_utf8(id) {
        Ok(id) if valid_id(id) => Ok(Some((id.to_owned(), end))),
        _ => Err(WireError::BadHeader),
    }
}

fn number(bytes: &[u8], at: usize) -> Option<u64> {
    let eight = bytes.get(at..)?.first_chunk::<8>()?;
    Some(u64::from_be_bytes(*eight))
}
