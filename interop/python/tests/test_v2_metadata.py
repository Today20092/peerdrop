"""Execute bits and links (§11.4): off unless both people turn them on, and a token names them."""

import os
from types import SimpleNamespace

import pytest
from peerdrop_py import rules
from peerdrop_py.v2 import capability
from peerdrop_py.v2.receive import Serving
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_code import Meeting, on_the_lan

BOTH = {capability.X_EXEC_MODE, capability.X_SYMLINK}
LINK = {"id": "1", "kind": "x-symlink", "path": "l", "x-target": "run"}
RUNS = {"id": "2", "kind": "file", "path": "run", "size": 1, "x-exec": True}


def test_only_what_is_negotiated_and_granted_comes_through():
    def taken(negotiated, record):
        serving = SimpleNamespace(negotiated=SimpleNamespace(has=lambda name: name in negotiated))
        return Serving._metadata(serving, [LINK, RUNS], record)

    plain = [{k: v for k, v in RUNS.items() if k != "x-exec"}]
    assert taken(set(), None) == plain
    assert taken(BOTH, None) == [LINK, RUNS]  # no token: the person said yes
    assert taken(BOTH, {"target": "in"}) == plain  # a token that names none
    assert taken(BOTH, {"experiments": [capability.X_SYMLINK]}) == [LINK, *plain]
    assert taken({capability.X_EXEC_MODE}, {"experiments": sorted(BOTH)}) == [RUNS]


@pytest.mark.skipif(os.name == "nt", reason="Windows lists neither: no execute bits, links by path")
def test_links_and_execute_bits_between_two_peers(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            src = p.home / "src"
            src.mkdir()
            (src / "run").write_text("x")
            (src / "run").chmod(0o755)
            os.symlink("run", src / "l")
            p.a.short_code, p.b.metadata = False, set(BOTH)

            out = await push(p.b, p.link, [src])
            # Stopped before its offer (§4.4).
            assert "does not support x-" in out["error"] and not out.get("declined")
            assert not (p.home / "in").exists() or not list((p.home / "in").iterdir())

            p.a.metadata = set(BOTH)
            for name, experiments in ("plain", ()), ("granted", BOTH):
                issued = p.a.issue("push", p.home / name, experiments=experiments)
                link = rules.Link(issued.peer, "push", [], on_the_lan(p.a.endpoint), issued.token)
                out = await push(p.b, link, [src])
                ends = {i["path"]: i["status"] for i in out["items"]}
                got = p.home / name / "src"
                if experiments:
                    assert ends == {"src/l": "saved", "src/run": "saved"}
                    assert os.readlink(got / "l") == "run"
                    mode = (got / "run").stat().st_mode
                    assert mode & 0o100 and mode & 0o111 == (mode & 0o444) >> 2
                else:
                    assert ends == {"src/l": "skipped", "src/run": "saved"}
                    assert not os.path.lexists(got / "l")
                    assert not (got / "run").stat().st_mode & 0o111

    run(go())
