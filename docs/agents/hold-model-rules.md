# Hold model rules

The same rules are checked by the Rust and Python hold model tests for
§11.11 (`x-peerdrop-hold`). Assertion names match in both tests.

1. `held-complete`: A holder never says `held` or `standby` unless the complete file is on
   disk and its BLAKE3 digest is the `sealed_blake3` it recorded.
2. `held-removed`: After `held`, only `stop`, unpair, `drop`, turning holding
   off, a lost file or the deadline removes the placement.
3. `slow-upload-kept`: An upload that keeps receiving new bytes is never
   deleted as idle.
4. `budget-kept`: A restart or a crash never gives back spent budget (the
   charged upload bytes and persisted idle time).
5. `lists-bounded`: Stored lists have a limit, whatever a stranger does: the
   ended history keeps at most one room's placement count for each known
   sender and the same count for all strangers together.
6. `stuck-isolated`: One placement that is stuck (a file that cannot be
   deleted, or sealing I/O in progress) never blocks another placement.
7. `no-reserve-after-commit`: The sender never sends `reserve` again for a
   placement after a possible `commit`.
8. `other-isolated`: What one sender or the holder does to sender B never
   changes what sender A is told: A's live and terminal placement replies stay
   the same.
9. `stranger-isolated`: No answer tells a stranger about somebody else's
   placement: a stranger who asks about another sender's `hold_id` gets the
   same answer as for a `hold_id` that never existed, also when the request
   names the other sender as its `sender`.
