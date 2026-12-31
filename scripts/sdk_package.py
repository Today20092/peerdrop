"""Build the crate as a registry would hand it out, and a separate program on it.

    python scripts/sdk_package.py            # needs cargo and Python 3.12
    python scripts/sdk_package.py --pair     # also install a wheel with uv and exchange files
    python scripts/sdk_package.py --node CLI # include Node and Bun clients of this peerdrop executable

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
    done = subprocess.run(["cargo", *rest], cwd=cwd, **more)
    if done.returncode:  # What a caller captured would be lost with an exception.
        sys.exit(f"cargo {rest[0]} failed with code {done.returncode}\n{done.stderr or ''}")
    return done


def pack(source, target):
    """The `.crate` file of the library, from the workspace at `source`."""
    package = ["package", "--locked", "--no-verify", "--allow-dirty", "-p", "peerdrop", "--target-dir", target]
    cargo(*package, cwd=source, stderr=subprocess.PIPE, encoding="utf-8", errors="replace")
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


def paired(room, built):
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
    return [python, "-I", example]


def exchange(room, command, *args, env=None):
    result = subprocess.run([*command, *args], cwd=room, env=env, check=True, stdout=subprocess.PIPE)
    data = json.loads(result.stdout)
    project = tomllib.loads((PYTHON / "pyproject.toml").read_text("utf-8"))["project"]
    if data["version"] != project["version"]:
        sys.exit("the installed version differs from the project")
    return data


def archive(path):
    with path.open("rb") as stream:
        return {"bytes": path.stat().st_size, "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def node_package(room, version):
    """Typecheck and pack a dependency-free ESM library. Install only its archive."""
    source = ROOT / "interop/node"
    package, app = room / "node", room / "app"
    package.mkdir()
    app.mkdir()
    pnpm = shutil.which("pnpm")
    if not pnpm:
        sys.exit("install pnpm and the locked site tools first")

    def run(cwd, *args):
        subprocess.run([pnpm, *args], cwd=cwd, check=True, stdout=sys.stderr)

    run(
        ROOT / "site",
        "exec",
        "tsrs",
        "--ignoreConfig",
        "--strict",
        "--skipLibCheck",
        "--target",
        "es2022",
        "--module",
        "esnext",
        "--declaration",
        "--typeRoots",
        "node_modules/.pnpm/node_modules/@types",
        "--types",
        "node",
        "--outDir",
        package,
        source / "index.ts",
    )
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copy(ROOT / name, package)
    manifest = {
        "name": "peerdrop-local",
        "version": version,
        "type": "module",
        "private": True,
        "exports": "./index.js",
        "types": "./index.d.ts",
        "engines": {"node": ">=22"},
        "license": "MIT OR Apache-2.0",
    }
    (package / "package.json").write_text(json.dumps(manifest), "utf-8")
    run(package, "pack", "--pack-destination", app)
    [packed] = app.glob("*.tgz")
    install = {"private": True, "dependencies": {manifest["name"]: "file:./" + packed.name}}
    (app / "package.json").write_text(json.dumps(install), "utf-8")
    run(app, "install", "--ignore-scripts", "--offline")
    installed = (app / "node_modules" / manifest["name"]).resolve()
    if not installed.is_relative_to(app) or json.loads((installed / "package.json").read_text("utf-8")) != manifest:
        sys.exit("unexpected JavaScript installation")
    for name in ("index.js", "index.d.ts", "LICENSE-MIT", "LICENSE-APACHE"):
        if archive(installed / name) != archive(package / name):
            sys.exit("JavaScript installation differs from the build")
    shutil.copy(source / "swap.mjs", app)
    return packed


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--pair", action="store_true", help="also install and exercise the Python wheel")
    parser.add_argument(
        "--node", type=pathlib.Path, metavar="CLI", help="also run Node and Bun through this executable"
    )
    parser.add_argument("--out", type=pathlib.Path, help="keep the tested archives and checksums in a new folder")
    args = parser.parse_args()
    if args.out and args.out.exists():
        parser.error("output folder already exists")
    if args.node:
        if not args.node.is_file():
            parser.error("expected the path to the PeerDrop executable")
        for tool in ("node", "bun", "pnpm"):
            if not shutil.which(tool):
                parser.error(f"install {tool} to test the JavaScript package")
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
            **archive(crate),
            **{key: about[key] for key in ("version", "license", "rust-version")},
            "rustc": rustc.splitlines()[0],
            "target": host and host[1],
            "system": f"{platform.system()} {platform.release()}",
            "example": "examples/swap.rs",
        }
        packages = [crate]
        if args.pair or args.node:
            binary = target / "debug" / ("sdk-consumer.exe" if os.name == "nt" else "sdk-consumer")
            built = wheel(room)
            packages.append(built)
            peer = paired(room, built)
            report["python"] = {
                **exchange(room, peer, binary.resolve()),
                "runtime": platform.python_version(),
                "wheel": built.name,
                **archive(built),
            }
        if args.node:
            cli = args.node.resolve(strict=True)
            packed = node_package(room, about["version"])
            packages.append(packed)
            report["javascript"] = {
                "package": packed.name,
                **archive(packed),
                "cli": archive(cli)["sha256"],
                "version": about["version"],
                "example": "swap.mjs",
            }
            for runtime in ("node", "bun"):
                env = os.environ | {"PEERDROP_CLI": str(cli), "PEERDROP_HOME": str(room / runtime / "home")}
                env.pop("NODE_PATH", None)
                data = exchange(packed.parent, peer, runtime, "swap.mjs", env=env)
                report["javascript"][runtime] = data | {
                    "runtime": subprocess.check_output([runtime, "--version"], text=True).strip()
                }
        if args.out:
            args.out.mkdir(parents=True)
            for package in packages:
                shutil.copy(package, args.out)
            (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n", "utf-8")
        print(json.dumps(report))


if __name__ == "__main__":
    main()
