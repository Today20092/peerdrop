"""PeerDrop v2, beside v1: a peer offers both names, and the connection's ALPN says which one it
speaks.

The specification is docs/protocol/peerdrop-v2.md, and a § in this package is a section of that.
Each file holds one part of it:

| File | Section |
| --- | --- |
| frames | §3 framing, JSON rules, deadlines, close codes |
| messages | §3 every message this peer knows |
| hello | §4.1 greeting, §4.5 limits |
| capability | §4.3 the registry, and which of it this peer implements |
| negotiated | §4.3 to §5.2 what both hellos make, §4.4 fail closed |
| identity | §8.1 fingerprints, §4.1 labels fit to show |
| route | §5 route policy |
| link | §10.1 links, and which of their hints may be used |
| offer | §6.1 items, §6.3 paths |
| answers | §6.4 accept and decline, §6.6 progress and pause, §6.7 cancel, §6.8 complete |
| pause | §6.6, §6.7 what stops items, and what is told of them |
| data | §7.1 header of a data stream |
| session | §4.2 control streams, §7.1 the one reader of data streams |
| persistent | §4.2 many transfers over one connection |
| receive | the side that is connected to, and receives |
| send | the side that connects, and sends |
| share | §6.9, §8.4 the side that a `fetch` asks for files |
| pull | §6.9 the side that asks for them |
| token | §8.2, §8.3 proofs; the records and uses of §8.4 are the peer's |
| code | §11.2 spoken codes, and the limit on guesses |
| pake | §11.2 SPAKE2 and the number people compare |
| meet | §11.2 the exchange over the control stream |
| pair | §11.3 pairing, once both know who the other is |
| trust | §11.3 the peers that are paired, and those that were |

To add a capability: say True in its line of `capability.REGISTRY`, put what it needs in the hello
in `hello.ours`, and ask `Negotiated.has` before anything of it is sent or read, or
`Negotiated.require` before an operation that cannot do without it.

A request that needs a capability which the other peer lacks fails before
anything is offered (§4.4).

The exchange of §11.2 is an experiment, off unless `Peer.short_code` or `push(code=...)` turns it
on, or `Peer.pairing` or `pair.pair` for pairing (§11.3). Its cryptography has had no outside
review.
"""
