"""sendme.py - Move two small, known collections from and to the pinned sendme release over loopback.

sh interop/studies/isolated.sh sendme "$SENDME"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import base64
from contextlib import asynccontextmanager
import ctypes
import os
from pathlib import Path
import shutil
import signal
from subprocess import DEVNULL, PIPE

from blake3 import blake3
from iroh import iroh_ffi as iroh

from lab import check_lab, child

ALPN = b"/iroh-bytes/4"
V4 = "127.0.0.1:31415"
V6 = "[::1]:31415"
# Postcard: no relay, two loopback addresses. 31415 is the varint b7 f5 01.
PORT = bytes.fromhex("b7 f5 01")
ADDRESSES = b"\0\2\0\x7f\0\0\1" + PORT + b"\1" + bytes(15) + b"\1" + PORT
SINGLE = {"sample.bin": bytes(range(256)) * 3}
TREE = {"bundle/a": b"first", "bundle/sub/b": bytes(range(256)) * 4}
# The only two requests the pinned receiver makes: the sizes, then every blob. Each blob is one
# chunk, so the whole collection answers both.
REQUESTS = tuple(bytes.fromhex(x) for x in ("020001000101ffffffffffffffffff01", "01000100"))
# Stands where the ticket goes on the command line that other processes can read.
PLACEHOLDER = "ticket-on-stdin"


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


def collection(files):
    """The root hash and the whole response for a collection of these files."""
    names = b"".join(bytes([len(name)]) + name.encode("ascii") for name in files)
    blobs = [b"CollectionV0." + bytes([len(files)]) + names, *files.values()]
    assert all(len(blob) <= 1024 for blob in blobs)  # one BLAKE3 chunk, so no proofs
    links = b"".join(blake3(blob).digest() for blob in blobs)
    return blake3(links).digest(), b"".join(len(b).to_bytes(8, "little") + b for b in (links, *blobs))


@asynccontextmanager
async def provide(files, fault=None):
    """Offer one collection on loopback. Yields its ticket and an event set once a stall begins."""
    options = iroh.EndpointOptions(
        preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0", alpns=[ALPN]
    )
    ep = await iroh.Endpoint.bind(options)
    root, body = collection(files)
    sent = {"corrupt": body[:-1] + bytes([body[-1] ^ 1]), "truncated": body[:-1]}.get(fault, body)
    stalled = asyncio.Event()

    async def serve():
        while incoming := await ep.accept_next():
            conn = await (await incoming.accept()).connect()
            for expected in REQUESTS:
                stream = await conn.accept_bi()
                asked = await stream.recv().read_to_end(64)
                assert asked == b"\x00" + root + expected, "unexpected request"
                send = stream.send()
                if expected == REQUESTS[-1] and fault == "stall":
                    await send.write_all(sent[: len(sent) // 2])
                    stalled.set()
                    await conn.closed()
                    return
                # The sizes come from the true response, so a fault reaches the download itself.
                await send.write_all(sent if expected == REQUESTS[-1] else body)
                await send.finish()
            await conn.closed()

    port, varint = int(ep.bound_sockets()[0].rsplit(":", 1)[1]), bytearray()
    while port > 127:
        varint.append(port & 127 | 128)
        port >>= 7
    varint.append(port)
    # Postcard: no relay, one loopback address, HashSeq.
    raw = b"\0" + bytes(ep.id().to_bytes()) + b"\0\1\0\x7f\0\0\1" + varint + b"\1" + root
    task = asyncio.ensure_future(serve())
    try:
        if fault == "unavailable":
            await ep.close()
        yield "blob" + base64.b32encode(raw).decode().rstrip("=").lower(), stalled
    finally:
        task.cancel()
        results = await asyncio.gather(task, return_exceptions=True)
        await ep.close()
        # A receiver that gave up may break the connection. A request we did not expect may not pass.
        if isinstance(results[0], AssertionError):
            raise results[0]


def hand_over(program, args):
    """Start the release with a placeholder, and put the ticket from stdin into its memory alone.

    It takes a ticket as an argument only. Before its first instruction, move the argument table
    down the new stack and point the last argument at the ticket in the gap. The command line that
    the kernel shows still holds the placeholder. Linux on x86-64, in the lab only."""
    ticket = sys.stdin.buffer.read(1025).strip() + b"\0"
    assert ticket.startswith(b"blob") and len(ticket) <= 1024
    libc = ctypes.CDLL(None, use_errno=True)
    libc.ptrace.restype = ctypes.c_long
    libc.ptrace.argtypes = ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p

    def trace(request, pid=0, data=None):
        if libc.ptrace(request, pid, None, data):
            raise OSError(ctypes.get_errno(), "ptrace")

    pid = os.fork()
    if not pid:
        trace(0)  # PTRACE_TRACEME
        os.execv(program, [program, *args, PLACEHOLDER])
    signal.signal(signal.SIGINT, signal.SIG_IGN)  # a cancel is for the receiver
    try:
        assert os.WIFSTOPPED(os.waitpid(pid, 0)[1])
        registers = (ctypes.c_ulonglong * 27)()
        trace(12, pid, registers)  # PTRACE_GETREGS
        stack = registers[19]
        with open(f"/proc/{pid}/mem", "r+b", buffering=0) as memory:

            def word(index):
                memory.seek(stack + 8 * index)
                return int.from_bytes(memory.read(8), "little")

            count = word(0)
            end = count + 2
            while word(end):  # the environment
                end += 1
            end += 1
            while word(end):  # the auxiliary vector
                end += 2
            memory.seek(stack)
            table = bytearray(memory.read(8 * (end + 2)))
            registers[19] = stack - (len(ticket) + 31 & ~15)  # stays aligned to 16
            table[8 * count : 8 * count + 8] = (registers[19] + len(table)).to_bytes(8, "little")
            memory.seek(registers[19])
            memory.write(table + ticket)
        trace(13, pid, registers)  # PTRACE_SETREGS
        shown = Path(f"/proc/{pid}/cmdline").read_bytes()
        assert PLACEHOLDER.encode() in shown and ticket[:-1] not in shown
        trace(17, pid)  # PTRACE_DETACH
    except BaseException:
        os.kill(pid, signal.SIGKILL)
        raise
    raise SystemExit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))


async def app_fetch(files, folder, fault=None):
    """Let the pinned release fetch a collection into `folder`. Returns its exit status."""
    async with provide(files, fault) as (ticket, stalled):
        process = await asyncio.create_subprocess_exec(
            sys.executable, "-B", __file__, "--hand-over", "/app",
            "receive", "--relay", "disabled", "--no-progress",
            "--magic-ipv4-addr", "127.0.0.1:0", "--magic-ipv6-addr", "[::1]:0",
            cwd=folder, stdin=PIPE, stdout=DEVNULL, stderr=DEVNULL, start_new_session=True,
        )  # fmt: skip
        try:
            assert process.stdin
            process.stdin.write(ticket.encode())
            process.stdin.close()
            if fault == "stall":
                await asyncio.wait_for(stalled.wait(), timeout=10)
                os.killpg(process.pid, signal.SIGINT)
            return await asyncio.wait_for(process.wait(), timeout=45)
        finally:
            if process.returncode is None:
                os.killpg(process.pid, signal.SIGKILL)
                await process.wait()


async def to_app(files, case, fault=None):
    """One fetch by the app, checked in its own destination."""
    iroh.uniffi_set_default_event_loop(asyncio.get_running_loop())  # ty: ignore[invalid-argument-type]
    folder = Path(case)
    folder.mkdir()
    existing = folder / list(files)[-1]
    if case == "conflict":
        existing.parent.mkdir(parents=True, exist_ok=True)
        existing.write_bytes(b"existing")
    status = await app_fetch(files, folder, fault)
    store = list(folder.glob(".sendme-recv-*"))
    exported = {p.relative_to(folder).as_posix(): p.read_bytes() for p in folder.rglob("*") if p.is_file()}
    exported = {name: data for name, data in exported.items() if not name.startswith(".sendme-recv-")}
    if case == "conflict":
        assert status == 1 and existing.read_bytes() == b"existing"
        # Its export is not all or nothing: files before the taken name stay.
        assert exported == files | {list(files)[-1]: b"existing"}
    elif fault:
        assert status == (130 if fault == "stall" else 1) and not exported, (status, len(exported))
    else:
        assert status == 0 and exported == files and not store, status
    checked = f"{len(exported)} files checked {sum(map(len, exported.values()))} bytes"
    result = "existing-kept" if case == "conflict" else "nothing-exported" if fault else checked
    # A receiver that fails or is cancelled leaves the data it got. Removing it is the adapter's job.
    for leftover in store:
        shutil.rmtree(leftover)
    print("fetch-by-app", case, result, "removed-its-store" if store else "no-store-left", flush=True)


def export(files):
    for name, data in files.items():
        path = Path("out") / name  # names are keys from the local fixture
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as dest:
            dest.write(data)


async def run_to_app():
    await to_app(SINGLE, "single")
    await to_app(TREE, "tree")
    await to_app(TREE, "conflict")
    for case, fault in (("corrupt", "corrupt"), ("truncated", "truncated"), ("cancel", "stall")):
        await to_app(TREE, case, fault)
    await to_app(TREE, "unavailable", "unavailable")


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
    if sys.argv[1:2] == ["--hand-over"]:
        hand_over(sys.argv[2], sys.argv[3:])
    check_lab("sendme")
    asyncio.run(asyncio.wait_for(run(), timeout=15))
    asyncio.run(asyncio.wait_for(run_to_app(), timeout=75))
