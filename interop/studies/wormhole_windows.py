"""wormhole_windows.py - Run the Wormhole program for Python through the sample host on Windows, on loopback only.

python -I interop/studies/wormhole_windows.py FOLDER_OF_THE_WORMHOLE_ENVIRONMENT
"""

import sys

if __name__ == "__main__" and ({"-h", "--help"}.intersection(sys.argv[1:]) or len(sys.argv) != 2):
    print(__doc__)
    raise SystemExit(0)

from contextlib import contextmanager
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import platform
import socket
from subprocess import DEVNULL, Popen
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "local"))

import trials

# It sends the item with one copy of the program and receives it with another.
HELPER = r"""import json, msvcrt, os, re, sys
from pathlib import Path
from subprocess import DEVNULL, PIPE, Popen, STDOUT

TOOL = [@TOOL@, "--relay-url", "ws://127.0.0.1:@MAILBOX@/v1", "--transit-helper", "tcp:127.0.0.1:@RELAY@"]
DATA = bytes(range(256)) * 65
request = json.loads(sys.stdin.buffer.readline(1025))
(item,) = request["items"]
upload = request["op"] == "upload"
stream = os.fdopen(msvcrt.open_osfhandle(item["handle"], 0), "rb" if upload else "wb")
data = stream.read(item["size"] + 1) if upload else DATA
Path("out").mkdir()
Path("sample.bin").write_bytes(data)
common = ["--hide-progress", "--no-listen"]
env = dict(os.environ, PYTHONUNBUFFERED="1", PYTHONUTF8="1")
io = dict(stdout=PIPE, stderr=STDOUT, env=env)
with Popen([*TOOL, "send", "--no-qr", *common, "sample.bin"], stdin=DEVNULL, **io) as sender:
    for line in sender.stdout:
        if found := re.search(rb"code is: ([0-9]+-[a-z]+-[a-z]+)", line):
            break
    else:
        raise SystemExit(3)
    if @STALL@:
        open(@STALLED@, "w").close()
        sender.wait()
    # The code goes over a private pipe and not into the arguments.
    with Popen([*TOOL, "receive", "--accept-file", *common, "-o", "out/"], stdin=PIPE, **io) as receiver:
        receiver.communicate(found[1] + b"\n", timeout=20)
    sender.communicate(timeout=10)
got = Path("out/sample.bin").read_bytes()
if sender.returncode or receiver.returncode or got != data:
    raise SystemExit(4)
if not upload:
    stream.write(got)
stream.close()
print(json.dumps({"v": 1, "state": "acknowledged" if upload else "received"}))
"""


def free_port():
    with socket.create_server(("127.0.0.1", 0)) as server:
        return server.getsockname()[1]


@contextmanager
def service(twist, name, folder):
    port = free_port()
    args = [twist, name, f"--port=tcp:{port}:interface=127.0.0.1"]
    # twist.exe starts Python, so ending it alone is not enough.
    flags = trials.adapter.CREATE_SUSPENDED
    with Popen(args, cwd=folder, stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL, creationflags=flags) as process:
        with trials.adapter.confined(process):
            for _ in range(200):
                try:
                    socket.create_connection(("127.0.0.1", port), timeout=1).close()
                    break
                except OSError:
                    assert process.poll() is None
                    time.sleep(0.05)
            yield port


def run(environment):
    scripts = environment.resolve() / "Scripts"
    rows = []
    with trials.adapter.workspace() as folder:
        lab = Path(folder)
        with (
            service(scripts / "twist.exe", "wormhole-mailbox", folder) as mailbox,
            service(scripts / "twist.exe", "transitrelay", folder) as relay,
        ):
            for direction, case in (("upload", "file"), ("fetch", "file"), ("upload", "stop"), ("fetch", "stop")):
                stalled = lab / (direction + "-stalled")
                program = HELPER
                for name, value in {
                    "TOOL": repr(str(scripts / "wormhole.exe")),
                    "MAILBOX": str(mailbox),
                    "RELAY": str(relay),
                    "STALLED": repr(str(stalled)),
                    "STALL": str(case == "stop"),
                }.items():
                    program = program.replace(f"@{name}@", value)
                upload = direction == "upload"
                manifest = dict(
                    trials.UPLOAD if upload else trials.FETCH,
                    protocol="magic-wormhole-classic",
                    release="0.25.0",
                    route="loopback-relay",
                    identity="code-holder",
                )
                package = trials.install(lab / "helper", manifest, program.encode())
                outcome, data = trials.adapter.transfer(
                    [package],
                    package.pin,
                    trials.policy(manifest),
                    [trials.item(trials.FILE, upload)],
                    consent=True,
                    stopped=stalled.exists,
                    timeout=60,
                )
                assert data == ((trials.FILE,) if outcome == "received" else ())
                rows.append({"direction": direction, "case": case, "outcome": outcome})
    report = {
        "format": "peerdrop-wormhole-windows/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "windows-loopback-relay",
        "windows": platform.version(),
        "python": sys.version.split()[0],
        "python_release": "0.25.0",
        "driver_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "adapter_host_sha256": sha256(Path(trials.adapter.__file__).read_bytes()).hexdigest(),
        "observations": rows,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    run(Path(sys.argv[1]))
