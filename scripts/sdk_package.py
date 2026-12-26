"""Build the crate as a registry would hand it out, and a separate program on it.

    python scripts/sdk_package.py            # needs cargo and Python 3.12
    python scripts/sdk_package.py --pair     # also install a wheel with uv and exchange files

The program is `examples/swap.rs` with the dependency lines of the crate's README, in an empty
folder outside this checkout. Prints one JSON line with the toolchain, the system, the crate's
metadata and checksum. It publishes nothing, and takes no credentials.
"""

import argparse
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
PYTHON = ROOT / "interop/python"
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


def wheel(room):
    """Package only the independent peer. Its dependency list comes from the tested project."""
    source = room / "python"
    source.mkdir()
    peer = PYTHON / "peerdrop_py"
    for module in [*peer.rglob("*.py"), peer / "v2/words.txt"]:
        target = source / module.relative_to(PYTHON)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(module, target)
    for license in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copy(ROOT / license, source)
    project = (PYTHON / "pyproject.toml").read_text("utf-8")
    project = project.replace("[project]", '[project]\nlicense-files = ["LICENSE-*"]', 1)
    backend = """
[build-system]
requires = ["uv_build>=0.14.0,<0.15"]
build-backend = "uv_build"

[tool.uv.build-backend]
module-root = ""
"""
    (source / "pyproject.toml").write_text(project + backend, "utf-8")
    subprocess.run(["uv", "build", "--wheel", "--no-sources"], cwd=source, check=True)
    [built] = (source / "dist").glob("*.whl")
    return built


def paired(room, program, built):
    """Neither program can import from the checkout. Only the locked runtime dependencies are installed."""
    requirements = room / "requirements.txt"
    subprocess.run(
        ["uv", "export", "--locked", "--no-dev", "--no-emit-project", "-o", requirements],
        cwd=PYTHON,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    venv = room / "venv"
    subprocess.run(["uv", "venv", "--python", sys.executable, venv], cwd=room, check=True)
    python = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    install = ["uv", "pip", "install", "--python", python]
    subprocess.run([*install, "--require-hashes", "-r", requirements], cwd=room, check=True)
    subprocess.run([*install, "--no-index", "--no-deps", built], cwd=room, check=True)
    subprocess.run(["uv", "pip", "check", "--python", python], cwd=room, check=True)
    example = shutil.copy(PYTHON / "examples/packed_pair.py", room)
    result = subprocess.run([python, "-I", example, program], cwd=room, check=True, stdout=subprocess.PIPE)
    data = json.loads(result.stdout)
    project = tomllib.loads((PYTHON / "pyproject.toml").read_text("utf-8"))["project"]
    if data["version"] != project["version"]:
        sys.exit("the installed version differs from the project")
    return {
        **data,
        "wheel": built.name,
        "bytes": built.stat().st_size,
        "sha256": hashlib.sha256(built.read_bytes()).hexdigest(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pair", action="store_true", help="also install and exercise the Python wheel")
    parser.add_argument("--out", type=pathlib.Path, help="keep the tested archives and checksums in a new folder")
    args = parser.parse_args()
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
        if args.pair:
            binary = target / "debug" / ("sdk-consumer.exe" if os.name == "nt" else "sdk-consumer")
            built = wheel(room)
            report["python"] = paired(room, binary.resolve(), built)
        if args.out:
            args.out.mkdir(parents=True)
            shutil.copy(crate, args.out)
            if args.pair:
                shutil.copy(built, args.out)
            (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n", "utf-8")
        print(json.dumps(report))


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    main()
