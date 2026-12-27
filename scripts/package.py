"""Build the release archive for this system, with its checksum, and try it as a new user would.

    python scripts/package.py            # needs cargo and Python 3.12
    python scripts/package.py --twice    # also build it again elsewhere, and compare every byte

Writes peerdrop-VERSION-SYSTEM.zip (Windows) or .tar.gz, and the same name with .sha256, to `dist`.
It publishes nothing.
"""

import argparse
import filecmp
import gzip
import hashlib
import io
import json
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL = ROOT / "crates" / "peerdrop-cli" / "skill" / "SKILL.md"
GUIDE = ROOT / "docs" / "commands.md"
# The parts of the guide that take a new user from nothing to files on both sides.
QUICKSTART = ["Send files to a program", "Share files for a program to fetch", "Ask for help"]


def ask(*command, cwd=ROOT):
    return subprocess.run(command, cwd=cwd, text=True, capture_output=True, check=True).stdout.strip()


def build(source, target, system):
    """The program, with nothing in it that depends on where it was built."""
    cargo = pathlib.Path(os.environ.get("CARGO_HOME") or pathlib.Path.home() / ".cargo")
    # With the `rust-src` component, rustc names the standard library by its place on this disk instead of this.
    library = pathlib.Path(ask("rustc", "--print", "sysroot")) / "lib/rustlib/src/rust"
    found = re.search(r"^commit-hash: (.+)$", ask("rustc", "-vV"), re.M)
    assert found, "rustc -vV names its commit"
    release = found[1]
    # rustc takes the last one that matches, and `target` may be inside `source`.
    places = {library: f"/rustc/{release}", cargo: "/cargo", source: "/peerdrop", target: "/target"}
    flags = [f"--remap-path-prefix={here}={name}" for here, name in places.items()]
    if "windows" in system:
        # Windows itself has no vcruntime140.dll. Without /Brepro the linker writes the time into the file.
        flags += ["-Ctarget-feature=+crt-static", "-Clink-arg=/Brepro"]
    if "apple" in system:
        # The linker makes the UUID of the file from where it is and where its parts were, otherwise. macOS needs one
        # for the permission to use the local network. Cargo takes out the debug notes (-S) anyway, but only later.
        flags += ["-Clink-arg=-Wl,-reproducible", "-Clink-arg=-Wl,-S"]
    env = os.environ | {
        "CARGO_TARGET_DIR": str(target),
        "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags),
        "CARGO_INCREMENTAL": "0",
        "ZERO_AR_DATE": "1",  # Apple's linker keeps the times of object files otherwise.
    }
    command = ["cargo", "build", "--locked", "--release", "-p", "peerdrop-cli", "--target", system]
    if system.endswith("-windows-msvc"):
        # Which codegen unit supplies Rust's panic type information can depend
        # on scheduling. Its position changes the executable even with /Brepro.
        # Use one unit for the command and keep dependencies parallel.
        command += ["--config", "profile.release.package.peerdrop-cli.codegen-units=1"]
    subprocess.run(command, cwd=source, env=env, check=True)
    program = target / system / "release" / ("peerdrop.exe" if "windows" in system else "peerdrop")
    content = program.read_bytes()
    for place in {str(source), str(target), str(cargo), str(pathlib.Path.home())}:
        if place.encode() in content:
            sys.exit(f"{program} holds {place}: it says who built it, and another computer builds another file")
    return program


def pack(program, system, version, when, into):
    """The archive, and its checksum beside it. `when` is the time that its files get."""
    windows = "windows" in system
    top = f"peerdrop-{version}-{system}"
    files = {name: (ROOT / name, 0o644) for name in ["LICENSE-APACHE", "LICENSE-MIT"]}
    files |= {"SKILL.md": (SKILL, 0o644), "peerdrop.exe" if windows else "peerdrop": (program, 0o755)}
    into.mkdir(parents=True, exist_ok=True)
    archive = into / f"{top}{'.zip' if windows else '.tar.gz'}"
    if windows:
        with zipfile.ZipFile(archive, "w") as out:
            for name, (path, _) in files.items():
                info = zipfile.ZipInfo(f"{top}/{name}", time.gmtime(when)[:6])
                info.create_system = 0  # It is the system that packs, otherwise.
                info.compress_type = zipfile.ZIP_DEFLATED
                out.writestr(info, path.read_bytes())
    else:
        with (
            open(archive, "wb") as raw,
            gzip.GzipFile("", "wb", fileobj=raw, mtime=when) as file,
            tarfile.open(fileobj=file, mode="w") as out,
        ):
            for name, (path, mode) in files.items():
                info = tarfile.TarInfo(f"{top}/{name}")
                info.size, info.mtime, info.mode = path.stat().st_size, when, mode
                out.addfile(info, io.BytesIO(path.read_bytes()))
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    # In bytes: `sha256sum -c` does not take a Windows line end.
    pathlib.Path(f"{archive}.sha256").write_bytes(f"{checksum}  {archive.name}\n".encode())
    return archive


def unpack(archive, into):
    checksum, name = pathlib.Path(f"{archive}.sha256").read_text().split()
    if (name, checksum) != (archive.name, hashlib.sha256(archive.read_bytes()).hexdigest()):
        sys.exit(f"{archive} does not match its checksum")
    safely: dict = {} if archive.suffix == ".zip" else {"filter": "data"}
    shutil.unpack_archive(archive, into, **safely)
    [folder] = into.iterdir()
    return folder


def quickstart():
    """The commands of the guide's quickstart, in its order."""
    parts = re.split(r"^## (.+)$", GUIDE.read_text(encoding="utf-8"), flags=re.M)
    texts = dict(zip(parts[1::2], parts[2::2]))
    blocks = [block for title in QUICKSTART for block in re.findall(r"^```sh\n(.*?)^```", texts[title], re.M | re.S)]
    return [line for block in blocks for line in block.splitlines() if line.startswith("peerdrop ")]


def fill(folder, *names):
    for name in names:
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(os.urandom(300_000))


def same(left, right):
    """Every file in `left` is in `right`, byte for byte."""
    names = [path.relative_to(left) for path in left.rglob("*") if path.is_file()] if left.is_dir() else [""]
    for name in names:
        if not filecmp.cmp(left / name, right / name, shallow=False):
            sys.exit(f"{right / name} is not what was sent")


def smoke(program, skill):
    """Runs the quickstart as two new users: one shares and receives, the other sends and fetches."""
    with tempfile.TemporaryDirectory(prefix="peerdrop-smoke-") as room:
        receiver, sender = (pathlib.Path(room).resolve() / name for name in ["receiver", "sender"])
        fill(receiver, "album/one.jpg", "album/more/two.jpg")
        fill(sender, "report.pdf", "photos/a.jpg", "photos/b/c.jpg", "backup.tar")
        log = receiver / "serve.log"

        def start(user, command, out):
            print(f"{user.name}: {command}", flush=True)
            # A clean user: no settings, an empty home, and no PATH to find anything else on.
            home = {name: str(user) for name in ["HOME", "USERPROFILE"]}
            kept = {name: os.environ[name] for name in ["SYSTEMROOT", "TEMP", "TMP", "TMPDIR"] if name in os.environ}
            words = [str(program), *shlex.split(command)[1:]]
            return subprocess.Popen(words, cwd=user, env=kept | home, stdout=out)

        def run(user, command):
            running = start(user, command, subprocess.PIPE)
            out = running.communicate(timeout=300)[0].decode()
            reply = json.loads(out)
            if running.returncode or not reply["ok"]:
                sys.exit(f"it failed ({running.returncode}): {out}")
            return reply

        def wait(event, count=1):
            for _ in range(300):
                if log.read_text(encoding="utf-8").count(f'"event":"{event}"') >= count:
                    return
                assert serving, "after `peerdrop serve`"
                if serving.poll() is not None:
                    break
                time.sleep(0.1)
            sys.exit(f"`peerdrop serve` did not say {event}: {log.read_text(encoding='utf-8')}")

        serving = None
        try:
            for command in quickstart():
                verb = command.split()[1]
                if verb == "serve":
                    with open(log, "wb") as out:
                        serving = start(receiver, command, out)
                    wait("ready")
                    continue
                reply = run(sender if verb in ("send", "fetch") else receiver, command)
                # A look moves nothing. `same` below finds a second copy.
                right = "previewed" if "--dry-run" in command else "arrived"
                if verb in ("send", "fetch") and reply["state"] != right:
                    sys.exit(f"it did not arrive: {reply}")
                for link in receiver.glob("*.secret"):
                    shutil.copy(link, sender)
                if verb == "doctor":
                    print(json.dumps({key: reply[key] for key in ["program", "network", "problems"]}))
            for name in ["report.pdf", "photos", "backup.tar"]:
                same(sender / name, receiver / "inbox" / name)
            same(receiver / "album", sender / "downloads" / "album")
            wait("received", 2)
            wait("shared", 2)  # the look at it, and the fetch
            run(sender, "peerdrop skill --into skills")
            same(skill, sender / "skills" / "peerdrop" / "SKILL.md")
        finally:
            if serving:
                serving.kill()
                serving.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--into", type=pathlib.Path, default=ROOT / "dist", help="where the archive goes")
    parser.add_argument("--twice", action="store_true", help="build the commit again in another folder, and compare")
    args = parser.parse_args()

    if args.twice and ask("git", "status", "--porcelain"):
        sys.exit("--twice compares a commit, and there are changes that are in none")
    compiler = ask("rustc", "-vV")
    host = re.search(r"^host: (.+)$", compiler, re.M)
    assert host, "rustc -vV names its host"
    system = host[1]
    version = tomllib.loads((ROOT / "crates/peerdrop-cli/Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    when = int(ask("git", "log", "-1", "--format=%ct"))
    commit = ask("git", "rev-parse", "HEAD")
    into = args.into.resolve()
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve() / "package"

    archive = pack(build(ROOT, target, system), system, version, when, into)
    print(pathlib.Path(f"{archive}.sha256").read_text(), end="")
    print(f"{archive.stat().st_size} bytes, commit {commit}\n{compiler}", flush=True)
    with tempfile.TemporaryDirectory(prefix="peerdrop-archive-") as room:
        folder = unpack(archive, pathlib.Path(room) / "new")
        [program] = folder.glob("peerdrop*")
        smoke(program, folder / "SKILL.md")
    print("ok   the archive works from a clean folder", flush=True)

    if args.twice:
        again = target.with_name("package-again")
        shutil.rmtree(again, ignore_errors=True)
        try:
            # The source is in another folder too. Only Cargo's downloads are shared.
            files = subprocess.run(["git", "archive", commit], cwd=ROOT, capture_output=True, check=True).stdout
            with tarfile.open(fileobj=io.BytesIO(files)) as out:
                out.extractall(again / "source", filter="data")
            second = pack(build(again / "source", again / "target", system), system, version, when, again / "dist")
            if not filecmp.cmp(archive, second, shallow=False):
                other = shutil.copy(second, into / f"again-{second.name}")
                sys.exit(f"not reproducible: {other} came from the same commit")
        finally:
            shutil.rmtree(again, ignore_errors=True)
        print("ok   a second build in another folder gave the same bytes")


if __name__ == "__main__":
    main()
