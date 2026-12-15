"""Codes that people say to each other (§11.2), and what both sides keep so that nobody can try many
of them."""

import json
import os
import re
import secrets
import time
from contextlib import suppress
from pathlib import Path
from typing import NamedTuple

from blake3 import blake3

from . import pake

WORDS = (Path(__file__).parent / "words.txt").read_text("ascii").split()
SLOTS = range(1, 1000)
GUESSES = 3  # how often one code can be tried, whoever does it
LONGEST = 60 * 60  # seconds that a code works at most
REMEMBER = 24 * 60 * 60  # seconds a joiner remembers what it tried: longer than any code works


class Code(NamedTuple):
    """Such as `417-abandon-zebra-useful`. The number is its slot, which everybody may see."""

    slot: int
    text: str

    def __repr__(self):
        return f"Code({self.slot}-***)"


def parse(typed: str) -> Code:
    """Reads what a person typed: in capitals, with spaces, or both. A word that is not in the list
    costs no guess."""
    parts = [p for p in re.split(r"[-\t\n\f\r ]+", typed) if p]
    if not typed.isascii() or len(parts) != 4 or not re.fullmatch("[1-9][0-9]{0,2}", parts[0]):
        raise ValueError("that is not a code")
    words = [p.lower() for p in parts[1:]]
    if not set(words) <= set(WORDS):
        raise ValueError("that is not a code")
    return Code(int(parts[0]), "-".join([parts[0], *words]))


class Admitted(NamedTuple):
    """The right to run one exchange for a code. The guess is counted already."""

    slot: int
    expires: float
    extension: str
    password: bytes


class Records:
    """Small records of one home, a file each. Nothing in here waits, so on one event loop each step
    is whole.

    shortcut: one process per home; lock the folder before two share one.
    """

    kind: str  # the name of their folder

    def __init__(self, home: Path):
        self.folder = home / self.kind

    def _read(self, name) -> dict | None:
        with suppress(FileNotFoundError):
            return json.loads((self.folder / f"{name}.json").read_text("utf-8"))
        return None

    def _write(self, name, record):
        """On disk before it returns: what comes next relies on it."""
        self.folder.mkdir(parents=True, exist_ok=True)
        file = self.folder / f"{name}.json"
        temporary = file.with_suffix(f".{secrets.token_hex(8)}.tmp")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        with os.fdopen(os.open(temporary, flags, 0o600), "w", encoding="utf-8") as f:
            json.dump(record, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(temporary, file)
        if os.name == "posix":
            folder = os.open(self.folder, os.O_RDONLY)
            try:
                os.fsync(folder)
            finally:
                os.close(folder)


class Codes(Records):
    """The codes that are open, and those that this peer tried."""

    kind = "codes"

    def open(self, extension: str, lifetime: float, taken=frozenset()) -> Code:
        """Makes a code for one meeting, that works for `lifetime` seconds but at most an hour.
        `taken` are the slots that others show on this network. A used or burnt code keeps its slot
        until its time is over, so that nobody who still has it meets a new one there.

        Experimental: the cryptography has had no outside review.
        """
        now = time.time()
        free = [
            s for s in SLOTS
            if s not in taken and (self._read(f"slot-{s}") or {"expires": 0})["expires"] <= now
        ]  # fmt: skip
        if not free:
            raise ValueError("every slot for a code is taken; wait until one runs out")
        slot = secrets.choice(free)
        code = Code(slot, "-".join([str(slot), *(secrets.choice(WORDS) for _ in range(3))]))
        w = pake.password(extension, code.text)
        self._write(f"slot-{slot}", {
            "extension": extension, "password": w.hex(), "guesses": 0, "redeemed": False,
            "expires": time.time() + min(lifetime, LONGEST),
        })  # fmt: skip
        return code

    def admit(self, slot: int) -> Admitted | None:
        """Counts a guess, durably, before anything of the exchange happens."""
        record = self._read(f"slot-{slot}")
        if not record or record["redeemed"] or record["expires"] <= time.time():
            return None
        if record["guesses"] >= GUESSES or not record["password"]:
            return None
        w = bytes.fromhex(record["password"])
        record["guesses"] += 1
        if record["guesses"] == GUESSES:
            record["password"] = None
        self._write(f"slot-{slot}", record)
        return Admitted(slot, record["expires"], record["extension"], w)

    def redeem(self, admitted: Admitted) -> bool:
        """Uses the code up, durably. False if its time is over, or if another peer was faster."""
        record = self._read(f"slot-{admitted.slot}")
        if not record or record["expires"] != admitted.expires:
            return False
        if record["redeemed"] or record["expires"] <= time.time():
            return False
        self._write(f"slot-{admitted.slot}", record | {"redeemed": True, "password": None})
        return True

    @staticmethod
    def _tried(w: bytes) -> str:
        return f"tried-{blake3(w).hexdigest()[:32]}"

    def may_try(self, w: bytes) -> bool:
        """The joiner's side: counts a guess with this code, durably, before its share is sent.
        Each exchange gives whoever answers one guess at the code, so this is limited too."""
        now = time.time()
        for file in self.folder.glob("tried-*.json"):
            if json.loads(file.read_text("utf-8"))["since"] + REMEMBER <= now:
                file.unlink()
        record = self._read(self._tried(w)) or {"since": now, "guesses": 0}
        if record["guesses"] >= GUESSES:
            return False
        self._write(self._tried(w), record | {"guesses": record["guesses"] + 1})
        return True

    def tried_enough(self, w: bytes):
        """The code did its work, and is never tried again."""
        self._write(self._tried(w), {"since": time.time(), "guesses": GUESSES})
