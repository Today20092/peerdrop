"""The live checks read what a program printed while it still runs."""

import live


def test_a_half_written_line_waits_for_its_end(tmp_path):
    run = object.__new__(live.Run)
    run.log = tmp_path
    (tmp_path / "out").write_text('{"event": "asked"}\n{"event": "do', "utf-8")
    assert run.lines() == [{"event": "asked"}]
    (tmp_path / "out").write_text('{"event": "asked"}\n{"event": "done"}\n', "utf-8")
    assert len(run.lines()) == 2
