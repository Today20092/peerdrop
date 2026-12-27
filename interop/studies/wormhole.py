"""wormhole.py - Drive two Wormhole tools through the unchanged app inside isolated.sh.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole "$lab/wormhole-rs"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from contextlib import contextmanager
from hashlib import sha256
import json
from pathlib import Path
from subprocess import DEVNULL
import time
from datetime import datetime, timezone

from lab import child
from wormhole_helper import check, CLIENT, FOLDER, SAMPLE, verify

sys.path.insert(0, "/interop/local")
import trials


@contextmanager
def service(name, port):
    args = ("-B", "/twist", name, f"--port=tcp:{port}:interface=127.0.0.1")
    with child(*args, program=sys.executable, stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL) as process:
        for _ in range(200):
            if process.poll() is not None:
                raise RuntimeError("service stopped")
            rows = Path("/proc/net/tcp").read_text().splitlines()[1:]
            if any(row.split()[1].endswith(f":{port:04X}") and row.split()[3] == "0A" for row in rows):
                yield
                return
            time.sleep(0.02)
        raise TimeoutError


def run():
    check()
    editor = Path.cwd() / "editor.py"
    editor.write_bytes(trials.APP.read_bytes())
    before = sha256(editor.read_bytes()).hexdigest()
    host = Path("/interop/local/adapter.py")
    initial_host = sha256(host.read_bytes()).hexdigest()
    results = []
    packages = {}
    with service("wormhole-mailbox", 4000), service("transitrelay", 4001):
        for direction in ("upload", "fetch"):
            manifest = {
                "v": 1,
                "version": "trial-1",
                "operation": direction,
                "protocol": "magic-wormhole-classic",
                "release": "0.25.0",
                "target": "rust-0.8.1",
                "route": "loopback-relay",
                "identity": "code-holder",
                "evidence": "foreign-ack" if direction == "upload" else "checked-bytes",
            }
            program = Path("/study/wormhole_helper.py").read_bytes()
            package = trials.install(Path("helper"), manifest, program)
            packages[direction] = package.pin
            required = trials.policy(manifest)
            selection = (editor, [package], package.pin)
            cases = ["unsupported", "no-consent", "cancel", "decline", "file", "folder", "lost"]
            if direction == "fetch":
                cases.extend(["corrupt", "missing-ack"])
            cases.append("removed")
            for case in cases:
                root = Path(direction + "-" + case)
                Path("case").write_text(case, "ascii")
                data = FOLDER if case == "folder" else SAMPLE
                # A folder upload is one selected stream with known slot boundaries.
                parts = tuple(data.values())
                upload = direction == "upload"
                items = [trials.item(b"".join(parts), True)] if upload else [trials.item(d) for d in parts]
                route = dict(required, route="direct") if case == "unsupported" else required
                if case == "removed":
                    (package.folder / "helper.py").unlink()
                    assert not trials.adapter.catalog([package])
                result = trials.external(*selection, route, items, consent=case != "no-consent", timeout=25)
                stopped = {"unsupported": "unsupported", "no-consent": "declined", "removed": "unavailable"}
                if case in stopped:
                    assert not root.exists() and result == (stopped[case], ())
                elif case == "cancel":
                    assert (root / "stopped").is_file() and result == ("cancelled", ())
                elif case == "decline":
                    assert not list((root / "destination").iterdir()) and result == ("declined", ())
                else:
                    kind, _ = verify(root / "destination", data, upload)
                    assert (root / "completed").is_file()
                    if case in ("lost", "corrupt", "missing-ack"):
                        assert result == ("unconfirmed", ())
                    else:
                        assert result == (("acknowledged", ()) if upload else ("received", parts))
                row = {"direction": direction, "case": case, "outcome": result[0]}
                if case in ("file", "folder"):
                    row.update(container=kind, verified_bytes=[len(part) for part in parts])
                results.append(row)
    assert sha256(editor.read_bytes()).hexdigest() == before and len(results) == 18
    assert sha256(host.read_bytes()).hexdigest() == initial_host
    report = {
        "format": "peerdrop-wormhole-study/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "linux-loopback-relay",
        "python": sys.version.split()[0],
        "requirements_sha256": sha256(Path("/study/wormhole-requirements.txt").read_bytes()).hexdigest(),
        "rust_release": "0.8.1",
        "rust_sha256": CLIENT,
        "host_sha256": before,
        "adapter_host_sha256": initial_host,
        "driver_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "package_sha256": packages,
        "observations": results,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    run()
