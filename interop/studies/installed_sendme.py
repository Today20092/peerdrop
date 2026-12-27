"""Fetch the two known HashSeq children into host-selected streams."""

import asyncio
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, "/study")
sys.path.insert(1, "/packages")
from lab import check_lab
import sendme
from iroh import iroh_ffi as iroh


async def collect():
    iroh.uniffi_set_default_event_loop(asyncio.get_running_loop())  # ty: ignore[invalid-argument-type]
    endpoint = await iroh.Endpoint.bind(
        iroh.EndpointOptions(
            preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0"
        )
    )
    try:
        for name, data in sendme.TREE.items():
            path = Path(name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        return await sendme.fetch(endpoint, "bundle", sendme.TREE)
    finally:
        await endpoint.close()


os.chdir("/tmp/lab")
os.environ.update(HOME="/tmp/lab", PATH="/usr/bin:/bin", TOKIO_WORKER_THREADS="1", RAYON_NUM_THREADS="1")
check_lab("sendme")
source = Path("second" if Path("first").exists() else "first")
source.mkdir()
os.chdir(source)
os.environ["HOME"] = str(Path.cwd())
request = json.loads(sys.stdin.buffer.readline(1025))
assert request["op"] == "fetch" and request["v"] == 1
items = request["items"]
assert [item["slot"] for item in items] == [0, 1]
files = asyncio.run(collect())
assert files == sendme.TREE
for item, name in zip(items, sendme.TREE, strict=True):
    assert item["size"] == len(files[name])
    with os.fdopen(item["fd"], "wb") as output:
        output.write(files[name])
print('{"v":1,"state":"received"}')
