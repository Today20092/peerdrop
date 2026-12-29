"""volunteer_browser.py checks browser transfers over an isolated Linux relay.

bash interop/studies/volunteer_browser.sh CLI WEB_DIRECTORY

See docs/protocol/compatibility/pairs.md for the offline setup.
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import json
import os
import time
from importlib.metadata import version
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
import kit
import pair_matrix as matrix
from peerdrop_kit.browser import WebPeer
from playwright.async_api import async_playwright

RELAY = "https://relay.loop.test:7443/"
AUTO = ["--experimental-volunteer-relays", "--relay-seed", "seed.json", "--ca", "ca.pem"]
PRIVATE = ["--route-policy", "private_only", "--relay", RELAY, "--ca", "ca.pem"]


class Page(WebPeer):
    origin: str

    async def load(self):
        self.url = self.url.replace(f"http://127.0.0.1:{self.server.server_port}/", self.origin)
        ready = await super().load()
        assert self.page.url.startswith(self.origin) and await self.page.evaluate("window.isSecureContext")
        return ready


def receipt(reply, status):
    assert reply["state"] == "arrived" and reply["items"]["counts"] == {status: 1}
    assert reply["volunteer_relay"] and "relay" in reply["path"]


async def to_page(program, home, source, peer, route):
    invitation = home.parent / "page.link"
    invitation.write_text(await peer.page.input_value("#link"))
    args = ("send", source, "--to", invitation, *route, "--protocol", "2", "--attempts", "1", "--timeout", "35s")
    async with matrix.cli(program, home, *args) as sender:
        if route == PRIVATE:
            result, _ = await sender.communicate()
            assert sender.returncode and json.loads(result)["reason"] == "route_policy"
            assert not any(e["event"] == "asked" for e in peer.events) and not await peer.files()
            return "route_policy"
        offer = await peer.until(lambda e: e["event"] == "asked")
        assert not await peer.files()
        if peer.ready["durable"]:
            await peer.answer(offer["question"])
            status = "saved"
        else:
            async with peer.page.expect_download() as download:
                await peer.answer(offer["question"])
            assert (await (await download.value).path()).read_bytes() == source.read_bytes()
            status = "received"
        event = await peer.until(lambda e: e["event"] == "received")
        assert [item["status"] for item in event["items"]] == [status]
        assert await peer.files() == ({source.name: source.read_bytes()} if status == "saved" else {})
        result, _ = await sender.communicate()
        assert sender.returncode == 0
        receipt(json.loads(result), status)
        return status


async def to_command(program, home, source, peer, route):
    inbox = home.parent / "inbox"
    inbox.mkdir()
    async with matrix.cli(program, home, "serve", *route, "--inbox", inbox) as server:
        ready = json.loads(await server.stdout.readline())
        assert ready["event"] == "ready"
        await peer.send(ready["link"], [source], "uninvited")
        end = await peer.until(lambda e: e["event"] == "ended")
        assert [i["end"] for i in end["items"]] == ["not_delivered"] and not list(inbox.iterdir())
        if route == PRIVATE:
            assert end["error"].startswith("no route that both devices allow")
            return "route_policy"
        # A stranger on a relay needs a grant even with --inbox. Bind it to this page and still ask.
        assert end["declined"] == "unauthorized"
        peer.events.clear()
        invitation = home.parent / "inbox.secret"
        grant = ("token", "create", "--into", inbox, "--ask", "--uses", "1", "--peer", peer.id)
        limits = ("--max-total-bytes", str(source.stat().st_size), "--link-file", invitation)
        async with matrix.cli(program, home, *grant, *limits) as issuer:
            output, _ = await issuer.communicate()
            assert issuer.returncode == 0 and json.loads(output)["ok"]
        await peer.send(invitation.read_text().strip(), [source], "invited")
        offer = await matrix.question(server.stdout)
        assert offer["peer"] == peer.id and offer["names"] == [source.name] and offer["bytes"] == source.stat().st_size
        assert not list(inbox.iterdir())
        async with matrix.cli(program, home, "approve", "--", offer["id"]) as approver:
            result, _ = await approver.communicate()
            assert approver.returncode == 0 and json.loads(result)["ok"]
        end = await peer.until(lambda e: e["event"] == "ended")
        assert end["items"] == [{"path": source.name, "end": "saved"}]
        while line := await server.stdout.readline():
            event = json.loads(line)
            if event.get("event") == "received":
                receipt(event, "saved")
                assert [f.name for f in inbox.iterdir() if f.is_file()] == [source.name]
                assert (inbox / source.name).read_bytes() == source.read_bytes()
                return "saved"
        raise AssertionError("no receiver receipt")


async def cell(program, site, engine, folder, storage, route, direction):
    folder.mkdir()
    source = folder / "generated.bin"
    source.write_bytes(os.urandom((1 << 20) + 17))
    peer = Page(engine, site, folder / "profile")
    home = folder / "cli"
    try:
        with matrix.tls_front(peer.server.server_port, "server.pem", "server.key") as peer.origin:
            assert await peer.open(storage=storage, relay=RELAY)
            assert peer.ready["durable"] == (storage == "durable")
            result = await direction(program, home, source, peer, route)
            cached = home / "relays" / "list.json"
            if route == AUTO:
                assert len(json.loads(cached.read_bytes())["entries"]) == 1
            else:
                assert not cached.exists()
            assert peer.context and peer.context.browser
            return dict(
                direction="cli-to-page" if direction == to_page else "page-to-cli",
                chromium=peer.context.browser.version,
                page_receive_mode=storage,
                route="private_only" if route == PRIVATE else "auto_volunteer",
                outcome=result,
                matched_bytes=source.stat().st_size if result != "route_policy" else 0,
            )
    finally:
        await peer.close()


async def run(program, site):
    relay_seed = dict(type="x-relay-seed", version=1, made=int(time.time()), relays=[])
    Path("empty.json").write_text(json.dumps(relay_seed))
    Path("seed.json").write_text(json.dumps(relay_seed | {"relays": [RELAY]}))
    homes = Path.cwd()
    listen = ("--name", "relay.loop.test", "--bind", "198.18.0.1", "--port", "7443", "--no-port-mapping")
    credentials = ("--cert", "server.pem", "--cert-key", "server.key")
    limits = ("--cap", "none", "--device-rate", "none", "--total-rate", "none")
    args = ("relay", "run", *listen, *credentials, *limits, "--announce", "--seed", "empty.json")

    async def status():
        async with matrix.cli(program, homes / "runner", "relay", "status") as check:
            data, _ = await check.communicate()
            return json.loads(data)

    binary, page = matrix.executable_digest(program), matrix.web_digest(site)
    cases = []
    async with matrix.cli(program, homes / "runner", *args) as relay, async_playwright() as pw:
        async with asyncio.timeout(15):
            while not (await status()).get("running"):
                assert relay.returncode is None
                await asyncio.sleep(0.1)
        for route in (PRIVATE, AUTO):
            for storage in ("durable", "downloads"):
                for direction in (to_page, to_command):
                    print(route[0], storage, direction.__name__, file=sys.stderr)
                    async with asyncio.timeout(70):
                        cases.append(
                            await cell(program, site, pw.chromium, homes / str(len(cases)), storage, route, direction)
                        )
        async with asyncio.timeout(10):
            # The status file is a periodic snapshot. Both legs count towards the relay total.
            while (total := (await status())["bytes"]) <= 2 * sum(row["matched_bytes"] for row in cases):
                await asyncio.sleep(0.2)
    assert binary == matrix.executable_digest(program) and page == matrix.web_digest(site)
    assert len({row["chromium"] for row in cases}) == 1
    study = Path(__file__)
    print(
        json.dumps(
            dict(
                schema=1,
                kit=kit.VERSION,
                contract_blake3=kit.contract(),
                platform="Linux",
                route="isolated HTTPS volunteer relay",
                protocol=2,
                playwright=version("playwright"),
                study_blake3={p.name: matrix.executable_digest(p) for p in [study, study.with_suffix(".sh")]},
                cli_version=matrix.rust_version(program),
                cli_blake3=binary,
                page_blake3=page,
                relay_bytes=total,
                cells=cases,
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    if (
        not __debug__
        or Path.cwd() != Path("/run/lab")
        or Path.home() != Path.cwd()
        or os.getuid() != 0
        or Path("/proc/self/uid_map").read_text().split()[::2] != ["0", "1"]
    ):
        sys.exit("Use volunteer_browser.sh in a disposable Linux namespace")
    try:
        asyncio.run(run(Path(sys.argv[1]), Path(sys.argv[2])))
    except Exception as exc:
        # CLI output and browser errors may contain links. Only report the failure location.
        import traceback

        lines = [f.lineno for f in traceback.extract_tb(exc.__traceback__) if f.filename == __file__]
        sys.exit(f"{type(exc).__name__} in volunteer_browser.py at lines {lines}")
