"""An ordinary v2 peer can still talk to an app which offers its own holding experiment."""

import pytest
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import frames, hello, messages
from peerdrop_py.v2.negotiated import Negotiated, Unsupported


@pytest.mark.parametrize("name", ["x-hold", "x-hold-cancel", "x-hold-release", "x-hold-copies", "x-hold-ended"])
def test_an_optional_hold_does_not_enable_handoff_or_block_live_transfer(name):
    ours = hello.ours(route_policy="direct_only")
    remote = dict(ours, capabilities=["multi_transfer", "delivery", name])
    body = frames.encode(remote, frames.GREETING)[4:]
    theirs = messages.decode(body, frames.GREETING)
    session = Negotiated("ab" * 32, ours, theirs)
    session.require("delivery")
    session.require("multi_transfer")
    with pytest.raises(Unsupported):
        session.require(name)
    with pytest.raises(Malformed):
        messages.decode(frames.encode({"type": name}, frames.GREETING)[4:], frames.GREETING)
