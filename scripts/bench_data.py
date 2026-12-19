"""Deterministic, incompressible files for transfer benchmarks, written and checked a chunk at a time.

    create_data(root, count, size)   # root must not exist; makes count files of size bytes each
    verify_data(root, count, size)   # regenerates the same bytes and raises DataMismatch on any difference

The bytes come from a Mersenne Twister seeded with the file's index and size, so they look random to a
compressor and need no stored copy. Free space, cleanup and the transfer itself belong to the caller.
"""

import os
import random
from pathlib import Path

CHUNK = 1 << 20
_MAGIC = 0x5044_4245_4E43_4831  # "PDBENCH1"


class DataMismatch(Exception):
    """The directory is not exactly what create_data would write."""


def _check_args(count: int, size: int) -> None:
    for name, value in (("count", count), ("size", size)):
        if type(value) is not int:
            raise TypeError(f"{name} must be an int")
    if count < 1:
        raise ValueError("count must be at least 1")
    if size < 0:
        raise ValueError("size must not be negative")


def names(count: int) -> list[str]:
    """The file names, in order: file-00000000.bin, file-00000001.bin, ..."""
    return [f"file-{index:08d}.bin" for index in range(count)]


def _chunks(index: int, size: int):
    rng = random.Random((size << 64) ^ (index << 1) ^ _MAGIC)
    left = size
    while left:
        step = min(CHUNK, left)
        yield rng.randbytes(step)
        left -= step


def create_data(root: Path, count: int, size: int) -> None:
    _check_args(count, size)
    root = Path(root)
    root.mkdir()  # FileExistsError if it is there, FileNotFoundError without a parent
    for index, name in enumerate(names(count)):
        with open(root / name, "xb") as out:
            for chunk in _chunks(index, size):
                out.write(chunk)


def verify_data(root: Path, count: int, size: int) -> None:
    _check_args(count, size)
    root = Path(root)
    if root.is_symlink() or not root.is_dir():
        raise DataMismatch(f"{root} is not a directory")
    expected = names(count)
    with os.scandir(root) as entries:
        found = {entry.name: entry for entry in entries}
    missing = sorted(set(expected) - found.keys())
    extra = sorted(found.keys() - set(expected))
    if missing or extra:
        raise DataMismatch(f"{len(missing)} missing (first {missing[:3]}), {len(extra)} extra (first {extra[:3]})")
    for index, name in enumerate(expected):
        entry = found[name]
        if entry.is_symlink() or not entry.is_file(follow_symlinks=False):
            raise DataMismatch(f"{name} is not a regular file")
        actual = entry.stat(follow_symlinks=False).st_size
        if actual != size:
            raise DataMismatch(f"{name} has {actual} bytes, expected {size}")
        offset = 0
        with open(entry.path, "rb") as file:
            for chunk in _chunks(index, size):
                got = file.read(len(chunk))
                if got != chunk:
                    raise DataMismatch(f"{name} differs within bytes {offset}..{offset + len(chunk)}")
                offset += len(chunk)
            if file.read(1):
                raise DataMismatch(f"{name} grew past {size} bytes while being read")
