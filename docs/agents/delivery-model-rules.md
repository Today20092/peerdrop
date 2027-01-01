# Delivery model rules

The same rules are checked by the Rust and Python model tests for resuming a
delivery (v2 §9.3-§9.5, §3.2, §6.7, §7.2). Assertion names match in both tests.
The Rust model drives the public `peerdrop` command and the public receiver
`Host`/`Folder` API; the Python model drives the public v2 `send.push`,
`send.check` and `Peer` APIs.

1. `complete-is-intact`: A transfer reported as complete (`saved`/`received`,
   or the command's `state: arrived`) has the complete item at the receiver
   with the right BLAKE3 digest.
2. `true-claims`: Nothing says bytes were sent or saved when they were not
   (#381). A reply after a cut before the whole file left the sender does not
   claim `saved`, `received` or `unconfirmed`, and a command reply does not say
   "bytes were sent" when only part was sent.
3. `copy-asks-first`: A retry that could make a second copy asks first (#382).
   The CLI asks its person (`confirm_copy`, approval needed) before a retry
   while an earlier delivery is uncertain, and an approval for one attempt
   does not survive a timeout, active status or lost receipt. The Python v2
   library leaves person approval to the app, so its model checks the peer's
   own first ask: a saved file offered again without its `blake3` is proved
   with `offset = size` and `prefix_blake3` first, never trusted from size and
   time alone.
4. `no-inheritance`: A changed source file, a forgotten delivery or another
   peer with the same `delivery_id` never inherits a result or a partial file.
   A changed re-offer declines `delivery_conflict` or fails `hash_mismatch`
   and keeps the saved file; the command itself stops earlier with
   `source_changed`. Another peer's check is `unknown`; its own file gets its
   own name and bytes and a forgotten partial is not resumed.
5. `stop-stays-stopped`: A refused offer saves nothing and leaves no partial
   bytes. A cancelled item stays cancelled on later offers, its partial is
   removed, and it never appears as saved.

In both models a second process has a part. In Python it receives beside the
first one, into the same store and folder: it goes on with a delivery that the first
one began, and takes a stranger's delivery with the same `delivery_id` at the same
moment. In Rust two more commands try a delivery that one command runs: both are
told `busy`, and the first one still arrives. Two receivers that take the same
delivery at the same moment are not checked: `peerdrop` lets one process serve a
home.
