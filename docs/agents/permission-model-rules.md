# Permission model rules

The Rust and Python model tests of giving and withdrawing permission check the
same rules (v2 §8.2-§8.4). Assertion names match in both. The Rust model drives
the public `Host`, `Session` and `State` APIs; the Python model drives `Peer`,
`send.push` and `pull.fetch`. In both, two holders push or fetch on tokens with
different limits, while the issuer's person answers, waits, revokes or forgets,
and all three devices restart. In Rust every other share is a text from memory, which
is ready to be sent at once.

1. `only-its-holder`: A token allows its own operation (push or pull) and
   nothing else. One that names a peer, or is bound to the first one, is
   `token_invalid` for every other peer. A refused token never falls back to
   asking the person, and no file comes in outside the folder of its token.
2. `limits-hold`: Accepted deliveries never pass the uses or bytes that the
   issuer gave, and nothing but their files comes in. An offer that waits for
   an answer reserves what it needs: a second one that would no longer fit is
   `busy`, and `token_used_up` once the limit is really spent. An expired token
   is `token_expired`. A restart changes none of this.
3. `given-back`: An offer that fits is saved, or `user_declined` if the person
   says no. A refusal, a broken connection and a restart give back what was
   reserved, and spend nothing. A person who said yes before anything else
   changed gets the file. No step hangs.
4. `retry-is-free`: The same delivery again, by the same peer on the same
   token, needs no new use and no new bytes, also when the token is used up and
   when the issuer forgot the results. A revoked or expired token still
   refuses it.
5. `revoked-stays-revoked`: After a withdrawal every attempt is
   `token_invalid`, also a retry and also after a restart. An offer that still
   waited for a person saves nothing, however soon the yes comes (#455).

Both models have a second process on the issuer's store, like a command beside
the app. It withdraws permission, also while an offer waits for its person. What
an offer reserves while it waits is known only to the process that serves it, so
one process answers for a store, and the models do not split offers between two.
