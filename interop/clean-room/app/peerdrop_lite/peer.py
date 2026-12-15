"""One peer: its key, its endpoint, and what both sides of a connection share."""

import asyncio
import contextlib
import os
import secrets
import socket
import sys
from pathlib import Path

from iroh import iroh_ffi as iroh

from . import ALPN, VERSION, route, wire
from .store import Store

HELLO_WAIT = 30  # seconds (§3.4)
LIMITS = {
    "max_control_bytes": 65536,
    "max_list_bytes": 2097152,
    "max_items_per_page": 10000,
    "max_total_items": 10000,
    "max_concurrent_streams": 8,
    "max_path_bytes": 1024,
}
WINDOW = 2 * 1024 * 1024  # of a connection, and so the most that one stream can have (§2.2)


class Lost(Exception):
    """The connection, or its control stream, is over."""


def labels() -> dict:
    name = socket.gethostname()[:256]
    return {"app": "peerdrop-lite", "app_version": VERSION, "device_name": name, "device_kind": "cli"}


def hello(max_bytes=None, about=None) -> dict:
    limits = dict(LIMITS)
    if max_bytes is not None:
        limits |= {"max_file_bytes": max_bytes, "max_transfer_bytes": max_bytes}
    return {"protocol": 2, **(about or {}), "capabilities": [], "limits": limits, "route_policy": "auto"}


class Control:
    """A control stream. One reader at a time, any number of writers."""

    def __init__(self, bi):
        self._send, self._recv, self._writing = bi.send(), bi.recv(), asyncio.Lock()
        self.limits = None  # the effective ones, once both hellos are there

    async def say(self, type, **fields):
        frame = wire.encode({"type": type, **fields})
        try:
            async with self._writing:
                await self._send.write_all(frame)
        except iroh.IrohError as e:
            raise Lost("the connection ended") from e

    async def hear(self, list_may_come, seconds=None) -> dict:
        """The next message. `list_may_come()` is asked once its length is there, and says which limit
        is in force (§3.1)."""
        try:
            async with asyncio.timeout(seconds):
                length = int.from_bytes(await self._recv.read_exact(4))
                if self.limits is None:
                    most = wire.HELLO_BYTES
                else:
                    most = self.limits["max_list_bytes" if list_may_come() else "max_control_bytes"]
                wire.need(length <= most, "a message over the limit")
                payload = await self._recv.read_exact(length) if length else b""
        except iroh.IrohError as e:
            raise Lost("the connection ended") from e
        message = wire.parse(payload)
        if self.limits and message["type"] not in wire.LISTS:
            wire.need(length <= self.limits["max_control_bytes"], "a message over the limit")
        return message

    async def finish(self):
        with contextlib.suppress(iroh.IrohError):
            async with self._writing:
                await self._send.finish()


class Paths(iroh.PathEventCallback):
    """Where a connection runs. iroh may close a local path at once, so each one that opens counts."""

    def __init__(self, conn):
        self.conn, self.was_local, self.lan_only = conn, False, False
        self._watch = conn.watch_path_events(self)
        self.local()

    async def on_event(self, event):
        if not event.is_lagged() and route.is_local(event.remote_addr):
            self.was_local = True

    def local(self) -> bool:
        """Whether the path in use is on the local network."""
        paths = self.conn.paths()
        self.was_local |= any(p.is_ip and route.is_local(p.remote_addr) for p in paths)
        used = [p for p in paths if p.is_selected] or paths
        return bool(used) and all(p.is_ip and route.is_local(p.remote_addr) for p in used)

    def allowed(self) -> bool:
        return not self.lan_only or self.local()

    async def within(self, seconds, good) -> bool:
        end = asyncio.get_running_loop().time() + seconds
        while not good():
            if asyncio.get_running_loop().time() >= end:
                return False
            await asyncio.sleep(0.1)
        return True

    async def local_within(self, seconds) -> bool:
        return await self.within(seconds, lambda: self.local() or self.was_local)

    async def keep(self):
        """Closes the connection when it leaves the paths that both policies allow (§5.2)."""
        while self.allowed():
            await asyncio.sleep(0.1)
        self.conn.close(0, b"")


async def refuse_more(conn):
    """Any control stream but the first is a protocol error on that stream (§4.2)."""
    with contextlib.suppress(iroh.IrohError):
        while True:
            bi = await conn.accept_bi()
            with contextlib.suppress(iroh.IrohError):
                await bi.recv().stop(1)
                await bi.send().reset(1)


async def drop(tasks):
    """Ends tasks, and waits for them."""
    tasks = [t for t in tasks if t]
    for task in tasks:
        task.cancel()
    await asyncio.gather(*tasks, return_exceptions=True)


class Peer:
    """An endpoint with a key that lasts, and no relay and no lookup service."""

    def __init__(self, endpoint, home, lock=None):
        self.endpoint, self.home, self._lock = endpoint, home, lock
        self.id = endpoint.id().to_bytes().hex()

    @classmethod
    async def open(cls, home, listens=False):
        iroh.uniffi_set_event_loop(asyncio.get_running_loop())
        private = Path(home) / "private"
        private.parent.mkdir(parents=True, exist_ok=True)
        private.mkdir(mode=0o700, exist_ok=True)  # also on Windows only for this user
        lock = _only_one(private / "lock") if listens else None
        options = {
            "preset": iroh.preset_minimal(),
            "relay_mode": iroh.RelayMode.disabled(),
            "secret_key": _key(private / "key"),
            "alpns": [ALPN] if listens else [],
        }
        if not listens:
            return cls(await iroh.Endpoint.bind(iroh.EndpointOptions(**options)), private)
        # The same port as last time. A link that was given away then still works, and a peer that has
        # not noticed yet that this one went away and came back finds it at the address that it knows.
        last = private / "port"
        port = last.read_text() if last.exists() else "0"
        try:
            endpoint = await iroh.Endpoint.bind(iroh.EndpointOptions(**options, bind_addr=f"0.0.0.0:{port}"))
        except iroh.IrohError:
            endpoint = await iroh.Endpoint.bind(iroh.EndpointOptions(**options))
        port = next((a.rpartition(":")[2] for a in endpoint.bound_sockets() if not a.startswith("[")), "0")
        last.write_text(port)
        return cls(endpoint, private, lock)

    def store(self) -> Store:
        return Store(self.home / "deliveries.sqlite")

    def addresses(self) -> list:
        found = self.endpoint.addr().direct_addresses()
        return [a for a in found if (ip := route.ip_of(a)) and not ip.is_unspecified]

    async def close(self):
        await self.endpoint.close()
        if self._lock:
            self._lock.close()


def _key(path) -> bytes:
    if not path.exists():
        # A whole key or none, also if two programs start at once.
        new = path.with_name(f"key-{secrets.token_hex(4)}")
        with open(os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as out:
            out.write(secrets.token_bytes(32).hex().encode())
            out.flush()
            os.fsync(out.fileno())
        try:
            os.link(new, path)
        except FileExistsError:
            pass
        finally:
            new.unlink()
    key = bytes.fromhex(path.read_text())
    if len(key) != 32:
        raise ValueError(f"the key file is broken: {path}")
    return key


def _only_one(path):
    """Holds a lock until this process ends, so that one listener has the records."""
    file = open(path, "a+b")
    try:
        if sys.platform == "win32":
            import msvcrt

            file.seek(0)
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        raise RuntimeError("another receiver already runs with this --home") from None
    return file
