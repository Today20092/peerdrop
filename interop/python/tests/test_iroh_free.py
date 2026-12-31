"""What Python does on the threads of iroh (#441)."""

import subprocess
import sys

PROGRAM = """
import asyncio, gc, threading
from iroh import iroh_ffi as iroh
from peerdrop_py import peer

gc.disable()  # only where this program says so
garbage, collected = [], []


async def quiet(work):
    try:
        await work
    except iroh.IrohError:
        pass


async def main():
    loop = asyncio.get_running_loop()
    real = loop.call_soon_threadsafe

    def on_a_thread_of_iroh(*args, **kw):
        if garbage and isinstance(threading.current_thread(), threading._DummyThread):
            garbage.pop()
            collected.append(gc.collect())
        return real(*args, **kw)

    loop.call_soon_threadsafe = on_a_thread_of_iroh

    def options():
        return iroh.EndpointOptions(
            preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0", alpns=[b"x"]
        )

    a, b = await iroh.Endpoint.bind(options()), await iroh.Endpoint.bind(options())
    for _ in range(5):
        dialled = asyncio.create_task(a.connect(b.addr(), b"x"))
        theirs = await (await (await b.accept_next()).accept()).connect()
        ours = await dialled
        waiting = [asyncio.create_task(quiet((await ours.open_bi()).recv().read(1))) for _ in range(4)]
        for _ in range(4):
            cycle = [(await ours.open_bi()).send()]
            cycle.append(cycle)
            garbage.append(cycle)
        del cycle
        await asyncio.sleep(0.02)
        theirs.close(0, b"")  # wakes each of `waiting` with the lock held
        await asyncio.gather(*waiting)
        garbage.clear()
        gc.collect()
    assert collected, "nothing was collected on a thread of iroh"
    await asyncio.gather(a.close(), b.close())
    while not peer._to_free.empty():
        await asyncio.sleep(0.01)
    print("done")


asyncio.run(main())
"""


def test_a_stream_collected_on_a_thread_of_iroh_does_not_stop_the_program():
    # A program of its own: with the fault it stops for good, whatever limit it has inside.
    ran = subprocess.run([sys.executable, "-c", PROGRAM], capture_output=True, text=True, timeout=30)
    assert (ran.returncode, ran.stdout) == (0, "done\n"), ran.stderr
