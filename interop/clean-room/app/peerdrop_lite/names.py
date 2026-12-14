"""Names of files: those that a sender gives, and where a receiver puts them (§6.3, §9.2)."""

import os
import re
import unicodedata

from .disk import WINDOWS

PARTIALS = ".peerdrop-partial"
NUMBER = " (99999)"  # the room that a number on a taken name may need
_FORBIDDEN = re.compile(r"[\x00-\x1f\x7f\\]")
_RESERVED = re.compile(r"(con|prn|aux|nul|conin\$|conout\$|com[0-9¹²³]|lpt[0-9¹²³])\s*(\..*)?", re.I | re.S)


def is_safe(path: str, most=1024) -> bool:
    """Whether a path may be taken at all (§6.3)."""
    return (
        0 < len(path.encode("utf-8", "surrogatepass")) <= most
        and not _FORBIDDEN.search(path)
        and not re.match(r"[A-Za-z]:", path)
        and all(part not in ("", ".", "..") for part in path.split("/"))
    )


def fold(name: str) -> str:
    """Two names with one fold may be one place on some disk."""
    return unicodedata.normalize("NFD", unicodedata.normalize("NFD", name).casefold())


def contradiction(paths_and_kinds) -> bool:
    """Two items at one path, or a file in the place of a folder: the sender's mistake."""
    seen, files = set(), set()
    for path, kind in paths_and_kinds:
        if path in seen:
            return True
        seen.add(path)
        if kind == "file":
            files.add(path)
    for path in seen:
        at = path.find("/")
        while at >= 0:
            if path[:at] in files:
                return True
            at = path.find("/", at + 1)
    return False


def numbered(name: str, number: int, folder=False) -> str:
    stem, dot, end = name.rpartition(".")
    if folder or not stem:
        return f"{name} ({number})"
    return f"{stem} ({number}){dot}{end}"


def fitting(path: str, root: str, folder=False, windows=WINDOWS) -> list | None:
    """The parts of a path as this system can hold them, or None if it cannot."""
    parts = path.split("/")
    if windows:
        for at, part in enumerate(parts):
            part = re.sub(r'[<>:"|?*]', "_", part)
            if part[-1] in ". ":
                part = part[:-1] + "_"
            parts[at] = f"_{part}" if _RESERVED.fullmatch(part) else part

        def units(text):
            return len(text.encode("utf-16-le", "surrogatepass")) // 2

        length = units(root.rstrip("\\"))
        for at, part in enumerate(parts):
            length += 1 + units(part)
            last = at == len(parts) - 1
            if length + len(NUMBER) > (259 if last and not folder else 247) or units(part) + len(NUMBER) > 255:
                return None
    elif any(len(os.fsencode(part)) + len(NUMBER) > 255 for part in parts):
        return None
    return parts


def offered_names(chosen: list, is_folder=os.path.isdir) -> dict:
    """The first part of the offered path, for each file or folder that a person chose."""
    roots = sorted({os.path.abspath(p) for p in chosen})
    taken, out = {os.path.basename(p) for p in roots}, {}
    used = set()
    for root in roots:
        name = first = os.path.basename(root)
        number = 2
        while name in used or name != first and name in taken:
            name = numbered(first, number, is_folder(root))
            number += 1
        used.add(name)
        out[root] = name
    return out
