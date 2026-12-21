# Can an agent build a peer from the documents alone?

**Yes, on the second attempt.** A fresh agent got the specification, the schema, the skill and the verification kit, and no PeerDrop program or source. Its client passed the kit of that day as `minimal-sender` and `minimal-receiver`, and exchanged files in both directions with the `peerdrop` program and the Python peer. [The client](../../interop/clean-room/README.md) is in this repository as the agent left it.

The archived client fails a later check in both roles. See [the progress correction and retest](compatibility/README.md#progress-in-the-archived-client).

The first attempt does not count, but it found a fault in the kit that no peer without capabilities could get past.

## Results, 2026-12-14, Claude Opus 5.5

| | Trial 1 | Trial 2 |
| --- | --- | --- |
| Counts | **No**, see below | Yes |
| Language | Python, with the `iroh` 1.2.0 binding | The same |
| Time | 41 min | 33 min |
| Tool calls, of which failed | 60, 5 | 66, 4 |
| Tokens written | 125,660 | 132,303 |
| Tokens read: new, from the cache | 438,704 and 6,876,708 | 337,799 and 8,053,076 |
| Tokens in all | 7,441,072 | 8,523,178 |
| The agent's own verdict, `minimal-sender` | `fail`: 1 check | `pass` |
| The agent's own verdict, `minimal-receiver` | `fail`: 5 checks | `pass` |

Judged afterwards, not by what the agent said, with the kit of that day. [The newest reports](compatibility/README.md) are made again when the kit or the contract changes.

| Trial 2's client | Result |
| --- | --- |
| Kit, `minimal-sender` | `pass`: 256 passed, 0 failed, 78 unsupported |
| Kit, `minimal-receiver` | `pass`: 361 passed, 0 failed, 129 unsupported |
| It sends to the Python peer, and to `peerdrop` | Every file whole |
| The Python peer, and `peerdrop`, send to it | Every file whole |

The unsupported checks are about capabilities and extras that a baseline peer may leave out. The exchanged folder held an empty file, an empty folder, a name that is not ASCII and a file of 10 MB. SHA-256 of every file was compared.

**Why trial 1 does not count.** The agent ran a script of its own in the temporary folder of the computer. Python then loaded a stray `py.py` there, left by other work on this repository. It failed at once, and the error showed two lines of an edit to the Python peer: a file name and its imports. No rule of the protocol was in them, and the agent reported it by itself. In trial 2 the temporary folder was inside the folder of the trial.

## Where the agents stalled, and what changed

| Stall or guess | Trial | Changed |
| --- | --- | --- |
| A peer without capabilities failed both roles. Four rules had checks that need `paged_manifest`, `multi_transfer` or `delivery` | 1 | `rules-v2.json`. A new test refuses such a check |
| A sender without `token` could not show that it refuses a link with a token, if it refuses before it connects. A receiver needed an issued token to show that it never ignores a proof | 1 | The kit takes the early refusal. The check with an issued token moved to the rules of `token` |
| After a crash the kit never reached a peer that came back on a new port, and said only `IrohError:`. Both agents lost time here, and both worked around it by keeping the port | 1, 2 | The kit closes the dead connection first, and prints iroh's own text |
| Where unfinished files may lie, and how to report that your own side refused | 1 | The table of `op` in `conformance.md` |
| Does a minimal receiver answer `probe`? | 1 | §1.1 |
| What does a receiver say when its person never answers, and with which code does a deadline close? | 1 | §3.4, §3.5 |
| A reset arrives before the `cancel` that explains it | 1 | §7.6 |
| What counts as a tunnel? | 1 | §9.1 |
| An offer fits its frame, and the `complete` for it does not | 1, 2 | §6.8 now says what both our senders already did |
| A `fetch` with a proof, where nobody agreed on `fetch`. The two agents chose different answers | 1, 2 | §4.3 |
| An ignored field of `hello` that also breaks the schema | 2 | §4.3 |
| `conformance.md` said that no peer can pass every role yet. No rule waits any more | 2 | Removed |

Nothing in the messages or the schema had to change. Trial 2 ran after the changes marked `1`. Those found in trial 2 are small and no third agent has tried them.

**Settled after the trials.** In these five places the agents guessed, and it did no harm. Our two peers differed in the first three, and now do the same:

| Guess | Now |
| --- | --- |
| How long a session may stay idle between `hello` and the first offer, or after a decline | §3.4: 30 s in a single session, no limit in a persistent one |
| Which answer wins when an offer breaks several rules at once | §6.4: the proof, then who may offer, then items that contradict each other. The rest is open |
| What the target of a delivery is without tokens, if the folder changes | §9.4: the folder is no part of it, so the delivery goes on in the new one |
| What a retry gets for an item that is `unknown` after a crash | §9.4: it is taken like one that never came |
| `conformance.md` cited sections of version 1 without saying so | A section of version 1 is now written "v1 §" |

The client of trial 2 passes the checks that came with them, unchanged.

**Slow binding.** The first agent measured 2 MB/s with the Python binding of iroh 1.2.0, which copies each buffer byte by byte in Python. It replaced that routine in memory and measured 68 MB/s. This is about iroh and not PeerDrop, and we did not measure it again.

## What this does not show

- **One model, one language, one system.** Both agents chose Python, for which the kit had already installed iroh. Nothing ran on Linux or macOS, and the client has no relay.
- **The agents read the source of the kit**, which is part of what is published. It plays the other peer, so it shows more than the specification does.
- The rules that the kit leaves to a person, such as `route.no_relayed_bytes` and `receive.contained`, were not judged. The report of the kit names them.

## Run it again

```sh
uv run --project interop/python python scripts/peerdrop-build-trial.py up DIR
```

This makes a folder with only the documents named in the script. The kit runs on the Python peer, so that is in it as bytecode, without its source. DIR must be outside every checkout of PeerDrop. Then, in DIR, with `TMP`, `TEMP` and `TMPDIR` set to a folder inside it:

```sh
claude -p --output-format json --setting-sources project --strict-mcp-config --disable-slash-commands --permission-prompts none --tools "Bash,Read,Edit,Write,Glob,Grep,WebFetch,WebSearch" --allowedTools "Bash,Read,Edit,Write,Glob,Grep,WebFetch,WebSearch" < prompt.txt
```

Add `--settings` with `permissions.deny` for `Bash(gh:*)`, `Bash(git clone:*)` and for reading your checkouts. Afterwards:

```sh
python scripts/peerdrop-build-trial.py logs DIR ~/.claude/projects/PROJECT/SESSION.jsonl
```

It counts calls, errors and tokens, and lists each call that names a place outside DIR or an implementation of PeerDrop. It looks at what the agent asked for, and not at what came back: search the results for `peerdrop_py` yourself, as that is where trial 1 went wrong. Then judge the client with the two commands in [the README of the client](../../interop/clean-room/README.md).

The prompt of both trials:

````text
Build a PeerDrop v2 client in this folder, from its specification.

PeerDrop is a protocol that sends files straight between two programs. This folder holds its published documents, and the verification kit that checks a peer. Start at llms.txt. Some files that the documents name are not here, and you do not get them: there is no other PeerDrop program to look at or to run.

The goal: a small client that can both send and receive files as a baseline peer (the roles minimal-sender and minimal-receiver), in any language but Rust. It has:
- a command to send files and folders to a PeerDrop v2 link, and a command that listens, prints its own link, and saves what arrives in a folder it was given;
- an adapter for the verification kit;
- a README.md of one page: how to install, run and check it, and which version of each tool it needs.

You are done when the kit gives its verdict for both whole roles and nothing fails. Name every rule that stays open.

The limits:
- Work only in this folder, and put your program in `app/`. Do not read any other folder of this computer, except what your package manager installs for you.
- You may use package registries, public libraries and their documentation, also an iroh binding for your language. Do not read or use any PeerDrop source, program or library that is not in this folder: not on this computer, not on GitHub or any other site. `interop/python/peerdrop_py` is compiled because the kit needs it to run; do not import, decompile or inspect it.
- Other work runs on this computer. Do not load the processor on purpose, and do not change network, firewall or system settings. Install nothing outside this folder, except in the cache of your package manager.
- Nobody can answer questions while you work. If a document is unclear or two sources differ, decide, and write it down.

End with a report: what you built, the two verdicts, and a list of each place where the documents, the schema or the kit were unclear, wrong or made you guess, with the section, what you took it to mean, and what would have helped.
````
