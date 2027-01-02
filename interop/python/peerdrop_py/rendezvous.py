"""Finding the peer behind a code on another network, by volunteers (v2 §11.12).

An experiment without an outside review: only a person turns it on. `where` is what the person chose
before the code: the merged list of §11.8 that this peer holds, or the `Directory` of a group. Nothing
here goes from one to the other.
"""

import asyncio
import json
import re
import socket
import ssl
import time
from contextlib import asynccontextmanager, suppress
from dataclasses import dataclass, field

from blake3 import blake3

from .rules import Lost, Malformed
from .v2 import capability, relays
from .v2 import rendezvous as rules
from .v2.code import LONGEST, Code

WITHIN = 10  # seconds for a whole lookup, and for a round of registrations
ONE = 4  # seconds for one request
NAME = 2  # seconds for one name: one without an answer in each of the three groups leaves time to ask
AFTER_A_HINT = 2  # seconds that other volunteers have to say something else
HOLDERS = 3  # volunteers that shall hold a hint
CODES = 3  # that a listener makes before it gives up


@dataclass(frozen=True)
class Directory:
    """The one of a group. Its token stays out of the repr and of every error."""

    url: str
    access: str = field(repr=False)

    def __post_init__(self):
        rules.directory_address(self.url)
        if not isinstance(self.access, str) or not re.fullmatch("[0-9a-f]{64}", self.access):
            raise ValueError("bad access token")


class World:
    """What this reaches. A test puts another one in its place."""

    trust: ssl.SSLContext | None = None  # else what this system trusts for the web

    def now(self) -> float:
        return time.time()

    async def sleep(self, seconds: float):
        await asyncio.sleep(seconds)

    def public(self, address: str) -> bool:
        return rules.public(address)

    async def resolve(self, name: str, port: int) -> list[str]:
        try:
            async with asyncio.timeout(NAME):
                return await self.look_up(name, port)
        except OSError:  # also a timeout
            return []

    async def look_up(self, name: str, port: int) -> list[str]:
        found = await asyncio.get_running_loop().getaddrinfo(name, port, type=socket.SOCK_STREAM)
        return list(dict.fromkeys(str(address[0]) for *_, address in found))

    async def connect(self, address: str, port: int, name: str):
        """To the address that was checked, so that no second lookup leads elsewhere."""
        trust = self.trust or ssl.create_default_context()
        return await asyncio.open_connection(address, port, ssl=trust, server_hostname=name, limit=4096)


class _Volunteers:
    def __init__(self, peer, where, world):
        self.directory = where if isinstance(where, Directory) else None
        if self.directory:
            host, _ = rules.directory_address(self.directory.url)
            # This peer has no DNS server of its own, so no other policy but `private_only` needs one.
            if not rules.asks_directory(peer.route_policy, host, dns=False):
                raise ValueError("this route policy allows no directory there; private_only needs its IP address")
        elif not rules.asks_volunteers(peer.route_policy):
            raise ValueError("this route policy allows no volunteers")
        if not peer.throwaway:
            raise ValueError("a meeting by volunteers needs a peer with a throwaway key")
        self.world = world
        self._key = blake3(b"peerdrop-py rendezvous" + peer.throwaway).digest()
        if self.directory:
            self.entries = {}
            return
        now = int(world.now())
        read = [relays.read(entry, now) for entry in relays.merge([where], now)]
        self.entries = {entry.key: entry for entry in read if "rendezvous" in entry.roles}

    def valid(self) -> list[str]:
        """The keys of those whose entry is valid now: one may end while a code is shown."""
        if self.directory:
            return [self.directory.url]
        now = self.world.now()
        return [key for key, entry in self.entries.items() if now < entry.expires]

    def at(self, key: str) -> tuple[str, int]:
        """The host and port of a volunteer, or of the directory."""
        return rules.directory_address(self.directory.url) if self.directory else _place(self.entries[key].url)

    def secret(self, key: str, locator: str) -> str:
        """Another one at each volunteer, and the same again at the same one."""
        return blake3(f"{key} {locator}".encode(), key=self._key).hexdigest()

    async def places(self, locator: str, bucket: int, names: dict[str, asyncio.Task]) -> dict[str, list[str]]:
        """The volunteers for this bucket, the first first, with their addresses. The buckets of one search
        share `names`, the lookups by key: one that hangs keeps a thread, so each name gets one only."""
        if self.directory:
            host, port = self.at(self.directory.url)
            addresses = [host] if rules.is_address(host) else await self.world.resolve(host, port)
            return {self.directory.url: addresses} if addresses else {}
        order = rules.ranking(self.valid(), locator, bucket)[: rules.NAMES]
        places, networks = {}, set()
        for at in range(0, len(order), rules.PLACES):
            some = order[at : at + rules.PLACES]
            for key in some:
                if key not in names:
                    names[key] = asyncio.create_task(self.world.resolve(*_place(self.entries[key].url)))
            found = await asyncio.gather(*(names[key] for key in some))
            for key, addresses in zip(some, found):
                if len(places) < rules.PLACES:
                    if reached := rules.takes_place(addresses, networks, self.world.public):
                        places[key] = reached
            if len(places) == rules.PLACES:
                break
        return places

    async def ask(self, key: str, addresses, message: dict) -> dict:
        """Its answer. A missing answer has no reason."""
        name, port = self.at(key)
        if self.directory:
            message = message | {"access": self.directory.access}
        host = f"[{name}]" if ":" in name else name
        body = json.dumps(message, separators=(",", ":")).encode()
        head = f"POST /{rules.PATH} HTTP/1.0\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\n"
        try:
            async with asyncio.timeout(ONE):
                reader, writer = await self._connect(addresses, port, name)
                try:
                    writer.write(f"{head}Content-Length: {len(body)}\r\n\r\n".encode() + body)
                    status = await reader.readuntil(b"\r\n\r\n")
                    if not re.match(rb"HTTP/1\.[01] 200 ", status):
                        raise ValueError("no answer")
                    raw = b""
                    while part := await reader.read(rules.MAX_BYTES + 1 - len(raw)):
                        raw += part
                    if len(raw) > rules.MAX_BYTES:
                        raise ValueError("too long")
                    return rules.answer(raw)
                finally:
                    writer.close()
        except (OSError, EOFError, ValueError, Malformed, asyncio.LimitOverrunError):  # a timeout is an OSError
            return {"type": "x-rendezvous_refused", "reason": None}

    async def _connect(self, addresses, port, name):
        for address in addresses[:-1]:
            with suppress(OSError):
                return await self.world.connect(address, port, name)
        return await self.world.connect(addresses[-1], port, name)


def _directory_error(reason: str | None) -> Exception:
    if reason == "denied":
        return ValueError("the directory refused the access token; ask its owner for the one of now")
    if reason == "taken":
        return Lost("the code is taken at the directory; make a new one")
    if reason == "busy":
        return Lost("the directory is busy, as in its first ten minutes; nobody else was asked")
    return Lost("the directory did not answer; nobody else was asked")


def _place(url: str) -> tuple[str, int]:
    name, _, port = url.removeprefix("https://").removesuffix("/").partition(":")
    return name, int(port or 443)


class _Shown:
    """One code of the listener, and who may hold its hint."""

    def __init__(self, volunteers, code, hint, ends):
        self.volunteers, self.code, self.hint, self.ends = volunteers, code, hint, ends
        self.asked, self.taken = {}, False
        self.reason = None

    async def _hold(self, key, addresses) -> bool:
        seconds = self._left()
        if seconds < 1:
            return False
        self.asked[key] = addresses  # also without an answer it may hold the hint
        locator = self.code.locator
        answer = await self.volunteers.ask(key, addresses, {
            "type": "x-rendezvous_register", "locator": locator, "hint": self.hint,
            "owner": self.volunteers.secret(key, locator), "seconds": seconds,
        })  # fmt: skip
        self.taken |= answer.get("reason") == "taken"
        if self.volunteers.directory:
            self.reason = answer.get("reason")
        return answer["type"] == "x-rendezvous_held" and answer["seconds"] > 0

    def _left(self) -> int:
        return min(rules.BUCKET, int(self.ends - self.volunteers.world.now()))

    async def register(self) -> bool:
        """Whether enough volunteers of the bucket of now hold the hint."""
        valid, held = len(self.volunteers.valid()), []

        async def hold(key, addresses):  # each counts at once, also if the time ends before the others
            held.append(await self._hold(key, addresses))

        with suppress(TimeoutError):
            async with asyncio.timeout(WITHIN):
                self.bucket = int(self.volunteers.world.now()) // rules.BUCKET
                places = list((await self.volunteers.places(self.code.locator, self.bucket, {})).items())
                await asyncio.gather(*(hold(*place) for place in places[:HOLDERS]))
                await asyncio.gather(*(hold(*place) for place in places[HOLDERS:][: held.count(False)]))
        return self._left() > 0 and not self.taken and rules.enough(valid, held.count(True))

    async def renew(self, codes, expires):
        """Registers at the volunteers of each new bucket, while the code works."""
        world = self.volunteers.world
        while True:
            # The first answers may already have crossed into the next bucket.
            await world.sleep(max(0, (self.bucket + 1) * rules.BUCKET + 1 - world.now()))
            if self._left() < 1:
                return
            if not await self.register() and self.volunteers.directory:
                if await asyncio.to_thread(codes.close, self.code.slot, expires):
                    raise _directory_error(self.reason)
                return

    async def release(self):
        locator = self.code.locator
        await asyncio.gather(*(
            self.volunteers.ask(key, addresses, {
                "type": "x-rendezvous_release", "locator": locator,
                "owner": self.volunteers.secret(key, locator),
            })
            for key, addresses in self.asked.items()
        ))  # fmt: skip


@asynccontextmanager
async def showing(peer, where, lifetime: float = 600, world=None):
    """Makes a code for `peer`, which listens with `short_code` on, and has `where` hold where it is
    until this ends. Gives the code. Raises `Lost` if too few take it, and `ValueError` if this peer may
    not ask there."""
    world = world or World()
    volunteers = _Volunteers(peer, where, world)
    # This peer has no relay, so its hint holds addresses only.
    hint = rules.write_hint(peer.id, [], peer.endpoint.addr().direct_addresses(), world.public)
    for attempt in range(CODES):
        ends = world.now() + min(lifetime, LONGEST)
        code, expires = await asyncio.to_thread(
            peer.codes.open_with_expiry, capability.X_SHORT_CODE, lifetime, ring=True
        )
        shown = _Shown(volunteers, code, hint, ends)
        try:
            if await shown.register():
                try:
                    async with asyncio.TaskGroup() as tasks:
                        renewing = tasks.create_task(shown.renew(peer.codes, expires))
                        try:
                            yield code
                        finally:
                            renewing.cancel()
                except BaseExceptionGroup as errors:
                    if len(errors.exceptions) == 1:
                        raise errors.exceptions[0] from None
                    raise
                return
        finally:
            await shown.release()
        if volunteers.directory and (not shown.taken or attempt == CODES - 1):
            raise _directory_error(shown.reason)
        if not shown.taken:
            break
    raise Lost("too few volunteers answered; meet on one network, or send a link")


async def find(peer, code: Code, where, world=None):
    """The link of the one peer that shows `code` at `where`. If they name two, one of them may
    be after the code, so it is neither. Raises `ValueError` then, and `Lost` if nobody is found."""
    locator = code.locator
    if not locator:
        raise ValueError("a code with one number works on one network only")
    world = world or World()
    volunteers = _Volunteers(peer, where, world)
    hints, reasons = set(), set()
    asking = []

    async def ask(key, addresses):
        secret = volunteers.secret(key, locator)
        message = {"type": "x-rendezvous_lookup", "locator": locator, "caller": secret}
        return await volunteers.ask(key, addresses, message)

    try:
        async with asyncio.timeout(WITHIN) as limit:
            every = [0] if volunteers.directory else rules.buckets(world.now())
            names = {}
            found = await asyncio.gather(*(volunteers.places(locator, bucket, names) for bucket in every))
            once = {key: addresses for places in found for key, addresses in places.items()}
            asking = [asyncio.create_task(ask(*place)) for place in once.items()]
            for answered in asyncio.as_completed(asking):
                answer = await answered
                reasons.add(answer.get("reason"))
                if answer["type"] != "x-rendezvous_hint":
                    continue
                if not hints:
                    soon = asyncio.get_running_loop().time() + AFTER_A_HINT
                    limit.reschedule(min(soon, limit.when() or soon))
                hints.add(answer["hint"])
                if len(hints) > 1:
                    raise ValueError("volunteers name two devices for this code; make a new code")
    except TimeoutError:
        pass
    finally:
        for task in asking:
            task.cancel()
    if not hints:
        if "crowded" in reasons:
            raise Lost("this code was already asked for; make a new one")
        if volunteers.directory:
            if "unknown" in reasons:
                raise Lost("the directory knows no such code")
            raise _directory_error(next(iter(reasons), None))
        raise Lost("no volunteer knows this code")
    link = rules.read_hint(hints.pop(), world.public)
    if volunteers.directory:  # the policy comes before any name; this peer has no relay
        link = rules.usable(link, peer.route_policy, relays=False, own=(), dns=False)
        if not link.addrs:
            raise ValueError("the hint leaves no way that this peer may use")
    # This peer never dials a relay. It only needs the names to avoid another lookup on a retry (§11.12).
    async with peer._checking_relays:
        checked = set()
        for relay in link.relays:
            name, port = rules.relay_name(relay)
            name = name.lower()
            if name in checked or name in peer._checked_relays:
                continue
            addresses = await world.resolve(name, port)
            if not addresses or not all(map(world.public, addresses)):
                raise ValueError("the hint names a relay at an address that is not public")
            checked.add(name)
        peer._checked_relays.update(checked)
    return link
