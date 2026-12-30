# Security reviews by two AI models, 27 December 2026

Claude Fable 5.2 and Gemini Neon each reviewed the code at `625924ec`. Neither
saw the report of the other. A third model, Claude Opus 5.6, repeated the
findings before anything was changed. No person outside the project took part,
and models can miss what a specialist would find.

They read the Rust library, the command, the relay, local discovery and the
Python peer. They looked at what a stranger on the network, a sender, a
receiver and another relay can each cause.

## Result

Nothing let a stranger read or write files, or get past a token. Most findings
were about availability: one device that keeps others from being served.

| Part | What changed |
| --- | --- |
| Local discovery | One packet can name only a few devices, the table has a size, and the random wait is at most 2 s. Announcements stay on the local network. |
| Relay | Silent connections end, and one address or one device cannot take every place. |
| Relay list | A check counts for one key at one address. One network gets a few entries at most. A relay that does not announce itself checks no others. |
| Spoken codes | A code invites one offer, in a session of either kind. |
| Received files | A shortened name never becomes a Windows device name. On Linux and macOS a file is published only if it is still the one that was checked. |
| Shares | A version 2 share is no longer held to the limits of version 1. |
| Sending | A cache file that was cut short is made again. |
| Libraries | An update of `serde_bencode` for a published advisory. |

## What stays

- Nobody outside the project has reviewed the cryptography of spoken codes
  and pairing. Both stay off by default. The [decision on 27 December](https://github.com/Today20092/peerdrop/issues/169)
  requires a separate review by models from different companies before
  either can [turn on by default](../extensions.md#promote-it).
- A device that keeps sending invented names, or a peer that keeps making new
  keys, can still slow down discovery or relayed connections while it lasts.
  A link needs no discovery.
- Two programs that save into one folder should not share it. The check before
  publishing makes a mix-up unlikely. It does not rule it out.
- The Python peer is for tests. Do not run it as a public service.
