"""Independent fixture for two inbound items, in reverse arrival order. No network."""

import json
import os
import sys

request = json.loads(sys.stdin.buffer.readline(1025))
if request["v"] != 1 or request["op"] != "fetch":
    raise SystemExit(2)
parts = (b"first", bytes(range(256)) * 4)
for item in reversed(request["items"]):
    part = parts[item["slot"]]
    if item["size"] != len(part):
        raise SystemExit(2)
    with os.fdopen(item["fd"], "wb") as stream:
        stream.write(part)
print('{"v":1,"state":"received"}')
