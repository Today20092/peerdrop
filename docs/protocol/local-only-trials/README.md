# Physical `local_only` trials

Records written by [`scripts/local-only-trial.py`](../../../scripts/local-only-trial.py) on real Linux and macOS machines, one JSON file per trial. How to run one, and what its verdict shows: [Physical trials of a network change](../local-only-platforms.md#physical-trials-of-a-network-change).

Name each file `SYSTEM-VERSION-SCENARIO.json`, such as `macos-14.5-B.json`. Run it from a checkout of the revision under test, which it records, and build both peers from that revision. Read a record before you commit it: it holds the machine's local addresses.

No trial is recorded yet.
