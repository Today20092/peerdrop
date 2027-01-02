"""The examples that people and agents copy from docs/commands.md and docs/protocol/minimal-v2.md."""

import json
import os
import re
import signal
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
GUIDE = ROOT / "docs/commands.md"


def test_grant_guides_name_the_lan_restriction():
    skill = ROOT / "crates/peerdrop-cli/skill/SKILL.md"
    rules = ROOT / "docs/protocol/extensions/receive-grants.md"
    for page in (GUIDE, skill, rules):
        paragraphs = page.read_text("utf-8").split("\n\n")
        assert any("anywhere" in p and "--route-policy local_only" in p for p in paragraphs), page


def test_each_completed_arrival_is_handled_once(tmp_path, monkeypatch):
    blocks = re.findall(r"```python\n(.*?)```", GUIDE.read_text("utf-8"), re.DOTALL)
    (example,) = [block for block in blocks if "def for_each_arrival" in block]
    names = {}
    exec(example, names)
    done = {"event": "received", "state": "arrived"}
    # Newest first. Two senders may choose the same delivery ID.
    rows = [
        done | {"fingerprint": "localsend", "id": "1"},
        done | {"peer": "b", "id": "1", "counts": {"saved": 3}, "saved": ["last"], "saved_unlisted": 2},
        {"event": "received", "peer": "b", "id": "1", "saved": ["first"]},
        done | {"peer": "a", "id": "1", "counts": {"saved": 2}, "saved": ["$(calc)"], "saved_unlisted": 1},
        {"event": "received", "reason": "connection_lost", "peer": "a", "id": "1", "saved": ["earlier"]},
        {"event": "received", "reason": "cancelled", "peer": "a", "id": "2"},
        {"event": "shared", "state": "arrived", "peer": "a", "id": "3"},
    ]
    reply = subprocess.CompletedProcess([], 0, json.dumps({"served": rows}).encode())
    monkeypatch.setattr(subprocess, "run", lambda *_, **__: reply)
    seen, handled = tmp_path / "seen.json", []

    def ask(act):
        names["for_each_arrival"]("peerdrop", "home", seen, act)

    with pytest.raises(ZeroDivisionError):
        ask(lambda _: 1 / 0)
    ask(handled.append)
    # An interrupted transfer names the files of its first attempt in an earlier row.
    assert handled[0]["saved"] == ["earlier", "$(calc)"]
    assert "saved_unlisted" not in handled[0]
    assert handled[1]["saved"] == ["first", "last"]
    assert handled[1]["saved_unlisted"] == 1
    assert [(row.get("peer"), row["id"]) for row in handled] == [("a", "1"), ("b", "1"), (None, "1")]
    ask(handled.append)
    assert len(handled) == 3


def shown(heading):
    """The shell blocks under one heading of the first guide."""
    page = (ROOT / "docs/protocol/minimal-v2.md").read_text("utf-8")
    (section,) = re.findall(rf"^## {heading}\n(.*?)^## ", page, re.M | re.S)
    return re.findall(r"^```sh\n(.*?)^```", section, re.M | re.S)


def shell(script, cwd):
    return subprocess.run(["bash", "-ec", script], cwd=cwd, capture_output=True, encoding="utf-8", timeout=900)


@pytest.fixture
def receiver(built_cli, tmp_path, monkeypatch):
    """The folder of the first guide, with its receiver running on the command of this checkout."""
    if os.name == "nt":
        pytest.skip("the guide is written for a shell on Linux or macOS")
    monkeypatch.setenv("PATH", str(built_cli.parent), prepend=os.pathsep)
    _install, serve, *_ = shown("Move files")
    process = subprocess.Popen(
        ["bash", "-ec", serve], cwd=tmp_path, stdout=subprocess.PIPE, encoding="utf-8", start_new_session=True
    )
    try:
        assert process.stdout
        assert any(json.loads(line)["event"] == "ready" for line in process.stdout), "serve ended before it was ready"
        yield tmp_path / "peerdrop-test"
    finally:
        os.killpg(process.pid, signal.SIGTERM)
        process.communicate()


def test_the_first_guide_moves_a_file(receiver):
    _install, _serve, send, check, interrupt = shown("Move files")
    # Each block runs in its own shell, as an agent runs them.
    sent, checked = shell(send, receiver), shell(check, receiver)
    assert (sent.returncode, checked.returncode) == (0, 0), sent.stderr + checked.stderr
    replies = [json.loads(line) for line in (sent.stdout + checked.stdout).splitlines()]
    assert [reply.get("state") for reply in replies] == [None, "arrived", "arrived"]
    assert [path.name for path in (receiver / "inbox").iterdir()] == ["sample.bin"]
    # `check` may fail here: the receiver has not settled the cut yet. The last line compares the files.
    done = shell("set +e\n" + interrupt, receiver)
    assert done.returncode == 0, done.stderr
    _token, cut, retried = [json.loads(line) for line in done.stdout.splitlines()]
    assert cut["id"] == "big" and cut["state"] != "arrived"
    assert retried["state"] == "arrived"
    kept = {path.name for path in (receiver / "inbox").iterdir() if not path.name.startswith(".")}
    assert kept == {"sample.bin", "big.bin"}


@pytest.mark.skipif(
    os.getenv("GITHUB_EVENT_NAME") not in ("schedule", "workflow_dispatch"),
    reason="builds the released crate from crates.io, so it runs each night",
)
def test_the_first_guide_puts_the_released_library_into_a_program(receiver, tmp_path, monkeypatch):
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "target"))
    make, send, again = shown("Put a peer into an app")
    sample = "head -c 1024 /dev/urandom > sample.bin\n"  # The job before this one leaves it.
    done = shell(sample + make + send, receiver)
    assert done.returncode == 0, done.stderr
    assert "arrived: true" in done.stdout
    done = shell(again, receiver)
    assert (done.returncode, done.stdout.strip()) == (1, "arrived: false"), done.stderr
    assert [path.name for path in (receiver / "app-inbox").iterdir()] == ["sample.bin"]

    # A program made with the first library of protocol 2.0 moves to this release with its code unchanged.
    (version,) = set(re.findall(r"peerdrop@(\S+)", make))
    (receiver / "app").rename(receiver / "new")
    upgrade = f"cargo add --manifest-path app/Cargo.toml peerdrop@{version}\nrm app.secret\n"
    done = shell("rm app.secret\n" + make.replace(version, "0.3.0") + send + upgrade + send, receiver)
    assert done.returncode == 0, done.stderr
    assert done.stdout.count("arrived: true") == 2
    # The inbox numbers a name that is taken, and the page's `cmp` sees only the first file.
    copies = [path.read_bytes() for path in (receiver / "app-inbox").iterdir()]
    assert copies == [(receiver / "sample.bin").read_bytes()] * 3
