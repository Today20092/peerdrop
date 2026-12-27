"""Build the crate as a registry would hand it out, and a separate program on it.

    python scripts/sdk_package.py            # needs cargo and Python 3.12

The program is `examples/swap.rs` with the dependency lines of the crate's README, in an empty
folder outside this checkout. Prints one JSON line with the toolchain, the system, the crate's
metadata and checksum. It publishes nothing, and takes no credentials.
"""

import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
GIT = re.compile(r'^peerdrop = \{ git = "[^"]+", rev = "COMMIT" \}$', re.M)


def cargo(*rest, cwd, **more):
    return subprocess.run(["cargo", *rest], cwd=cwd, check=True, **more)


def pack(source, target):
    """The `.crate` file of the library, from the workspace at `source`."""
    cargo("package", "--locked", "--no-verify", "--allow-dirty", "-p", "peerdrop", "--target-dir", target, cwd=source)
    [crate] = (target / "package").glob("peerdrop-[0-9]*.crate")
    return crate


def unpack(crate, into):
    with tarfile.open(crate) as file:
        file.extractall(into, filter="data")
    # Cargo looks for a workspace in every folder above, and this ends the search.
    (into / "Cargo.toml").write_text(f'[workspace]\nresolver = "3"\nmembers = ["{crate.stem}"]\n', "utf-8")
    return into / crate.stem


def consumer(package, folder):
    """A program that knows the library only from `package`, as its README says."""
    lines = re.findall(r"^```toml\n(.*?)^```$", (package / "README.md").read_text("utf-8"), re.M | re.S)[0]
    # A path in quotes that TOML does not read escapes from: Windows writes `\\`.
    lines, found = GIT.subn(lambda _: f"peerdrop = {{ path = '{package}' }}", lines)
    if found != 1:
        sys.exit("the README does not say how to depend on the library")
    (folder / "src").mkdir(parents=True)
    head = '[package]\nname = "sdk-consumer"\nversion = "0.0.0"\nedition = "2024"\n\n[workspace]\n\n'
    (folder / "Cargo.toml").write_text(head + lines, "utf-8")
    shutil.copy(package / "examples" / "swap.rs", folder / "src" / "main.rs")
    # The versions that the library was tested with.
    shutil.copy(package / "Cargo.lock", folder / "Cargo.lock")
    return folder


def strangers(program, package):
    """The packages that `program` would take from this disk, besides itself and `package`."""
    said = cargo("metadata", "--format-version", "1", cwd=program, capture_output=True, text=True).stdout
    here = {(folder / "Cargo.toml").resolve() for folder in (program, package)}
    local = [found["manifest_path"] for found in json.loads(said)["packages"] if found["source"] is None]
    if (package / "Cargo.toml").resolve() not in map(lambda path: pathlib.Path(path).resolve(), local):
        sys.exit("the program does not use the unpacked library")
    return sorted(path for path in local if pathlib.Path(path).resolve() not in here)


def main():
    with tempfile.TemporaryDirectory(prefix="peerdrop-sdk-") as room:
        room = pathlib.Path(room).resolve()
        crate = pack(ROOT, room / "packed")
        package = unpack(crate, room / "unpacked")
        program = consumer(package, room / "program")
        if found := strangers(program, package):
            sys.exit(f"the package needs what it does not hold: {found}")
        target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", room / "target")) / "sdk-consumer"
        cargo("build", "--target-dir", target, cwd=program)
        about = tomllib.loads((package / "Cargo.toml").read_text("utf-8"))["package"]
        rustc = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True).stdout
        host = re.search(r"^host: (.+)$", rustc, re.M)
        report = {
            "ok": True,
            "crate": crate.name,
            "sha256": hashlib.sha256(crate.read_bytes()).hexdigest(),
            "bytes": crate.stat().st_size,
            **{key: about[key] for key in ("version", "license", "rust-version")},
            "rustc": rustc.splitlines()[0],
            "target": host and host[1],
            "system": f"{platform.system()} {platform.release()}",
            "example": "examples/swap.rs",
        }
        print(json.dumps(report))


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    main()
