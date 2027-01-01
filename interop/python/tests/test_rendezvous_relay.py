"""Two peers meet at a volunteer of the command, `peerdrop relay run --rendezvous` (§11.12), on loopback."""

import asyncio
import json
import os
import socket
import ssl
import subprocess
import time
import urllib.request
from collections.abc import Callable
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from urllib.parse import urlsplit

import pytest
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

from peerdrop_py import rendezvous
from peerdrop_py.rules import Lost
from peerdrop_py.v2 import relays
from peerdrop_py.v2 import rendezvous as rules
from peerdrop_py.v2.code import parse
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_rendezvous import two_peers


def certificate(folder, name) -> ssl.SSLContext:
    """Writes one for `name`, and gives what trusts it."""
    key = ec.generate_private_key(ec.SECP256R1())
    now, subject = datetime.now(UTC), x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, name)])
    made = x509.CertificateBuilder(subject, subject, key.public_key(), x509.random_serial_number())
    made = made.not_valid_before(now - timedelta(days=1)).not_valid_after(now + timedelta(days=1))
    made = made.add_extension(x509.SubjectAlternativeName([x509.DNSName(name)]), critical=False)
    made = made.add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
    pem = serialization.Encoding.PEM
    (folder / "cert.pem").write_bytes(made.sign(key, hashes.SHA256()).public_bytes(pem))
    plain = serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    (folder / "key.pem").write_bytes(key.private_bytes(pem, *plain))
    return ssl.create_default_context(cafile=folder / "cert.pem")


class Real(rendezvous.World):
    """Every volunteer is the relay of this test, and a hint may name loopback."""

    lose: Callable[[], socket.socket]

    async def resolve(self, name, port):
        return ["5.6.7.8"]

    async def connect(self, address, port, name):
        assert address == "5.6.7.8"
        return await rendezvous.World.connect(self, "127.0.0.1", port, name)

    def public(self, address):
        return address.startswith("127.") or address == "::1" or rules.public(address)


@contextmanager
def volunteer(home, program):
    """The volunteer of the command, over TLS. Gives its entry, what reaches it, and its count of hints."""
    if b"PEERDROP_TEST_RENDEZVOUS_AT_ONCE" not in program.read_bytes():
        pytest.skip("a debug build of this version is needed")
    home.mkdir()
    trust = certificate(home, "localhost")
    env = os.environ | {"PEERDROP_HOME": str(home), "PEERDROP_TEST_RENDEZVOUS_AT_ONCE": "1"}
    env.pop("PEERDROP_TEST_LOOPBACK", None)  # a relay refuses to run with it; this one gets --bind
    args = "relay run --name localhost --cert cert.pem --cert-key key.pem --bind 127.0.0.1 --port 0 --announce"
    command = [program, *args.split(), "--rendezvous"]
    relay = subprocess.Popen(command, cwd=home, env=env, stdout=subprocess.PIPE, text=True)
    try:
        assert relay.stdout
        ready = json.loads(relay.stdout.readline())
        assert ready["rendezvous"] is True
        with urllib.request.urlopen(f"{ready['url']}.well-known/peerdrop/relay", context=trust) as answer:
            entry = json.load(answer)
        assert relays.read(entry, int(time.time())).roles == ["relay", "rendezvous"]
        world = Real()
        world.trust = trust

        def hints():
            status = subprocess.run([program, "relay", "status"], env=env, capture_output=True, text=True, check=True)
            return json.loads(status.stdout)["hints"]

        def lose():
            """It dies, and something that never answers has its port."""
            relay.kill()
            relay.wait()
            return socket.create_server(("127.0.0.1", urlsplit(ready["url"]).port))

        world.lose = lose
        yield entry, world, hints
    finally:
        relay.kill()
        relay.wait()


def test_a_real_relay_brings_two_peers_together(tmp_path, built_cli):
    """The volunteer of the command: its entry, its answers and its counts."""
    home = tmp_path / "relay"
    with volunteer(home, built_cli) as (entry, world, hints):

        async def go():
            async with two_peers(tmp_path) as (a, b):
                async with rendezvous.showing(a, [entry], 300, world) as code:
                    link = await rendezvous.find(b, code, [entry], world)
                    out = await push(b, link, text="hi", code=code)
                    assert out["items"][0]["status"] == "saved"
                    for _ in range(100):
                        if held := await asyncio.to_thread(hints):
                            break
                        await asyncio.sleep(0.1)
                    assert held == 1
                    written = b"".join(p.read_bytes() for p in home.rglob("*") if p.is_file() and p.suffix != ".lock")
                    assert code.locator.encode() not in written and a.id.encode() not in written
                with pytest.raises(Lost):
                    await rendezvous.find(b, code, [entry], world)

        run(go())


@pytest.fixture
def meet(tmp_path, built_cli):
    """Starts the example of the Rust library, on loopback, with the volunteer in `entries.json`."""
    program = built_cli.parent / "examples" / f"meet{built_cli.suffix}"
    if not program.is_file() or b"PEERDROP_TEST_VOLUNTEERS" not in program.read_bytes():
        pytest.skip("build the example `meet` with unstable-rendezvous")
    env = os.environ | {"PEERDROP_TEST_LOOPBACK": "1", "PEERDROP_TEST_VOLUNTEERS": str(tmp_path / "relay/cert.pem")}
    started = []

    def start(entry, *args):
        (tmp_path / "entries.json").write_text(json.dumps([entry]), "utf-8")
        command = [program, tmp_path / "entries.json", *args]
        started.append(subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
        return started[-1]

    yield start
    for program in started:
        program.kill()
        program.wait()


def says(program, line=None):
    """The next answer of the example, after `line`."""
    if line:
        program.stdin.write(f"{line}\n")
        program.stdin.flush()
    return json.loads(program.stdout.readline())


ASKED = "this code was already asked for; make a new one"


def test_rust_finds_python_and_sends(tmp_path, built_cli, meet):
    """Also the caller that asks again: in the same process it is known, and after a restart it is not."""
    (tmp_path / "f.bin").write_bytes(b"from rust" * 9999)
    with volunteer(tmp_path / "relay", built_cli) as (entry, world, _):

        async def go():
            async with two_peers(tmp_path) as (a, _):
                async with rendezvous.showing(a, [entry], 300, world) as code:
                    sent = await asyncio.to_thread(says, meet(entry, "send", tmp_path / "f.bin"), code.text)
                    assert sent == {"arrived": True}
                    assert (tmp_path / "in/f.bin").read_bytes() == (tmp_path / "f.bin").read_bytes()
                async with rendezvous.showing(a, [entry], 300, world) as code:
                    twice = await asyncio.to_thread(says, meet(entry, "look"), code.text)
                    assert twice == [{"peer": a.id}] * 2
                    restarted = await asyncio.to_thread(says, meet(entry, "look"), code.text)
                    assert restarted == [{"error": ASKED}] * 2
                # The hint leads here, but the words are not those of this device. One guess, and no more.
                async with rendezvous.showing(a, [entry], 300, world) as code:
                    wrong = f"{code.locator}-able-able-able"
                    asked = meet(entry, "send", tmp_path / "f.bin")
                    assert "error" in await asyncio.to_thread(says, asked, wrong)
                    kept = a.codes._read(f"slot-{code.slot}")
                    assert kept["guesses"] == 1

        run(go())


def test_python_finds_rust_after_a_stranger_took_the_first_code(tmp_path, built_cli, meet):
    (tmp_path / "f.bin").write_bytes(b"from python" * 9999)
    with volunteer(tmp_path / "relay", built_cli) as (entry, world, _):
        rust = meet(entry, "show", tmp_path / "rust")

        async def go():
            async with two_peers(tmp_path) as (stranger, caller):
                first = parse(says(rust, "new")["code"], ring=True)
                # It guessed the numbers, and has no words.
                old = await rendezvous.find(stranger, first, [entry], world)
                with pytest.raises(Lost, match=ASKED):
                    await rendezvous.find(caller, first, [entry], world)
                refused = await asyncio.to_thread(says, meet(entry, "send", tmp_path / "f.bin"), first.text)
                assert refused == {"error": ASKED}
                assert says(rust, "end") == {"end": None}  # no guess was spent
                # The same two devices meet by a new code.
                code = parse(says(rust, "new")["code"], ring=True)
                # Even with the old address and words, the first invitation is over.
                rejected = await push(stranger, old, [tmp_path / "f.bin"], code=first)
                assert not rejected.get("number")
                assert not (tmp_path / "rust/in/f.bin").exists()
                link = await rendezvous.find(caller, code, [entry], world)
                out = await push(caller, link, [tmp_path / "f.bin"], code=code)
                assert out["items"][0]["status"] == "saved"
                assert await asyncio.to_thread(says, rust) == {"received": True}
                assert (tmp_path / "rust/in/f.bin").read_bytes() == (tmp_path / "f.bin").read_bytes()
                assert says(rust, "end") == {"end": "this code was used"}
                assert says(rust, "stop") == {"closed": True}
                with pytest.raises(Lost, match="no volunteer knows"):
                    await rendezvous.find(caller, code, [entry], world)

        run(go())


NOBODY = "no volunteer knows this code"
SEARCH = 10 + 1  # §11.12 lookup deadline plus local overhead. No hint means no relay names to check.
CLOSE = 4 + 1  # seconds for one request to each, and for this computer


def test_rust_finds_nothing_in_time_after_the_only_volunteer_died(tmp_path, built_cli, meet):
    (tmp_path / "f.bin").write_bytes(b"from rust")
    with volunteer(tmp_path / "relay", built_cli) as (entry, world, _):

        async def go():
            async with two_peers(tmp_path) as (a, _):
                async with rendezvous.showing(a, [entry], 300, world) as code:
                    with await asyncio.to_thread(world.lose):
                        since = time.monotonic()
                        sent = await asyncio.to_thread(says, meet(entry, "send", tmp_path / "f.bin"), code.text)
                        assert sent["error"].startswith(NOBODY)
                        assert time.monotonic() - since < SEARCH
                        assert a.codes._read(f"slot-{code.slot}")["guesses"] == 0
                        since = time.monotonic()
                assert time.monotonic() - since < CLOSE
                assert not (tmp_path / "in/f.bin").exists()

        run(go())


def test_python_finds_nothing_in_time_after_the_only_volunteer_died(tmp_path, built_cli, meet):
    with volunteer(tmp_path / "relay", built_cli) as (entry, world, _):
        rust = meet(entry, "show", tmp_path / "rust")

        async def go():
            async with two_peers(tmp_path) as (_, caller):
                code = parse(says(rust, "new")["code"], ring=True)
                with await asyncio.to_thread(world.lose):
                    since = time.monotonic()
                    with pytest.raises(Lost, match=NOBODY):
                        await rendezvous.find(caller, code, [entry], world)
                    assert time.monotonic() - since < SEARCH
                    assert says(rust, "end") == {"end": None}
                    record = tmp_path / f"rust/state/code-{code.slot}.json"
                    guesses = json.loads(record.read_bytes())["guesses"]
                    assert guesses == 0
                    since = time.monotonic()
                    assert await asyncio.to_thread(says, rust, "stop") == {"closed": True}
                    assert time.monotonic() - since < CLOSE
                assert not list((tmp_path / "rust/in").rglob("*"))

        run(go())
