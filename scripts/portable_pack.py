"""Build reusable test receivers from verified PeerDrop release archives."""

import argparse
import hashlib
import ipaddress
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from package import unpack

SOURCE = Path(__file__).parent / "portable"
TARGETS = {
    "x86_64-pc-windows-msvc": ("windows", "amd64"),
    "x86_64-unknown-linux-gnu": ("linux", "amd64"),
    "aarch64-unknown-linux-gnu": ("linux", "arm64"),
    "x86_64-apple-darwin": ("darwin", "amd64"),
    "aarch64-apple-darwin": ("darwin", "arm64"),
}


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def pack(archive, output, sender=""):
    if sender and ipaddress.IPv4Address(sender) not in ipaddress.ip_network("100.64.0.0/10"):
        raise ValueError("Expected a Tailscale IPv4 address")
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        source = unpack(archive, work / "cli")
        target = next((key for key in TARGETS if source.name.endswith("-" + key)), None)
        if not target:
            raise ValueError("Unsupported package target")
        system, arch = TARGETS[target]
        windows = system == "windows"
        folder = work / f"PeerDrop-{system}-{arch}"
        runtime = folder / "runtime"
        runtime.mkdir(parents=True)
        cli = runtime / "peerdrop.exe"
        shutil.copyfile(source / ("peerdrop.exe" if windows else "peerdrop"), cli)
        cli.chmod(0o755)
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            shutil.copyfile(source / name, runtime / name)
        goroot = subprocess.check_output(["go", "env", "GOROOT"], text=True).strip()
        shutil.copyfile(Path(goroot) / "LICENSE", runtime / "Go-LICENSE.txt")
        shutil.copyfile(SOURCE / "README.md", folder / "Readme.txt")
        launcher = folder / ("PeerDrop Receiver.exe" if windows else "PeerDrop Receiver")
        flags = f"-s -w -X main.suite=menu -X main.binaryHash={sha(cli)}"
        if sender:
            flags += f" -X main.sender={sender}"
        subprocess.run(
            ["go", "build", "-trimpath", "-ldflags", flags, "-o", launcher, SOURCE / "main.go"],
            env=os.environ | {"GOOS": system, "GOARCH": arch, "CGO_ENABLED": "0"},
            check=True,
        )
        if not windows:
            launcher.chmod(0o755)
            if system == "darwin":
                shortcut = folder / "Start.command"
                shortcut.write_text('#!/bin/sh\ncd "$(dirname "$0")" || exit 1\nexec "./PeerDrop Receiver"\n')
                shortcut.chmod(0o755)
        output.mkdir(parents=True, exist_ok=True)
        name = f"{source.name}-receiver-{sha(launcher)[:12]}"
        with tempfile.TemporaryDirectory(dir=output) as stage:
            archive_path = Path(
                shutil.make_archive(str(Path(stage) / name), "zip" if windows else "gztar", work, folder.name)
            )
            checksum = Path(str(archive_path) + ".sha256")
            checksum.write_text(f"{sha(archive_path)}  {archive_path.name}\n", encoding="ascii")
            bundle = output / archive_path.name
            archive_path.replace(bundle)
            checksum.replace(output / checksum.name)
        print(bundle)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", nargs="+", type=Path)
    parser.add_argument("--out", type=Path, default=Path("dist/receivers"))
    parser.add_argument("--sender", default="", help="optional default sender Tailscale IPv4")
    args = parser.parse_args()
    if len({archive.name for archive in args.archives}) != len(args.archives):
        parser.error("Duplicate input archive names")
    for archive in args.archives:
        pack(archive, args.out, args.sender)
