"""Live checks of /peerdrop/2 on one machine, between this implementation and another program.

    uv run python live_v2.py --peer PATH_TO_PEERDROP

Both directions: files, text, pipes, a no, a cancel from either side, a peer that can do more,
a token that opens its folder, streams that break the rules, a killed process, results in pages,
spoken codes, and pairing, receive grants and shares with the `pair` and `share` examples. The own side
runs in this process, the other one as separate processes. `live.py` has the checks of version 1.
"""

import asyncio
import io
import os
import secrets
import socket
import subprocess
import sys
import time
from contextlib import suppress
from dataclasses import replace
from unittest import mock

import live
from blake3 import blake3
from iroh import iroh_ffi as iroh
from live import check, digests, exe, exe_serves, exe_token, same, until
from peerdrop_kit.script import loopback, on_the_lan
from peerdrop_py import nearby, rules
from peerdrop_py.bindings import lan_tcp
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import capability, code, frames, hello, route, send, trust
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.persistent import connect
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.pair import pair, probe
from peerdrop_py.v2.send import check as ask_about
from peerdrop_py.v2.send import push
from peerdrop_py.v2.session import Control

RICH = {
    "capabilities": ["multi_transfer", "pause", "bao_ranges", "paged_manifest", "token", "fetch",
                     "delivery", "x-preview"],
    "challenge": "5f" * 32,
    "limits": hello.OURS | {"max_concurrent_transfers": 4},
}  # fmt: skip


class ItCanDoMore:
    """Own hellos claim every capability meanwhile. One case runs at a time."""

    def __enter__(self):
        self.ours = hello.ours
        hello.ours = lambda *args, **kwargs: self.ours(*args, **kwargs) | RICH  # ty: ignore[invalid-assignment]

    def __exit__(self, *_):
        hello.ours = self.ours  # ty: ignore[invalid-assignment]


def ends(out):
    return {i["path"]: i["status"] for i in out["items"]}


class Person:
    """Answers what the other program asks, each question once."""

    def __init__(self, home, serve):
        self.home, self.serve, self.heard = home, serve, 0

    def questions(self):
        return [e for e in self.serve.lines() if e.get("event") == "asked"]

    async def says(self, word, sending=None):
        """`sending` is what makes the other program ask. It must not end before the question."""

        def asked_or_over():
            return len(self.questions()) > self.heard or sending and sending.done()

        await asyncio.to_thread(until, asked_or_over, "a question")
        if len(self.questions()) <= self.heard:
            assert sending  # only it ends the wait without a question
            raise RuntimeError(f"it ended without a question: {sending.result()}")
        id = self.questions()[self.heard]["id"]
        self.heard += 1
        return (await asyncio.to_thread(exe(self.home, word, id).wait)).code


def partial_bytes(folder):
    return live.bytes_under(folder / rules.PARTIALS) if folder.exists() else 0


def without_a_token(peer):
    # Loopback: from another address of this PC, the source may be its VPN, which is not local.
    addrs = on_the_lan(peer.endpoint)
    return rules.Link(peer.id, "push", [], addrs, None)


def local_receiver(home, into):
    # A stranger needs a LAN path to get a prompt. --local alone also permits VPN addresses.
    return exe_serves(home, "--inbox", into, "--route-policy", "local_only")


async def own_dials_the_peer():
    into = live.WORK / "v2-exe-in"
    serve = await asyncio.to_thread(local_receiver, "v2-exe-r", into)
    person = Person("v2-exe-r", serve)
    link = links.parse(serve.lines()[0]["link"])
    me = await Peer.open(live.WORK / "v2-own-s")

    async def send(word, **what):
        sending = asyncio.create_task(push(me, link, **what))
        await person.says(word, sending)
        return await sending

    out = await send("approve", paths=[live.ALBUM])
    good = set(ends(out).values()) == {"saved"} and digests(into) == digests(live.ALBUM.parent)
    check("v2: own -> peer, a folder", good, out if not good else "")
    with ItCanDoMore():
        out = await send("approve", text="hi")
    good = ends(out) == {"message.txt": "saved"} and (into / "message.txt").read_text() == "hi"
    check("v2: own -> peer, a text, and own can do more", good, out)
    with open(live.ALBUM / "a" / "ten.bin", "rb", buffering=0) as pipe:
        out = await send("approve", pipe=("pipe.bin", pipe))
    good = (into / "pipe.bin").read_bytes() == (live.ALBUM / "a" / "ten.bin").read_bytes()
    check("v2: own -> peer, a length nobody knows", good and ends(out) == {"pipe.bin": "saved"})
    ranged = live.WORK / "ranged.bin"
    ranged.write_bytes(os.urandom(100_000))
    out = await send("approve", paths=[ranged], digests=True)
    good = (into / "ranged.bin").read_bytes() == ranged.read_bytes() and not out.get("resumed")
    check("v2: own -> peer, a file in ranges", good and ends(out) == {"ranged.bin": "saved"}, out)
    with open(os.devnull, "rb", buffering=0) as pipe:
        out = await send("approve", pipe=("nothing", pipe))
    good = (into / "nothing").read_bytes() == b"" and ends(out) == {"nothing": "saved"}
    check("v2: own -> peer, a pipe of zero bytes", good)
    before = digests(into)
    out = await send("decline", text="no")
    check("v2: own -> peer, the peer declines", out.get("declined") == "user_declined", out)

    for who in ("own", "the peer"):
        reader, writer = os.pipe()
        os.write(writer, b"x" * 4000)  # and then it says nothing more
        sender = await Peer.open(live.WORK / f"v2-cancel-{who[:3]}")
        pipe = open(reader, "rb", buffering=0)
        sending = asyncio.create_task(push(sender, link, pipe=("endless", pipe), delivery="endless"))
        await person.says("approve", sending)
        await asyncio.to_thread(until, lambda: partial_bytes(into), "the first bytes")
        if who == "own":
            sender.cancel()
        else:
            await asyncio.to_thread(exe("v2-exe-r", "cancel", "endless").wait)
        out = await sending
        os.close(writer)
        good = out["cancelled"] and ends(out) == {"endless": "cancelled"} and digests(into) == before
        check(f"v2: own -> peer, {who} cancels", good and not partial_bytes(into), out)
        await sender.endpoint.close()

    secret = await asyncio.to_thread(exe_token, "v2-exe-r", "--into", into, "2")
    asked = len(person.questions())
    (live.WORK / "by-token.txt").write_text("from own")
    out = await push(me, links.parse(secret.read_text()), paths=[live.WORK / "by-token.txt"])
    good = ends(out) == {"by-token.txt": "saved"} and len(person.questions()) == asked
    good = good and (into / "by-token.txt").read_text() == "from own"
    check("v2: own -> peer, a token opens its folder", good, out)
    await side_by_side(me, link, person, into)
    before = digests(into)

    await break_the_rules(me, link, person)
    check("v2: none of the broken ones was saved", digests(into) == before)
    await me.endpoint.close()
    serve.stop()


async def side_by_side(me, link, person, into):
    """More transfers over one connection, while the first one still runs."""
    reader, writer = os.pipe()
    session = await connect(me, link)
    with open(reader, "rb", buffering=0) as pipe:
        first = asyncio.create_task(session.push(pipe=("slow", pipe)))
        await person.says("approve", first)
        outs = []
        for number in range(2):
            more = asyncio.create_task(session.push(text=f"more {number}"))
            await person.says("approve", more)
            outs.append(await more)
        good = not first.done() and [ends(out) for out in outs] == [{"message.txt": "saved"}] * 2
        check("v2: own -> peer, more while a transfer runs", good, outs)
        os.write(writer, b"at last")
        os.close(writer)
        out = await first
    good = ends(out) == {"slow": "saved"} and (into / "slow").read_bytes() == b"at last"
    check("v2: own -> peer, and the first one ends too", good, out)
    await session.end()


async def break_the_rules(me, link, person):
    async def attempt(what, want, stream=None, raw=b"", **greeting):
        conn = await me._connect(link, frames.ALPN)
        control = Control(await conn.open_bi())
        mine = hello.ours()
        # One transfer, on this stream, as with a peer that knows no more than that.
        mine["capabilities"] = [c for c in mine["capabilities"] if c != "multi_transfer"]
        await control.say(mine | greeting)
        got = None
        with suppress(rules.Lost):
            await control.hear(10)
            control.limits = hello.frame_limits(hello.OURS)
            if raw:
                await control._send.write_all(raw)
            if stream:
                item = {"id": "1", "kind": "file", "path": "broken", "size": 4}
                transfer = secrets.token_hex(16)
                await control.say({"type": "offer", "transfer_id": transfer, "items": [item]})
                await person.says("approve")
                await control.hear(10)
                out = await conn.open_uni()
                with suppress(iroh.IrohError):
                    await out.write_all(stream(transfer))
                    await out.finish()
            message = await control.hear(10)
            got = message["type"], message["items"][0].get("reason")
        if got is None:
            async with asyncio.timeout(10):
                # "closed by peer: why (code 1)"
                got = "closed", int((await conn.closed()).rstrip(")")[-1])
        control.drop()
        conn.close(0, b"")
        check(f"v2: the peer about {what}", got == want, got)

    broken = "closed", frames.PROTOCOL_ERROR

    def stream(body=b"good", digest=None, flags=0, mode=0):
        def build(transfer):
            head = bytearray(Header(transfer, "1", 0, 4).encode())
            head[4:6] = mode, flags
            return bytes(head) + body + (digest or blake3(b"good").digest())

        return build

    await attempt("a wrong digest", ("complete", "hash_mismatch"), stream(digest=bytes(32)))
    await attempt("a body that is too short", ("complete", "not_received"), stream(b"g", b" "))
    await attempt("flags", broken, stream(flags=1))
    await attempt("a mode that does not exist", broken, stream(mode=2))
    await attempt("a frame over the limit", broken, raw=(2_097_153).to_bytes(4, "big"))
    await attempt("another version's number", broken, protocol=1)


async def the_peer_dials_own():
    into = live.WORK / "v2-own-in"
    own = await Peer.open(live.WORK / "v2-own-r", True)
    asked, answers = [], []

    async def ask(offer):
        asked.append(offer)
        answer = answers.pop(0)
        return answer(offer) if callable(answer) else answer

    own.inbox, own.ask = into, ask
    serving = asyncio.create_task(own.serve())
    open_link, secret_link = live.WORK / "v2-own.link", live.WORK / "v2-own-secret.link"
    open_link.write_text(rules.format_link(without_a_token(own)))
    secret_link.write_text(rules.format_link(own.issue("push", into)))

    def send(*what, link=open_link, **kw):
        return exe("v2-exe-s", "send", *what, "--to", link, "--local", "--protocol", "2", **kw)

    async def sent(answer, *what, **kw):
        answers.append(answer)
        run = send(*what, **kw)
        await asyncio.to_thread(run.wait)
        return run

    same("v2: peer -> own, a folder", live.ALBUM, into, await sent(True, live.ALBUM))
    with ItCanDoMore():
        run = await sent(True, "--text", "hi")
    good = run.code == 0 and (into / "message.txt").read_text() == "hi"
    check("v2: peer -> own, a text, and own can do more", good, run.text() if not good else "")
    ten = live.ALBUM / "a" / "ten.bin"
    with open(ten, "rb") as pipe:
        run = await sent(True, "--stdin", "pipe.bin", stdin=pipe)
    good = run.code == 0 and (into / "pipe.bin").read_bytes() == ten.read_bytes()
    check("v2: peer -> own, a length nobody knows", good, run.text() if not good else "")
    run = await sent(True, "--stdin", "nothing")
    good = run.code == 0 and (into / "nothing").read_bytes() == b""
    check("v2: peer -> own, a pipe of zero bytes", good, run.text() if not good else "")

    def only_one(offer):
        return {i["id"] for i in offer["items"] if i["path"] == "one.txt"}

    for name in ("one.txt", "two.txt"):
        (live.WORK / name).write_text(name)
    run = await sent(only_one, live.WORK / "one.txt", live.WORK / "two.txt")
    left = run.lines()[-1]["items"]["not_arrived"]
    good = (into / "one.txt").exists() and not (into / "two.txt").exists()
    good = good and left == [{"path": "two.txt", "status": "skipped"}]
    check("v2: peer -> own, only some items", good and run.code == 5, run.text())
    before = digests(into)
    run = await sent(False, "--text", "no")
    check("v2: peer -> own, own declines", run.lines()[-1]["reason"] == "user_declined")

    for who in ("own", "the peer"):
        answers.append(True)
        run = send("--stdin", "endless", "--id", f"c-{who[:3]}", stdin=subprocess.PIPE)
        # It reads this only once own, in this thread, took the offer. Then nothing more comes.
        await asyncio.to_thread(os.write, run.process.stdin.fileno(), b"x" * 300_000)
        await asyncio.to_thread(until, lambda: partial_bytes(into), "the first bytes")
        if who == "own":
            own.cancel()
        else:
            await asyncio.to_thread(exe("v2-exe-s", "cancel", f"c-{who[:3]}").wait)
        # EOF can finish the transfer before the cancel arrives. The sender prints its
        # reply before it waits for stdin to close on exit.
        try:
            await asyncio.to_thread(until, run.text, "the sender's reply")
        finally:
            run.process.stdin.close()
        await asyncio.to_thread(run.wait)
        own.cancelled.clear()
        good = run.code == 7 and digests(into) == before and not partial_bytes(into)
        check(f"v2: peer -> own, {who} cancels", good, f"exit {run.code}")

    for policy in ("direct_only", "local_only", "private_only"):
        for own.route_policy in route.ENFORCED:
            name = f"{policy}-{own.route_policy}"
            (live.WORK / name).write_text(name)
            run = await sent(True, live.WORK / name, "--route-policy", policy)
            good = run.code == 0 and (into / name).read_text() == name
            check(f"v2: peer {policy} -> own {own.route_policy}", good, run.text())
    own.route_policy = "auto"
    (live.WORK / "by-token-2.txt").write_text("from the peer")
    run = await sent(True, live.WORK / "by-token-2.txt", link=secret_link)
    good = run.code == 0 and (into / "by-token-2.txt").read_text() == "from the peer"
    check("v2: peer -> own, a token opens its folder", good, run.text()[:200])
    secret = rules.parse_link(secret_link.read_text()).token
    assert secret
    own.revoke(rules.token_id(rules.token_secret(secret)))
    count = len(asked)
    run = send("--text", "late", link=secret_link)
    await asyncio.to_thread(run.wait)
    good = run.lines()[-1].get("reason") == "token_invalid" and len(asked) == count
    check("v2: peer -> own, a revoked token opens nothing", good, run.text()[:200])
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


async def the_peers_receiver_dies():
    """Then the same file again, once as it was and once with other content."""
    into, home = live.WORK / "v2-cut-exe-in", "v2-cut-exe-r"
    me = await Peer.open(live.WORK / "v2-cut-own-s")

    async def starts():
        serve = await asyncio.to_thread(local_receiver, home, into)
        return serve, Person(home, serve), links.parse(serve.lines()[0]["link"])

    def again(link):
        return push(me, link, paths=[source], delivery="big")

    source = live.WORK / "v2-cut" / "hundred.bin"
    source.parent.mkdir()
    source.write_bytes(live.LARGE.read_bytes())
    serve, person, link = await starts()
    sending = asyncio.create_task(again(link))
    await person.says("approve", sending)
    await asyncio.to_thread(live.cut, "v2: the peer's receiver", serve, into)
    check("v2: own hears of no success", set(ends(await sending).values()) != {"saved"})

    serve, person, link = await starts()
    sending = asyncio.create_task(again(link))
    await person.says("approve", sending)
    out = await sending
    good = ends(out) == {"hundred.bin": "saved"} and digests(into) == digests(source.parent)
    at = max(out.get("resumed", {"": 0}).values())
    check("v2: own -> peer, from where it stopped", good and at > 0, f"from byte {at:,}")
    before = digests(into)
    out = await again(link)
    good = ends(out) == {"hundred.bin": "saved"} and digests(into) == before
    check("v2: own -> peer, again makes no copy", good and len(person.questions()) == 1, out)
    known = await ask_about(me, link, "big")
    good = [i["status"] for i in known["items"].values()] == ["saved"]
    check("v2: own asks the peer what arrived", good, known)

    about = source.stat()
    with open(source, "r+b") as file:
        file.seek(-1, os.SEEK_END)
        last = file.read(1)[0]
        file.seek(-1, os.SEEK_END)
        file.write(bytes([last ^ 1]))
    os.utime(source, ns=(about.st_atime_ns, about.st_mtime_ns))
    out = await again(link)
    good = ends(out) == {"hundred.bin": "failed"} and digests(into) == before
    check("v2: own -> peer, an edit gets no receipt", good, out)
    await me.endpoint.close()
    serve.stop()


async def the_peers_sender_dies():
    into, home = live.WORK / "v2-cut-own-in", "v2-cut-exe-s"
    own = await Peer.open(live.WORK / "v2-cut-own-r", True)

    async def ask(offer):
        return True

    own.inbox, own.ask = into, ask
    serving = asyncio.create_task(own.serve())
    link = live.WORK / "v2-cut-own.link"
    link.write_text(rules.format_link(without_a_token(own)))
    where = "--to", link, "--local", "--protocol", "2", "--id", "big"
    run = exe(home, "send", live.LARGE, *where)
    await asyncio.to_thread(live.cut, "v2: the peer's sender", run, into)
    # It asks what arrived, and needs nobody to say that a copy is fine.
    run = exe(home, "retry", "big")
    await asyncio.to_thread(run.wait)
    same("v2: peer -> own, after its death", live.LARGE, into, run)
    at = run.lines()[-1].get("resumed_bytes", 0)
    check("v2: peer -> own, from where it stopped", at > 0, f"from byte {at:,}")
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


def multicast_leaves():
    """Says so if this system stops the mDNS that the next checks need: the programs only find nobody."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        try:
            s.sendto(b"", ("224.0.0.251", 9))  # mDNS's group, at a port where nobody listens
            good, why = True, ""
        except OSError as e:
            good, why = False, repr(e)
    check("v2: this system lets programs send multicast", good, why)


async def own_says_the_peers_code():
    """An experiment that is off by default (§11.2). Each side finds the other by the slot alone."""
    into = live.WORK / "v2-code-exe-in"
    serve = exe("v2-code-r", "serve", "--local", "--inbox", into, "--experimental-code", "--experimental-lan-tcp")

    def event(name):
        return next((e for e in serve.lines() if e.get("event") == name), None)

    shown = await asyncio.to_thread(until, lambda: event("code"), "a code")
    me = await Peer.open(live.WORK / "v2-code-own-s")
    said = code.parse(shown["code"].upper().replace("-", " "))
    link = await nearby.find_slot(me.id, said.slot)
    check("v2: own finds the peer by the slot of its code", True)
    store = Store(live.WORK / "v2-code-own-tcp")
    tcp = Peer(await lan_tcp.Endpoint.bind(store.secret_key()), store)
    out = await push(tcp, await nearby.find_slot(tcp.id, said.slot, lan_tcp=True), text="no code")
    check("v2: own reaches it over TCP where the slot says", out.get("declined") == "unauthorized", out)
    await tcp.endpoint.close()
    out = await push(me, link, text="no code")
    check("v2: own -> peer, no code", out.get("declined") == "unauthorized", out)
    other = "zoo" if not said.text.endswith("zoo") else "zone"
    wrong = code.parse(said.text.rpartition("-")[0] + "-" + other)
    out = await push(me, link, text="wrong", code=wrong)
    check("v2: own -> peer, a wrong code", out.get("declined") == "unauthorized", out)
    sending = asyncio.create_task(push(me, link, text="by code", code=said))
    asked = await asyncio.to_thread(until, lambda: event("asked"), "a question")
    await asyncio.to_thread(exe("v2-code-r", "approve", asked["id"]).wait)
    out = await sending
    good = ends(out) == {"message.txt": "saved"} and (into / "message.txt").read_text() == "by code"
    check("v2: own -> peer, a spoken code", good, out)
    check("v2: own -> peer, both show one number", out["number"] == asked["number"], out["number"])
    again = await Peer.open(live.WORK / "v2-code-own-again")
    out = await push(again, link, text="again", code=said)
    check("v2: own -> peer, a used code", out.get("declined") == "unauthorized", out)
    await again.endpoint.close()
    await me.endpoint.close()
    serve.stop()


async def the_peer_says_owns_code():
    into, events = live.WORK / "v2-code-own-in", []
    own = await Peer.open(live.WORK / "v2-code-own-r", True)

    async def ask(offer):
        return True

    own.inbox, own.ask, own.short_code, own.report = into, ask, True, events.append
    serving = asyncio.create_task(own.serve())
    said = await asyncio.to_thread(own.codes.open, capability.X_SHORT_CODE, 600)
    typed = live.WORK / "v2-own.code"

    async def sent(home, text):
        typed.write_text(text)
        run = exe(home, "send", "--text", "by code", "--local", "--experimental-code", typed)
        await asyncio.to_thread(run.wait)
        return run

    async with nearby.showing(own, said.slot):
        other = "zoo" if not said.text.endswith("zoo") else "zone"
        run = await sent("v2-code-s0", said.text.rpartition("-")[0] + "-" + other)
        good = run.lines()[-1].get("reason") == "unauthorized" and not into.exists()
        check("v2: peer -> own, a wrong code", good, run.text())
        run = await sent("v2-code-s1", said.text)
        good = run.code == 0 and (into / "message.txt").read_text() == "by code"
        check("v2: peer -> own, a spoken code found by its slot", good, run.text())
        met = [e["number"] for e in events if e.get("event") == "met"]
        check("v2: peer -> own, both show one number", met == [run.lines()[-1].get("number")], met)
        run = await sent("v2-code-s2", said.text)
        check("v2: peer -> own, a used code", run.lines()[-1].get("reason") == "unauthorized")
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


async def the_peer_reports_results_in_pages():
    """Some results are known and others are not, and its user hears both."""
    names = ("no_page_is_sent_that_the_receiver_has", "a_page_of_results_that_never_comes",
             "a_result_that_is_not_in_any_page")  # fmt: skip
    only = [x for name in names for x in ("--only", f"scenario.{name}")]
    adapter = ["python", "adapters/peerdrop_cli.py", str(live.EXE)]
    command = [sys.executable, "kit.py", "--role", "full-peer", *only, "--", *adapter]
    run = await asyncio.to_thread(
        subprocess.run, command, capture_output=True, encoding="utf-8",
        stdin=subprocess.DEVNULL, cwd=live.HERE,
    )  # fmt: skip
    check("v2: the peer reports results in pages", run.returncode == 0, run.stdout)


def example(home, *args, name="pair", **kw):
    """An example of the Rust crate, which says yes to everything."""
    folder = live.EXE.parent / "examples"
    return live.Run(live.WORK / home, folder / f"{name}{live.EXE.suffix}", live.WORK / home, *args, **kw)


async def own_fetches_from_the_peer(how):
    home, into = f"v2-share-exe-{how}", live.WORK / f"v2-fetched-own-{how}"
    serve = example(home, how, live.ALBUM, name="share")
    text = (await asyncio.to_thread(until, serve.lines, "a link"))[0]["link"]
    link, me = links.parse(text), await Peer.open(live.WORK / f"v2-fetch-own-{how}")
    out = await fetch(me, link, into)
    good = text.startswith("peerdrop://v2/") and "m=pull" in text and (link.token is None) == (how == "open")
    good = good and set(ends(out).values()) == {"saved"} and digests(into) == digests(live.ALBUM.parent)
    check(f"v2: own fetches from the peer, {how}", good, out)
    if how == "token":
        again = await fetch(me, link, into, out["delivery_id"])
        check("v2: own fetches that delivery again", set(ends(again).values()) == {"saved"}, again)
        out = await fetch(me, link, into)
        check("v2: own has used the token up", out.get("declined") == "token_used_up", out)
        out = await fetch(me, replace(link, token=None), into)
        check("v2: own fetches without the token", out.get("declined") == "unauthorized", out)
    await me.endpoint.close()
    serve.stop()


async def the_peer_fetches_from_own(how):
    home, into = f"v2-fetch-exe-{how}", live.WORK / f"v2-fetched-exe-{how}"
    own = await Peer.open(live.WORK / f"v2-share-own-{how}", True)
    link = replace(without_a_token(own), mode="pull")
    if how == "open":
        own.shared = live.ALBUM
    else:
        expires = time.time() + 600
        link = replace(link, token=own.issue("pull", live.ALBUM, None, 1, expires).token)
    serving = asyncio.create_task(own.serve())

    async def get(link):
        run = await asyncio.to_thread(example(home, "fetch", links.write(link), into, name="share").wait)
        return run.lines()[-1] if run.code == 0 else (run.log / "err").read_text("utf-8")

    out = await get(link)
    good = out == {"arrived": True} and digests(into) == digests(live.ALBUM.parent)
    check(f"v2: the peer fetches from own, {how}", good, out)
    if how == "token":
        out = await get(link)
        check("v2: the peer has used the token up", out == {"declined": "token_used_up"}, out)
        out = await get(replace(link, token=None))
        check("v2: the peer fetches without the token", out == {"declined": "unauthorized"}, out)
        file, into = live.WORK / "v2-own-share.link", live.WORK / "v2-fetched-command"
        token = own.issue("pull", live.ALBUM, None, 1, time.time() + 600).token
        file.write_text(links.write(replace(link, token=token)))
        run = exe(home, "fetch", "--from", file, "--into", into, "--local")
        await asyncio.to_thread(run.wait)
        good = run.code == 0 and digests(into) == digests(live.ALBUM.parent)
        check("v2: the command fetches from own", good, run.text()[:300])
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


async def says(home, *args, **kw):
    run = await asyncio.to_thread(example(home, *args, **kw).wait)
    return run.lines()[-1] if run.code == 0 else (run.log / "err").read_text("utf-8")


async def own_pairs_with_the_peer(by):
    """An experiment that is off by default (§11.3)."""
    home, what, numbers = f"v2-pair-exe-{by}", f"v2: own pairs with the peer by {by}", []
    serve = example(home, "listen", by)
    shown = (await asyncio.to_thread(until, serve.lines, "a link"))[0]
    me = await Peer.open(live.WORK / f"v2-pair-own-{by}")
    link = links.parse(shown["link"])
    check(f"{what}: hidden before", await probe(me, link) is None)

    async def yes(number, _):
        numbers.append(number)
        return {}

    said = code.parse(shown["code"]) if shown["code"] else None
    record = await pair(me, link, yes, said)
    asked = next(e for e in serve.lines() if "asked" in e)
    good = record["label"] == "the example" and asked["asked"] == me.id
    check(what, good and (numbers[0] is None) == (by == "qr"), record)
    check(f"{what}: one number", [asked["number"]] == numbers, numbers)
    kept = me.trust.link(link.peer)
    seen = await probe(me, kept)
    check(f"{what}: a private probe", seen and seen["device_name"] == "the example", seen)
    out = await push(me, kept, text="hi")
    check(f"{what}: an offer", ends(out) == {"message.txt": "saved"}, out)
    # Another process of the same home ends it.
    gone = await says(home, "unpair", me.id)
    out = await push(me, kept, text="hi again")
    good = out.get("declined") == "unauthorized" and await probe(me, kept) is None
    check(f"{what}: unpaired", good and gone == {"unpaired": True}, out)
    await me.endpoint.close()
    serve.stop()


async def the_peer_pairs_with_own(by):
    home, what, requests = f"v2-pair-exe-to-{by}", f"v2: the peer pairs with own by {by}", []
    own = await Peer.open(live.WORK / f"v2-pair-own-r-{by}", True)

    async def ask(offer):
        return True

    async def confirm(request):
        requests.append(request)
        return {}

    own.inbox, own.ask, own.contacts_only = live.WORK / f"v2-pair-in-{by}", ask, True
    own.pairing, own.confirm = by, confirm
    serving = asyncio.create_task(own.serve())
    link = links.write(without_a_token(own))
    said = [own.codes.open(capability.X_PAKE_PAIR, 600).text] if by == "code" else []
    out = await says(home, "with", link, *said)
    good = len(requests) == 1 and requests[0]["claims"]["device_name"] == "the example"
    good = good and out["paired"] == own.id and out["number"] == requests[0]["number"]
    check(what, good and (out["number"] is None) == (by == "qr"), out)
    seen = await says(home, "probe", own.id)
    check(f"{what}: a private probe", seen == {"name": own.about["device_name"]}, seen)
    out = await says(home, "send", own.id)
    check(f"{what}: an offer", out == {"arrived": True, "declined": None}, out)
    own.shared = live.ALBUM
    out = await says(home, "fetch", own.id)
    check(f"{what}: no access to the share", out == {"declined": "unauthorized"})
    own.trust.unpair(requests[0]["peer"])
    out = await says(home, "send", own.id)
    good = out == {"arrived": False, "declined": "unauthorized"}
    good = good and await says(home, "probe", own.id) == {"name": None}
    check(f"{what}: unpaired", good, out)
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


# Loopback is a local path there, and a temporary folder may get a grant on Windows too.
ALONE = {"env": live.ENV | {"PEERDROP_TEST_LOOPBACK": "1"}}


class Slow(io.FileIO):
    def read(self, size=-1):
        time.sleep(0.05)
        return super().read(size)


def small_files(what):
    folder = live.WORK / what
    folder.mkdir()
    for name in "one.txt", "two.txt":
        (folder / name).write_text(name)
    return folder / "one.txt", folder / "two.txt"


def files_in(folder):
    return sorted(f.relative_to(folder).as_posix() for f in folder.rglob("*") if f.is_file())


async def grant_peer(home, listen=False):
    with mock.patch.object(iroh, "EndpointOptions", live.loopback_options):
        peer = await Peer.open(live.WORK / home, listen)
    sockets = peer.endpoint.bound_sockets()
    assert sockets and set(sockets) == set(loopback(sockets))
    return peer


async def in_progress(sending, drop):
    await asyncio.to_thread(until, lambda: partial_bytes(drop) > 1_000_000 or sending.done(), "some bytes")
    return not sending.done()


async def the_peer_gives_own_a_grant():
    """An experiment that is off by default (extensions/receive-grants.md)."""
    home, what, drop = "v2-grant-exe", "v2: the peer gives own a grant", live.WORK / "v2-grant-exe-drop"
    drop.mkdir()
    one, two = small_files("v2-grant-own-src")
    serve = example(home, "listen", "qr", **ALONE)
    link = links.parse((await asyncio.to_thread(until, serve.lines, "a link"))[0]["link"])
    me = await grant_peer("v2-grant-own")

    async def yes(number, _):
        return {}

    await pair(me, link, yes)
    kept = me.trust.link(link.peer)

    def said():
        """Who decided on each offer: the grant, or the person and why."""
        lines = [e for e in serve.lines() if "delivery" in e]
        return ["granted" if "granted" in e else e["not_covered"] for e in lines]

    out = await push(me, kept, paths=[one])
    check(f"{what}: none yet", said() == [None] and set(ends(out).values()) == {"saved"}, out)
    made = await says(home, "grant", me.id, drop, "files=1", **ALONE)
    out = await push(me, kept, paths=[one])
    good = made == {"made": me.id} and said()[1:] == ["granted"] and set(ends(out).values()) == {"saved"}
    check(f"{what}: covered", good and files_in(drop) == ["one.txt"], out)
    out = await push(me, kept, paths=[one, two])
    good = said()[2:] == ["files"] and set(ends(out).values()) == {"saved"}
    check(f"{what}: not covered", good and files_in(drop) == ["one.txt"], out)

    with mock.patch.object(send, "open", lambda file, _: Slow(file), create=True):
        sending = asyncio.create_task(push(me, kept, paths=[live.LARGE]))
        moving = await in_progress(sending, drop)
        gone = await says(home, "revoke", me.id, **ALONE)
        out = await sending
    good = said()[3:] == ["granted"] and gone == {"revoked": True} and ends(out) == {"hundred.bin": "cancelled"}
    check(f"{what}: revoked while it runs", moving and good and files_in(drop) == ["one.txt"], out)
    out = await push(me, kept, paths=[one])
    good = said()[4:] == ["revoked"] and set(ends(out).values()) == {"saved"}
    check(f"{what}: asked again", good and files_in(drop) == ["one.txt"], out)
    serve.stop()
    serve = example(home, "listen", "off", f"away={me.id}", **ALONE)
    link = links.parse((await asyncio.to_thread(until, serve.lines, "a link"))[0]["link"])
    made = await says(home, "grant", me.id, drop, "anywhere", **ALONE)
    out = await push(me, link, paths=[two])
    good = made == {"made": me.id} and said() == ["granted"] and set(ends(out).values()) == {"saved"}
    check(f"{what}: from anywhere", good and (drop / two.name).read_bytes() == two.read_bytes(), out)
    await me.endpoint.close()
    serve.stop()


async def own_gives_the_peer_a_grant():
    home, what, drop = "v2-grant-exe-to", "v2: own gives the peer a grant", live.WORK / "v2-grant-own-drop"
    drop.mkdir()
    one, two = small_files("v2-grant-exe-src")
    own, said, received = await grant_peer("v2-grant-own-r", True), [], []

    async def ask(offer):
        said.append(offer.get("not_covered"))
        return True

    async def confirm(request):
        return {}

    def report(event):
        if event.get("event") == "accepted_by_grant":
            said.append("granted")
        if event.get("event") == "received":
            received.append([item["status"] for item in event["items"]])

    own.contacts_only = True
    own.inbox, own.ask, own.report, own.receive_grants = live.WORK / "v2-grant-own-in", ask, report, True
    own.pairing, own.confirm = "qr", confirm
    serving = asyncio.create_task(own.serve())
    saved = {"arrived": True, "declined": None}
    await says(home, "with", links.write(without_a_token(own)), **ALONE)
    (peer,) = [record["peer"] for record in own.trust.peers()]
    out = await says(home, "send", own.id, one, **ALONE)
    check(f"{what}: none yet", said == [None] and out == saved, out)
    grants = own.trust.grants
    # The folders of this test are temporary ones, which on Windows are below the settings of the home.
    with mock.patch.object(trust, "_homes", lambda: [live.WORK / "v2-grant-own-r"]):
        grants.set(must_stay_free=0)
        grants.make(peer, drop, "never", files=1)
        out = await says(home, "send", own.id, one, **ALONE)
        good = said[1:] == ["granted"] and out == saved
        check(f"{what}: covered", good and files_in(drop) == ["one.txt"], out)
        out = await says(home, "send", own.id, one, two, **ALONE)
        good = said[2:] == ["files"] and out == saved
        check(f"{what}: not covered", good and files_in(drop) == ["one.txt"], out)

        sending = asyncio.create_task(says(home, "send", own.id, "rate=2000000", live.LARGE, **ALONE))
        moving = await in_progress(sending, drop)
        grants.revoke(peer)
        out = await sending
        good = said[3:] == ["granted"] and out == {"arrived": False, "declined": None}
        good = good and moving and received[-1:] == [["cancelled"]]
        check(f"{what}: revoked while it runs", good and files_in(drop) == ["one.txt"], out)
        out = await says(home, "send", own.id, one, **ALONE)
        good = said[4:] == ["revoked"] and out == saved
        check(f"{what}: asked again", good and files_in(drop) == ["one.txt"], out)
        grants.make(peer, drop, "never", routes="anywhere")
        with mock.patch.object(route, "kind", return_value="other_direct"):
            out = await says(home, "send", own.id, two, **ALONE)
        good = said[5:] == ["granted"] and out == saved
        check(f"{what}: from anywhere", good and (drop / two.name).read_bytes() == two.read_bytes(), out)
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


def both_ways():
    async def one_by_one():
        await own_dials_the_peer()
        await the_peer_dials_own()
        await the_peers_receiver_dies()
        await the_peers_sender_dies()
        multicast_leaves()
        await own_says_the_peers_code()
        await the_peer_says_owns_code()
        await the_peer_reports_results_in_pages()
        for how in ("open", "token"):
            await own_fetches_from_the_peer(how)
            await the_peer_fetches_from_own(how)
        for by in ("code", "qr"):
            await own_pairs_with_the_peer(by)
            await the_peer_pairs_with_own(by)
        await the_peer_gives_own_a_grant()
        await own_gives_the_peer_a_grant()

    asyncio.run(one_by_one())


if __name__ == "__main__":
    sys.exit(live.main([both_ways]))
