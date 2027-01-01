"""Live checks on one machine: this implementation against itself and against another program.

    uv run python live.py --peer PATH_TO_PEERDROP

All cases run at once, because most of their time is waiting: iroh needs 30 s to notice that a
killed process is gone. Everything is in a temporary folder, about 1 GB, that is removed at the
end. Every process here is started by this script and stopped by it, by its own PID.
"""

import argparse
import asyncio
import hashlib
import ipaddress
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from functools import cache
from pathlib import Path

from blake3 import blake3
from iroh.iroh_ffi import EndpointOptions, Preset
from peerdrop_py import rules
from peerdrop_py.peer import CAPS, Control, Lost, Peer

HERE = Path(__file__).resolve().parent
LIMIT: int = 400  # seconds for everything
BIG = 100_000_000
# The interpreter itself, not the venv's launcher: on Windows that has a child with another PID.
PACKAGES = [p for p in sys.path if p.endswith("-packages")]
ENV = os.environ | {"PYTHONPATH": os.pathsep.join([str(HERE), *PACKAGES])}
PY = [getattr(sys, "_base_executable", sys.executable), "-m", "peerdrop_py"]
# Set in main.
EXE: Path
WORK: Path
ALBUM: Path
LARGE: Path
running, results = [], []


@cache
def own_addresses():
    # Hostname lookup can miss VPN interfaces. ifaddr gives IPv6 as (address, flowinfo, scope).
    import ifaddr

    return {
        ipaddress.ip_address(addr.ip if isinstance(addr.ip, str) else addr.ip[0])
        for adapter in ifaddr.get_adapters()
        for addr in adapter.ips
    }


class Loopback(Preset):
    """`EndpointOptions` takes one address, and iroh then still listens on `[::]`. A preset may add the other."""

    def __init__(self, preset):
        self.preset = preset

    def apply(self, builder):
        self.preset.apply(builder)
        if ipaddress.ip_address("::1") in own_addresses():  # iroh fails to start where a named address is missing
            builder.bind_addr("[::1]:0")


def loopback_options(*, preset, bind_addr, **given):
    return EndpointOptions(preset=Loopback(preset), bind_addr=bind_addr.replace("0.0.0.0", "127.0.0.1"), **given)


def check(what, good, detail=""):
    results.append(bool(good))
    print("PASS" if good else "FAIL", what, detail, flush=True)


class Run:
    """A process whose stdout (JSON, one per line) and stderr go to files."""

    def __init__(self, home, *command, stdin=subprocess.DEVNULL, env=ENV, cwd=None):
        home.mkdir(exist_ok=True)
        self.log = Path(tempfile.mkdtemp(prefix="log-", dir=home))
        with open(self.log / "out", "wb") as out, open(self.log / "err", "wb") as err:
            self.process = subprocess.Popen(
                [str(c) for c in command], env=env, cwd=cwd, stdin=stdin, stdout=out, stderr=err
            )
        self.started = time.monotonic()
        running.append(self)

    def text(self):
        return (self.log / "out").read_text("utf-8")

    def lines(self):
        # The program may be in the middle of its last line.
        whole = (self.log / "out").read_bytes().rpartition(b"\n")[0]
        return [json.loads(x) for x in whole.splitlines() if x.startswith(b"{")]

    def wait(self):
        self.code = self.process.wait(LIMIT)
        self.seconds = time.monotonic() - self.started
        return self

    def stop(self):
        # On Windows a launcher such as uv can leave its receiver and its
        # sockets alive when only the launcher is killed.
        if os.name == "nt" and self.process.poll() is None:
            subprocess.run(
                ["taskkill.exe", "/PID", str(self.process.pid), "/T", "/F"],
                capture_output=True,
                check=False,
            )
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()


def py(home, *args):
    return Run(WORK / home, *PY, "--home", WORK / home, *args)


def exe(home, *args, **kw):
    return Run(WORK / home, EXE, *args, "--home", WORK / home, **kw)


def until(test, what, seconds=40):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if got := test():
            return got
        time.sleep(0.005)
    raise TimeoutError(f"waited for {what}")


def same_port(home, start):
    """Starts a receiver. One that ran before gets its port back, as links hold it. Another program
    can have taken it, and then the receiver starts on a new one."""
    file, end = WORK / home / "port", time.monotonic() + 20
    before = file.read_text("utf-8") if file.exists() else None
    while True:
        run = start()
        now = file.read_text("utf-8")
        if before in (None, now):
            return run
        run.stop()
        if time.monotonic() > end:
            raise TimeoutError(f"the receiver did not get its port back: {before} before, {now} now")
        file.write_text(before, "utf-8")
        time.sleep(0.2)


def py_listens(home, *args):
    link = WORK / f"{home}.link"

    def start():
        run = py(home, *args, "--link-file", link)
        until(run.lines, "our listener")
        return run

    return same_port(home, start), link


def exe_serves(home, *args):
    def start():
        run = exe(home, "serve", "--local", *args)
        until(run.text, "serve")
        return run

    return same_port(home, start)


def exe_token(home, what, target, protocol="1"):
    link = WORK / f"{home}-{target.name}.link"
    run = exe(home, "token", "create", what, target, "--link-file", link, "--protocol", protocol).wait()
    if run.code:
        raise RuntimeError(run.text())
    return link


def digests(folder):
    """SHA-256 of each file, and the folders. Names that start with a dot are work files."""
    out = {}
    for p in folder.rglob("*"):
        rel = p.relative_to(folder).as_posix()
        if any(part.startswith(".") for part in rel.split("/")):
            continue
        if p.is_dir():
            out[rel] = "dir"
        else:
            with open(p, "rb") as f:
                out[rel] = hashlib.file_digest(f, "sha256").hexdigest()
    return out


def same(what, sent: Path, into: Path, run):
    want, got = digests(sent.parent), digests(into)
    ok = want == got and run.code == 0
    check(what, ok, f"{run.seconds:.1f} s")
    if not ok:
        print("    differ:", sorted(want.items() ^ got.items())[:6], run.text()[-600:], flush=True)


# --- Whole transfers, each made twice: the second makes no copy ---


def own_both_ways():
    into = WORK / "own-in"
    receiver, link = py_listens("own-r", "receive", "--into", into)
    for what in ("push", "push again"):
        run = py("own-s", "send", "--to-link-file", link, ALBUM).wait()
        same(f"own -> own, {what}", ALBUM, into, run)
    receiver.stop()
    into = WORK / "own-fetched"
    sharer, link = py_listens("own-h", "share", ALBUM)
    for what in ("fetch", "fetch again"):
        run = py("own-f", "fetch", "--link-file", link, "--into", into).wait()
        same(f"own <- own, {what}", ALBUM, into, run)
    sharer.stop()


def own_dials_the_peer():
    serve = exe_serves("exe-r")
    into = WORK / "exe-in"
    link = exe_token("exe-r", "--into", into)
    for what in ("push", "push again"):
        run = py("py-s", "send", "--to-link-file", link, ALBUM).wait()
        same(f"own -> peer, {what}", ALBUM, into, run)
    for id, state in ((run.lines()[-1].get("delivery_id", "none"), "ended"), ("never", "unknown")):
        status = py("py-s", "check", "--to-link-file", link, id).wait().lines()[-1]
        check(f"own asks the peer about a delivery: {state}", status.get("state") == state)
    into = WORK / "py-fetched"
    link = exe_token("exe-r", "--share", ALBUM)
    for what in ("fetch", "fetch again"):
        run = py("py-f", "fetch", "--link-file", link, "--into", into).wait()
        same(f"own <- peer, {what}", ALBUM, into, run)
    serve.stop()


def the_peer_dials_own():
    into = WORK / "py-in"
    receiver, link = py_listens("py-r", "receive", "--into", into)
    for what in ("push", "push again"):
        run = exe("exe-s", "send", ALBUM, "--to", link, "--local", "--id", "album-1").wait()
        same(f"peer -> own, {what}", ALBUM, into, run)
    check("the peer asks own about it", exe("exe-s", "check", "album-1").wait().code == 0)
    receiver.stop()
    into = WORK / "exe-fetched"
    sharer, link = py_listens("py-h", "share", ALBUM)
    for what in ("fetch", "fetch again"):
        run = exe("exe-f", "fetch", "--from", link, "--into", into, "--local", "--id", "get-1")
        same(f"peer <- own, {what}", ALBUM, into, run.wait())
    sharer.stop()


# --- A process dies in the middle of 100 MB ---


def bytes_under(folder):
    total = 0
    for p in folder.rglob("*"):
        try:
            total += p.stat().st_size if p.is_file() else 0
        except OSError:  # it got its final name just now
            pass
    return total


def cut(what, run, into):
    until(lambda: bytes_under(into) >= 0.3 * BIG, "bytes to arrive")
    alive = run.process.poll() is None
    run.stop()
    got = bytes_under(into)
    check(f"{what}: killed midway", alive and got < BIG, f"PID {run.process.pid}, {got:,} bytes")


def went_on(what, into, run, events):
    """`events` come from our side; the last `resumed` in them has the offset."""
    same(what, LARGE, into, run)
    found = [e["resumed"] for e in events.lines() if e.get("resumed")]
    at = max(found[-1].values()) if found else 0
    check(f"{what}: from where it stopped", at > 0, f"from byte {at:,}")


def own_sender_dies():
    serve, into = exe_serves("cut1-r"), WORK / "cut1-in"
    command = "send", "--to-link-file", exe_token("cut1-r", "--into", into), LARGE
    cut("own sender", py("cut1-s", *command), into)
    run = py("cut1-s", *command).wait()
    went_on("own sender", into, run, run)
    same("own sender: again makes no copy", LARGE, into, py("cut1-s", *command).wait())
    serve.stop()


def own_fetch_dies():
    serve, into = exe_serves("cut2-h"), WORK / "cut2-in"
    link = exe_token("cut2-h", "--share", LARGE)
    command = "fetch", "--link-file", link, "--into", into
    cut("own fetch", py("cut2-f", *command), into)
    run = py("cut2-f", *command).wait()
    went_on("own fetch", into, run, run)
    serve.stop()


def peer_sender_dies():
    into = WORK / "cut3-in"
    receiver, link = py_listens("cut3-r", "receive", "--into", into)
    cut("peer sender", exe("cut3-s", "send", LARGE, "--to", link, "--local", "--id", "big"), into)
    went_on("peer sender", into, exe("cut3-s", "retry", "big").wait(), receiver)
    receiver.stop()


def peer_fetch_dies():
    into = WORK / "cut4-in"
    sharer, link = py_listens("cut4-h", "share", LARGE)
    run = exe("cut4-f", "fetch", "--from", link, "--into", into, "--local", "--id", "big")
    cut("peer fetch", run, into)
    went_on("peer fetch", into, exe("cut4-f", "retry", "big").wait(), sharer)
    sharer.stop()


def peer_receiver_dies():
    serve, into = exe_serves("cut5-r"), WORK / "cut5-in"
    link = exe_token("cut5-r", "--into", into)
    run = py("cut5-s", "send", "--to-link-file", link, LARGE)
    cut("peer receiver", serve, into)
    serve = exe_serves("cut5-r")
    went_on("peer receiver", into, run.wait(), run)  # our sender tried again by itself
    serve.stop()


def own_receiver_dies():
    into = WORK / "cut6-in"
    command = "cut6-r", "receive", "--into", into
    receiver, link = py_listens(*command)
    run = exe("cut6-s", "send", LARGE, "--to", link, "--local", "--id", "big")
    cut("own receiver", receiver, into)
    receiver, _ = py_listens(*command)
    if run.wait().code:  # it may give up before our listener is back
        run = exe("cut6-s", "retry", "big").wait()
    went_on("own receiver", into, run, receiver)
    receiver.stop()


# --- Questions that a whole transfer does not put ---


def reply(message):
    """A short form of an answer: its type, then its reason or the items' ends."""
    if not message:
        return "closed"
    ends = [i.get("reason", i.get("status", i["id"])) for i in message.get("items", ())]
    words = message["type"], message.get("reason"), message.get("state"), *ends
    return " ".join(filter(None, words))


async def hear(control):
    try:
        return await control.receive(10)
    except (Lost, EOFError) as e:
        return {"type": "silence"} if type(e) is Lost and not e.__cause__ else None


def file(id, path=None):
    return {"id": id, "kind": "file", "path": path or f"{id}.txt", "size": 4}


async def ask_the_receiver():
    serve = exe_serves("ask-r")
    folders = WORK / "ask-in-1", WORK / "ask-in-2"
    links = [rules.parse_link(exe_token("ask-r", "--into", f).read_text()) for f in folders]
    me = await Peer.open(WORK / "asker")
    good = b"good"

    async def ask(what, want, *messages, hello=True):
        """Says the messages; the answer to the last one must be `want`."""
        conn, control = await me._dial(links[0])
        if hello:
            await me._hello(control)
        for message in messages:
            await control.send(message)
            got = await hear(control)
        conn.close(0, b"")
        check(f"asked: {what}", reply(got) == want, reply(got))

    async def offer(what, want, items, sent=(), delivery="d", link=links[0], auth=None, fin=False):
        conn, control = await me._dial(link)
        proof = auth or me._auth(link, await me._hello(control), "offer")
        await control.send({
            "type": "offer", "protocol": 1, "transfer_id": "t", "delivery_id": delivery,
            "items": items, **proof,
        })  # fmt: skip
        if fin:
            await control._send.finish()
        got = await hear(control)
        if got and got["type"] == "accept":
            for id in sent:
                stream = await conn.open_uni()
                header = rules.data_header("t", id, 0, len(good))
                await stream.write_all(header + good + blake3(good).digest())
                await stream.finish()
            got = await hear(control)
        conn.close(0, b"")
        check(f"asked: {what}", reply(got) == want, reply(got))

    delivery_check = {"type": "delivery_check", "delivery_id": "none"}
    await ask("a delivery it never saw", "delivery_status unknown", delivery_check)
    await ask("a check before hello", "closed", delivery_check, hello=False)
    other = {"type": "hello", "protocol": 99, "capabilities": []}
    await ask("another protocol", "decline unsupported", other, hello=False)
    await ask("a probe", "refused not_discoverable", {"type": "probe"}, hello=False)

    bad = {"auth": {"token_id": "0" * 16, "mac": "A"}}
    await offer("a badly formed proof", "decline token_invalid", [file("1")], auth=bad)
    for size, want in ((65536, "complete saved"), (65537, "closed")):
        text = {"id": "1", "kind": "text", "text": "x" * size}
        await offer(f"a text of {size} bytes", want, [text], delivery=f"text{size}")
    early = [file("early")]
    await offer("the control stream ends early", "closed", early, ["early"], "fin", fin=True)

    two = [file("1"), file("2", "../x")]
    for again in ("", ", again"):
        await offer(f"one good path, one bad{again}", "complete saved skipped", two, "1")
    conflict = "decline delivery_conflict"
    await offer("another token's folder", conflict, two[:1], "1", link=links[1])
    await offer("an item the delivery did not have", conflict, [file("1"), file("3")])
    pair = [file("a", "twin.txt"), file("b", "TWIN.txt")]
    await offer("two names that differ in case", "complete saved saved", pair, "ab", "twins")
    found, other = sorted(digests(folders[0])), digests(folders[1])
    # The text, 1.txt and the twins. How the text and the second twin are named is the peer's choice.
    check("asked: only the good ones are there", len(found) == 4 and not other, found)

    serve.stop()
    await me.endpoint.close()


async def ask_the_sender():
    """Answers that break the rules: the peer must end the transfer, and not call it delivered."""
    ours = await Peer.open(WORK / "ask-listens", True)
    link, source = WORK / "ask-ours.link", WORK / "four.txt"
    source.write_bytes(b"good")
    link.write_text(rules.format_link(ours.issue("push", WORK / "unused")))
    for what, entry in {
        "an item never offered": {"id": "never"},
        "an offset over the size": {"offset": 99, "prefix_blake3": "0" * 64},
        "an offset without a digest": {"offset": 2},
    }.items():
        run = exe("ask-s", "send", source, "--to", link, "--local", "--attempts", "1")
        async with asyncio.timeout(30):
            conn = await (await (await ours.endpoint.accept_next()).accept()).connect()
            control = Control(await conn.accept_bi())
            await control.receive()
            await control.send({
                "type": "hello", "protocol": 1, "capabilities": CAPS, "challenge": "0" * 64,
            })  # fmt: skip
            offer = await control.receive()
        entry = {"id": offer["items"][0]["id"]} | entry
        await control.send({"type": "accept", "transfer_id": offer["transfer_id"], "items": [entry]})
        got = await hear(control)
        conn.close(0, b"")
        await asyncio.to_thread(run.wait)
        check(f"answered with {what}", got is None and run.code, f"exit {run.code}")
    await ours.endpoint.close()


def questions():
    async def both():
        await ask_the_receiver()
        await ask_the_sender()

    asyncio.run(both())


CASES = [
    own_both_ways, own_dials_the_peer, the_peer_dials_own, questions, own_sender_dies,
    own_fetch_dies, peer_sender_dies, peer_fetch_dies, peer_receiver_dies, own_receiver_dies,
]  # fmt: skip


def run_case(case):
    try:
        case()
    except Exception as e:
        check(f"{case.__name__} ran to its end", False, repr(e))


def stop_all():
    for run in running:
        run.stop()


def main(cases):
    global EXE, WORK, ALBUM, LARGE
    sys.stdout.reconfigure(errors="backslashreplace")  # ty: ignore[missing-union-attribute]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--peer", required=True, type=Path, help="the peerdrop program")
    EXE = parser.parse_args().peer.resolve(strict=True)
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="peerdrop-live-", ignore_cleanup_errors=True) as folder:
        WORK = Path(folder).resolve()
        ALBUM, LARGE = WORK / "src" / "album", WORK / "large" / "hundred.bin"
        (ALBUM / "a" / "b").mkdir(parents=True)
        (ALBUM / "empty-folder").mkdir()
        (ALBUM / "empty.txt").touch()
        (ALBUM / "a" / "b" / "deep.txt").write_text("deep\n")
        (ALBUM / "a" / "größe – 日本語 🎈.txt").write_text("not ASCII\n", "utf-8")
        (ALBUM / "a" / "ten.bin").write_bytes(os.urandom(10_000_000))
        LARGE.parent.mkdir()
        LARGE.write_bytes(os.urandom(BIG))
        overtime = threading.Timer(LIMIT, stop_all)  # every wait then ends, and its check fails
        overtime.start()
        try:
            with ThreadPoolExecutor(len(cases)) as pool:
                list(pool.map(run_case, cases))
        finally:
            overtime.cancel()
            stop_all()
    failed = results.count(False)
    seconds = time.monotonic() - started
    print(f"{results.count(True)} passed, {failed} failed in {seconds:.0f} s")
    return 1 if failed or not results else 0


if __name__ == "__main__":
    sys.exit(main(CASES))
