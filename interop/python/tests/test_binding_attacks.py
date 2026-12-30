"""What a peer must not be able to do to the experimental bindings (extensions/lan-bindings.md)."""

import asyncio
import importlib.util
import json
import secrets
from pathlib import Path
from types import SimpleNamespace

import pytest
from cryptography import x509
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from OpenSSL import SSL
from peerdrop_py import nearby, rules
from peerdrop_py.bindings import Gone, identity, lan_tcp, mux
from peerdrop_py.v2 import frames, hello

FOLDER = Path(__file__).resolve().parents[3] / "docs/protocol/fixtures"
VECTORS = json.loads((FOLDER / "bindings-draft.json").read_text("utf-8"))


def by_name(cases):
    return pytest.mark.parametrize("case", cases, ids=lambda c: c["name"])


def run(work, seconds=20):
    asyncio.run(asyncio.wait_for(work, seconds))


class Memory:
    """A channel that the test holds the other end of."""

    def __init__(self, reads=True):
        self.arrives, self.said, self.over = asyncio.Queue(), bytearray(), asyncio.Event()
        self.reads = reads  # whether the other peer takes what this one writes

    async def read(self):
        return await self.arrives.get()

    async def write(self, data):
        if not self.reads:
            await self.over.wait()
            raise ConnectionResetError
        self.said += data

    async def close(self):
        self.over.set()

    abort = lambda self: self.over.set()  # noqa: E731


def acceptor(channel):
    return mux.Mux(channel, False, None, "127.0.0.1:1", frames.ALPN)


def test_the_vectors_are_what_the_generator_makes():
    spec = importlib.util.spec_from_file_location("generate_bindings", FOLDER / "generate_bindings.py")
    assert spec and spec.loader
    made = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(made)
    assert (FOLDER / "bindings-draft.json").read_text("utf-8") == made.text(), "run generate_bindings.py"


@by_name(VECTORS["certificates"])
def test_certificate(case):
    shown = x509.load_der_x509_certificate(bytes.fromhex(case["certificate_hex"]))
    assert str(identity.peer_id(shown)) == case["peer_id"]


@pytest.mark.parametrize("kind", ["valid", "malformed"])
def test_a_pairing_says_where_a_device_listens(kind):
    for case in VECTORS["pairing"][kind]:
        said = frames.parse(json.dumps(case["message"]).encode())
        if kind == "valid":
            assert hello.pair(said) == case["message"]
        else:
            with pytest.raises(rules.Malformed, match="bad list|no address and port"):
                hello.pair(said)


def test_mdns_says_the_port_for_tcp():
    for case in VECTORS["user_data"]:
        assert nearby.tcp_port(case["text"].split(" ")) == case["port"], case


def sent(case, size=None):
    whole = b"".join((bytes.fromhex(p["hex"]) + bytes(p["zeros"])) * p["times"] for p in case["send"])
    size = size or len(whole)
    return [whole[at : at + size] for at in range(0, len(whole), size)]


@by_name(VECTORS["accepted"])
@pytest.mark.parametrize("size", [None, 5, 100_000])
def test_accepted(case, size):
    async def check():
        made = acceptor(channel := Memory())
        for part in sent(case, size):
            channel.arrives.put_nowait(part)
        while not channel.arrives.empty():
            await asyncio.sleep(0)
        await asyncio.sleep(0.01)
        assert made.close_reason() is None
        held = {}
        for id, stream in made._streams.items():
            end = stream.reset_with if stream.reset_with is not None else "fin" if stream.received else None
            held[str(id)] = {"data": stream.got.decode(), "end": end}
        want = {
            k: {"data": v.get("data", "\0" * v.get("zeros", 0)), "end": v["end"]} for k, v in case["streams"].items()
        }
        assert held == want
        assert channel.said.hex() == case["answer_hex"]
        made.close(0)

    run(check())


@by_name(VECTORS["refused"])
@pytest.mark.parametrize("size", [None, 100_000])
def test_refused(case, size):
    async def check():
        made = acceptor(channel := Memory())
        for part in sent(case, size):
            channel.arrives.put_nowait(part)
        reason = await made.closed()
        assert reason.startswith("closed by this peer: 1 "), reason
        await made.finished()
        assert channel.said.endswith(mux.number(mux.CLOSE, 0, 1))

    run(check())


def test_a_peer_that_never_reads_cannot_pile_up_answers():
    async def check():
        made = acceptor(channel := Memory(reads=False))

        async def takes_all():
            while True:
                await made.accept_bi()

        taking = asyncio.create_task(takes_all())
        for n in range(2 * mux.WORDS):
            channel.arrives.put_nowait(mux.frame(mux.FIN, 4 * n) + mux.number(mux.STOP, 4 * n, 0))
            await asyncio.sleep(0)
        assert "does not read" in await made.closed()
        with pytest.raises(Gone):
            await taking
        assert len(made._words) <= mux.WORDS + 40

    run(check())


def test_streams_that_nobody_took_keep_their_places():
    """Else a peer could open and cut off streams without end while a person decides."""

    async def check():
        made = acceptor(channel := Memory())
        for n in range(mux.OPEN):
            channel.arrives.put_nowait(mux.number(mux.RESET, 4 * n + 2, 0))
        await asyncio.sleep(0.01)
        assert not channel.said
        for _ in range(mux.OPEN // 2):
            await made.accept_uni()
        await asyncio.sleep(0.01)
        assert channel.said == mux.number(mux.STREAMS, 2, mux.OPEN + mux.OPEN // 2)
        made.close(0)

    run(check())


def test_a_goodbye_never_waits_for_a_peer_that_never_reads(monkeypatch):
    monkeypatch.setattr(mux, "LAST", 0.1)

    async def check():
        made = acceptor(Memory(reads=False))
        made.say(mux.frame(mux.PING, 0))
        await asyncio.sleep(0.01)
        made.close(0)
        await made.finished()

    run(check(), 5)


def test_silence_ends_the_connection_and_everybody_who_waits(monkeypatch):
    monkeypatch.setattr(mux, "SILENT", 0.5)

    async def check():
        made = acceptor(Memory())
        stream = await made.open_bi()
        waits = [stream.read(1), stream.stopped(), stream.received_reset(), made.accept_bi(), made.accept_uni()]
        for error in await asyncio.gather(*waits, return_exceptions=True):
            assert isinstance(error, Gone), error
        with pytest.raises(Gone):
            await made.open_uni()

    run(check(), 10)


async def pair():
    """Two peers, connected over TCP."""
    a, b = [await lan_tcp.Endpoint.bind(secrets.token_bytes(32)) for _ in range(2)]

    async def accept():
        return await (await (await b.accept_next()).accept()).connect()

    ours, theirs = await asyncio.gather(a.connect(at(b), frames.ALPN), accept())
    return a, b, ours, theirs


def at(endpoint, id=None):
    return SimpleNamespace(id=lambda: id or endpoint.id(), direct_addresses=endpoint.bound_sockets)


def test_one_file_that_nobody_reads_leaves_the_others_alone():
    async def check():
        a, b, ours, theirs = await pair()
        stalled, moving = await ours.open_uni(), await ours.open_uni()
        data = secrets.token_bytes(5 * mux.WINDOW)
        blocked = asyncio.create_task(stalled.write_all(data))

        async def send():
            await moving.write_all(data)
            await moving.finish()

        sending = asyncio.create_task(send())
        await theirs.accept_uni()
        reader, got = await theirs.accept_uni(), b""
        while part := await reader.read(1 << 20):
            got += part
        await sending
        assert got == data
        assert not blocked.done()
        await stalled.reset(5)
        with pytest.raises(Gone):
            await blocked
        await asyncio.gather(a.close(), b.close())

    run(check())


def test_a_stop_gives_back_the_room_of_a_file_that_already_arrived():
    async def check():
        a, b, ours, theirs = await pair()
        for _ in range(3 * mux.WHOLE // mux.WINDOW):  # more than all streams together may hold
            stream = await ours.open_uni()
            await stream.write_all(bytes(mux.WINDOW))
            await stream.finish()
            arrived = await theirs.accept_uni()
            while not arrived.received:
                await arrived.change()
            await arrived.stop(0)
        assert not theirs._streams
        await asyncio.gather(a.close(), b.close())

    run(check())


def test_nothing_is_dialled_outside_the_local_network(monkeypatch):
    async def check():
        a = await lan_tcp.Endpoint.bind(secrets.token_bytes(32))

        async def forbidden(*_):
            pytest.fail("it dialled")

        monkeypatch.setattr(asyncio, "open_connection", forbidden)
        addr = SimpleNamespace(id=a.id, direct_addresses=lambda: ["8.8.8.8:443", "[2606:4700::1]:443", "100.64.0.1:9"])
        with pytest.raises(Gone, match="no address"):
            await a.connect(addr, frames.ALPN)
        await a.close()

    run(check())


def test_only_networks_of_this_device_are_local(monkeypatch):
    def card(ip, prefix):
        return SimpleNamespace(ips=[SimpleNamespace(ip=ip, network_prefix=prefix)])

    cards = [card("192.168.8.2", 24), card(("fd00:1::2", 0, 4), 64), card("192.0.2.1", 24)]
    monkeypatch.setattr(lan_tcp.ifaddr, "get_adapters", lambda: cards)
    for address in ("127.0.0.1:1", "192.168.8.9:1", "[::ffff:192.168.8.9]:1", "[fd00:1::9]:1"):
        assert lan_tcp.is_local(address), address
    for address in ("192.168.9.9:1", "10.0.0.1:1", "[fd00:2::9]:1", "192.0.2.7:1", "8.8.8.8:1"):
        assert not lan_tcp.is_local(address), address


def test_another_peer_at_the_address_is_refused():
    async def check():
        a, b = [await lan_tcp.Endpoint.bind(secrets.token_bytes(32)) for _ in range(2)]

        async def accept():
            with pytest.raises(Gone):  # it does not learn who dialled
                await (await (await b.accept_next()).accept()).connect()

        accepting = asyncio.create_task(accept())
        with pytest.raises(Gone, match="another peer"):
            await a.connect(at(b, a.id()), frames.ALPN)
        await accepting
        await asyncio.gather(a.close(), b.close())

    run(check())


@pytest.mark.parametrize("callback", [True, False], ids=["both checks", "after the handshake alone"])
def test_the_certificate_of_the_wanted_peer_behind_ones_own_proves_nothing(callback, monkeypatch):
    if not callback:
        monkeypatch.setattr(SSL.Connection, "set_verify", lambda *_: None)

    async def check():
        a, b = [await lan_tcp.Endpoint.bind(secrets.token_bytes(32)) for _ in range(2)]
        wanted = Ed25519PrivateKey.generate()
        b._context[True].add_extra_chain_cert(identity.certificate(wanted))

        async def accept():
            made = await (await (await b.accept_next()).accept()).connect()
            await made.closed()

        accepting = asyncio.create_task(accept())
        with pytest.raises(Gone, match="another peer"):
            await a.connect(at(b, identity.PeerId(identity.raw(wanted.public_key()))), frames.ALPN)
        ended = await asyncio.gather(accepting, return_exceptions=True)
        # Only the callback comes before the certificate of the dialler.
        assert isinstance(ended[0], Gone) == callback
        await asyncio.gather(a.close(), b.close())

    run(check())


def client(change):
    made = SSL.Context(SSL.TLS_CLIENT_METHOD)
    made.set_verify(SSL.VERIFY_NONE)
    made.set_alpn_protos([frames.ALPN])
    change(made)
    return made


def shows(key, certificate):
    def change(made):
        made.use_privatekey(key)
        made.use_certificate(certificate)

    return change


def rsa(made):
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.hazmat.primitives.hashes import SHA256

    key = rsa.generate_private_key(65537, 2048)
    like = identity.certificate(Ed25519PrivateKey.generate())
    built = x509.CertificateBuilder(like.issuer, like.subject, key.public_key(), 1)
    built = built.not_valid_before(like.not_valid_before_utc).not_valid_after(like.not_valid_after_utc)
    shows(key, built.sign(key, SHA256()))(made)


def ours(made):
    key = Ed25519PrivateKey.generate()
    shows(key, identity.certificate(key))(made)


def other_protocol(made):
    ours(made)
    made.set_alpn_protos([b"/peerdrop/1"])


def old_tls(made):
    ours(made)
    made.set_max_proto_version(SSL.TLS1_2_VERSION)


@pytest.mark.parametrize(
    "change", [lambda _: None, rsa, other_protocol, old_tls], ids=["nobody", "rsa", "alpn", "tls12"]
)
def test_a_stranger_gets_no_connection(change):
    async def check():
        b = await lan_tcp.Endpoint.bind(secrets.token_bytes(32))
        host, port = b.bound_sockets()[0].split(":")

        async def dial(made):
            channel = lan_tcp.Channel(made, False, *await asyncio.open_connection(host, int(port)))
            try:
                return await channel.shake()
            except Gone as e:
                return e

        async def accept():
            return await (await (await b.accept_next()).accept()).connect()

        refused, _ = await asyncio.gather(accept(), dial(client(change)), return_exceptions=True)
        assert isinstance(refused, Gone), refused
        # The same client with an Ed25519 key and the right protocol gets in, so the check checks something.
        made, _ = await asyncio.gather(accept(), dial(client(ours)))
        assert isinstance(made, mux.Mux)
        await b.close()

    run(check())
