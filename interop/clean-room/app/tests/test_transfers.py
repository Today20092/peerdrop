"""Two of these peers over loopback, for what the kit leaves to a person or does not reach."""

import asyncio
import contextlib
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from peerdrop_lite import names, receive
from peerdrop_lite.disk import WINDOWS, Folder
from peerdrop_lite.link import Link
from peerdrop_lite.peer import Peer
from peerdrop_lite.receive import Receiver, Room
from peerdrop_lite.send import Sending, sources


async def yes(_):
    return True


@contextlib.asynccontextmanager
async def pair(tmp_path, ask=yes, **more):
    """A receiver that listens, and `send(paths, ...)` of another peer."""
    there, here = await Peer.open(tmp_path / "home-r", listens=True), await Peer.open(tmp_path / "home-s")
    events = []
    receiver = Receiver(there, tmp_path / "inbox", ask, tell=events.append, **more)
    serving = asyncio.create_task(receiver.serve())
    link = Link(there.id, addrs=tuple(a for a in there.addresses()))

    def sending(*paths, **how):
        return Sending(here, link, [str(p) for p in paths], **how)

    sending.receiver, sending.events, sending.inbox = receiver, events, tmp_path / "inbox"
    try:
        yield sending
    finally:
        serving.cancel()
        await here.close()
        await there.close()


def found(inbox) -> dict:
    files = [p for p in Path(inbox).rglob("*") if p.is_file() and names.PARTIALS not in p.parts]
    return {p.relative_to(inbox).as_posix(): p.read_bytes() for p in files}


def link_to(target, at):
    """A link to a folder that needs no rights: a junction on Windows."""
    if WINDOWS:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(at), str(target)], check=True, capture_output=True)
    else:
        os.symlink(target, at)


def test_a_folder_with_all_kinds_of_files(tmp_path):
    source = tmp_path / "photos"
    (source / "deep" / "er").mkdir(parents=True)
    (source / "none").mkdir()
    (source / "empty").write_bytes(b"")
    (source / "deep" / "er" / "ä 日本.txt").write_bytes(b"hello")
    (source / "big").write_bytes(os.urandom(9_000_001))
    os.utime(source / "big", ns=(10**18, 10**18))
    os.utime(source / "none", ns=(10**18, 10**18))

    async def go():
        async with pair(tmp_path) as sending:
            return await sending(source, pipe=("pipe", open(source / "big", "rb", buffering=0))).run()

    out = asyncio.run(go())
    assert set(out["items"].values()) == {"saved"} and not out["why"]
    inbox = tmp_path / "inbox"
    want = {f"photos/{k}": v for k, v in found(source).items()}
    assert found(inbox) == want | {"pipe": want["photos/big"]}
    assert (inbox / "photos/none").is_dir()
    for path in ("photos/big", "photos/none"):
        assert (inbox / path).stat().st_mtime_ns == 10**18
    if WINDOWS:
        with open(f"{inbox / 'photos' / 'big'}:Zone.Identifier", "rb") as mark:
            assert b"ZoneId=3" in mark.read()


def test_nothing_is_written_over(tmp_path):
    inbox, source = tmp_path / "inbox", tmp_path / "s"
    (inbox / "a").mkdir(parents=True)
    (inbox / "x.txt").write_text("mine")
    (inbox / "sub").write_text("a file where a folder should be")
    (source / "sub").mkdir(parents=True)
    (source / "x.txt").write_text("new")
    (source / "sub" / "y").write_text("y")

    async def go():
        async with pair(tmp_path) as sending:
            return [await sending(source / "x.txt", source / "sub").run() for _ in range(2)]

    for out in asyncio.run(go()):
        assert out["items"] == {"x.txt": "saved", "sub/y": "saved"}  # no word about a new name
    got = {k: v.decode() for k, v in found(inbox).items()}
    assert got == {
        "x.txt": "mine", "x (2).txt": "new", "x (3).txt": "new",
        "sub": "a file where a folder should be", "sub (2)/y": "y", "sub (3)/y": "y",
    }  # fmt: skip


def test_a_link_in_the_inbox_leads_nowhere(tmp_path):
    inbox, outside, source = tmp_path / "inbox", tmp_path / "outside", tmp_path / "photos"
    for folder in (inbox, outside, source):
        folder.mkdir()
    link_to(outside, inbox / "photos")
    (source / "a").write_text("a")

    async def go():
        async with pair(tmp_path) as sending:
            return await sending(source).run()

    assert asyncio.run(go())["items"] == {"photos/a": "saved"}
    assert not list(outside.iterdir()) and (inbox / "photos (2)" / "a").read_text() == "a"


def test_a_folder_swapped_for_a_link_during_a_transfer(tmp_path):
    """§9.2: the swap happens after the folder was used once, right before the second file is named."""
    inbox, outside, source = tmp_path / "inbox", tmp_path / "outside", tmp_path / "photos"
    for folder in (outside, source):
        folder.mkdir()
    (source / "a").write_text("a")
    (source / "b").write_text("b")
    real, count = receive.Transfer._name, 0

    def name(self, *args):
        nonlocal count
        count += 1
        if count == 2:
            shutil.move(inbox / "photos", tmp_path / "moved")
            link_to(outside, inbox / "photos")
        return real(self, *args)

    async def go():
        async with pair(tmp_path) as sending:
            receive.Transfer._name = name
            try:
                return await sending(source).run()
            finally:
                receive.Transfer._name = real

    assert set(asyncio.run(go())["items"].values()) == {"saved"}
    assert not list(outside.iterdir())
    assert len(list((tmp_path / "moved").iterdir())) == 1 and len(list((inbox / "photos (2)").iterdir())) == 1


def test_a_folder_that_is_held_open_stays_the_same_folder(tmp_path):
    """The swap comes between the last check and the final name."""
    (tmp_path / "in" / "sub").mkdir(parents=True)
    (tmp_path / "outside").mkdir()
    with Folder.root(tmp_path / "in") as root, root.sub("sub") as sub, root.create("part") as file:
        file.write(b"x")
        try:
            os.rename(tmp_path / "in" / "sub", tmp_path / "moved")
            link_to(tmp_path / "outside", tmp_path / "in" / "sub")
        except PermissionError:
            pass  # an open folder cannot even be moved here, which is as good
        root.move_to(file, "part", sub, "final")
    assert not list((tmp_path / "outside").iterdir())
    assert [p.name for p in tmp_path.rglob("final")] == ["final"]


def test_a_sender_follows_no_link(tmp_path):
    source, outside = tmp_path / "s", tmp_path / "outside"
    source.mkdir()
    outside.mkdir()
    (outside / "secret").write_text("secret")
    (source / "a").write_text("a")
    link_to(outside, source / "link")
    found_, left_out = sources([str(source)])
    assert [s.path for s in found_] == ["s/a"] and left_out == [("'s/link'", "it is a link")]


def test_room_is_shared_by_the_transfers_on_a_drive(tmp_path, monkeypatch):
    """Two transfers that fit only alone: the second is declined (§9.2)."""
    usage = shutil.disk_usage(tmp_path)
    monkeypatch.setattr(receive.shutil, "disk_usage", lambda _: usage._replace(free=1500))
    one, other = Room(tmp_path), Room(tmp_path)
    assert one.take(1000) and not other.take(1000) and other.take(500)
    one.free()
    assert other.take(1000)
    other.free()
    (tmp_path / "big").write_bytes(bytes(2000))

    async def go():
        async with pair(tmp_path) as sending:
            return await sending(tmp_path / "big").run()

    out = asyncio.run(go())
    assert (out["declined"], out["items"]) == ("storage_full", {"big": "not_delivered"})


def test_a_pipe_over_the_cap_ends_at_the_cap(tmp_path):
    for size, end in ((1000, "saved"), (1001, "failed:too_large")):
        (tmp_path / "p").write_bytes(bytes(size))

        async def go():
            async with pair(tmp_path, max_bytes=1000) as sending:
                out = await sending(pipe=("pipe", open(tmp_path / "p", "rb", buffering=0))).run()
                assert not sending.receiver.unfinished()
                return out

        assert asyncio.run(go())["items"] == {"pipe": end}


def test_a_cut_transfer_goes_on(tmp_path):
    """The connection breaks in the middle. The next attempt sends only the rest."""
    data = os.urandom(20_000_000)
    (tmp_path / "big").write_bytes(data)

    async def go():
        async with pair(tmp_path) as sending:
            first = sending(tmp_path / "big", delivery="d1")
            work = asyncio.create_task(first.run())
            while sum(sending.receiver.unfinished()) < 3_000_000:
                await asyncio.sleep(0.005)
            first.conn.close(0, b"")
            cut = await work
            while sending.receiver.sessions:
                await asyncio.sleep(0.02)
            kept = sum(sending.receiver.unfinished())
            sent, real = [], Sending._accepted
            Sending._accepted = lambda self, entries: (sent.extend(entries), real(self, entries))[1]
            try:
                return cut, kept, sent, await sending(tmp_path / "big", delivery="d1").run()
            finally:
                Sending._accepted = real

    cut, kept, sent, out = asyncio.run(go())
    assert cut["items"] == {"big": "not_delivered"} and 3_000_000 <= kept < 20_000_000
    assert sent[0]["offset"] == kept and out["items"] == {"big": "saved"}
    assert found(tmp_path / "inbox") == {"big": data}


def test_the_person_stops_the_sender(tmp_path):
    (tmp_path / "big").write_bytes(bytes(200_000_000))

    async def go():
        async with pair(tmp_path) as sending:
            first = sending(tmp_path / "big")
            work = asyncio.create_task(first.run())
            while not sum(sending.receiver.unfinished()):
                await asyncio.sleep(0.005)
            first.cancel()
            out = await work
            return out, sending.receiver.unfinished()

    out, unfinished = asyncio.run(go())
    assert out["cancelled"] and out["items"] == {"big": "cancelled"} and not unfinished


def test_many_small_files(tmp_path):
    source = tmp_path / "many"
    source.mkdir()
    for number in range(300):
        (source / f"{number}.txt").write_text(str(number))

    async def go():
        async with pair(tmp_path) as sending:
            return await sending(source).run()

    assert set(asyncio.run(go())["items"].values()) == {"saved"}
    assert len(found(tmp_path / "inbox")) == 300


@pytest.mark.skipif(not WINDOWS, reason="names that only Windows cannot hold")
def test_names_that_windows_cannot_hold(tmp_path):
    with Folder.root(tmp_path / "in", create=True) as root:
        for path in ("CON", "a.", "x:y", "b/ "):
            assert "".join(names.fitting(path, root.path)) != path


def test_the_key_is_private_and_lasts(tmp_path):
    async def go():
        return (await Peer.open(tmp_path / "h")).id

    assert asyncio.run(go()) == asyncio.run(go())
    private = tmp_path / "h" / "private"
    if WINDOWS:
        shown = subprocess.run(["icacls", str(private / "key")], check=True, capture_output=True, text=True).stdout
        assert "Everyone" not in shown and "BUILTIN\\Users" not in shown and "Authenticated Users" not in shown
    else:
        assert private.stat().st_mode & 0o777 == 0o700 and (private / "key").stat().st_mode & 0o777 == 0o600


def test_the_commands(tmp_path):
    """`receive` prints a link, and `send` uses it."""
    command = [sys.executable, "-m", "peerdrop_lite.cli"]
    (tmp_path / "a.txt").write_text("hello")
    serve = subprocess.Popen(
        [*command, "--home", tmp_path / "r", "receive", tmp_path / "inbox", "--yes"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
    )  # fmt: skip
    try:
        link = next(line.strip() for line in serve.stdout if line.startswith("peerdrop://"))
        send = [*command, "--home", tmp_path / "s", "send", link, tmp_path / "a.txt"]
        done = subprocess.run(send, capture_output=True, text=True, encoding="utf-8", timeout=60)
        assert done.returncode == 0 and done.stdout.split() == ["saved", "a.txt"], done.stderr
        assert (tmp_path / "inbox" / "a.txt").read_text() == "hello"
        # A token is never dropped, and never printed.
        token = "pdt_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
        (tmp_path / "secret").write_text(f"{link}#{token}")
        send[-2] = f"@{tmp_path / 'secret'}"
        done = subprocess.run(send, capture_output=True, text=True, encoding="utf-8", timeout=60)
        assert done.returncode == 1 and "needs a token" in done.stderr and token not in done.stdout + done.stderr
    finally:
        serve.kill()
        serve.wait()


def test_a_stranger_from_elsewhere_is_refused(tmp_path, monkeypatch):
    """§9.1: no path on the local network, so nobody is asked."""
    (tmp_path / "a").write_text("a")
    asked = []

    async def ask(question):
        asked.append(question)
        return True

    monkeypatch.setattr("peerdrop_lite.route.is_local", lambda address, attached=None: False)

    async def go():
        async with pair(tmp_path, ask) as sending:
            return await sending(tmp_path / "a").run()

    out = asyncio.run(go())
    assert (out["declined"], out["items"]) == ("unauthorized", {"a": "not_delivered"}) and not asked


def test_only_attached_networks_are_local():
    from ipaddress import ip_network

    from peerdrop_lite.route import is_local

    attached = [ip_network(n) for n in ("192.168.1.0/24", "100.64.0.0/10", "8.8.8.0/24", "fe80::/64")]
    for address in ("127.0.0.1:1", "[::1]:1", "192.168.1.9:1", "[fe80::1%3]:1", "[::ffff:192.168.1.9]:1"):
        assert is_local(address, attached), address
    for address in ("192.168.2.9:1", "100.64.0.1:1", "8.8.8.8:1", "[2001:db8::1]:1", "https://relay.example/"):
        assert not is_local(address, attached), address
