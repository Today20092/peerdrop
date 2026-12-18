"""Check a local Android fetch and return with the test APK. See README.md."""

import argparse
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path


def stage(remote: list[str], link: Path) -> None:
    """Stream the link straight into private app storage. Never log its contents."""
    name = "files/" + link.name
    with link.open("rb") as source:
        subprocess.run([*remote, "dd", "of=" + name], stdin=source, capture_output=True, timeout=15, check=True)
    subprocess.run([*remote, "chmod", "600", name], check=True)
    size = int(subprocess.check_output([*remote, "stat", "-c", "%s", name]))
    if not size or size != link.stat().st_size:
        raise RuntimeError("incomplete link copy")


def roundtrip(peer: Path, serial: str, root: Path) -> None:
    remote = ["adb", "-s", serial, "shell", "-T", "run-as", "io.peerdrop.trial"]
    subprocess.run([*remote, "mkdir", "-p", "files"], check=True)
    if subprocess.check_output([*remote, "ls", "-A", "files"]).strip():
        raise RuntimeError("use a fresh, unopened install of the test APK")

    fixture = b'{"job":"export","part":71}\n' * 200_000
    fixture = fixture[: 4 << 20] + hashlib.shake_256(b"PeerDrop Android trial").digest(4 << 20)
    (root / "fixture.bin").write_bytes(fixture)
    cli = [str(peer), "--home", str(root / "home")]
    serve = [*cli, "serve", "--local", "--timeout", "5m", "--experimental-compress"]
    with subprocess.Popen(serve, cwd=root, stdout=subprocess.PIPE, text=True) as server:
        try:
            assert server.stdout
            if json.loads(server.stdout.readline()).get("event") != "ready":
                raise RuntimeError("the test peer could not start")
            grants = [("fetch.link", "--share", "fixture.bin"), ("return.link", "--into", "returned")]
            for name, access, where in grants:
                create = [*cli, "token", "create", access, where, "--uses", "1", "--expires", "10m"]
                create += ["--max-total-bytes", str(len(fixture)), "--link-file", name]
                subprocess.run(create, cwd=root, stdout=subprocess.DEVNULL, check=True)
                stage(remote, root / name)
            print("Open PeerDrop trial on the selected Android device within five minutes.", flush=True)
            for line in server.stdout:
                reply = json.loads(line)
                event = reply.get("event")
                if event not in ("shared", "received"):
                    continue
                if reply.get("state") != "arrived":
                    raise RuntimeError(f"{event} failed with {reply.get('reason')}")
                if event == "received":
                    if (root / "returned" / "fixture.bin").read_bytes() != fixture:
                        raise RuntimeError("returned bytes differ")
                    print(f"Verified {len(fixture)} bytes each way.")
                    return
            raise RuntimeError("no return transfer")
        finally:
            if server.poll() is None:
                server.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peer", type=Path, help="path to the host peerdrop executable")
    parser.add_argument("serial", help="serial of the Android test device")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="peerdrop-android-") as folder:
        roundtrip(args.peer.resolve(strict=True), args.serial, Path(folder))
