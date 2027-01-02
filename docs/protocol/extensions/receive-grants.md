# Who may leave a file without another prompt?

**Design for [#181](https://github.com/Today20092/peerdrop/issues/181) · direction accepted by the maintainer on
2026-12-27, [rules](#the-rules) on 2026-12-31. The Rust library, the Python peer and the command use
a grant on the local network by default, or from anywhere by explicit choice.** The library needs
the feature `unstable-receive-grants`, the Python peer needs an app that turns it
on, and [the command](../../commands.md#let-a-paired-device-leave-files-without-a-question-experiment)
needs `--experimental-grants`. A grant is an experiment and off by default.
Nobody has reviewed it. Line numbers below are from revision [64df092](https://github.com/Today20092/peerdrop/tree/64df092c).

| You want | Read |
| --- | --- |
| To build it, in any language | [The rules](#the-rules), and the [cases](receive-grants.json) to test against |
| To know what a device can do with one | [Who can do what](#who-can-do-what), [Threats](#threats) |
| To know what is next | [The slices](#the-slices), [what must be ready first](#what-must-be-ready-first) |

## The goal

Let chosen people, such as a relative's or a friend's phone, always drop files here. The
receiver picks each one, can say "until I turn it off", and can stop it at any time.

## What is decided

| Question | Decision |
| --- | --- |
| A standing grant for chosen people | Yes |
| How long | An end date, or until the receiver turns it off |
| When to build it | Now, off by default. [Two reviews](#what-must-be-ready-first) come before it is on by default |
| `token create` | Stays as it is |
| A LAN PIN | No |
| Where from | Both. The local network is the default. **From anywhere** is a choice for each allowed device ([routes](#g8-the-route)) |

The grant is a record on the receiver, for one paired `peer_id` and one folder. It has
no secret and is not on the wire, because the transport already proves who sends.

## What exists today

**PeerDrop already has an unattended grant: a scoped push token.**
[§8.4](../peerdrop-v2.md#84-what-an-issuer-can-limit) lets an issuer "ask a person each time,
or accept without asking". `peerdrop token create --into` accepts without asking unless you
give `--ask` ([tokens.rs:162](../../../crates/peerdrop-cli/src/tokens.rs#L162),
[serve.rs:435](../../../crates/peerdrop-cli/src/serve.rs#L435)).

| A token from the command today | Behavior |
| --- | --- |
| Destination | One folder, for good ([token.rs:188](../../../crates/peerdrop/src/token.rs#L188)) |
| Who | Anyone who has the link. `--first-peer` or `--peer` narrows it ([tokens.rs:171](../../../crates/peerdrop-cli/src/tokens.rs#L171)) |
| Expiry | 24 hours unless you say otherwise; `never` is allowed ([tokens.rs:58](../../../crates/peerdrop-cli/src/tokens.rs#L58)) |
| Uses and total bytes | No limit unless you give one ([tokens.rs:63](../../../crates/peerdrop-cli/src/tokens.rs#L63)) |
| Files per delivery, bytes per file | No token limit. Session limits still apply |
| Routes | No limit of its own. A token holder is not held to the local network ([serve.rs:376](../../../crates/peerdrop-cli/src/serve.rs#L376)). The `--route` of `serve` still applies |

The command cannot bind a token to a sender that uses the command with a link: each such
transfer has a new identity. Only a send to a paired peer ID uses the lasting identity
([transfer.rs:221](../../../crates/peerdrop-cli/src/transfer.rs#L221)). So "one verified
peer" cannot be expressed as a token for the command's own users
([commands.md](../../commands.md) says the same about `--peer`).

In the Rust library, the token's policy is advice to the application: `Host::incoming`
decides ([serve.rs:181](../../../crates/peerdrop/src/serve.rs#L181)). The command follows the
policy. The Python peer's tokens have no policy; it asks its application whenever one is set
([receive.py:512](../../../interop/python/peerdrop_py/v2/receive.py#L512)).

## Separate finding, recognizing and accepting

Discovery supplies a contact hint. The transport proves which endpoint answered. Recognition
can supply a familiar label. [§9.1](../peerdrop-v2.md#91-who-may-offer) determines who may
ask. Only a person's answer, or a permission that a person created, can permit a write. Every
row also needs a permitted [route](../peerdrop-v2.md#5-route-policy) and the ordinary storage
checks. Read the table from the receiver's side.

| Sender | Grants off | Grants on |
| --- | --- | --- |
| Stranger on the local network, receiver visible | Ask once per offer | Same |
| Stranger from elsewhere, or receiver hidden | Refuse | Same |
| Recognized only: familiar name, subnet, sighting, remembered address, or knowledge of a PIN | Stranger rules | Same. None of these is authority |
| Another key with a paired peer's name | Stranger rules, and the prompt warns ([§11.3](../peerdrop-v2.md#113-pairing-x-pake-pair)) | Same. No grant follows a name |
| Paired peer, verified, no grant | May offer from anywhere, still asks | Same |
| Paired peer with a grant that [covers](#g3-covered-or-asked) the offer | Ask | Accept without asking |
| Paired peer whose grant does not cover the offer | Ask | Ask, as without a grant |
| Unpaired (revoked) peer, no token | Refuse, also on the local network ([v2/serve.rs:575](../../../crates/peerdrop/src/v2/serve.rs#L575)) | Same. Its grant is revoked |
| Unpaired peer that holds a valid token | The token still admits it, and without a prompt if the token says so | Same. Show those tokens at unpairing |
| Token-free QR or link invitation | It only says where to connect. The rows above apply | Same |
| Holder of a one-time invitation (`--uses 1`) | One delivery into the token's folder. Asks only with `--ask` | Same. It never becomes a standing grant |
| Holder of a longer token | As the token says, until it ends | Same |
| One-use spoken code session (experiment, off) | The session's consent rules | Same. It never creates a grant |
| Token proof that fails | `token_invalid`, `token_expired` or `token_used_up`. No prompt, no fallback to pairing | Same |
| Retry of a delivery that was accepted before | Proof only: nobody is asked. More files: asked, or taken by the token | Same. A grant covers the rest only if a grant accepted the delivery, and only while it still stands |

Pairing alone never writes a file: the
[live prompt tests](../../../interop/python/tests/test_v2_pair_consent.py) show this.

## The rules

These rules are for both peers. MUST, MUST NOT and MAY mean what they mean in
[the specification](../peerdrop-v2.md). [`receive-grants.json`](receive-grants.json) holds the
same decisions as cases, and each peer runs all of them. If the text and the cases differ, that is
a bug. The Python peer is written from this page and not from the Rust code.

**Nothing is on the wire.** There is no message, field, capability or reason for a grant, so it
needs no `x-` name. Version 1 has no pairing, so it has no grants. While the experiment is off,
no offer looks at stored grants and each is handled as without them. Unpairing still marks them
revoked ([G1](#g1-what-a-grant-is)). The switch is for new offers: a delivery that a grant accepted
before it was turned off runs on. To stop that one, the person pauses or revokes.

### G1. What a grant is

| Field | Rule | Start value |
| --- | --- | --- |
| Peer | The full `peer_id` of a peer that is paired now, and when that pairing began | – |
| Folder | One folder that exists, chosen by the receiver's person ([G7](#g7-the-folder)) | – |
| Routes | **Local network**, or **from anywhere** by an explicit choice | Local network |
| End | A date, or **until I turn it off**. The person picks one, and neither is preselected | – |
| Files per delivery | Most items in one offer | 500 |
| Bytes per file | Largest `size` | 10 GB |
| Deliveries in 24 hours | See [G4](#g4-counting) | 20 |
| Bytes in 24 hours | See [G4](#g4-counting) | 20 GB |
| Deliveries at once | That run at the same time under a grant of this peer | 4 |

One setting covers all grants: the **free space that must stay** on the drive, 10 GB at the start.
A GB is 1,000,000,000 bytes. The person can change each number when they make the grant.

- Only the receiver's person makes a grant, in an action of its own. No offer, prompt, pairing,
  peer or default makes one. There is no grant for a group or for all paired devices.
- A peer has **one grant at most**. A grant never changes. A new one takes its place in one
  durable write, and what runs under the old one stops ([G6](#g6-while-it-runs)).
- A record with a field, a value or a version that this program does not know covers nothing.
  So an older program cannot miss a limit that a newer one wrote.
- A revoked grant stays stored as revoked.
- **Pairing again gives no grant back.** A grant counts only while the pairing that it names still
  stands. Unpairing also marks it revoked, before it ends the pairing. Both are needed: an app can
  bring a contact back with the same pairing time (`import_paired`).

### G2. When it is looked at

Only for a version 2 `offer` from a peer that is paired now, at the point where the receiver would
ask its person. Every other check comes first, as without a grant: the limits and paths of §6, the
route policy, the turn of the delivery and `"delivery_conflict"` (§9.4).

It is **not looked at** for an offer that proves a token, that comes after a spoken code, that a
holder brings, or that this side asked for with `fetch`. Those keep their own rules. A proof that
fails never falls back to a grant.

### G3. Covered, or asked

The grant **covers** an offer if no row below fits. Then the receiver accepts all of it and asks
nobody. Otherwise it MUST ask its person as without the grant. Because of a grant it MUST NOT
decline an offer, take a part of it, or tell the sender anything. The word is for the receiver's
own person, and is that of the first row that fits.

| Word | The grant does not cover the offer, because |
| --- | --- |
| `unreadable` | The grant, its uses or the lock of the store cannot be read or taken ([G5](#g5-the-store)) |
| `paused` | The person paused all grants |
| `revoked` | The person revoked it |
| `pairing_ended` | The pairing that it names does not stand any more. The peer is paired anew |
| `ended` | Its end is now or before, or was seen to pass once |
| `clock` | Now is before the grant was made, or before its last use |
| `asked_before` | The receiver has a record of this delivery (§9.3) without the note that a grant accepted it |
| `content` | An item is not a plain `file` with a `size`: a `dir`, a link, a file with an execute bit or a text hint that the receiver would apply, a file of unknown length, or an item that the receiver cannot take, such as one with a bad path (§6.3). Without a grant only that item is left out |
| `files` | It has more items than a delivery may have |
| `file_size` | A file is larger than one may be |
| `daily_deliveries` | It costs a delivery, and none is left |
| `daily_bytes` | It costs more bytes than are left |
| `at_once` | The most deliveries under a grant of this peer run already, or this same delivery runs in another process |
| `folder` | The folder is not the one of the grant, or is one that [G7](#g7-the-folder) refuses |
| `free_space` | Too little room would stay on the drive, or the system does not say how much there is |
| `not_local` | A grant for the local network, and no local path now ([G8](#g8-the-route)) |

- **A person's yes stays with the person.** Otherwise a grant could bring the files that they left
  out. When a grant accepts a delivery, the record of that delivery notes it. When a person accepts
  the same delivery later, the note goes for good. It goes at their yes, before `accept` leaves, also
  if `accept` never does. Any other yes than a grant's takes it away too, such as one to the same
  delivery from a holder. A record without the note counts as the person's.
- A person's no holds for that offer only. The grant still stands, and the way to stop a device is
  to revoke it.
- A folder of files comes as files with paths, so it is covered. An empty folder is a `dir` and is
  asked about.
- `free_space` counts what is free now, less what every delivery that runs may still write, less
  the `size` of every item in this offer. That is also so for a retry, and for an item that was
  saved before or is here in part. A receiver counts all deliveries of its own process on that
  drive, also those of another peer object in it, and those under a grant in other processes. If it
  does not know how much one has written, it counts its whole size. So a retry of a large delivery
  that is mostly saved can be asked about on a nearly full drive, although it would fit.

### G4. Counting

- **What an offer costs:** one delivery, and the `size` of every item in it. It costs that when it
  is accepted. A delivery that breaks off, is cancelled or fails keeps its cost. One that broke off
  may finish later without counting again, so more bytes than those of one day can arrive close
  together.
- **The 24 hours roll.** A use counts until 24 hours after it was made, so there is no midnight at
  which two days fit.
- **Uses belong to the peer, not to the grant.** A new grant, or unpairing and pairing again, does
  not empty the last 24 hours. The time of the last use is kept for good, also when no use counts
  any more. But if the clock was far ahead by mistake, the next counted delivery forgets the uses that
  look older than 24 hours. They stay forgotten when the clock is right again ([G5](#g5-the-store)).
- **One step.** Checking the limits and storing the use is one step under the lock of
  [G5](#g5-the-store), and is on disk before `accept` leaves. If two offers want what is left, one
  gets it and the other is asked about. No reservation waits, so nobody hears `"busy"`.
- **Given back** only if no `accept` was sent. The use goes, and the time of the last use stays. A
  crash in between leaves the use counted: one too many, never one too few.
- **A free retry** stores no use and does not move the time of the last use.

**A retry is free only if it is the same delivery.** All of these MUST be true:

1. The same peer has a use with this `delivery_id` that still counts and that counted every item of
   the delivery.
2. The receiver still has its record of that delivery (§9.3), and that record lists the items that
   were counted.
3. Every item of the offer matches that record as §9.4 says: `id`, `kind`, `path`, `size` and
   `modified_ms`, and `blake3` where both are known. §9.4 lets a retry name only some of the items.

A use also says whether it counted every item of the delivery. One that counted only some (a retry
that named some items after the first use ran out) makes no later retry free: that one costs again,
for the items it names.

Anything else costs again. The same `delivery_id` with other items is `"delivery_conflict"` while
the record is there, and a new delivery once it is forgotten. Without this rule a device could use
one id again and again to pass the daily limits.

### G5. The store

- **The check and the count hold between processes**, such as two programs on one state folder, and
  not only between the tasks of one.
- **A store that cannot lock out other processes has no grants:** none can be made there, and none
  covers anything. The same goes for a drive without file locks.
- The grant and its uses are two records. Counting writes only the uses, so it can never bring a
  revoked grant back.
- **A record that is missing beside a grant counts as unreadable, not as empty**: the uses, or the
  settings for all grants. The first grant stores both, so one that is missing was lost, and a limit
  or a pause may be lost with it. The uses of a device start anew when the person makes it a new
  grant.
- **Lost settings are never repaired on the side.** While there are grants and the settings for all
  of them are missing or cannot be read, making a grant and changing any other setting are refused as
  `unreadable`, and nothing is written. The message names the way out: the person pauses all grants or
  turns them on, and that stores the settings anew. Turning them on MUST first say that a pause from
  before is lost and that every grant will count. The other settings start with the values of
  [G1](#g1-what-a-grant-is), and an app names its folders again ([G7](#g7-the-folder)). Revoking works
  all the time. Without any grant, missing settings are a first start, and nothing is refused.
- A delivery that runs is held in a way that the system frees after a crash, such as a lock on one
  file for each delivery at once. A list on disk would keep dead ones.
- Once an end was seen to pass, that is stored. Setting the clock back does not undo it. It is stored
  also when the person hears another word, such as `paused`, unless that is `unreadable`. This note is
  all that receiving writes in the grant: under the lock, in the record as it is then, and never in
  one that was read before.
- If the clock was wrong once, a last use can lie in the future, and `clock` would hold for as long.
  When the person makes a new grant, the time of the last use and uses with a later time are moved
  to now. They still count. Uses that were forgotten while the clock was ahead do not come back
  ([G4](#g4-counting)).

| Peer | The lock |
| --- | --- |
| Rust | `State::alone` is a mutex. It takes the file lock of `Storage::exclusive` as well (`flock` or `LockFileEx` on `lock` in the state folder). That one says "locked" also on a drive without locks, so a grant takes a second lock, `grants.lock`, which fails there. A storage without `Storage::directory` has no grants. A delivery that runs holds `running-PEER-N.lock`. An offer or a running delivery waits 10 seconds for both locks. Then the person is asked, or the delivery stops. One look at a time waits there, so offers that were given up do not use up the threads for files. A person's own change, such as a revoke, waits for as long as another program holds the lock, unless the app set a limit with `Files::wait_at_most`. The command gives up after 10 seconds, and then nothing was changed |
| Python | `Records` holds `records.lock` for each grant decision or write, between threads and processes. If a grant decision cannot get the lock in 10 seconds, the person is asked. A single pairing record can be read without the lock. On Windows, if the peers folder exists, each such read first waits up to 10 seconds for the lock so a writer can replace the file |

### G6. While it runs

- **Just before `accept`** the receiver repeats the whole check of [G3](#g3-covered-or-asked), with
  the same words in the same order. What this offer counted and holds itself does not speak against
  it, and a retry that was free stays free, also if its 24 hours run out in between. So it asks as `not_local` if a local grant lost its last local path, as `free_space` if the room went,
  and as `folder`, `paused`, `ended`, `unreadable` or `revoked`, which is also the word for a grant
  that was replaced. The use is given back and **the person is asked about this same offer**. `"busy"` would not do: the Python peer tries again after it, but the `peerdrop` command
  does not. If the pairing has ended, nobody is asked: the answer is `"unauthorized"`, as without a
  grant (§11.3).
- **During the transfer** it looks at least once a second. If the grant was revoked, paused,
  replaced, has ended or cannot be read, or the pairing has ended, the receiver cancels (§6.7).
  What was saved stays, and unfinished files go.
- **If the last local path goes** under a grant for the local network, the receiver pauses where
  both peers have `pause`, and closes the connection otherwise. There is no fallback to another
  path. A retry is decided anew. A moment with no path at all is not this: a connection can have none
  while it changes paths. No bytes come then, and QUIC ends the connection if no path follows.

| When it changes | What happens |
| --- | --- |
| The receiver is not running | The change is a local write. The next start reads it |
| The sender is offline | It is not told. When it comes back, the rest of its delivery is asked about |
| Another device asks for it | There is no message for this. That device must show "pending", never "stopped" |
| The inbox or the route setting changes | A grant keeps its own folder and obeys the receiver's route policy. Even “from anywhere” stays on the local network with `serve --route-policy local_only`. `--local` alone still allows direct connections over a VPN or public IP |
| An old state folder is restored | A revoked grant can come back. The list shows it |

### G7. The folder

- The grant keeps the resolved path and the identity of the opened folder: its file number and
  creation time. A device number is no part of it, as that can change at a restart. Where a system
  does not give both, no grant can be made.
- For each offer the receiver opens the folder, **makes nothing**, follows no link at its end,
  compares the identity, and only then touches anything in it. It saves through that same open
  folder. A folder that is missing, replaced or now a link is `folder`.

A grant MUST refuse the folders below, when it is made and again at each offer. New files there
could change how the computer behaves, although nothing is replaced. Compare opened folders, not
the text of paths: a link or another spelling may lead to one of them.

| Refused | How to tell |
| --- | --- |
| The root of a drive or file system | Its parent is itself, or is on another file system. This also refuses a Btrfs subvolume |
| The home folder of the user, or one that contains it | The same folder as home or one of its parents. Home is **both** the folder that the environment names (`HOME`, on Windows `USERPROFILE`) and the one of the account, as they can differ. One that is unknown or does not exist is left out. If none is left, no grant can be made |
| PeerDrop's state folder, one that contains it, or one inside it | The same folder as the state folder or one of its parents, or the state folder is a parent of it. An app names its own state folder too |
| A place for settings below a home folder | In its resolved path below either home, a name starts with a dot, or the first one is `Library` (macOS) or `AppData` (Windows), compared without capitals. Programs that start by themselves and SSH keys live there |

The last row is a list and not a proof. The person still has to choose a folder that nothing runs
files from.

### G8. The route

A path is local as §9.1 says. For a local grant it has to be open **now**. A path that was there some
seconds ago does not count, although it does for the question of who may ask. The receiver waits up
to 6 seconds for one, and then asks.

This proves that the device is on the same network. It does not prove that every byte stays off a
relay, because the sender picks the path. If both devices also share a VPN, the connection can move
to that and close its local path. The receiver then pauses as in [G6](#g6-while-it-runs), although
the local network still works. A retry is decided anew. The local network is any network that both
are on, also in a café.

If the VPN answers first, the sender can also close the local path before the receiver decides. It
then asks as `not_local`. With two computers at home that both run Tailscale, this happened to about
one in ten deliveries of a newly started sender ([#181](https://github.com/Today20092/peerdrop/issues/181)).
So a sender SHOULD keep to a local path that is not much slower. In the Rust library a `Node` with
the feature `unstable-receive-grants` gives a local path a 15 ms head start. IPv6 gets another
3 ms, and switching between direct paths takes a gain of at least 5 ms after both adjustments.
So an IPv4 local path can replace an IPv6 VPN path when it is up to 7 ms slower.

**From anywhere** needs no local path. The screen MUST say in plain words, before the person says
yes:

- a lost, stolen or taken-over phone can put files on this computer from any place
- the receiver can be found and reached from outside
- a relay may carry the bytes. It cannot read them, but it sees sizes, times and addresses
- large files can arrive on a metered connection

After that choice, use `State::grant_receiving_on` with `Routes::Anywhere` in Rust,
`grants.make(..., routes="anywhere")` in Python or `grant add --from-anywhere` in the command.
`State::grant_receiving` and the other two without the option make local grants, even when
replacing an earlier grant. Older programs that know only `local` treat `anywhere` as unreadable.

### G9. A saved file is worth no more

A file that a grant let in gets the same mark of a download (§9.2.1), the same modes and the same
new name if one is taken as a file that a person accepted. A grant never replaces a file, sets an
execute bit, makes a link, or opens or runs anything. It also reads nothing for a sender: reuse of
earlier files (§9.6) is off.

### G10. What the person sees

- **A list of grants.** Each has its device, folder, routes, end and state: `active`, `paused`,
  `revoked`, `pairing_ended`, `ended`, `clock`, `folder` or `unreadable`. While all are paused, one that
  covers nothing anyway still shows its own word, so that nobody turns on more than they see. It shows the last use, the
  deliveries and bytes used of the last 24 hours beside their limits, and what runs now.
- **A notice** for each delivery that a grant accepted, with the device and the folder.
- **A question** that a grant did not cover says why, with the word of G3.
- **A reminder** every 90 days that names the active grants and marks those without a use since. It
  ends nothing. A bare command line shows it in the list and when `serve` starts.
- **Stop:** revoke one, or pause all. Paused grants stay paused after a restart, until the person
  turns them on.

**For apps.** `offered` means that a person must answer, so a grant sends none. The
[draft application contract](../../bindings/application.md) gets one more event,
`accepted_by_grant`, with the items. It comes in place of `offered` and `accepted`,
and nothing that exists changes. What of it becomes stable is the
owner's decision.

**After a pairing**, an app can ask once, "Is this your own device, and may its files arrive
without asking each time?" Pairing alone gives no grant ([G1](#g1-what-a-grant-is)).

1. Ask when the pairing is stored, at `Host::paired` or when `Pairing::confirm` succeeds. Don't store
   the answer or guess from the device name.
2. Only after a clear yes to both, ask for the folder, expiry and whether to allow files only on
   the local network or from anywhere.
3. Show the whole grant, with the four warnings of [G8](#g8-the-route) for "from anywhere". Only the
   yes to this makes it, with `State::grant_receiving` or `State::grant_receiving_on`.

## Who can do what

| Who | New with grants |
| --- | --- |
| A stranger, or another key with a paired peer's name | Nothing |
| A paired device without a grant | Nothing |
| **A device with a grant** | **It skips the question.** It can write new files into one folder, within the limits. It reads, replaces and opens nothing. It can tell that it has a grant, because the answer comes at once |

## Where an unattended agent stops

An open question is **consent required**: the `offered` event in
[the application interface](../../bindings/application.md#lifetime-and-order), or `asked` from
the command. The command marks `approve` and `decline` as needing `approval`
([serve.rs:623](../../../crates/peerdrop-cli/src/serve.rs#L623)), and its
[skill](../../../crates/peerdrop-cli/skill/SKILL.md) says to ask the user first.

An unattended agent must report the question and stop. It must not approve, pair, create a
token or grant, or widen one. If nobody answers, the sender gets `no_answer`, not a no. A
refusal ends once with `declined` and the real reason, such as `user_declined`, `no_answer`,
`unauthorized` or `token_used_up`. A prompt ID belongs only to that question.

**This is a rule, not a lock.** Any program that can run the command in the receiver's home
can also run `approve` or `token create`. A real lock needs the host to keep the agent away
from that home, or an approval surface that the agent cannot drive.

Making a grant, turning paused grants on again and choosing "from anywhere" need the user's
approval too, and the command marks them so. Keep identities, folder names and authority out of
telemetry.

## A LAN PIN, compared with a grant only

| | Reusable LAN PIN | One-use [spoken code](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair) (exists, off) | Grant for a paired peer |
| --- | --- | --- | --- |
| Names the sender | No | Only for that meeting | Yes, by key |
| Bounds folder and size | Not by itself | One offer, the normal prompt | Yes |
| Can be guessed | Yes, needs attempt limits | Three guesses, stored | No secret |
| Take back from one person | No, all must get a new number | Not needed | Yes |
| Effort for the person | Type a number | Say a code each time | Pair once, grant once per person |

[LocalSend's PIN step](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L157)
is easy to understand. A PIN flow would need its own review of entry, recovery, sharing,
revocation, accessibility and abuse. Never put a PIN in a URL, log, command line or grant
record.

## Threats

| Threat | Answer | What remains |
| --- | --- | --- |
| A copied link with an unattended token | Short expiry, `--first-peer`, use and byte limits, `token revoke` | The defaults set no use or byte limit |
| A stolen paired device or copied key | Local routes by default, daily limits, unpair | It cannot be told from the real one |
| A grant with no end date that was forgotten | List, last use, reminders, a notice per delivery, one pause for all | A person who ignores them keeps it open for good |
| A granted device fills the disk, day after day | Daily limits, and the free-space floor, below which a grant writes nothing | Up to the floor, over many days |
| A grant "from anywhere", and the phone is lost or taken over | Explicit choice, daily limits, notices, unpair | It writes from anywhere until the receiver learns of it |
| Someone picks "from anywhere" without knowing what it means | Local is the default, and the screen says the risks | The choice is the person's |
| A granted peer sends harmful or too many files | Narrow folder, limits, mark of a download (§9.2.1), no opening | The content is not checked |
| Two offers race for the last use | One locked step checks and counts, also between processes | – |
| One delivery id is used again and again | [Only the same delivery is free](#g4-counting) | An offer that breaks off can be sent again for free, but brings only what was counted |
| The limits are emptied by a new grant or a new pairing | Uses belong to the device | – |
| The clock is changed | Set back: the person is asked. An end that was seen stays | Set forward, a new 24 hours open early |
| The chosen folder changes how the computer behaves | [Refused folders](#g7-the-folder) | A folder that a program runs files from, such as a code project, is the person's choice |
| Revoke at the same moment as an approval | A grant is read again just before `accept` | A token is watched once a second ([serve.rs:1171](../../../crates/peerdrop/src/serve.rs#L1171)), so `accept` can leave in that second |
| The store cannot be read during a transfer | A grant stops | A running token transfer goes on until a read succeeds (same code) |
| An old state folder is restored | The list shows what is active. Only an end date bounds it | A restore can bring back a revoked grant or token, for good if it has no end |
| The folder is swapped for a link | The identity of the opened folder is checked for each offer | The command opens a token's folder by its path each time ([serve.rs:425](../../../crates/peerdrop-cli/src/serve.rs#L425)) |
| An agent approves or grants by itself | The rule above | Not enforced |

## Open questions

1. Are the starting limits and the 90 days right? They start as in [G1](#g1-what-a-grant-is). The review looks at them again.
2. Should an unattended token stop new writes at expiry, as a grant would, or keep §8.4?
3. Should a new token without `--uses` or `--max-total-bytes` warn?
4. Should the command record the token in `list --served`? Today it records no token
   ([serve.rs:193](../../../crates/peerdrop-cli/src/serve.rs#L193)).
5. How can a host show that an approval came from a person?

## Evidence and gate

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/{test_v2_pair,test_v2_pair_consent,test_v2_grant_limits}.py
PEERDROP_CLI=/absolute/path/to/peerdrop uv run --frozen --project interop/python pytest -q interop/python/tests/test_app_contract.py -W error
```

The [live prompt tests](../../../interop/python/tests/test_v2_pair_consent.py) observe no file
or partial before approval, decline, timeout, an accepted offer, unpairing, a separate valid
token and its revocation across restarts. The
[pairing scenarios](../../../interop/python/tests/test_v2_pair.py) include a change during an
offer or a blocked read. The application checks exercise refusal and cancellation. They
establish the **current** boundary only, and none of them covers a token across a change of network.
[`test_receive_grant_cases.py`](../../../interop/python/tests/test_receive_grant_cases.py) plays the
cases on the store of the Python peer, and
[`test_v2_receive_grants.py`](../../../interop/python/tests/test_v2_receive_grants.py) runs grants
between real peers. The
[tests of the Rust store](../../../crates/peerdrop/src/v2/grants/tests.rs) run the same cases, and two
programs on one store. [Two Rust peers](../../../crates/peerdrop/tests/v2_grants.rs) then use a grant.
[`live_v2.py`](../../../interop/python/live_v2.py) has Rust on one side and Python on the other, both ways:
covered, not covered, revoked during a transfer, and from anywhere over a simulated nonlocal path.

### What an existing push token can do

The [scoped token tests](../../../interop/python/tests/test_v2_grant_limits.py)
run two Python peers with a paired sender and a dedicated inbox. The receiver's application
asks in these tests. The first offer stays at its prompt while a second delivery arrives. Run
the same cases with one use remaining, then separately with a budget of five bytes.

| Step | Expected result under [§8.4](../peerdrop-v2.md#84-what-an-issuer-can-limit) |
| --- | --- |
| Grant names another peer, has expired or cannot cover the item | Respectively `token_invalid`, `token_expired` or `token_used_up`. No prompt or file. Pairing supplies no fallback. |
| First delivery awaits a decision | The other delivery sees `busy`. Only the first offer prompts. Neither writes bytes. |
| Decline the first offer | Release its reservation. A new delivery of the same size needs its own answer. |
| Approve one offer and restart | The same delivery can recover the saved result. No additional file or prompt. A new delivery sees `token_used_up`. |
| Reuse the delivery with a different digest at the same length or a valid grant for another folder | `delivery_conflict`. The single saved file remains in the original inbox. |
| Choose only the two-byte item from a five-byte offer, then restart | Three bytes remain. A four-byte offer is too large. The skipped three-byte item fits in a fresh delivery with a fresh prompt. A further byte is refused. |

### The slices

Each is a pull request that can be merged alone.

| | What | Where |
| --- | --- | --- |
| 1 | These rules and the cases | This page |
| 2a | The Rust library, behind the feature `unstable-receive-grants`: the store, its lock, the folder check and the decision | `v2/grants.rs`, `state.rs`, `dir.rs`, `v2/trust.rs` |
| 2b | Its use when an offer comes, local network only. An app says yes in `Host::receive_grants`, hears of each one in `Host::granted`, and finds the word of G3 in `Incoming::not_covered` | `v2/grants/serve.rs`, `v2/serve.rs`, `serve.rs`, `folder.rs`, and `path_choice.rs` for the sender |
| 2c | The [random tests](#what-the-random-tests-check) of the Rust library | `tests/v2_grant_model.rs`, which is new |
| 3 | The Python peer, from this page. Then Rust and Python together, both ways | `v2/trust.py`, `v2/receive.py` |
| 4 | The command, only with an experimental option, and the event for apps | `peerdrop-cli` |
| 5 | Both peers run “from anywhere, by choice”. The command shows the four warnings before approval and repeats them when it makes the grant | [G8](#g8-the-route), `grant add --from-anywhere`, `live_v2.py` |
| 6 | The specification: [§11.13](../peerdrop-v2.md#1113-files-without-a-question-receive-grants), and a pointer to it in §11.3 | `peerdrop-v2.md` |

**Slice 6 comes before slice 4.** Without it, §11.3 says that a paired peer's offers still ask the
person, and that no unpairing takes a grant back. Slice 6 does not change §9.1. Slice 4 adds a
test that fails without that section and the pointer.

**Existing code that a grant cannot use as it is:** `Folder::open` makes a missing folder, follows a
link and clears old partial files before anybody could look which folder it is.
`Incoming::is_nearby` also counts a path of some seconds ago. Without a token, links and execute
bits are applied once the person turned them on. Python's `os.stat` gives no creation time on Linux,
so the Python peer has to ask the system (`statx`) itself.

### What the random tests check

Each peer has its own model, written without reading the other. Both make, replace, revoke and
pause grants in random order. They unpair devices and pair them again, send two offers at once and retry with some or all of the items, even
a day later. They also swap the folder, move the clock, restart the receiver and simulate a
crash between the count and `accept`.

A second process works on the same store. It revokes, makes and pauses grants, unpairs, and takes
offers at the same moment as the first one. Together they have the limits of one.

The short run uses a fixed seed. Both models try both routes, including offers from another
network. The long Rust run also waits for a local path that never comes. Run it by hand with the seed from a failure to replay that round. The
job `model-nightly` runs both long ones for nine minutes. The nightly workflow separately checks
that a build without the feature still asks.

```sh
cargo test --locked -p peerdrop --features unstable-receive-grants --test v2_grant_model
GRANT_MODEL_SEED=181 cargo test --locked -p peerdrop --features unstable-receive-grants --test v2_grant_model grant_model_long -- --ignored --exact --nocapture
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_grant_model.py -q
GRANT_MODEL_SEED=181 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_grant_model.py::test_grant_model_long -q -s
```

| Rule | What it says | Planted mistake |
| --- | --- | --- |
| `only-its-device` | A file without a question comes only from that key, under that pairing, into that folder | The pairing time is not compared |
| `limits-hold` | No order of steps passes a limit in any 24 hours, unless the clock was set forward | A known `delivery_id` is free whatever it brings. A use that counted only some items makes a retry free. Uses are kept with the grant |
| `else-ask` | What is not covered is asked about. It is never refused or cut because of the grant | An offer over a limit is declined |
| `ended-stays-ended` | Nothing brings back a grant that was revoked, ended or replaced | Counting writes the grant record |
| `asked-stays-asked` | A grant never finishes a delivery that a person accepted | The note stays when a person accepts the delivery |

Plain tests cover every case of the table, two processes on one store, a link that is swapped in at
the folder and inside it, a store that cannot be read, a path that goes during a file, the marks and
modes of a saved file, and that nothing changes while the experiment is off.

### What must be ready first

**Before it is on by default, or anybody calls it safe**, both of these are needed. Building it and
trying it, off by default, needs neither.

1. **The review of pairing** ([#169](https://github.com/Today20092/peerdrop/issues/169)), as
   [the extension rules](../../extensions.md#promote-it) say. A grant stands on pairing.
2. **A separate review of grants**, with its result recorded there. A grant is a new way to get
   access, and the review of pairing does not cover it.

Until then, every text about grants says that they are an experiment that nobody has reviewed.
A person who uses it also needs **a sender that keeps one identity**: an app that can pair, or the
command with `--to` and a paired peer ID. A send with a link has a new identity each time.

It belongs in the library's public API ([ADR 0001](../../adr/0001-public-transfer-api.md)). A grant
needs a receiver that is running; it is not offline delivery.
