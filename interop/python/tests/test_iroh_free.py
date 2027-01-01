"""Python frees the objects of iroh where no lock is held (#441)."""

import subprocess
import sys
import threading
from pathlib import Path

import pytest
from iroh import iroh_ffi as iroh

from peerdrop_py import peer

SHARED = """
import asyncio, gc, threading, time
from iroh import iroh_ffi as iroh
from peerdrop_py import peer

gc.disable()  # only where this program says so
garbage, collected = [], []


async def quiet(work):
    try:
        await work
    except iroh.IrohError:
        pass


def options():
    return iroh.EndpointOptions(
        preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0", alpns=[b"x"]
    )


async def connected(a, b):
    dialled = asyncio.create_task(a.connect(b.addr(), b"x"))
    theirs = await (await (await b.accept_next()).accept()).connect()
    return await dialled, theirs
"""

ON_A_THREAD_OF_IROH = """
async def main():
    loop = asyncio.get_running_loop()
    real = loop.call_soon_threadsafe

    def on_a_thread_of_iroh(*args, **kw):
        if garbage and isinstance(threading.current_thread(), threading._DummyThread):
            garbage.pop()
            collected.append(gc.collect())
        return real(*args, **kw)

    loop.call_soon_threadsafe = on_a_thread_of_iroh

    a, b = await iroh.Endpoint.bind(options()), await iroh.Endpoint.bind(options())
    for _ in range(5):
        ours, theirs = await connected(a, b)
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


WITH_THE_MAP_LOCKED = """
class CollectsInside:
    def __init__(self):
        self.lock = threading.Lock()

    def __enter__(self):
        self.lock.acquire()
        if garbage and threading.current_thread() is threading.main_thread():
            time.sleep(0.1)  # a thread of iroh now waits for this lock, with the connection locked
            garbage.clear()
            collected.append(gc.collect())

    def __exit__(self, *_):
        self.lock.release()


async def main():
    a, b = await iroh.Endpoint.bind(options()), await iroh.Endpoint.bind(options())
    ours, theirs = await connected(a, b)
    waiting = [asyncio.create_task(quiet((await ours.open_bi()).recv().read(1))) for _ in range(4)]
    last = (await ours.open_bi()).recv()
    cycle = [(await ours.open_bi()).send()]
    cycle.append(cycle)
    await asyncio.sleep(0.02)
    iroh._UniffiContinuationHandleMap._lock = CollectsInside()
    garbage.append(cycle)
    del cycle
    theirs.close(0, b"")
    await quiet(last.read(1))
    await asyncio.gather(*waiting)
    assert collected, "nothing was collected with the map locked"
    await asyncio.gather(a.close(), b.close())
    print("done")


asyncio.run(main())
"""


AT_THE_END = """
import os


async def main():
    a, b = await iroh.Endpoint.bind(options()), await iroh.Endpoint.bind(options())
    kept = await connected(a, b)
    await asyncio.to_thread(peer._hold_iroh)  # it starts a loop of its own
    # Only the thread of iroh can make a connection, and tell Python so.
    done, _ = await asyncio.wait([asyncio.create_task(connected(a, b))], timeout=1)
    print("reached" if done else "done", flush=True)
    os._exit(0)  # iroh is held, so nothing here can be freed


asyncio.run(main())
"""


# Each makes one step of the hold slow or useless, as a busy machine does at times (#605).
A_SLOW_FREE = """
peer._to_free.put((lambda _: time.sleep(1.5), None))
"""

CLOSES_DONE_AT_ONCE = """
poll, at_once = iroh._UniffiLib.ffi_iroh_ffi_rust_future_poll_void, [None] * 20


def done(future, callback, number):
    if at_once and callback is not iroh._uniffi_continuation_callback:
        at_once.pop()
        callback(number, iroh._UNIFFI_RUST_FUTURE_POLL_READY)
    else:
        poll(future, callback, number)


iroh._UniffiLib.ffi_iroh_ffi_rust_future_poll_void = done
"""

A_STUCK_IROH = """
import os

bound, stuck = [], threading.Event()
peer.HOLD = 0.5


async def main():
    loop = asyncio.get_running_loop()
    real = loop.call_soon_threadsafe

    def on_a_thread_of_iroh(*args, **kw):
        if bound and isinstance(threading.current_thread(), threading._DummyThread):
            stuck.set()
            time.sleep(1e9)
        return real(*args, **kw)

    loop.call_soon_threadsafe = on_a_thread_of_iroh
    bound.extend([await iroh.Endpoint.bind(options()), await iroh.Endpoint.bind(options())])
    await connected(*bound)  # the work of iroh's one thread, where a bind has helpers too


threading.Thread(target=asyncio.run, args=[main()], daemon=True).start()
assert stuck.wait(10)
peer._hold_iroh()
print("done", flush=True)
os._exit(0)
"""


CLOSES_AT_EXIT = """
import atexit


def close():
    async def closed():
        done, _ = await asyncio.wait([asyncio.create_task(kept[0].close())], timeout=1)
        print("closed" if done else "held", flush=True)
        os._exit(0)  # a held close does not end

    asyncio.run(closed())


atexit.register(close)  # before the import of peer, so it runs after the hold
import os
"""

AN_ENDPOINT = """
kept = []


async def main():
    kept.append(await iroh.Endpoint.bind(options()))


asyncio.run(main())
"""


@pytest.mark.parametrize("program", [ON_A_THREAD_OF_IROH, WITH_THE_MAP_LOCKED], ids=["iroh_thread", "map_locked"])
def test_a_collected_stream_does_not_stop_the_program(program):
    # A program of its own: with the fault it stops for good, whatever limit it has inside.
    command, here = [sys.executable, "-c", SHARED + program], Path(__file__).parents[1]
    ran = subprocess.run(command, cwd=here, capture_output=True, text=True, timeout=30)
    assert (ran.returncode, ran.stdout) == (0, "done\n"), ran.stderr


def test_a_free_that_fails_does_not_end_the_others(capsys):
    freed = threading.Event()

    def fails(_):
        raise iroh.InternalError("a panic of iroh")

    peer._to_free.put((fails, None))
    peer._to_free.put((lambda _: freed.set(), None))
    assert freed.wait(10)
    assert "a panic of iroh" in capsys.readouterr().err


@pytest.mark.parametrize(
    "cause",
    ["", A_SLOW_FREE, CLOSES_DONE_AT_ONCE],
    ids=["usual", "slow_free", "closes_done_at_once"],
)
def test_no_thread_of_iroh_calls_python_at_its_end(cause):
    """Before 3.13.8 such a call aborts the program (#447). This shows the hold on every version."""
    command, here = [sys.executable, "-c", SHARED + cause + AT_THE_END], Path(__file__).parents[1]
    ran = subprocess.run(command, cwd=here, capture_output=True, text=True, timeout=30)
    assert (ran.returncode, ran.stdout, ran.stderr) == (0, "done\n", "")


def test_a_stuck_iroh_does_not_keep_the_program_and_is_told():
    command, here = [sys.executable, "-c", SHARED + A_STUCK_IROH], Path(__file__).parents[1]
    ran = subprocess.run(command, cwd=here, capture_output=True, text=True, timeout=30)
    assert (ran.returncode, ran.stdout) == (0, "done\n"), ran.stderr
    assert "in _hold_iroh" in ran.stderr  # the traceback names the step


def test_only_a_python_that_would_abort_holds_iroh_at_exit():
    """A held iroh answers no handler that comes later, so a Python without the fault goes without."""
    command, here = [sys.executable, "-c", CLOSES_AT_EXIT + SHARED + AN_ENDPOINT], Path(__file__).parents[1]
    ran = subprocess.run(command, cwd=here, capture_output=True, text=True, timeout=30)
    held = sys.version_info < (3, 13, 8) and sys.platform != "win32"
    assert (ran.returncode, ran.stdout) == (0, "held\n" if held else "closed\n"), ran.stderr
