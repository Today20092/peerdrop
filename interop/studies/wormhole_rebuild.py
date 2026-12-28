"""wormhole_rebuild.py - Send a folder between two Wormhole programs and rebuild it, inside isolated.sh.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole_rebuild "$lab/wormhole-rs"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path

from wormhole import service
from wormhole_folder import rebuild
from wormhole_helper import check, CLIENT, exchange

DATA = {"bundle/a": b"first", "bundle/sub/b.bin": bytes(range(256)) * 1024, "bundle/sub/é م": b"named"}
LIMITS = dict(max_bytes=1_000_000, max_entries=20)


def refuses(archive, kind, folder, **options):
    """Whether the rebuild raised and left nothing behind."""
    folder.mkdir()
    try:
        rebuild(archive, kind, folder, "bundle", **LIMITS, **options)
    except Exception:
        return not list(folder.iterdir())
    return False


def trial(to):
    to_rust = to == "rust"
    kind = "zip" if to_rust else "tar"
    root = Path(to)
    (root / "source/bundle/empty").mkdir(parents=True)
    received = exchange(root, DATA, to_rust) / f"bundle.{kind}"
    (root / "rebuilt").mkdir()
    made = rebuild(received, kind, root / "rebuilt", "bundle", **LIMITS)
    files = {"bundle/" + p.relative_to(made).as_posix(): p.read_bytes() for p in made.rglob("*") if p.is_file()}
    assert files == DATA and list(made.parent.iterdir()) == [made]
    # What a stopped transfer can leave: the start of the archive under its final name.
    whole, cut = received.read_bytes(), root / "cut"
    refused = 0
    for eighth in range(1, 8):
        cut.write_bytes(whole[: len(whole) * eighth // 8])
        refused += refuses(cut, kind, root / f"cut-{eighth}")
    # A stop after the first piece of the big file.
    asked = iter([False] * 3)
    stopped = refuses(received, kind, root / "stop", stopped=lambda: next(asked, True))
    return {
        "to": to,
        "container": kind,
        "verified_bytes": [len(part) for part in DATA.values()],
        "empty_folder_kept": (made / "empty").is_dir(),
        "cut_archives_refused": refused,
        "stop_left_nothing": stopped,
    }


def run():
    check()
    with service("wormhole-mailbox", 4000), service("transitrelay", 4001):
        rows = [trial(to) for to in ("rust", "python")]
    report = {
        "format": "peerdrop-wormhole-folder/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "linux-loopback-relay",
        "python": sys.version.split()[0],
        "python_release": "0.25.0",
        "rust_release": "0.8.1",
        "rust_sha256": CLIENT,
        "driver_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "module_sha256": sha256(Path("/study/wormhole_folder.py").read_bytes()).hexdigest(),
        "observations": rows,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    run()
