"""`x-compress-zstd` (§11.6): one file's bytes in one Zstandard frame, unpacked with bounded memory.

Python has zstd from 3.14 on. An older one does without it and never lists the capability: the
experiment is not worth a new dependency.
"""

try:
    from compression import zstd  # ty: ignore[import-not-found]
except ImportError:
    zstd = None

from ..rules import CHUNK, ItemFailed

WINDOW_LOG = 23  # at most 8 MiB
PIECE = 128 * 1024  # the most one step unpacks
SAMPLE = 256 * 1024  # how much of a file's start shows whether it shrinks
LEVEL = 3
# The first bytes of a Zstandard frame. Others, such as a legacy or a skippable frame, never reach
# the decoder: an old frame skips the window limit.
MAGIC = b"\x28\xb5\x2f\xfd"
# Names of files that are packed already.
PACKED = {
    "7z", "apk", "avif", "br", "bz2", "dmg", "docx", "epub", "flac", "gif", "gz", "heic", "jar",
    "jpeg", "jpg", "lz4", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "ogg", "opus", "png", "pptx",
    "rar", "webm", "webp", "xz", "zip", "zst",
}  # fmt: skip


def sample_name(path: str) -> bool:
    """Skip known packed formats before reading a sample."""
    _, dot, extension = path.rpartition(".")
    return not dot or extension.lower() not in PACKED


def worth_packing(path: str, start: bytes) -> bool:
    """Whether a file of this name, whose first bytes are `start`, shrinks by an eighth."""
    if zstd is None or not start or not sample_name(path):
        return False
    sample = start[:SAMPLE]
    return len(zstd.compress(sample, 1)) * 8 <= len(sample) * 7


class Pack:
    """Packs one file of `length` bytes as it is read."""

    def __init__(self, length: int):
        assert zstd, "only with x-compress-zstd, which needs it"
        self._packer = zstd.ZstdCompressor(LEVEL)
        self._packer.set_pledged_input_size(length)

    def push(self, data: bytes) -> bytes:
        return self._packer.compress(data)

    def end(self) -> bytes:
        return self._packer.flush()


async def unpack(read, body_len: int, hasher, write) -> bytes:
    """Unpacks the one frame of a stream into `write`, a piece at a time, each counted before it is
    written. Returns the 32 bytes after the frame, the digest. A frame that makes more than
    `body_len` fails at the first byte over, not at its end."""
    assert zstd, "only with x-compress-zstd, which needs it"
    unpacker = zstd.ZstdDecompressor(options={zstd.DecompressionParameter.window_log_max: WINDOW_LOG})
    left = body_len
    head = b""
    while len(head) < len(MAGIC) and (data := await read(CHUNK)):
        head += data
    if not head.startswith(MAGIC):
        raise ItemFailed("not_received")
    try:
        while not unpacker.eof:
            data, head = head or await read(CHUNK), b""
            if not data:
                raise ItemFailed("not_received")  # the stream ends inside the frame
            while True:
                piece = unpacker.decompress(data, PIECE)
                data = b""
                if len(piece) > left:
                    raise ItemFailed("not_received")
                left -= len(piece)
                if piece:
                    write(piece)
                    hasher.update(piece)
                if unpacker.eof or unpacker.needs_input:
                    break
    except zstd.ZstdError:
        raise ItemFailed("not_received") from None
    if left:
        raise ItemFailed("not_received")
    rest = unpacker.unused_data
    while len(rest) <= 32 and (data := await read(CHUNK)):
        rest += data
    if len(rest) != 32:  # cut short, or more after the digest, such as a second frame
        raise ItemFailed("not_received")
    return rest
