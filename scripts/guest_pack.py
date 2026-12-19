"""Build standalone guest kits and a local npx tarball. Never publishes."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tarfile

from bench_data import create_data
from package import unpack
from portable_pack import TARGETS, sha

SOURCE = Path(__file__).parent.resolve() / "guest"
VERSION = "0.1.0"


def target(archive, package, out):
    with tempfile.TemporaryDirectory() as temp:
        source = unpack(archive, Path(temp) / "cli")
        triple = next(key for key in TARGETS if source.name.endswith("-" + key))
        system, arch = TARGETS[triple]
        win = system == "windows"
        platform = ("win32" if win else system) + "-" + ("x64" if arch == "amd64" else arch)
        kit = package / platform
        runtime = kit / "runtime"
        runtime.mkdir(parents=True)
        cli = runtime / "peerdrop.exe"
        shutil.copyfile(source / ("peerdrop.exe" if win else "peerdrop"), cli)
        cli.chmod(0o755)
        for license in ("LICENSE-MIT", "LICENSE-APACHE"):
            shutil.copyfile(source / license, runtime / license)
        goroot = subprocess.check_output(["go", "env", "GOROOT"], text=True).strip()
        shutil.copyfile(Path(goroot) / "LICENSE", runtime / "Go-LICENSE.txt")
        sample = Path(temp) / "data"
        create_data(sample, 1, 1 << 20)
        shutil.copyfile(sample / "file-00000000.bin", runtime / "sample.bin")
        exe = kit / ("PeerDrop Check.exe" if win else "PeerDrop Check")
        subprocess.run(
            [
                "go",
                "build",
                "-trimpath",
                "-ldflags",
                f"-s -w -X main.binaryHash={sha(cli)}",
                "-o",
                exe,
                SOURCE / "main.go",
            ],
            env=os.environ | {"GOOS": system, "GOARCH": arch, "CGO_ENABLED": "0"},
            check=True,
        )
        exe.chmod(0o755)
        if system == "darwin":
            launcher = kit / "Start.command"
            launcher.write_text('#!/bin/sh\ncd "$(dirname "$0")" || exit 1\nexec "./PeerDrop Check"\n', newline="\n")
            launcher.chmod(0o755)
        shutil.copyfile(SOURCE / "README.md", kit / "README.txt")
        name = f"PeerDrop-Check-{platform}"
        bundle = Path(shutil.make_archive(str(package.parent / name), "zip" if win else "gztar", package, platform))
        publish(bundle, out)
        return triple, sha(archive)


def publish(bundle, out):
    result = out / bundle.name
    bundle.replace(result)
    Path(str(result) + ".sha256").write_text(f"{sha(result)}  {result.name}\n", encoding="ascii")
    print(result, flush=True)


def verify_tarball(bundle, package):
    expected = {p.relative_to(package).as_posix(): sha(p) for p in package.rglob("*") if p.is_file()}
    with tarfile.open(bundle) as archive:
        for member in archive:
            key = member.name.removeprefix("package/")
            if not member.isfile() or not member.name.startswith("package/") or key not in expected:
                raise ValueError("Unexpected npm package member")
            stream = archive.extractfile(member)
            if not stream or hashlib.sha256(stream.read()).hexdigest() != expected.pop(key):
                raise ValueError(f"Incorrect npm content for {key}")
    if expected:
        raise ValueError(f"Missing npm files: {list(expected)}")


def build(archives, out, release=False):
    out = out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        package = Path(tmp) / "package"
        inputs = dict(target(archive, package, out) for archive in archives)
        if release and inputs.keys() != TARGETS.keys():
            raise ValueError("The public package requires all five platforms")
        (package / "cli-archives.json").write_text(json.dumps(inputs, indent=2, sort_keys=True))
        shutil.copyfile(SOURCE / "run.cjs", package / "run.cjs")
        (package / "run.cjs").chmod(0o755)
        shutil.copyfile(SOURCE / "README.md", package / "README.md")
        manifest = {
            "name": "peerdrop-check" if release else "peerdrop-guest-check",
            "private": not release,
            "version": VERSION,
            "description": "Verify a synthetic PeerDrop transfer locally or with a private test invitation",
            "license": "MIT OR Apache-2.0",
            "repository": {"type": "git", "url": "git+https://github.com/Today20092/peerdrop.git"},
            "engines": {"node": ">=18"},
            "bin": {"peerdrop-check": "run.cjs"},
        }
        (package / "package.json").write_text(json.dumps(manifest))
        subprocess.run(
            [
                "npm.cmd" if os.name == "nt" else "npm",
                "pack",
                "--ignore-scripts",
                "--silent",
                "--pack-destination",
                tmp,
            ],
            cwd=package,
            check=True,
        )
        [bundle] = Path(tmp).glob("*.tgz")
        verify_tarball(bundle, package)
        publish(bundle, out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", type=Path, nargs="+")
    parser.add_argument("--out", type=Path, default=Path("dist/guest"))
    parser.add_argument("--release", action="store_true", help="prepare a publishable five-platform tarball")
    args = parser.parse_args()
    build(args.archives, args.out, args.release)
