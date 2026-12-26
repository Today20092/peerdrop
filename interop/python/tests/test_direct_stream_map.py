"""Non-normative direct-binding mapping. Opaque handles and delivery order are independent."""

import asyncio
import io

import pytest
from blake3 import blake3
from peerdrop_py.rules import ItemFailed, read_file_body
from peerdrop_py.v2 import hello, link, route
from peerdrop_py.v2.data import Header, read_header
from peerdrop_py.v2.negotiated import Negotiated, Unsupported


def mapping(opened):
    next_number = {"initiator": 0, "acceptor": 1}
    controls = {}
    for handle, side, kind in opened:
        if kind == "control":
            if handle in controls:
                raise ValueError("reused handle")
            controls[handle] = next_number[side]
            next_number[side] += 4
    return controls


def test_both_openers_and_overlapping_operations_ignore_native_handle_order():
    opened = [
        (99, "initiator", "control"),
        (50, "initiator", "data"),
        (72, "acceptor", "control"),
        (21, "initiator", "control"),
        (20, "acceptor", "data"),
        (3, "acceptor", "control"),
        (7, "initiator", "control"),
    ]
    ids = mapping(opened)
    assert [ids[handle] for handle in (99, 21, 7, 72, 3)] == [0, 4, 8, 1, 5]
    assert len(set(ids.values())) == len(ids)
    with pytest.raises(ValueError):
        mapping(opened + [opened[0]])


def test_early_normal_end_fails_one_item_while_the_other_completes():
    payload = b"example"

    async def receive(transfer, truncate):
        header = Header(transfer, "item", 0, len(payload))
        body = payload[:2] if truncate else payload + blake3(payload).digest()
        stream = io.BytesIO(header.encode() + body)

        async def read(n):
            await asyncio.sleep(0)  # interleave two streams with the same item ID
            return stream.read(min(n, 3))

        got = await read_header(read)
        assert got == header
        staged = bytearray()
        try:
            await read_file_body(read, got.body_len, {"size": len(payload)}, got.offset, blake3(), staged.extend)
        except ItemFailed as error:
            return got.transfer, error.reason
        return got.transfer, bytes(staged)

    async def both():
        return await asyncio.gather(receive("a", True), receive("b", False))

    assert asyncio.run(both()) == [("a", "not_received"), ("b", payload)]


def test_a_reset_before_the_header_cannot_be_assigned_to_an_item():
    async def reset(_):
        raise ConnectionResetError

    with pytest.raises(ConnectionResetError):
        asyncio.run(read_header(reset))


def test_direct_hint_cannot_redirect_an_existing_iroh_reader():
    # Draft binding hints have separate names even when the numeric ports are the same.
    invite = "peerdrop://v2/" + "ab" * 32 + "?m=push"
    extra = "&x-lan-quic=192.0.2.2:5555&x-lan-tcp=192.0.2.2:5555"
    assert link.parse(invite + extra) == link.parse(invite)
    native = invite + "&a=192.0.2.2:7777"
    assert link.parse(native + extra) == link.parse(native)
    with pytest.raises(ValueError):
        link.parse(native + "&x-lan-quic=%GG")


def test_direct_path_cannot_supply_an_unnegotiated_feature_or_override_policy():
    ours = hello.ours(route_policy="direct_only")
    baseline = dict(ours, capabilities=[], route_policy="local_only")
    session = Negotiated("ab" * 32, ours, baseline)
    assert session.routes.control_on("lan_direct")
    assert not session.routes.control_on("other_direct")
    assert not session.routes.control_on("public_relay")
    for feature in ("token", "delivery", "multi_transfer", "fetch", "pause", "paged_manifest", "bao_ranges"):
        with pytest.raises(Unsupported):
            session.require(feature)
    with pytest.raises(ValueError):
        route.enforced("local_only")  # the current Python endpoint cannot enforce this before dial
