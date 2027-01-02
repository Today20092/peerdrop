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


def case(name: str, *, typed=lambda pin: pin, peer="127.0.0.1", expect_size=1_048_577, sender=None):
    """Returns the exit codes, both outputs and whether a file, whole or partial, is left."""
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        at, port = Path(folder), free_port()
        (at / "peer").write_text(peer)
        (at / "self").write_text("127.0.0.1")
        (at / "file.bin").write_bytes(bytes(range(256)) * 4096 + b"x")
        (at / "expect").write_bytes((at / "file.bin").read_bytes()[:expect_size])
        common = ["--address", "127.0.0.1", "--port", str(port)]

        def start(log, *args):
            return subprocess.Popen(
                [sys.executable, HERE / "trial.py", *args, *common],
                stdout=(at / log).open("w"),
                stderr=subprocess.STDOUT,
            )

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
            assert taker.poll() is None, (at / "r").read_text()
            time.sleep(0.1)
        if sender:
            giver, codes = None, []
            sender(port)
        else:
            giver = start("s", "send", "--peer-file", at / "self", "--code-file", at / "sc", at / "file.bin")
            codes = [("r", "rc"), ("s", "sc")]
        end = time.monotonic() + 25
        while time.monotonic() < end and (taker.poll() is None or (giver and giver.poll() is None)):
            for log, code in list(codes):
                if pin := re.search(r"PIN (\d{4}):", (at / log).read_text()):
                    (at / code).write_text(typed(pin[1]) if log == "r" else pin[1])
                    codes.remove((log, code))
            time.sleep(0.1)
        for process in (taker, giver):
            if process and process.poll() is None:
                process.kill()
                process.wait()
        texts = (at / "r").read_text(), (at / "s").read_text() if giver else ""
        whole = (at / "out").exists() and (at / "out").read_bytes() == (at / "file.bin").read_bytes()
        left = (at / "out").exists() or (at / "out.part").exists()
        return name, taker.returncode, giver and giver.returncode, texts, whole, left


def offer(port: int, intro: wf.IntroductionFrame, early=False) -> None:
    """A sender that offers what the trial must refuse, or sends bytes without waiting for the yes."""
    with socket.create_connection(("127.0.0.1", port)) as sock:
        channel, _ = send._run_client_handshake(sock, b"ABCD", trial.mdns.build_endpoint_info("x", 3))
        link = trial.Link(sock, channel)
        link.pair_keys()
        if early:
            link.send(send.build_payload_chunk(7, 0, b"early", total_size=1_048_577, file_name="x", is_last=False))
        frame = wf.Frame(version=1, v1=wf.V1Frame(type=wf.V1Frame.FrameType.INTRODUCTION, introduction=intro))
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
        dict(name="wrong PIN", typed=lambda pin: "0000" if pin != "0000" else "1111"),
        dict(name="other size", expect_size=5),
        dict(name="text", sender=lambda port: offer(port, text)),
        dict(name="file and Wi-Fi password", sender=lambda port: offer(port, wifi)),
        dict(name="two files", sender=lambda port: offer(port, wf.IntroductionFrame(file_metadata=one * 2))),
        dict(name="early bytes", sender=lambda port: offer(port, wf.IntroductionFrame(file_metadata=one), early=True)),
        dict(name="other device", peer="127.0.0.2"),
    ]
    with ThreadPoolExecutor(4) as pool:
        for name, taker, giver, texts, whole, left in pool.map(lambda job: case(**job), jobs):
            if name == "both":
                good = taker == 0 and giver == 0 and whole and "the phone confirmed it" in texts[1]
            elif name == "other device":
                good = not left and "another device" in texts[0]
            else:
                good = taker == 1 and not left
            print("PASS" if good else "FAIL", name)
            if not good:
                raise SystemExit("\n".join(texts))


if __name__ == "__main__":
    main()
