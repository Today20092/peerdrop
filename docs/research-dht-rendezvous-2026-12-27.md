# Can two strangers meet by voice without a central server?

2026-12-27 · Research for [#187](https://github.com/Today20092/peerdrop/issues/187). No change to version 2.

**Try decentralized rendezvous after v2.** Imagine two people on a call, on different networks, with no link, account or shared group. One reads a number and three words. Who tells the other device where to connect? A distributed directory could supply that hint. Only the devices decide whether the code matches, and the receiver still controls permission to send.

## What the two devices already share

| Starting point | Best first choice | What remains |
| --- | --- | --- |
| Same network | Keep local discovery by public slot. | No internet contact for this lookup. |
| A link or a QR code | Carry the device ID and permitted addresses in the invitation. | No meeting directory required. The route may still need a relay. |
| A known device ID | Try the existing Mainline DHT lookup if permitted. | Both sides need a usable route. Knowing the ID grants no file access. |
| Just a voice call | Test a larger public meeting number, valid for a short time, on a DHT. Keep the three words private. | This is the missing feature. Measure wrong matches, delays and exposure before choosing a network or format. |
| A group with its own administrator | Offer the [private service proposal](protocol/extensions/rendezvous-review.md) as an explicit alternative. | It can reserve short numbers uniquely within the group. The operator can observe meetings and prevent them. |

PeerDrop's [command guide](commands.md) and [lookup code](../crates/peerdrop/src/private.rs) already support `--lookup dht` with `private_only`. This is an explicit choice of a **public** network. The [iroh lookup library](https://docs.rs/iroh-mainline-address-lookup/0.6.1/iroh_mainline_address_lookup/struct.DhtAddressLookup.html) publishes signed relay addresses by default. Without a relay address it has nothing to publish under that filter. The [send command](../crates/peerdrop-cli/src/transfer.rs) still searches locally when it has only a code. Finding a known ID and finding a stranger by number are different operations.

## If a volunteer walks away

**Let anyone with a reachable host offer either job or both.** One job helps devices meet. The other forwards encrypted traffic when necessary. Running a relay must never silently volunteer someone for directory work. A host can forward the PAKE messages, but only the two devices check the code. Neither the operator nor a vote of operators can approve a file.

The [relay command](commands.md#run-a-relay-for-others) exists. The experimental [volunteer list in section 11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list) exchanges signed entries that expire. Use that mechanism to find willing operators. Keep individual meetings out of that widely copied list. Today one device can tell the other which relay it chose through a link. Two people speaking a code have no such link, and their copies of the list can differ. Picking the fastest relay independently will not bring them together.

**First experiment.** Let volunteers run a distributed directory. A DHT is one way to route a public meeting number to the nodes responsible for it. Try three temporary copies of a minimal contact hint on independently run nodes. Three is a test setting. Several addresses can belong to one operator. Test with different starting lists on the two devices. Keep a single expiry and attempt budget on the devices regardless of how many copies exist. Expose no words, file details or permission tokens. Minimize metadata: more copies mean more observers, and a host doing both jobs can link lookups to traffic.

| Remove this dependency | What the experiment should demonstrate |
| --- | --- |
| One directory operator after registration | A second device can find the same meeting through a surviving copy. Conflicting live hints stop the meeting. |
| The relay carrying the file | Reconnect using another allowed route and resume from verified progress. A directory copy cannot replace a working network path. |
| The project's servers and one source of initial contacts | Two fresh installs can meet using independent starting contacts, without calling the missing provider. Let owners supply new contacts without a software update. |
| Every reachable directory node | Explain that voice discovery is unavailable. Offer a separate link or local discovery where possible. Do not silently widen network permissions. |

There is a gap today. The [built-in list of starting contacts](../crates/peerdrop-cli/src/relay/seed.json) is empty. The [command](../crates/peerdrop-cli/src/network.rs) can use a supplied list and [returns to default public relays](../crates/peerdrop/src/node.rs) if no volunteer answers in automatic mode. In [one local test](benchmarks/relay-candidates.md), a replacement relay appeared in the link after 50.3 seconds. An interrupted transfer can still require a retry. That measured relay replacement only. It did not test spoken meetings or independence from the default provider.

## What to borrow

- **File transfer.** [Peer Copy's paper, section 2](https://arxiv.org/pdf/2305.02049) describes almost this exact flow. The first of four words and a time window select a public channel in the IPFS DHT. The devices then authenticate with the full phrase. The [archived implementation](https://github.com/dennis-tra/pcp) reports waits of two to three minutes across networks. That is one implementation's experience, not a PeerDrop timing estimate.
- **Group messaging.** [Pear's Hyperswarm](https://docs.pears.com/p2p/reference/building-blocks/hyperswarm/) matches peers by a shared 32-byte topic. Holepunch's [Blind Pairing Core](https://github.com/holepunchto/blind-pairing-core) describes sharing a discovery key and a seed. Borrow the separation of discovery and admission. That invitation already carries more information than a spoken number. This does not establish how the current Keet app runs in production.
- **File synchronization.** [Syncthing](https://docs.syncthing.net/users/stdiscosrv.html) lets people replace its default discovery servers. Borrow operator choice for groups. A chosen directory can still go down, and these devices already know whom to find.
- **Internet calls.** [ICE](https://www.rfc-editor.org/rfc/rfc8445.html) checks possible network paths. Borrow the separate measurement of time to find someone and time to connect. A path check cannot introduce two strangers.

## Why a bigger public number may be worth saying

The [v2 rules, sections 5, 10.1 and 11.2](protocol/peerdrop-v2.md) give the number 999 possible values. The three words are secret. A local network is small, and a single service can reserve each number once. Uncoordinated devices worldwide can independently pick the same number.

Suppose 100 simultaneous meetings pick uniformly and independently in one time window. The chance that **your** number is also in use is `1 - (1 - 1/N)^99`, where N is the number of choices. With 999 choices it is about **9.44%**. With one million it is about **0.0099%**. This is an illustration of accidental overlap, not a prediction of traffic, authentication failure or misuse. Longer numbers cost time to read aloud. Compare both in a simulation before changing the format.

Keep the words and anything that would let observers check them out of public records. A directory entry can outlive a meeting. Never promise deletion from other people's computers. Minimize identifying information, especially long-lived device IDs, addresses and timing. A public listing may attract unwanted contacts that exhaust a code's attempts. A larger number alone cannot fix this.

## Vocabulary for the next design discussion

In order of impact on what gets built.

| Term | What it means here | Ask an agent to… |
| --- | --- | --- |
| 1. [Rendezvous](https://arxiv.org/pdf/2305.02049) | Two strangers find the same meeting using only what they can say aloud. | Demonstrate a first meeting without an account or prior link. |
| 2. [Distributed hash table (DHT)](https://www.bittorrent.org/beps/bep_0005.html) | Many nodes share the work of locating a record under a key. | Compare an outage of one operator with a cold start from scratch. |
| 3. [Nameplate](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md) | The public number in a code names a meeting. | Compare short reserved slots with longer independently chosen numbers. |
| 4. [Discovery topic](https://docs.pears.com/p2p/reference/building-blocks/hyperswarm/) | Peers announce and search under a shared label. | Specify which public information selects the label. |
| 5. [Password-authenticated key exchange (PAKE)](https://www.rfc-editor.org/rfc/rfc9382.html) | The endpoints establish a shared key using the words without revealing them to each other. | Preserve the existing exchange and its review requirements. |
| 6. [Provider record](https://arxiv.org/pdf/2305.02049) | A DHT entry says which peer claims to serve a particular key. | Model stale, duplicate and conflicting answers. |
| 7. [Bootstrap nodes](https://github.com/holepunchto/hyperdht) | A new device needs initial contacts to join a DHT. | Check whether fresh installs can join when one operator is unavailable. |
| 8. [Multicast DNS (mDNS)](https://www.rfc-editor.org/rfc/rfc6762.html) | Nearby devices can discover each other on the local link. | Prove local-only operation makes zero external requests. |
| 9. [NAT traversal](https://www.rfc-editor.org/rfc/rfc8445.html) | Devices behind routers need a way to establish a working path. | Measure connection success separately from discovery. |
| 10. [Relay](https://docs.syncthing.net/users/relaying.html) | An intermediary can forward encrypted traffic when a direct path fails. | Check that a forbidden relay never carries file bytes. |

## Brief for the experiment

Design an opt-in way for two unpaired devices on different networks to find each other by voice with no required operator. Let volunteers offer rendezvous, encrypted forwarding or both. Model a short-lived public locator and a choice of discovery methods. Keep authentication, consent and transport independent. Preserve links and local discovery. Never silently switch to a public service.

Start offline. Compare the private service and a distributed directory under the same load. Include clock differences, stale entries, ambiguous answers, cancellation, loss of one bootstrap operator and loss of all relays. Stop on ambiguity. Preserve one use, expiry and the durable three-attempt limits across restarts. The new public meeting directory must stay off for `local_only` and `private_only` under #187. Existing known-ID lookup is a separate choice.

Before adoption, require independent Rust and Python trials under [ADR 0001](adr/0001-public-transfer-api.md), real network measurements and independent security review. Keep experimental codes off by default.
