"""Use the installed Python peer with the Rust swap example, on loopback alone.

    python -I packed_pair.py PATH_TO_SWAP

The only files this example accepts or shares are generated here.
"""

import asyncio
import json
import os
import sys
import tempfile
from importlib.metadata import version
from pathlib import Path


async def exchange(command, home):
    from iroh import iroh_ffi as iroh
    from peerdrop_py.peer import Peer, Store
    from peerdrop_py.v2 import frames, link

    iroh.uniffi_set_default_event_loop(asyncio.get_running_loop())  # ty: ignore[invalid-argument-type]
    options = iroh.EndpointOptions(
        preset=iroh.preset_minimal(),
        relay_mode=iroh.RelayMode.disabled(),
        bind_addr="127.0.0.1:0",
        alpns=[frames.ALPN],
    )
    endpoint = await iroh.Endpoint.bind(options)
    received = []

    def report(event):
        if event["event"] == "received":
            received.append([item["status"] for item in event["items"]])

    peer = Peer(endpoint, Store(home / "state"), report=report)
    peer.inbox = home / "inbox"
    original = home / "example.bin"
    original.write_bytes(os.urandom(65_537))
    invitation = home / "invitation"
    plan, answers = ["accept", "decline", "cancel"], []

    async def decide(offer):
        [item] = offer["items"]
        if item["path"] != original.name or item["kind"] != "file" or item["size"] != original.stat().st_size:
            return False
        answer = plan[len(answers)] if len(answers) < len(plan) else "unexpected"
        answers.append(answer)
        return answer in ("accept", "cancel")

    async def swap(operation, path, mode):
        addresses = endpoint.bound_sockets()
        invitation.write_text(link.write(link.Link(peer.id, mode, [], addresses, None)), "utf-8")
        process = await asyncio.create_subprocess_exec(
            *command,
            operation,
            invitation,
            path,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            async with asyncio.timeout(40):
                output, _ = await process.communicate()
        finally:
            if process.returncode is None:
                process.kill()
                await process.wait()
        if (operation == "send") != (mode == "push"):
            if process.returncode == 1 and output.strip() == b"link_damaged":
                return "link_damaged"
            raise RuntimeError(f"the {operation} example did not reject the wrong link")
        if (process.returncode, output.strip()) == (0, b"arrived: true"):
            return "saved"
        if process.returncode in (1, 3) and output.strip() == b"arrived: false":
            return "declined"
        if process.returncode in (1, 7) and output.strip() == b"cancelled":
            return "cancelled"
        raise RuntimeError(f"the {operation} example did not report a result")

    hears = peer.hears

    def accepted(stops):
        # A stop before the answer is a decline (§6.7, rule 7). A transfer that hears of stops is past it.
        heard = hears(stops)
        if answers[-1:] == ["cancel"]:
            asyncio.get_running_loop().call_soon(peer.cancel)
        return heard

    peer.ask, peer.hears = decide, accepted
    serving = asyncio.create_task(peer.serve())
    try:
        await swap("send", original, "pull")
        await swap("fetch", home / "wrong", "push")
        sent = [await swap("send", original, "push") for _ in range(2)]
        if sent != ["saved", "declined"] or answers != plan[:2]:
            raise RuntimeError("the sender and receiver disagree about consent")
        saved = peer.inbox / original.name
        if [p for p in peer.inbox.iterdir() if p.is_file()] != [saved] or saved.read_bytes() != original.read_bytes():
            raise RuntimeError("the receiver did not save exactly one matching file")
        peer.shared = saved
        into = home / "fetched"
        if await swap("fetch", into, "pull") != "saved" or (into / original.name).read_bytes() != original.read_bytes():
            raise RuntimeError("the fetch did not return the original bytes")
        # Run this last because cancel stops every transfer on this peer.
        before = saved.stat()
        if await swap("send", original, "push") != "cancelled" or answers != plan:
            raise RuntimeError("the sender did not see the receiver cancel the third send")
        if received != [["saved"], ["cancelled"]]:
            raise RuntimeError("the receiver did not confirm the save and cancellation")
        after = saved.stat()
        if list(peer.inbox.iterdir()) != [saved] or before.st_ino != after.st_ino:
            raise RuntimeError("the cancelled send left a second file or replaced the first")
        if before.st_mtime_ns != after.st_mtime_ns or saved.read_bytes() != original.read_bytes():
            raise RuntimeError("the cancelled send changed the saved file")
    finally:
        tasks = [serving, *peer.serving]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await endpoint.close()


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        print(__doc__)
        sys.exit(0)
    if len(sys.argv) == 1:
        sys.exit(__doc__)

    import peerdrop_py

    if not Path(peerdrop_py.__file__).resolve().is_relative_to(Path(sys.prefix).resolve()):
        sys.exit("the peer did not come from this installation")
    with tempfile.TemporaryDirectory() as room:
        asyncio.run(exchange(sys.argv[1:], Path(room)))
    summary = {"send": "saved", "refused": True, "fetch": "saved", "cancelled": True}
    print(json.dumps({"version": version("peerdrop-py"), **summary}))
