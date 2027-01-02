"""Execute bits and links (§11.4): off unless both people turn them on, and a token names them."""

import os
import stat
from types import SimpleNamespace

import pytest
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import capability, pull
from peerdrop_py.v2.receive import Serving
from peerdrop_py.v2.send import Sending, push
from test_peer import run
from test_v2_code import Meeting, on_the_lan

BOTH = {capability.X_EXEC_MODE, capability.X_SYMLINK}
LINK = {"id": "1", "kind": "x-symlink", "path": "l", "x-target": "run"}
RUNS = {"id": "2", "kind": "file", "path": "run", "size": 1, "x-exec": True}


def test_only_what_is_negotiated_and_granted_comes_through():
    def taken(negotiated, record):
        serving = SimpleNamespace(negotiated=SimpleNamespace(has=lambda name: name in negotiated))
        return Serving._metadata(serving, [LINK, RUNS], record)  # ty: ignore[invalid-argument-type]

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
            # The link stopped it before its offer (§4.4).
            assert "does not support x-symlink" in out["error"] and not out.get("declined")
            assert "exec_not_sent" not in out
            assert not (p.home / "in").exists() or not list((p.home / "in").iterdir())
            # An execute bit alone does not: the file goes without it, and the person hears so.
            out = await push(p.b, p.link, [src / "run"])
            assert out["exec_not_sent"] == 1 and [i["status"] for i in out["items"]] == ["saved"]
            assert not (p.home / "in/run").stat().st_mode & 0o111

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


@pytest.mark.skipif(os.name == "nt", reason="Windows lists neither: no execute bits, links by path")
def test_a_share_offers_only_what_the_fetcher_lists(tmp_path):
    """The bit of a fetched file follows the switch of the one who fetches (§11.4)."""

    async def go():
        async with Meeting(tmp_path) as p:
            src = p.home / "src"
            src.mkdir()
            (src / "run").write_text("x")
            (src / "run").chmod(0o755)
            p.a.short_code, p.a.metadata = False, set(BOTH)
            told = []
            p.a.report = told.append

            async def get(name):
                issued = p.a.issue("pull", src)
                link = rules.Link(issued.peer, "pull", [], on_the_lan(p.a.endpoint), issued.token)
                return await pull.fetch(p.b, link, p.home / name)

            out = await get("off")
            assert [i["status"] for i in out["items"]] == ["saved"]
            assert not (p.home / "off/src/run").stat().st_mode & 0o111
            assert [e["exec_not_sent"] for e in told if e["event"] == "shared"] == [1]

            p.b.metadata = {capability.X_EXEC_MODE}
            out = await get("on")
            mode = (p.home / "on/src/run").stat().st_mode
            assert mode & 0o111 == (mode & 0o444) >> 2 != 0

            # What nobody else may read, nobody else may run, and no other bit of the mode travels.
            (src / "run").chmod(0o6755)
            before = os.umask(0o077)
            try:
                await get("private")
            finally:
                os.umask(before)
            assert stat.S_IMODE((p.home / "private/src/run").stat().st_mode) == 0o700

            os.symlink("run", src / "l")
            assert (await get("links"))["declined"] == "unsupported"

    run(go())


def test_a_sender_leaves_out_what_the_other_peer_does_not_list():
    def left(listed, *items):
        offer = {"transfer_id": "t", "delivery_id": "d", "items": [dict(i) for i in items]}
        sending = Sending(SimpleNamespace(_wishes=lambda: None), offer, {}, retry=False)
        sending.negotiated = SimpleNamespace(has=lambda name: name in listed)
        sending.leave_out()
        assert "exec_not_sent" not in sending.report()
        sending.whole = {i["id"]: True for i in items if i["id"] in ("2", "3")}
        sending.results = {id: {"status": "saved"} for id in sending.whole}
        if "4" in sending.items:
            sending.results["4"] = {"status": "skipped"}
        return offer["items"], sending.report().get("exec_not_sent", 0)

    plain = {k: v for k, v in RUNS.items() if k != "x-exec"}
    other = {**plain, "id": "3", "path": "other"}
    skipped = {**plain, "id": "4", "path": "skipped"}
    assert left(set(), LINK, RUNS, {**other, "x-exec": False}, {**skipped, "x-exec": True}) == (
        [LINK, plain, other, skipped],
        1,
    )
    assert left({capability.X_EXEC_MODE}, RUNS) == ([RUNS], 0)


@pytest.mark.skipif(os.name == "nt", reason="POSIX modes")
def test_the_execute_bit_goes_to_the_open_file_not_its_name(tmp_path):
    with open(tmp_path / "partial", "wb") as f:
        f.write(b"x")
        os.chmod(tmp_path / "partial", 0o644)
        os.rename(tmp_path / "partial", tmp_path / "moved")
        (tmp_path / "partial").write_bytes(b"someone else's")
        os.chmod(tmp_path / "partial", 0o644)
        rules.may_run(f.fileno(), RUNS)
    assert (tmp_path / "moved").stat().st_mode & 0o777 == 0o755
    assert (tmp_path / "partial").stat().st_mode & 0o777 == 0o644


@pytest.mark.skipif(os.name == "nt", reason="links by handle")
def test_a_link_is_made_in_the_folder_held_not_one_swapped_in(tmp_path, monkeypatch):
    root, outside = tmp_path / "in", tmp_path / "outside"
    root.mkdir()
    outside.mkdir()
    numbered = rules.numbered

    def swap(name, n):
        # Once `a` was entered, it becomes a link that leads out.
        if name == "b" and (root / "a").is_dir() and not (root / "a").is_symlink():
            os.rename(root / "a", root / "a-was")
            os.symlink(outside, root / "a")
        return numbered(name, n)

    monkeypatch.setattr(rules, "numbered", swap)
    item = {"id": "1", "kind": "x-symlink", "path": "a/b/l", "x-target": "x"}
    assert Peer._save_link(root, item, "a/b/l") == ("saved",)
    assert list(outside.iterdir()) == []
    assert os.readlink(root / "a-was" / "b" / "l") == "x"


def test_links_are_not_listed_where_the_system_cannot_make_one_in_a_held_folder(monkeypatch):
    def on(supports_dir_fd):
        system = SimpleNamespace(name="posix", symlink=os.symlink, supports_dir_fd=supports_dir_fd)
        monkeypatch.setattr(capability, "os", system)
        return capability.metadata(BOTH)

    assert on({os.symlink}) == [capability.X_EXEC_MODE, capability.X_SYMLINK]
    # `_save_link` needs `dir_fd`: without it a link would end the whole receive.
    assert on(set()) == [capability.X_EXEC_MODE]
