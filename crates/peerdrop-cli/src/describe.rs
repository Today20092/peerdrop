//! `describe`: the interface as data, made from the interface itself, so it
//! cannot say something else than what the program does.

use clap::{Arg, Command};
use serde_json::{Value, json};

use crate::reply::{
    DECLINES, ENVELOPE, EXITS, Exit, REASONS, Recovery, Reply, Result, WARNINGS, closest, declined,
};

/// What a program that starts a command has to know before and after it.
pub struct Facts {
    command: &'static str,
    /// `read`: changes nothing that lasts. `write`: adds something.
    /// `destructive`: ends or removes something for good.
    effect: &'static str,
    /// The options with which it is `destructive`, or allows a second copy.
    careful: &'static [&'static str],
    /// How to take it back.
    undo: &'static str,
    /// The fields of its reply beside [`ENVELOPE`], in all its events.
    returns: &'static [(&'static str, &'static str)],
}

const NOTHING: &str = "changes nothing";
const SAVED_UNLISTED: (&str, &str) = (
    "saved_unlisted",
    "how many saved items have no path in this reply's saved list, if any",
);
const EXECUTABLES: (&str, &str) = (
    "executables",
    "of a fetch with --experimental-exec: how many saved files can run, or how many would with --dry-run",
);
const KEY_STORE: (&str, &str) = (
    "store",
    "where the identity key is: files (in this home) or system",
);
const KEY_ENTRY: (&str, &str) = (
    "entry",
    "with system: the name of the entry, after `PeerDrop/`",
);
const STOP_HEARD: &str = "whether the transfer accepted the request, including between attempts. Its final reply says how it ended";
const STOP_ITEMS: &str =
    "the items requested with --item. Check the transfer's final reply for each result";

const FACTS: &[Facts] = &[
    Facts {
        command: "peerdrop send",
        effect: "write",
        careful: &[],
        undo: "cannot be undone: the other person has a copy",
        returns: SENT,
    },
    Facts {
        command: "peerdrop fetch",
        effect: "write",
        careful: &["--replace"],
        undo: "delete the files in `saved`. A file that --replace took the place of is gone",
        returns: FETCHED,
    },
    Facts {
        command: "peerdrop check",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            (
                "state",
                "arrived, partial, not_arrived, active, running or unknown",
            ),
            ("items", ITEMS),
            ("skipped", "how many items the receiver chose not to take"),
            (
                "last_problem",
                "user_declined, no_answer or cancelled: only a person may ask for another try, so there is no retry in `recovery`",
            ),
        ],
    },
    Facts {
        command: "peerdrop retry",
        effect: "write",
        careful: &["--accept-copy"],
        undo: "as for the `send` or `fetch` that it goes on with",
        returns: RETRIED,
    },
    Facts {
        command: "peerdrop cancel",
        effect: "destructive",
        careful: &[],
        undo: "cannot be undone: send again under a new id",
        returns: &[("cancelled", STOP_HEARD), ("items", STOP_ITEMS)],
    },
    Facts {
        command: "peerdrop pause",
        effect: "write",
        careful: &[],
        undo: "peerdrop retry ID, on the side that started it",
        returns: &[("paused", STOP_HEARD), ("items", STOP_ITEMS)],
    },
    Facts {
        command: "peerdrop list",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            (
                "transfers",
                "newest first: id, kind, outcome, recovery, up to five paths or into",
            ),
            ("more", "how many are not shown"),
            (
                "unreadable",
                "ids whose record is damaged or from a newer version: check with that version, and do not send again",
            ),
            (
                "served",
                "with --served: what others sent here or fetched, newest first",
            ),
            ("served[].saved_unlisted", SAVED_UNLISTED.1),
            (
                "arrivals",
                "with --arrivals: at_ms and saved count, newest first, up to 100",
            ),
        ],
    },
    Facts {
        command: "peerdrop serve",
        effect: "write",
        careful: &[],
        undo: "stop it; delete the files in `saved`",
        returns: &[
            ("link", "ready: where this machine is. It holds no token"),
            ("tokens", "ready: how many tokens there are"),
            (
                "grants",
                "ready, with --experimental-grants: who may leave files unasked. peer, label, into, routes, state and unused_90_days of each, or null if that cannot be read",
            ),
            ("code", "code: the spoken code, a secret until it is used"),
            ("expires_in_s", "code: how long it works, in seconds"),
            ("label", "accepted_by_grant: what the device is called here"),
            (
                "not_covered",
                "asked: why the grant of this device does not cover the offer, such as daily_bytes or not_local",
            ),
            ("message", "asked, with not_local: what usually helps"),
            (
                "by_grant",
                "received: true if a grant took it and nobody was asked",
            ),
            ("claims", "asked: what the sender calls itself. Not proven"),
            (
                "items",
                "asked, accepted_by_grant, receiving and sharing: how many. received and shared: how they ended. A whole file sent without a receipt stays unconfirmed even after a cancel",
            ),
            (
                "bytes",
                "asked and accepted_by_grant: how many, if the sender knows",
            ),
            (
                "executables",
                "asked: how many files will be able to run if you say yes. received: how many saved files can",
            ),
            (
                "names",
                "asked, accepted_by_grant, receiving and sharing: the first names",
            ),
            ("into", "asked, accepted_by_grant and receiving: the folder"),
            ("token", "asked: the id of the token it came with"),
            ("number", "asked: compare it with the other device"),
            ("paired", "asked: the name of the paired device"),
            (
                "key_changed",
                "asked: the paired device whose name the sender has",
            ),
            ("can_select", "asked: whether `approve --item` works"),
            ("state", "received and shared: arrived or partial"),
            ("saved", "received: where the files are"),
            SAVED_UNLISTED,
            ("unmarked", "received: a file has no mark as a download"),
            ("path", WAY),
            ("volunteer_relay", "whether a volunteer's relay carried it"),
        ],
    },
    Facts {
        command: "peerdrop serve install",
        effect: "write",
        careful: &[],
        undo: "peerdrop serve uninstall",
        returns: &[
            ("installed", "systemd, launchd or scheduled_task"),
            ("file", "the service definition when held in a file"),
            ("starts_without_login", "false for the receiver"),
        ],
    },
    Facts {
        command: "peerdrop serve status",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[("serving", "whether a receiver runs in this home")],
    },
    Facts {
        command: "peerdrop serve uninstall",
        effect: "destructive",
        careful: &[],
        undo: "peerdrop serve install",
        returns: &[(
            "uninstalled",
            "whether the receiver registration was removed",
        )],
    },
    Facts {
        command: "peerdrop token create",
        effect: "write",
        careful: &[],
        undo: "peerdrop token revoke ID",
        returns: &[
            ("allows", TOKEN),
            ("into", TOKEN),
            ("share", TOKEN),
            ("asks", TOKEN),
            ("allows_exec", TOKEN),
            ("label", TOKEN),
            ("expires_ms", TOKEN),
            ("max_uses", TOKEN),
            ("max_total_bytes", TOKEN),
            ("first_peer", TOKEN),
            ("link_file", "the file with the link, which is a secret"),
        ],
    },
    Facts {
        command: "peerdrop token list",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[(
            "tokens",
            "id, allows, limits and use of each, without secrets",
        )],
    },
    Facts {
        command: "peerdrop token revoke",
        effect: "destructive",
        careful: &[],
        undo: "cannot be undone: create a new token",
        returns: &[("revoked", "true")],
    },
    Facts {
        command: "peerdrop pending",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            (
                "pending",
                "the offers and pairings that wait, as `asked` tells them",
            ),
            (
                "entries",
                "with --id: path, kind and size of up to 50 items, and executable: true for a file that will be able to run",
            ),
            ("total", "with --id: how many items it has"),
            (
                "next_offset",
                "with --id: where the next page starts, or null",
            ),
        ],
    },
    Facts {
        command: "peerdrop approve",
        effect: "write",
        careful: &[],
        undo: "peerdrop cancel ID while it runs; for a pairing, peerdrop unpair",
        returns: &[
            ("answer", "approve"),
            ("items", "how many items were chosen with --item"),
        ],
    },
    Facts {
        command: "peerdrop decline",
        effect: "write",
        careful: &[],
        undo: "cannot be undone: the other person can ask again",
        returns: &[("answer", "decline")],
    },
    Facts {
        command: "peerdrop pair open",
        effect: "write",
        careful: &["--replace"],
        undo: "peerdrop unpair PEER",
        returns: PAIRING,
    },
    Facts {
        command: "peerdrop pair join",
        effect: "write",
        careful: &["--replace"],
        undo: "peerdrop unpair PEER",
        returns: PAIRING,
    },
    Facts {
        command: "peerdrop pair list",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[(
            "peers",
            "peer, label, fingerprint and paired of each device",
        )],
    },
    Facts {
        command: "peerdrop grant add",
        effect: "write",
        careful: &["--approved"],
        undo: "peerdrop grant revoke PEER. A grant that it replaced does not come back",
        returns: GRANT,
    },
    Facts {
        command: "peerdrop grant list",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            (
                "paused",
                "whether all grants are paused; null if that cannot be read",
            ),
            ("grants", GRANTS),
        ],
    },
    Facts {
        command: "peerdrop grant revoke",
        effect: "destructive",
        careful: &[],
        undo: "cannot be undone: make a new grant",
        returns: &[("revoked", "false if none stood")],
    },
    Facts {
        command: "peerdrop grant pause",
        effect: "write",
        careful: &[],
        undo: "peerdrop grant resume --approved, which needs the user's yes",
        returns: &[("paused", "true")],
    },
    Facts {
        command: "peerdrop grant resume",
        effect: "write",
        careful: &["--approved"],
        undo: "peerdrop grant pause",
        returns: &[
            ("paused", "false once grants count"),
            (
                "grants",
                "without --approved: grants that could count again, including temporarily unavailable folders",
            ),
        ],
    },
    Facts {
        command: "peerdrop unpair",
        effect: "destructive",
        careful: &["--revoke-tokens"],
        undo: "pair the two devices again",
        returns: &[
            ("unpaired", "whether it was paired"),
            ("grant_revoked", "true if it had a grant, which ended"),
            ("revoked", "the tokens that ended"),
            ("its_tokens", "tokens for this device alone that still work"),
            (
                "open_tokens",
                "tokens for anyone with the link that still work",
            ),
        ],
    },
    Facts {
        command: "peerdrop discover",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[("peers", "id, protocol and claims of each device")],
    },
    Facts {
        command: "peerdrop localsend discover",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[("devices", "`to` for `localsend send`, and claims, of each")],
    },
    Facts {
        command: "peerdrop localsend send",
        effect: "write",
        careful: &[],
        undo: "cannot be undone: the other person has a copy",
        returns: &[
            (
                "state",
                "acknowledged: LocalSend said that it has every item, which is no PeerDrop receipt. Or partial",
            ),
            ("items", ITEMS),
            ("to", "names exactly the device that answered, for --to"),
            ("claims", LOCALSEND_CLAIMS),
            ("left_out", "what was named and is not sent, and why"),
            EXTERNAL,
        ],
    },
    Facts {
        command: "peerdrop localsend receive",
        effect: "write",
        careful: &[],
        undo: "stop it; delete the files in `saved`",
        returns: &[
            (
                "fingerprint",
                "ready: of this machine. asked and received: of the sender",
            ),
            (
                "proven",
                "asked: whether the sender showed that it holds the key of the fingerprint",
            ),
            ("port", "ready: the TCP port that has to be open"),
            ("into", "ready and asked: the folder"),
            ("claims", LOCALSEND_CLAIMS),
            ("items", "asked: how many. received: how they ended"),
            ("bytes", "asked: how many"),
            ("names", "asked: the first names"),
            ("state", "received: arrived or partial"),
            ("saved", "received: where the files are"),
            ("unmarked", "received: a file has no mark as a download"),
            EXTERNAL,
        ],
    },
    Facts {
        command: "peerdrop wormhole send",
        effect: "write",
        careful: &[],
        undo: "stop it before the code is used. After that the other person has a copy",
        returns: &[
            (
                "code",
                "code: what the other person types, a secret until it is used",
            ),
            (
                "state",
                "ended: acknowledged, the other program said that it has every item, which is no PeerDrop receipt. Or partial",
            ),
            (
                "items",
                "ended: total, counts by how they ended, and `not_arrived`",
            ),
            ("path", WAY),
            ("left_out", "ended: what was named and is not sent, and why"),
        ],
    },
    Facts {
        command: "peerdrop wormhole receive",
        effect: "write",
        careful: &[],
        undo: "delete the files in `saved`",
        returns: &[
            ("state", "arrived or partial"),
            ("items", ITEMS),
            ("saved", "where the files are"),
            ("unmarked", "a file has no mark as a download"),
            ("path", WAY),
        ],
    },
    Facts {
        command: "peerdrop sendme send",
        effect: "write",
        careful: &[],
        undo: "stop it before the ticket is used. After that the other person has a copy",
        returns: &[
            (
                "ticket_file",
                "ready: the file with the ticket, which is a secret",
            ),
            (
                "state",
                "ended: sent, the other device has every byte, and nothing says that it saved them",
            ),
            (
                "items",
                "ended: total, counts by how they ended, and `not_arrived`. At best unconfirmed",
            ),
            ("path", WAY),
            ("left_out", "ended: what was named and is not sent, and why"),
            EXTERNAL,
        ],
    },
    Facts {
        command: "peerdrop sendme receive",
        effect: "write",
        careful: &[],
        undo: "delete the files in `saved`",
        returns: &[
            ("state", "arrived or partial"),
            ("items", ITEMS),
            ("saved", "where the files are"),
            ("unmarked", "a file has no mark as a download"),
            ("path", WAY),
            (
                "relay",
                "the unapproved relay without login, query or fragment",
            ),
            EXTERNAL,
        ],
    },
    Facts {
        command: "peerdrop doctor",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            ("program", "version and system"),
            ("home", "counts of what is kept, and whether it is private"),
            ("network", "what works on this network"),
            (
                "connections",
                "final paths, failed dials, relay-to-direct moves and direct percent among known paths, or null if unreadable",
            ),
            ("transfers", "the newest ones, numbered"),
            ("problems", "reason, message and next of each"),
        ],
    },
    Facts {
        command: "peerdrop relay run",
        effect: "write",
        careful: &["--publish-address"],
        undo: "peerdrop relay stop",
        returns: &[
            ("url", "ready: its address"),
            ("key", "ready: its public key"),
            ("reached_by", RELAY),
            ("port", RELAY),
            ("public_port", RELAY),
            ("port_mapping", MAPPING),
            ("waiting_for", WAITING),
            ("certificate", CERTIFICATE),
            (
                "problem",
                "certificate_failed: not_proven, unreachable, rate_limited, refused or storage",
            ),
            (
                "retry_in_s",
                "certificate_failed: seconds until it may try again",
            ),
            ("address_discovery", DISCOVERY),
            ("limits", RELAY),
            (
                "suggested_limits",
                "ready, with --upload-mbit: limits that fit this line. None of them is set",
            ),
            ("announces", RELAY),
            ("rendezvous", RELAY),
            (
                "group_directory",
                "whether it is the directory of one group",
            ),
            (
                "access_file",
                "ready, with --rendezvous-access: the file with the access token of the group, \
                 a secret for each member",
            ),
        ],
    },
    Facts {
        command: "peerdrop relay check",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            ("reached", "true"),
            ("from", "here or another_relay"),
            ("key", "its public key"),
            ("limits", "what it says of its limits"),
            (
                "address_discovery",
                "whether it told this device its address on UDP port 7842: answered or silent. \
                 not_checked without a URL. silent does not stop the relay",
            ),
        ],
    },
    Facts {
        command: "peerdrop relay status",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            ("running", "whether a relay runs in this home"),
            ("set_up", "whether settings are saved"),
            ("reached_by", RELAY),
            ("port_mapping", MAPPING),
            ("waiting_for", WAITING),
            ("certificate", CERTIFICATE),
            ("address_discovery", DISCOVERY),
            ("limits", RELAY),
            ("announces", RELAY),
            ("announced", "whether another relay has its entry now"),
            (
                "announce_problem",
                "why no relay took its entry in the last round: no_checker if none answered, \
                 else a reason of relay check. null if one took it or the relay does not announce",
            ),
            ("bytes", "carried in this period"),
            ("period_ends_in_s", "seconds until the count starts again"),
            ("cap_left", "bytes left in this period"),
            ("carries", "whether it carries traffic now"),
            ("devices", "how many are connected"),
            ("connections", "how many are open"),
            ("entries", "how many relays it knows"),
            ("rendezvous", RELAY),
            (
                "group_directory",
                "whether it is the directory of one group",
            ),
            (
                "hints",
                "how many hints for spoken codes it holds now. null without --rendezvous or \
                 --rendezvous-access",
            ),
        ],
    },
    Facts {
        command: "peerdrop relay install",
        effect: "write",
        careful: &[],
        undo: "peerdrop relay uninstall",
        returns: &[
            ("installed", "systemd, launchd or scheduled_task"),
            (
                "starts_without_login",
                "whether it runs with nobody signed in",
            ),
        ],
    },
    Facts {
        command: "peerdrop relay uninstall",
        effect: "destructive",
        careful: &[],
        undo: "peerdrop relay install",
        returns: &[("uninstalled", "whether it was there and is gone")],
    },
    Facts {
        command: "peerdrop relay stop",
        effect: "write",
        careful: &[],
        undo: "peerdrop relay run",
        returns: &[("stopped", "true")],
    },
    Facts {
        command: "peerdrop keys status",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[KEY_STORE, KEY_ENTRY],
    },
    Facts {
        command: "peerdrop keys move",
        effect: "write",
        careful: &["--accept-no-backup"],
        undo: "peerdrop keys move --to files",
        returns: &[
            KEY_STORE,
            KEY_ENTRY,
            ("moved", "how many files were sealed or opened"),
        ],
    },
    Facts {
        command: "peerdrop keys unlock",
        effect: "write",
        careful: &[],
        undo: "lock the store in the system's own app",
        returns: &[KEY_STORE, KEY_ENTRY],
    },
    Facts {
        command: "peerdrop id",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[("serving", "whether `serve` runs in this home")],
    },
    Facts {
        command: "peerdrop skill",
        effect: "write",
        careful: &[],
        undo: "delete the file in `installed`, or put the one in `kept` back",
        returns: &[
            ("skill", "the text, without --into"),
            ("installed", "the file that holds it"),
            ("change", "with --into: created, updated or unchanged"),
            (
                "kept",
                "with --into: where the file is that was there before",
            ),
        ],
    },
    Facts {
        command: "peerdrop describe",
        effect: "read",
        careful: &[],
        undo: NOTHING,
        returns: &[
            ("version", "of this program"),
            ("protocols", "the PeerDrop versions it speaks"),
            ("streams", "the commands that print a line per event"),
            ("commands", "each command"),
            ("envelope", "the fields that any reply can have"),
            ("recovery_actions", "what each `recovery` means"),
            ("exit_codes", "each exit code"),
            ("reasons", "each reason"),
            ("warning_reasons", "each reason in `warnings`"),
            (
                "explained",
                "with --reason: the reason, when it comes and what to do",
            ),
        ],
    },
];

const ITEMS: &str = "total, counts by how they ended, and `not_arrived`";
const WAY: &str = "the way it went: direct or relay";
const TOKEN: &str = "what the token allows";
const LOCALSEND_CLAIMS: &str = "what the other device calls itself. Not proven";
const EXTERNAL: (&str, &str) = (
    "external_protocol",
    "name, version and version_from: `negotiated`, both sides agreed on it, or `adapter`, PeerDrop spoke it and the other program may have another version. Only once they were connected",
);
const RELAY: &str = "how the relay is set up";
const CERTIFICATE: &str = "with --publish-address: state is valid, renewal_failed: the old one still works, \
                           or missing. expires_in_s, problem, retry_in_s, and address_changes: how often the \
                           relay started again for a new address, which ends running transfers";
const MAPPING: &str = "router, by_hand, lost: the router no longer keeps the port, and is asked \
                       again every minute, or router_port_taken: an existing rule conflicts. With waiting_for \
                       also no_port_mapping or carrier_nat: what the router last said";
const WAITING: &str = "router, while a relay with --publish-address waits for its router. It opens no port then, \
                       and starts again by itself when the same router is ready. Else this field is missing";
const DISCOVERY: &str = "state is listening, off, no_tls, port_in_use, failed, not_mapped, router_port_taken \
                         or paused; port is its UDP port. Then status has connections and dropped, and ready a message";
const LAST: &str = "what went wrong last, if that is not the reason";

const SENT: &[(&str, &str)] = &[
    (
        "state",
        "arrived: the receiver saved every item. Or partial. previewed: nothing was sent",
    ),
    ("protocol", "the PeerDrop version it went by"),
    ("items", ITEMS),
    ("path", WAY),
    ("volunteer_relay", "whether a volunteer's relay carried it"),
    ("resumed_bytes", "what was there before this attempt"),
    ("entries", "with --dry-run: path and size of up to 50 items"),
    ("total", "with --dry-run: how many items it has"),
    ("bytes", "with --dry-run: how many"),
    ("left_out", "what was named and is not sent, and why"),
    ("number", "compare it with the other device"),
    ("unconfirmed", "the items that may have arrived"),
    ("unconfirmed_items", "how many there are"),
    ("last_problem", LAST),
];

const FETCHED: &[(&str, &str)] = &[
    (
        "state",
        "arrived: every item is saved. Or partial. previewed: nothing was saved",
    ),
    ("protocol", "the PeerDrop version it went by"),
    ("items", ITEMS),
    ("path", WAY),
    ("volunteer_relay", "whether a volunteer's relay carried it"),
    ("resumed_bytes", "what was there before this attempt"),
    (
        "entries",
        "with --dry-run: path and size of up to 50 items, executable: true for a file that could run, and what each `will` do here: create, rename (its name is taken, so it gets a number), replace or keep (the folder is there)",
    ),
    ("total", "with --dry-run: how many items it has"),
    ("bytes", "with --dry-run: how many"),
    ("into", "the folder"),
    ("saved", "where the files are"),
    SAVED_UNLISTED,
    ("unmarked", "a file has no mark as a download"),
    EXECUTABLES,
];

/// Of a send or a fetch.
const RETRIED: &[(&str, &str)] = &[
    ("state", "arrived or partial"),
    ("protocol", "the PeerDrop version it went by"),
    ("items", ITEMS),
    ("path", WAY),
    ("volunteer_relay", "whether a volunteer's relay carried it"),
    ("resumed_bytes", "what was there before this attempt"),
    ("into", "of a fetch: the folder"),
    ("saved", "of a fetch: where the files are"),
    SAVED_UNLISTED,
    ("unmarked", "of a fetch: a file has no mark as a download"),
    EXECUTABLES,
    ("unconfirmed", "of a send: the items that may have arrived"),
    ("unconfirmed_items", "of a send: how many there are"),
    ("last_problem", LAST),
];

const PAIRING: &[(&str, &str)] = &[
    ("link", "ready: where this machine is"),
    ("code", "code: a secret until it is used"),
    ("expires_in_s", "code: how long it works, in seconds"),
    ("number", "compare it with the other device"),
    ("pairing", "asked: true"),
    (
        "claims",
        "asked: what the other device calls itself. Not proven",
    ),
    ("fingerprint", "of the other device"),
    (
        "key_changed",
        "asked: this device was paired with another key",
    ),
    ("replaces", "asked: the paired device that makes room"),
    ("device", "ended: the paired device whose name is taken"),
    ("label", "ended: what the other device is called here"),
    ("paired", "ended: true"),
    ("paired_ms", "ended: when"),
];

const GRANT: &[(&str, &str)] = &[
    ("label", "what the device is called here"),
    ("fingerprint", "of the device"),
    ("into", "the folder, resolved"),
    (
        "routes",
        "local by default, or anywhere with --from-anywhere. The receiver's route policy still applies",
    ),
    (
        "risks",
        "with --from-anywhere: read all four warnings to the user before asking for their approval",
    ),
    ("expires_ms", "when it ends; null: when the user revokes it"),
    (
        "limits",
        "files and file_bytes of one delivery; daily_deliveries and daily_bytes of any 24 hours; at_once",
    ),
    (
        "replaces",
        "the grant that it takes the place of, as in `grant list`, or null",
    ),
    (
        "paused",
        "whether all grants are paused; null if that cannot be read",
    ),
    ("why", "with folder_refused: what kind of folder it is"),
];

const GRANTS: &str = "peer, label, fingerprint, state, into, routes, expires_ms, made_ms, last_use_ms, unused_90_days, limits, used (of 24 hours) and running of each. state is active, or why it covers nothing now";

pub fn facts(command: &str) -> Option<&'static Facts> {
    FACTS.iter().find(|facts| facts.command == command)
}

/// The line in a command's help that shows how to run it.
pub fn example(command: &Command) -> Option<String> {
    let help = command.get_long_about()?.to_string();
    let line = help.lines().find_map(|l| l.strip_prefix("Example: "));
    line.map(str::to_owned)
}

/// One reason, and what the skill says to do about it.
pub fn explain(reason: &str) -> Result<Reply> {
    let more = WARNINGS.iter().copied();
    let more = more.chain(crate::doctor::PROBLEMS.map(|(reason, when, _)| (reason, when)));
    let more = more.chain([
        ("not_received", "the file did not arrive in full"),
        (
            "hash_mismatch",
            "the received bytes did not match the file's digest",
        ),
        ("not_saved", "the receiver could not save the file"),
        (
            "storage_full",
            "the receiver ran out of space while saving an item",
        ),
        ("too_large", "an item exceeded the receiver's limit"),
        ("busy", "another command is answering the same question"),
        ("busy", "the relay asked to check an address is busy"),
        ("busy", "the LocalSend device is busy with another transfer"),
    ]);
    let mut all = reasons();
    all.extend(more.map(|(reason, when)| json!({ "reason": reason, "when": when })));
    let found: Vec<_> = all.iter().filter(|line| line["reason"] == reason).collect();
    let Some(&first) = found.first() else {
        let known = all.iter().filter_map(|line| line["reason"].as_str());
        let near = closest(reason, known.map(str::to_owned));
        let none = Reply::fail(Exit::Usage, "usage", format!("there is no reason {reason}"));
        let none = match near {
            Some(near) => none.with("closest", near),
            None => none,
        };
        return Err(none.next("peerdrop describe"));
    };
    // This program and the other peer can give the same reason.
    let whens: Vec<_> = found.iter().filter_map(|f| f["when"].as_str()).collect();
    let mut found = first.clone();
    found["when"] = whens.join("; or ").into();
    let word = format!("`{reason}`");
    let mut rows = crate::SKILL
        .lines()
        .filter_map(|l| l.strip_prefix("| ")?.split_once(" | "));
    if let Some((_, what)) = rows.find(|(have, _)| have.contains(&word)) {
        found["do"] = what.trim_end_matches(" |").into();
    }
    Ok(Reply::ok(json!({ "explained": found })))
}

/// The commands that print a line for each event, and the `event`s of theirs.
/// Every other command prints one line.
const STREAMS: [(&str, &[&str]); 7] = [
    (
        "peerdrop serve",
        &[
            "ready",
            "code",
            "asked",
            "accepted_by_grant",
            "receiving",
            "received",
            "sharing",
            "shared",
            "stopped",
        ],
    ),
    (
        "peerdrop pair open",
        &["ready", "code", "number", "asked", "ended"],
    ),
    ("peerdrop pair join", &["asked", "ended"]),
    (
        "peerdrop localsend receive",
        &["ready", "asked", "received", "stopped"],
    ),
    ("peerdrop wormhole send", &["code", "ended"]),
    ("peerdrop sendme send", &["ready", "ended"]),
    (
        "peerdrop relay run",
        &["ready", "moved", "waiting", "stopped"],
    ),
];

/// All of it, or the command whose name is `only`, with those under it.
pub fn describe(root: &Command, only: &str, brief: bool) -> Result<Reply> {
    let mut commands = Vec::new();
    for command in root.get_subcommands() {
        walk(command, "peerdrop", &mut commands);
    }
    if brief {
        for command in commands.iter_mut().filter_map(Value::as_object_mut) {
            command.retain(|field, _| ["command", "does", "effect"].contains(&field.as_str()));
        }
    }
    if !only.is_empty() {
        let name = format!("peerdrop {only} ");
        commands.retain(|c| {
            (c["command"].as_str()).is_some_and(|c| format!("{c} ").starts_with(&name))
        });
        if commands.is_empty() {
            let none = Reply::fail(Exit::Usage, "usage", format!("there is no command {only}"));
            let names = FACTS
                .iter()
                .map(|f| f.command["peerdrop ".len()..].to_owned());
            let none = match closest(only, names) {
                Some(near) => none.with("closest", near),
                None => none,
            };
            return Err(none.next("peerdrop describe --brief"));
        }
    }
    if brief || !only.is_empty() {
        return Ok(Reply::ok(json!({ "commands": commands })));
    }
    let exits: Vec<_> = EXITS
        .iter()
        .map(|(exit, when)| json!({ "code": *exit as u8, "when": when }))
        .collect();
    let envelope: serde_json::Map<_, _> = fields(ENVELOPE);
    let warnings: Vec<_> = WARNINGS
        .iter()
        .map(|(reason, when)| json!({ "reason": reason, "when": when }))
        .collect();
    Ok(Reply::ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocols": [
            String::from_utf8_lossy(peerdrop::v2::ALPN),
            String::from_utf8_lossy(peerdrop::ALPN),
        ],
        "streams": STREAMS,
        "commands": commands,
        "recovery_actions": {
            (Recovery::Check.name()): "Run check with the same id. Sends no files.",
            (Recovery::Retry.name()): "Run retry with the same id and home.",
            (Recovery::ConfirmCopy.name()): "Stop. Ask the owner before each use of --accept-copy. A retry may make a second copy.",
        },
        "exit_codes": exits,
        "reasons": reasons(),
        "envelope": envelope,
        "warning_reasons": warnings,
    })))
}

fn fields(of: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    let field = |(name, what): &(&str, &str)| ((*name).to_owned(), Value::from(*what));
    of.iter().map(field).collect()
}

fn reasons() -> Vec<Value> {
    let mut reasons: Vec<_> = REASONS
        .iter()
        .map(|(reason, when)| json!({ "reason": reason, "when": when }))
        .collect();
    reasons.push(json!({ "reason": "usage", "when": "the command line is wrong" }));
    for (_, reason) in DECLINES {
        let reply = declined(reason);
        let line: Value = serde_json::from_str(&reply.line()).unwrap_or_default();
        reasons.push(json!({
            "reason": line["reason"], "when": line["message"], "exit": reply.exit as u8,
        }));
    }
    reasons
}

fn walk(command: &Command, above: &str, all: &mut Vec<Value>) {
    let name = format!("{above} {}", command.get_name());
    if !command.is_subcommand_required_set() {
        describe_command(command, &name, all);
    }
    for sub in command.get_subcommands() {
        walk(sub, &name, all);
    }
}

fn describe_command(command: &Command, name: &str, all: &mut Vec<Value>) {
    let mut line = json!({ "command": name });
    if let Some(about) = command.get_about() {
        line["does"] = about.to_string().into();
    }
    let stream = STREAMS.iter().find(|(command, _)| *command == name);
    if let Some((_, events)) = stream {
        line["events"] = json!(events);
    }
    let args: Vec<_> = command
        .get_arguments()
        .filter(|a| !a.is_hide_set())
        .filter(|a| !matches!(a.get_id().as_str(), "help" | "version" | "home"))
        .map(option)
        .collect();
    if !args.is_empty() {
        line["options"] = args.into();
    }
    if let Some(example) = example(command) {
        line["example"] = example.into();
    }
    if let Some(facts) = facts(name) {
        line["effect"] = facts.effect.into();
        if !facts.careful.is_empty() {
            line["careful_with"] = json!(facts.careful);
        }
        line["undo"] = facts.undo.into();
        line["returns"] = fields(facts.returns).into();
    }
    all.push(line);
}

fn option(arg: &Arg) -> Value {
    let id = arg.get_id().as_str();
    let name = match arg.get_long() {
        Some(long) if arg.get_action().takes_values() => {
            let value = arg.get_value_names().and_then(|n| n.first());
            format!("--{long} {}", value.map_or(id, |n| n.as_str()))
        }
        Some(long) => format!("--{long}"),
        None => id.to_uppercase(),
    };
    let mut line = json!({ "option": name });
    if let Some(help) = arg.get_help() {
        line["does"] = help.to_string().into();
    }
    let choices = arg.get_possible_values();
    if arg.get_action().takes_values() && !choices.is_empty() {
        let choices: Vec<_> = choices.iter().map(|c| c.get_name()).collect();
        line["choices"] = json!(choices);
    }
    if arg.is_required_set() {
        line["required"] = true.into();
    }
    if let Some(default) = arg.get_default_values().first()
        && arg.get_action().takes_values()
    {
        line["default"] = default.to_string_lossy().into();
    }
    line
}
