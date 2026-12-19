"""Check an extracted native guest kit. Opt in to normal internet discovery with --online."""

import argparse
import os
from pathlib import Path
import signal
import subprocess
import tempfile

from package import unpack


def check(archive: Path, online: bool, suite: str = "quick"):
    options = [] if suite == "quick" else [suite]
    timeout = {"quick": 150, "standard": 300, "extended": 900}[suite]
    with tempfile.TemporaryDirectory() as work:
        root = unpack(archive, Path(work) / "kit")
        exe = root / ("PeerDrop Check.exe" if os.name == "nt" else "PeerDrop Check")
        subprocess.run([exe, "self", *options], check=True, timeout=timeout)
        bad = Path(work) / "missing.invite"
        if subprocess.run([exe, "join", bad], timeout=10).returncode == 0:
            raise RuntimeError("Accepted missing invitation")
        if online:
            with subprocess.Popen([exe, "host", *options], stdout=subprocess.PIPE, text=True) as host:
                try:
                    assert host.stdout
                    host.stdout.readline()
                    invite = Path(host.stdout.readline().strip())
                    if invite.name != "PeerDrop.invite" or not invite.is_file():
                        raise RuntimeError("No invitation")
                    subprocess.run([exe, "join", *options, invite], timeout=timeout, check=True)
                    output, _ = host.communicate(timeout=60)
                    passed = "PASS | verified" if not options else f"PASS | {suite} suite"
                    if host.returncode or passed not in output or invite.exists():
                        raise RuntimeError("Host did not verify and clean up")
                    print("Host and guest verified. Invitation removed.")
                finally:
                    if host.poll() is None:
                        if os.name == "nt":
                            host.terminate()
                        else:
                            host.send_signal(signal.SIGINT)
        (root / "runtime/sample.bin").write_bytes(b"wrong")
        if subprocess.run([exe, "self"], timeout=30).returncode == 0:
            raise RuntimeError("Accepted changed sample")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--online", action="store_true")
    parser.add_argument("--suite", choices=("quick", "standard", "extended"), default="quick")
    args = parser.parse_args()
    check(args.archive, args.online, args.suite)
