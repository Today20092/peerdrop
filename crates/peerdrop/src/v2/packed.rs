//! `x-compress-zstd` (§11.6): one file's bytes in one Zstandard frame, and the
//! limits that keep a receiver safe from a frame that claims too much.

use std::io::Write;

use zstd::stream::raw::{DParameter, Decoder, InBuffer, Operation, OutBuffer};

/// The largest window a frame may ask for: 8 MiB.
const WINDOW_LOG: u32 = 23;
/// The most one step unpacks, so a frame that makes too much is caught within
/// this many bytes of the end of the file.
const PIECE: usize = 128 * 1024;
const LEVEL: i32 = 3;
/// The first bytes of a Zstandard frame. Others, such as a legacy or a
/// skippable frame, never reach the decoder: an old frame skips the window limit.
const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// How much of a file's start is packed to see whether the file shrinks.
pub(crate) const SAMPLE: usize = 256 * 1024;
/// Smaller files are sent plain: frame overhead and probing outweigh savings.
pub(crate) const MIN_PACK: usize = 4 * 1024;
/// Names of files that are packed already.
const PACKED: [&str; 32] = [
    "7z", "apk", "avif", "br", "bz2", "dmg", "docx", "epub", "flac", "gif", "gz", "heic", "jar",
    "jpeg", "jpg", "lz4", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "ogg", "opus", "png", "pptx",
    "rar", "webm", "webp", "xz", "zip", "zst",
];

/// Skip known packed formats before waiting for the sample.
pub(crate) fn sample_name(path: &str) -> bool {
    path.rsplit_once('.')
        .is_none_or(|(_, e)| !PACKED.iter().any(|p| e.eq_ignore_ascii_case(p)))
}

/// Whether a file of this name, whose first bytes are `start`, is worth packing.
pub(crate) fn worth_packing(path: Option<&str>, start: &[u8]) -> bool {
    let sample = &start[..start.len().min(SAMPLE)];
    let shrinks =
        || zstd::bulk::compress(sample, 1).is_ok_and(|small| small.len() * 8 <= sample.len() * 7);
    path.is_none_or(sample_name) && sample.len() >= MIN_PACK && shrinks()
}

/// Packs one file as it is read.
pub(crate) struct Pack(zstd::stream::write::Encoder<'static, Vec<u8>>);

impl Pack {
    /// For a file of `len` bytes, which the frame says.
    pub(crate) fn new(len: u64) -> std::io::Result<Self> {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), LEVEL)?;
        encoder.set_pledged_src_size(Some(len))?;
        Ok(Self(encoder))
    }

    /// What `bytes` packed to so far; may be empty.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
        self.0.write_all(bytes)?;
        Ok(std::mem::take(self.0.get_mut()))
    }

    /// The rest of the frame.
    pub(crate) fn end(self) -> std::io::Result<Vec<u8>> {
        self.0.finish()
    }
}

/// A frame that breaks a rule of §11.6, or is not Zstandard.
#[derive(Debug)]
pub(crate) struct Bad;

/// Unpacks one frame, a piece at a time.
pub(crate) struct Unpack {
    decoder: Decoder<'static>,
    done: bool,
    /// How many bytes of `MAGIC` arrived.
    magic: usize,
}

impl Unpack {
    pub(crate) fn new() -> Result<Self, Bad> {
        let mut decoder = Decoder::new().map_err(|_| Bad)?;
        decoder
            .set_parameter(DParameter::WindowLogMax(WINDOW_LOG))
            .map_err(|_| Bad)?;
        Ok(Self {
            decoder,
            done: false,
            magic: 0,
        })
    }

    /// The next piece that `input[*used..]` unpacks to, at most `PIECE` bytes,
    /// or `None` once all of it is used and nothing waits. Bytes after the end
    /// of the frame are `Bad`.
    pub(crate) fn next(&mut self, input: &[u8], used: &mut usize) -> Result<Option<Vec<u8>>, Bad> {
        let rest = &input[*used..];
        let seen = rest.len().min(MAGIC.len() - self.magic);
        if rest[..seen] != MAGIC[self.magic..self.magic + seen] {
            return Err(Bad);
        }
        self.magic += seen;
        if self.done {
            return if rest.is_empty() { Ok(None) } else { Err(Bad) };
        }
        let mut piece = Vec::with_capacity(PIECE);
        let mut from = InBuffer::around(rest);
        let mut to = OutBuffer::around(&mut piece);
        let left = self.decoder.run(&mut from, &mut to).map_err(|_| Bad)?;
        let (full, took) = (to.pos() == PIECE, from.pos());
        *used += took;
        self.done = left == 0;
        if piece.is_empty() && !full && !self.done {
            // All of it went in, or zstd is stuck, which no valid frame does.
            return if *used == input.len() {
                Ok(None)
            } else {
                Err(Bad)
            };
        }
        Ok(Some(piece))
    }

    /// Whether the frame has ended.
    pub(crate) fn done(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn unpack(frame: &[u8]) -> Result<Vec<u8>, Bad> {
        let mut unpack = Unpack::new()?;
        let (mut out, mut used) = (Vec::new(), 0);
        while let Some(piece) = unpack.next(frame, &mut used)? {
            out.extend(piece);
        }
        assert!(unpack.done());
        Ok(out)
    }

    #[test]
    fn a_file_packs_and_unpacks_in_pieces() {
        let file: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        let mut pack = Pack::new(file.len() as u64).unwrap();
        let mut frame = Vec::new();
        for part in file.chunks(100_000) {
            frame.extend(pack.push(part).unwrap());
        }
        frame.extend(pack.end().unwrap());
        assert!(frame.len() < file.len() / 10);
        assert_eq!(unpack(&frame).unwrap(), file);
    }

    #[test]
    fn packed_names_and_noise_are_not_worth_packing() {
        let text = b"a line of text\n".repeat(1000);
        assert!(worth_packing(Some("a/notes.TXT"), &text));
        assert!(!worth_packing(Some("photo.JPG"), &text));
        assert!(!worth_packing(None, b""));
        assert!(!worth_packing(Some("tiny.txt"), &vec![b'a'; MIN_PACK - 1]));
        let mut noise = vec![0; 100_000];
        blake3::Hasher::new().finalize_xof().fill(&mut noise);
        assert!(!worth_packing(Some("noise.bin"), &noise));
    }

    #[test]
    fn a_frame_after_the_frame_is_bad() {
        let mut two = zstd::bulk::compress(b"one", 1).unwrap();
        two.extend(zstd::bulk::compress(b"two", 1).unwrap());
        assert!(unpack(&two).is_err());
    }

    #[test]
    fn the_magic_is_checked_when_it_comes_a_byte_at_a_time() {
        let frame = zstd::bulk::compress(b"one", 1).unwrap();
        let mut legacy = frame.clone();
        legacy[0] = 0x27;
        for (frame, good) in [(frame, true), (legacy, false)] {
            let mut unpack = Unpack::new().unwrap();
            let byte_at_a_time = (1..=frame.len()).try_for_each(|end| {
                let mut used = end - 1;
                while unpack.next(&frame[..end], &mut used)?.is_some() {}
                Ok::<_, Bad>(())
            });
            assert_eq!(byte_at_a_time.is_ok() && unpack.done(), good);
        }
    }
}
