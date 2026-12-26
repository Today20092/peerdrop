# Finding a meeting place when the devices disagree

**Proposed UX cases only.** This is an offline decision exercise for
[#187](https://github.com/Today20092/peerdrop/issues/187). It creates no service, code format,
wire field or new permission. The [current experiment](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair)
remains disabled by default and awaits [outside review](../pairing-review-index.md).

A meeting place lets two programs find one another. [Magic Wormhole's mailbox](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md#concepts)
distinguishes a short lookup name from the place messages go. Here a match supplies only a
candidate. It cannot authenticate a peer or answer an offer. A [payload relay](https://github.com/Today20092/peerdrop/issues/106)
is a separate choice. Recheck [§5](../peerdrop-v2.md#5-route-policy) before lookup, before
signaling, on each path and after both hellos.

## Proposed examples

A and B are owner-listed private services. P is public. Local discovery never contacts a service.
The left and right lists are already known locally. Only shared, permitted entries are contacted.
A dash means none. The last column shows an eligible payload **candidate** after a match.
Every row still requires separate authentication, consent and an allowed live path.

| Policy | Left | Right | Condition | Contact | Signaling | Result | Payload candidate |
| --- | --- | --- | --- | --- | --- | --- | --- |
| local_only | local,P | P,local | online | - | local | found | lan_direct |
| local_only | P | P | online | - | - | local-only | - |
| private_only | A,P | A,P | online | A | private | found | private_relay |
| private_only | A,P | B,P | online | - | - | no-service | - |
| auto | A | B | online | - | - | no-service | - |
| auto | P | P | offline | - | - | offline | - |
| auto | P | P | expired | P | public | expired | - |
| auto | A | A | collision | A | private | ambiguous | - |
| private_only | A,P | A,P | restart | A | private | interrupted | - |
| auto | P | P | cancelled | - | - | cancelled | - |
| direct_only | P | P | online | P | public | found | other_direct |
| auto | P | P | online | P | public | found | public_relay |

- **Local-only or no service.** Explain the missing common choice. Offer a compatible local
  invitation or let both people explicitly choose the same permitted service. Never broaden policy.
- **Offline or interrupted.** Show the interruption. Stop at the original deadline. A restart
  cannot extend an invitation. Require an explicit retry within the remaining time.
- **Expired or ambiguous.** Stop and request a fresh meeting. Never choose between collisions.
- **Cancelled.** Stop pending work and discard late matches. No background retries.
- **Found.** Continue ordinary connection checks. A signaling path alone cannot carry payload
  under `direct_only`.

[The offline test](../../../interop/python/tests/test_rendezvous_cases.py) reads the table directly.
Availability of real services, restart persistence, abuse limits, privacy and independent review
remain outside this proposal.
