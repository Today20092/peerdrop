"""installed_localsend.py - A single generated upload to a real isolated LocalSend receiver.

sh interop/studies/isolated.sh installed localsend "$LOCALSEND" "$CLI"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from contextlib import redirect_stdout
import json
import os
from pathlib import Path

sys.path.insert(0, "/study")
from lab import certificate, check_lab, context
import localsend

os.chdir("/tmp/lab")
os.environ.update(HOME="/tmp/lab", PATH="/usr/bin:/bin", LC_ALL="C.UTF-8", TOKIO_WORKER_THREADS="1")
check_lab("localsend")
destination = Path("second" if Path("first").exists() else "first")
destination.mkdir()
os.chdir(destination)
os.environ["HOME"] = str(Path.cwd())
request = json.loads(sys.stdin.buffer.readline(1025))
assert request["op"] == "upload" and request["v"] == 1
(item,) = request["items"]
assert item["slot"] == 0 and item["size"] == len(localsend.PAYLOAD)
with os.fdopen(item["fd"], "rb") as stream:
    data = stream.read(item["size"] + 1)
assert data == localsend.PAYLOAD
_, remote = certificate(Path(".config/localsend-cli"), "ec")
key, local = certificate(Path("fixture"), "ec")
with open(os.devnull, "w") as sink, redirect_stdout(sink):
    localsend.upload(context(False, key, remote), localsend.info(local), localsend.info(remote), "match", data)
print('{"v":1,"state":"acknowledged"}')
