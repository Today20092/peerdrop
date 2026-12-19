"""Extract a trusted native receiver kit and exercise its menu on loopback."""

import argparse
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from package import unpack


def verify(archive, mode, base):
    with tempfile.TemporaryDirectory() as tmp:
        root = unpack(archive, Path(tmp) / "kit")
        exe = root / ("PeerDrop Receiver.exe" if os.name == "nt" else "PeerDrop Receiver")
        sender = [
            sys.executable,
            Path(__file__).with_name("portable_send.py"),
            "127.0.0.1",
            root / "runtime/peerdrop.exe",
        ]
        if mode == "quick":
            sender.append("--quick")
        elif mode == "extended":
            sender.extend(["--base", base])
        choice = {"quick": 1, "standard": 2, "extended": 3}[mode]
        with (Path(tmp) / "input").open("w+") as answers:
            answers.write(f"\n{choice}\n\n\n")
            answers.seek(0)
            with subprocess.Popen([exe, "--loopback"], stdin=answers) as proc:
                try:
                    subprocess.run(sender, check=True, timeout=1800)
                    if proc.wait(timeout=45):
                        raise RuntimeError("receiver did not verify every file")
                finally:
                    if proc.poll() is None:
                        proc.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--mode", choices=["quick", "standard", "extended"], default="quick")
    parser.add_argument("--base", type=Path)
    args = parser.parse_args()
    if args.mode == "extended" and not args.base:
        parser.error("Extended needs a reference CLI")
    verify(args.archive, args.mode, args.base)
