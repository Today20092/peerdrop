# peerdrop-lite

A small [PeerDrop v2](../docs/protocol/peerdrop-v2.md) client in Python. It sends files and folders to a link, and receives them into a folder. It is a baseline peer: the roles `minimal-sender` and `minimal-receiver`, with `"capabilities": []`.

## Install

You need [uv](https://docs.astral.sh/uv/) 0.13 or newer. It gets the rest into `app/.venv`: Python 3.14 (3.13 is the oldest that works), `iroh` 1.2.0, `blake3` 1.0.12 and `psutil` 7.1 or newer. `uv.lock` has the exact versions. From the folder above this one:

```sh
uv sync --project app
```

Tested on Windows 11. The code for Linux and macOS is written and has not been run.

## Run

```sh
uv run --project app peerdrop-lite receive ./inbox
uv run --project app peerdrop-lite send "peerdrop://v2/..." ./photos notes.txt
```

`receive` prints its link and asks before it takes anything; `--yes` takes everything. `send` prints an end for each file, and exits with 0 only if all of them are `saved`. `unconfirmed` means that a file may have arrived.

| You want | Use |
| --- | --- |
| To go on after a cut | `send --delivery ID`, with the ID that the first attempt printed |
| To send the output of a program | `send --stdin --name NAME` |
| To keep a link off the command line | `send @FILE`, with the link in that file |
| A cap for one transfer | `receive --max-bytes N` |
| Another place for the key and the records | `peerdrop-lite --home FOLDER ...` (default `~/.peerdrop-lite`) |

## What it does not do

- **No relay and no lookup.** Both devices have to reach each other directly. A link that has only a relay is refused.
- **Only senders on the local network.** A baseline receiver has no tokens, so it refuses strangers from elsewhere, and a VPN counts as elsewhere (§9.1).
- **No `local_only` for itself.** The iroh binding cannot bind to chosen networks alone or turn off port mapping. The other side may ask for `local_only`.
- **No tokens, `fetch`, pages, pause or ranges.** It stops at a link with a token, and never sends without it.

## Check

```sh
uv run --project app pytest app
uv run --project interop/python python interop/python/kit.py --role minimal-sender --jobs 4 --report app/reports/minimal-sender.json -- uv run --project app python app/adapter.py
uv run --project interop/python python interop/python/kit.py --role minimal-receiver --jobs 4 --report app/reports/minimal-receiver.json -- uv run --project app python app/adapter.py
```

The tests take half a minute, each role about a minute. The last reports are in `reports/`.

## Where things are

| File | Holds |
| --- | --- |
| `adapter.py` | The adapter for the kit |
| `peerdrop_lite/wire.py` | Messages, limits and stream headers |
| `peerdrop_lite/send.py`, `receive.py` | The two sides of a transfer |
| `peerdrop_lite/disk.py`, `names.py` | Safe writing, and names |
| `peerdrop_lite/store.py` | What the receiver remembers of deliveries |
| `peerdrop_lite/link.py`, `route.py` | Links, fingerprints, policies and local networks |
