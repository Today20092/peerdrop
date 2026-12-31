"""upgrade.py - Drop only the final reply from a generated transfer, then check with a different CLI.

Two builds:
  sh interop/studies/isolated.sh upgrade "$CLI" "$OTHER" "$OTHER_SHA256"

Three-release window (oldest supported, previous, current):
  sh interop/studies/isolated.sh upgrade "$OLDEST" "$OLDEST_SHA256" "$PREVIOUS" "$PREVIOUS_SHA256" "$CURRENT" "$CURRENT_SHA256"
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

from lab import check_binary, check_lab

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
                    assert code == 0 and reply["state"] == "arrived"
                    if "items" in reply:
                        assert reply["items"]["counts"] == {"saved": 1}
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


async def run_window(fixed, driver):
    slots = (
        ("oldest", "/oldest", os.environ["OLDEST_SHA256"]),
        ("previous", "/previous", os.environ["PREVIOUS_SHA256"]),
        ("current", "/current", os.environ["CURRENT_SHA256"]),
    )
    assert len({sha for _, _, sha in slots}) == 3
    programs = {}
    described = {}
    paths = {}
    for slot, binary, expected in slots:
        check_binary(binary, expected)
        code, doc = await invoke(binary, Path(f"describe-{slot}"), "describe")
        assert code == 0 and doc["ok"] and doc["v"] == 1 and "/peerdrop/2" in doc["protocols"]
        programs[slot] = {"version": doc["version"], "sha256": expected, "commands": len(doc["commands"])}
        described[slot] = doc
        paths[slot] = binary

    observations = []

    def record(row):
        assert trials.digest(APP.read_bytes()) == fixed
        observations.append(row)
        print(json.dumps(row), flush=True)

    for slot, _, _ in slots:
        for outcome in ("accept", "decline", "cancel"):
            async with asyncio.timeout(30):
                case = await exchange(Path(f"{slot}-{outcome}"), paths[slot], paths[slot], outcome)
            record(
                {
                    "id": f"{slot}-{outcome}",
                    "case": outcome,
                    "direction": f"{slot}-to-{slot}",
                    "from_program": programs[slot]["version"],
                    "to_program": programs[slot]["version"],
                    "app_interface": "peerdrop-app/1",
                    "adapter_version": None,
                    "wire": "/peerdrop/2",
                    "status": "pass",
                    "outcome": case["outcome"],
                    "prompts": case["prompts"],
                    "checked": case["checked"],
                }
            )

    names = [slot for slot, _, _ in slots]
    for first in names:
        for second in names:
            if first == second:
                continue
            async with asyncio.timeout(30):
                case = await exchange(Path(f"{first}-to-{second}-lose"), paths[first], paths[second], "lose")
            record(
                {
                    "id": f"{first}-to-{second}-lose",
                    "case": "lose",
                    "direction": f"{first}-to-{second}",
                    "from_program": programs[first]["version"],
                    "to_program": programs[second]["version"],
                    "app_interface": "peerdrop-app/1",
                    "adapter_version": None,
                    "wire": "/peerdrop/2",
                    "status": "pass",
                    "outcome": case["outcome"],
                    "prompts": case["prompts"],
                    "checked": case["checked"],
                }
            )

    # Newer app against an older program: discover operations and refuse unsupported ones before any offer.
    for slot in ("oldest", "previous"):
        ready = trials.describe(described[slot])
        assert "external" not in ready["operations"]
        assert trials.ask(APP, ready, {"op": "external"}) == {"stop": "unsupported"}
        assert trials.ask(APP, ready, dict(REQUESTS["send"], mandatory="later")) == {"stop": "unsupported"}
        record(
            {
                "id": f"newer-app-on-{slot}",
                "case": "newer-app-unsupported-op",
                "direction": f"newer-app-to-{slot}",
                "from_program": programs[slot]["version"],
                "to_program": programs[slot]["version"],
                "app_interface": "peerdrop-app/1",
                "adapter_version": None,
                "wire": "/peerdrop/2",
                "status": "unsupported",
                "outcome": "refused_before_offer",
                "prompts": 0,
                "checked": False,
            }
        )

    # Incompatible app major or CLI JSON major: refused before any offer or transfer.
    current_ready = trials.describe(described["current"])
    assert trials.ask(APP, current_ready | {"app": "peerdrop-app/2"}, REQUESTS["send"]) == {"stop": "unsupported"}
    assert trials.ask(APP, current_ready | {"required": ["later"]}, REQUESTS["send"]) == {"stop": "unsupported"}
    record(
        {
            "id": "incompatible-app-major",
            "case": "incompatible-major",
            "direction": "incompatible-major-to-current",
            "from_program": programs["current"]["version"],
            "to_program": programs["current"]["version"],
            "app_interface": "peerdrop-app/2",
            "adapter_version": None,
            "wire": "/peerdrop/2",
            "status": "unsupported",
            "outcome": "refused_before_offer",
            "prompts": 0,
            "checked": False,
        }
    )

    try:
        trials.describe(described["current"] | {"v": 2})
    except AssertionError:
        pass
    else:
        raise AssertionError("CLI JSON v2 must not be wrapped as peerdrop-app/1")
    record(
        {
            "id": "incompatible-cli-v",
            "case": "incompatible-cli-v",
            "direction": "incompatible-cli-v-to-current",
            "from_program": programs["current"]["version"],
            "to_program": programs["current"]["version"],
            "app_interface": "peerdrop-app/1",
            "adapter_version": None,
            "wire": "/peerdrop/2",
            "status": "unsupported",
            "outcome": "refused_before_offer",
            "prompts": 0,
            "checked": False,
        }
    )

    summary = {
        "format": "peerdrop-local-window/1",
        "scope": "loopback",
        "app": "peerdrop-app/1",
        "interface_status": "draft",
        "host_sha256": fixed,
        "driver_sha256": driver,
        "cli_v": 1,
        "wire": "/peerdrop/2",
        "contract_blake3": kit.contract(),
        "programs": programs,
        "newer_commands_in_current": sorted(
            set(trials.describe(described["current"])["operations"])
            - set(trials.describe(described["oldest"])["operations"])
        ),
        "observations": observations,
    }
    print(json.dumps(summary))


async def run():
    check_lab()
    APP.write_bytes(trials.APP.read_bytes())
    fixed = trials.digest(APP.read_bytes())
    with open(__file__, "rb") as code:
        driver = file_digest(code, "sha256").hexdigest()
    if "OLDEST_SHA256" in os.environ:
        await run_window(fixed, driver)
        return
    pins = json.loads(Path("/targets.json").read_bytes())
    first = pins["native"]["binary_sha256"]
    other = os.environ["OTHER_SHA256"]
    assert other != first
    check_binary("/peerdrop", first)
    check_binary("/other", other)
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
