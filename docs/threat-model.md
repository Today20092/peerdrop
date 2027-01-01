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
- `private_only` limits lookup and relays to the owner's list. If you put `dht` on that list, strangers run it and can look up the relay of a device whose ID they know. System DNS still sees those servers' names unless you [supply a `dns://` resolver](commands.md#use-only-your-own-servers). Whoever gets a link learns the addresses of up to two of your relays, but not one that holds a password or the like: the link leaves that out. Direct paths can still cross the internet.
- `local_only` limits connections to local paths and excludes lookup services and relays. The command's [`--local` option alone](commands.md#stay-on-this-network) still allows nonlocal addresses in a link.

[Platform limits](protocol/local-only-platforms.md#what-differs-by-platform) matter even with `local_only`. On macOS, encrypted packets can take another route until the next network check, which runs about every 100 ms during a transfer. A VPN that looks like a network card can count as local. The OS chooses the interface for nearby discovery, which can be a VPN.

## What other protocols change

An app can add a Rust crate that speaks another program's protocol ([rules for these crates](bindings/adapter-crates.md)). PeerDrop's route policies, tokens, pairing and `saved` receipts do not apply there. The commands `peerdrop localsend`, `peerdrop wormhole` and `peerdrop sendme` use them.

- **AlterSend** (`peerdrop-altersend`, unreleased) announces or looks up a key derived from a secret code on HyperDHT. DHT nodes see addresses and timing. The Noise session and role-specific proof establish possession of the code alone. Use a fresh random code and share it privately. File bytes go directly or the call fails. A sender can lie about content, since there is no file hash. An acknowledgement proves receipt at most.
- **LocalSend** (`peerdrop-localsend`) connects directly over HTTPS on the local network. While it runs, it announces the device's name, model and certificate fingerprint to everyone on that network. A device that was only heard can claim any fingerprint. The best result a sender gets is `received`.
- **Magic Wormhole** (`peerdrop-wormhole`) meets through a mailbox server, by default the public one of that project. That server sees both devices' addresses, the time and the number in front of the code. It does not see the words, and the file names in the offer are encrypted. Bytes go directly if they can. Otherwise they cross the public transit relay, or one that the other side names, unless the app chooses another setting. A relay sees addresses, timing and volume, and the bytes stay encrypted. Unless the app allows only a relay, the other side learns this device's address.
  - **No identity is proven.** Whoever enters the code first is the other side. A code that this crate makes has two random words, one of 65,536 pairs, and a wrong guess ends it.
  - The best result a sender gets is `received`: the other program said that it has the bytes. That proves nothing about a save.
- **sendme** (`peerdrop-sendme`) proves no identity: whoever has the ticket can fetch the files while the sender runs. A receive stops as soon as it sees the connection use a relay that the app did not allow. A little encrypted data may have crossed that relay by then. The app's own address lookup, if it has one, may also be asked. `peerdrop sendme` has none, and uses only the public relays that `fetch` uses unless `--relay` allows another. The sender hears nothing about what was saved.
  - The crate and `peerdrop sendme` can also send. Each send has a new key that is only in memory, no address lookup, and only the relays that the app allows. Only the files of the ticket can be asked for, and the ticket holds this device's addresses. The command writes the ticket to a new file that only the user can read. sendme takes it on its command line, where other programs on that device can read it.
  - One device is served at a time. One that is silent or takes nothing loses its place after 30 seconds, and the whole send ends after about four times the size of the files. Somebody with the ticket who reads slowly can still keep others out until the app cancels.

## What stays on the device

Keep the [command's home](../crates/peerdrop-cli/src/home.rs) private, including transfer records. The Rust [`owner_only` helper](../crates/peerdrop/src/owner_only.rs) uses Unix permissions or Windows access lists for secrets such as keys, tokens, secret links and their replacement files. Use a filesystem that enforces permissions. FAT lacks them. These controls cannot exclude an administrator or a program running as you.

When restoring a home, restore the identity file before starting the peer. The command creates a new identity if the file is missing. Existing links and pairings still point to the old identity.

For a bug report, use `doctor` or `--trace-out`. The [diagnostic allowlist](../crates/peerdrop-cli/src/trace.rs) admits numbers, flags and fixed words. It numbers peers and transfers and excludes raw error text. Other command output can reveal names and secrets.

**Non-goals** include anonymity, guaranteed availability, malware detection, control over copies after delivery and protection from a compromised device. See [Security](../SECURITY.md) for review limits and private reporting.

## Optional OS key storage (experiment)

`peerdrop keys move --to system` takes the identity key out of the command's home and keeps it in Windows Credential Manager, macOS Keychain or the Linux Secret Service. It is off by default, and without it a home keeps its files as before. [How to use it](commands.md#keep-the-key-in-the-systems-store-experiment). **The sealing described here is new, and nobody outside the project has reviewed it.**

**What it is for.** A copy of the home alone, such as a backup, a synced folder or a stolen disk image, no longer gives anybody the identity, a token, a link's secret or a transfer's key.

**What it does not stop:**

- A program that runs as you can ask the same store. Windows and most Linux keyrings give an entry to every program of the signed-in user.
- Somebody who can write in the home can put back an older sealed file, for example a token that was revoked or used up. They could do that with plain files too.
- A deleted plain file can survive on the disk and in backups. Only new tokens, and a new identity in a new home, keep out somebody who has one.

**How it works.** The store has one entry for each home: the 32-byte identity key. The `key` file then names the store, the entry, the id that belongs to the key and the folder it was made for. Each token record and each transfer record stays in the home as a file, sealed as a whole with ChaCha20-Poly1305. The sealing key comes from the identity key by HKDF-SHA256 with the salt `peerdrop/home-seal/v1`. Every write has a new random nonce, and the folder and name of the file are authenticated, so a file that was cut, swapped or replaced by a plain one does not open.

**Why not every secret in the store.** The accepted proposal gave each token and each transfer an entry of its own. Transfer records are never deleted, so the store would grow with every transfer. `serve` would ask the store at each token check, and a move could stop between many entries. One entry has none of this, and a stranger with a copy of the home still gets nothing. The price is that whoever gets the identity key can open the sealed files of that home too.

**Rules:**

- **Never a way around the store.** If it is locked, missing, silent for ten seconds or has another key, the command stops with a reason of its own. It never makes a new identity and never goes back to files. No command makes the system ask you, except `keys unlock`.
- **A move writes, reads back and compares before it deletes.** The proposal kept the old copy until a second command. Here it goes at the end of the move, so that no plain copy is forgotten. After a crash the key is whole in one of its places, each file is whole, and every command stops until `keys move` has run again.
- **One command at a time.** Every command holds a shared lock on the home, and a move holds it alone. It is a lock of the system, so a crash leaves none. On a disk without locks, a home works as before and cannot be moved.
- **Older versions stop.** They take the `key` file for a damaged one, and do not make another identity. Versions 0.1.0, 0.2.0 and 0.3.2 were tried on Windows.
- **Backup.** There is no export. To make a full backup, move the key back, copy the home, and move it again.
- **Copies of a home.** A copy names the same entry. If the copy moves its key back, the entry stays. If the first home does, the copy has no key any more.

These stay owner-only files in every home: the key of a relay, the certificate that LocalSend devices know, and what is kept of open spoken codes. Keep every copy of a home private.

Android Keystore and the Keychain of iOS are for the app to use: the library leaves the identity key and the [storage](https://docs.rs/peerdrop/latest/peerdrop/state/trait.Storage.html) of its state to the app.

**What was tested.** Moves in both directions that stop after each step, a store that is locked, missing, silent, wrong or read-only, and damaged and swapped files, all with a store in memory. A real entry is written, read, replaced and deleted by a test on Windows, macOS and Linux with GNOME Keyring in CI. Not tested: a Windows session over SSH with a key, which often has no credential store, KDE Wallet and KeePassXC, and the dialogs that `keys unlock` opens. An outside review is still open.
