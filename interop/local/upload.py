"""upload.py - Independent fixture for one outbound file. No network, PeerDrop imports or checkout.

python -I interop/local/trials.py
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from hashlib import sha256
import json
import os

request = json.loads(sys.stdin.buffer.readline(1025))
if request["v"] != 1 or request["op"] != "upload":
    raise SystemExit(2)
(item,) = request["items"]
with os.fdopen(item["fd"], "rb") as stream:
    data = stream.read(item["size"] + 1)
expected = bytes(range(256)) * 65
if item["slot"] != 0 or len(data) != item["size"] or sha256(data).digest() != sha256(expected).digest():
    raise SystemExit(2)
print('{"v":1,"state":"acknowledged"}')
