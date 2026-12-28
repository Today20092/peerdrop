"""fetch.py - Independent fixture for two inbound items, in reverse arrival order. No network.

python -I interop/local/trials.py
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import json
import os


def item_fd(item):
    """A descriptor for this item. Windows passes a handle in its place."""
    if sys.platform == "win32":
        import msvcrt

        return msvcrt.open_osfhandle(item["handle"], 0)
    return item["fd"]


request = json.loads(sys.stdin.buffer.readline(1025))
if request["v"] != 1 or request["op"] != "fetch":
    raise SystemExit(2)
parts = (b"first", bytes(range(256)) * 4)
for item in reversed(request["items"]):
    part = parts[item["slot"]]
    if item["size"] != len(part):
        raise SystemExit(2)
    with os.fdopen(item_fd(item), "wb") as stream:
        stream.write(part)
print('{"v":1,"state":"received"}')
