"""The kit's adapter for the `peerdrop` command: python peerdrop_cli.py PATH_TO_PEERDROP

It starts the program as a person or script would, and reads only what it prints.
"""

import asyncio
import json
import os
import secrets
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from peerdrop_kit.adapter import Unsupported, event, serve, unfinished
from peerdrop_py import rules
from peerdrop_py.v2 import link as v2

SENT = "kit"  # the id of the one transfer that it starts


class Adapter:
    def __init__(self, program):
        self.program, self.running, self.home, self.inbox, self.tasks = program, set(), None, None, []

    async def start(self, *args, stdin=subprocess.DEVNULL):
        process = await asyncio.create_subprocess_exec(
            self.program, *args, "--home", self.home, stdin=stdin, stdout=subprocess.PIPE
        )
        self.running.add(process)
        return process

    async def command(self, *args) -> dict:
        """Runs one to its end. It prints one JSON object."""
        process = await self.start(*args)
        out, _ = await process.communicate()
        self.running.discard(process)
        return json.loads(out)

    async def describe(self):
        version = subprocess.run([self.program, "--version"], capture_output=True, text=True, check=True)
        name, version = version.stdout.split()
        return {"name": name, "version": version, "storage": "durable"}

    async def open(self, side, home, inbox, strangers, max_bytes):
        self.home, self.inbox = home, Path(inbox)
        if side == "initiator":
            return {}
        show = ["--inbox", inbox] if strangers == "ask" else []
        cap = ["--max-bytes", str(max_bytes)] if max_bytes else []
        serving = await self.start("serve", "--local", *show, *cap)
        ready = json.loads(await serving.stdout.readline())
        self.tasks.append(asyncio.create_task(self.listen(serving)))
        link = ready["link"]
        link = v2.parse(link) if link.startswith("peerdrop://v2/") else rules.parse_link(link)
        return {"peer_id": link.peer, "addresses": link.addrs}

    async def listen(self, serving):
        while line := await serving.stdout.readline():
            message = json.loads(line)
            if message.get("event") == "asked":
                event("asked", question=message["id"])

    async def answer(self, question, accept, paths=None):
        if accept and paths is not None:
            raise Unsupported("`peerdrop approve` takes an offer as a whole")
        await self.command("approve" if accept else "decline", question)

    async def send(self, peer_id, addresses, token, paths, pipe, delivery_id, labels, digests):
        if not labels:
            raise Unsupported("`peerdrop send` has no meeting by code, so it always names itself")
        if digests:
            raise Unsupported("`peerdrop send` gives a digest only to a file that it sent before")
        if pipe and paths:
            raise Unsupported("`peerdrop send` takes a pipe or files, not both")
        link = Path(self.home).with_name("kit.link")
        link.write_text(v2.write(rules.Link(peer_id, "push", [], addresses, token)))
        what = ["--stdin", pipe["name"]] if pipe else paths
        with open(pipe["file"] if pipe else os.devnull, "rb") as stdin:
            self.sent = delivery_id or SENT
            sending = await self.start(
                "send", *what, "--to", str(link), "--local", "--protocol", "2", "--attempts", "1",
                "--id", self.sent, stdin=stdin,
            )  # fmt: skip
        names = [pipe["name"]] if pipe else [Path(p).name for p in paths]
        self.tasks.append(asyncio.create_task(self.ended(sending, names)))

    async def fetch(self, peer_id, addresses, token, delivery_id):
        raise Unsupported("`peerdrop fetch` speaks only version 1 yet (#48)")

    async def ended(self, sending, names):
        out, _ = await sending.communicate()
        said = json.loads(out)
        items = said.get("items", {})
        # It lists those that did not arrive, and only counts the others.
        otherwise = "cancelled" if sending.returncode == 7 else "not_delivered"
        good = [k for k in items.get("counts", {}) if k in ("saved", "received")]
        ends = dict.fromkeys(names, good[0] if len(good) == 1 else otherwise)
        for item in items.get("not_arrived", ()):
            why = f":{item['reason']}" if item["status"] == "failed" else ""
            ends[item["path"]] = item["status"] + why
        ends |= dict.fromkeys(said.get("unconfirmed", ()), "unconfirmed")
        more = {}
        if sending.returncode == 7:
            more["cancelled"] = True
        if sending.returncode in (3, 8) and not items:
            more["declined"] = said["reason"]
        event("ended", items=ends, **more)

    async def grant(self, grant, target, expired, max_uses, max_total_bytes, peer, first_peer, text):
        if text:
            raise Unsupported("`peerdrop token create` shares files, and no text")
        file = Path(self.home).with_name(f"{secrets.token_hex(4)}.link")
        # The person of the script is asked about each offer, also about those with a token.
        what = ["--into", target, "--ask"] if grant == "push" else ["--share", target]
        what += ["--expires", "1s"] if expired else []
        what += ["--uses", str(max_uses)] if max_uses else []
        what += [] if max_total_bytes is None else ["--max-total-bytes", str(max_total_bytes)]
        what += ["--peer", peer] if peer else []
        what += ["--first-peer"] if first_peer else []
        await self.command("token", "create", *what, "--link-file", str(file))
        if expired:
            await asyncio.sleep(1.1)  # the shortest time that it can give a token
        return {"token": rules.parse_link(file.read_text()).token}

    async def revoke(self, token):
        await self.command("token", "revoke", rules.token_id(rules.token_secret(token)))

    async def pause(self, delivery_id, item_ids):
        raise Unsupported("the `peerdrop` command cannot pause")

    async def cancel(self, delivery_id, item_ids):
        if item_ids:
            raise Unsupported("`peerdrop cancel` stops a transfer as a whole")
        self.tasks.append(asyncio.create_task(self.command("cancel", delivery_id or self.sent)))

    async def unfinished(self):
        return unfinished(self.inbox)

    async def forget(self):
        raise Unsupported("the `peerdrop` command forgets a delivery only with time")

    async def vector(self, kind, input):
        raise Unsupported(f"the `peerdrop` command does not show how it computes a `{kind}`")

    def crash(self):
        for process in self.running:
            if process.returncode is None:
                process.kill()


if __name__ == "__main__":
    asyncio.run(serve(Adapter(sys.argv[1])))
