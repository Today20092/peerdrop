//! Wormhole's directory mode sends a folder as one zip whose size the offer
//! states up front. This side writes stored (uncompressed) entries, so the size is
//! known before reading a byte, and unpacks stored or deflated entries as the
//! zip arrives, checking them against its central directory at the end.
//! Written from PKWARE's APPNOTE.TXT.

use crate::Error;

type Result<T> = std::result::Result<T, Error>;

const LOCAL: u32 = 0x0403_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
/// Sizes and CRC follow the data; names are UTF-8.
const FLAGS: u16 = 0x0808;
/// 1980-01-01, the earliest date a zip can hold: no dates are sent.
const DATE: u16 = (1 << 5) | 1;
/// A regular file that its owner may change and others may read. The Python
/// program gives an unpacked file exactly this, so 0 would lock it.
const MODE: u32 = 0o100_644;
/// The most central directory a received zip may have, like a share's listing.
const MAX_DIRECTORY: u64 = 4 << 20;
const CHUNK: usize = 64 * 1024;
/// The most bytes one [`Unpack::feed`] or [`Unpack::more`] hands on, so a
/// small deflated record can't fill memory.
const FEED_MAX: usize = 4 << 20;

/// A stored zip of known files, written in order: for each entry its
/// [`Self::local_header`], its bytes, its [`Self::descriptor`]; then
/// [`Self::directory`].
pub(crate) struct Plan {
    entries: Vec<Entry>,
}

struct Entry {
    name: String,
    size: u32,
    offset: u32,
    crc: u32,
}

impl Plan {
    // shortcut: no zip64, so a folder stays under 4 GB and 65 535 files (that
    // count itself means "see zip64"); add its records if people need more.
    pub(crate) fn new(files: Vec<(String, u64)>) -> Result<Self> {
        let too_big = || Error::Unsupported("sending a folder of 4 GB or more");
        if files.len() >= usize::from(u16::MAX) {
            return Err(Error::Unsupported("sending more than 65 534 files"));
        }
        let mut entries = Vec::new();
        let mut offset = 0u64;
        for (name, size) in files {
            entries.push(Entry {
                offset: u32::try_from(offset).map_err(|_| too_big())?,
                size: u32::try_from(size).map_err(|_| too_big())?,
                crc: 0,
                name,
            });
            offset += 30 + entries.last().map_or(0, |e| e.name.len() as u64) + size + 16;
        }
        let plan = Self { entries };
        u32::try_from(plan.size()).map_err(|_| too_big())?;
        Ok(plan)
    }

    /// The whole zip's size in bytes.
    pub(crate) fn size(&self) -> u64 {
        let names: u64 = self.entries.iter().map(|e| e.name.len() as u64).sum();
        let sizes: u64 = self.entries.iter().map(|e| u64::from(e.size)).sum();
        self.entries.len() as u64 * (30 + 16 + 46) + 2 * names + sizes + 22
    }

    pub(crate) fn local_header(&self, i: usize) -> Vec<u8> {
        let e = &self.entries[i];
        let mut out = Vec::new();
        put32(&mut out, LOCAL);
        put16(&mut out, 20); // version needed: 2.0
        put16(&mut out, FLAGS);
        put16(&mut out, 0); // stored
        put16(&mut out, 0); // time
        put16(&mut out, DATE);
        out.extend_from_slice(&[0; 12]); // CRC and sizes: in the descriptor
        put16(&mut out, e.name.len() as u16);
        put16(&mut out, 0); // extra field
        out.extend_from_slice(e.name.as_bytes());
        out
    }

    /// Ends entry `i`, whose bytes had this CRC-32.
    pub(crate) fn descriptor(&mut self, i: usize, crc: u32) -> Vec<u8> {
        let e = &mut self.entries[i];
        e.crc = crc;
        let mut out = Vec::new();
        put32(&mut out, DESCRIPTOR);
        put32(&mut out, crc);
        put32(&mut out, e.size);
        put32(&mut out, e.size);
        out
    }

    /// The central directory and its end record.
    pub(crate) fn directory(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for e in &self.entries {
            put32(&mut out, CENTRAL);
            put16(&mut out, 0x0314); // made by: 2.0 on Unix, as the mode below
            put16(&mut out, 20); // needed
            put16(&mut out, FLAGS);
            put16(&mut out, 0);
            put16(&mut out, 0);
            put16(&mut out, DATE);
            put32(&mut out, e.crc);
            put32(&mut out, e.size);
            put32(&mut out, e.size);
            put16(&mut out, e.name.len() as u16);
            out.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
            put32(&mut out, MODE << 16);
            put32(&mut out, e.offset);
            out.extend_from_slice(e.name.as_bytes());
        }
        let start = self
            .entries
            .last()
            .map_or(0, |e| e.offset + 30 + e.name.len() as u32 + e.size + 16);
        let count = self.entries.len() as u16;
        let length = out.len() as u32;
        put32(&mut out, END);
        put32(&mut out, 0); // disks
        put16(&mut out, count);
        put16(&mut out, count);
        put32(&mut out, length);
        put32(&mut out, start);
        put16(&mut out, 0); // comment
        out
    }
}

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn get16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn get32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn damaged() -> Error {
    Error::Protocol("the folder's zip is damaged")
}

/// What [`Unpack::feed`] found, in order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// A file starts; its bytes follow.
    File(String),
    Bytes(bytes::Bytes),
    /// The file's bytes all arrived, with the CRC and size the zip states.
    End,
}

/// Unpacks a zip as its bytes arrive, without seeking or keeping it: each
/// entry's local header, its stored or deflated bytes and any data
/// descriptor, then the central directory, which must list the same entries.
/// Folders inside are skipped. Every name is checked, and links are refused.
#[derive(Default)]
pub(crate) struct Unpack {
    /// Bytes not yet unpacked, from `at`.
    buf: Vec<u8>,
    at: usize,
    /// Bytes of the zip unpacked so far.
    offset: u64,
    state: State,
    seen: Vec<Seen>,
    /// Where the central directory starts.
    directory: u64,
    inflated: Vec<u8>,
    /// File bytes it may still unpack.
    room: u64,
    /// The most entries the zip may hold, folders too.
    entries: usize,
    /// Bytes handed on in this call.
    emitted: usize,
}

#[derive(Default)]
enum State {
    #[default]
    Header,
    Data(Box<Unpacking>),
    Descriptor(Box<Unpacking>),
    Directory,
}

/// The entry being unpacked.
struct Unpacking {
    seen: Seen,
    deflate: Option<flate2::Decompress>,
    /// Compressed bytes still to come, when the local header says.
    left: Option<u64>,
    /// Its CRC and sizes follow its bytes.
    descriptor: bool,
    crc: crc32fast::Hasher,
    size: u64,
    compressed: u64,
}

/// An entry as its local header (or descriptor) states it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    name: String,
    offset: u64,
    crc: u32,
    compressed: u32,
    size: u32,
}

fn too_big() -> Error {
    Error::Unsupported("receiving a folder of 4 GB or more")
}

impl Unpack {
    /// Unpacks no more than `room` bytes of files and `entries` entries: past
    /// either it is an error, found before the bytes are kept.
    pub(crate) fn new(room: u64, entries: usize) -> Self {
        Self {
            room,
            entries,
            ..Self::default()
        }
    }

    /// Takes the zip's next bytes, adding what they complete to `out`, up to
    /// about [`FEED_MAX`] bytes. `true`: more is ready, so call [`Self::more`]
    /// before feeding again.
    pub(crate) fn feed(&mut self, data: &[u8], out: &mut Vec<Piece>) -> Result<bool> {
        self.buf.extend_from_slice(data);
        self.more(out)
    }

    /// Unpacks more of what was fed, as [`Self::feed`] does.
    pub(crate) fn more(&mut self, out: &mut Vec<Piece>) -> Result<bool> {
        self.emitted = 0;
        while self.emitted < FEED_MAX && self.step(out)? {}
        if !matches!(self.state, State::Directory) {
            self.buf.drain(..self.at);
            self.at = 0;
        } else if self.buf.len() - self.at > (MAX_DIRECTORY + 22 + 0xFFFF) as usize {
            return Err(damaged());
        }
        Ok(self.emitted >= FEED_MAX)
    }

    /// Checks the zip ended where it should: after a central directory that
    /// lists exactly the entries unpacked.
    pub(crate) fn finish(self) -> Result<()> {
        let State::Directory = self.state else {
            return Err(damaged());
        };
        let dir = &self.buf[self.at..];
        let end = (0..dir.len().saturating_sub(21))
            .rev()
            .find(|&i| get32(dir, i) == END)
            .ok_or_else(damaged)?;
        let count = get16(dir, end + 10);
        let (length, start) = (get32(dir, end + 12), get32(dir, end + 16));
        if count == u16::MAX || length == u32::MAX || start == u32::MAX {
            return Err(too_big());
        }
        if usize::from(count) != self.seen.len()
            || length as usize != end
            || u64::from(start) != self.directory
        {
            return Err(damaged());
        }
        let mut at = 0;
        for seen in &self.seen {
            if at + 46 > end || get32(dir, at) != CENTRAL {
                return Err(damaged());
            }
            let name_len = usize::from(get16(dir, at + 28));
            let rest =
                name_len + usize::from(get16(dir, at + 30)) + usize::from(get16(dir, at + 32));
            let name = dir.get(at + 46..at + 46 + name_len).ok_or_else(damaged)?;
            let listed = Seen {
                name: String::from_utf8(name.to_vec()).map_err(|_| damaged())?,
                offset: get32(dir, at + 42).into(),
                crc: get32(dir, at + 16),
                compressed: get32(dir, at + 20),
                size: get32(dir, at + 24),
            };
            if listed != *seen {
                return Err(damaged());
            }
            // Unix puts a file's type in the top of the external attributes.
            let kind = get32(dir, at + 38) >> 16 & 0o170_000;
            if !matches!(kind, 0 | 0o100_000 | 0o040_000) {
                return Err(Error::Protocol("a link in the folder"));
            }
            at += 46 + rest;
        }
        Ok(())
    }

    fn advance(&mut self, n: usize) {
        self.at += n;
        self.offset += n as u64;
    }

    /// Unpacks what it can; `false` once it needs more bytes.
    fn step(&mut self, out: &mut Vec<Piece>) -> Result<bool> {
        let b = &self.buf[self.at..];
        match std::mem::take(&mut self.state) {
            State::Header => {
                if b.len() < 4 {
                    return Ok(false);
                }
                if matches!(get32(b, 0), CENTRAL | END) {
                    self.directory = self.offset;
                    self.state = State::Directory;
                    return Ok(true);
                }
                if get32(b, 0) != LOCAL {
                    return Err(damaged());
                }
                if b.len() < 30 {
                    return Ok(false);
                }
                let name_len = usize::from(get16(b, 26));
                let header = 30 + name_len + usize::from(get16(b, 28));
                if b.len() < header {
                    return Ok(false);
                }
                let (flags, method) = (get16(b, 6), get16(b, 8));
                if flags & 1 != 0 || !matches!(method, 0 | 8) {
                    return Err(Error::Unsupported("this zip's encryption or compression"));
                }
                let (crc, compressed, size) = (get32(b, 14), get32(b, 18), get32(b, 22));
                if compressed == u32::MAX || size == u32::MAX {
                    return Err(too_big());
                }
                let name =
                    String::from_utf8(b[30..30 + name_len].to_vec()).map_err(|_| damaged())?;
                let descriptor = flags & 8 != 0;
                if peerdrop::path::check(name.strip_suffix('/').unwrap_or(&name)).is_err() {
                    return Err(Error::Protocol("a path in the folder is not allowed"));
                }
                if self.seen.len() >= self.entries {
                    return Err(Error::TooLarge);
                }
                if !name.ends_with('/') {
                    out.push(Piece::File(name.clone()));
                }
                let entry = Unpacking {
                    seen: Seen {
                        name,
                        offset: self.offset,
                        crc,
                        compressed,
                        size,
                    },
                    deflate: (method == 8).then(|| flate2::Decompress::new(false)),
                    // With a descriptor the header's sizes are zero: a
                    // deflated entry ends by itself, a stored one at its
                    // descriptor.
                    left: (!descriptor).then_some(compressed.into()),
                    descriptor,
                    crc: crc32fast::Hasher::new(),
                    size: 0,
                    compressed: 0,
                };
                self.advance(header);
                self.state = State::Data(Box::new(entry));
                Ok(true)
            }
            State::Data(mut entry) => {
                let ended = self.data(&mut entry, out)?;
                self.state = match (ended, entry.descriptor) {
                    (false, _) => State::Data(entry),
                    (true, true) => State::Descriptor(entry),
                    (true, false) => {
                        let Seen {
                            crc,
                            compressed,
                            size,
                            ..
                        } = entry.seen;
                        self.end(*entry, (crc, compressed, size), out)?
                    }
                };
                Ok(ended)
            }
            State::Descriptor(entry) => {
                // A signature is optional; at least the central directory's
                // end record follows, so waiting for 16 bytes is safe.
                if b.len() < 16 {
                    self.state = State::Descriptor(entry);
                    return Ok(false);
                }
                let skip = if get32(b, 0) == DESCRIPTOR { 4 } else { 0 };
                let stated = (get32(b, skip), get32(b, skip + 4), get32(b, skip + 8));
                self.advance(skip + 12);
                self.state = self.end(*entry, stated, out)?;
                Ok(true)
            }
            State::Directory => {
                self.state = State::Directory;
                Ok(false)
            }
        }
    }

    /// Unpacks the entry's bytes in the buffer; `true` once they all came.
    fn data(&mut self, e: &mut Unpacking, out: &mut Vec<Piece>) -> Result<bool> {
        let avail = self.buf.len() - self.at;
        // Out while it runs, so `emit` can borrow the entry; an error ends
        // the unpack anyway.
        if let Some(mut deflate) = e.deflate.take() {
            let input = e.left.map_or(avail, |left| avail.min(left as usize));
            self.inflated.resize(CHUNK, 0);
            let (mut used, mut ended) = (0, false);
            loop {
                let before = (deflate.total_in(), deflate.total_out());
                let status = deflate
                    .decompress(
                        &self.buf[self.at + used..self.at + input],
                        &mut self.inflated,
                        flate2::FlushDecompress::None,
                    )
                    .map_err(|_| damaged())?;
                let took = (deflate.total_in() - before.0) as usize;
                let made = (deflate.total_out() - before.1) as usize;
                used += took;
                emit(e, &self.inflated[..made], out, &mut self.room)?;
                self.emitted += made;
                if status == flate2::Status::StreamEnd {
                    ended = true;
                    break;
                }
                // Paused at FEED_MAX: the rest stays fed for the next call.
                if (took == 0 && made == 0) || self.emitted >= FEED_MAX {
                    break;
                }
            }
            e.deflate = Some(deflate);
            self.advance(used);
            e.compressed += used as u64;
            if let Some(left) = e.left.as_mut() {
                *left -= used as u64;
                // A pause can come after the last input, with output still held.
                let paused = self.emitted >= FEED_MAX;
                if (ended && *left != 0) || (!ended && !paused && *left == 0) {
                    return Err(damaged());
                }
            }
            return Ok(ended);
        }
        // Stored bytes pause at `FEED_MAX` too.
        let room = FEED_MAX.saturating_sub(self.emitted);
        if let Some(left) = e.left {
            let n = avail.min(left as usize).min(room);
            emit(e, &self.buf[self.at..self.at + n], out, &mut self.room)?;
            self.advance(n);
            self.emitted += n;
            e.left = Some(left - n as u64);
            e.compressed += n as u64;
            return Ok(left == n as u64);
        }
        let (n, ended) = stored_end(&self.buf[self.at..], e, room);
        emit(e, &self.buf[self.at..self.at + n], out, &mut self.room)?;
        e.compressed += n as u64;
        self.advance(n);
        self.emitted += n;
        Ok(ended)
    }

    /// Ends `e`, checking it against what the zip `stated` for it.
    fn end(
        &mut self,
        mut e: Unpacking,
        (crc, compressed, size): (u32, u32, u32),
        out: &mut Vec<Piece>,
    ) -> Result<State> {
        if e.crc.finalize() != crc
            || e.size != u64::from(size)
            || e.compressed != u64::from(compressed)
        {
            return Err(damaged());
        }
        (e.seen.crc, e.seen.compressed, e.seen.size) = (crc, compressed, size);
        if !e.seen.name.ends_with('/') {
            out.push(Piece::End);
        }
        self.seen.push(e.seen);
        Ok(State::Header)
    }
}

/// A stored entry with a descriptor ends at the first descriptor signature
/// whose CRC and sizes match everything before it. How many bytes of `b` are
/// the entry's, at most `room`, and whether it ends there. A signature that
/// does not match is data, handed on with the rest as one piece.
fn stored_end(b: &[u8], e: &Unpacking, room: usize) -> (usize, bool) {
    let (mut crc, mut hashed, mut from) = (e.crc.clone(), 0, 0);
    loop {
        let signature = DESCRIPTOR.to_le_bytes();
        let Some(k) = b[from..].windows(4).position(|w| w == signature) else {
            // A signature may straddle the next bytes.
            return (b.len().saturating_sub(3).max(from).min(room), false);
        };
        let k = from + k;
        if k > room {
            return (room, false);
        }
        if b.len() - k < 16 {
            return (k, false);
        }
        let size = e.size + k as u64;
        if u64::from(get32(b, k + 8)) == size && u64::from(get32(b, k + 12)) == size {
            crc.update(&b[hashed..k]);
            hashed = k;
            if get32(b, k + 4) == crc.clone().finalize() {
                return (k, true);
            }
        }
        from = k + 1;
    }
}

/// Hands on an entry's unpacked bytes, if they fit in `room`. A folder
/// holds none.
fn emit(e: &mut Unpacking, data: &[u8], out: &mut Vec<Piece>, room: &mut u64) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    *room = room
        .checked_sub(data.len() as u64)
        .ok_or(Error::Protocol("more bytes than it offered"))?;
    e.size += data.len() as u64;
    if e.size > u64::from(u32::MAX) {
        return Err(too_big());
    }
    if e.seen.name.ends_with('/') {
        return Err(damaged());
    }
    e.crc.update(data);
    out.push(Piece::Bytes(bytes::Bytes::copy_from_slice(data)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unpacks `zip` fed `record` bytes at a time: each file's name and bytes.
    fn unpack(zip: &[u8], record: usize) -> Result<Vec<(String, Vec<u8>)>> {
        let mut unpack = Unpack::new(u64::MAX, 100);
        let mut pieces = Vec::new();
        for part in zip.chunks(record) {
            let mut more = unpack.feed(part, &mut pieces)?;
            while more {
                more = unpack.more(&mut pieces)?;
            }
        }
        unpack.finish()?;
        let (mut files, mut open) = (Vec::<(String, Vec<u8>)>::new(), false);
        for piece in pieces {
            match piece {
                Piece::File(name) => {
                    assert!(!open, "a file started inside another");
                    open = true;
                    files.push((name, Vec::new()));
                }
                Piece::Bytes(b) => files.last_mut().unwrap().1.extend_from_slice(&b),
                Piece::End => open = false,
            }
        }
        assert!(!open, "a file never ended");
        Ok(files)
    }

    fn owned(files: &[(&str, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        files
            .iter()
            .map(|(n, d)| ((*n).to_owned(), d.clone()))
            .collect()
    }

    /// A plan's bytes, written in order, unpack however they're split into
    /// records, to the size the plan promised: even a file holding descriptor
    /// signatures, which only end it when the CRC and size after them match.
    #[test]
    fn a_planned_zip_unpacks_in_any_records() {
        let mut tricky = vec![7; 100_000];
        tricky.splice(500..500, DESCRIPTOR.to_le_bytes());
        tricky.extend(DESCRIPTOR.to_le_bytes());
        let files = [
            ("a.txt", b"hello".to_vec()),
            ("sub/b.bin", tricky),
            ("empty", Vec::new()),
        ];
        let mut plan = Plan::new(
            files
                .iter()
                .map(|(n, d)| ((*n).to_owned(), d.len() as u64))
                .collect(),
        )
        .unwrap();
        let mut zip = Vec::new();
        for (i, (_, data)) in files.iter().enumerate() {
            zip.extend(plan.local_header(i));
            zip.extend(data);
            zip.extend(plan.descriptor(i, crc32fast::hash(data)));
        }
        zip.extend(plan.directory());
        assert_eq!(zip.len() as u64, plan.size());
        for record in [1, 3, 7, 4096, zip.len()] {
            assert_eq!(
                unpack(&zip, record).unwrap(),
                owned(&files),
                "records of {record}"
            );
        }
    }

    /// A one-entry deflated zip, with its central directory's `size`, `count`
    /// and `offset` fields set as given. Sizes in the local header, as
    /// Python's `zipfile` writes it, or after the data in a descriptor, as
    /// Go's `archive/zip` does (made here by hand).
    fn deflated_zip(data: &[u8], size: u32, count: u16, offset: u32, descriptor: bool) -> Vec<u8> {
        use std::io::Write;
        let mut deflate =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        deflate.write_all(data).unwrap();
        let packed = deflate.finish().unwrap();
        let (crc, flags) = (crc32fast::hash(data), if descriptor { 8 } else { 0 });
        let name = b"x.txt";
        let mut zip = Vec::new();
        put32(&mut zip, LOCAL);
        for v in [20, flags, 8, 0, DATE] {
            put16(&mut zip, v);
        }
        if descriptor {
            zip.extend_from_slice(&[0; 12]);
        } else {
            put32(&mut zip, crc);
            put32(&mut zip, packed.len() as u32);
            put32(&mut zip, data.len() as u32);
        }
        put16(&mut zip, name.len() as u16);
        put16(&mut zip, 0);
        zip.extend_from_slice(name);
        zip.extend_from_slice(&packed);
        if descriptor {
            for v in [DESCRIPTOR, crc, packed.len() as u32, data.len() as u32] {
                put32(&mut zip, v);
            }
        }
        let start = zip.len() as u32;
        put32(&mut zip, CENTRAL);
        for v in [20, 20, flags, 8, 0, DATE] {
            put16(&mut zip, v);
        }
        put32(&mut zip, crc);
        put32(&mut zip, packed.len() as u32);
        put32(&mut zip, size);
        put16(&mut zip, name.len() as u16);
        zip.extend_from_slice(&[0; 12]);
        put32(&mut zip, offset);
        zip.extend_from_slice(name);
        let length = zip.len() as u32 - start;
        put32(&mut zip, END);
        put32(&mut zip, 0);
        put16(&mut zip, count);
        put16(&mut zip, count);
        put32(&mut zip, length);
        put32(&mut zip, start);
        put16(&mut zip, 0);
        zip
    }

    #[test]
    fn a_deflated_entry_is_inflated() {
        let data = b"wormhole ".repeat(1000);
        for descriptor in [false, true] {
            let zip = deflated_zip(&data, data.len() as u32, 1, 0, descriptor);
            for record in [1, 100, zip.len()] {
                let files = unpack(&zip, record).unwrap();
                assert_eq!(
                    files,
                    owned(&[("x.txt", data.clone())]),
                    "{descriptor} {record}"
                );
            }
        }
    }

    /// A link, and a path that leaves the folder, also of a folder entry.
    #[test]
    fn links_and_paths_that_leave_are_refused() {
        let mut link = deflated_zip(b"/etc/passwd", 11, 1, 0, false);
        // The external attributes of the only central directory entry.
        let at = link.len() - 22 - 5 - 46 + 38;
        link[at..at + 4].copy_from_slice(&(0o120_777_u32 << 16).to_le_bytes());
        assert!(unpack(&link, link.len()).is_err());
        for name in ["../up", "/root", "a/../../b", "a\\b", "C:/x", "../dir/"] {
            let mut plan = Plan::new(vec![(name.to_owned(), 0)]).unwrap();
            let mut zip = plan.local_header(0);
            zip.extend(plan.descriptor(0, 0));
            zip.extend(plan.directory());
            assert!(unpack(&zip, zip.len()).is_err(), "{name}");
        }
    }

    /// A damaged or hostile zip is an error, never a panic or a runaway read.
    #[test]
    fn a_bad_zip_is_refused() {
        let data = b"wormhole ".repeat(1000);
        let good = || deflated_zip(&data, data.len() as u32, 1, 0, false);
        let end = good().len() - 22;
        let mut directory_cut = good();
        directory_cut.drain(end - 10..end);
        let mut directory_too_long = good();
        let length = get32(&directory_too_long, end + 12);
        directory_too_long[end + 12..end + 16].copy_from_slice(&(length + 100).to_le_bytes());
        let mut bad_crc = deflated_zip(&data, data.len() as u32, 1, 0, true);
        let descriptor = bad_crc.len() - 22 - 46 - 5 - 16;
        bad_crc[descriptor + 4] ^= 1;
        let mut flipped = good();
        flipped[40] ^= 0xFF;
        let cases = [
            ("truncated directory", directory_cut),
            ("directory past the end", directory_too_long),
            ("no end record", good()[..end].to_vec()),
            ("cut in the data", good()[..40].to_vec()),
            ("empty", Vec::new()),
            ("not a zip", b"hello, this is not a zip at all".to_vec()),
            ("data altered", flipped),
            ("descriptor's CRC wrong", bad_crc),
            (
                "offset not where the entry was",
                deflated_zip(&data, data.len() as u32, 1, 1 << 30, false),
            ),
            (
                "directory says fewer inflated bytes",
                deflated_zip(&data, 100, 1, 0, false),
            ),
            (
                "directory says more inflated bytes",
                deflated_zip(&data, data.len() as u32 + 1, 1, 0, false),
            ),
            (
                "more entries than the directory holds",
                deflated_zip(&data, data.len() as u32, 2, 0, false),
            ),
        ];
        for (case, zip) in cases {
            for record in [1, zip.len().max(1)] {
                assert!(unpack(&zip, record).is_err(), "{case}, records of {record}");
            }
        }
    }

    #[test]
    fn a_folder_with_a_count_that_means_zip64_is_refused() {
        let files = |n| vec![("x".to_owned(), 0); n];
        assert!(Plan::new(files(65_534)).is_ok());
        assert!(Plan::new(files(65_535)).is_err());
    }

    /// A stored entry full of descriptor signatures comes out in few large
    /// pieces, no more than [`FEED_MAX`] in one go.
    #[test]
    fn signatures_inside_a_stored_entry_make_no_small_pieces() -> Result<()> {
        let data = DESCRIPTOR.to_le_bytes().repeat(FEED_MAX / 2 + 3);
        let plan = Plan::new(vec![("x".to_owned(), data.len() as u64)])?;
        let mut zip = plan.local_header(0);
        zip.extend_from_slice(&data);
        let mut unpack = Unpack::new(u64::MAX, 10);
        let (mut pieces, mut got) = (Vec::new(), Vec::new());
        let mut more = unpack.feed(&zip, &mut pieces)?;
        loop {
            assert!(pieces.len() <= 2, "{} pieces", pieces.len());
            for piece in pieces.drain(..) {
                if let Piece::Bytes(b) = piece {
                    assert!(b.len() <= FEED_MAX);
                    got.extend_from_slice(&b);
                }
            }
            if !more {
                break;
            }
            more = unpack.more(&mut pieces)?;
        }
        // Under a descriptor's length waits: one could start there.
        assert!(data.starts_with(&got) && data.len() - got.len() < 16);
        Ok(())
    }

    /// A deflated file a little over a pause unpacks: its input is all used
    /// while output is still held.
    #[test]
    fn deflated_files_just_over_a_pause_unpack() -> Result<()> {
        for extra in [0, 1, 4, 9, 14, 300] {
            let data = vec![0; FEED_MAX + extra];
            let zip = deflated_zip(&data, data.len() as u32, 1, 0, false);
            assert_eq!(unpack(&zip, zip.len())?[0].1.len(), data.len(), "{extra}");
        }
        Ok(())
    }

    fn bytes_in(pieces: &mut Vec<Piece>) -> usize {
        (pieces.drain(..))
            .map(|p| match p {
                Piece::Bytes(b) => b.len(),
                _ => 0,
            })
            .sum()
    }

    /// A zip bomb (a small deflated record of zeros) claiming few bytes fails
    /// as soon as it inflates past them, and no call hands on much more than
    /// [`FEED_MAX`] even when the claim is large.
    #[test]
    fn a_zip_bomb_stops_at_its_budget() -> Result<()> {
        // Too many entries stop it too.
        let mut plan = Plan::new((0..5).map(|i| (i.to_string(), 0)).collect())?;
        let mut many = Vec::new();
        for i in 0..5 {
            many.extend(plan.local_header(i));
            many.extend(plan.descriptor(i, 0));
        }
        many.extend(plan.directory());
        let limited = Unpack::new(0, 4).feed(&many, &mut Vec::new());
        assert_eq!(limited, Err(Error::TooLarge));
        let data = vec![0; 64 << 20];
        let zip = deflated_zip(&data, data.len() as u32, 1, 0, false);
        assert!(zip.len() < 1 << 20, "{}", zip.len());
        let mut pieces = Vec::new();
        let mut small = Unpack::new(100, 100);
        assert!(small.feed(&zip, &mut pieces).is_err());
        assert!(bytes_in(&mut pieces) <= 100);
        let mut big = Unpack::new(data.len() as u64, 100);
        let (mut calls, mut more) = (1, big.feed(&zip, &mut pieces)?);
        loop {
            let held = bytes_in(&mut pieces);
            assert!(held <= FEED_MAX + CHUNK, "{held}");
            if !more {
                break;
            }
            more = big.more(&mut pieces)?;
            calls += 1;
        }
        assert!(calls >= 16, "{calls}");
        big.finish()
    }
}
