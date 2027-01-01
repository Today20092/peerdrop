"""How often two devices meet at a volunteer of the proposed ring (#187). Only hashes and counts: no
volunteer, no list and no network. The table in the document holds the results, and this test reads it."""

from heapq import nlargest
from pathlib import Path
from random import Random

import pytest
from blake3 import blake3

PAGE = Path(__file__).resolve().parents[3] / "docs/research-dht-rendezvous-2026-12-27.md"


def table(first):
    lines = PAGE.read_text("utf-8").split(f"| {first} |")[1].split("\n\n")[0].splitlines()[2:]
    return [tuple(cell.strip(" %") for cell in line.strip("|").split("|")) for line in lines]


ROWS = table("Volunteers on each list")
APART = table("Volunteers, with the relay among them")
WRITE, READ, MEETINGS = 3, 5, 10_000


def best(prefix, keys, count):
    """The `count` volunteers with the highest score, each taken to be in a network of its own."""
    return nlargest(count, keys, key=lambda key: blake3(prefix + key).digest())


def test_the_document_covers_small_and_large_rings():
    assert [row[:2] for row in ROWS] == [(size, alike) for size in ("8", "20", "100") for alike in ("100", "90", "75")]


@pytest.mark.parametrize("row", ROWS, ids="-".join)
def test_how_often_two_devices_meet(row):
    size, alike, *shown = row
    size, own = int(size), round(int(size) * (100 - int(alike)) / 100)
    chance = Random(187)
    keys = [chance.randbytes(32) for _ in range(size + own)]
    met = [0, 0, 0]
    for _ in range(MEETINGS):
        prefix = b"peerdrop/hrw/v1\0" + chance.randbytes(16)  # stands for the namespace, locator and bucket
        registered = best(prefix, keys[:size], WRITE)
        asked = set(best(prefix, keys[own:], READ))
        chance.shuffle(registered)  # those lost after registration are any of them
        for lost in range(3):
            met[lost] += not asked.isdisjoint(registered[lost:])
    assert [f"{100 * n / MEETINGS:.1f}" for n in met] == shown


@pytest.mark.parametrize("row", APART, ids="-".join)
def test_what_it_costs_to_keep_the_relay_apart(row):
    """The relay of the hint is any volunteer. With the rule it comes last of the five places."""
    size, apart, *shown = row
    own = round(int(size) / 4)
    chance = Random(187)
    keys = [chance.randbytes(32) for _ in range(int(size) + own)]
    met, both = [0, 0, 0], 0
    for _ in range(MEETINGS):
        prefix = b"peerdrop/hrw/v1\0" + chance.randbytes(16)
        relay = chance.choice(keys[: int(size)])
        places = best(prefix, keys[: int(size)], READ)
        if apart == "yes":
            places.sort(key=lambda key: key == relay)
        registered = places[:WRITE]
        both += relay in registered
        asked = set(best(prefix, keys[own:], READ))
        chance.shuffle(registered)
        for lost in range(3):
            met[lost] += not asked.isdisjoint(registered[lost:])
    assert [f"{100 * n / MEETINGS:.1f}" for n in (both, *met)] == shown


def test_one_volunteer_that_leaves_moves_only_its_own_meetings():
    chance = Random(187)
    keys = [chance.randbytes(32) for _ in range(20)]
    for _ in range(1000):
        prefix = chance.randbytes(16)
        before = best(prefix, keys, WRITE)
        after = best(prefix, keys[1:], WRITE)
        stay = [key for key in before if key != keys[0]]
        assert after[: len(stay)] == stay
