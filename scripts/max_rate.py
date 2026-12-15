"""Sends one file with `--max-rate` between two homes on this computer, and prints the average rate.

    python scripts/max_rate.py PEERDROP_BINARY [--rate 1M] [--seconds 60]

The file is as large as the rate times the seconds. docs/benchmarks/scheduling.md has the results.
It fails unless the file arrived, with no timeout, at between 90 % and 101 % of the rate.
"""

import argparse
import json
import os
import pathlib
import subprocess
import tempfile
import time

UNITS = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30}


def main():
    ask = argparse.ArgumentParser()
    ask.add_argument("peerdrop")
    ask.add_argument("--rate", default="1M")
    ask.add_argument("--seconds", type=int, default=60)
    args = ask.parse_args()
    rate = int(args.rate[:-1]) * UNITS[args.rate[-1].upper()]
    with tempfile.TemporaryDirectory() as work:
        work = pathlib.Path(work)
        size = rate * args.seconds
        (work / "big.bin").write_bytes(bytes(range(256)) * (size // 256))

        def run(home, *more, **kw):
            env = os.environ | {"PEERDROP_HOME": str(work / home)}
            return subprocess.Popen([args.peerdrop, *more], cwd=work, env=env, stdout=subprocess.PIPE, text=True, **kw)

        serve = run("there", "serve", "--local")
        try:
            ready = json.loads(serve.stdout.readline())
            assert ready.get("event") == "ready", ready.get("reason")
            # The link file holds a secret: only the program reads it.
            made = run("there", "token", "create", "--into", "inbox", "--expires", "1h", "--link-file", "inbox.secret")
            assert json.loads(made.communicate()[0])["ok"]
            start = time.monotonic()
            send = run("here", "send", "big.bin", "--to", "inbox.secret", "--local", "--max-rate", args.rate)
            reply = json.loads(send.communicate()[0])
            took = time.monotonic() - start
        finally:
            serve.kill()
            serve.wait()
        average = size / took
        print(f"{size} bytes in {took:.1f} s: {average / rate:.1%} of {args.rate}/s, state {reply.get('state')}")
        assert reply.get("state") == "arrived", reply.get("reason")
        assert 0.9 * rate <= average <= 1.01 * rate


if __name__ == "__main__":
    main()
