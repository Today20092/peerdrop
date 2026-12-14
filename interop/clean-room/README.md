# The client of the build trial

`app/` is what a fresh agent built from the specification, the schema, the skill and the verification kit alone. [How that went](../../docs/protocol/agent-build-trial.md). It is evidence that the documents are enough, and **not a supported library**: nobody maintains it. Do not fix it by hand. If it fails, the documents or the kit changed, or the client was always wrong.

The files are as the agent left them, without its reports and caches. So its own README speaks of the folder of the trial, where `app/` was beside `docs/`.

These commands run from the root of this repository, and need [uv](https://docs.astral.sh/uv/). `uv` gets Python, iroh and the rest. They are not part of `scripts/check.py`, because they take two to three minutes.

**The kit**, for `minimal-sender` and `minimal-receiver`:

```sh
uv run --project interop/python python interop/python/kit.py --role minimal-sender --jobs 4 -- uv run --project interop/clean-room/app python interop/clean-room/app/adapter.py
uv run --project interop/python python interop/python/kit.py --role minimal-receiver --jobs 4 -- uv run --project interop/clean-room/app python interop/clean-room/app/adapter.py
```

**Files both ways** with the `peerdrop` program and the Python peer. Build the program first with `cargo build -p peerdrop-cli`:

```sh
uv run --project interop/python python interop/python/exchange.py --peer target/debug/peerdrop --cwd interop/clean-room/app --send "uv run peerdrop-lite --home {home} send {link} {path}" --receive "uv run peerdrop-lite --home {home} receive {folder} --yes"
```

On Windows the program is `target/debug/peerdrop.exe`.
