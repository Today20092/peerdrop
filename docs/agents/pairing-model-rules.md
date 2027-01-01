# Pairing model rules

The Rust and Python model tests of pairing check the same rules (v2 §11.2 and
§11.3). Assertion names match in both. Three devices pair by code and by QR
code, offer files, fetch, probe, unpair, restart together, and are set up anew with
another key. Their people say yes or no, give labels, replace a device, or hang up
while the other one thinks.

After every step the stored peers of all three devices must be the ones that the
model expects, with the right labels.

1. `both-say-yes`: A device trusts a peer only after its own person said yes in
   that pairing, and the starter only after both did. A no, a broken connection
   and a refused attempt store nothing. Each person is asked once, and only when
   everything before the question was right. By code, both see the same number.
   No step hangs.
2. `code-opens-once`: A code lets one peer in, once. Three guesses, its end, or
   closing it end it for everybody, also after a restart. A device tries one
   code three times at most. Where a code is asked for, a pairing without one
   is `unauthorized`, and with pairing off nothing gets in at all.
3. `one-name-one-key`: No two paired peers have the same label, compared without
   capitals. Another key with the name of a paired peer gives a warning that
   names that peer. A plain yes stores nothing then. Only a yes that replaces
   the peer that was shown does, and that one is unpaired.
4. `unpaired-stays-out`: The offers and probes of a peer that was unpaired,
   replaced or never paired are refused without a question, also after a
   restart. A share that is open to everyone stays closed to an unpaired peer.
   If either side unpairs the other while a person thinks about an offer or a
   fetch, a yes brings nothing, however soon it comes (#464). The record of an
   unpaired peer stays.
5. `pairing-is-only-that`: The offer of a paired peer still asks the person. A
   token lets its holder in whether or not it is paired, or was unpaired.

The Python model replaces the slow password function of a code by a quick one.
`spake2-v2.json` checks the real one. The Python peer has no function that closes
its codes, so only the Rust model checks that part of rule 2.

Both models have a second process on the same store. In both it unpairs, and it
guesses at a code at the same moment as the first process: together they have the
three guesses of one. In Rust it also closes codes. In Python it also stores another
key under the same label while the first one pairs.
