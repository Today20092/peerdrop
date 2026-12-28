# When the phone and recipient are never online together

27 December 2026 · [Design proposal](protocol/extensions/x-peerdrop-hold.md) · [Decision](adr/0003-offline-delivery.md)

A phone sends a 10 GB video to a desktop today. The phone goes offline.
Someone else picks up the video tomorrow. What should the desktop keep?

| If the goal is… | The field calls it… | What decides |
| --- | --- | --- |
| Get the video there once | **Delay-tolerant delivery** | The desktop can delete its copy after the recipient saves it. |
| Keep the same folder on several devices | Folder synchronization | A later edit or deletion has to propagate. |
| Get an old copy back after losing the phone | Backup and restore | A recoverable version must survive even after delivery or deletion. |

Start with delivery. A mesh describes who can connect. It says nothing about
who agreed to keep bytes, for how long, or what counts as delivered.
[Direct retry and fetch](protocol/offline-delivery-baseline.md) both need the
endpoints online together. A chosen holder replaces that requirement with two
shorter meetings, one on each side. Neither needs a central storage account.

## Ten terms in order of design impact

| Term and working example | What it means here | Ask an implementer to… |
| --- | --- | --- |
| 1. [Store-carry-forward](https://www.rfc-editor.org/rfc/rfc9171.html) | A node retains data across gaps in connectivity, as the desktop does overnight. | Demonstrate pickup with the phone powered off. |
| 2. [Mailbox](https://briarproject.org/download-briar-mailbox/) | A linked device accepts encrypted traffic while its owner is away. | Identify exactly which desktop is authorized before sending anything. |
| 3. [Delivery status report](https://www.rfc-editor.org/rfc/rfc9171.html) | A forwarding report and a delivery report describe different events. | Show “held” after hand-off and require the recipient's own evidence for “saved”. |
| 4. [Streaming AEAD](https://developers.google.com/tink/streaming-aead) | Authenticated encryption in ordered segments lets the phone process a large file in bounded memory. | Measure extra disk and memory and prove restarted uploads reproduce the same bytes safely. |
| 5. [Upload offset](https://tus.io/protocols/resumable-upload) | The receiver tells the sender how many bytes it already has after a break. | Disconnect at 5 GB and validate the prefix under PeerDrop §7.2 before continuing. |
| 6. [Idempotence](https://www.rfc-editor.org/rfc/rfc9110.html) | Repeating the same request has the effect of doing it once. | Lose the reservation reply and check that disk usage is charged once. |
| 7. [Lifetime](https://www.rfc-editor.org/rfc/rfc9171.html) | A delivery has a finite useful life that the desktop can shorten locally. | Restart the holder and check that the original deadline never moves later. |
| 8. [Upload expiration](https://tus.io/protocols/resumable-upload) | Abandoned partial uploads can expire independently of completed deliveries. | Accept directly halfway through and verify the idle partial releases its space. |
| 9. [Receive Encrypted](https://docs.syncthing.net/users/untrusted.html) | An intermediate device can store an encrypted folder for retrieval by a trusted device. | Show that the desktop can serve the video without learning its name or contents. |
| 10. [Multipart upload](https://docs.aws.amazon.com/AmazonS3/latest/userguide/mpuoverview.html) | Parts can be retried separately and assembled into one completed object. | Interrupt finalization after the last byte and check that an incomplete file cannot be collected. |

## What to borrow and where to stop

**Messaging.** [Briar Mailbox](https://briarproject.org/download-briar-mailbox/)
links a spare device explicitly. [SimpleX XFTP](https://simplex.chat/docs/xftp-server.html)
uses temporary encrypted chunks and allows sender deletion. Borrow the deliberate
pairing and finite retention. A messaging mailbox does not establish 10 GB throughput.
Distributing parts among several relays would give more machines access to metadata.

**Disruption-tolerant networking.** The [Bundle Protocol](https://www.rfc-editor.org/rfc/rfc9171.html)
separates reception, forwarding, delivery and deletion. Borrow that vocabulary
and preserve lifetime across retries. Delivery to an application does not prove
that it committed a file to disk. PeerDrop needs its own [storage boundary](bindings/storage.md).
One named intermediary avoids routing and replication decisions for the first trial.

**File sync and object storage.** [Syncthing](https://docs.syncthing.net/users/untrusted.html)
lets another trusted device recover encrypted data without contacting the first.
That requires shared folder credentials and ongoing sync. A single delivery needs
neither. [S3 multipart upload](https://docs.aws.amazon.com/AmazonS3/latest/userguide/mpuoverview.html)
separates uploading parts from completing an object. Borrow the finalization step.
Leave buckets, billing and credentials outside PeerDrop. A server completing an
object cannot speak for the person receiving it. [FreeHole pickup over Freenet](https://github.com/Today20092/peerdrop/issues/248)
asks a different question about retrieving an existing publication. It gives no
evidence that one chosen device can enforce retention on every public copy.

## What can go wrong

- **The recipient was already offline.** Establish consent and how to reach the
  desktop beforehand. Avoid silently choosing a provider when discovery fails.
- **The phone cannot reopen the same bytes.** A photo picker grant can expire.
  Resume needs a stable version and safe sealing state. A checked prefix may save
  network traffic while still costing a local reread and battery power.
- **The phone has space but the recipient does not.** Measure every device, including
  the recipient's temporary ciphertext, plaintext and final commit costs.
- **The phone and desktop both deliver.** Serialize publication at the recipient.
  A lost receipt, an explicit refusal and an ignored offer need distinct outcomes.
- **The desktop goes away.** A holder may vanish with the only reachable copy.
  Cancellation cannot guarantee remote erasure. Keep the original until the owner
  chooses otherwise.

At [Waft's current hand-off](https://github.com/Today20092/waft/blob/ff663e974f4fd8a3d07bab58e0faa0703fce0881/crates/waft-core/src/transfer/content.rs#L422-L467)
the sender stores sealed blobs before offering the collection. Its
[holding destination](https://github.com/Today20092/waft/blob/ff663e974f4fd8a3d07bab58e0faa0703fce0881/crates/waft-core/src/transfer/carrier/peerdrop/holding/destination.rs#L118-L120)
offers no partial. PeerDrop already has [prefix and range recovery](protocol/peerdrop-v2.md#72-mode-0-a-whole-file-or-its-rest).
Test those first. No cited system or local run establishes this entire 10 GB scenario.

## Brief for the experiment

Design opt-in, delay-tolerant file delivery through a user-chosen encrypted mailbox.
Reserve capacity before reading a stable source. Stream authenticated segments,
resume each leg independently, and give a direct acceptance priority over an
unfinished hand-off. Make retries idempotent, expire abandoned partials and
require verified recipient evidence before reporting a durable save. Prove that
a peer without the experiment can still send and receive ordinary files.
