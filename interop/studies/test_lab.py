"""Small Linux-only regression cases for the isolated helpers. No browser or network needed."""

from subprocess import PIPE
import sys
from types import SimpleNamespace

import pytest

from lab import child
from localsend import FixtureServer, PREFIX, Receiver


@pytest.mark.parametrize("abort", [False, True])
def test_reaps_helper_and_closes_its_pipes(abort):
    with child("-c", "import sys; sys.stdin.read()", program=sys.executable, stdin=PIPE, stdout=PIPE) as proc:
        assert proc.stdin and proc.stdout
        if not abort:
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0
    assert proc.returncode is not None and proc.stdin.closed and proc.stdout.closed


def test_cancel_before_an_upload_cannot_be_evidence_of_a_checksum_rejection():
    # Simulate only a session that reached preparation. No socket or per-file secret.
    server = object.__new__(FixtureServer)
    server.session = {"sessionId": "study"}
    server.result = 422
    server.expected = "upload"
    request = SimpleNamespace(
        path=PREFIX + "cancel?sessionId=study", server=server, body=bytes, reply=lambda status: None
    )
    with pytest.raises(AssertionError):
        Receiver.do_POST(request)  # ty: ignore[invalid-argument-type]
    assert not server.complete
