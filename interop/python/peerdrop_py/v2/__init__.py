"""PeerDrop v2, beside v1: a peer offers both names, and the connection's ALPN says which one it
speaks.

The specification is docs/protocol/peerdrop-v2.md, and a § in this package is a section of that.
Each file holds one part of it:

| File | Section |
| --- | --- |
| frames | §3 framing, JSON rules, deadlines, close codes |
| messages | §3 every message this peer knows |
| hello | §4.1 greeting, §4.3 capabilities, §4.5 limits, §5 route policy |
| offer | §6.1 items, §6.3 paths |
| answers | §6.4 accept and decline, §6.6 progress, §6.7 cancel, §6.8 complete |
| data | §7.1 header of a data stream |
| session | §4.2 control stream 0, §7.1 the one reader of data streams |
| receive | the side that is connected to, and receives |
| send | the side that connects, and sends |

Only the baseline is here: this peer lists no capability, and a request that needs one fails
before anything is offered (§4.4).
"""
