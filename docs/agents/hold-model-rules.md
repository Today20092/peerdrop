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
10. `one-writer`: At most one process at a time writes an upload. While its
    attempt runs, another process on the same store answers `busy` for the same
    upload even on the last charged window, never says `held` for it and leaves
    its bytes alone. The attempt breaks only if its placement ends. When the
    process is done or dies, the next one can go on.

Both models have a second process on the same store. It can start, take or be
refused the same upload, die in the middle, commit, stop and drop, while an
upload of the first one goes on.
