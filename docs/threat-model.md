# Who you trust when you use PeerDrop

## What version 2 protects today

This page covers transfers in PeerDrop's own protocol, version 2. [What other protocols change](#what-other-protocols-change) covers LocalSend, Magic Wormhole and sendme. Experiments are off by default. **No person outside the project has reviewed the security of PeerDrop**, and that includes the cryptography of spoken codes and pairing. See [what was reviewed](../SECURITY.md#what-nobody-outside-the-project-has-reviewed).

PeerDrop encrypts the transfer between two programs and checks the key at each end. You decide whose key to trust. If a nearby name or a QR code is all you have, compare fingerprints face to face or by phone. A fingerprint has only about 40 bits. It helps two people check a key they already have, and software must compare the whole endpoint ID. See [version 2, §§2 and 8.1](protocol/peerdrop-v2.md).

**Anyone who sees a secret link** can use its token within the issuer's limits to offer files to one destination or fetch from one share. A browser leaves the fragment out of the request to the web server. A compromised page or app that opens the link can still copy the token or substitute another destination. The messaging app, browser extensions and synced history may also have a copy. See [§§8.2 and 10.1](protocol/peerdrop-v2.md).

**A malicious sender** can choose a harmful file and supply a matching digest. Verification checks that the bytes match the offer. The receiver limits writes to the destination, checks sizes and avoids silent replacement. Windows and macOS download marks depend on filesystem support. A file can arrive without a mark on a disk that cannot store one. See [§§6.3 and 9.2](protocol/peerdrop-v2.md).

**A malicious receiver** can see names in the offer before accepting, keep or forward anything it receives, or lie about saving it. Even with an honest receiver, `received` alone says nothing about a final save. See [§§6.1 and 6.8](protocol/peerdrop-v2.md).

## Who sees network traffic

An observer can see addresses on its part of the path, timing and traffic volume. A relay also sees endpoint IDs. It can delay or drop traffic, but the peers' encryption protects file names and contents. Nearby discovery advertises the endpoint ID and addresses on the local network. See [§§2, 10.2 and 11.8](protocol/peerdrop-v2.md).

A lookup service sees the address of a device that asks and the endpoint ID it asks for. DNS lookups show that ID to the DNS resolver too. With `auto`, the Rust library and command also publish this device's endpoint ID and relay with the public service of [n0](https://n0.computer), where anyone who knows the ID can look up the relay.

Choose a policy on **both devices** before connecting. Each device can already have made lookups before it learns the other's policy. The session uses only paths both allow and stops sending files if none remain. See [§5](protocol/peerdrop-v2.md) for the exact rules.

- `auto` is the default. It allows public services and relayed transfers.
- `direct_only` keeps file bytes off relays. The policy permits public lookup and relay signalling. The Rust library and command still ask the public lookup service, but publish nothing there. With an HTTPS proxy set, they ask only the system's DNS. They disable relays altogether, including for signalling.
- `private_only` limits lookup and relays to the owner's list. If you put `dht` on that list, strangers run it and can look up the relay of a device whose ID they know. System DNS still sees those servers' names unless you [supply a `dns://` resolver](commands.md#use-only-your-own-servers). Whoever gets a link learns the address of your relay, unless it holds a password or the like: then the link leaves the relay out. Direct paths can still cross the internet.
- `local_only` limits connections to local paths and excludes lookup services and relays. The command's [`--local` option alone](commands.md#stay-on-this-network) still allows nonlocal addresses in a link.

[Platform limits](protocol/local-only-platforms.md#what-differs-by-platform) matter even with `local_only`. On macOS, encrypted packets can take another route until the next network check, which runs about every 100 ms during a transfer. A VPN that looks like a network card can count as local. The OS chooses the interface for nearby discovery, which can be a VPN.

## What other protocols change

An app can add a Rust crate that speaks another program's protocol ([rules for these crates](bindings/adapter-crates.md)). PeerDrop's route policies, tokens, pairing and `saved` receipts do not apply there. The commands `peerdrop localsend`, `peerdrop wormhole` and `peerdrop sendme` use them.

- **LocalSend** (`peerdrop-localsend`) connects directly over HTTPS on the local network. While it runs, it announces the device's name, model and certificate fingerprint to everyone on that network. A device that was only heard can claim any fingerprint. The best result a sender gets is `received`.
- **Magic Wormhole** (`peerdrop-wormhole`) meets through a mailbox server, by default the public one of that project. That server sees both devices' addresses, the time and the number in front of the code. It does not see the words, and the file names in the offer are encrypted. Bytes go directly if they can. Otherwise they cross the public transit relay, or one that the other side names, unless the app chooses another setting. A relay sees addresses, timing and volume, and the bytes stay encrypted. Unless the app allows only a relay, the other side learns this device's address.
  - **No identity is proven.** Whoever enters the code first is the other side. A code that this crate makes has two random words, one of 65,536 pairs, and a wrong guess ends it.
  - The best result a sender gets is `received`: the other program said that it has the bytes. That proves nothing about a save.
- **sendme** (`peerdrop-sendme`) proves no identity: whoever has the ticket can fetch the files while the sender runs. A receive stops as soon as it sees the connection use a relay that the app did not allow. A little encrypted data may have crossed that relay by then. The app's own address lookup, if it has one, may also be asked. `peerdrop sendme` has none, and uses only the public relays that `fetch` uses unless `--relay` allows another. The sender hears nothing about what was saved.
  - The crate and `peerdrop sendme` can also send. Each send has a new key that is only in memory, no address lookup, and only the relays that the app allows. Only the files of the ticket can be asked for, and the ticket holds this device's addresses. The command writes the ticket to a new file that only the user can read. sendme takes it on its command line, where other programs on that device can read it.
  - One device is served at a time. One that is silent or takes nothing loses its place after 30 seconds, and the whole send ends after about four times the size of the files. Somebody with the ticket who reads slowly can still keep others out until the app cancels.

## What stays on the device

Keep the [command's home](../crates/peerdrop-cli/src/home.rs) private, including transfer records. The Rust [`owner_only` helper](../crates/peerdrop/src/owner_only.rs) uses Unix permissions or Windows access lists for secrets such as keys, tokens, secret links and their replacement files. Use a filesystem that enforces permissions. FAT lacks them. These controls cannot exclude an administrator or a program running as you.

When restoring a home, restore the identity file before starting the peer. Today's command creates a new identity if the file is missing. Existing links and pairings still point to the old identity.

For a bug report, use `doctor` or `--trace-out`. The [diagnostic allowlist](../crates/peerdrop-cli/src/trace.rs) admits numbers, flags and fixed words. It numbers peers and transfers and excludes raw error text. Other command output can reveal names and secrets.

**Non-goals** include anonymity, guaranteed availability, malware detection, control over copies after delivery and protection from a compromised device. See [Security](../SECURITY.md) for review limits and private reporting.

## Proposal for optional OS key storage

This proposal covers the device identity, the secret part of issued and held tokens and the key of each transfer. It changes no defaults today. The aim is to keep these secrets out of ordinary copies of the home. The key of a relay run from the home and the secrets of open spoken codes would stay in owner-only files, so keep every copy private. A program that can use the same store may still be able to use those secrets.

Candidates for review are [Keychain](https://developer.apple.com/documentation/security/keychain-services) on macOS and iOS, [Windows Credential Manager](https://learn.microsoft.com/en-us/windows/win32/secauthn/credentials-management), [Linux Secret Service](https://specifications.freedesktop.org/secret-service/latest/) and [Android Keystore](https://developer.android.com/privacy-and-security/keystore). Each platform must demonstrate what it can hold. Android Keystore can hold keys. Support for tokens on Android needs a separate design for the token data.

Keep the existing identity, grant and transfer records authoritative. Move both the link secret and the key used to resume a transfer out of each transfer record and into the selected store. A record would identify each secret by an opaque reference scoped to the home and purpose. Keep names and link contents out of lookup labels. Revocation, expiry and use limits would still apply even if an old secret was restored. A backup of secrets alone must never bring back an expired or revoked grant.

- **Headless use.** Keep owner-only files as the default, including on machines without a desktop. Choose OS storage explicitly per home. An unattended command must never prompt, even in the foreground. If the service is absent or needs user interaction, stop and report that the store is unavailable. Only an explicit user action can request an unlock.
- **Failure.** Stop an operation if the selected store is locked, unavailable, denies access or cannot supply the expected identity and every secret the operation needs. A missing or mismatched secret is an error. Never silently switch stores or generate a replacement. Creating a new identity would require an explicit decision and peers would need to verify it again.
- **Backup and export.** Explain recovery options before switching. Do not assume a home backup includes an OS-held identity. Allow export only on explicit request to a protected backup where supported. If export is unavailable, say so before migration. Restore explicitly and check the original fingerprint before use.
- **Locking.** Every command that uses secrets must take a shared lock on the home before selecting the store. Hold it until the operation ends. For migration, rollback, restore or cleanup, stop other programs using the home. Take the same lock exclusively before copying or deleting. Hold it until the operation succeeds or fails, including any verification and switch.
- **Migration.** On request, copy the identity and every referenced token, link secret and transfer key. Reopen the destination, check the peer ID and verify each secret against its source and purpose.
- **Switch.** Prepare the new records separately. One owner-only file in the home selects the store and the matching set of records. Replace that file atomically only after verification. Keep the source until the user confirms cleanup. Until then, the old files may still contain secrets.
- **Older versions.** A command from before this feature knows neither the lock nor the selection file. It would use the old files, where a grant revoked since the switch still works, or create a new identity if the key file is gone. The switch must make such a command stop with an error, before and after cleanup.
- **Recovery and rollback.** After interruption, follow the last committed selection. Stop if it is unclear. To switch back, repeat the same checks and copy all current secrets, including those added or changed since migration. Never reactivate a stale copy. If the current store is lost, a verified backup can restore only the operations whose secrets it contains.

**Review plan.** Use temporary homes, disposable identities and test grants on each candidate OS.

- Record which users and programs the OS permits to read or use each entry. Verify the permissions on the selection file and any backup.
- Check startup without a desktop or a running store service. Test a locked store, denied access, refused export and concurrent use. Verify that an unattended command stops without a prompt.
- Interrupt each migration step. Test restore and rollback before and after cleanup. The peer ID must stay the same. A new grant must work, and a revoked grant must stay revoked. An interrupted transfer must resume without a second copy.
- Run an older command on a switched home, before and after cleanup. It must stop without using an old grant or creating an identity.
- Omit or swap one secret and verify the affected operation stops. Check that failures leave no unexpected file copy and diagnostics disclose no secrets.

Platform tests and a review of each implementation are still required.
