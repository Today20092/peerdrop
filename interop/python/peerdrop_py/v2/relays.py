"""Volunteer relays (§11.8), `x-relay-list`: entries that relays sign, and the merge of copies.

An experiment, off unless a person turns it on. Nothing here opens a connection.
"""

import base64
import binascii
import json
import re
from typing import NamedTuple

from nacl.exceptions import BadSignatureError
from nacl.signing import SigningKey, VerifyKey

from .frames import Malformed, parse

PREFIX = b"peerdrop x-relay-list entry v1\0"
MAX_BODY = 1024
MAX_LIFE = 21600
MAX_AHEAD = 600
MAX_LIST = 512
MAX_COPY_BYTES = 1048576
MAX_COPY_ENTRIES = 2048
MAX_SEED_URLS = 16
SEED_RELAYS_FOR = 15552000
MAX_INT = 2**53 - 1

_LABEL = r"(?!-)[a-z0-9-]{1,63}(?<!-)"
_HOST = rf"(?P<name>({_LABEL}\.)*(?=[a-z]){_LABEL})(:(?P<port>[1-9][0-9]{{0,4}}))?"
_RELAY = re.compile(rf"https://{_HOST}/")
_FILE = re.compile(rf"https://{_HOST}/[!-~]*")
_KEY = re.compile(r"[0-9a-f]{64}")
_SIG = re.compile(r"[0-9a-f]{128}")
_BODY = re.compile(r"[A-Za-z0-9_-]+")
_CODE = re.compile(r"[a-z0-9_-]{1,64}")


class Invalid(ValueError):
    """An entry, a copy or a seed that this peer does not take."""


class Read(NamedTuple):
    """A valid entry: what its body says, and the entry as it came."""

    key: str
    url: str
    signed: int
    expires: int
    raw: bytes
    entry: dict

    @property
    def roles(self) -> list[str]:
        """What the owner offers. Roles that break their rule mean a relay, and the entry stands."""
        body = parse(self.raw)
        roles = body.get("roles")
        if "roles" in getattr(body, "twice", ()) or not isinstance(roles, list) or not 1 <= len(roles) <= 8:
            return ["relay"]
        return roles if all(isinstance(r, str) and _CODE.fullmatch(r) for r in roles) else ["relay"]


def _url(value, form) -> bool:
    if not isinstance(value, str) or len(value) > 255:
        return False
    found = form.fullmatch(value)
    return bool(found) and len(found["name"]) <= 253 and (found["port"] is None or int(found["port"]) <= 65535)


def _integer(value) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= MAX_INT


def _decode(body) -> bytes:
    if not isinstance(body, str) or not _BODY.fullmatch(body):
        raise Invalid("body")
    try:
        raw = base64.urlsafe_b64decode(body + "=" * (-len(body) % 4))
    except binascii.Error:
        raise Invalid("body") from None
    if base64.urlsafe_b64encode(raw).rstrip(b"=").decode() != body or len(raw) > MAX_BODY:
        raise Invalid("body")
    return raw


def read(entry, now: int) -> Read:
    """The entry if it is valid at `now`, in seconds since 1970."""
    if not isinstance(entry, dict):
        raise Invalid("entry")
    sig = entry.get("sig")
    if not isinstance(sig, str) or not _SIG.fullmatch(sig):
        raise Invalid("sig")
    raw = _decode(entry.get("body"))
    try:
        body = parse(raw)
    except Malformed:
        raise Invalid("body") from None
    if {"key", "url", "signed", "expires", "limits"} & set(getattr(body, "twice", ())):
        raise Invalid("a field twice")
    key, url, signed, expires = (body.get(name) for name in ("key", "url", "signed", "expires"))
    if not isinstance(key, str) or not _KEY.fullmatch(key) or not isinstance(url, str) or not _url(url, _RELAY):
        raise Invalid("key or url")
    if not isinstance(signed, int) or not isinstance(expires, int) or not _integer(signed) or not _integer(expires):
        raise Invalid("times")
    limits = body.get("limits")
    if limits is not None:
        if not isinstance(limits, dict) or getattr(limits, "twice", ()):
            raise Invalid("limits")
        for name in ("device_rate", "total_rate", "cap_left"):
            if limits.get(name) is not None and not _integer(limits[name]):
                raise Invalid("limits")
    if not signed < expires <= signed + MAX_LIFE or signed > now + MAX_AHEAD or now >= expires:
        raise Invalid("time")
    try:
        VerifyKey(bytes.fromhex(key)).verify(PREFIX + raw, bytes.fromhex(sig))
    except (BadSignatureError, ValueError):
        raise Invalid("signature") from None
    return Read(key, url, signed, expires, raw, {"body": entry["body"], "sig": sig})


def sign(secret_seed: bytes, body: dict) -> dict:
    """An entry over `body`, signed with the key of `secret_seed`. `body` names that key itself."""
    raw = json.dumps(body, separators=(",", ":"), ensure_ascii=False).encode()
    return {
        "body": base64.urlsafe_b64encode(raw).rstrip(b"=").decode(),
        "sig": SigningKey(secret_seed).sign(PREFIX + raw).signature.hex(),
    }


def merge(copies, now: int) -> list[dict]:
    """One list of the valid entries of `copies`: the same for any order of them."""
    best: dict[str, Read] = {}
    for copy in copies:
        for entry in copy:
            try:
                got = read(entry, now)
            except Invalid:
                continue
            held = best.get(got.key)
            if held is None or (got.signed, got.expires, got.raw) > (held.signed, held.expires, held.raw):
                best[got.key] = got
    kept = sorted(best.values(), key=lambda e: (-e.signed, e.key))[:MAX_LIST]
    return [e.entry for e in sorted(kept, key=lambda e: e.key)]


def copy_entries(text: bytes) -> list:
    """The entries of a copy, not yet checked. Refuses the copy whole where §11.8 says so."""
    if len(text) > MAX_COPY_BYTES:
        raise Invalid("too long")
    try:
        copy = parse(text)
    except (Malformed, UnicodeDecodeError):
        raise Invalid("not a copy") from None
    entries = copy.get("entries")
    if copy.get("type") != "x-relay-list" or copy.get("version") != 1 or isinstance(copy.get("version"), bool):
        raise Invalid("not a copy of this version")
    if getattr(copy, "twice", ()) or not isinstance(entries, list) or len(entries) > MAX_COPY_ENTRIES:
        raise Invalid("entries")
    return entries


def write_copy(entries) -> bytes:
    return json.dumps({"type": "x-relay-list", "version": 1, "entries": entries}, separators=(",", ":")).encode()


def difference(held, have: dict, now: int):
    """What a relay that holds `held` answers to a peer's `have`: its entries, and the keys it wants."""
    mine = {e.key: e for e in (read(entry, now) for entry in held)}
    entries = [e.entry for key, e in sorted(mine.items()) if key not in have or e.signed > have[key]]
    want = sorted(key for key, signed in have.items() if key not in mine or mine[key].signed < signed)
    return entries, want


class Seed(NamedTuple):
    made: int
    files: list[str]
    relays: list[str]

    def relays_at(self, now: int) -> list[str]:
        """The relays to ask at `now`: none once the seed is 180 days old."""
        return self.relays if now < self.made + SEED_RELAYS_FOR else []


def seed(value) -> Seed:
    if not isinstance(value, dict) or value.get("type") != "x-relay-seed":
        raise Invalid("not a seed")
    if value.get("version") != 1 or isinstance(value["version"], bool) or not _integer(value.get("made")):
        raise Invalid("not a seed of this version")
    lists = []
    for name, form in (("files", _FILE), ("relays", _RELAY)):
        urls = [] if value.get(name) is None else value[name]
        if not isinstance(urls, list) or len(urls) > MAX_SEED_URLS or not all(_url(u, form) for u in urls):
            raise Invalid(name)
        lists.append(urls)
    return Seed(value["made"], *lists)


def _keys(value, most=MAX_LIST) -> bool:
    return len(value) <= most and all(isinstance(k, str) and _KEY.fullmatch(k) for k in value)


def _shaped(entries) -> bool:
    def one(e):
        return isinstance(e, dict) and isinstance(e.get("body"), str) and isinstance(e.get("sig"), str)

    return (
        isinstance(entries, list)
        and len(entries) <= MAX_LIST
        and all(one(e) and _BODY.fullmatch(e["body"]) and _SIG.fullmatch(e["sig"]) for e in entries)
    )


def message(value) -> dict:
    """One of the three messages of a `POST`, checked for its form. Raises `Invalid`."""
    if not isinstance(value, dict):
        raise Invalid("not an object")
    match value.get("type"):
        case "x-relay-list_have":
            have = value.get("have")
            if not isinstance(have, dict) or not _keys(have) or not all(_integer(v) for v in have.values()):
                raise Invalid("have")
        case "x-relay-list_entries":
            want = [] if value.get("want") is None else value["want"]
            if not _shaped(value.get("entries")) or not isinstance(want, list) or not _keys(want):
                raise Invalid("entries")
            if len(set(want)) != len(want):
                raise Invalid("want")
        case "x-relay-list_taken":
            taken = [] if value.get("taken") is None else value["taken"]
            refused = {} if value.get("refused") is None else value["refused"]
            if not isinstance(taken, list) or not _keys(taken) or len(set(taken)) != len(taken):
                raise Invalid("taken")
            if not isinstance(refused, dict) or not _keys(refused):
                raise Invalid("refused")
            if not all(isinstance(v, str) and _CODE.fullmatch(v) for v in refused.values()):
                raise Invalid("refused")
        case _:
            raise Invalid("type")
    return value
