//! `doctor`: what works here and what does not, in facts that may be passed on
//! (see `trace`).

use std::time::Duration;

use peerdrop::link::Mode;
use peerdrop::owner_only;
use peerdrop::v2::{RoutePolicy, Trust};
use serde_json::json;

use crate::home::{self, Home, Kind, now_ms};
use crate::links::parse_link;
use crate::network::{self, Network};
use crate::reply::{Reply, Result};
use crate::trace::{self, Aliases, Fact, Facts, reason};

/// The newest transfers that it tells about.
const TRANSFERS: usize = 20;

/// A problem, what it means, and the command that helps.
type Problem = (&'static str, &'static str, Option<&'static str>);

const NOT_PRIVATE: Problem = (
    "home_not_private",
    "others on this computer can read files that hold secrets",
    None,
);
const NOT_READABLE: Problem = (
    "transfers_not_readable",
    "a file about an earlier transfer is damaged, or a newer peerdrop wrote it",
    Some("peerdrop list"),
);
const STATE_NOT_READABLE: Problem = (
    "state_not_readable",
    "a file of tokens, paired devices or waiting offers is damaged",
    None,
);
const NOT_SERVING: Problem = (
    "not_serving",
    "there are tokens, but nobody can use them until `serve` runs",
    Some("peerdrop serve"),
);
const NO_NETWORK: Problem = (
    "no_network",
    "this computer has no address that another one could reach",
    None,
);
const NOT_STARTED: Problem = (
    "not_started",
    "no peer can start with these network options",
    Some("peerdrop describe doctor"),
);
const NO_RELAY: Problem = (
    "no_relay",
    "no relay answered, so only peers with a direct way here can connect",
    Some("peerdrop doctor --local"),
);
const NO_MULTICAST: Problem = (
    "no_multicast",
    "this program cannot look for peers on the local network; links still work",
    None,
);

/// All of them, for `describe --reason`.
pub const PROBLEMS: [Problem; 8] = [
    NOT_PRIVATE,
    NOT_READABLE,
    STATE_NOT_READABLE,
    NOT_SERVING,
    NO_NETWORK,
    NOT_STARTED,
    NO_RELAY,
    NO_MULTICAST,
];

pub async fn doctor(home: &Home, network: &Network) -> Result<Reply> {
    let mut problems = Vec::new();
    let mut find = |found: bool, problem: Problem| {
        if found {
            problems.push(problem);
        }
    };
    let records = home.records();
    find(
        !matches!(&records, Ok((_, bad)) if bad.is_empty()),
        NOT_READABLE,
    );
    let (records, _) = records.unwrap_or_default();
    // Damage is something to find, not a reason to stop, and its text could
    // hold anything.
    let mut damaged = false;
    let state = sound(home.state(), &mut damaged);
    let tokens = state.as_ref().and_then(|s| sound(s.tokens(), &mut damaged));
    let tokens = tokens.unwrap_or_default();
    let works = |expires: Option<u64>| expires.is_none_or(|at| at > now_ms());
    let usable = tokens.iter().filter(|t| works(t.expires_ms)).count();
    let paired = state.as_ref().and_then(|s| sound(s.peers(), &mut damaged));
    let paired = paired.unwrap_or_default();
    let paired = paired.iter().filter(|p| p.trust == Trust::Paired).count();
    let serving = sound(home.serving(), &mut damaged).flatten().is_some();
    let waiting = sound(home.pending(), &mut damaged).map_or(0, |p| p.len());
    find(damaged, STATE_NOT_READABLE);
    let secrets = home.secrets();
    let private = (secrets.iter()).all(|p| owner_only::is_private(p).unwrap_or(false));
    find(!private, NOT_PRIVATE);
    find(usable > 0 && !serving, NOT_SERVING);
    let mut at_home = Facts::from([
        ("private", private.into()),
        ("serving", serving.into()),
        ("waiting_offers", waiting.into()),
        ("tokens", tokens.len().into()),
        ("tokens_usable", usable.into()),
        ("paired_devices", paired.into()),
        ("transfers", records.len().into()),
    ]);
    if home.key_in_store() {
        at_home.insert("key_store", "system".into());
    }

    let mut net = trace::network(network);
    // With a key of its own, as this machine's peer may run now.
    let node = network::start(home::parse_key(&home::new_key())?, network, None).await;
    net.insert("started", node.is_ok().into());
    match node {
        Ok(node) => {
            if let Some(word) = node.proxy_warning() {
                net.insert("proxy", word.into());
            }
            let link = node.link(Mode::Push, None).await;
            for kind in ["loopback", "private", "shared", "public"] {
                let count = link.addrs.iter().filter(|a| trace::kind(a) == kind).count();
                net.insert(addresses(kind), count.into());
            }
            let others = link.addrs.iter().any(|a| !a.ip().is_loopback());
            find(!others, NO_NETWORK);
            let relays = match network.route {
                RoutePolicy::Auto => !network.local,
                RoutePolicy::PrivateOnly => !network.relays.is_empty(),
                RoutePolicy::DirectOnly | RoutePolicy::LocalOnly => false,
                // A later policy: no relay unless the program learns of it.
                _ => false,
            };
            net.insert("relay_wanted", relays.into());
            // Not by the link, which leaves out an address with a secret.
            let answers = node.endpoint().addr().relay_urls().next().is_some();
            net.insert("relay_answers", answers.into());
            find(relays && !answers, NO_RELAY);
            let nearby = node.nearby(false).is_ok();
            net.insert("multicast", nearby.into());
            find(!nearby, NO_MULTICAST);
            let _ = tokio::time::timeout(Duration::from_secs(3), node.close()).await;
        }
        Err(error) => {
            let why = reason(error.reason().unwrap_or_default());
            net.insert("reason", why.into());
            find(true, NOT_STARTED);
        }
    }

    let mut peers = Aliases::default();
    let transfers: Vec<Facts> = records
        .iter()
        .take(TRANSFERS)
        .zip(1_u64..)
        .map(|(record, n)| {
            let bytes: u64 = record.files.iter().filter_map(|f| f.size).sum();
            let mut facts = trace::network(&record.network);
            let outcome = record.outcome.as_deref().map_or("unknown", reason);
            facts.extend([
                ("transfer", n.into()),
                ("kind", kind(record.kind).into()),
                ("protocol", u64::from(u8::from(record.protocol)).into()),
                ("outcome", outcome.into()),
                ("paired", record.paired.into()),
                ("items", record.files.len().into()),
                ("bytes", bytes.into()),
                (
                    "minutes_ago",
                    (now_ms().saturating_sub(record.created_ms) / 60_000).into(),
                ),
            ]);
            if let Ok(link) = parse_link(&record.link, record.protocol) {
                facts.insert("peer", peers.of(&link.peer).into());
            }
            facts
        })
        .collect();
    let problems: Vec<Facts> = problems
        .into_iter()
        .map(|(reason, message, next)| {
            let mut facts = Facts::from([("reason", reason.into()), ("message", message.into())]);
            facts.extend(next.map(|next| ("next", Fact::Word(next))));
            facts
        })
        .collect();
    Ok(Reply::ok(json!({
        "program": trace::program(),
        "home": at_home,
        "network": net,
        "connections": trace::connections(home.folder()).ok(),
        "transfers": transfers,
        "problems": problems,
    })))
}

/// What could be read; `damaged` if something could not.
fn sound<T, E>(read: std::result::Result<T, E>, damaged: &mut bool) -> Option<T> {
    *damaged |= read.is_err();
    read.ok()
}

fn addresses(kind: &str) -> &'static str {
    match kind {
        "loopback" => "addresses_loopback",
        "private" => "addresses_private",
        "shared" => "addresses_shared",
        _ => "addresses_public",
    }
}

fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Send => "send",
        Kind::Fetch => "fetch",
    }
}
