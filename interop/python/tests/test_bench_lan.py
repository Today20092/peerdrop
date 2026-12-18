"""The LAN benchmark uses a fixed, bounded set of synthetic inputs."""

import json

import pytest
from blake3 import blake3

from bench_lan import settings, verify

IDS = ["a" * 64, "b" * 64]


def config(**changes):
    return json.dumps({"ids": IDS, "rounds": 6, "mib": 16} | changes).encode()


def test_lan_setup_limits():
    assert settings(config()) == (frozenset(IDS), 6, 16 << 20)
    for invalid in (
        config(ids=IDS[:1]),
        config(ids=IDS[:1] * 2),
        config(ids=[IDS[0], "unknown"]),
        config(rounds=True),
        config(rounds=7),
        config(mib=0),
        config(mib=33),
        config(extra="unused"),
        b"{}",
    ):
        with pytest.raises(ValueError):
            settings(invalid)


def test_lan_verification_checks_bytes_even_at_the_right_size(tmp_path):
    data = blake3().digest(length=2048)
    expected = {"small.dat": "small0", "large.dat": "random"}
    (tmp_path / "small.dat").write_bytes(data[:1024])
    large = tmp_path / "large.dat"
    large.write_bytes(data)
    verify(tmp_path, expected, len(data))
    large.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
    with pytest.raises(ValueError):
        verify(tmp_path, expected, len(data))
