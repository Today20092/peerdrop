"""Local §11.11 sealing. No connections, shared homes or user files."""

import base64
import json
import os
import secrets
import sys
from pathlib import Path
from io import BytesIO
from jsonschema import Draft202012Validator
from test_v2_hold import ALL, SCHEMA, body_of

import pytest
from test_v2_holding import DAY, GIB, H, H2, R, S, SEED

from peerdrop_py.v2 import hold, holding, room, seal

SENDER = bytes([2]) * 32
ITEM = seal.Item("delivery", "item", "résumé.txt", 0)
VERSION = seal.Snapshot("v1", ITEM)


def setup(home, source):
    r = holding.Holding(home)
    r.choose(R, S, holding.Choice((H, H2), False, GIB))
    now = holding.now_ms()
    req = r.due(SEED, R, S, False, now)[0]
    answer = r.answer(req, S, R, True, now)
    assert answer and answer["state"] == "stored"
    s = room.Placements(home)
    id = s.place_file(S, H, R, VERSION, source, now + DAY)
    assert id
    ask = s.due(id)
    assert ask
    reply = {k: ask[k] for k in ("op", "sender", "hold_id")}
    reply.update(state="reserved", expires_at_ms=now + DAY - 100, reserve_until_ms=now + 600_000)
    assert s.heard(ask, reply)
    return s, r, id, ask, reply


def open_file(r, id, ask, evidence, raw, partial, *, allowed=lambda _: True, **kwargs):
    return r.open_file(
        SEED,
        H,
        id,
        S,
        ask["permission"],
        evidence,
        BytesIO(raw),
        partial,
        admitted=lambda _: True,
        allowed=allowed,
        **kwargs,
    )


@pytest.mark.parametrize("size", [0, 1, seal.B - 1, seal.B, seal.B + 1, 2 * seal.B, 4 * seal.B + 73])
def test_local_roundtrip(tmp_path, size):
    data = bytes(i % 251 for i in range(251)) * (size // 251) + bytes(range(size % 251))
    with (tmp_path / "source").open("w+b") as f:
        f.write(data)
        f.flush()
        s, r, id, ask, _ = setup(tmp_path, f)
        out = BytesIO()
        evidence = s.seal_file(id, SENDER, VERSION, f, out)
        raw = out.getvalue()
        assert len(raw) == seal.sealed_bytes(size)
        retry = BytesIO()
        assert room.Placements(tmp_path).seal_file(id, SENDER, VERSION, f, retry) == evidence
        assert retry.getvalue() == raw
        i = seal.count(size) - 1
        last = BytesIO()
        assert s.seal_file(id, SENDER, VERSION, f, last, at=i) is None
        assert last.getvalue() == raw[i * (seal.B + 16) :]
        for bad in (raw[:-1], raw + b"x", bytes([raw[0] ^ 1]) + raw[1:]):
            with pytest.raises(hold.Invalid):
                open_file(r, id, ask, evidence, bad, BytesIO())
        partial = BytesIO()
        assert open_file(r, id, ask, evidence, raw, partial) == ITEM
        assert partial.getvalue() == data
        s.finish_sealing(id, "standby")
        assert "secret" not in s._read("sent")["placements"][id]
        r.choose(R, S, None)
        assert all("private" not in p for p in r._read("given")["permissions"])
        result = open_file(r, id, ask, evidence, b"", BytesIO())
        assert (
            hold.read_result(result, hold_id=id, recipient=R, sender=S, sealed_blake3=seal._digest(raw).hex())
            == "withdrawn"
        )
        reopened = holding.Holding(tmp_path)
        assert open_file(reopened, id, ask, evidence, b"", BytesIO(), clock=lambda: None) == result
        args = (R, H, id, S, ask["permission"], evidence)
        assert reopened.stored_result(*args, admitted=lambda _: True) == result
        with pytest.raises(hold.Invalid):
            reopened.stored_result(*args, admitted=lambda _: False)


@pytest.mark.parametrize("change", [-1, 1])
def test_new_deadline_ends_sealing_only_after_reply_checks(tmp_path, change):
    with (tmp_path / "source").open("w+b") as f:
        s, _, id, ask, reply = setup(tmp_path, f)
        s.seal_file(id, SENDER, VERSION, f, BytesIO())
        assert not s.heard(ask, reply | {"expires_at_ms": ask["expires_at_ms"] + 1})
        assert s.all()[id]["state"] == "reserved"
        assert s.heard(ask, reply | {"expires_at_ms": reply["expires_at_ms"] + change})
        assert s.all()[id]["state"] == "stopping"
        assert "secret" not in s._read("sent")["placements"][id]


def test_deadline_passes_while_deciding(tmp_path):
    with (tmp_path / "source").open("w+b") as f:
        s, r, id, ask, reply = setup(tmp_path, f)
        evidence = s.seal_file(id, SENDER, VERSION, f, BytesIO())
    now = reply["expires_at_ms"] - 1

    def decide(_):
        nonlocal now
        now += 1
        return True

    with pytest.raises(hold.Invalid, match="deadline"):
        open_file(r, id, ask, evidence, b"", BytesIO(), allowed=decide, clock=lambda: now, decline=True)
    assert r.stored_result(R, H, id, S, ask["permission"], evidence, admitted=lambda _: True) is None


@pytest.mark.parametrize(
    "reason",
    ["restore", "expired", "changed", "content", "touched", "unreadable", "confirmed", "lost", "empty-evidence"],
)
def test_no_resurrection(tmp_path, reason):
    with (tmp_path / "source").open("w+b", buffering=0) as f:
        f.write(b"before")
        s, r, id, ask, reply = setup(tmp_path, f)
        evidence = s.seal_file(id, SENDER, VERSION, f, BytesIO())
        if reason == "restore":
            s.invalidate_restored_holds()
            assert not r._read("given")["choices"]
            assert all("private" not in p for p in r._read("given")["permissions"])
        elif reason == "expired":
            ends = reply["expires_at_ms"]
            assert s.heard(ask, reply | {"expires_at_ms": ends - 1}, now=ends)
            assert s.due(id, ends) is None
        elif reason == "empty-evidence":
            sent = s._read("sent")
            sent["placements"][id]["evidence"] = {}
            s._write("sent", sent)
        elif reason == "lost":
            book = r._read("given")
            del book["permissions"][0]["private"]
            r._write("given", book)
            result = open_file(r, id, ask, evidence, b"", BytesIO())
            assert result and r._read("given")["permissions"][0]["ended"]
            return
        elif reason == "confirmed":
            s.finish_sealing(id, "held")
        elif reason in ("content", "touched"):
            made = os.fstat(f.fileno()).st_mtime_ns
            if reason == "content":  # with the same size and time
                f.seek(0)
                f.write(b"behind")
            else:  # two checks refuse this: `_begin`, and `_finish` after the last byte
                made += 10**9
            os.utime(f.name, ns=(made, made))
        version = VERSION._replace(version="v2") if reason == "changed" else VERSION
        with open(f.name, "r+b" if reason != "unreadable" else "ab") as again:
            with pytest.raises((hold.Invalid, OSError)):
                s.seal_file(id, SENDER, version, again, BytesIO())
        assert "secret" not in s._read("sent")["placements"][id]
        assert s.all()[id]["state"] == {"confirmed": "reserved", "expired": "expired"}.get(reason, "stopping")


@pytest.mark.parametrize("bad", [None, [], ""])
def test_non_object_evidence(bad):
    keys, v = ALL["keys"], ALL["sealing"]
    r, h, s = (keys[name]["peer_id"] for name in ("recipient", "holder", "sender"))
    with pytest.raises(hold.Invalid):
        seal.verify(r, h, v["hold_id"], s, v["permission"], bad)


def test_shared_sealing_vector():
    keys, v = ALL["keys"], ALL["sealing"]
    assert seal.PROOF.hex() == ALL["proof_label_hex"]
    for name in ("permission", "proof", "result"):
        raw = v[name]["body"]
        assert (
            v[name + "_signed_hex"]
            == ALL[name + "_label_hex"] + base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4)).hex()
        )
        Draft202012Validator({"$ref": f"#/$defs/{name}", "$defs": SCHEMA["$defs"]}).validate(body_of(v[name]))
    r, h, s = (keys[name]["peer_id"] for name in ("recipient", "holder", "sender"))
    verified = seal.verify(r, h, v["hold_id"], s, v["permission"], v)
    assert verified.c.hex() == v["context_blake3"] == seal._digest(bytes.fromhex(v["placement_hex"])).hex()
    out = BytesIO()
    original = bytes([77]) * v["size"]
    item = seal.Item("d", "i", "résumé", 0)
    seal._seal(
        bytes.fromhex(keys["sender"]["secret_seed"]),
        verified.ctx,
        verified.p,
        bytes.fromhex(v["file_secret"]),
        BytesIO(original),
        out,
        item,
        previous=v,
    )
    raw = out.getvalue()
    stride = seal.B + 16
    assert [seal._digest(raw[i : i + stride]).hex() for i in range(0, len(raw), stride)] == v["segment_blake3"]
    partial = BytesIO()
    assert seal._open(verified, bytes.fromhex(v["recipient_private"]), BytesIO(raw), partial) == item
    assert partial.getvalue() == original
    assert (
        hold.read_result(v["result"], hold_id=v["hold_id"], recipient=r, sender=s, sealed_blake3=verified.t.hex())
        == "saved"
    )


def test_impossible_lengths_and_keys():
    assert seal.original((seal.B + 16) * 2**32) == seal.B * 2**32
    for z in (0, 15, seal.B + 17, 2**53 - 1, (seal.B + 16) * 2**32 + 17):
        with pytest.raises(hold.Invalid):
            seal.original(z)
    assert not seal.usable("00" * 32)
    assert not seal.usable(None)


@pytest.mark.parametrize("time", [None, 0, 2**53 - 1])
def test_metadata(time):
    item = seal.Item("d" * 64, "i" * 64, "a" * 255, time)
    raw = bytes(72) + item.encode()
    assert len(raw) == 470
    record = raw.ljust(512, b"\0")
    assert seal._unpack(record, 0) == item
    for bad in (
        record[:-1] + b"x",
        record[:461] + b"\x02" + record[462:],
        record[:461] + b"\0" + (1).to_bytes(8) + record[470:],
    ):
        with pytest.raises(hold.Invalid):
            seal._unpack(bad, 0)
    for name in ("", ".", "..", "a/b", "a\\b", "x:", "\n", "é" * 128):
        with pytest.raises(hold.Invalid):
            item._replace(name=name).encode()


def test_reservation_timer_is_on_the_holder_clock(tmp_path):
    with (tmp_path / "source").open("w+b") as f:
        s, _, id, ask, reply = setup(tmp_path, f)
        assert s.heard(ask, reply | {"reserve_until_ms": holding.now_ms() - 1})
        assert s.seal_file(id, SENDER, VERSION, f, BytesIO())
        assert s.due(id)["op"] == "status"


def test_failed_result_write_returns_nothing(tmp_path, monkeypatch):
    with (tmp_path / "source").open("w+b") as f:
        s, r, id, ask, _ = setup(tmp_path, f)
        evidence = s.seal_file(id, SENDER, VERSION, f, BytesIO())

    write = r._write

    def fail(name, record):
        if name.startswith("declined-"):
            return write(name, record)
        assert name.startswith("accepted-") and record["result"]
        raise OSError("result write failed")

    monkeypatch.setattr(r, "_write", fail)
    with pytest.raises(OSError, match="result write failed"):
        open_file(r, id, ask, evidence, b"", BytesIO(), decline=True)
    reopened = holding.Holding(tmp_path)
    assert reopened.stored_result(R, H, id, S, ask["permission"], evidence, admitted=lambda _: True) is None


def test_result_binding(tmp_path):
    # The sender and the exact case of the id both distinguish placements.
    r = holding.Holding(tmp_path)
    now = holding.now_ms()
    for seed, id in ((SENDER, "same"), (bytes([8]) * 32, "same"), (SENDER, "Same")):
        s = hold._public(seed)
        r.choose(R, s, holding.Choice((H,), False, GIB))
        permit = r.due(SEED, R, s, False, now)[0]["permission"]
        p = hold.read_permission(permit, R)
        ctx = seal.Context(H, id, "upload", 16, now + DAY, permit)

        def make():
            return seal._seal(seed, ctx, p, secrets.token_bytes(32), BytesIO(), BytesIO(), ITEM)

        first = make()
        args = (SEED, H, id, s, permit, first, BytesIO(), BytesIO())
        decision = r.open_file(*args, admitted=lambda _: True, allowed=lambda _: True, decline=True)
        assert (
            hold.read_result(
                decision, hold_id=id, recipient=R, sender=s, sealed_blake3=body_of(first["proof"])["sealed_blake3"]
            )
            == "declined"
        )
        with pytest.raises(hold.Invalid):
            r.stored_result(R, H, id, s, permit, make(), admitted=lambda _: True)
        assert r.stored_result(R, H, id, s, permit, first, admitted=lambda _: True) == decision


def test_before_reserve_filters_keys(tmp_path):
    r = holding.Holding(tmp_path)
    now = holding.now_ms()
    r.choose(R, S, holding.Choice((H,), False, GIB))
    good = r.due(SEED, R, S, False, now)[0]["permission"]
    p = hold.read_permission(good, R)
    other = [
        hold.sign_permission(
            SEED, p._replace(permission_id=str(i), seal_key=k, signed_ms=now + 1, expires_at_ms=p.expires_at_ms + 1)
        )
        for i, k in enumerate((None, "00" * 32))
    ]
    s = room.Placements(tmp_path)
    with (tmp_path / "source").open("w+b") as f:
        r._write(f"from-{R}", {"permissions": other})
        assert s.place_file(S, H, R, VERSION, f, now + DAY) is None
        r._write(f"from-{R}", {"permissions": [good, *other]})
        id = s.place_file(S, H, R, VERSION, f, now + DAY)
        assert id and s.all()[id]["request"]["permission"] == good


if __name__ == "__main__":
    # Called only by the Rust exchange_fresh_files test with its temporary folder.
    folder = Path(sys.argv[1])
    keys, v = ALL["keys"], ALL["sealing"]
    r, h, s = (keys[name]["peer_id"] for name in ("recipient", "holder", "sender"))
    evidence = json.loads((folder / "rust.json").read_bytes())
    verified = seal.verify(r, h, v["hold_id"], s, v["permission"], evidence)
    original = bytes([77]) * v["size"]
    item = seal.Item("d", "i", "résumé", 0)
    with (folder / "rust.bin").open("rb") as source:
        partial = BytesIO()
        assert seal._open(verified, bytes.fromhex(v["recipient_private"]), source, partial) == item
        assert partial.getvalue() == original
    with (folder / "python.bin").open("wb") as dest:
        made = seal._seal(
            bytes.fromhex(keys["sender"]["secret_seed"]),
            verified.ctx,
            verified.p,
            secrets.token_bytes(32),
            BytesIO(original),
            dest,
            item,
        )
    (folder / "python.json").write_text(json.dumps(made), encoding="utf-8")
