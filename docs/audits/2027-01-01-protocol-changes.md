# What could be better in version 2, and how to change it safely

> 🤖 Written by Claude Opus 5.6 (AI) for [#592](https://github.com/Today20092/peerdrop/issues/592), 1 January 2027.

**No change that breaks older peers is worth it today.** The improvements below fit in version 2, and peers of 0.3.1 and 0.3.2 go on working. The AI that coordinates this work agreed to every row on the same day. The owner has not reviewed them one by one. [Versions](../versioning.md#the-protocol) holds the rules in force.

This note read the [specification](../protocol/peerdrop-v2.md) at `75cd070e`, both peers, the earlier [reviews](../README.md#plans-and-records) and the issues. It compared them with the RFCs linked below.

## What to do

Three groups say what an older peer sees:

- 🟢 **Not noticed:** older peers work as before.
- 🔵 **New capability:** both peers must list it, so older peers never meet it.
- 🔴 **Breaks older peers:** it needs a new name on the wire.

| | What is weak | What a user gains | Group | Advice |
| --- | --- | --- | --- | --- |
| 1 | The policy reads as if the text can't change | Fixes arrive sooner | 🟢 | **Do** |
| 2 | `"skipped"` never says why (§6.8) | The sender sees "too large" or "a name that can't be used", not only "left out" | 🟢 | **Do** |
| 3 | §11.2 and §11.11 say what holds when several processes share one store, and §8.4 does so since [#595](https://github.com/Today20092/peerdrop/pull/595). §9.4 doesn't | No file is saved twice because a retry reached another process | 🟢 | **Do**, with the code in [#587](https://github.com/Today20092/peerdrop/issues/587) |
| 4 | §10.2 puts the newest version of a device in its mDNS record. It doesn't say what a reader does with a higher one | After a version 3, other apps still find newer devices nearby | 🟢 | **Do** |
| 5 | The tests used an unknown field in an `offer` only, and the [weekly job](../../.github/workflows/weekly.yml) tested only the last release | An update doesn't stop a transfer with an older device | 🟢 | **Done** in [#596](https://github.com/Today20092/peerdrop/pull/596) |
| 6 | Some values are closed: an unknown one ends the transfer or the whole connection | None today | 🔵 | **Leave them closed.** Opening them helps nobody now: 0.3.1 and 0.3.2 would still refuse. [Each has a way around it](../extensions.md#add-to-a-value-that-is-closed) |
| 7 | The execute bit of a file is lost, unless both sides turn on an experiment (§11.4) | A script sent between Linux and macOS still runs | 🔵 | **Do next**, in [#594](https://github.com/Today20092/peerdrop/issues/594) |
| 8 | Compression is an experiment (§11.6) | A text log took [28% of its bytes](../benchmarks/compression.md) | 🔵 | **Measure first.** It was up to a quarter slower on a fast link, so it can't simply be on |
| 9 | Each small file needs a stream of its own. `x-small-batch` is an experiment (§11.9) | Little: [the disk takes most of the time](../benchmarks/many.md#decision) | 🔵 | Leave. Measure how much time batching saves before promoting it to an optional capability |
| 10 | One transfer holds at most 250,000 items | Very large folders in one go | 🔵 | Leave. It [needs about 500 MiB of memory](../support.md) already, and a second transfer carries the rest |
| 11 | `"busy"` doesn't say when to try again | A retry that starts a little sooner | 🟢 | Leave. Growing waits work, and a busy peer can't know when a person will finish |
| 12 | The first `offer` waits for the other `hello` | One round trip less. A person's answer takes far longer | 🔴 | Leave. It isn't worth a new version |

**For row 2**, the existing field `reason` can stand beside `"skipped"`. Both peers read it there and then drop it, also in 0.3.1 and 0.3.2. It must stay optional. A receiver must never tell that a file exists already (§6.8), and a missing reason could tell it. So a reason may only say what follows from the offer and the receiver's own limits. An offer with a token gets none, because no person leaves files out there. If that can't be written clearly, nothing changes.

## What other protocols do

| Protocol | What it does | PeerDrop |
| --- | --- | --- |
| TLS 1.3 | [RFC 9846](https://www.rfc-editor.org/rfc/rfc9846.html#section-1.2) replaced the text of RFC 8446. It tightens rules and clears up unclear text. The version number stays the same | **Missing:** row 1 |
| HTTP/2 | [RFC 9113](https://www.rfc-editor.org/rfc/rfc9113.html#appendix-B) replaced RFC 7540 under the same name, `h2`. It also advises against parts that failed | **Missing:** row 1 |
| HTTP/2 and HTTP/3 | Unknown settings and frame types are ignored ([RFC 9114 §9](https://www.rfc-editor.org/rfc/rfc9114.html#section-9)). An extension that changes existing behaviour is negotiated first ([RFC 9113 §5.5](https://www.rfc-editor.org/rfc/rfc9113.html#section-5.5)) | **Has it:** unknown fields and capabilities are ignored (§3.2, §4.4), and a feature needs both lists (§4.3). An unknown message type stays an error, which finds mistakes early |
| HTTP/2 | A frame size outside its range is a connection error ([RFC 9113 §6.5.2](https://www.rfc-editor.org/rfc/rfc9113.html#section-6.5.2)) | **Has it:** §4.5 does the same |
| TLS, QUIC and HTTP/3 | Peers may send reserved values without a meaning, so that a program that refuses unknown values is found early. This is GREASE ([RFC 8701](https://www.rfc-editor.org/rfc/rfc8701.html)) | **Partly:** the tests do it, since row 5 for every message. Not worth it in normal transfers, while there are few programs and a shared test kit |
| Many | ALPN chooses the version below the protocol itself. [RFC 9170 §3.2](https://www.rfc-editor.org/rfc/rfc9170.html#section-3.2) gives it as an example of a design that works | **Has it:** `/peerdrop/1` and `/peerdrop/2` (§2.2) |

RFC 9170 also warns that a way to extend a protocol [stays usable only if it is used](https://www.rfc-editor.org/rfc/rfc9170.html#section-3). No capability was added since 2.0. Row 7 would be the first.

## How it was checked

- **Unknown fields:** a script put one unknown field into every object of every valid message in `control-v2.json`, one at a time. The Python peer read all 186 the same as without the field. Since #596 a test does this in Rust and Python.
- **Closed values:** the Python peer refused one value of each row in [the table](../extensions.md#add-to-a-value-that-is-closed), except for the last row. The test vectors cover that one.
- **Closed values in Rust:** read, not run. The files that read `hello`, limits, `progress` and `complete` did not change since 0.3.1.
- **Not checked:** other apps that speak version 2, and the web page.
