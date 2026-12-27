"""Exercise the optional lab helpers without external programs, browsers or a network."""

from hashlib import sha256
from importlib import import_module
from pathlib import Path
from subprocess import PIPE
import sys
from types import SimpleNamespace

import pytest


@pytest.fixture
def study(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "studies"))
    return import_module


def test_lab_rejects_a_different_build_before_running_it(tmp_path, study):
    binary = tmp_path / "fixture"
    binary.write_bytes(b"known")
    expected = sha256(b"known").hexdigest()
    lab = study("lab")
    lab.check_binary(binary, expected)
    binary.write_bytes(b"other")
    with pytest.raises(RuntimeError, match="unexpected release binary"):
        lab.check_binary(binary, expected)


@pytest.mark.parametrize("abort", [False, True])
def test_reaps_helper_and_closes_its_pipes(abort, study):
    with study("lab").child(
        "-c", "import sys; sys.stdin.read()", program=sys.executable, stdin=PIPE, stdout=PIPE
    ) as proc:
        assert proc.stdin and proc.stdout
        if not abort:
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0
    assert proc.returncode is not None and proc.stdin.closed and proc.stdout.closed


@pytest.mark.skipif(sys.platform != "linux", reason="LocalSend lab uses a Linux pseudo-terminal")
def test_cancel_before_an_upload_cannot_be_evidence_of_a_checksum_rejection(study):
    # Simulate only a session that reached preparation. No socket or per-file secret.
    ls = study("localsend")
    server = object.__new__(ls.FixtureServer)
    server.session = {"sessionId": "study"}
    server.result = 422
    server.expected = "upload"
    request = SimpleNamespace(
        path=ls.PREFIX + "cancel?sessionId=study", server=server, body=bytes, reply=lambda status: None
    )
    with pytest.raises(AssertionError):
        ls.Receiver.do_POST(request)
    assert not server.complete
