# PeerDrop

An open protocol that sends files straight between two programs, with a Rust library, the `peerdrop` command, and a Python peer written from the specification alone.

## Where to go

| Job | Open |
| --- | --- |
| Send, fetch or receive files | `crates/peerdrop-cli/skill/SKILL.md` |
| Build PeerDrop into another app | `skills/implement-peerdrop/SKILL.md` |
| Change or look up a rule on the wire | `docs/protocol/peerdrop-v2.md`, and `docs/protocol/schema/peerdrop-v2.schema.json` for fields and bounds |
| Add a check, a scenario or an adapter | `docs/protocol/conformance.md` |
| Make the compatibility reports again | `docs/protocol/compatibility/README.md` |
| Change what is stable, or promote an `x-` capability | `docs/versioning.md`, `docs/extensions.md` |
| Change a command | `crates/peerdrop-cli/src/`, then the guide in `docs/commands.md` |
| Change the website | `site/README.md`. Its /docs pages are the repository's own Markdown, so edit those files |
| Find any other document, by purpose | `docs/README.md` |
| Publish a release | `docs/versioning.md`, "Publish a release" |
| Build and try the release archive, or the library from another project | `scripts/package.py`, `scripts/peerdrop-clean-room.sh` |
| Check a change for slowdowns | `python scripts/perf.py`, explained in `docs/benchmarks/perf.md` |
| Start or resume a performance and safety review | [Review prompt and test scope](docs/protocol/transfer-review-prompt.md) |
| See what is built and what waits | `docs/roadmap.md` |
| Try the command and its skill on agents | `docs/protocol/agent-trials.md` |
| Have a fresh agent build a peer from the documents | `docs/protocol/agent-build-trial.md` |

## The check

```sh
python scripts/check.py
```

It runs the format, the lints, the Python types (ty), every test and a live exchange, and takes minutes. Work with single tests, such as `cargo nextest run -p peerdrop-cli NAME`, and run it once at the end. Done when it prints `PASSED`.

For the Python alone, from the root: `uv run --project interop/python ruff format .`, then `ruff check .` and `ty check` the same way. `ruff.toml` and `ty.toml` leave out `interop/clean-room`, which stays as its agent wrote it.

For transfer benchmarks and defensive reviews, use generated files, temporary
PeerDrop homes and local test peers by default. Include the authorized
devices and route in the [review brief](docs/protocol/transfer-review-prompt.md)
when testing across machines. After an interruption, preserve the base
revision, completed checks and remaining scope. Keep credentials, link
contents and private addresses out of handoffs.

## What the code does not tell you

- **A rule lives in four places:** the specification, the schema, the fixtures, and both implementations. Change them together. The JSON in `docs/protocol/fixtures/` comes from the Python scripts beside it: run those, and leave the JSON alone.
- **Version 1 is frozen.** What speaks it today has to keep working.
- **The Python peer is the second opinion.** Write it from the specification, not from the Rust code, or it proves nothing.
- **Spoken codes and pairing stay off by default** until somebody outside the project has reviewed their cryptography.
- **Secrets:** `pdt_...` tokens, links that hold one, spoken codes, and what is in `~/.peerdrop`. Name such a file to a program and leave it unread. The program writes them with `peerdrop::owner_only`.
- **Diagnostics are an allowlist** (`crates/peerdrop-cli/src/trace.rs`): a value gets out only as a number, a flag or a word of this program. Add a fact there; never print text and scrub it.
- **Public types that may grow are `#[non_exhaustive]`** (see `docs/versioning.md`), so the matches on them in the command and the web page end in `_`, and the compiler no longer names those matches when you add a variant. Add it to them yourself: `reply.rs`, `trace.rs`, `transfer.rs` and `doctor.rs` in `peerdrop-cli`, and `host.rs` and `lib.rs` in `peerdrop-web`.
- **Output of the command is an interface.** A `reason`, a field or an exit code keeps its name.
