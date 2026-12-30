# Can these two programs exchange a file?

**peerdrop-profiles/1** describes connection choices for `/peerdrop/2`. The [table](profiles.json) describes what to try
before a connection. A result of `iroh` means try that binding. Only an authenticated session,
two valid hellos, consent, and the actual transfer can establish the outcome. This document adds
no fields to links or packets.

## Claims

Name the build, [role](../conformance.md#roles), directions, bindings, allowed paths, current
storage and features separately. Use the role's initiator and acceptor sides for these push
examples. For fetch, the initiator receives the file and both sides also need `fetch`.
Only require features needed for the operation. All seven [§4.3 features](../peerdrop-v2.md#43-capabilities)
are optional for a baseline push. A capability advertised by either peer must work as specified.

| Claim | Required binding | What a caller can count on |
| --- | --- | --- |
| Core | None | The stated rules and role only. Connectivity is unknown. |
| Universal native | iroh | A common candidate with other native peers. A policy may still exclude every path. |
| Lightweight LAN | Explicitly list LAN QUIC or LAN TCP | Draft. Both peers need the same one on an allowed LAN. |
| Browser | State the actual binding | The current web peer uses iroh over a relay. A standalone WebRTC design is a draft. A native endpoint would also need WebRTC to use it. |
| Full | State separately | The full-peer role and all seven capabilities. Two full peers can have disjoint bindings. |
| Named bridge | None on the external leg | Select a specific adapter, version and direction. Show external identity, consent and storage separately. A bridge never confers native evidence. |

**Evidence** is separate from the claim. Baseline describes the existing contract. Draft describes
a design. Measured needs a dated, reproducible pair report for those builds, direction and conditions.
Independent also needs a named independent verifier and their evidence. A [role report](../compatibility/README.md)
alone proves no pair. The examples below are hypothetical, including the LocalSend adapter.

## Worked pushes

Each row includes the requirement if any. A stop applies before any offer. The [table](profiles.json)
gives corrective actions in `reasons`. A download can confirm only `received`, cannot retain parts
and omits pause and ranges. A browser sending to durable storage can still receive a `saved` result.
Check mandatory features for the claimed role first. A named adapter cannot satisfy a requirement
for a native feature or a storage guarantee it has not proved. Stop in either case.

| A | B | Requirement | A → B | B → A |
| --- | --- | --- | --- | --- |
| native | native | — | iroh | iroh |
| tcp | rtc | — | stop/binding | stop/binding |
| dual | legacy | — | iroh | iroh |
| tcp | legacy | — | stop/binding | stop/binding |
| native | download | — | iroh | iroh |
| native | download | durable | stop/storage | iroh |
| native | download | pause | stop/feature | stop/feature |
| legacy | download | — | stop/policy | stop/policy |
| core | sink | — | stop/binding | stop/role |
| native | sink | — | iroh | stop/role |
| native | external | — | select/localsend-v2 | select/localsend-v2 |

1. Resolve the requested protocol, operation and direction. A foreign invitation requires a
   separate user choice. Never pass a PeerDrop grant to a bridge or retry a refusal there.
2. Intersect binding IDs, the paths each implementation actually has and both known
   [route policies](../peerdrop-v2.md#5-route-policy). Check lookup before resolving and check
   control and payload separately. Unknown remote policy is provisional. Enforce it again after
   hello. For example, `direct_only` permits relay signaling but forbids a relay payload.
3. Check required features and storage at both selection and negotiation. If any requirement
   fails, explain which requirement failed. Never drop authorization, destination, identity,
   route or confidentiality to make a pair work.

## Invitations and decision record

Current [links and QR codes](../peerdrop-v2.md#101-links) and discovery lead to iroh. A hint
is a candidate address. Verify the expected identity against the authenticated connection,
even after a new route. Unknown query keys are ignored by existing readers. A dual implementation
must retain usable legacy hints and the existing QR size rule. A future binding-only invitation
needs a distinct, explicitly supported format or an out-of-band choice. An old reader given
only an unknown hint can still try iroh and fail. Do not advertise that as compatible.
Any new hint or discovery format goes through the [extension process](../../extensions.md).

**Version 2.0 recommendation.** Keep iroh as the common native binding, following the
[connection decision](../../research.md#connection-choices). It already connects the native and
relay-only browser implementations. Changing this recommendation needs a maintainer decision
recording paired results in both directions, deployment cost, policy and identity equivalence,
a legacy migration path, and a versioned update to this table. Keep the previous ID available
for existing reports.
