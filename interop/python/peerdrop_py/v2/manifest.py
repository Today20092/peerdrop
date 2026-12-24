"""Offers and answers over several frames (§6.5). Nothing here touches the network."""

import json
import struct
from bisect import bisect_right

from blake3 import blake3

from ..rules import Malformed

PAGE_BYTES = 512 * 1024  # no page of this peer is longer, so that none takes long
HEAD = 2048  # for all that is beside the entries in a frame
PIPELINE_WINDOW = 8  # unacknowledged pages 1..N kept in flight after page 0 (§6.5)


class Invalid(Exception):
    """The pages break a rule: `decline` with `manifest_invalid`."""


class Snapshot:
    """The digest of a set of items, fed in canonical order."""

    def __init__(self, total):
        self._hasher = blake3(b"peerdrop/snapshot/v2\0" + struct.pack(">Q", total))

    def add(self, item):
        out = b""
        for text in (item["id"], item["kind"], item["path"]):
            data = text.encode()
            out += struct.pack(">H", len(data)) + data
        for number in (item.get("size"), item.get("modified_ms")):
            out += b"\0" if number is None else b"\1" + struct.pack(">Q", number)
        self._hasher.update(out)

    def digest(self) -> str:
        return self._hasher.hexdigest()


def endless(item) -> bool:
    return item["kind"] == "file" and "size" not in item


def size_of(item) -> int:
    return item.get("size", 0) if item["kind"] == "file" else 0


class Intake:
    """The checks of a paged offer that need no other page at hand."""

    def __init__(self, manifest):
        self.manifest, self.held = manifest, 0
        self._bytes, self._last, self._page = 0, "", None
        self._snapshot = Snapshot(manifest["total_items"])
        # What an earlier attempt left was taken in: the page after the first one can be any.
        self._resumed = False

    def whole(self) -> bool:
        return self.held == self.manifest["total_items"]

    def _add(self, item):
        self._bytes += size_of(item)
        good = (
            item["id"] > self._last
            and len(item["path"].encode()) < 2**16
            and not endless(item)
            and not self.whole()
            and self._bytes <= self.manifest["total_bytes"]
        )
        if not good:
            raise Invalid
        self._snapshot.add(item)
        self._last = item["id"]
        self.held += 1

    def kept(self, first, items):
        """Takes a page of an earlier attempt."""
        self._resumed = True
        if first != self.held:
            raise Invalid
        for item in items:
            self._add(item)

    def page(self, offer) -> list[dict]:
        """Checks a page, and returns its items that are new."""
        index, first, items = offer.get("page_index", 0), offer.get("first_item", 0), offer["items"]
        goes_on = self._resumed and not self._page
        if self._page is None:
            in_turn = index == 0
        else:
            in_turn = index > 0 if goes_on else index == self._page + 1
        adjoins = first == self.held or goes_on and first < self.held
        if not in_turn or index >= self.manifest["pages"] or not adjoins:
            raise Invalid
        new = items[self.held - first :]
        if not new and index:
            raise Invalid
        for item in new:
            self._add(item)
        self._page = index
        last = index + 1 == self.manifest["pages"]
        # What was here before can make the first page the last one.
        if self.whole() != last and not (self._resumed and index == 0 and self.whole()):
            raise Invalid
        return new

    def finish(self):
        """After the last page: whether these are the items of the digest."""
        good = self.whole() and self._bytes == self.manifest["total_bytes"]
        if not good or self._snapshot.digest() != self.manifest["snapshot_blake3"]:
            raise Invalid


def cut(entries, limits) -> list[list]:
    """`entries` in pages that each fit one frame."""
    most = limits["max_items_per_page"]
    room = min(PAGE_BYTES, limits["max_list_bytes"]) - HEAD
    pages, page, length = [], [], 0
    for entry in entries:
        size = len(json.dumps(entry, ensure_ascii=False, separators=(",", ":")).encode()) + 1
        if size > room:
            raise ValueError("a file name that is too long for the other peer")
        if page and (length + size > room or len(page) == most):
            pages.append(page)
            page, length = [], 0
        page.append(entry)
        length += size
    return [*pages, page]


class Paged:
    """An offer in pages, as its sender has it. It puts the items of `offer` in order."""

    def __init__(self, offer, limits):
        items, most = offer["items"], limits["max_total_items"]
        if len(items) > most:
            raise ValueError(f"more files than one transfer can list ({most})")
        if any(map(endless, items)):
            raise ValueError("a stream of unknown length can't go with so many files")
        items.sort(key=lambda i: i["id"])
        snapshot, chunks = Snapshot(len(items)), cut(items, limits)
        for item in items:
            snapshot.add(item)
        offer["manifest"] = {
            "pages": len(chunks), "total_items": len(items), "total_bytes": sum(map(size_of, items)),
            "snapshot_blake3": snapshot.digest(),
        }  # fmt: skip
        self.messages, self._ends, first = [], [], 0
        for index, chunk in enumerate(chunks):
            head = {k: v for k, v in offer.items() if k != "items"} if index == 0 else {}
            head |= {"type": "offer", "transfer_id": offer["transfer_id"]}
            self.messages.append(head | {"page_index": index, "first_item": first, "items": chunk})
            first += len(chunk)
            self._ends.append(first)

    def after(self, index, ack) -> int:
        """The page to send after page `index`, when this came for it."""
        next_item = ack.get("next_item", 0)
        right = ack["type"] == "manifest_ack" and ack["page_index"] == index
        if (
            not right
            or not self._ends[index] <= next_item <= self._ends[-1]
            or (index and next_item != self._ends[index])
        ):
            raise Malformed("not the acknowledgement of this page")
        return bisect_right(self._ends, next_item)


def answer(message, entries, delivery, snapshot, limits) -> list[dict]:
    """`message` with these entries, as one frame, or in pages if the offer had a manifest."""
    if not snapshot:
        return [message | {"items": entries}]
    pages = cut(entries, limits)
    head = message | {"delivery_id": delivery, "snapshot_blake3": snapshot}
    return [head | {"page_index": n, "total_pages": len(pages), "items": page} for n, page in enumerate(pages)]


class Gathered:
    """Puts the pages of one answer together. Each entry is checked against the offer in one walk
    over both, as they have one order. `every`: the answer names each item of the offer.

    `entries` holds those of the good pages. What is not there is not known.
    """

    def __init__(self, offer, every, fits=lambda entry, item: True):
        self.entries = []
        self._offer, self._every, self._fits = offer, every, fits
        self._at = self._next = self._total = 0

    def add(self, message) -> bool:
        """Adds a page, and says whether it was the last one."""
        offer, items, at = self._offer, self._offer["items"], self._at
        good = (
            message.get("snapshot_blake3") == offer["manifest"]["snapshot_blake3"]
            and message["delivery_id"] == offer.get("delivery_id", offer["transfer_id"])
            and message["page_index"] == self._next
            and (not self._next or message["total_pages"] == self._total)
        )
        if not good:
            raise Malformed("not the next page")
        for entry in message["items"]:
            while not self._every and at < len(items) and items[at]["id"] != entry["id"]:
                at += 1
            named = at < len(items) and items[at]["id"] == entry["id"]
            if not named or not self._fits(entry, items[at]):
                raise Malformed("an entry for no item, or out of order")
            at += 1
        last = message["page_index"] + 1 == message["total_pages"]
        if last and self._every and at < len(items):
            raise Malformed("the last page came, and not every item")
        self._at, self._next, self._total = at, self._next + 1, message["total_pages"]
        self.entries += message["items"]
        return last
