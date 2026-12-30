import pins from "../../../docs/protocol/compatibility/bridges/targets.json"
import { repo, repoBlob } from "./site"

export const intro =
  "PeerDrop lets different apps send files using the same rules. They need a common version and a way to connect."

export const layers = [
  {
    name: "The app",
    job: "You choose what to send or where to save it.",
    now: "An app can use the command, the Rust library or its own implementation.",
    proposed: "More language packages and a local helper for apps.",
  },
  {
    name: "PeerDrop",
    job: "Both apps follow the same rules for permission, file checks and receipts.",
    now: "Versions 1 and 2.0 are frozen. Version 2 can resume interrupted transfers.",
    proposed: "",
  },
  {
    name: "The connection",
    job: "A networking library called iroh carries the encrypted file directly or through a relay.",
    now: "The apps use only routes their settings allow. A relay can pass the file along without reading it.",
    proposed:
      "Direct QUIC or TLS over TCP on a local network, and WebRTC in a browser. Experiments exist, off by default.",
  },
]

// Sender trace from two local homes. Code links follow the release that ran.
export const run = {
  file: "logo.png",
  bytes: 14808,
  source: `${repo}/blob/v0.1.0/crates`,
  note: "PeerDrop 0.1.0, protocol v2, one Windows PC, 26 December 2026. Times show what the sender observed.",
}

type Step = {
  side: "Sender" | "Receiver" | "Both"
  title: string
  body: string
  code: string
} & ({ at: number; milestone?: string } | { at?: never; milestone?: never })
export const steps: Step[] = [
  {
    side: "Sender",
    title: "Start the transfer",
    body: "The sender has the file and a link to the receiving folder. Its clock starts here.",
    at: 0,
    code: "peerdrop-cli/src/transfer.rs#L889",
  },
  {
    side: "Sender",
    title: "Find the receiver",
    body: "The sender uses the addresses in the link to try a direct connection.",
    at: 38,
    code: "peerdrop-cli/src/transfer.rs#L805",
  },
  {
    side: "Both",
    title: "Agree on the rules",
    body: "The apps verify each other’s peer ID and agree on the features they both support.",
    code: "peerdrop/src/v2/client.rs#L433",
  },
  {
    side: "Sender",
    title: "Offer the file",
    body: "The receiver gets the name and size before any file contents.",
    milestone: "Offered",
    at: 49,
    code: "peerdrop/src/v2/send.rs#L301",
  },
  {
    side: "Receiver",
    title: "Accept the offer",
    body: "The link gave permission for this folder. The sender gets the go-ahead.",
    milestone: "Accepted",
    at: 54,
    code: "peerdrop/src/v2/receive.rs#L193",
  },
  {
    side: "Sender",
    title: "Finish sending",
    body: "The sender has sent every byte. It still needs a receipt.",
    milestone: "All bytes sent",
    at: 55,
    code: "peerdrop/src/v2/send.rs#L946",
  },
  {
    side: "Receiver",
    title: "Check and save",
    body: "The receiver checks the file’s fingerprint before putting it in the folder.",
    code: "peerdrop/src/v2/receive.rs#L818-L831",
  },
  {
    side: "Receiver",
    title: "Return the receipt",
    body: "The sender records “saved”. Both copies of the image match.",
    milestone: "Save confirmed",
    at: 64,
    code: "peerdrop/src/v2/receive.rs#L1033",
  },
]

export const speakers = [
  {
    name: "The peerdrop command",
    how: "Versions 1 and 2",
    full: true,
    href: "/docs/commands",
  },
  {
    name: "Apps with the Rust library",
    how: "Versions 1 and 2",
    full: true,
    href: "/docs/rust",
  },
  {
    name: "The Python peer",
    how: "Versions 1 and 2",
    full: true,
    href: `${repo}/tree/main/interop/python`,
  },
  {
    name: "Waft",
    how: "Versions 1 and 2, since Waft 0.16.0",
    full: true,
    href: "https://github.com/Today20092/waft",
  },
  {
    name: "The browser demo",
    how: "Version 2 over a relay. Testing is incomplete",
    full: false,
    href: `${repo}/tree/main/interop/web`,
  },
]

export const bridgeSteps = [
  "Version chosen",
  "Lab adapter built",
  "Tested both ways",
  "Released",
]

export const bridgeLab = `On one Linux PC, test adapters moved sample files both ways between PeerDrop ${pins.native.release} and both LocalSend and sendme. Those test adapters do not ship with PeerDrop. The released peerdrop-sendme crate receives from sendme and does not send to it.`

// Raise done only with evidence for each consecutive step in bridges.md.
export const bridges: {
  name: string
  version: string
  protocol: string
  done: 0 | 1 | 2 | 3 | 4
  href: string
}[] = [
  {
    name: "LocalSend",
    version: pins.targets.localsend.release,
    protocol: "LocalSend v2.2 over HTTPS",
    done: 3,
    href: "https://localsend.org",
  },
  {
    name: "sendme",
    version: pins.targets.sendme.release,
    protocol: "iroh-blobs 0.103.1",
    done: 4,
    href: "https://github.com/n0-computer/sendme",
  },
]

export const releasedBridges = bridges.filter(
  (b) => b.done === bridgeSteps.length
).length

export const bridgeSources = {
  evidence: `${repoBlob}/docs/protocol/compatibility/bridges.md`,
  issue: `${repo}/issues/172`,
  survey: `${repo}/issues/164`,
  offline: `${repo}/issues/168`,
  nearby: `${repo}/issues/170`,
}

// The original survey counts a project and its protocol documentation once.
export const survey = [
  {
    family: "Local networks",
    question: "How do you find a nearby device and ask permission over HTTP?",
    names: ["LocalSend", "qrcp"],
  },
  {
    family: "Spoken codes",
    question: "How can two people connect using a short code?",
    names: ["croc", "Magic Wormhole", "Portal"],
  },
  {
    family: "Browsers and WebRTC",
    question: "Can a browser save a large file as it arrives?",
    names: [
      "PairDrop",
      "FilePizza",
      "file-transfer-go",
      "ShareDrop",
      "Snapdrop",
    ],
  },
  {
    family: "iroh and QUIC",
    question:
      "What else must match when two apps use the same network library?",
    names: ["iroh", "sendme", "DashBeam"],
  },
  {
    family: "Nearby devices",
    question: "Can two devices find each other and transfer without a router?",
    names: [
      "Flying Carpet",
      "nekodrop",
      "NearDrop",
      "rquickshare",
      "Packet",
      "OpenDrop",
      "Owly",
    ],
  },
  {
    family: "Sync, mesh and standards",
    question: "How do transfers resume when a connection drops?",
    names: [
      "Syncthing",
      "Reticulum",
      "tus",
      "TwinDesk",
      "nectarlink",
      "KDE Connect",
      "Warpinator",
    ],
  },
  {
    family: "Other sharing tools",
    question: "When do both people need an account, a server or a special app?",
    names: ["copyparty", "dufs", "HFS", "Taildrop", "LANDrop", "OnionShare"],
  },
]
export const surveyCount = survey.flatMap((group) => group.names).length

export const testReferences = [
  { topic: "Making a connection", names: "libp2p and RFC 8305" },
  {
    topic: "Resuming part of a file",
    names: "Hypercore, BitTorrent BEP 52 and rsync",
  },
  {
    topic: "Moving data between programs",
    names: "rclone, Arrow C Data and gRPC",
  },
  { topic: "Receiving files in a web app", names: "Web Share Target" },
]
