"""upgrade.py - Drop only the final reply from a generated transfer, then check with a different CLI.

sh interop/studies/isolated.sh upgrade "$CLI" "$OTHER" "$OTHER_SHA256"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
from hashlib import file_digest
import json
import os
from pathlib import Path
from unittest.mock import patch

from lab import check_binary, check_lab, show_help

if __name__ == "__main__":
    show_help(__doc__, "PEERDROP OTHER OTHER_SHA256")

sys.path.insert(0, "/interop/local")
sys.path.insert(0, "/interop/python")
import kit
import pair_matrix
import trials
from peerdrop_py.v2 import frames, receive

REQUESTS = trials.RECORD["requests"]
APP = Path.cwd() / "editor.py"


async def invoke(program, home, *args):
    async with pair_matrix.cli(program, home, *args) as process:
        output, _ = await process.communicate()
        return process.returncode, json.loads(output)


async def command(program, home, operation):
    code, doc = await invoke(program, home, "describe")
    assert code == 0
    return trials.ask(APP, trials.describe(doc), REQUESTS[operation])["request"]


async def exchange(root, first, second, outcome):
    root.mkdir()
    home, inbox = root / "sender", root / "inbox"
    sample = root / "sample.bin"
    sample.write_bytes(trials.SAMPLE)
    prompts = 0
    original = receive.Serving._say_all
    offered = asyncio.Event()
    dropped = False

    async def consent(offer):
        nonlocal prompts
        prompts += 1
        assert prompts == 1 and [(i["path"], i["size"]) for i in offer["items"]] == [(sample.name, len(trials.SAMPLE))]
        offered.set()
        if outcome == "cancel":
            await asyncio.Future()
        return outcome != "decline"

    async def lose(session, message, entries, offer):
        nonlocal dropped
        if outcome == "lose" and message["type"] == "complete":
            assert (inbox / sample.name).read_bytes() == trials.SAMPLE
            dropped = True
            session.conn.close(frames.DONE, b"")
            return
        await original(session, message, entries, offer)

    request = await command(first, home, "send")
    delivery = request["delivery"]
    receiver = await pair_matrix.Receiver.open(root / "receiver", True)
    try:
        with patch.object(receive.Serving, "_say_all", lose):
            async with pair_matrix.listening(root, receiver, inbox, consent) as invitation:
                args = (sample, "--to", invitation, "--local", "--protocol", "2", "--attempts", "1", "--id", delivery)
                async with pair_matrix.cli(first, home, "send", *args) as sender:
                    if outcome == "cancel":
                        await offered.wait()
                        async with pair_matrix.cli(first, home, "cancel", delivery):
                            await sender.wait()
                    data, _ = await sender.communicate()
                    reply = json.loads(data)
                    code = sender.returncode
                if outcome == "lose":
                    assert dropped and code == 4 and reply["reason"] == "unconfirmed"
                    event = {"event": "ended", "delivery": delivery, "outcome": "unconfirmed", "recovery": "check"}
                    assert trials.editor(APP, event=event, delivery=delivery)["next"] == "check"
                    # No new offer, same home and delivery. Only describe and check are allowed here.
                    check = await command(second, home, "check")
                    assert check["delivery"] == delivery and check["peer"] == request["peer"]
                    code, reply = await invoke(second, home, "check", check["delivery"])
                if outcome in ("accept", "lose"):
                    assert code == 0 and reply["state"] == "arrived" and reply["items"]["counts"] == {"saved": 1}
                    assert list(inbox.iterdir()) == [inbox / sample.name]
                    assert (inbox / sample.name).read_bytes() == trials.SAMPLE
                    status = "saved"
                else:
                    reason, status, exit_code = {
                        "decline": ("user_declined", "declined", 3),
                        "cancel": ("cancelled", "cancelled", 7),
                    }[outcome]
                    assert code == exit_code and reply["reason"] == reason
                    assert not inbox.exists() or not list(inbox.iterdir())
                assert prompts == 1
                event = {"event": "ended", "delivery": delivery, "outcome": status}
                assert trials.editor(APP, event=event, delivery=delivery) == {"outcome": status, "next": "stop"}
                return {"case": outcome, "outcome": status, "prompts": prompts, "checked": dropped}
    finally:
        await receiver.endpoint.close()


async def run():
    check_lab()
    pins = json.loads(Path("/targets.json").read_bytes())
    first = pins["native"]["binary_sha256"]
    other = os.environ["OTHER_SHA256"]
    assert other != first
    check_binary("/peerdrop", first)
    check_binary("/other", other)
    APP.write_bytes(trials.APP.read_bytes())
    fixed = trials.digest(APP.read_bytes())
    with open(__file__, "rb") as code:
        driver = file_digest(code, "sha256").hexdigest()
    common = {
        "version": 1,
        "scope": "loopback",
        "app": "peerdrop-app/1",
        "host_sha256": fixed,
        "driver_sha256": driver,
        "cli_v": 1,
        "wire": "/peerdrop/2",
        "contract_blake3": kit.contract(),
    }
    for direction, a, b in [("release-to-local", "/peerdrop", "/other"), ("local-to-release", "/other", "/peerdrop")]:
        for outcome in ("accept", "decline", "cancel", "lose"):
            async with asyncio.timeout(20):
                case = await exchange(Path(direction + outcome), a, b, outcome)
                assert trials.digest(APP.read_bytes()) == fixed
                print(json.dumps(dict(case, direction=direction)), flush=True)
    print(json.dumps(dict(common, release_sha256=first, other_sha256=other)))


if __name__ == "__main__":
    asyncio.run(run())
