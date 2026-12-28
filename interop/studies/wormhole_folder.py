"""wormhole_folder.py - Rebuild a folder from the archive that a Wormhole program received.

A module for a host. It uses the standard library alone. See docs/protocol/compatibility/wormhole.md.
"""

import sys

if __name__ == "__main__":
    print(__doc__)
    raise SystemExit(0)

import os
from pathlib import Path
import re
import stat
import tarfile
from tempfile import TemporaryDirectory
import unicodedata
import zipfile

CHUNK = 64 * 1024
# The path rules of PeerDrop (§3.5), with those of Windows on every system. A test compares the two.
BAD = re.compile(r'[\x00-\x1f\x7f\\:<>"|?*]')
RESERVED = re.compile(r"(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$) *(\..*)?", re.I)


class Stopped(Exception):
    """The caller asked to stop. Nothing was published."""


def parts_of(name):
    """The components of a relative path, or ValueError. No name goes into a message."""
    parts = name.split("/")
    if (
        not 1 <= len(name.encode()) <= 1024
        or BAD.search(name)
        or parts[0].lower() == ".peerdrop-partial"  # PeerDrop keeps its parts there
        or any(p in ("", ".", "..") or p.endswith((" ", ".")) or RESERVED.fullmatch(p) for p in parts)
    ):
        raise ValueError("unsafe path")
    return parts


def fold(name):
    """Equal for two names that some system takes for one."""
    return unicodedata.normalize("NFD", unicodedata.normalize("NFD", name).upper().casefold())


def from_zip(path, most):
    """(name, is_folder, size, open) for each entry. A Python sender makes this one."""
    with zipfile.ZipFile(path) as archive:
        entries = archive.infolist()
        if len(entries) > most:
            raise ValueError("too many entries")
        for entry in entries:
            # `filename` is cleaned by the module, and differently on each system.
            name, folder = entry.orig_filename, entry.orig_filename.endswith("/")
            kind = stat.S_IFMT(entry.external_attr >> 16)
            plain = kind in (0, stat.S_IFDIR if folder else stat.S_IFREG) and not entry.flag_bits & 1
            if not plain or entry.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
                raise ValueError("not a plain file or folder")
            yield name.removesuffix("/"), folder, entry.file_size, lambda entry=entry: archive.open(entry)


def from_tar(path, most):
    """The same for a tar, without its one top folder. A Rust sender makes this one."""
    top = None
    with tarfile.open(path, "r:") as archive:
        for count, member in enumerate(archive):
            # The top folder has an entry of its own, which is not counted.
            if count > most:
                raise ValueError("too many entries")
            if not (member.isreg() or member.isdir()):
                raise ValueError("not a plain file or folder")
            first, slash, name = member.name.partition("/")
            if top not in (None, first) or (not slash and not member.isdir()):
                raise ValueError("more than one top folder")
            top = first
            if slash:
                yield name, member.isdir(), member.size, lambda member=member: archive.extractfile(member)
        # The `tarfile` module takes a tar that was cut between two files for a whole one.
        assert archive.fileobj
        archive.fileobj.seek(archive.offset)
        if top is None or archive.fileobj.read(tarfile.BLOCKSIZE) != bytes(tarfile.BLOCKSIZE):
            raise ValueError("the archive has no end")


def claim(staging, destination, name):
    """Moves the finished folder to a free name. It never replaces anything."""
    for number in range(1, 1000):
        final = destination / (name if number == 1 else f"{name} ({number})")
        if os.path.lexists(final):
            continue
        try:
            if sys.platform != "win32":
                # Elsewhere a rename replaces an empty folder, so take the name first. This one is ours.
                final.mkdir()
            os.rename(staging, final)
            return final
        except FileExistsError:
            continue
    raise ValueError("no free name")


def rebuild(archive, kind, destination, name, *, max_bytes, max_entries, stopped=lambda: False):
    """Unpack a "zip" or "tar" below `destination` and return the new folder.

    Call it only for an archive whose transfer ended well and whose size matched the offer: a
    Wormhole program can leave a part of a file under its final name. `name` is the offered name.
    Either the whole folder appears, or nothing does: any exception means that nothing was published.

    shortcut: a host that is killed leaves a `.wormhole-` folder in `destination`, to remove by hand.
    """
    archive, destination = Path(archive), Path(destination)
    if len(parts_of(name)) != 1:
        raise ValueError("unsafe path")
    # Room for headers and names, so that a huge list is refused before it is read into memory.
    if archive.stat().st_size > max_bytes + max_entries * 4096 + 2 * tarfile.RECORDSIZE:
        raise ValueError("too large")
    entries = {"zip": from_zip, "tar": from_tar}[kind](archive, max_entries)
    seen = {}  # folded path -> (path as written, is_folder)
    left = max_bytes
    with TemporaryDirectory(prefix=".wormhole-", dir=destination) as work:
        staging = Path(work) / "folder"
        staging.mkdir()
        for path, folder, size, opened in entries:
            if stopped():
                raise Stopped
            parts = parts_of(path)
            for end in range(1, len(parts) + 1):
                prefix = "/".join(parts[:end])
                is_folder = folder or end < len(parts)
                key = fold(prefix)
                # Two entries may share a folder. A file shares its name with nothing.
                if key in seen and not (is_folder and seen[key] == (prefix, True)):
                    raise ValueError("two entries have one name")
                seen[key] = (prefix, is_folder)
            if len(seen) > max_entries:
                raise ValueError("too many entries")
            target = staging.joinpath(*parts)
            if folder:
                target.mkdir(parents=True, exist_ok=True)
                continue
            if size > left:
                raise ValueError("too large")
            target.parent.mkdir(parents=True, exist_ok=True)
            with opened() as source, target.open("xb") as file:
                while data := source.read(CHUNK):
                    if stopped():
                        raise Stopped
                    # The list of an archive can lie about a size.
                    left -= len(data)
                    if left < 0:
                        raise ValueError("too large")
                    file.write(data)
        if stopped():
            raise Stopped
        return claim(staging, destination, name)
