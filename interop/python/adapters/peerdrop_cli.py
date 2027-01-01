"""The kit's adapter for the `peerdrop` command: python peerdrop_cli.py PATH_TO_PEERDROP

Transfers use the installed command. Public vectors optionally use a separate Rust library adapter.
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


def forget(home):
    """What the command removes of a delivery once it is old (`prune` in crates/peerdrop/src/delivery.rs):
    its record and its intents. Tokens, their uses and unfinished files stay. Only names are read."""
    for kept in (home / "state").glob("*.json"):
        if kept.name.startswith(("got-", "gave-", "will-")):
            kept.unlink()


class Adapter:
    # From `open` on.
    home: str
    inbox: Path

    def __init__(self, program):
        self.program, self.running, self.tasks = program, set(), []

    async def start(self, *args, stdin=subprocess.DEVNULL):
        process = await asyncio.create_subprocess_exec(
            self.program, *args, "--home", self.home, stdin=stdin, stdout=subprocess.PIPE, limit=1 << 20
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
        # §11.4, §11.5, §11.10 and the readers of §11.8 and §11.11; off unless turned on
        experiments = ["x-exec-mode", "x-symlink", "x-preview", "x-relay-list", "x-text-intent", "x-peerdrop-hold"]
        return {"name": name, "version": version, "storage": "durable", "experiments": experiments}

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
        link = v2.parse(link)
        return {"peer_id": link.peer, "addresses": link.addrs}

    async def listen(self, serving):
        while line := await serving.stdout.readline():
            message = json.loads(line)
            if message.get("event") == "asked":
                event("asked", question=message["id"])

    async def answer(self, question, accept, paths=None):
        if accept and paths is not None:
            if not paths:
                return await self.command("decline", question)
            result = await self.command("approve", question, *(f"--item={path}" for path in paths))
            if not result["ok"]:
                raise RuntimeError(result["reason"])
            return
        await self.command("approve" if accept else "decline", question)

    async def send(self, peer_id, addresses, token, paths, pipe, delivery_id, labels, digests):
        if digests and pipe:
            raise Unsupported("A pipe has no digest before the offer")
        if pipe and paths:
            raise Unsupported("`peerdrop send` takes a pipe or files, not both")
        self.sent = delivery_id or SENT
        link = self.link("push", peer_id, addresses, token)
        what = ["--stdin", pipe["name"]] if pipe else paths
        options = ["--experimental-ranges"] if digests else []
        if not labels:
            options.append("--no-labels")
        with open(pipe["file"] if pipe else os.devnull, "rb") as stdin:
            sending = await self.start(
                "send", *what, "--to", str(link), "--local", "--protocol", "2", "--attempts", "1",
                "--id", self.sent, *options, stdin=stdin,
            )  # fmt: skip
        names = [pipe["name"]] if pipe else [Path(p).name for p in paths]
        self.tasks.append(asyncio.create_task(self.ended(sending, names)))

    def link(self, mode, peer_id, addresses, token):
        file = Path(self.home).with_name("kit.link")
        file.write_text(v2.write(rules.Link(peer_id, mode, [], addresses, token)))
        return file

    async def fetch(self, peer_id, addresses, token, delivery_id):
        link = self.link("pull", peer_id, addresses, token)
        self.sent = SENT
        fetch = ["fetch", "--from", str(link), "--into", str(self.inbox), "--local", "--attempts", "1", "--id", SENT]
        record = Path(self.home) / "transfers" / f"t-{SENT}.json"
        if delivery_id and not record.exists():
            # The command goes on only with a delivery that it was offered, and
            # nobody offered this one: a fetch that reaches nobody, then its id.
            self.link("pull", peer_id, ["127.0.0.1:9"], token)
            await self.command(*fetch, "--timeout", "1s")
            record.write_text(json.dumps(json.loads(record.read_text()) | {"delivery": delivery_id}))
            self.link("pull", peer_id, addresses, token)
        fetching = await self.start(*fetch)
        self.tasks.append(asyncio.create_task(self.ended(fetching, None)))

    async def ended(self, sending, names):
        out, _ = await sending.communicate()
        self.running.discard(sending)
        said = json.loads(out)
        items = said.get("items", {})
        if names is None:
            # What was fetched is known by where it is now.
            names = [Path(p).relative_to(self.inbox.resolve()).as_posix() for p in said.get("saved", ())]
        # It lists those that did not arrive, and only counts the others.
        otherwise = "cancelled" if sending.returncode == 7 else "not_delivered"
        good = [k for k in items.get("counts", {}) if k in ("saved", "received")]
        ends = dict.fromkeys(names, good[0] if len(good) == 1 else otherwise)
        for item in items.get("not_arrived", ()):
            why = f":{item['reason']}" if item["status"] == "failed" else ""
            ends[item["path"]] = item["status"] + why
        ends |= dict.fromkeys(said.get("unconfirmed", ()), "unconfirmed")
        more = {}
        if sending.returncode == 7 and said.get("state") != "partial":
            more["cancelled"] = True
        if said.get("reason") == "delivery_gone":
            more["other_delivery"] = True
        elif sending.returncode in (3, 8) and not items:
            more["declined"] = said["reason"]
        event("ended", items=ends, **more)

    async def grant(self, grant, target, expired, max_uses, max_total_bytes, peer, first_peer, text):
        file = Path(self.home).with_name(f"{secrets.token_hex(4)}.link")
        # The person of the script is asked about each offer, also about those with a token.
        what = ["--into", target, "--ask"] if grant == "push" else ["--share", target]
        what += ["--expires", "1s"] if expired else []
        what += ["--uses", str(max_uses)] if max_uses else []
        what += [] if max_total_bytes is None else ["--max-total-bytes", str(max_total_bytes)]
        what += ["--peer", peer] if peer else []
        what += ["--first-peer"] if first_peer else []
        what += ["--text", text] if text else []
        await self.command("token", "create", *what, "--link-file", str(file))
        if expired:
            await asyncio.sleep(1.1)  # the shortest time that it can give a token
        return {"token": v2.parse(file.read_text()).token}

    async def revoke(self, token):
        await self.command("token", "revoke", rules.token_id(rules.token_secret(token)))

    async def pause(self, delivery_id, item_ids):
        await self.stop("pause", delivery_id, item_ids)

    async def cancel(self, delivery_id, item_ids):
        await self.stop("cancel", delivery_id, item_ids)

    async def stop(self, word, delivery_id, item_ids):
        items = [part for id in item_ids or () for part in ("--item", id)]
        stopping = self.command(word, delivery_id or self.sent, *items)
        if not items:
            # It answers once the transfer has ended, which the kit takes part in.
            self.tasks.append(asyncio.create_task(stopping))
        elif not (said := await stopping)["ok"]:
            raise RuntimeError(said)

    async def unfinished(self):
        return unfinished(self.inbox)

    async def forget(self):
        forget(Path(self.home))

    async def vector(self, kind, input):
        if len(sys.argv) < 3:
            raise Unsupported(f"the `peerdrop` command does not show how it computes a `{kind}`")
        process = await asyncio.create_subprocess_exec(sys.argv[2], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        output, _ = await process.communicate(json.dumps({"kind": kind, "input": input}).encode())
        if process.returncode:
            raise RuntimeError("the Rust vector adapter failed")
        return json.loads(output)

    def crash(self):
        for process in self.running:
            if process.returncode is None:
                process.kill()


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    asyncio.run(serve(Adapter(sys.argv[1])))
