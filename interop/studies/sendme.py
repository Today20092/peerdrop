"""sendme.py - Fetch two small, known collections from the pinned sendme release over loopback.

sh interop/studies/isolated.sh sendme "$SENDME"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import base64
from pathlib import Path
from subprocess import DEVNULL, PIPE

from lab import check_lab, child, show_help

if __name__ == "__main__":
    show_help(__doc__, "SENDME")

from blake3 import blake3
from iroh import iroh_ffi as iroh

ALPN = b"/iroh-bytes/4"
V4 = "127.0.0.1:31415"
V6 = "[::1]:31415"
# Postcard: no relay, two loopback addresses. 31415 is the varint b7 f5 01.
PORT = bytes.fromhex("b7 f5 01")
ADDRESSES = b"\0\2\0\x7f\0\0\1" + PORT + b"\1" + bytes(15) + b"\1" + PORT
SINGLE = {"sample.bin": bytes(range(256)) * 3}
TREE = {"bundle/a": b"first", "bundle/sub/b": bytes(range(256)) * 4}


def selected(data):
    return len(data) == 65 + len(ADDRESSES) + 1 and data[0] == 0 and data[33:-32] == ADDRESSES + b"\1"


def ticket(pipe):
    # Accept just the provider started here and only its fixed, direct HashSeq profile.
    for _ in range(12):
        line = pipe.readline(512)
        if line.startswith(b"sendme receive blob"):
            encoded = line.split()[2][4:]
            data = base64.b32decode(encoded.upper() + b"=" * (-len(encoded) % 8))
            if selected(data):
                assert not selected(data[:33] + b"\0\0" + data[-33:])  # no address
                assert not selected(data[:-33] + b"\0" + data[-32:])  # raw
                return iroh.EndpointId.from_string(data[1:33].hex()), data[-32:]
            break
    raise RuntimeError("unsupported lab ticket")


def verify(body, root, files):
    # Each whole blob fits one BLAKE3 chunk. Larger files require a complete Bao implementation.
    def read(digest):
        nonlocal body
        size = int.from_bytes(body[:8], "little")
        if len(body) < 8 + size or size > 1024:
            raise ValueError("size")
        value, body = body[8 : 8 + size], body[8 + size :]
        if blake3(value).digest() != digest:
            raise ValueError("digest")
        return value

    links = read(root)
    if len(links) != 32 * (1 + len(files)):
        raise ValueError("link count")
    names = b"".join(bytes([len(name)]) + name.encode("ascii") for name in files)
    if read(links[:32]) != b"CollectionV0." + bytes([len(files)]) + names:
        raise ValueError("unexpected collection")
    checked = {name: read(links[i * 32 : (i + 1) * 32]) for i, name in enumerate(files, 1)}
    if body:
        raise ValueError("trailing bytes")
    return checked


async def fetch(ep, source, fixture):
    # A pipe is the only ticket handoff. Never put a ticket into process arguments or output.
    with child(
        "send",
        "--relay",
        "disabled",
        "--ticket-type",
        "addresses",
        "--no-progress",
        "--magic-ipv4-addr",
        V4,
        "--magic-ipv6-addr",
        V6,
        "-j",
        "1",
        source,
        stdin=DEVNULL,
        stdout=PIPE,
        stderr=DEVNULL,
    ) as p:
        peer, root = ticket(p.stdout)
        conn = await ep.connect(iroh.EndpointAddr(peer, None, [V4]), ALPN)
        try:
            # Cancel before reading, then fetch again on a fresh stream.
            for cancel in (True, False):
                request = await conn.open_bi()
                await request.send().write_all(b"\x00" + root + bytes.fromhex("01000100"))  # GetRequest::all
                await request.send().finish()
                if cancel:
                    await request.recv().stop(0)
                    continue
                body = await request.recv().read_to_end(4096)
                for invalid in (body[:-1], body + b"!", body[:-1] + bytes([body[-1] ^ 1])):
                    try:
                        verify(invalid, root, fixture)
                    except ValueError:
                        continue
                    raise AssertionError("invalid response accepted")
                return verify(body, root, fixture)
        finally:
            conn.close(0, b"")


def export(files):
    for name, data in files.items():
        path = Path("out") / name  # names are keys from the local fixture
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as dest:
            dest.write(data)


async def run():
    iroh.uniffi_set_default_event_loop(asyncio.get_running_loop())  # ty: ignore[invalid-argument-type]
    options = iroh.EndpointOptions(
        preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0"
    )
    ep = await iroh.Endpoint.bind(options)
    try:
        for source, fixture in (("sample.bin", SINGLE), ("bundle", TREE)):
            for name, payload in fixture.items():
                path = Path(name)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(payload)
            files = await fetch(ep, source, fixture)
            assert files == fixture
            export(files)
            try:
                export(files)
            except FileExistsError:
                pass
            else:
                raise AssertionError("destination overwritten")
            for name, data in fixture.items():
                assert (Path("out") / name).read_bytes() == data
            print("fetch-from-app", len(files), "files checked", sum(map(len, files.values())), "bytes", flush=True)
    finally:
        await ep.close()


if __name__ == "__main__":
    check_lab("sendme")
    asyncio.run(asyncio.wait_for(run(), timeout=15))
