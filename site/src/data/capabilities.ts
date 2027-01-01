/**
 * What the protocol offers, with its state today. Sources:
 * docs/protocol/peerdrop-v2.md, docs/extensions.md, docs/commands.md and
 * docs/protocol/compatibility/README.md.
 */
export type State = "baseline" | "core" | "off" | "experiment" | "draft"

export const stateLabel: Record<State, string> = {
  baseline: "Every peer",
  core: "v2 core",
  off: "Off until reviewed",
  experiment: "Experiment",
  draft: "Design only",
}

export type Capability = {
  name: string
  code?: string
  state: State
  summary: string
  /** Anchor in the specification page. */
  spec?: string
  /** Another page of this site about it. */
  more?: { label: string; href: string }
}

export const baseline: Capability = {
  name: "The baseline",
  state: "baseline",
  summary:
    "Offer one file, accept, decline or cancel it, check the whole file with BLAKE3, and report what happened to each item truthfully. Two baseline peers can always exchange files.",
  spec: "11-the-smallest-peer",
}

export const core: Capability[] = [
  {
    name: "Many transfers, one connection",
    code: "multi_transfer",
    state: "core",
    summary:
      "Several transfers from both sides over one kept connection, so the second file skips the handshake.",
    spec: "43-capabilities",
  },
  {
    name: "Pause and cancel items",
    code: "pause",
    state: "core",
    summary:
      "Pause a transfer and keep the partial files, or cancel only the items you no longer want.",
    spec: "66-progress-and-pause",
  },
  {
    name: "Verified ranges",
    code: "bao_ranges",
    state: "core",
    summary:
      "After a cut or damage, only the missing or wrong 16 KiB groups cross again, each checked against a BLAKE3 tree.",
    spec: "74-asking-for-ranges",
  },
  {
    name: "Large folders",
    code: "paged_manifest",
    state: "core",
    summary:
      "Offers and results split over several frames, for trees of up to 250,000 items. After the first page, a sender may send the next ones without waiting for each answer.",
    spec: "65-paged-manifests",
  },
  {
    name: "Limited access links",
    code: "token",
    state: "core",
    summary:
      "A link grants one thing: send into one folder, or fetch one share. Limit it by peer, expiry, uses and total bytes, and revoke it.",
    spec: "82-tokens",
  },
  {
    name: "Fetch from a share",
    code: "fetch",
    state: "core",
    summary:
      "The side that connects asks for files from a share, instead of waiting for an offer.",
    spec: "69-fetch",
  },
  {
    name: "Lost receipts",
    code: "delivery",
    state: "core",
    summary:
      "If the final receipt never arrives, ask the receiver what happened. The answer separates saved, received, paused and unknown, so a retry never makes a second copy.",
    spec: "95-delivery_check",
  },
]

export const guarantees: { title: string; body: string; spec?: string }[] = [
  {
    title: "Both peers prove who they are",
    body: "The transport proves each peer's key. Names such as a device label are shown apart, because they prove nothing.",
    spec: "81-fingerprints",
  },
  {
    title: "Encrypted on every path",
    body: "iroh encrypts the connection, whether it goes direct or through a relay. A relay passes bytes it cannot read.",
    spec: "22-the-iroh-binding",
  },
  {
    title: "Every saved byte is checked",
    body: "Each file ends with a BLAKE3 digest. The receiver checks it before the file gets its name.",
    spec: "73-checking-mode-0",
  },
  {
    title: "You choose the route before dialling",
    body: "Automatic, direct only, local network only, or your own relays only. Both peers enforce the stricter of the two, and a peer that cannot enforce a policy refuses it.",
    spec: "51-the-four-policies",
  },
  {
    title: "Fail closed",
    body: "A missing feature never weakens a request. If a token, destination or route policy cannot be honoured, the transfer stops before it starts.",
    spec: "44-fail-closed-and-experiments",
  },
  {
    title: "Truthful results",
    body: "Only a file that was checked and written counts as saved. A browser download counts as received, not saved.",
    spec: "68-complete-and-results",
  },
]

export const extensions: Capability[] = [
  {
    name: "Spoken codes and pairing",
    code: "x-short-code, x-pake-pair",
    state: "off",
    summary:
      "Meet by a short code such as 417-abandon-zebra-useful, then pair for later. Built in Rust and Python on SPAKE2 (RFC 9382). Off by default. No person outside the project has reviewed the cryptography.",
    spec: "112-meeting-by-code-x-short-code-and-x-pake-pair",
  },
  {
    name: "Compression",
    code: "x-compress-zstd",
    state: "experiment",
    summary:
      "zstd on the wire. Under a 1 MiB/s cap, repeated JSON arrived 207 times as fast and random data gained nothing; on fast links it can be slower. Off by default, because packed sizes can leak.",
    spec: "116-compression-x-compress-zstd",
  },
  {
    name: "Previews",
    code: "x-preview",
    state: "experiment",
    summary:
      "Small pictures of up to 40 KiB before accepting. Built in Rust and Python, off by default.",
    spec: "115-previews-x-preview",
  },
  {
    name: "File modes and links",
    code: "x-exec-mode, x-symlink",
    state: "experiment",
    summary:
      "Keep the executable bit and safe symbolic links. Unix only, off by default.",
    spec: "114-metadata-x-exec-mode-and-x-symlink",
  },
  {
    name: "A button for a saved text",
    code: "x-text-intent",
    state: "experiment",
    summary:
      "The sender suggests show, copy or open link, and nothing happens until you press. For apps built on the library, off by default.",
    spec: "1110-what-to-do-with-a-saved-text-x-text-intent",
  },
  {
    name: "Reuse what was sent before",
    state: "experiment",
    summary:
      "Skip bytes the receiver already has from the same sender. Built in the Rust library and the command with no new messages, off by default. A hint that saves round trips, x-content-reuse, is a design only.",
    spec: "96-reusing-what-a-peer-sent-before",
  },
  {
    name: "Volunteer relays",
    code: "x-relay-list",
    state: "experiment",
    summary:
      "Run a relay for others with peerdrop relay, and limit its speed and monthly data. Relays can join a signed list, and a device can choose from it. Listing and choosing are off by default. Nobody outside the project has reviewed the signing, and you must name the first relay yourself.",
    spec: "118-volunteer-relays-x-relay-list",
    more: {
      label: "Run a relay",
      href: "/docs/commands#run-a-relay-for-others",
    },
  },
  {
    name: "Spoken codes across networks",
    code: "x-rendezvous",
    state: "experiment",
    summary:
      "Volunteers hold a short hint, so that a spoken code can find a device on another network. A relay does this only with its own switch. The Python peer can use it, and the command cannot yet. Nobody outside the project has reviewed it.",
    spec: "1112-meeting-by-code-across-networks-x-rendezvous",
  },
  {
    name: "Small files in batches",
    code: "x-small-batch",
    state: "experiment",
    summary:
      "Pack many files of up to 256 KiB onto one stream. Each file keeps its own check and result. Built in the Rust library and in Python, off by default, with no switch in the command yet. It waits for real-network measurements.",
    spec: "119-small-file-batching-x-small-batch",
  },
  {
    name: "Direct from a browser",
    code: "rtc",
    state: "experiment",
    summary:
      "A browser and a Python peer connect over WebRTC, with no relay. The two exchange signed codes first. Our web page does not use it, and it has not been tried between two real devices.",
    more: { label: "The design", href: "/docs/rtc-binding" },
  },
  {
    name: "Local network without iroh",
    code: "lan-quic, lan-tcp",
    state: "experiment",
    summary:
      "Two devices on one network connect with plain QUIC or TLS over TCP. Python and the Rust library offer both. The development build of the command adds --experimental-lan-tcp. Both stay off by default. Nobody outside the project has reviewed the identity check.",
    more: { label: "The design", href: "/docs/lan-bindings" },
  },
  {
    name: "Upgrade a browser to a direct path",
    code: "x-webrtc",
    state: "draft",
    summary:
      "A written design that starts over a relay and moves the file bytes to WebRTC. No code exists. In a test on one PC a page took about 6 MB/s and its relay carried about 24 MB/s, so the page was the limit.",
    more: { label: "The design", href: "/docs/x-webrtc" },
  },
  {
    name: "One large file over several streams",
    code: "x-striped",
    state: "draft",
    summary:
      "A written design to split one large file over parallel streams without hashing it first. No code exists.",
    more: { label: "The design", href: "/docs/x-striped" },
  },
]

export const doesNot: string[] = [
  "Keep folders in sync. It sends a set of files once.",
  "Store files for a peer that is offline. Both sides are online during a transfer.",
  "Run accounts, contact lists or a central server of its own.",
  "Decide your interface, history or contacts. That is your app's job.",
  "Run on iPhone or iPad. Nobody has tried it there.",
  "Go direct from our web page yet. It always uses a relay.",
  "Sign its archives. Each has a checksum.",
]

export const does: string[] = [
  "Send files and whole folders between two programs that never met.",
  "Prove both peers' keys and encrypt every byte.",
  "Check every file with BLAKE3 before it is saved.",
  "Resume after a cut, a crash or a network change, sending only what is missing.",
  "Keep traffic direct, local or on your own relays when you ask.",
  "Grant limited access with a link, and report truthfully what was saved.",
]
