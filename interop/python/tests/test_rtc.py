"""The experimental binding `rtc` (extensions/rtc-binding.md): the plain JavaScript peer of interop/rtc in a real
browser, against the Python peer and against itself."""

import asyncio
import base64
import json
import os
import secrets
import subprocess
import sys
import threading
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest
from blake3 import blake3
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from peerdrop_py import rules
from peerdrop_py.bindings import Gone, identity, mux, rtc
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import frames
from peerdrop_py.v2.send import push
from playwright.async_api import Error as PlaywrightError
from playwright.async_api import async_playwright

ROOT = Path(__file__).resolve().parents[3]
FOLDER = ROOT / "docs/protocol/fixtures"
LOAD = """async () => {
  for (const name of ["blake3", "mux", "session", "signal", "wire"]) window[name] = await import(`/${name}.js`);
  window.me = await signal.newIdentity();
  window.bytes = (text) => Uint8Array.fromBase64(text);
  // Keeps what arrives, and says yes to it.
  window.inbox = {};
  window.take = (mux, answer = true) => session.receive(mux, {
    ask: async (items) => (window.offered = items, window.asked = items.map((i) => i.path), answer),
    save: async (item, blob) => { inbox[item.path] = new Uint8Array(await blob.arrayBuffer()).toBase64(); },
  });
  window.files = (all) => Object.entries(all).map(([path, data]) => ({ path, file: new Blob([bytes(data)]) }));
  return me.id;
}"""


# Two pages find each other by a `.local` name. A hosted macOS runner does not resolve those.
ARGS = ["--disable-features=WebRtcHideLocalIpsWithMdns"] if sys.platform == "darwin" else []


def fixture(name):
    return json.loads((FOLDER / name).read_text("utf-8"))


class Quiet(SimpleHTTPRequestHandler):
    # Windows may name another type, and a browser runs no module with that.
    extensions_map = {".js": "text/javascript", ".html": "text/html"}

    def log_message(self, format, *args):
        pass


def in_browser(check, pages=1, seconds=60):
    """Runs `check(*pages)`, each a page of its own with the peer loaded as `page.id`."""
    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(Quiet, directory=str(ROOT / "interop/rtc")))
    threading.Thread(target=server.serve_forever, daemon=True).start()

    async def run():
        async with async_playwright() as p:
            try:
                browser = await p.chromium.launch(args=ARGS)
            except PlaywrightError as e:
                if "playwright install" in str(e) and not os.environ.get("CI"):
                    pytest.skip("no Chromium: uv run playwright install chromium")
                raise
            try:
                made = [await browser.new_page() for _ in range(pages)]
                errors = []
                for page in made:
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    await page.goto(f"http://127.0.0.1:{server.server_port}/blake3.js")
                    page.id = await page.evaluate(LOAD)  # ty: ignore[missing-attribute]
                async with asyncio.timeout(seconds):
                    await check(*made)
                assert not errors
            finally:
                await browser.close()

    try:
        asyncio.run(run())
    finally:
        server.shutdown()
        server.server_close()


def b64(data):
    return base64.b64encode(data).decode()


def test_digests():
    """At the edges of blocks, chunks and trees, in one piece and in many."""
    sizes = [0, 1, 63, 64, 65, 1023, 1024, 1025, 2048, 2049, 3072, 4096, 5121, 7 * 1024, 31 * 1024 + 7, 300_001]
    data = os.urandom(max(sizes))

    async def check(page):
        made = await page.evaluate(
            """([data, sizes]) => sizes.flatMap((size) => [size + 1, 1000, 64, 7].map((step) => {
              const hash = new blake3.Blake3();
              const whole = bytes(data).subarray(0, size);
              for (let at = 0; at < size; at += step) hash.update(whole.subarray(at, at + step));
              return hash.digest().toHex();
            }))""",
            [b64(data), sizes],
        )
        assert made == [blake3(data[:size]).hexdigest() for size in sizes for _ in range(4)]

    in_browser(check)


def test_messages():
    """Of the fixtures, those that may reach a peer without capabilities."""
    known = {"hello", "offer", "accept", "decline", "progress", "cancel", "complete"}
    control = fixture("control-v2.json")
    foreign = {"manifest", "page_index", "first_item", "snapshot_blake3", "total_pages", "item_ids"}
    valid, refused = [], [c["frame_hex"][8:] for c in control["raw"] if len(c["frame_hex"]) > 8]
    for case in control["valid"]:
        message = {k: v for k, v in case["message"].items() if v is not None}  # null is absent
        fine = message["type"] in known and not foreign & message.keys()
        fine = fine and not any("ranges" in i for i in message.get("items", []) if isinstance(i, dict))
        (valid if fine else refused).append(case["frame_hex"][8:])
    refused += [c["frame_hex"][8:] for c in control["malformed"]]
    assert len(valid) > 40 and len(refused) > 80

    async def check(page):
        script = """(all) => all.filter((hex) => {
          try { wire.check(wire.parse(Uint8Array.fromHex(hex))); return true; }
          catch (error) { if (error instanceof mux.Broken) return false; throw error; }
        })"""
        assert await page.evaluate(script, valid) == valid
        assert [bytes.fromhex(f).decode("utf-8", "replace") for f in await page.evaluate(script, refused)] == []

    in_browser(check)


def test_paths():
    paths = fixture("paths-v2.json")

    async def check(page):
        script = "(all) => all.map((path) => wire.isSafe(path, 1024))"
        assert all(await page.evaluate(script, paths["fine"]))
        assert not any(await page.evaluate(script, paths["refused"]))
        script = "(all) => all.map((items) => wire.contradicts(items.map(([kind, path]) => ({ kind, path }))))"
        assert all(await page.evaluate(script, paths["contradictions"]))
        assert not any(await page.evaluate(script, paths["no_contradictions"]))

    in_browser(check)


def test_streams():
    """The vectors of lan-bindings.md, whose streams this binding takes over."""
    vectors = fixture("bindings-draft.json")

    async def check(page):
        for case in vectors["accepted"] + vectors["refused"]:
            for size in (5, 100_000):
                if size == 5 and any(p["zeros"] for p in case["send"]):
                    continue
                got = await page.evaluate(
                    """([send, size]) => {
                      const whole = mux.join(send.flatMap((p) => Array(p.times).fill(
                        mux.join([Uint8Array.fromHex(p.hex), new Uint8Array(p.zeros)]))));
                      const said = [];
                      const made = new mux.Mux({ write: async (b) => said.push(b), close() {}, abort() {} }, false);
                      for (let at = 0; at < whole.length; at += size) made.read(whole.slice(at, at + size));
                      const streams = Object.fromEntries([...made.streams].map(([id, s]) => {
                        const data = mux.join(s.got);
                        const zeros = data.length > 100 && data.every((b) => !b);
                        const held = zeros ? { zeros: data.length } : { data: new TextDecoder().decode(data) };
                        return [id, { ...held, end: s.resetWith ?? (s.received ? "fin" : null) }];
                      }));
                      const reason = made.reason;
                      made.close(0);
                      return new Promise((done) => setTimeout(() =>
                        done({ streams, reason, said: mux.join(said).toHex() })));
                    }""",
                    [case["send"], size],
                )
                goodbye = mux.number(mux.CLOSE, 0, 1 if case in vectors["refused"] else 0).hex()
                if case in vectors["refused"]:
                    assert got["reason"] == "closed by this peer: 1", case["name"]
                    assert got["said"].endswith(goodbye), case["name"]
                else:
                    assert got["reason"] is None and got["streams"] == case["streams"], case["name"]
                    assert got["said"] == case["answer_hex"] + goodbye, case["name"]

    in_browser(check)


FILES = {"hello.txt": b"hello", "empty": b"", "a/b.bin": os.urandom(3_000_000), "é.bin": os.urandom(70_000)}


def python_peer(home, signal=None) -> Peer:
    store = Store(home)
    return Peer(rtc.Endpoint(store.secret_key(), signal), store)


async def yes(_):
    return True


async def browser_sends(page, peer, files, seconds=40):
    """What the page says about it."""
    code = await page.evaluate("async (to) => (window.link = await signal.offer(me, to)).code", peer.id)
    answer = await peer.endpoint.answer(code)
    async with asyncio.timeout(seconds):
        return await page.evaluate(
            "async ([code, all]) => session.send(await link.finish(code), files(all))",
            [answer, {name: b64(data) for name, data in files.items()}],
        )


def signal_to(page, answer="true"):
    """Brings codes to a page that takes what comes."""

    async def bring(_, code):
        script = f"""async (code) => {{
          const link = await signal.answer(me, code);
          window.ended = link.opened.then((mux) => take(mux, {answer}));
          return link.code;
        }}"""
        return await page.evaluate(script, code)

    return bring


def test_a_browser_sends_files(tmp_path):
    async def check(page):
        peer = python_peer(tmp_path / "home")
        peer.inbox, peer.ask = tmp_path / "in", yes
        serving = asyncio.create_task(peer.serve())
        out = await browser_sends(page, peer, FILES)
        assert out == {"items": dict.fromkeys(FILES, "saved")}
        assert {n: (peer.inbox / n).read_bytes() for n in FILES} == FILES
        serving.cancel()
        await peer.endpoint.close()

    in_browser(check)


def test_a_browser_receives_files(tmp_path):
    async def check(page):
        peer = python_peer(tmp_path / "home", signal_to(page))
        source = tmp_path / "src"
        for name, data in FILES.items():
            (source / name).parent.mkdir(parents=True, exist_ok=True)
            (source / name).write_bytes(data)
        (source / "nothing").mkdir()  # a download cannot hold an empty folder
        async with asyncio.timeout(40):
            out = await push(peer, rules.Link(page.id, "push", [], [], None), [source])
        ends = {i["path"]: i["status"] for i in out["items"]}
        assert ends == {**{f"src/{n}": "received" for n in FILES}, "src/nothing": "skipped"}, out
        assert (await page.evaluate("ended")).get("error") is None
        held = await page.evaluate("inbox")
        assert {n: base64.b64decode(d) for n, d in held.items()} == {f"src/{n}": d for n, d in FILES.items()}
        await peer.endpoint.close()

    in_browser(check)


def test_two_browsers():
    async def check(a, b):
        code = await a.evaluate("async (to) => (window.link = await signal.offer(me, to)).code", b.id)
        answer = await signal_to(b)(None, code)
        data = {n: b64(d) for n, d in FILES.items()}
        out = await a.evaluate(
            """async ([code, all]) => session.send(await link.finish(code), files(all).map(({path, file}, i) => {
              const lastModified = [-2000, 0, 2000, 2 ** 53][i];
              const chosen = new File([file], path, {lastModified});
              return {path, file: chosen, modified: chosen.lastModified};
            }))""",
            [answer, data],
        )
        assert out == {"items": dict.fromkeys(FILES, "received")}
        assert await b.evaluate("inbox") == data
        old, epoch, recent, large = await b.evaluate("offered")
        assert "modified_ms" not in old and "modified_ms" not in large
        assert epoch["modified_ms"] == 0 and recent["modified_ms"] == 2000

    in_browser(check, pages=2)


def test_a_no(tmp_path):
    async def check(page):
        peer = python_peer(tmp_path / "home", signal_to(page, "false"))
        (tmp_path / "x").write_bytes(b"x")
        out = await push(peer, rules.Link(page.id, "push", [], [], None), [tmp_path / "x"])
        assert out["declined"] == "user_declined"
        assert await page.evaluate("ended") == {"declined": "user_declined"}
        await peer.endpoint.close()

    in_browser(check)


def test_a_cancel_takes_the_question_back(tmp_path):
    async def check(page):
        peer = python_peer(tmp_path / "home", signal_to(page))
        await page.evaluate(
            """() => { window.take = (mux) => session.receive(mux, {
              ask: (items) => (window.asked = items, new Promise(() => {})), save() { throw new Error("nobody said yes"); } }); }"""
        )
        (tmp_path / "x").write_bytes(b"x")
        sending = asyncio.create_task(push(peer, rules.Link(page.id, "push", [], [], None), [tmp_path / "x"]))
        await page.wait_for_function("window.asked")
        peer.cancelled.set()
        assert (await sending)["cancelled"]
        assert await page.evaluate("ended") == {"cancelled": True}
        await peer.endpoint.close()

    in_browser(check)


def test_a_file_that_changes_under_way_is_not_saved():
    """The receiver checks each file against the digest at its end."""

    async def check(a, b):
        code = await a.evaluate("async (to) => (window.link = await signal.offer(me, to)).code", b.id)
        answer = await signal_to(b)(None, code)
        out = await a.evaluate(
            """async (code) => {
              const [bad, good] = [new Blob(["xx"]), new Blob(["fine"])];
              // Its size is offered, and then there are fewer bytes.
              const short = { size: 9, slice: (from, to) => new Blob(["short"]).slice(from, to) };
              return session.send(await link.finish(code), [
                { path: "short", file: short }, { path: "good", file: good }, { path: "bad", file: bad }]);
            }""",
            answer,
        )
        assert out["items"] == {"short": "failed:not_received", "good": "received", "bad": "received"}

    in_browser(check, pages=2)


def test_fingerprints():
    cases = fixture("fingerprints-v2.json")["cases"]

    async def check(page):
        # The module looks for the page around it. Only its function matters here.
        script = """async (ids) => {
          document.body.innerHTML = '<p id="status"></p>';
          const { fingerprint } = await import("/page.js");
          return ids.map(fingerprint);
        }"""
        assert await page.evaluate(script, [c["peer_id"] for c in cases]) == [c["fingerprint"] for c in cases]

    in_browser(check)


# --- Codes ---


def endpoint():
    return rtc.Endpoint(secrets.token_bytes(32))


def test_incoming_address_follows_the_channel():
    async def check():
        receiver = endpoint()
        channel = Mock(spec=rtc.Channel)
        channel.read.side_effect = asyncio.Event().wait
        channel.addresses.return_value = ["192.0.2.1:42"]
        made = asyncio.create_task(receiver._made(channel, False, str(endpoint().id())))
        made.add_done_callback(receiver._arrives)
        try:
            await made
            incoming = await receiver.accept_next()
            assert (await incoming.remote_addr()).addr == "192.0.2.1:42"
            channel.addresses.return_value = []
            assert not (await incoming.remote_addr()).addr
        finally:
            await receiver.close()

    asyncio.run(check())


def resigned(key, code, **changes):
    payload = json.loads(base64.urlsafe_b64decode(code[len(rtc.START) :].split(".")[0] + "=="))
    return rtc._code(key, {k: v for k, v in {**payload, **changes}.items() if v is not None})[0]


GOOD = {"ip": "192.0.2.1", "port": 9, "priority": 1, "type": "host"}
CHANGES = [
    {"v": 2},
    {"kind": "answer"},
    {"to": "ab" * 32},
    {"from": "ab" * 32},  # signed by another key
    {"fingerprint": "AB" * 32},
    {"fingerprint": None},
    {"ufrag": "abcd\r\na=x"},
    {"ufrag": "abcd\n"},
    {"pwd": "short"},
    {"candidates": []},
    {"candidates": [GOOD] * 17},
    {"candidates": [{**GOOD, "type": "relay"}]},
    {"candidates": [{**GOOD, "type": "prflx"}]},
    {"candidates": [{**GOOD, "ip": "example.com"}]},
    {"candidates": [{**GOOD, "ip": "192.0.2.1 9 typ host\r\n"}]},
    {"candidates": [{**GOOD, "port": 0}]},
    {"candidates": [{**GOOD, "port": True}]},
    {"candidates": [{**GOOD, "priority": 2**32}]},
    {"candidates": [None]},
]


def test_codes_that_nobody_may_take():
    """Both implementations refuse the same ones, before a packet leaves."""

    async def check(page):
        key = Ed25519PrivateKey.generate()
        a = identity.raw(key.public_key()).hex()
        fields = {
            "v": 1, "kind": "offer", "from": a, "to": page.id, "ufrag": "abcd", "pwd": "p" * 22,
            "fingerprint": "ab" * 32, "candidates": [GOOD, {**GOOD, "ip": "2001:db8::1"},
                                                     {**GOOD, "ip": "0" * 8 + "-0000-0000-0000-" + "0" * 12 + ".local"}],
        }  # fmt: skip
        good = rtc._code(key, fields)[0]
        head, payload, mark = good[: len(rtc.START)], *good[len(rtc.START) :].split(".")
        bad = [resigned(key, good, **change) for change in CHANGES]
        bad += [
            "", "hello", head + payload, good + ".x", head + mark + "." + mark, good + "\0", head + payload[:-4] + "." + mark,
            head + payload + "." + mark[:-3], "pdrtc2." + payload + "." + mark, good + " " * rtc.LONGEST,
            rtc._code(Ed25519PrivateKey.generate(), fields)[0],
        ]  # fmt: skip
        script = """async ([codes, to]) => Promise.all(codes.map((code) =>
          signal.open(code, "offer", to).then(() => true, (e) => { if (e instanceof mux.Broken) return false; throw e; })))"""
        assert await page.evaluate(script, [[good, *bad], page.id]) == [True] + [False] * len(bad)
        assert rtc.open_code(good, "offer", page.id).fields == fields
        for code in bad:
            with pytest.raises(rtc.BadCode):
                rtc.open_code(code, "offer", page.id)

    in_browser(check)


def test_a_local_address_goes_before_a_vpn(monkeypatch):
    """A stranger may only offer over the local network (§9.1), and ICE takes the way that is named first."""

    async def check():
        channel = rtc.Channel()
        lines = [f"a=candidate:{i} 1 udp 2130706431 {ip} 9 typ host" for i, ip in enumerate(ADDRESSES)]
        await channel.pc.setLocalDescription(await channel.pc.createOffer())
        shown = SimpleNamespace(sdp="\r\n".join([channel.pc.localDescription.sdp.split("a=candidate")[0], *lines,
            "a=ice-ufrag:abcd", "a=ice-pwd:" + "p" * 22, "a=fingerprint:sha-256 AB:CD"]))  # fmt: skip
        monkeypatch.setattr(rtc.RTCPeerConnection, "localDescription", shown)
        found = {c["ip"]: c["priority"] for c in (await channel.fields())["candidates"]}
        assert found["192.168.1.2"] == found["fd00::1"] > found["100.64.0.1"] == found["fd7a:115c:a1e0::1"] > 0
        await channel.pc.close()

    ADDRESSES = ["100.64.0.1", "192.168.1.2", "fd7a:115c:a1e0::1", "fd00::1"]
    asyncio.run(asyncio.wait_for(check(), 20))


def test_only_the_answer_to_this_offer_counts():
    async def check():
        a, b, c = endpoint(), endpoint(), endpoint()
        old, new = await a.offer(str(b.id())), await a.offer(str(b.id()))
        answer = await b.answer(old.code)
        for wrong in (answer, resigned(c._key, answer, **{"from": str(c.id()), "offer": None})):
            with pytest.raises(rtc.BadCode):
                await new.finish(wrong)
        with pytest.raises(rtc.BadCode):
            await c.answer(new.code)  # it is for b
        await asyncio.gather(*(e.close() for e in (a, b, c)))

    asyncio.run(asyncio.wait_for(check(), 30))


def test_whoever_replays_a_code_gets_no_connection(monkeypatch):
    """The signature names a certificate, and DTLS asks for its key."""
    monkeypatch.setattr(rtc, "CONNECT", 4)

    async def check():
        a, b = endpoint(), endpoint()
        started = await a.offer(str(b.id()))
        # Somebody who saw the code of a puts its own way to the network next to it, with a's fingerprint.
        thief = rtc.Channel()
        own = await thief.fields()
        stolen = {**rtc.open_code(started.code, "offer", str(b.id())).fields, **own}
        real = rtc.open_code(started.code, "offer", str(b.id())).fields["fingerprint"]
        stolen["fingerprint"] = real
        victim = rtc.Channel()
        await victim.pc.setRemoteDescription(rtc._description(stolen))
        answer = {**stolen, "kind": "answer", **await victim.fields()}
        await thief.pc.setRemoteDescription(rtc._description(answer))
        with pytest.raises((EOFError, TimeoutError)):
            await victim.opened()
        await asyncio.gather(victim.pc.close(), thief.pc.close(), a.close(), b.close())

    asyncio.run(asyncio.wait_for(check(), 30))


def test_an_endpoint_makes_only_a_few_connections_at_once(monkeypatch):
    async def check():
        a, b = endpoint(), endpoint()
        for _ in range(rtc.WAITING):
            await b.answer((await a.offer(str(b.id()))).code)
        with pytest.raises(Gone, match="too many"):
            await b.answer((await a.offer(str(b.id()))).code)
        # An offer that nobody answers leaves nothing behind.
        mine = SimpleNamespace(id=b.id)
        before = len(a._pending)
        for _ in range(2):

            async def lost(_, __):
                raise Gone("the courier is gone")

            a._signal = lost
            with pytest.raises(Gone, match="courier"):
                await a.connect(mine, frames.ALPN)
        assert len(a._pending) == before

        # Nor does one that never came to be.
        async def nowhere(_):
            raise Gone("no network")

        with monkeypatch.context() as patch, pytest.raises(Gone, match="no network"):
            patch.setattr(rtc.Channel, "fields", nowhere)
            await a.offer(str(b.id()))
        assert len(a._pending) == before
        await asyncio.gather(a.close(), b.close())

    asyncio.run(asyncio.wait_for(check(), 40))


# --- The page and the command that a person starts ---


def with_command(tmp_path, arguments, check):
    """Runs `rtc.py`, and `check(page, said)` with its page open. `said()` is the next line that it prints."""
    command = [sys.executable, str(ROOT / "interop/python/rtc.py"), "--home", str(tmp_path / "home"), *arguments]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as running:
        try:
            assert (lines := running.stdout)

            def said():
                return json.loads(lines.readline())

            async def run(page):
                listening = said()
                await page.goto(listening["open"])
                await page.locator("#status", has_text="Ready.").wait_for()
                assert await page.text_content("#theirs") == listening["fingerprint"]
                await check(page, said, listening["open"])

            in_browser(run)
        finally:
            running.kill()


def test_the_page_sends(tmp_path):
    (tmp_path / "photo.bin").write_bytes(data := os.urandom(400_000))

    async def check(page, _, address):
        await page.set_input_files("#files", tmp_path / "photo.bin")
        # An attempt that the other device refuses closes its connection.
        await page.evaluate(
            "() => { const Real = RTCPeerConnection;"
            " window.RTCPeerConnection = function (...a) { return (window.made = new Real(...a)); }; }"
        )
        await page.route("**/offer", lambda route: route.fulfill(status=400, body="too many devices"))
        await page.click("#send button")
        await page.locator("#status", has_text="too many devices").wait_for()
        assert await page.evaluate("made.connectionState") == "closed"
        await page.unroute("**/offer")

        await page.click("#send button")
        await page.locator("#status", has_text="Done.").wait_for()
        assert await page.text_content("#results") == "photo.bin: saved on the other device"
        # Another website may not use this program.
        answers = await page.evaluate("fetch('offer', { method: 'POST', body: 'x' }).then((r) => r.status)")
        foreign = await page.request.post(address + "offer", data="x", headers={"origin": "https://example.com"})
        assert (answers, foreign.status) == (400, 403)

    with_command(tmp_path, ["receive", "--yes", "--into", str(tmp_path / "in")], check)
    assert (tmp_path / "in/photo.bin").read_bytes() == data


def test_the_page_receives(tmp_path):
    (tmp_path / "photo.bin").write_bytes(data := os.urandom(400_000))

    async def check(page, said, _):
        await page.click("#look")
        await page.wait_for_selector("#question:not([hidden])")
        assert await page.text_content("#offered") == "photo.bin (400KB)"
        async with page.expect_download() as download:
            await page.click("#yes")
        assert Path(await (await download.value).path()).read_bytes() == data
        await page.locator("#status", has_text="Done.").wait_for()
        done = await asyncio.to_thread(said)
        assert [i["status"] for i in done["items"]] == ["received"], done

    with_command(tmp_path, ["send", str(tmp_path / "photo.bin")], check)
