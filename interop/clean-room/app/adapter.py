"""The adapter for the verification kit: JSON lines on stdin and stdout drive this peer.
docs/protocol/conformance.md, "Write an adapter", has every message."""

import asyncio
import json
import os
import sys
import threading

from peerdrop_lite import VERSION, link, route
from peerdrop_lite.peer import Peer
from peerdrop_lite.receive import Receiver
from peerdrop_lite.send import Sending, pipe_of


class Unsupported(Exception):
    pass


def write(message):
    sys.stdout.buffer.write(json.dumps(message).encode() + b"\n")
    sys.stdout.buffer.flush()


class Adapter:
    def __init__(self):
        self.peer = self.receiver = self.sending = None
        self.questions, self.tasks = {}, set()

    def start(self, work):
        task = asyncio.create_task(work)
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    async def describe(self):
        return {"name": "peerdrop-lite", "version": VERSION, "storage": "durable"}

    async def open(self, side, home, inbox, strangers, max_bytes):
        self.peer = await Peer.open(home, listens=side == "acceptor")
        if side != "acceptor":
            return {}
        self.receiver = Receiver(self.peer, inbox, self.ask, strangers == "ask", max_bytes, self.note)
        self.start(self.receiver.serve())
        return {"peer_id": self.peer.id, "addresses": self.peer.addresses()}

    @staticmethod
    def note(event):
        print(json.dumps(event), file=sys.stderr, flush=True)  # the kit shows it if a check fails

    async def ask(self, question):
        name = f"q{len(self.questions) + 1}"
        answer = asyncio.get_running_loop().create_future()
        self.questions[name] = (question, answer)
        write({"event": "asked", "question": name})
        return await answer

    async def answer(self, question, accept, paths=None):
        asked, answer = self.questions[question]
        if not answer.done():
            some = {i["id"] for i in asked["items"] if paths is None or i["path"] in paths}
            answer.set_result(some if accept else False)

    async def send(self, peer_id, addresses, token, paths, pipe, delivery_id, labels, digests):
        where = link.Link(peer_id, addrs=tuple(addresses), token=token)
        pipe = pipe and (pipe["name"], pipe_of(pipe["file"]))
        self.sending = Sending(self.peer, where, paths, pipe, delivery_id, labels, digests)
        self.start(self.finish(self.sending))

    async def finish(self, sending):
        out = await sending.run()
        self.note({"why": out["why"]})
        write({"event": "ended", **{k: out[k] for k in ("items", "declined", "cancelled")}})

    async def cancel(self, delivery_id, item_ids):
        if item_ids is not None:
            raise Unsupported("to cancel some items needs `pause`, which this peer does not have")
        (self.receiver or self.sending).cancel()

    async def unfinished(self):
        sizes = await asyncio.to_thread(self.receiver.unfinished)
        return {"files": len(sizes), "bytes": sum(sizes)}

    async def forget(self):
        self.receiver.forget()

    async def vector(self, kind, input):
        if kind == "link":
            try:
                read = link.parse(input["link"])
            except link.BadLink:
                return {"invalid": True}
            lists = {k: list(getattr(read, k)) for k in ("relays", "addrs", "hosts")}
            return {"peer": read.peer, "mode": read.mode, **lists, "token": read.token}
        if kind == "link_hints":
            found = link.hints(link.parse(input["link"]), input["policy"])
            return dict(zip(("relays", "addrs", "hosts"), found, strict=True))
        if kind == "fingerprint":
            return {"fingerprint": link.fingerprint(input["peer_id"])}
        if kind == "labels":
            return link.shown(input["sent"])
        if kind == "route":
            return route.both(input["one"], input["other"])
        raise Unsupported(f"this peer has no {kind}")

    async def handle(self, request):
        id, op = request.pop("id"), request.pop("op")
        known = {"describe", "open", "answer", "send", "cancel", "unfinished", "forget", "vector"}
        try:
            if op not in known:
                raise Unsupported(f"this peer cannot {op}")
            out = {"result": await getattr(self, op)(**request) or {}}
        except Unsupported as e:
            out = {"unsupported": str(e)}
        except Exception as e:
            out = {"error": f"{type(e).__name__}: {e}"}
        write({"id": id, **out})


async def main():
    adapter, loop, lines = Adapter(), asyncio.get_running_loop(), asyncio.Queue()

    def read():
        for line in sys.stdin.buffer:
            request = json.loads(line)
            if request["op"] == "crash":
                break
            loop.call_soon_threadsafe(lines.put_nowait, request)
        os._exit(0)  # as a crash: no goodbye to the other peer, and no file tidied

    threading.Thread(target=read, daemon=True).start()
    while True:
        adapter.start(adapter.handle(await lines.get()))


if __name__ == "__main__":
    asyncio.run(main())
