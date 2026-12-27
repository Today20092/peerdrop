import { repo } from "./site"

/**
 * How PeerDrop relates to other file transfer projects. Every claim about
 * another project comes from that project's own documents or code, read on
 * `checkedOn`. Where they say nothing, the answer is "Not stated", never "No".
 * Links to repositories name the commit that was read.
 */
export const checkedOn = "25 December 2026"

export type Source = { label: string; href: string }
/** Shown as a symbol beside the answer, which says the same in words. */
export type Mark = "yes" | "part" | "unstated"
export type Fact = {
  answer: string
  mark?: Mark
  note?: string
  sources: Source[]
}

export const columns = {
  protocol: "Written protocol",
  library: "Library for your app",
  browser: "In a browser",
  reach: "Reach and servers",
  identity: "How peers are known",
  consent: "Asks before receiving",
  recovery: "Checks and resume",
} as const
export type Column = keyof typeof columns

export const tables: { title: string; intro: string; columns: Column[] }[] = [
  {
    title: "Can you build on it?",
    intro: "What a developer gets to work with.",
    columns: ["protocol", "library", "browser"],
  },
  {
    title: "What happens in a transfer?",
    intro: "How two peers meet, agree and recover.",
    columns: ["reach", "identity", "consent", "recovery"],
  },
]

export type Kind = "app" | "protocol" | "blocks"
export const kinds: Record<Kind, { title: string; body: string }> = {
  app: {
    title: "A finished tool",
    body: "People install it or open it, and send.",
  },
  protocol: {
    title: "A shared protocol",
    body: "Different programs follow one document and can talk to each other.",
  },
  blocks: {
    title: "Building blocks",
    body: "Your code moves verified data. Offers and consent are yours to design.",
  },
}

export type Project = {
  name: string
  href: string
  kind: Kind
  /** Completes "Choose it if ...". */
  choose: string
  licence: string
  release: string
  /** For the licence, the release and the reason to choose it. */
  releaseSources: Source[]
  facts: Record<Column, Fact>
}

const at =
  (project: string, commit: string) =>
  (path: string, label: string): Source => ({
    label,
    href: `https://github.com/${project}/blob/${commit}/${path}`,
  })

const localsend = at(
  "localsend/localsend",
  "c9c3e3fc01fbf96a835838b067a30f51787344bc"
)
const localsendSpec = at(
  "localsend/protocol",
  "62bd3406ec80d62f2ed46269cdc06c4dcc391083"
)
const localsendWeb = at(
  "localsend/web",
  "8fd3e7f6522f2ddc7c4cb0d237bb995ed95313c0"
)
const croc = at("schollz/croc", "2008063ff181b552938c4529cc798b24e395de24")
const wormhole = at(
  "magic-wormhole/magic-wormhole",
  "fbe1a35353cb53d2bcf17e011081b355b2201806"
)
const wormholeSpec = at(
  "magic-wormhole/magic-wormhole-protocols",
  "566ee9e9a20f251256cf8b343ec3bbcb599efecd"
)
const dashbeam = at(
  "tonyantony300/dashbeam",
  "be34eb0e9d3adf64b735a4a26e9731df9dd31e2c"
)
const blobs = at(
  "n0-computer/iroh-blobs",
  "b798eea75b9fdfce3d35c28b6213a67f8c9d8a3b"
)
const sendme = at(
  "n0-computer/sendme",
  "265c1e3cb77606b35a707fc8de70cd59785ac41f"
)
const hypercore = at(
  "holepunchto/hypercore",
  "3756655835a9a463bb57a87f984d0ab436692f54"
)
const hyperswarm = at(
  "holepunchto/hyperswarm",
  "0823b25e34223b902c2d9fb91b189151f1859a09"
)
const hyperdrive = at(
  "holepunchto/hyperdrive",
  "bd9264a4b3644738ad76b75254f044bdd61d8ec7"
)
const hyperdht = at(
  "holepunchto/hyperdht",
  "9e0a529d27c662a8b163c7ed33c2f608280f33a8"
)
const pairdrop = at(
  "schlagmichdoch/PairDrop",
  "bd8ccc29718d07d9c80a218e52cab30a1b135160"
)

const spec = (anchor: string, label = "Specification"): Source => ({
  label,
  href: `/docs/spec#${anchor}`,
})
const wormholeWelcome: Source = {
  label: "Welcome",
  href: "https://magic-wormhole.readthedocs.io/en/latest/welcome.html",
}
const wormholeEcosystem: Source = {
  label: "Ecosystem",
  href: "https://magic-wormhole.readthedocs.io/en/latest/ecosystem.html",
}
const blobsProtocol: Source = {
  label: "Protocol module",
  href: "https://docs.rs/iroh-blobs/0.105.0/iroh_blobs/protocol/index.html",
}

export const peerdrop: Project = {
  name: "PeerDrop",
  href: "/",
  kind: "protocol",
  choose:
    "you want unrelated apps to exchange files under one protocol, with consent and resume written into it, and you can build on a draft.",
  licence: "MIT or Apache 2.0",
  release: "Version 2 is a draft",
  releaseSources: [{ label: "Status", href: "/status" }],
  facts: {
    protocol: {
      mark: "part",
      answer: "Yes, a draft",
      note: "With a schema, test vectors and a kit that checks your peer.",
      sources: [{ label: "Specification", href: "/docs/spec" }],
    },
    library: {
      mark: "part",
      answer: "Rust, from Git",
      note: "No published packages yet.",
      sources: [
        { label: "Rust library", href: "/docs/rust" },
        { label: "Status", href: "/status" },
      ],
    },
    browser: {
      mark: "part",
      answer: "Through a relay",
      note: "Never direct.",
      sources: [spec("51-the-four-policies")],
    },
    reach: {
      answer: "Internet and local network",
      note: "Direct, or through an iroh relay. By default the public servers of n0 help peers find each other. You can name your own, or demand direct or local only.",
      sources: [
        spec("51-the-four-policies"),
        {
          label: "Your own servers",
          href: "/docs/commands#use-only-your-own-servers",
        },
      ],
    },
    identity: {
      answer: "A key each peer proves",
      note: "You start from a link or local discovery.",
      sources: [spec("81-fingerprints")],
    },
    consent: {
      mark: "yes",
      answer: "Yes",
      note: "Or ahead of time, with a link that allows one thing.",
      sources: [spec("64-accept-and-decline"), spec("82-tokens", "Tokens")],
    },
    recovery: {
      mark: "yes",
      answer: "BLAKE3, resumes",
      note: "With verified ranges, only missing or damaged parts cross again.",
      sources: [spec("74-asking-for-ranges")],
    },
  },
}

export const others: Project[] = [
  {
    name: "LocalSend",
    href: "https://localsend.org",
    kind: "protocol",
    choose:
      "everyone is on the same network and you want an app for phones and computers today, or a small REST protocol to implement.",
    licence: "Apache 2.0",
    release: "v1.19.1, December 2026",
    releaseSources: [
      localsend("README.md#download", "Downloads"),
      localsend("LICENSE", "Licence"),
      {
        label: "Release",
        href: "https://github.com/localsend/localsend/releases/tag/v1.19.1",
      },
    ],
    facts: {
      protocol: {
        mark: "yes",
        answer: "Yes, v2.2",
        note: "REST over HTTP or HTTPS.",
        sources: [localsendSpec("README.md", "Protocol")],
      },
      library: {
        mark: "part",
        answer: "From third parties",
        note: "One example is a Rust crate. An official library is not stated.",
        sources: [
          {
            label: "Crate",
            href: "https://docs.rs/crate/localsend/0.2.2",
          },
        ],
      },
      browser: {
        mark: "yes",
        answer: "An official web app",
        note: "web.localsend.org, over WebRTC. The installed app can also serve a download page over plain HTTP.",
        sources: [
          localsendWeb("README.md", "Web app"),
          localsendSpec(
            "README.md#5-reverse-file-transfer-http-aka-download-api",
            "Protocol §5"
          ),
        ],
      },
      reach: {
        answer: "Local network",
        note: "The installed app needs no outside server. The web app uses a signalling server.",
        sources: [
          localsend("README.md#about", "README"),
          localsendWeb("README.md#self-hosting", "Web app"),
        ],
      },
      identity: {
        answer: "Certificate fingerprint",
        note: "A random string when encryption is off.",
        sources: [localsendSpec("README.md#2-fingerprint", "Protocol §2")],
      },
      consent: {
        mark: "yes",
        answer: "Yes",
        note: "All, some or none of the files. A PIN is optional.",
        sources: [
          localsendSpec(
            "README.md#41-preparation-metadata-only",
            "Protocol §4.1"
          ),
        ],
      },
      recovery: {
        mark: "part",
        answer: "SHA-256, if the sender gives it",
        note: "Resume: not stated.",
        sources: [localsendSpec("README.md#42-send-file", "Protocol §4.2")],
      },
    },
  },
  {
    name: "Magic Wormhole",
    href: "https://magic-wormhole.readthedocs.io/en/latest/",
    kind: "protocol",
    choose:
      "two people can read each other a short code, or you want a protocol that several languages already speak.",
    licence: "MIT",
    release: "0.25.0, marked beta",
    releaseSources: [
      wormhole("LICENSE", "Licence"),
      {
        label: "PyPI",
        href: "https://pypi.org/project/magic-wormhole/0.25.0/",
      },
    ],
    facts: {
      protocol: {
        mark: "yes",
        answer: "Yes",
        note: "Its authors call the documents not yet complete.",
        sources: [wormholeSpec("README.md", "Protocols"), wormholeEcosystem],
      },
      library: {
        mark: "yes",
        answer: "Python, Rust, Go, Haskell",
        note: "Feature support differs between them.",
        sources: [wormholeEcosystem],
      },
      browser: {
        mark: "yes",
        answer: "Separate web clients",
        note: "Winden and wormhole.page.",
        sources: [wormholeEcosystem],
      },
      reach: {
        answer: "Internet and local network",
        note: "Peers meet at a mailbox server. A relay carries files when no direct path works.",
        sources: [wormholeWelcome],
      },
      identity: {
        answer: "A one-time spoken code",
        note: "SPAKE2 turns it into a strong key.",
        sources: [wormholeWelcome],
      },
      consent: {
        mark: "yes",
        answer: "Yes",
        note: "The command asks before it receives.",
        sources: [wormholeWelcome],
      },
      recovery: {
        mark: "part",
        answer: "SHA-256 in the receipt",
        note: "Resume after a restart: not stated.",
        sources: [
          wormholeSpec("file-transfer-protocol.md", "File transfer protocol"),
        ],
      },
    },
  },
  {
    name: "croc",
    href: "https://github.com/schollz/croc",
    kind: "app",
    choose:
      "you live in a terminal, or the receiver is offline: croc can also store encrypted files for later.",
    licence: "MIT",
    release: "v11.7.5, December 2026",
    releaseSources: [
      croc("README.md#encrypted-temporary-storage", "Storage"),
      croc("LICENSE", "Licence"),
      {
        label: "Release",
        href: "https://github.com/schollz/croc/releases/tag/v11.7.5",
      },
    ],
    facts: {
      protocol: {
        mark: "part",
        answer: "In part",
        note: "One handshake has a specification. One for the whole protocol is not stated.",
        sources: [croc("src/pakekey/PQ.md", "Handshake")],
      },
      library: {
        mark: "yes",
        answer: "Go package",
        note: "A community app for Apple devices embeds croc.",
        sources: [
          {
            label: "Package",
            href: "https://pkg.go.dev/github.com/schollz/croc/v11@v11.7.5/src/croc",
          },
          croc("README.md#on-desktop", "README"),
        ],
      },
      browser: {
        mark: "yes",
        answer: "Yes",
        note: "getcroc.com works with the command.",
        sources: [croc("README.md#no-install", "README")],
      },
      reach: {
        answer: "Internet and local network",
        note: "Direct, with a relay as fallback. You can run your own relay.",
        sources: [croc("README.md#about", "README")],
      },
      identity: {
        answer: "A shared code phrase",
        note: "PAKE turns it into a key.",
        sources: [croc("README.md#usage", "README")],
      },
      consent: {
        mark: "yes",
        answer: "Yes",
        note: "Unless the receiver passes --yes.",
        sources: [croc("src/croc/croc.go#L2766-L2789", "Code")],
      },
      recovery: {
        mark: "yes",
        answer: "xxHash by default, resumes",
        sources: [
          croc("README.md#about", "README"),
          croc("src/cli/cli.go#L123", "Code"),
        ],
      },
    },
  },
  {
    name: "DashBeam",
    href: "https://www.dashbeam.net",
    kind: "app",
    choose:
      "you want a ready app with paired devices on desktop, Android and the web, or an MCP server for an agent.",
    licence: "AGPL 3.0",
    release: "v0.7.4, December 2026",
    releaseSources: [
      dashbeam("engine/cli/README.md", "MCP guide"),
      dashbeam("LICENSE", "Licence"),
      {
        label: "Release",
        href: "https://github.com/tonyantony300/dashbeam/releases/tag/v0.7.4",
      },
    ],
    facts: {
      protocol: {
        mark: "unstated",
        answer: "Not stated",
        note: "Its share tickets also open in sendme.",
        sources: [
          dashbeam("README.md#under-the-hood", "README"),
          dashbeam("engine/cli/README.md", "CLI guide"),
        ],
      },
      library: {
        mark: "part",
        answer: "Rust crates in its repository",
        note: "Under the AGPL. A published package is not stated.",
        sources: [dashbeam("engine/protocol/Cargo.toml", "Crate")],
      },
      browser: {
        mark: "yes",
        answer: "Yes, through a relay",
        note: "With limited throughput.",
        sources: [
          dashbeam(
            "docs/troubleshooting.md#a-transfer-stalls-or-fails-partway",
            "Troubleshooting"
          ),
        ],
      },
      reach: {
        answer: "Internet and local network",
        note: "Direct, or through an iroh relay. You can run your own.",
        sources: [dashbeam("README.md#connecting-across-networks", "README")],
      },
      identity: {
        answer: "A device key",
        note: "You start from a ticket, a link or a paired device.",
        sources: [dashbeam("README.md#the-building-blocks", "README")],
      },
      consent: {
        mark: "yes",
        answer: "Yes",
        note: "A device you mark as trusted skips the prompt.",
        sources: [dashbeam("README.md#features", "README")],
      },
      recovery: {
        mark: "yes",
        answer: "BLAKE3, resumes",
        note: "Asks only for the parts it lacks.",
        sources: [dashbeam("README.md#blobs", "README")],
      },
    },
  },
  {
    name: "PairDrop",
    href: "https://pairdrop.net",
    kind: "app",
    choose: "nobody can install anything and everyone has a browser.",
    licence: "GPL 3.0",
    release: "v1.11.5, December 2026",
    releaseSources: [
      pairdrop("LICENSE", "Licence"),
      {
        label: "Release",
        href: "https://github.com/schlagmichdoch/PairDrop/releases/tag/v1.11.5",
      },
    ],
    facts: {
      protocol: {
        mark: "unstated",
        answer: "Not stated",
        note: "Its FAQ lists compatible third-party apps.",
        sources: [pairdrop("docs/faq.md", "FAQ")],
      },
      library: {
        mark: "unstated",
        answer: "Not stated",
        note: "You can host the web app yourself.",
        sources: [pairdrop("docs/host-your-own.md", "Hosting")],
      },
      browser: {
        mark: "yes",
        answer: "Yes, it is a web app",
        note: "Direct between browsers over WebRTC.",
        sources: [pairdrop("README.md", "README")],
      },
      reach: {
        answer: "Local network, or internet by pairing or room",
        note: "A server introduces peers. A TURN relay helps behind NAT.",
        sources: [
          pairdrop("README.md", "README"),
          pairdrop("docs/technical-documentation.md", "Technical notes"),
        ],
      },
      identity: {
        answer: "Its server introduces them",
        note: "The FAQ says you have to trust that server.",
        sources: [pairdrop("docs/faq.md", "FAQ")],
      },
      consent: {
        mark: "yes",
        answer: "Yes",
        note: "Paired devices can be set to auto-accept.",
        sources: [
          pairdrop("README.md", "README"),
          pairdrop("public/lang/en.json#L66-L68", "Interface text"),
        ],
      },
      recovery: {
        mark: "unstated",
        answer: "Not stated",
        sources: [
          pairdrop("docs/technical-documentation.md", "Technical notes"),
        ],
      },
    },
  },
  {
    name: "iroh-blobs and sendme",
    href: "https://docs.iroh.computer/protocols/blobs",
    kind: "blocks",
    choose:
      "you write Rust, address data by its hash, and want to design offers and consent yourself. sendme is the ready command.",
    licence: "MIT or Apache 2.0",
    release: "0.105.0, not yet called production quality",
    releaseSources: [
      blobs("README.md", "README"),
      { label: "Crate", href: "https://docs.rs/crate/iroh-blobs/0.105.0" },
    ],
    facts: {
      protocol: {
        mark: "yes",
        answer: "In the crate's documentation",
        note: "Requests and answers for blobs named by hash.",
        sources: [blobsProtocol],
      },
      library: {
        mark: "yes",
        answer: "Rust crate",
        sources: [blobs("README.md", "README")],
      },
      browser: {
        mark: "part",
        answer: "iroh runs there, through a relay",
        note: "For iroh-blobs itself: not stated.",
        sources: [
          {
            label: "iroh in browsers",
            href: "https://docs.iroh.computer/languages/wasm-browser",
          },
        ],
      },
      reach: {
        answer: "Internet",
        note: "Direct, with an iroh relay as fallback.",
        sources: [
          sendme("README.md", "sendme"),
          {
            label: "Relays",
            href: "https://docs.iroh.computer/concepts/relays",
          },
        ],
      },
      identity: {
        answer: "A key for each endpoint",
        note: "A ticket holds the address and the hash.",
        sources: [
          sendme("README.md", "sendme"),
          blobs("README.md#getting-started", "README"),
        ],
      },
      consent: {
        mark: "part",
        answer: "Usually the receiver starts it",
        note: "It requests data by hash, so there is no offer to accept. The protocol also has push requests, which the sender starts.",
        sources: [blobsProtocol],
      },
      recovery: {
        mark: "yes",
        answer: "BLAKE3, resumes",
        note: "Checked while it streams.",
        sources: [
          sendme("README.md", "sendme"),
          {
            label: "Blobs",
            href: "https://docs.iroh.computer/protocols/blobs",
          },
        ],
      },
    },
  },
  {
    name: "Pear: Hyperswarm and Hyperdrive",
    href: "https://docs.pears.com/p2p/",
    kind: "blocks",
    choose:
      "you write JavaScript and many peers follow a folder that keeps changing, instead of one delivery that ends.",
    licence: "MIT (Hyperswarm), Apache 2.0 (Hyperdrive)",
    release: "4.17.2 and 13.3.4, September 2026",
    releaseSources: [
      {
        label: "Hyperswarm",
        href: "https://github.com/holepunchto/hyperswarm/releases/tag/v4.17.2",
      },
      {
        label: "Hyperdrive",
        href: "https://github.com/holepunchto/hyperdrive/releases/tag/v13.3.4",
      },
    ],
    facts: {
      protocol: {
        mark: "unstated",
        answer: "Not stated",
        note: "Hypercore promises that its wire protocol stays compatible from version 10.",
        sources: [hypercore("README.md#features", "Hypercore")],
      },
      library: {
        mark: "yes",
        answer: "JavaScript packages",
        sources: [
          hyperswarm("README.md#installation", "Hyperswarm"),
          hyperdrive("README.md#install", "Hyperdrive"),
        ],
      },
      browser: {
        mark: "unstated",
        answer: "Not stated",
        sources: [
          {
            label: "The stack",
            href: "https://docs.pears.com/p2p/explanation/how-the-stack-fits-together/",
          },
        ],
      },
      reach: {
        answer: "Internet",
        note: "Peers meet in a DHT with public bootstrap servers, and connect by hole punching.",
        sources: [hyperdht("README.md", "HyperDHT")],
      },
      identity: {
        answer: "A Noise public key",
        note: "Peers find each other by a shared topic.",
        sources: [hyperswarm("README.md#hyperswarm-api", "Hyperswarm")],
      },
      consent: {
        mark: "unstated",
        answer: "Not stated",
        note: "A firewall function can refuse a peer.",
        sources: [hyperswarm("README.md#hyperswarm-api", "Hyperswarm")],
      },
      recovery: {
        mark: "yes",
        answer: "Signed Merkle trees",
        note: "A peer can fetch only the parts it wants.",
        sources: [hypercore("README.md#features", "Hypercore")],
      },
    },
  },
]

export const projects = [peerdrop, ...others]

/** Anchor of a project on /compare. */
export const slug = (p: Project) =>
  p.name.toLowerCase().replace(/[^a-z0-9]+/g, "-")

/** The columns that the overview can show as a symbol. */
export const marked = [
  "protocol",
  "library",
  "browser",
  "consent",
  "recovery",
] as const satisfies Column[]

export const behind: { title: string; body: string; sources: Source[] }[] = [
  {
    title: "The protocol can still change",
    body: "Version 2 is a draft. Any rule may change before 2.0.",
    sources: [{ label: "Status", href: "/status" }],
  },
  {
    title: "No outside security review by people",
    body: "The project and two AI models have reviewed it. No outside specialist has.",
    sources: [{ label: "Security", href: "/security" }],
  },
  {
    title: "No packages in a registry",
    body: "The command is a preview download on GitHub. The library comes from Git.",
    sources: [{ label: "Registry packages, #41", href: `${repo}/issues/41` }],
  },
  {
    title: "Browsers always use a relay",
    body: "PairDrop goes direct from a web page. PeerDrop does not.",
    sources: [
      { label: "Route policy", href: "/docs/spec#51-the-four-policies" },
      pairdrop("docs/faq.md", "PairDrop FAQ"),
    ],
  },
  {
    title: "Few apps speak it",
    body: "Waft does, on version 1. Magic Wormhole lists more than a dozen programs.",
    sources: [
      { label: "Waft", href: "https://github.com/Today20092/waft" },
      wormholeEcosystem,
    ],
  },
]

export const noRanking =
  "There is no speed ranking here. We know of no test that runs PeerDrop and these tools side by side on the same machines and network."

/**
 * What each project is for, and what it runs on, from the top layer down. Each
 * layer has one cell for each job. Read on `stackCheckedOn`.
 */
/** Files in public/logos/ (from favicons.page) for the names in `stack`. */
export const logos: Record<string, string> = {
  iroh: "iroh",
  "iroh-docs": "iroh",
  Syncthing: "syncthing",
  "Block Exchange": "syncthing",
  "Its own": "syncthing",
  "Pear Hyperbee": "pear",
  "Pear Hyperswarm": "pear",
  "VPN, such as Tailscale": "tailscale",
}
export const stackCheckedOn = "27 December 2026"
export const stack: {
  jobs: string[]
  layers: { name: string; body: string; cells: string[] }[]
  network: string[]
  sources: Source[]
} = {
  jobs: [
    "Send a file once",
    "Share small records",
    "Mirror a folder",
    "Share a database",
  ],
  layers: [
    {
      name: "App",
      body: "what people use",
      cells: ["Any app or agent", "Your app", "Syncthing", "Your app"],
    },
    {
      name: "Protocol",
      body: "what the two sides agree on",
      cells: ["PeerDrop", "iroh-docs", "Block Exchange", "Pear Hyperbee"],
    },
    {
      name: "Connection",
      body: "reaches the other device and encrypts",
      cells: ["iroh", "iroh", "Its own", "Pear Hyperswarm"],
    },
  ],
  network: ["Wi-Fi", "Internet", "VPN, such as Tailscale"],
  sources: [
    { label: "iroh-docs", href: "https://docs.rs/iroh-docs/latest/iroh_docs/" },
    {
      label: "Syncthing's protocol",
      href: "https://docs.syncthing.net/specs/bep-v1.html",
    },
    {
      label: "Hyperbee",
      href: "https://docs.pears.com/building-blocks/hyperbee",
    },
    {
      label: "The Pear stack",
      href: "https://docs.pears.com/p2p/explanation/how-the-stack-fits-together/",
    },
  ],
}
