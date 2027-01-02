# Holding a file on a chosen device

**Draft for [#184](https://github.com/Today20092/peerdrop/issues/184), 2026-12-27.**
Settled for building in [#263](https://github.com/Today20092/peerdrop/issues/263), 2026-12-30:
[the five rules](#the-five-rules), [what others can learn](#what-a-holder-and-a-stranger-can-learn-or-do)
and [the slices](#build-it-in-slices).
[ADR 0003](../../adr/0003-offline-delivery.md) accepts the experiment. Nothing here is
required for v2.0. [Slices 1 to 7](#build-it-in-slices) cover signed permissions and results,
giving and withdrawing permission, reserving space, sealing and opening a file locally,
hand-off through `held`, the pickup, and trying R directly while H keeps its copy on standby
([§11.11](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold)). No person outside the project has reviewed
the cryptography.
The [v2 specification](../peerdrop-v2.md) still governs every ordinary transfer. See [alternatives and precedents](../../research-holding-2026-12-27.md).

## The promise to the sender

A phone can go offline after its chosen desktop confirms that it can deliver a
sealed file without the phone. The desktop needs to be reachable by each endpoint
at different times. Only the recipient can say the original file was saved.

| A 10 GB video | What the phone can say | What happens next |
| --- | --- | --- |
| Desktop has exactly 10 GB free and the sealed file needs more | Keep the phone online | Decline before reading the video. Direct sending still works. |
| Desktop has the room and has stored 5 GB when Wi-Fi drops | Copy interrupted | Keep the original. Resume on reconnect after checking the partial copy. |
| The recipient accepts directly at 5 GB | Sending directly | Stop feeding the desktop. Keep its partial briefly in case the direct transfer breaks. |
| The desktop confirms a complete hand-off first | Held on Desktop until the displayed deadline | The phone may disconnect. The desktop can offer the file later. |
| The recipient saves it but the reply is lost | Save unconfirmed | Ask for the same result again. Never save a second copy just to get a reply. |

These are test expectations. A holder can lose data or go offline.
Keep originals under the owner's normal policy. Holding offers no backup guarantee.

## Smallest useful trial

One known-size, reopenable file, one sender S, one holder H and one recipient
device R. An album uses independent items with separate outcomes and quota accounting.
[Several holders](#several-holders-for-one-small-file) came later, for small files only.
No atomic album, delegation to another holder, public directory, intermediary
sign-in, permanent sync or provider fallback. Direct retry and sender-hosted fetch
cover peers that can overlap. A relay carries live traffic and gains no storage rights.

Before S goes away, the apps must already know how H and R can contact each other
using an allowed route. Use existing authenticated sessions and peer discovery.
H initiates pickup when R is reachable. No assumption that an offline R received a
link from S. If all three cannot establish the following permissions, keep the job local.

- S explicitly chooses H and R. H authorizes S to use a bounded amount of its storage.
- R has already signed a [permission](#1-the-recipients-permission) for this S, either for
  one named H or for any holder that S picks. A paired device, a greeting or an
  ordinary inbox grant alone is insufficient. The folder that R saves to stays in
  R's own records, because H would read it in a permission.
- Check current permissions, identities, local blocks and route restrictions on each leg
  before reserving, resuming or releasing bytes. R still controls its final save.
  Refuse unverifiable authority or time. Offline revocation can take effect remotely
  only when learned or when the permission expires. Exclude routes whose policy cannot
  be enforced independently on both legs.

## The five rules

S is the sender, H the holder and R the recipient. Each consent is off until its person
gives it. "The app" is the program that uses the PeerDrop library.

| Consent | Who gives it | Default | How it is taken back |
| --- | --- | --- | --- |
| Use this holder for this send | S, by choosing H | No holder | S sends `stop`. New sends stop at once |
| Use my space | H, by its app's answer to each `reserve` | `denied` | H answers `denied`, and may drop what it has. S reads `dropped` |
| Reach me through this holder, or through any that this sender picks | R, for one S at a time | None | R [ends its live permissions](#taking-it-back). From then on R refuses every copy that comes under them, also from an H that never heard of it |

### Signed statements

R signs two things that H passes on: a permission and a result. S signs one: the
proof of a placement. [§11.11](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold)
has the bytes, signers and fields of all three.

A signature is chosen over a keyed digest because H and S must both check it
while R is offline, and neither may be able to make one.

### 1. The recipient's permission

**Rule.** S uses a holder for R only under a permission that R signed before it went
offline. It names one holder, or it says `any`: any holder that this sender picks.

It has an ID, the largest sealed size of one placement, and an end after at most 90 days.

**Who consents.** R's person allows one S, with a switch that is off. `any` is a second
switch for that S, also off. Its text has to say that devices R has never heard of
will learn R's peer ID, its address and when it is online. Pairing gives neither. While
a switch is on, R signs a fresh permission when it meets S and less than half of
the time is left. A renewal never turns a named holder into `any`, and never goes
past an end date that the person set.

**How it travels.** R gives it to S in an `allow` message on their own session. S takes one only
from a peer that its person knows, because a stranger could fill its disk. S shows it to
H in `reserve`. H gives it back to R in `present`. It isn't secret: whoever finds one
can't use it without S's key.

**How H checks it, with R offline.** All of these hold, else `denied`:

1. The statement is valid. The `recipient` that `reserve` names signed it, and it names the same one.
2. `sender` is the peer at the other end of this session.
3. `holder` is H's own peer ID, or `any`.
4. `sealed_bytes` is at most `max_sealed_bytes`.
5. H's clock is known. `signed_ms` is at most 10 minutes ahead of it, and `expires_at_ms` is
   later than it. H cuts the deadline of the placement to `expires_at_ms`.

S runs the same checks first, so that a stale permission costs no connection. H
can't learn that R took a permission back. That costs only H's space, because
**R decides again when H comes**.

**How H finds R.** By R's peer ID, with a lookup that both route policies allow
([§5.1](../peerdrop-v2.md#51-the-four-policies)), or on the local network. No message carries R's
address: it would be old by the time H needs it, and it doesn't fit beside the key for
sealing. A named holder may also use what it knows from its own contact with R.

| R's route policy | A named holder | A holder that R never met (`any`) |
| --- | --- | --- |
| `auto` | Finds R in the public lookup, where the Rust library publishes R's relay | The same |
| `direct_only` | Only at an address that it knows, or on the local network. The library looks others up under this policy but doesn't publish R | **Not possible.** R's library refuses to sign `any` |
| `private_only` | Only if it uses the same private lookup or relay, or finds R on the local network | **Not possible.** R's library refuses to sign `any` |
| `local_only` | Only on the same local network | **Not possible.** R's library refuses to sign `any` |

So `any` works only under `auto`. If R changes its policy later, it lets no unknown holder in while
that holds. An app that turned publishing off can't offer `any` either. An H that can't find R sees
"unreachable", tries again with growing waits, and frees its space at the deadline.

**How R checks it.** H may be a stranger to R. [§9.1](../peerdrop-v2.md#91-who-may-offer) makes
R refuse strangers from other networks, so this is a new way to reach R, and it stays
narrow. A live permission that names H lets in H alone. Only a live one for `any`
lets in peers that R doesn't know. Either may send `present`, and after `ready` the one offer that
fits it, nothing else. Admission is checked even on a retry. As in §11.11, verify R’s permission,
S’s proof, the envelope digest and the binding first. For this exact placement repeat a stored
result without checking time or using a private key. Never open the file again for a repeat.

Only for new work require current authority, a known clock, valid times, an allowed route,
unblocked peers and space within S’s limits. Over a limit answer `later`. If only the permission
id is no longer live, sign `withdrawn`. Other failures end the session without a reason.

**What R counts against S.** S can make as many holder keys as it likes and sign for each, so
a limit for each holder stops nobody. Once the proof is valid, R counts for the S that
signed it, over all holders and permissions together. Recommended:

| For one S | Limit | Over it |
| --- | --- | --- |
| Open prompts | 1 | `later`, without asking |
| Placements that R said `ready` to, without a result. One stops counting after 15 minutes without verified progress, so that a silent holder doesn't block the others | 8 | `later` |
| Checked `present`, also refused ones | 60 in an hour | `later`, without reading the envelope |
| `declined` by R's person. A "no" to one file counts once, [also for its other copies](../peerdrop-v2.md#pick-up-by-the-recipient) | 3 in 24 hours | No prompt for the next 24 hours. Stored, so a restart doesn't clear it |

A `present` for the same `hold_id` counts for S once an hour at most. Otherwise a holder
could use up S's limits by repeating itself. Its repeats, and every `present` with a bad proof,
count for the session and its address under the limits of §9.1 for strangers, which hold as well.

| When | What happens |
| --- | --- |
| S loses the permission | No holder is used. R sends its newest one again each time they meet |
| R loses its records | Every earlier permission counts as taken back |
| It expires | No new `reserve`. A placement never outlives its permission |
| R takes it back | See below |
| S, H or R restarts | R's live and revoked IDs, and S's permission, are on disk before anyone is told |

#### Taking it back

A renewal leaves the older permission valid until it expires, so R can have several live ones for
one S. Only beyond the 32 that S has room for, R ends the oldest that a newer one for the same holder
replaced. R stores for each ID its S, its holder or `any`, its size and its end. Each act ends **every** live
ID in its row, not only the newest:

| R's person | Ends these live permissions |
| --- | --- |
| Turns off the switch for S | All for S |
| Turns off only `any` for S | All for S that say `any`. Those that name a holder stay |
| Takes one named holder away from S | All for S that name this holder |
| Unpairs or blocks S | All for S |
| Unpairs or blocks H | All that name H, for every S. R also refuses H under `any` |
| Lowers the size, or sets an earlier end date | All for S that allow more than the new choice. R signs a new one |

R marks them all as ended in one stored step, before the switch shows off. A pickup that runs under
one of them stops. Then R sends S one `revoke` for each, and repeats it until S answers
or that permission has expired. S stops using it, and stops its placements under it.

**The door shuts with the last one.** After R's last live permission for `any` has ended, R lets in no
unknown holder, also not to tell it so. Such a holder sees "unreachable" and frees its space at the
deadline, or earlier if S stops it. S learns it from `revoke`. So `withdrawn` reaches a holder only
if R still lets it in: R knows it, or another live permission does. Keeping the door open for old
permissions was the other design. It is refused because "off" then wouldn't mean off.

A permission that S alone could write, for "any holder", was the other design. It is
refused because R's address and presence are R's to give.

### 2. The recipient's signed result

**Rule.** Only a result that R signed can end a send. What H says by itself never does.

| `outcome` | R says | S then |
| --- | --- | --- |
| `saved` | The file is verified and durably saved | Ends the send as saved |
| `declined` | R's person, or a rule that they set, doesn't want this file | Ends the send as declined. A new try needs S's person |
| `withdrawn` | R no longer takes copies under this permission. It says nothing about the file. Not every holder [can still get it](#taking-it-back) | Keeps the send, for a direct delivery or another permitted holder |

Nothing else is signed. No answer, no room, busy and a failed write are not final:
R says `later` and H tries again until the deadline. An unknown `outcome` is no result.
A recipient that can't confirm a durable save, such as a browser, can't take part yet.

**Who consents.** `declined` needs a person's "no", or a rule that they set. Silence and
a closed window are `later`.

**How it is checked.** R signs only for a placement whose proof it verified, so H can't make
it sign for something else. R stores the result before it sends it, keeps to one result for each (`sender`, `hold_id`),
and repeats the same bytes when asked. H checks signature, `recipient`, `sender`,
`hold_id` and digest, stores the result, deletes the sealed file and passes the bytes on. S makes
the same checks against its own record, whoever brought the result. `signed_ms` is R's
clock and only for display. If S ever holds two valid results for one (`sender`, `hold_id`), `saved` wins.

| When | What happens |
| --- | --- |
| H says "declined" or "saved" without a valid result | S shows "unconfirmed" at most, and the send stays open |
| The result is lost on the way | H repeats it to S, and R repeats it to H |
| H is gone, or keeps the result back | S asks R itself with `status` when they next meet |
| The deadline passes first | H and R keep the result 30 days longer, without file or names. After that S shows "unconfirmed" for good |
| S stopped the send, and R had already saved | S gets the result. The save wins |
| R restarts between saving and signing | R follows the order of §9.3. It signs `saved` only when its records and disk prove it |

H sees the outcome. It could be encrypted for S, but H then couldn't tell a real result
from an invented one, and has to know when to delete.

### 3. The holder's app decides first

**Rule.** H reserves nothing, on disk or in its count, before its app said yes to this request.
An app that sets no such decision answers `denied`.

The library checks the frame, its two switches, whether it knows the `hold_id` already, the limits for
strangers, and then the five points of rule 1. Only then does it ask the app. The app gets S, R, `sealed_bytes`, the
deadline, whether the permission names H or says `any`, and what is reserved and stored
now, in all and for this S. It answers one of:

- **allow**, optionally with an earlier deadline and a speed limit;
- **full**: not now, whatever the reason (space, count, data for today);
- **denied**: not this request.

Turning holding on needs a total in bytes and a number of placements for all senders, which the app
sets and the library checks. The app's answer can only be stricter. After "allow", the library checks everything again and reserves space and count in one step: a
person may have turned holding off or unpaired S meanwhile. If another request took the room, the
answer is `full`. Free space is what the disk has now, less what is reserved and not uploaded yet. The app has 10 seconds, because this is a rule
and not a question to a person. After that nothing is reserved and H gives no answer.

**Strangers.** A holder that takes unknown senders says so in its app, off by default. It lets
a stranger open a session for `reserve`, `commit`, `status`, `stop` and the one reserved upload.
Its ordinary inbox stays closed to them. A permission doesn't protect H from abuse:
anybody can make two keys and sign one. H is protected by its limits in all, by
address and for each sender, which hold before anything is stored. Limits for each
sender alone don't stop somebody with many keys. The switch for strangers needs a total in bytes for all
of them together, which the app sets as a part of the total for everybody: a limit in number alone lets one huge request take all
the room. They also get at most half of the placements, because a small holder could otherwise be full of
strangers with one byte each. One person can still fill the strangers' places, as many IPv6 networks belong to one line. The
limits protect H's disk and the senders that it knows, not strangers from each other.
[§11.11](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold) has the numbers.

An app that holds many small files sets [limits of its own](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold)
for strangers: `HoldRoom::strangers` in Rust, `Totals.strangers` in Python. These are the numbers of the trial in
[#637](https://github.com/Today20092/peerdrop/issues/637), for a computer that holds only for others.
They are an example. Without them the library keeps to the numbers of §11.11.

| For strangers | Files | Sealed bytes | In a day |
| --- | --- | --- | --- |
| All together | 200, so 400 placements in the room | 1 GB | – |
| One sender | 20 | 51 MB | – |
| One address | 20 | 51 MB | 102 MB |
| Everybody over a relay or from an unknown address | 40 | 200 MB | 400 MB |

- **25 MB for one file, and 48 hours:** the app checks these when H asks it. It compares with the sealed
  size of a 25 MB file, 25,000,384 bytes, so that a file of exactly 25 MB fits.
- **51 MB and not 50:** two such files need 50,000,768 bytes. For the same reason 102 MB in a
  day, for four of them.
- **The fair share is on.** Past half of the room, a sender with a file here gets no second one, and a
  whole network counts as one address.
- **To keep room for the senders that H knows,** the app sets the bytes for strangers below the bytes of the room.
- **A restart of H starts the count for each address and the bytes of the day again.** Addresses are in
  memory only, because a list of strangers' addresses on a volunteer's disk would be worse. The limits
  in all and for one sender hold over a restart.
- **The bytes of a day are what was reserved.** Interrupted uploads can send up to three times as much.

**Speed.** The app can set bytes per second for one placement and for all, also while one runs.
H slows down by reading or writing less, so nothing changes on the wire. The lowest limit
is 16 KiB/s, so that a slow transfer doesn't look like a dead one (§3.4). `reserved`
may carry `max_rate`, so that S can choose another holder for a large file. The library
reports bytes in and out for each placement, which is what a data limit counts.

| When | What happens |
| --- | --- |
| No upload starts, or it stands still | An unused reservation ends at its timer. During upload measure 15 minutes without verified progress by elapsed time |
| The app changes its mind | It can drop a single placement. H removes the file and reports `dropped` for a committed copy, `unknown` otherwise |
| H restarts | It counts records and files again, and removes what expired, before it answers anybody |
| H's person turns holding off, or strangers off, or unpairs S | Show the number of affected held copies first. Drop the affected reservations, uploads and held files. S learns `dropped` for a committed file while the terminal record lasts. A file awaiting deletion stays charged and inaccessible |
| H's clock was set back | A reservation that would end more than 15 minutes from now has ended. This and the 15 minutes are only for a reservation: a placement with an upload on its way or a stored file doesn't disappear because the clock moved |
| The same `reserve` comes again | For a placement that H has a record of, its current state, without asking the app or counting twice. Other values under that `hold_id` are `denied` and change nothing. H stores nothing after `full` or `denied`, so it decides again |

### 4. Full, denied and unreachable

**Rule.** The library gives the app one of these, and never folds two into one. It doesn't
choose the next holder: that is the app's.

| Answer | From | It means | May the app try the next holder? |
| --- | --- | --- | --- |
| `reserved` | H | Room is kept until `reserve_until_ms` | – |
| `full` | H | No room now. The same request may work later | Yes |
| `denied` | H | H won't take this request. Asking again doesn't help | Yes |
| not permitted | S's own check | No permission of R fits. H was not contacted | Yes, if one fits the next holder |
| unsupported | S's own view | H is there and doesn't have the experiment on | Yes |
| unreachable | S's own view | No connection, or no answer: none in 30 s, or H finished the stream without one, as it does for a silent app | Yes, before `commit` was sent. After it, see below |

H gives `denied` no reason, and its app may keep one for its own user. A lost answer
to `reserve` is harmless: no file bytes went, and the room frees itself. **A lost answer to `commit`
is not.** H may have the whole file. S sends the same `commit` again, asks `status` or sends `stop` until H answers. If the app
moves on before that, two copies can be out, and the library says so. R saves only one while it
has its record of the original item, see [below](#sending-again-after-unconfirmed).

### 5. Stop one placement, and ask for its state

**Rule.** The app names one placement by its `hold_id`, and can stop it or ask for its state at
any time, also after a restart and while H is away.

S writes a record before its first message to H: `hold_id`, H, R, permission, deadline and the
original item, later the digest and proof. `stop` is written there before it is sent. The
library repeats it with growing waits, and whenever H is reachable, until H
answers or the deadline is over.

| State at S | It means |
| --- | --- |
| `reserving`, `reserved`, `uploading` | S has to stay reachable |
| `held` | H has all it needs. S may go offline |
| `stopping` | Stop is stored, and H hasn't confirmed. The copy may still arrive |
| `stopped`, `dropped` | H confirmed that it has no copy. The send is S's again |
| `expired` | The deadline is over, and S never sent `commit`. The send is S's again |
| `unconfirmed` | S sent `commit`. Then H lost the placement or the deadline passed, and nobody could say what R did |
| `saved`, `declined`, `withdrawn` | R's signed result |

Each state comes with the time when H last confirmed it, and whether H can be reached now.
The library never shows an old answer as a new one.

**Who may ask.** Only the S of that placement, proved by the session. H answers anybody else,
and for an ID that it doesn't have, `unknown`. After `reserve`, S reads `unknown` as "no copy
there". After `commit` it means that H lost it, so the outcome is `unconfirmed` until R can
be asked.

| When | What happens |
| --- | --- |
| Stop while H sends to R | H ends the pickup first. If R saved already, H answers with the result instead |
| Stop before H ever saw the placement | H answers `unknown` and stores nothing. A `reserve` that arrives late gets no upload and frees itself in 15 minutes |
| H answered `stopped`, and S's stop comes again | Before `commit` H kept no record, so `unknown`: S reads it as "no copy there". After `commit`, `stopped` again, from a small record that H keeps until the deadline |
| Stop overtakes a `reserve` that waits for H's app | H answers `unknown`, and may answer `reserved` later. S then sends `stop` again |
| H stays away | At the deadline S shows `expired` before commit or `unconfirmed` afterwards. Keep the record of a possible commit until a final answer or deliberate removal by the app. H deletes by its own clock |
| S restarts | It reads its records and goes on with unfinished stops and questions. It never starts an upload again without its app |

H keeps no record of a stop for an unknown ID, nor of one before `commit`. Earlier drafts did, but strangers
could fill a volunteer's disk with those. So H refuses an upload or a `commit` for a `hold_id` that
it has no record of. That keeps a stopped placement from coming back.

#### Sending again after `unconfirmed`

S may send the same original item again. R saves only one copy as long as it still has its record of
that item, which it keeps until 30 days after the deadline. After that, or if R lost its records,
a second copy is possible. So the app asks S's person before it sends again.

## What a holder and a stranger can learn or do

This assumes that H changed its software. An honest H shows less. With the proof,
permission and placement fields, H can show anyone that S prepared a sealed file of
this exact size for R. They can check the signatures and recompute the placement digest.

H sees the exact length from the framing, the parties, placement, permission, deadline and ciphertext digest. The original delivery and item ids, name, modification time, plaintext digest and file secret stay in the encrypted envelope. H can keep a copy forever. The X25519 profile gives no protection against a future cryptographically relevant quantum computer. A later scheme needs new labels and explicit negotiation. Never reinterpret seal_key. Even the 1,184-byte public key alone for ML-KEM-768 exceeds the 512-byte signed body ([FIPS 203, table 3](https://doi.org/10.6028/NIST.FIPS.203)).

Before enabling `any` for this sender, tell R's person “Devices you have never met may learn your peer id, address and when you are online. They can keep the encrypted copy indefinitely. A future quantum computer could let them read it.” A named holder can also keep a copy. Refusing any leaves the named-holder choice unchanged.

| | Holder H | Stranger |
| --- | --- | --- |
| **Learns** | The peer IDs of S and R, and that R allows S to do this. Their addresses on a direct path. The sealed size and hence the exact original size. When it was sent, when R is online, and when and how it ended | A device that takes unknown senders does so, and whether it is full. That a device R has the experiment on, while R has a live permission for `any`. Whether R says `ready` or `later` to a file that S did seal for R with this very stranger as its holder, and R's signed result |
| **Can do** | Refuse, slow, drop or delay a file. Lie about its space, about `held` and about having deleted. Keep the sealed bytes for good and open them if R's key ever leaks. Show others R's signed permission and result | Ask a volunteer for space with keys made for it, up to its limits. Open a session to R within the limits of §9.1, while R has a live permission for `any`. Send `present` there: R checks at most 60 in an hour from one address, and says nothing to one without a valid permission and proof |
| **Can't do** | Read or change the file, its name, type or time. Make a `saved` or `declined`. Pass the copy to another holder that R would take it from. Use the permission for another sender, recipient or file. Offer R anything else | Use a permission or proof that it found. Learn whether a `hold_id` exists. Reach R's prompt by this way, or S's file. Stop or query somebody else's placement |

- **S** learns R's result and which holder has the file, but not where R saved it.
- **H and S together** learn no more than S knows, plus R's address and when it is online. This is
  the cost of `any`. S can't get more prompts out of R by making more holders.
- **Many holders of one S** can link the same S and R, by their peer IDs.
- **Every holder of a copy** learns which two devices exchange a file, its size and when. Three
  copies tell three devices. Show this to S's person where they choose the holders.
- **Nobody** can make H delete. S and R can only make the copy useless to deliver.

## Several holders for one small file

[#639](https://github.com/Today20092/peerdrop/issues/639): one file with up to three holders that
S's person names, so that it arrives although one of them is gone. The trial stops at 25 MB,
because every copy is a whole upload. [The rules](../peerdrop-v2.md#several-copies-of-one-file)
need no new message: each copy is an ordinary placement.

| The app | With |
| --- | --- |
| Leaves one copy with each holder that the person chose | `State::place_hold_file` once for each, from one snapshot. PeerDrop never adds one |
| Shows "kept by 2 of 3" | `State::hold_copies`: the holder and the state of each copy. Count the different holders with `Held` or `Standby` |
| Lets S go offline | As soon as one copy is `Held` or `Standby`, or later if the person wants more |
| Ends the send | The first `Saved` or `Declined`, or a direct save. Then `State::stop_hold_copies`, and `settle_hold` when S meets each holder |

R's person answers once and R saves one file. A later copy brings no bytes, and its holder deletes
it when it hears R's result. In the Python peer these are `place_file`, `copies` and `stop_copies`.

Not here: splitting a file into coded pieces, checking that a holder still has its copy, and
choosing volunteers. The example program below shows one holder.

## Build it in slices

One pull request each, in this order. Every slice changes the specification, schema, fixtures and
both peers together where it touches the wire. All stay off by default. The proofs use local
peers, generated files and a temporary `PEERDROP_HOME`.

| | Slice | Proof |
| --- | --- | --- |
| **1**, built | **Permission and signed result.** Sign and check both statements. No message, storage or cryptography beyond Ed25519 | Shared vectors to take and refuse: wrong signer, wrong label, swapped IDs, `holder` missing, too long, too large, expired, signed in the future, a field twice, unknown outcome. The edges of Ed25519, such as an `S` that isn't reduced and a key of small order: both peers take and refuse the same. The largest permission, with an ID of 64 characters and the later key for sealing, fits 512 bytes. Rust checks what Python signed, and the other way round. The functions are marked experimental, outside the promise of a stable API |
| **2**, built | **Give and take back.** `allow` and `revoke` between R and S, with their records | Two peers in both roles. Restart each before and after every write. Loss of either answer. Two live permissions for one S: each row of [taking it back](#taking-it-back) ends the right ones. No `any` under a policy other than `auto`. A peer without the experiment sees none of it |
| **3**, built | **Ask a holder.** `reserve`, `status` and `stop`, the app's decision, its limits, and the answers of rule 4. No file bytes | S and H: full, denied, unsupported, not permitted, unreachable, a silent app. Two requests for the last room. Restart, repeated and conflicting requests, and one that comes again after `full`. A permission of another recipient |
| **4**, built | **Seal and open.** The key for sealing in the permission, the segments, the proof and the envelope, as functions without network. Several AI models review it, each on its own | Vectors for both peers. Empty, one segment, exact edges. Start again at a segment without reading the ones before it. Changed source, moved, missing and cut segments, wrong recipient |
| **5**, built | **Hand off.** Upload, resume, `commit`, speed limit and cleanup, up to `held` | Cut at 50 %, restart H, lose the answer to `commit`. Set H's clock back and forward during an upload: the placement stays. A changed file is refused. No second full copy at S |
| **6**, built | **Pick up.** `present` from a holder that R doesn't know, resume, save, result, deadline and stop during a pickup | S is off after hand-off. All five rules end to end, each table row above. One S with many holder keys gets no more prompts. No unknown holder gets in after the last `any` has ended. A permission for another holder, sender or size is refused, also while `any` is on for another S. A save whose reply was lost stays `saved` after R takes the permission back. One saved file and its digest. Both peers in all three roles |
| **7**, built | **Direct delivery first.** Standby, how it ends, and one record for both ways | Accept directly at 50 % and just after `commit`. Direct failure, and a no. A missed renewal, a restart, a lost `stop`, and an H without standby. Never two saved files |
| **8**, all but the phone | **Show it outside.** [An example program](#try-it) that uses only the public library, and the measured 10 GB run on a phone and a desktop | Three processes: S ends after `held`, then R gets the file. The 10 GB run [on one computer](../../benchmarks/hold.md) is done, the one [with a phone](../../benchmarks/hold.md#the-run-with-a-phone) is still to do |

Slice 1 comes first because it is useful alone: an app that already carries its own messages
through a holder can show R's consent and stop believing a holder's "declined". A `reserve`
without it would have to be changed later.

## Try it

[`examples/hold.rs`](../../../crates/peerdrop/examples/hold.rs) is a whole app for S, H and R that
uses only the public library. The `peerdrop` command has none of this. Its output may change at any
time, and no person outside the project has reviewed the cryptography, so use files that don't matter.

Build both examples and pair each two of the three devices once. One listens, the other takes its link:

```sh
cargo build -p peerdrop --features unstable-hold --example pair --example hold
target/debug/examples/pair HOME listen qr        # prints a link, ends with Ctrl-C
target/debug/examples/pair HOME with LINK        # on the other device
```

Then, with the same HOME on each device:

```sh
hold HOME keep 1000000000                        # H: prints its id and link, keeps running
hold HOME choose S H                             # R: prints its id and link, waits for S
hold HOME meet R                                 # S: takes the permission
hold HOME send FILE H R                          # S: may go once it prints may_disconnect: true
hold HOME receive H                              # R: later, asks before it saves
hold HOME status H                               # S: asks how it ended
```

S, H and R stand for the link or the id of that device. A link says where the device is now. An id leads to
where a lookup on the internet finds it. With `--local` there is no lookup, so use the link that the running
program printed.
`send FILE H R --direct` also tries R itself while H has the copy on standby.
The top of the file explains `placement` and `outcome`.

Writing it showed two things that an app couldn't get from the public library. Both are there now, with the
feature `unstable-hold`: `Node::connect_paired_with` reaches a paired device with experiments listed, and
`State::hold_free` measures the disk for `Host::hold_free`.

If several programs use one holder store, all of them need a version with the lock for each upload
([#557](https://github.com/Today20092/peerdrop/issues/557)): an older one does not know it, and can still
spoil an upload of another.

## Identity and sealing

Give the original delivery an opaque ID before reading the file. Use the original
sender, direct `delivery_id`, recipient, target and item ID as the common identity
for direct and held results. Use a fresh random `hold_id` per placement. Bind it to
S, H, R, that original identity, the immutable source version and the deadline.
A handle grants no access. Never key a delivery by file name, size or time.
Use the original v2 item identity for a competing direct offer. If R cannot
link both paths to the same authorized item, disable automatic standby pickup
and reconcile with the user. The holder never queries S's direct v2 record.

Each leg has its own stable v2 `delivery_id` for the numbered ciphertext item.
Retries on that leg get a fresh `transfer_id` and keep the same peer, delivery,
target and item (§9.4). A different peer starts a different leg. Never offer
a partial from one leg to another peer. Persist these bindings before sending.

Choose a **final sealed manifest** over deriving the handle from the complete
ciphertext as [Waft does today](https://github.com/Today20092/waft/blob/ff663e974f4fd8a3d07bab58e0faa0703fce0881/docs/protocol/x-hold.md).
A precomputed root would cost a full pass before upload. Instead:

1. Calculate the exact ciphertext length from trusted length and framing overhead
   with checked arithmetic. Ask for space before any content read or encryption.
2. Stream authenticated segments from a stable source with bounded buffers. Record
   enough protected state to reproduce identical ciphertext for that version after
   restart. If the source or sealing state cannot be proved unchanged, abandon the
   placement. Never encrypt changed input under reused segment key/nonce pairs.
   A one-shot stream, mutable file without a snapshot or unavailable phone permission
   can make this trial ineligible. Do not silently spool the file.
   Give each fixed-size segment its own key or nonce from the placement key and the
   segment number. S can then go on at segment N without reading or encrypting the
   ones before it ([owner, 2026-12-27](https://github.com/Today20092/peerdrop/issues/263)).
3. At EOF bind the final ciphertext digest, length, segment order and end marker,
   original identity, plaintext digest, file name, size, intended peers and deadline
   to sender-authenticated evidence. Keep names, plaintext digest, contents and
   decryption material inside the recipient-only envelope. H checks the outer
   commitment against what it actually stored. R verifies both layers and the
   complete plaintext before publishing. Losing S before finalization leaves a
   partial, even if every byte reached H.

[§11.11](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold) defines the local operations.
S sends, H holds and R receives. The original delivery has exactly one file, no manifest and no token target. Both paths use the same S, R, delivery_id and item id. The item has kind file, the exact name as its path, size P, the same modified_ms (including absence) and the same plaintext digest where known (§9.4). The two ciphertext legs have their own delivery ids.

### Proof for slice 4

Use generated local files, temporary peer homes and both peers independently.
Run `cargo test --locked -p peerdrop --features unstable-hold --lib exchange_fresh_files -- --ignored`
with uv installed to have each peer open fresh output from the other. The ordinary tests
also check both implementations against the fixed envelope in `hold-v2.json`.

- Cover 0, 1, B−1, B, B+1, 2B and 4B+73 bytes. A reader that forbids earlier reads must reproduce segment N−1 exactly. Verify absent time, epoch zero, maximum time, a 470-byte record before padding, invalid flags and names, and matching the original direct offer.
- Publish the exact signed input bytes, body and signature for permission, proof and result. Include the C preimage showing the unprefixed signature, C, F, segment bytes or digests, T, M, 32-byte info, E and the test-only keys. Publish test-only ephemeral **ikm**, the serialized ephemeral private key and enc. For this vector ikm is input to [DeriveKeyPair, RFC 9180 §7.1.3](https://www.rfc-editor.org/rfc/rfc9180#section-7.1.3), never the raw private key. Check the fixed envelope by opening it even where the API cannot inject randomness. Each peer opens fresh output from the other. Production uses fresh randomness only.
- Without allocating, accept N = 2^32 at Z = 4,503,668,346,847,232 and reject larger N, gaps, underflow and overflow. Z = 9,007,199,254,740,991 yields N = 8,589,803,522 and must fail even though the equations agree.
- Check absent, malformed and unusable keys, discard of the trial, and selection past a newer keyless permission. With requested deadline 100 and accepted 80, valid 70 and 90 end the attempt. A reply of 101 or a wrong sender counts as no reply. Use times relative to a common clock.
- Reject changed snapshots, swapped permissions or envelopes, a different H under `any`, wrong keys, changed fields, bad framing or padding, missing final tag and reordered, repeated, cut or appended segments. No publication or signed result on verification failure.
- Test ending several permissions at once, renewal, lost keys, fast clock expiry, detected restore and removal of F on held, standby and termination. S can still seal when H’s reservation timer has passed by S’s clock.
- Check two senders sharing a hold_id and a conflicting envelope for one pair. A failed result write returns an error and no result. After admission recover the exact stored answer without a clock or private key.
- **Open tests.** Restart on both sides of every durable write and race concurrent decisions. In slice 5 check that S keeps F across an uncertain commit. In slice 6 cover all three stored outcomes, a lost reply after expiry and withdrawal, an excluded H and S’s separate status lookup.
- Size the proposed compact `present` JSON with two 64-byte ids, a 64-character sender, two statements with 512-byte decoded bodies and the 748-character envelope. It takes **2,720 bytes** before the frame prefix. Check the 4,096-byte control limit and reject frames over the negotiated bound.

### Resume in slices 5 and 6

These checks belong to hand-off and pickup. Slice 4 proves only that S can seek to a segment.

#### Slice 5 · Upload and commit

Use generated files and a controllable clock in both peers for [the three clock cases](https://github.com/Today20092/peerdrop/issues/263#issuecomment-8242975385).

1. On H, move the clock back by 1 ms and then by years, once during upload and once after commit. Restart each time. Check the prefix can resume and the held copy survives. Restore a trustworthy time before allowing new work. Move forward within the deadline too.
2. On S, restart years behind after H confirms storage. Ask for status without sending a stop. In separate runs revoke permission and cancel explicitly. Both still send a stop. A new reservation still requires current permission.
3. On S, jump beyond the 30-day retention cutoff and update a different placement. Restore the time, restart and confirm the first copy with H. No unrelated write can forget a possibly committed placement.

Today a sealing error, including a full disk or failed output, stops private staging. When streaming to H, a lost connection must leave the placement resumable. Ask H for `status` before continuing. After recording that commit may have been sent, never repeat `reserve`. Test loss of H’s upload, a conflicting commit followed by stop, and a clock jump past H’s deadline. A corrected clock cannot bring a deleted file back.

Restart a transfer at zero repeatedly. Check the three-file-length cap across restarts, the saved highest offset and idle time, and a complete upload exactly at the cap. Test the 600,000 ms clock boundary separately for the permission and reservation, then recover without restarting. See [the hand-off rules](../peerdrop-v2.md#hand-off-to-the-holder).

H refuses `commit` without a matching reservation or upload record and a permission with a usable seal_key. In particular H does not infer usability from a 32-byte public key or an earlier `reserved`. Apply the same disposable encapsulation check as S. The 15-minute reservation rule and its backwards-clock check apply only before upload begins.

Use two private lists of BLAKE3 chaining values, one over the original bytes and one over the sealed bytes. Each list starts blocks at offsets 0, B, 2B and so on in its own stream, B = 1,048,576 bytes. Include tags in the sealed stream. Never align its blocks to segment starts. Segment tags shift the second list's boundaries. At 10 GiB each list takes about 320 KiB plus records for the edges. Write the complete block values and covered offsets durably with the snapshot and placement binding. Never trust a peer's list, a different version, an incomplete checkpoint or a dump of library memory.

Use the [BLAKE3 tree API](https://docs.rs/blake3/1.8.9/blake3/hazmat/) in ordinary hash mode. For each complete block use its absolute byte offset with set_input_offset and save the 32-byte finalize_non_root value. To hash a prefix combine its complete blocks and any trailing subtree in BLAKE3 tree order. Use merge_subtrees_non_root internally and merge_subtrees_root only at the root. A lone chaining value cannot yield the root digest of that same block. Keep the ordinary digest of the first complete block too, or its two child values. Hash shorter prefixes, including zero, normally.

For a cut inside a hash block, recover just its unfinished edge from the same immutable source. The sealed edge is shorter than B, so it intersects at most two segments of stride B+16. Regenerate one or two covering segments, or keep the edge privately. Even a segment boundary can leave a sealed edge. For example, after the first full segment the sealed stream has B+16 bytes and the next hash block already holds the last 16. An exact *hash block* boundary for one stream needs no earlier reads for that stream. Count edge reads separately.

S checks the requested prefix under §7.2. Mismatch restarts at zero. A peer without subtree support may recompute hashes but must disclose that cost. Compare both restored digests with ordinary hashes at B−1, B, B+1, B+16, 2B, 3B+37, inside tags and at EOF on a 4B+73-byte file. Test the first full block alone and a restart at a segment boundary.

#### Slice 6 · Pickup

[§11.11](../peerdrop-v2.md#pick-up-by-the-recipient) settles this slice. R forgets the record of a placement 30 days after its deadline, and signs for at most 60 placements of one sender in an hour. Without both, an allowed sender could make the store grow without bound.

R keeps only authenticated complete plaintext segments in its private partial. Store protected digests of those plaintext segments bound to the verified placement and corresponding sealed prefix. R never writes F to disk. On restart check authority and open the envelope again with the still-live private key. Ending the permission removes that key and stops the work.

Before **either** recovery method, R compares the actual bytes in the partial with the stored plaintext digests. Use the same checked bytes under exclusive control. Only then seal those bytes again with F to recover the ciphertext prefix, or use a protected list of sealed digests, which neither peer keeps. Never reseal modified input. If integrity, identity or the binding is uncertain, discard the partial and request offset zero. Test corruption before each method, revocation during a pause, and a cut through a tag. Do not publish before the complete stream and current authority pass all checks.

## Proposed conversation

Use one new name, `x-peerdrop-hold`, distinct from Waft's `x-hold`. Enable only
by explicit choice. Both greetings on **each** participating leg must list it and
`multi_transfer`. Follow §11.7. One request per new control stream, at most one
reply of the same type, then finish. Either peer of a leg may ask. Never on stream 0
or inside a file operation. A missing reply leaves the outcome unknown. Without negotiation, send no extension
message. Leave ordinary transfers available under their own consent.

Each request has `type` and `op`. All but `allow` and `revoke` also have `hold_id` and the
original `sender` peer ID. Replies echo those fields with a `state`; to `allow` and `revoke`, only `op`. A reader takes a
`state` that it doesn't know as no reply. The authenticated session determines
the caller's role. Use §3.2 IDs, peer IDs, digests and integers. The following
names are proposed extension fields and states only. They add no v2 result codes.

| Operation | Caller and additional fields | Effect and reply |
| --- | --- | --- |
| `allow` | R to S with `permission` | S checks that it is the sender and R the signer, stores it and replies `stored`, else `denied`. Settled in [§11.11](../peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold). |
| `revoke` | R to S with `permission_id` | S stops using it and replies `revoked`, also for one that it doesn't have. It remembers the ID, because an `allow` can arrive after its `revoke`. |
| `reserve` | S to H with `recipient`, `upload_id`, `sealed_bytes`, `expires_at_ms` and `permission` | [Check, ask the app, then](#3-the-holders-app-decides-first) atomically charge quota and reserve space. Return `reserved` with `reserve_until_ms`, `expires_at_ms` and optional `max_rate`, `full`, `denied` or the current state on replay. |
| Ordinary upload | S to H on a separate v2 operation after H echoes `upload_id` | Set `x-peerdrop-hold` to `hold_id` and `delivery_id` to `upload_id`. Accept exactly one opaque file named `0` of the reserved size from that sender. H rechecks space and authority, verifies and durably stages it. |
| `commit` | S to H with `upload_id`, `sealed_blake3`, `envelope`, `proof` and `standby` | Check stored file, sender evidence and deadline. Persist the file and recovery record before answering `held` or `standby`. Incomplete data stays `partial`. The same `commit` again renews a standby, or ends it with `standby: false`. |
| `present` | H to R with `pickup_id`, `permission`, `proof` and `envelope` | R makes [its checks](#1-the-recipients-permission), then reads its delivery record. H sends it again after every end of the pickup, and so gets the result or asks for a lost one. Return `ready`, `later`, or `ended` with a signed `result`. Silence never means refusal. |
| Ordinary pickup | H to R on a separate v2 operation | Bind `pickup_id` as above. R reserves working and final space, asks for consent as needed and accepts the matching offer only. Verify, decrypt and commit under [storage rules](../../bindings/storage.md). |
| A result | No operation of its own. It is in the replies `ended` to `present`, and to whatever S asks H or R | H and S store it before they act on it. S verifies R's signature even when H forwards it. |
| `status` | S to H, or S to R | Read only. Return the current placement or matching `result`, otherwise `unknown`. R answers S only with a result. Never initiate a transfer or extend expiry. |
| `stop` | S to H, including before an uncertain commit | Block new work, cancel pending work and remove staged data. After `commit`, persist a terminal record. Reply `stopped` only after local cleanup, otherwise `pending`. An existing `result` wins. Reply `unknown` for a placement that H doesn't have. |

For example, the phone can send this request on an already authorized session
after a lost commit reply. The desktop reads its durable record and replies on
the same stream. No bytes move and no one has claimed that R saved the video.

```json
{"type":"x-peerdrop-hold","op":"status","hold_id":"trial-01","sender":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
```

```json
{"type":"x-peerdrop-hold","op":"status","hold_id":"trial-01","sender":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"held","upload_id":"upload","expires_at_ms":1800000000000,"sealed_blake3":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
```

An extension reply never replaces a v2 `accept`. Require the matching offer on
the same session after reservation or presentation, repeating that step on
reconnect. Reject mismatched, extra or unsolicited items. Suppress names, previews,
paths, timestamps and other plaintext hints in outer offers. A transport-level
`saved` at H refers only to the opaque file. It cannot complete the original job.

### Limits for the first trial

- One outstanding writer per placement and leg. One frame per request or reply,
  including evidence, bounded by negotiated `max_control_bytes` (4,096 to 65,536).
  No metadata splitting in this revision. [Signed statements](#signed-statements)
  keep their own form. Require standard padded base64 for other binary fields. Check encoded and decoded bounds before allocation. If a proof
  cannot fit, decline that path without sending file data. Check again at pickup.
- Proposed ceilings, subject to measurement: 30 days from first reservation for
  the original deadline, 15 minutes idle for partials and 60 seconds for a standby
  heartbeat. Unix milliseconds for deadlines. The earliest applicable permission, local
  retention limit or sender deadline wins. Report the effective deadline on
  reservation and commit. Only verified progress renews partial idle time. A query,
  restart or retry cannot move the original deadline.
- H sets finite per-sender and total byte, active job, request, retry, download
  and egress limits. Count partials, metadata and reserved space once. Apply
  backoff with jitter and stop at expiry. Refuse overflow, stale permissions and
  unknown capacity. Recover accounting before reopening after a crash.
- Reject invalid transitions and conflicting reuse of an ID without modifying
  the record. Apply §§3.2–3.3 to malformed frames. Unknown operations grant
  nothing. Do not reveal whether a placement exists to unauthorized callers.
  Rate-limit failures. Avoid filenames, permissions, handles and peer secrets in logs.

## Races and recovery

**Direct acceptance halfway through.** Stop reading for H immediately. After
upload acceptance use §6.6 `pause` when negotiated. Otherwise end the session. A
`cancel` would delete the prefix. A paused prefix remains charged
until its idle deadline. On direct failure revalidate and resume, or reserve
again if the partial was removed. On direct save send `stop`, including to an
unconfirmed holder. Never delete a committed recipient file.

**The hand-off wins the race.** While a direct offer is outstanding, commit as
standby, if H [says that it knows that](../peerdrop-v2.md#direct-first). S renews
suppression with the same commit while the direct attempt is live. On direct failure
S sends it with `standby: false`. After R's person declined the direct offer, S sends `stop`. After a missed heartbeat
H can present it when authorized, even if S went offline. Never turn a held
copy back into standby on replay. R serializes direct and held attempts against
one durable original item record before prompting or writing. If one is in
progress, answer `later`. Reuse a verified matching save, suppress a declined
attempt, and ask again only on explicit new consent. When identity or evidence
is ambiguous, wait for reconciliation. Do not assume identical names mean
identical files. A restart cannot promise exactly-once delivery.

**Interruption on either leg.** Keep verified ciphertext prefixes in private
storage. Use §7.2 `offset` and `prefix_blake3` computed from current bytes.
The source may need to reread and regenerate the prefix. A mismatch restarts
at zero under §7.2. Use §7.4 ranges only with negotiated `bao_ranges`, known
size and an offered digest, typically on pickup. Do not invent another chunk
protocol. R opens each verified segment straight into its private partial file, so a
10 GB file needs about 10 GB there and not 20. It publishes only after the final checks. A full
R answers `later` and H retains its copy only within the agreed limits.

**Results and deletion.** R records intent, commit and result in §9.3 order.
[The signed result](#2-the-recipients-signed-result) says what S and H may
conclude. A direct result uses existing v2 evidence.
A verified result tells H to stop delivery, delete the held bytes and pass the result on.
Keep minimal result records until 30 days after the original deadline.
Refuse an upload or `commit` for a `hold_id` without a record, so that a stopped placement
doesn't come back. A late `reserve` for one gets at most a reservation, which ends by itself.

At expiry or known revocation block new access, stop active work and reclaim
space. An offline stop remains pending. A deletion acknowledgment cannot recall
bytes already disclosed or prove erasure on a dishonest desktop. Preserve any
confirmed save. Lost evidence stays unconfirmed even after expiry. H sees the
parties, times, ciphertext size, retries and route metadata. It can withhold or
discard files. It must never gain plaintext or the ability to forge a save.

## How to decide whether to build it

The public PeerDrop host interface should let any app supply an eligible source,
choose a holder, apply permissions and quotas, observe placement separately from
recipient results, pause, commit, reconcile and stop. The app owns device
selection, notifications, retention preferences and history. Demonstrate this
from a standalone client before [Waft adoption](https://github.com/Today20092/waft/issues/843)
of a released interface. [More copies](#several-holders-for-one-small-file) need
explicit authorization for each, with separate accounting and cancellation.

1. Review the sealing profile, access model, retention and direct/held identity
   mapping, as [the promotion rules](../../extensions.md#promote-it) say. Resolve
   unavailable source snapshots, replay windows and devices with uncertain clocks. Publish review findings before enabling use.
2. Produce exact schema, positive and negative vectors, conformance cases and
   independent Rust and text-only Python implementations together. Swap roles
   on both legs. Test absent capability, old Waft names, minimum frame size,
   oversized proof, wrong audience, forged result, expired permission, stale replay,
   simultaneous reservations, corrupt prefix, altered source and abrupt restart
   before and after each durable write.
3. Run the table above with generated empty, one-segment, boundary and 10 GB
   files. Interrupt each leg at 50%, power off S after hand-off, restart H and R,
   lose each reply and repeat stop during an outage. Verify one final file, its
   digest, no premature success, bounded expiry and reclaimed quota. Repeat with
   direct acceptance just before and just after commit and with R out of space.
4. Compare direct, sender-hosted and held transfers on the same phone, desktop
   and network. Publish peak extra disk and memory by device, source rereads,
   bytes per leg including retries, time to safe disconnect, energy and recovery
   time. Fail the phone goal if spare storage grows by a full encrypted copy.
   Check ordinary transfers still work with every holder disabled. Follow the
   [promotion rules](../../extensions.md#promote-it) separately.
