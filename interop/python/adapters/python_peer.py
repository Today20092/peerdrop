"""The kit's adapter for `peerdrop_py`: python python_peer.py

The kit starts it, and talks to it in JSON lines on stdin and stdout.
"""

import asyncio
import json
import shutil
import sys
import tempfile
import time
from contextlib import suppress
from dataclasses import asdict
from pathlib import Path
from types import SimpleNamespace

from blake3 import blake3

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from peerdrop_kit.adapter import Unsupported, event, serve, unfinished
from peerdrop_py import rules
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import (
    capability,
    frames,
    hold,
    holding,
    room,
    seal,
    identity,
    link,
    messages,
    preview,
    pull,
    relays,
    route,
    text_intent,
    token,
    trust,
    upload,
)
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.manifest import Snapshot
from peerdrop_py.v2.send import push


async def hold_upload(kept, case, step, reservation):
    """What arrives of one offer, through the code that a stream goes through."""
    offer, sealed = step["upload"]["offer"], bytes.fromhex(case["sealed_hex"])
    size, until, now = len(sealed), step["upload"]["until"], lambda: step["now_ms"]
    try:
        with upload.stage(kept, case["holder"], step["from"], reservation, offer, lambda: step["free"], now) as writer:
            at, before = writer.offset, writer.path.read_bytes()
            arrives = sealed[at:until]
            if step["upload"]["inverted"]:
                arrives = bytes(b ^ 255 for b in arrives)
            stream = asyncio.StreamReader()
            stream.feed_data(arrives + (blake3(before + arrives).digest() if until == size else b""))
            stream.feed_eof()
            header = Header(offer["transfer_id"], "0", at, size - at)
            with suppress(rules.ItemFailed):
                await writer.receive(header, stream, offer["items"][0], blake3(before))
            return {"accepted_from": at, "kept": writer.path.stat().st_size}
    except rules.Declined:
        return {"declined": True}


async def hold_room(home, case) -> list:
    """The replies to the steps of a vector of `rooms` or `uploads` (hold-v2.json)."""
    replies, reserved = [], {}
    trust.Trust(home).pin(case["known"], [], "a phone")
    room.Room(home).open(case["totals"] and room.Totals.of(case["totals"]))
    kept = None
    for step in case["steps"]:
        # A new process each time, so that all it knows is on the disk. But addresses are only in memory.
        if kept is None or "strangers" not in (case["totals"] or {}):
            kept = room.Room(home)
            kept.trust = trust.Trust(home)

        async def decide(_, step=step):
            return room.Answer(**step["app"])

        if "upload" in step:
            session = reserved.get((step["from"], step["upload"]["offer"]["x-peerdrop-hold"]))
            replies.append(await hold_upload(kept, case, step, session))
            continue
        try:
            asked = messages.decode(json.dumps(step["message"]).encode(), frames.GREETING)
            reply, clock = None, lambda step=step: step["now_ms"]
            if asked["op"] in room.OPS:
                ip = step.get("address")
                address = room.address_in(f"[{ip}]:1" if ip and ":" in ip else f"{ip}:1") if ip else room.RELAYED
                args = (asked, case["holder"], step["from"], address, decide, lambda step=step: step["free"])
                reply, _ = await kept.answer(*args, clock)
                if reply and reply["state"] in ("reserved", "partial") and asked["op"] == "reserve":
                    reserved[step["from"], asked["hold_id"]] = asked
        except rules.Malformed:
            reply = "malformed"
        replies.append(reply)
    return replies


async def hold_pickup(home, case) -> list:
    """The replies to the steps of a vector of `pickups` (hold-v2.json)."""
    replies, store, me = [], Store(home), hold._public(bytes.fromhex(case["seed"]))
    (home / "key").write_bytes(bytes.fromhex(case["seed"]))
    # It has a name and no connection: nothing of these steps goes over one.
    endpoint = SimpleNamespace(id=lambda: SimpleNamespace(to_bytes=lambda: bytes.fromhex(me)))
    peer = Peer(endpoint, store)
    peer.route_policy = "auto" if case["auto"] else "direct_only"
    for id in case["known"] + case["blocked"]:
        peer.trust.pin(id, [], id[:16])
    for id in case["blocked"]:
        peer.trust.unpair(id)
    choices, permissions = {}, []
    for statement in case["live"]:
        given = hold.read_permission(statement, me)
        named = () if given.holder == holding.ANY else (given.holder,)
        choices[given.sender] = holding.Choice(named, not named, given.max_sealed_bytes)
        # No step opens an envelope, so any private key does.
        permissions.append(given._asdict() | {"ended": False, "private": "11" * 32, "signed": statement})
    peer.holds._keep(choices, permissions)
    for step in case["steps"]:
        try:
            asked = messages.decode(json.dumps(step["message"]).encode(), frames.GREETING)
            who, clock = (step["from"], room.RELAYED), lambda step=step: step["now_ms"]
            reply, _ = await peer.pickups.answer(asked, *who, clock)
            if not reply and asked["op"] in room.OPS:
                reply, _ = await peer.room.answer(asked, me, *who, peer.hold, peer.hold_free, clock)
        except rules.Malformed:
            reply = "malformed"
        replies.append(reply)
    return replies


class Adapter:
    # From `open` on.
    peer: Peer
    inbox: Path

    def __init__(self):
        self.questions, self.tasks = {}, []

    async def describe(self):
        experiments = [
            capability.X_EXEC_MODE,
            capability.X_SYMLINK,
            capability.X_PREVIEW,
            "x-relay-list",
            "x-text-intent",
            "x-peerdrop-hold",
        ]
        return {"name": "peerdrop_py", "version": "0.1.0", "storage": "durable", "experiments": experiments}

    async def open(self, side, home, inbox, strangers, max_bytes):
        self.inbox, self.home = Path(inbox), Path(home)
        self.peer = peer = await Peer.open(Path(home), side == "acceptor")
        peer.attempts, peer.max_bytes, peer.ask = 1, max_bytes, self.ask
        if strangers == "ask":
            peer.inbox = self.inbox
        if side == "acceptor":
            self.tasks.append(asyncio.create_task(peer.serve()))
        return {"peer_id": peer.id, "addresses": peer.endpoint.addr().direct_addresses()}

    async def ask(self, offer):
        question = str(len(self.questions))
        self.questions[question] = offer, asyncio.get_running_loop().create_future()
        event("asked", question=question)
        return await self.questions[question][1]

    async def answer(self, question, accept, paths=None):
        offer, answer = self.questions[question]
        if accept and paths is not None:
            accept = {i["id"] for i in offer["items"] if i["path"] in paths}
        if not answer.done():  # the offer may be gone
            answer.set_result(accept)

    async def send(self, peer_id, addresses, token, paths, pipe, delivery_id, labels, digests):
        to = rules.Link(peer_id, "push", [], addresses, token)
        pipe = pipe and (pipe["name"], open(pipe["file"], "rb", buffering=0))
        about = {"digests": digests} | ({} if labels else {"about": {}})

        self.run(push(self.peer, to, paths, pipe=pipe, delivery=delivery_id, **about))

    async def fetch(self, peer_id, addresses, token, delivery_id):
        link = rules.Link(peer_id, "pull", [], addresses, token)
        self.run(pull.fetch(self.peer, link, self.inbox, delivery_id))

    def run(self, attempt):
        async def work():
            out = await attempt
            ends = {
                i["path"]: i["status"] + (f":{i['reason']}" if i["status"] == "failed" else "") for i in out["items"]
            }
            event("ended", items=ends, declined=out.get("declined"), cancelled=out["cancelled"],
                  other_delivery=out.get("error") == pull.OTHER)  # fmt: skip

        self.tasks.append(asyncio.create_task(work()))

    async def grant(self, grant, target, expired, max_uses, max_total_bytes, peer, first_peer, text):
        expires = time.time() + (-1 if expired else 3600)
        link = self.peer.issue(
            grant, target, text, max_uses, expires, max_total_bytes=max_total_bytes, peer=peer, first_peer=first_peer
        )
        return {"token": link.token}

    async def revoke(self, token):
        self.peer.revoke(rules.token_id(rules.token_secret(token)))

    async def cancel(self, delivery_id, item_ids):
        self.peer.cancel_items(item_ids) if item_ids else self.peer.cancel()

    async def pause(self, delivery_id, item_ids):
        self.peer.pause(item_ids)

    async def unfinished(self):
        return unfinished(self.inbox)

    async def forget(self):
        shutil.rmtree(self.home / "deliveries", ignore_errors=True)

    async def vector(self, kind, input):
        match kind:
            case "link":
                try:
                    return asdict(link.parse(input["link"]))
                except ValueError:
                    return {"invalid": True}
            case "link_hints":
                mine = link.allowed(link.parse(input["link"]), route.POLICIES[input["policy"]])
                return {k: getattr(mine, k) for k in ("relays", "addrs", "hosts")}
            case "fingerprint":
                return {"fingerprint": identity.fingerprint(input["peer_id"])}
            case "labels":
                shown = identity.labels(input["sent"])
                names = ("app", "app_version", "device_name", "device_kind")
                return {name: shown.get(name) for name in names}
            case "token":
                try:
                    return {"token_id": token.token_id(rules.token_secret(input["token"]))}
                except ValueError:
                    return {"invalid": True}
            case "proof":
                names = ("challenge", "issuer", "holder", "direction", "operation", "stream_id", "transfer_id")
                secret = rules.token_secret(input["token"])
                return {"mac": token.mac(secret, *(input[name] for name in names))}
            case "snapshot":
                snapshot = Snapshot(len(input["items"]))
                for item in sorted(input["items"], key=lambda i: i["id"]):
                    snapshot.add(item)
                return {"snapshot_blake3": snapshot.digest()}
            case "metadata_item":  # §11.4
                offer = {"type": "offer", "transfer_id": "t", "items": [input["item"]]}
                try:
                    messages.decode(json.dumps(offer).encode(), frames.FrameLimits(1 << 20, 1 << 16))
                except rules.Malformed:
                    return {"valid": False}
                return {"valid": True}
            case "text_intent":  # §11.10
                data = bytes.fromhex(input["hex"])
                return {"action": text_intent.action(input["item"], data.ljust(input.get("fill_to", 0), b"x"))}
            case "preview":  # §11.5
                data = bytes.fromhex(input["hex"])
                try:
                    return preview.check(data + bytes(input.get("pad_to", len(data)) - len(data)))
                except preview.Refused as e:
                    return {"reason": e.reason}
            case "relay_entry":  # §11.8
                try:
                    got = relays.read(input["entry"], input["now"])
                except relays.Invalid:
                    return {"valid": False}
                return {"valid": True, "key": got.key, "url": got.url, "signed": got.signed, "expires": got.expires}
            case "relay_merge":
                return {"entries": relays.merge(input["copies"], input["now"])}
            case "relay_copy":
                try:
                    entries = relays.copy_entries(input["text"].encode())
                except relays.Invalid:
                    return {"refused": True}
                return {"entries": len(relays.merge([entries], input["now"]))}
            case "hold_permission":  # §11.11
                try:
                    got = hold.read_permission(input["statement"], input["recipient"])
                except hold.Invalid:
                    return {"valid": False}
                return {"valid": True, "permission": {k: v for k, v in got._asdict().items() if v is not None}}
            case "hold_frame":
                try:
                    messages.decode(json.dumps(input["message"]).encode(), frames.GREETING)
                except rules.Malformed:
                    return {"valid": False}
                return {"valid": True}
            case "hold_proof":
                try:
                    ctx = seal.Context(**input["reservation"])
                    seal.check(
                        input["recipient"], input["sender"], ctx, input["evidence"], input["size"], input["digest"]
                    )
                except hold.Invalid:
                    return {"valid": False}
                return {"valid": True}
            case "hold_placement":
                permission = hold.read_permission(input["statement"], input["recipient"])
                return {"allows": permission.allows(**input["placement"])}
            case "hold_result":
                try:
                    return {"outcome": hold.read_result(input["statement"], **input["held"])}
                except hold.Invalid:
                    return {"outcome": None}
            case "hold_conversation":
                me, recipient, now, replies = input["sender"], input["recipient"], 0, []
                with tempfile.TemporaryDirectory() as home:
                    kept = holding.Holding(Path(home))
                    for step in input["steps"]:
                        now = step["now_ms"]
                        try:
                            asked = messages.decode(json.dumps(step["message"]).encode(), frames.GREETING)
                            replies.append(kept.answer(asked, me, recipient, True, now))
                        except rules.Malformed:
                            replies.append("malformed")
                    usable = [p.permission_id for p in kept.usable(recipient, now)]
                return {"replies": replies, "usable": usable}
            case "hold_room" | "hold_upload":
                with tempfile.TemporaryDirectory() as home:
                    return {"replies": await hold_room(Path(home), input)}
            case "hold_pickup":
                with tempfile.TemporaryDirectory() as home:
                    return {"replies": await hold_pickup(Path(home), input)}
            case "route":
                both = route.POLICIES[input["one"]].both(route.POLICIES[input["other"]])
                lists: dict = {k: sorted(v, reverse=True) for k, v in both._asdict().items()}
                lists["direct_paths"] = "any" if both.direct_paths == route.ANY else "lan"
                where = ("lan_direct", "other_direct", "private_relay", "public_relay")
                return {
                    "permissions": lists,
                    "control_on": {w: both.control_on(w) for w in where},
                    "payload_on": {w: both.payload_on(w) for w in where},
                }
        raise Unsupported(f"peerdrop_py has no v2 code for `{kind}` yet")

    def crash(self):
        pass


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    asyncio.run(serve(Adapter()))
