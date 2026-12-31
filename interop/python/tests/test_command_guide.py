"""The example in docs/commands.md that acts when files arrive."""

import json
import re
import subprocess
from pathlib import Path

import pytest

GUIDE = Path(__file__).resolve().parents[3] / "docs/commands.md"


def test_each_completed_arrival_is_handled_once(tmp_path, monkeypatch):
    blocks = re.findall(r"```python\n(.*?)```", GUIDE.read_text("utf-8"), re.DOTALL)
    (example,) = [block for block in blocks if "def for_each_arrival" in block]
    names = {}
    exec(example, names)
    done = {"event": "received", "state": "arrived"}
    # Newest first. Two senders may choose the same delivery ID.
    rows = [
        done | {"fingerprint": "localsend", "id": "1"},
        done | {"peer": "b", "id": "1"},
        done | {"peer": "a", "id": "1", "saved": ["$(calc)"]},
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
    assert [(row.get("peer"), row["id"]) for row in handled] == [("a", "1"), ("b", "1"), (None, "1")]
    ask(handled.append)
    assert len(handled) == 3
