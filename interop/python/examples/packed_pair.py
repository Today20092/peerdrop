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
    peer = Peer(endpoint, Store(home / "state"))
    peer.inbox = home / "inbox"
    original = home / "example.bin"
    original.write_bytes(os.urandom(65_537))
    invitation = home / "invitation"
    answers = []

    async def decide(offer):
        [item] = offer["items"]
        if item["path"] != original.name or item["kind"] != "file" or item["size"] != original.stat().st_size:
            return False
        answers.append(len(answers) == 0)
        return answers[-1]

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
                return False
            raise RuntimeError(f"the {operation} example did not reject the wrong link")
        if (process.returncode, output.strip()) == (0, b"arrived: true"):
            return True
        if process.returncode and output.strip() == b"arrived: false":
            return False
        raise RuntimeError(f"the {operation} example did not report a result")

    peer.ask = decide
    serving = asyncio.create_task(peer.serve())
    try:
        await swap("send", original, "pull")
        await swap("fetch", home / "wrong", "push")
        if not await swap("send", original, "push") or await swap("send", original, "push") or answers != [True, False]:
            raise RuntimeError("the sender and receiver disagree about consent")
        saved = peer.inbox / original.name
        if [p for p in peer.inbox.iterdir() if p.is_file()] != [saved] or saved.read_bytes() != original.read_bytes():
            raise RuntimeError("the receiver did not save exactly one matching file")
        peer.shared = saved
        into = home / "fetched"
        if not await swap("fetch", into, "pull") or (into / original.name).read_bytes() != original.read_bytes():
            raise RuntimeError("the fetch did not return the original bytes")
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
    print(json.dumps({"version": version("peerdrop-py"), "send": "saved", "refused": True, "fetch": "saved"}))
