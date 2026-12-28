"""localsend.py - One fixed binary file over LocalSend v2 HTTPS in a disposable Linux lab. No live LAN mode.

sh interop/studies/isolated.sh localsend "$LOCALSEND"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from contextlib import contextmanager, closing
from hashlib import sha256
from http.client import BadStatusLine, HTTPConnection, HTTPSConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import select
import signal
import ssl
from subprocess import DEVNULL
import termios
import time
from urllib.parse import parse_qs, urlencode, urlsplit

from lab import certificate, check_lab, child, context

HOST, PORT = "127.0.0.1", 53317
PREFIX = "/api/localsend/v2/"
FILE = "sample.bin"
PAYLOAD = bytes(range(256)) * 65
DIGEST = sha256(PAYLOAD).hexdigest()
CAP = 65536
INTERRUPT = 0  # not a status: the fixture interrupts the sender where it would answer


def info(cert):
    return dict(
        alias="Study",
        version="2.2",
        deviceType="headless",
        deviceModel="Test",
        fingerprint=sha256(cert).hexdigest().upper(),
        port=PORT,
        protocol="https",
        download=False,
    )


@contextmanager
def receiver(folder):
    master, slave = os.openpty()
    try:
        termios.tcsetwinsize(slave, (48, 140))
        with child("--alias", "Fixture", "--destination", folder, stdin=slave, stdout=slave, stderr=slave) as p:
            for _ in range(100):
                if p.poll() is not None:
                    raise RuntimeError("LocalSend failed to start")
                if any(
                    row.split()[1].endswith(f":{PORT:04X}") and row.split()[3] == "0A"
                    for file in ("/proc/net/tcp", "/proc/net/tcp6")
                    for row in Path(file).read_text().splitlines()[1:]
                ):
                    yield master
                    return
                time.sleep(0.025)
            raise TimeoutError("receiver did not listen")
    finally:
        os.close(slave)
        os.close(master)


def answer(tty, yes):
    # Only answer the actual interactive prompt for the isolated synthetic fixture. Never pair.
    screen = b""
    until = time.monotonic() + 5
    while time.monotonic() < until:
        if select.select([tty], [], [], 0.1)[0]:
            screen = (screen + os.read(tty, 8192))[-16384:]
            if b"Accept? Y/N/P" in screen:
                os.write(tty, b"y" if yes else b"n")
                return
    raise TimeoutError("no verified consent prompt")


def post(ctx, route, data, status, *, query=None, consent=None):
    path = PREFIX + route
    if query:
        path += "?" + urlencode(query)
    with closing(HTTPSConnection(HOST, PORT, context=ctx, timeout=6)) as conn:
        raw = isinstance(data, bytes)
        content = "application/octet-stream" if raw else "application/json"
        conn.request("POST", path, data if raw else json.dumps(data).encode(), {"Content-Type": content})
        if consent:
            answer(*consent)
        response = conn.getresponse()
        if response.status != status:
            raise AssertionError(f"{route} expected {status}, got {response.status}")
        body = response.read(CAP + 1)
        assert len(body) <= CAP
        return json.loads(body) if status == 200 and body else None


def refused(cert, app):
    """What the receiver turns away: plain HTTP, and TLS from a client with no certificate."""
    folder = Path.cwd() / "refused"
    folder.mkdir()
    anonymous = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    anonymous.load_verify_locations(cadata=cert)
    with receiver(folder):
        for case, connection in (
            ("plain-http", HTTPConnection(HOST, PORT, timeout=6)),
            ("no-certificate", HTTPSConnection(HOST, PORT, context=anonymous, timeout=6)),
        ):
            with closing(connection):
                try:
                    connection.request("POST", PREFIX + "register", json.dumps(app).encode())
                    connection.getresponse()
                except TimeoutError:
                    raise
                # The TLS 1.3 alert for a missing certificate can arrive as a reset instead.
                except (OSError, BadStatusLine):
                    pass
                else:
                    raise AssertionError(f"{case} accepted")
            print("upload-to-app", case, "refused", flush=True)


def cut(ctx, query):
    """Stop halfway through the body, as a cancelled sender would."""
    with closing(HTTPSConnection(HOST, PORT, context=ctx, timeout=6)) as conn:
        conn.putrequest("POST", PREFIX + "upload?" + urlencode(query))
        conn.putheader("Content-Length", str(len(PAYLOAD)))
        conn.endheaders(PAYLOAD[: len(PAYLOAD) // 2])


def upload(ctx, own, app, case, data=PAYLOAD):
    assert data == PAYLOAD
    folder = Path.cwd() / case
    folder.mkdir()
    before = folder / FILE
    if case == "conflict":
        before.write_bytes(b"existing")
    with receiver(folder) as tty:
        registration = post(ctx, "register", own, 200)
        assert registration["version"] == "2.2" and registration["fingerprint"].upper() == app["fingerprint"]
        meta = dict(id="a", fileName=FILE, size=len(PAYLOAD), fileType="application/octet-stream")
        if case != "absent":
            meta["sha256"] = "0" * 64 if case == "mismatch" else DIGEST
        accepted = case != "declined"
        reply = post(
            ctx,
            "prepare-upload",
            {"info": own, "files": {"a": meta}},
            200 if accepted else 403,
            consent=(tty, accepted),
        )
        if accepted:
            query = {"sessionId": reply["sessionId"]}
            if case == "cancel":
                post(ctx, "cancel", b"", 200, query=query)
            else:
                query.update(fileId="a", token=reply["files"]["a"])
                if case == "cut":
                    cut(ctx, query)
                    time.sleep(1)  # long enough for the receiver to have published it
                else:
                    post(ctx, "upload", data, 422 if case == "mismatch" else 200, query=query)
        if case == "mismatch":
            # A failed checksum may be retried. End that session explicitly.
            post(ctx, "cancel", b"", 200, query={"sessionId": reply["sessionId"]})
        success = case in ("match", "absent", "conflict")
        for _ in range(50):
            outputs = list(folder.iterdir())
            if case == "conflict":
                assert before.read_bytes() == b"existing"
                outputs.remove(before)
            if (not success and not outputs) or (success and len(outputs) == 1 and outputs[0].read_bytes() == PAYLOAD):
                break
            time.sleep(0.02)
        else:
            raise AssertionError("unexpected destination contents")
    print("upload-to-app", case, "bytes-checked" if success else "nothing-published", flush=True)


class FixtureServer(HTTPServer):
    app: dict
    own: dict
    result: int
    sender: int
    checksum: str
    session: dict | None = None
    received: bytes | None = None
    expected = "register"
    complete = False

    def handle_error(self, request, client_address):
        raise RuntimeError("unexpected fixture request") from None


class Receiver(BaseHTTPRequestHandler):
    """Only accept the lab file and the mutually authenticated, preselected fixture."""

    def log_message(self, format, *args):
        pass  # Request targets contain per-file tokens.

    def body(self):
        if self.headers.get("Transfer-Encoding") == "chunked":
            buf = bytearray()
            for _ in range(32):
                n = int(self.rfile.readline(32), 16)
                assert 0 <= n <= CAP - len(buf)
                buf.extend(self.rfile.read(n))
                assert self.rfile.read(2) == b"\r\n"
                if not n:
                    return bytes(buf)
            raise ValueError("chunk limit")
        n = int(self.headers.get("Content-Length", "0"))
        assert 0 <= n <= CAP
        return self.rfile.read(n)

    def reply(self, status, payload=None):
        body = b"" if payload is None else json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        url = urlsplit(self.path)
        body = self.body()
        s = self.server
        assert isinstance(s, FixtureServer) and not s.complete
        assert url.path == PREFIX + s.expected
        if url.path == PREFIX + "register":
            assert json.loads(body)["fingerprint"].upper() == s.app["fingerprint"]
            s.expected = "prepare-upload"
            self.reply(200, s.own)
        elif url.path == PREFIX + "prepare-upload":
            request = json.loads(body)
            assert request["info"]["fingerprint"].upper() == s.app["fingerprint"]
            [(key, file)] = request["files"].items()
            assert file["id"] == key and file["fileName"] == FILE and file["size"] == len(PAYLOAD)
            assert file.get("sha256") in (None, DIGEST, DIGEST.upper())
            s.checksum = "match" if file.get("sha256") else "absent"
            if s.result in (401, 429):
                s.complete = True
                self.reply(s.result)
                return
            s.session = {"sessionId": secrets.token_hex(16), "fileId": key, "token": secrets.token_hex(16)}
            s.expected = "upload"
            self.reply(200, {"sessionId": s.session["sessionId"], "files": {key: s.session["token"]}})
        elif url.path == PREFIX + "upload":
            assert s.session and parse_qs(url.query) == {k: [v] for k, v in s.session.items()}
            assert body == PAYLOAD
            s.expected = "cancel"
            if s.result == INTERRUPT:
                s.complete = True
                os.kill(s.sender, signal.SIGINT)  # the bytes arrived, and the answer has not
                self.close_connection = True
                return
            s.complete = s.result == 200
            if s.complete:
                s.received = body
            self.reply(s.result)
        elif url.path == PREFIX + "cancel":
            assert s.result == 422 and s.session and parse_qs(url.query) == {"sessionId": [s.session["sessionId"]]}
            s.complete = True
            self.reply(200)
        else:
            self.reply(404)


def sender():
    """The app sends the file to the fixture's address."""
    Path(FILE).write_bytes(PAYLOAD)
    return child(
        "--alias",
        "Fixture",
        "--port",
        "53318",
        "send",
        "--to",
        HOST,
        FILE,
        stdout=DEVNULL,
        stderr=DEVNULL,
        stdin=DEVNULL,
    )


def unavailable():
    with sender() as p:
        assert p.wait(timeout=20) > 0
    print("upload-from-app unavailable refused", flush=True)


def from_app(ctx, own, app, result):
    with FixtureServer((HOST, PORT), Receiver) as server:
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.timeout = 0.2
        server.app, server.own, server.result = app, own, result
        with sender() as p:
            server.sender = p.pid
            until = time.monotonic() + 12
            while time.monotonic() < until and p.poll() is None and not server.complete:
                server.handle_request()
            assert server.complete
            status = p.wait(timeout=5)
            if result == INTERRUPT:
                assert status == -signal.SIGINT
                for _ in range(5):
                    server.handle_request()  # a cancel here would fail the fixture
                print("upload-from-app interrupted no-cancel-sent", flush=True)
                return
            assert status == 0 if result == 200 else status > 0
            assert server.received == (PAYLOAD if result == 200 else None)
            print(
                "upload-from-app",
                server.checksum,
                result,
                {200: "bytes-checked", 422: "cancelled"}.get(result, "refused"),
                flush=True,
            )
            return server.received


if __name__ == "__main__":
    check_lab("localsend")
    _, remote = certificate(Path(".config/localsend-cli"), "ec")
    key, local = certificate(Path("fixture"), "ec")
    refused(remote, info(local))
    for name in ("match", "absent", "mismatch", "declined", "cancel", "cut", "conflict"):
        upload(context(False, key, remote), info(local), info(remote), name)
    for status in (200, 401, 429, 422, INTERRUPT):
        from_app(context(True, key, remote), info(local), info(remote), status)
    # `send --to` knows the address only. It takes the identity from whatever certificate answers.
    _, other = certificate(Path("other"), "ec")
    print("upload-from-app next: the announced fingerprint is not the certificate's", flush=True)
    from_app(context(True, key, remote), info(other), info(remote), 200)
    unavailable()
