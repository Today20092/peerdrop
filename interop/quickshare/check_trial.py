"""Both sides of trial.py against each other on this computer: uv run --frozen python check_trial.py

It shows that the checks work, not that a phone agrees.
"""

import re
import socket
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path

# Before the imports: --help works without this folder's own environment.
if __name__ == "__main__" and {"-h", "--help"} & set(sys.argv[1:]):
    print(__doc__)
    sys.exit(0)

from quickshare import receive, send
from quickshare.proto import wire_format_pb2 as wf

import trial

HERE = Path(__file__).parent


def free_port() -> int:
    with socket.create_server(("127.0.0.1", 0)) as sock:
        return sock.getsockname()[1]


def case(
    name: str, reason="", *, typed=lambda pin: pin, peer="127.0.0.1", expect_size=1_048_577, sender=None, existing=None
):
    # On Windows a killed process may hold its log a moment longer.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder, ExitStack() as cleanup:
        at, port = Path(folder), free_port()
        (at / "peer").write_text(peer)
        (at / "self").write_text("127.0.0.1")
        (at / "file.bin").write_bytes(bytes(range(256)) * 4096 + b"x")
        expected = bytes(expect_size) if name == "other bytes" else (at / "file.bin").read_bytes()[:expect_size]
        (at / "expect").write_bytes(expected)
        if existing:
            (at / existing).write_bytes(b"keep")
        common = ["--address", "127.0.0.1", "--port", str(port)]

        def start(log, *args):
            with (at / log).open("w") as output:
                process = subprocess.Popen(
                    [sys.executable, HERE / "trial.py", *args, *common], stdout=output, stderr=subprocess.STDOUT
                )
            cleanup.callback(process.wait)
            cleanup.callback(process.kill)
            return process

        taker = start(
            "r",
            "receive",
            "--peer-file",
            at / "peer",
            "--code-file",
            at / "rc",
            "--expect",
            at / "expect",
            "--out",
            at / "out",
        )
        while "READY" not in (at / "r").read_text():
            assert taker.poll() is None, name
            time.sleep(0.1)
        sender_refuses = existing in ("sc", "qr")
        if sender:
            giver, codes = None, []
            sender(port)
        else:
            qr = ["--qr-file", at / "qr"]
            giver = start("s", "send", "--peer-file", at / "self", "--code-file", at / "sc", *qr, at / "file.bin")
            codes = [("s", "rc"), ("r", "sc")]
        end = time.monotonic() + 25
        while time.monotonic() < end and (taker.poll() is None or (giver and giver.poll() is None)):
            if giver and giver.poll() is not None and (sender_refuses or name == "other device"):
                break
            if taker.poll() is not None and codes:
                break
            for log, code in list(codes):
                if pin := re.search(r"PIN (\d{4}):", (at / log).read_text()):
                    (at / code).write_text(typed(pin[1]) if code == "rc" else pin[1])
                    codes.remove((log, code))
            time.sleep(0.1)
        cleanup.close()
        received = (at / "r").read_text()
        sent = (at / "s").read_text() if giver else ""
        confirmed = "the phone confirmed it" in sent
        if existing:
            assert (at / existing).read_bytes() == b"keep", name
        if name == "both":
            assert giver is not None
            good = (
                taker.returncode == 0
                and giver.returncode == 0
                and confirmed
                and (at / "out").read_bytes() == (at / "file.bin").read_bytes()
            )
        elif sender_refuses:
            assert giver is not None
            good = giver.returncode == 1 and reason in sent
        else:
            good = (name == "other device" or taker.returncode == 1) and reason in received
        if name != "both":
            good &= not confirmed and all(path.name == existing for path in at.glob("out*"))
        return name, good


def offer(port: int, intro: wf.IntroductionFrame, early=False) -> None:
    """A sender that offers what the trial must refuse, or sends bytes without waiting for the yes."""
    with socket.create_connection(("127.0.0.1", port)) as sock:
        info = trial.mdns.build_endpoint_info("x", trial.mdns.ShareTargetType.LAPTOP)
        channel, _ = send._run_client_handshake(sock, b"ABCD", info)
        link = trial.Link(sock, channel)
        link.pair_keys()
        if early:
            link.send(send.build_payload_chunk(7, 0, b"early", total_size=1_048_577, file_name="x", is_last=False))
        frame = wf.Frame(version=wf.Frame.V1, v1=wf.V1Frame(type=wf.V1Frame.FrameType.INTRODUCTION, introduction=intro))
        for part in receive.wrap_offline_bytes_payload(frame.SerializeToString()):
            link.send(part)
        try:
            status = link.message(wf.V1Frame.FrameType.RESPONSE).connection_response.status
            assert status == wf.ConnectionResponseFrame.Status.REJECT
        except (trial.framing.FrameError, OSError):
            pass


def main() -> None:
    one = [wf.FileMetadata(name="../x", payload_id=7, size=1_048_577)]
    text = wf.IntroductionFrame(text_metadata=[wf.TextMetadata(text_title="x", payload_id=8, size=1)])
    wifi = wf.IntroductionFrame(file_metadata=one, wifi_credentials_metadata=[wf.WifiCredentialsMetadata(ssid="x")])
    jobs = [
        dict(name="both"),
        dict(name="wrong PIN", reason="PIN DIFFERENT", typed=lambda pin: "0000" if pin != "0000" else "1111"),
        dict(name="other size", reason="wanted 5 bytes", expect_size=5),
        dict(name="text", reason="text_metadata", sender=lambda port: offer(port, text)),
        dict(name="file and Wi-Fi password", reason="wifi_credentials_metadata", sender=lambda port: offer(port, wifi)),
        dict(
            name="two files",
            reason="got 2",
            sender=lambda port: offer(port, wf.IntroductionFrame(file_metadata=one * 2)),
        ),
        dict(
            name="early bytes",
            reason="file bytes before the yes",
            sender=lambda port: offer(port, wf.IntroductionFrame(file_metadata=one), early=True),
        ),
        dict(name="other device", reason="another device", peer="127.0.0.2"),
        dict(name="other bytes", reason="other bytes than expected"),
        *(
            dict(name=f"existing {path}", reason="FileExistsError", existing=path)
            for path in ("out", "out.part", "sc", "qr")
        ),
    ]
    with ThreadPoolExecutor(4) as pool:
        for name, good in pool.map(lambda job: case(**job), jobs):
            print("PASS" if good else "FAIL", name)
            if not good:
                raise SystemExit(name)


if __name__ == "__main__":
    main()
