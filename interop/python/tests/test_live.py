"""The live checks read what a program printed while it still runs."""

import asyncio

import live
import live_v2
from peerdrop_py import rules


def test_a_half_written_line_waits_for_its_end(tmp_path):
    run = object.__new__(live.Run)
    run.log = tmp_path
    (tmp_path / "out").write_text('{"event": "asked"}\n{"event": "do', "utf-8")
    assert run.lines() == [{"event": "asked"}]
    (tmp_path / "out").write_text('{"event": "asked"}\n{"event": "done"}\n', "utf-8")
    assert len(run.lines()) == 2


def test_revocation_needs_an_unfinished_transfer(tmp_path):
    async def check():
        sending = asyncio.get_running_loop().create_future()
        partials = tmp_path / rules.PARTIALS
        partials.mkdir()
        (partials / "part").write_bytes(bytes(1_000_001))
        assert await live_v2.in_progress(sending, tmp_path)
        sending.set_result({"arrived": False, "declined": None})
        assert not await live_v2.in_progress(sending, tmp_path)

    asyncio.run(check())
