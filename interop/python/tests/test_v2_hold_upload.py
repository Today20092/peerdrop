"""Upload §11.11 with generated files and a controllable clock."""

import asyncio
import json
from io import BytesIO

import pytest
from blake3 import blake3
from test_v2_seal import DAY, H, S, SENDER, VERSION, setup

from peerdrop_py.rules import Declined, ItemFailed, Malformed
from peerdrop_py.v2 import frames, holding, messages, offer, room, upload
from peerdrop_py.v2.data import Header


class Stream:
    def __init__(self, data):
        self.read_from = BytesIO(data)

    async def read(self, n):
        return self.read_from.read(n)


def test_upload_and_commit(tmp_path, monkeypatch):
    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"generated" * 4096)
            f.flush()
            s, _, id, ask, reply = setup(tmp_path / "sender", f)
            out = BytesIO()
            evidence = s.seal_file(id, SENDER, VERSION, f, out)
        raw = out.getvalue()
        digest = blake3(raw)
        now = holding.now_ms()
        older = now - 2 * 365 * DAY
        msg = {"sender": S, "hold_id": id}
        commit = {
            **msg,
            "op": "commit",
            "upload_id": ask["upload_id"],
            "standby": False,
            "sealed_blake3": digest.hexdigest(),
            **evidence,
        }
        item = {"id": "0", "kind": "file", "path": "0", "size": len(raw)}

        def checked(raw):
            return offer.offer(frames.parse(json.dumps(raw).encode()))

        marked = checked(
            {
                "type": "offer",
                "transfer_id": "t",
                "delivery_id": ask["upload_id"],
                "x-peerdrop-hold": id,
                "items": [item],
            }
        )
        assert "x-peerdrop-hold" in messages.needs(marked)
        with pytest.raises(Malformed):
            checked(marked | {"items": [item | {"mime": "text/plain"}]})

        def restart():
            return room.Room(tmp_path / "holder")

        def free():
            return 2**40

        async def yes(_):
            return room.Answer("yes", reply["expires_at_ms"])

        async def answer(request, at=now):
            said, _ = await restart().answer(request, H, S, "127.0.0.1", yes, free, lambda: at)
            assert said
            return said["state"]

        def stage(at=now, request=ask):
            return upload.stage(restart(), H, S, request, marked, free, lambda: at)

        def header(offset=0):
            return Header("t", "0", offset, len(raw) - offset)

        restart().open(room.Totals(2**30, 4, 2**20))
        status = msg | {"op": "status"}
        stop = msg | {"op": "stop"}
        assert await answer(commit) == "unknown"
        assert await answer(ask) == "reserved"
        with pytest.raises(Declined), stage(request=None):
            pass
        half = len(raw) // 2
        for _ in range(6):
            with stage() as writer, pytest.raises(ItemFailed):
                await writer.receive(header(), Stream(raw[:half]), item, None)
        assert await answer(status) == "unknown"
        assert await answer(ask) == "reserved"
        with stage() as writer, pytest.raises(ItemFailed):
            await writer.receive(header(), Stream(raw[:half]), item, None)
        assert await answer(status, now - 1) == "partial"
        assert await answer(status, older) == "partial"
        with pytest.raises(Declined, match="busy"), stage(older):
            pass
        with stage(now - 1) as writer:
            assert writer.offset == half
            prefix = blake3(writer.path.read_bytes())
            await writer.receive(header(half), Stream(raw[half:] + digest.digest()), item, prefix)
            path = writer.path
        assert await answer(commit, older) == "partial"
        assert await answer(commit) == "held"
        for at in (now - 1, older, now + room.LASTS):
            assert await answer(status, at) == "held"
            assert await answer(commit, at) == "held"
            assert path.read_bytes() == raw
        assert await answer(commit | {"envelope": "wrong"}) == "denied"
        assert restart().held() == 1
        assert restart().received(S, id) == len(raw)
        with monkeypatch.context() as patch:

            def blocked(*args, **kwargs):
                raise PermissionError

            patch.setattr(type(path), "unlink", blocked)
            assert await answer(stop) == "pending"
            assert restart().taken(now) == (1, len(raw))
        assert await answer(stop) == "stopped"
        assert not path.exists()
        assert await answer(stop) == "stopped"
        assert await answer(commit, reply["expires_at_ms"]) == "unknown"

    asyncio.run(run())


@pytest.mark.parametrize("stop", ["revoke", "cancel", "denied", "lost"])
def test_restart_after_commit(tmp_path, stop):
    from peerdrop_py.v2 import hold

    with (tmp_path / "source").open("w+b") as f:
        f.write(b"abc" * 1024)
        f.flush()
        s, r, id, ask, reply = setup(tmp_path, f)

        def reader():
            return upload.SealedReader(lambda: s.segments(id, SENDER, VERSION, f))

        interrupted = reader()
        first = interrupted.read(111)
        interrupted.close()
        resumed = reader()
        assert resumed.read(111) == first
        sealed = first + resumed.read(8192)
        assert resumed.read(1) == b""
        commit = s.commit(id)
        assert commit and commit["sealed_blake3"] == blake3(sealed).hexdigest()
    now = holding.now_ms()
    behind = now - 2 * 365 * DAY
    reopened = room.Placements(tmp_path)
    status = reopened.due(id, behind)
    assert status and status["op"] == "status"
    assert reopened.commit(id, behind) == commit
    if stop == "lost":
        assert reopened.heard(status, reply | {"op": "status"})
        assert reopened.all()[id]["state"] == "unconfirmed"
        assert (reopened.due(id) or {})["op"] == "status"
        return
    if stop == "denied":
        assert reopened.heard(commit, reply | {"op": "commit", "state": "denied"})
    else:
        said = reply | {
            "op": "status",
            "state": "held",
            "upload_id": ask["upload_id"],
            "sealed_blake3": commit["sealed_blake3"],
        }
        assert not reopened.heard(status, said | {"sealed_blake3": "00" * 32})
        assert reopened.heard(status, said)
        other = s.place(S, H, ask["recipient"], 16, now + 60 * DAY)
        assert other
        s.stop(other, now + 40 * DAY)
        assert s.all(now + 40 * DAY)[id]["state"] == "unconfirmed"
        again = room.Placements(tmp_path)
        assert again.all()[id]["state"] == "held"
        assert again.due(id, behind) == status
        if stop == "revoke":
            permission = hold.read_permission(ask["permission"], ask["recipient"])
            r.answer({"op": "revoke", "permission_id": permission.permission_id}, S, ask["recipient"], True, behind)
        else:
            again.stop(id, behind)
    assert (room.Placements(tmp_path).due(id, behind) or {})["op"] == "stop"
