"""Two peers meet at a volunteer of the command, `peerdrop relay run --rendezvous` (§11.12), on loopback."""

import asyncio
import json
import os
import ssl
import subprocess
import time
import urllib.request
from datetime import UTC, datetime, timedelta

import pytest
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

from peerdrop_py import rendezvous
from peerdrop_py.rules import Lost
from peerdrop_py.v2 import relays
from peerdrop_py.v2 import rendezvous as rules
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
    made = made.add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
    pem = serialization.Encoding.PEM
    (folder / "cert.pem").write_bytes(made.sign(key, hashes.SHA256()).public_bytes(pem))
    plain = serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    (folder / "key.pem").write_bytes(key.private_bytes(pem, *plain))
    return ssl.create_default_context(cafile=folder / "cert.pem")


def test_a_real_relay_brings_two_peers_together(tmp_path, built_cli):
    """The volunteer of the command, over TLS: its entry, its answers and its counts."""
    if b"PEERDROP_TEST_RENDEZVOUS_AT_ONCE" not in built_cli.read_bytes():
        pytest.skip("a debug build of this version is needed")
    home = tmp_path / "relay"
    home.mkdir()
    trust = certificate(home, "localhost")
    env = os.environ | {"PEERDROP_HOME": str(home), "PEERDROP_TEST_RENDEZVOUS_AT_ONCE": "1"}
    env.pop("PEERDROP_TEST_LOOPBACK", None)  # a relay refuses to run with it; this one gets --bind
    args = "relay run --name localhost --cert cert.pem --cert-key key.pem --bind 127.0.0.1 --port 0 --announce"
    command = [built_cli, *args.split(), "--rendezvous"]
    relay = subprocess.Popen(command, cwd=home, env=env, stdout=subprocess.PIPE, text=True)
    try:
        assert relay.stdout
        ready = json.loads(relay.stdout.readline())
        assert ready["rendezvous"] is True
        with urllib.request.urlopen(f"{ready['url']}.well-known/peerdrop/relay", context=trust) as answer:
            entry = json.load(answer)
        assert relays.read(entry, int(time.time())).roles == ["relay", "rendezvous"]

        class Real(rendezvous.World):
            async def resolve(self, name, port):
                return ["5.6.7.8"]

            async def connect(self, address, port, name):
                assert address == "5.6.7.8"
                return await rendezvous.World.connect(self, "127.0.0.1", port, name)

            def public(self, address):
                return address.startswith("127.") or address == "::1" or rules.public(address)

        world = Real()
        world.trust = trust

        def hints():
            status = subprocess.run([built_cli, "relay", "status"], env=env, capture_output=True, text=True, check=True)
            return json.loads(status.stdout)["hints"]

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
    finally:
        relay.kill()
        relay.wait()
