"""bridge.py - Two separate, explicitly selected transfers through a temporary inbox. Generated files only.

sh interop/studies/isolated.sh bridge localsend "$LOCALSEND" "$CLI"
sh interop/studies/isolated.sh bridge sendme "$SENDME" "$CLI"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from handoff import trial
from lab import certificate, check_lab, context


def local_send():
    import localsend as ls

    _, remote = certificate(Path(".config/localsend-cli"), "ec")
    key, local = certificate(Path("fixture"), "ec")
    own, app = ls.info(local), ls.info(remote)

    # LocalSend -> lab -> PeerDrop. Use only the authenticated upload body at a locally chosen path.
    with TemporaryDirectory(dir=".") as staging:
        source = Path(staging) / ls.FILE
        data = ls.from_app(context(True, key, remote), own, app, 200)
        assert data == ls.PAYLOAD
        with source.open("xb") as out:
            out.write(data)
        assert trial("from-localsend", True, source, ls.PAYLOAD)
        # A different native recipient declines. LocalSend's earlier 200 cannot answer for it.
        assert trial("native-decline", False, source, ls.PAYLOAD) is None

    # PeerDrop -> lab -> LocalSend. Only the first recipient has a native saved receipt.
    origin = Path("source")
    origin.mkdir()
    source = origin / ls.FILE
    source.write_bytes(ls.PAYLOAD)
    staged = trial("to-localsend", True, source, ls.PAYLOAD)
    assert staged
    ls.upload(context(False, key, remote), own, app, "match", staged.read_bytes())
    ls.upload(context(False, key, remote), own, app, "declined", staged.read_bytes())
    print("LocalSend both ways verified, separate declines checked")


def both_sendme():
    import sendme

    asyncio.run(asyncio.wait_for(sendme.run(), timeout=15))
    # Each selected file gets a fresh offer. No collection-level receipt or path passthrough.
    for number, (name, expected) in enumerate((sendme.SINGLE | sendme.TREE).items()):
        source = Path("out") / name
        assert source.read_bytes() == expected
        assert trial(f"from-sendme-{number}", True, source, expected)
    print("sendme to PeerDrop verified, 3 files in separate offers")

    # PeerDrop -> lab -> sendme. The native receipt ends at the adapter's inbox.
    origin = Path("source")
    origin.mkdir()
    (origin / "sample.bin").write_bytes(sendme.SINGLE["sample.bin"])
    staged = trial("to-sendme", True, origin / "sample.bin", sendme.SINGLE["sample.bin"])
    assert staged
    app = sendme.to_app({"sample.bin": staged.read_bytes()}, "from-peerdrop")
    asyncio.run(asyncio.wait_for(app, timeout=60))
    print("sendme both ways verified, separate offers checked")


if __name__ == "__main__":
    mode = os.environ["BRIDGE"]
    check_lab(mode, bridge=True)
    {"localsend": local_send, "sendme": both_sendme}[mode]()
