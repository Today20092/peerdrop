//! What a person may pass on to whoever helps them: `--trace-out`, and the
//! facts of `doctor`.
//!
//! Nothing is scrubbed here, because nothing has to be: a [`Fact`] holds a
//! number, a yes or no, or a word that is written in this program. A name, a
//! link, an address, a token or the text of an error has no way in. Peers and
//! transfers are numbered as they come up.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use peerdrop::v2::RoutePolicy;
use peerdrop::{ActivePath, Error, Event, owner_only};
use serde::Serialize;
use serde_json::Value;

use crate::network::Network;
use crate::reply::{DECLINES, Exit, REASONS, Reply, Result};
use crate::transfer::lock;

/// Something that says nothing about who, where or what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Fact {
    Word(&'static str),
    Number(u64),
    Flag(bool),
}

impl From<&'static str> for Fact {
    fn from(word: &'static str) -> Self {
        Self::Word(word)
    }
}

impl From<u64> for Fact {
    fn from(number: u64) -> Self {
        Self::Number(number)
    }
}

impl From<usize> for Fact {
    fn from(number: usize) -> Self {
        Self::Number(number as u64)
    }
}

impl From<bool> for Fact {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

pub type Facts = BTreeMap<&'static str, Fact>;

/// This program and what it runs on.
pub fn program() -> Facts {
    Facts::from([
        ("version", env!("CARGO_PKG_VERSION").into()),
        ("system", std::env::consts::OS.into()),
        ("processor", std::env::consts::ARCH.into()),
    ])
}

/// What was asked of the network, without the names of its servers.
pub fn network(network: &Network) -> Facts {
    Facts::from([
        ("local", network.local.into()),
        ("route", policy(network.route).into()),
        ("relays_given", network.relays.len().into()),
        ("lookups_given", network.lookup.len().into()),
        ("own_authority", network.ca.is_some().into()),
        (
            "volunteer_relays",
            network.experimental_volunteer_relays.into(),
        ),
        ("lan_tcp", network.experimental_lan_tcp.into()),
    ])
}

fn policy(policy: RoutePolicy) -> &'static str {
    match policy {
        RoutePolicy::Auto => "auto",
        RoutePolicy::DirectOnly => "direct_only",
        RoutePolicy::LocalOnly => "local_only",
        RoutePolicy::PrivateOnly => "private_only",
        _ => "other",
    }
}

/// A reason as this program writes it, or `other` for what it does not know.
pub fn reason(text: &str) -> &'static str {
    const MORE: [&str; 3] = ["arrived", "previewed", "usage"];
    let own = REASONS.iter().map(|(reason, _)| *reason).chain(MORE);
    let known = own.chain(DECLINES.iter().map(|(name, _)| *name));
    known.into_iter().find(|r| *r == text).unwrap_or("other")
}

/// What kind of address it is.
pub fn kind(addr: &SocketAddr) -> &'static str {
    match addr.ip().to_canonical() {
        ip if ip.is_loopback() => "loopback",
        IpAddr::V4(ip) => match ip.octets() {
            _ if ip.is_private() || ip.is_link_local() => "private",
            [100, 64..=127, ..] => "shared",
            _ => "public",
        },
        IpAddr::V6(ip) if ip.is_unique_local() || ip.is_unicast_link_local() => "private",
        IpAddr::V6(_) => "public",
    }
}

fn way(path: &ActivePath) -> &'static str {
    match path {
        ActivePath::Relay(_) if crate::volunteer::is_volunteer(path) => "volunteer_relay",
        ActivePath::Relay(_) => "relay",
        ActivePath::Direct(addr) => kind(addr),
        _ => "other",
    }
}

/// Why a receive grant did not cover an offer.
const NOT_COVERED: [&str; 16] = [
    "unreadable",
    "paused",
    "revoked",
    "pairing_ended",
    "ended",
    "clock",
    "asked_before",
    "content",
    "files",
    "file_size",
    "daily_deliveries",
    "daily_bytes",
    "at_once",
    "folder",
    "free_space",
    "not_local",
];

/// File order is permanent. Only these numbers survive an attempt.
const OUTCOMES: [&str; 11] = [
    "loopback",
    "private",
    "shared",
    "public",
    "relay",
    "volunteer_relay",
    "no_route",
    "timeout",
    "relay_to_direct",
    "connection_lost",
    "other",
];
type Counts = [u64; OUTCOMES.len()];

#[derive(Default)]
pub struct Attempt {
    connected: bool,
    last: Option<&'static str>,
    moves: u64,
}

impl Attempt {
    // A retry may settle a receipt or time out before it sends an offer.
    pub fn connected(&mut self, path: Option<ActivePath>) {
        self.connected = true;
        if let Some(path) = path {
            self.path(&path);
        }
    }

    pub fn path(&mut self, path: &ActivePath) {
        if matches!(self.last, Some("relay" | "volunteer_relay"))
            && matches!(path, ActivePath::Direct(_))
        {
            self.moves = self.moves.saturating_add(1);
        }
        self.last = Some(way(path));
    }

    pub fn record(self, home: &Path, error: Option<&Error>) -> io::Result<()> {
        let outcome = match (self.last, error) {
            (Some(way), _) => way,
            (None, _) if self.connected => "other",
            (None, Some(Error::Incompatible)) => "other",
            (None, Some(Error::NoRoute(_))) => "no_route",
            (None, Some(Error::Timeout)) => "timeout",
            (None, Some(Error::Connection(_))) => "connection_lost",
            _ => return Ok(()),
        };
        let path = home.join("connections.json");
        match owner_only::create_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        // Keep the same file locked across the whole read and update.
        let mut file = open_counts(&path, true)?;
        let mut counts = read_counts(&file)?;
        for (name, count) in OUTCOMES.into_iter().zip(&mut counts) {
            let add = if name == "relay_to_direct" {
                self.moves
            } else {
                u64::from(name == outcome)
            };
            *count = count.saturating_add(add);
        }
        file.rewind()?;
        file.write_all(&serde_json::to_vec(&counts)?)?;
        let len = file.stream_position()?;
        file.set_len(len)
    }
}

fn open_counts(path: &Path, write: bool) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() || !owner_only::is_private(path)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = File::options().read(true).write(write).open(path)?;
    // Let simultaneous commands finish, but never hang a transfer on diagnostics.
    let start = Instant::now();
    loop {
        let locked = if write {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match locked {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed().as_millis() < 100 => {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn read_counts(mut file: &File) -> io::Result<Counts> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(Counts::default());
    }
    // Twenty digits and a separator per u64, plus the opening bracket.
    let mut bytes = [0; 21 * OUTCOMES.len() + 1];
    if len > bytes.len() as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let bytes = &mut bytes[..len as usize];
    file.read_exact(bytes)?;
    let saved: Vec<u64> = serde_json::from_slice(bytes)?;
    // The first preview had nine counters, ending with relay_to_direct.
    if saved.len() != 9 && saved.len() != OUTCOMES.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut counts = Counts::default();
    counts[..saved.len()].copy_from_slice(&saved);
    Ok(counts)
}

pub fn connections(home: &Path) -> io::Result<Facts> {
    let counts = match open_counts(&home.join("connections.json"), false) {
        Ok(file) => read_counts(&file)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Counts::default(),
        Err(e) => return Err(e),
    };
    let mut facts = Facts::new();
    let (mut direct, mut relay) = (0_u128, 0_u128);
    for (name, count) in OUTCOMES.into_iter().zip(counts) {
        facts.insert(name, count.into());
        match name {
            "loopback" | "private" | "shared" | "public" => direct += u128::from(count),
            "relay" | "volunteer_relay" => relay += u128::from(count),
            _ => {}
        }
    }
    let percent = (100 * direct).checked_div(direct + relay).unwrap_or(0);
    facts.insert("direct_percent", (percent as u64).into());
    Ok(facts)
}

/// The words for what became of an item.
const ENDS: [&str; 9] = [
    "saved",
    "received",
    "skipped",
    "cancelled",
    "paused",
    "failed",
    "unconfirmed",
    "not_delivered",
    "unknown",
];

/// Numbers for names, in the order in which they come up.
#[derive(Debug, Default)]
pub struct Aliases(Vec<String>);

impl Aliases {
    pub fn of(&mut self, name: &str) -> u64 {
        let at = self.0.iter().position(|known| known == name);
        let at = at.unwrap_or_else(|| {
            self.0.push(name.to_owned());
            self.0.len() - 1
        });
        at as u64 + 1
    }
}

/// A file with one line for each thing that happens, or nothing.
#[derive(Debug, Clone, Default)]
pub struct Trace(Option<Arc<Mutex<Open>>>);

#[derive(Debug)]
struct Open {
    file: File,
    start: Instant,
    peers: Aliases,
    transfers: Aliases,
    progress: Option<Instant>,
}

#[derive(Serialize)]
struct Line {
    at_ms: u64,
    event: &'static str,
    #[serde(flatten)]
    facts: Facts,
}

impl Open {
    /// A full disk must not end a transfer.
    fn write(&mut self, event: &'static str, facts: Facts) {
        let at_ms = self.start.elapsed().as_millis() as u64;
        let line = Line {
            at_ms,
            event,
            facts,
        };
        let line = serde_json::to_string(&line).unwrap_or_default();
        let _ = writeln!(self.file, "{line}");
    }
}

impl Trace {
    /// Starts `file`, which must not be there yet.
    pub fn open(file: Option<&Path>, asked: &Network) -> Result<Self> {
        let Some(path) = file else {
            return Ok(Self::default());
        };
        let file = owner_only::create_file(path)
            .map_err(|e| Reply::fail(Exit::Usage, "io", format!("{}: {e}", path.display())))?;
        let mut open = Open {
            file,
            start: Instant::now(),
            peers: Aliases::default(),
            transfers: Aliases::default(),
            progress: None,
        };
        let mut facts = program();
        facts.extend(network(asked));
        open.write("start", facts);
        Ok(Self(Some(Arc::new(Mutex::new(open)))))
    }

    pub fn note(&self, event: &'static str, facts: impl Into<Facts>) {
        if let Some(open) = &self.0 {
            lock(open).write(event, facts.into());
        }
    }

    pub fn proxy(&self, node: &peerdrop::Node) {
        if let Some(word) = node.proxy_warning() {
            self.note("proxy", [("proxy", word.into())]);
        }
    }

    /// What the dialler was given, before any lookup or route filtering.
    pub fn hints(&self, link: &peerdrop::link::Link) {
        if self.0.is_none() {
            return;
        }
        let mut facts = Facts::from([
            ("ips", link.addrs.len().into()),
            ("hosts", link.hosts.len().into()),
            ("relays", link.relays.len().into()),
            ("lan_tcp", link.lan_tcp.len().into()),
        ]);
        for name in ["loopback", "private", "shared", "public"] {
            let count = link.addrs.iter().filter(|addr| kind(addr) == name).count();
            facts.insert(name, count.into());
        }
        self.note("dial_hints", facts);
    }

    /// What a transfer says while it runs.
    pub fn event(&self, event: &Event) {
        let (name, facts) = match event {
            Event::Offered => ("offered", Facts::new()),
            Event::Path(path) => ("path", Facts::from([("way", way(path).into())])),
            Event::Accepted => ("accepted", Facts::new()),
            Event::Planned {
                round_trip,
                streams,
                files,
                ranges,
                batches,
                compress,
                ..
            } => (
                "planned",
                Facts::from([
                    ("rtt_ms", (round_trip.as_millis() as u64).into()),
                    ("streams", (*streams).into()),
                    ("files", (*files).into()),
                    ("ranges", (*ranges).into()),
                    ("batches", (*batches).into()),
                    ("compress", (*compress).into()),
                ]),
            ),
            Event::Resumed(bytes) => ("resumed", Facts::from([("bytes", (*bytes).into())])),
            Event::AllSent => ("all_sent", Facts::new()),
            Event::Packets {
                sent,
                lost,
                round_trip,
                ..
            } => {
                let mut facts = Facts::from([("sent", (*sent).into()), ("lost", (*lost).into())]);
                facts.extend(round_trip.map(|rtt| ("rtt_ms", (rtt.as_millis() as u64).into())));
                ("packets", facts)
            }
            Event::Progress { done, total } => {
                let Some(open) = &self.0 else { return };
                let mut open = lock(open);
                if open.progress.is_some_and(|at| at.elapsed().as_secs() < 2) {
                    return;
                }
                open.progress = Some(Instant::now());
                drop(open);
                let mut facts = Facts::from([("done", (*done).into())]);
                facts.extend(total.map(|total| ("total", total.into())));
                ("progress", facts)
            }
            // A later event is not one of this program's facts.
            _ => return,
        };
        self.note(name, facts);
    }

    /// The allowed part of what was printed. Everything else in it stays out.
    pub fn reply(&self, event: &'static str, reply: &Reply) {
        let Some(open) = &self.0 else { return };
        let mut open = lock(open);
        let mut facts = Facts::from([("exit", (reply.exit as u64).into())]);
        let number = |key| reply.get(key).and_then(Value::as_u64);
        let text = |key| reply.get(key).and_then(Value::as_str);
        facts.extend(reply.reason().map(|r| ("reason", reason(r).into())));
        facts.extend(text("last_problem").map(|r| ("last_problem", reason(r).into())));
        if let Some(why) = text("not_covered") {
            let known = NOT_COVERED.into_iter().find(|word| *word == why);
            facts.insert("not_covered", known.unwrap_or("other").into());
        }
        if reply.get("by_grant").is_some() {
            facts.insert("by_grant", true.into());
        }
        for key in [
            "protocol",
            "bytes",
            "items",
            "resumed_bytes",
            "unconfirmed_items",
        ] {
            facts.extend(number(key).map(|n| (key, n.into())));
        }
        if let Some(items) = reply.get("items").filter(|i| i.is_object()) {
            facts.extend(items["total"].as_u64().map(|n| ("items", n.into())));
            for end in ENDS {
                facts.extend(items["counts"][end].as_u64().map(|n| (end, n.into())));
            }
        }
        if let Some(path) = reply.get("path") {
            let direct = path["direct"].as_str().and_then(|a| a.parse().ok());
            let volunteer = reply.get("volunteer_relay").is_some();
            let relayed = if volunteer {
                "volunteer_relay"
            } else {
                "relay"
            };
            let relayed = path["relay"].is_string().then_some(relayed);
            let way = direct.map(|addr| kind(&addr)).or(relayed);
            facts.extend(way.map(|way| ("way", way.into())));
        }
        facts.extend(text("peer").map(|peer| ("peer", open.peers.of(peer).into())));
        // The id of a question is not one of a transfer.
        let id = text("id").filter(|_| event != "asked");
        facts.extend(id.map(|id| ("transfer", open.transfers.of(id).into())));
        open.write(event, facts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply::wire_name;
    use serde_json::json;

    #[test]
    fn the_words_for_what_no_grant_covers_are_those_of_the_library() {
        use peerdrop::v2::grants::WhyAsked::*;
        let all = [
            Unreadable,
            Paused,
            Revoked,
            PairingEnded,
            Ended,
            Clock,
            AskedBefore,
            Content,
            Files,
            FileSize,
            DailyDeliveries,
            DailyBytes,
            AtOnce,
            Folder,
            FreeSpace,
            NotLocal,
        ];
        assert_eq!(all.map(wire_name), NOT_COVERED);
    }

    #[test]
    fn a_busy_counter_does_not_hold_up_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let busy = owner_only::create_file(&path).unwrap();
        busy.lock().unwrap();
        assert_eq!(
            connections(dir.path()).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(busy);
        assert!(connections(dir.path()).is_ok());
    }

    #[test]
    fn an_early_receipt_or_timeout_after_connecting_is_not_a_failed_dial() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        owner_only::create_file(&home.join("connections.json"))
            .unwrap()
            .write_all(b"[0,0,0,0,0,0,2,0,0]")
            .unwrap();
        let lost = Error::Connection("private detail".into());
        Attempt::default().record(home, Some(&lost)).unwrap();
        for error in [None, Some(&Error::Timeout), Some(&lost)] {
            let mut attempt = Attempt::default();
            attempt.connected(Some(ActivePath::Direct("127.0.0.1:1".parse().unwrap())));
            attempt.record(home, error).unwrap();
        }
        let mut unknown = Attempt::default();
        unknown.connected(None);
        unknown.record(home, Some(&Error::Timeout)).unwrap();
        let counts = serde_json::to_value(connections(home).unwrap()).unwrap();
        assert_eq!(counts["connection_lost"], 1);
        assert_eq!(counts["no_route"], 2);
        assert_eq!(counts["loopback"], 3);
        assert_eq!(counts["other"], 1);
        assert_eq!(counts["direct_percent"], 100);
        assert_eq!(counts["timeout"], 0);
    }

    #[test]
    fn concurrent_attempts_count_only_the_last_path_and_keep_moves_separate() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // A busy file may cost a command its count, and changes nothing. Here
        // every count has to arrive, so each one tries again.
        let record = |attempt: &dyn Fn() -> Attempt, error: &Error| {
            let start = Instant::now();
            while let Err(e) = attempt().record(home, Some(error)) {
                assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                assert!(start.elapsed().as_secs() < 10, "counter stayed busy: {e}");
            }
        };
        let moved = || {
            let mut attempt = Attempt::default();
            attempt.connected(Some(ActivePath::Relay("https://example.invalid".into())));
            attempt.path(&ActivePath::Direct("10.0.0.1:1".parse().unwrap()));
            attempt.path(&ActivePath::Direct("127.0.0.1:1".parse().unwrap()));
            attempt
        };
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    record(&moved, &Error::Timeout);
                    record(&Attempt::default, &Error::NoRoute("lost"));
                });
            }
        });
        let facts = serde_json::to_value(connections(home).unwrap()).unwrap();
        assert_eq!(
            facts,
            json!({
                "loopback": 12, "private": 0, "shared": 0, "public": 0, "relay": 0,
                "volunteer_relay": 0, "no_route": 12, "timeout": 0,
                "relay_to_direct": 12, "connection_lost": 0, "other": 0, "direct_percent": 100
            })
        );
    }

    /// Every field of a reply, filled with what a hostile peer or a careless
    /// error could bring.
    #[test]
    fn nothing_planted_gets_out_of_a_reply() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trace");
        let trace = Trace::open(Some(&file), &Network::default()).unwrap();
        let planted = [
            "pdt_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
            "peerdrop%3A%2F%2Fv2%2Fab%23pdt%5FAAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
            "6b1f4c7e9d2a5b8c0f3e6d9a2b5c8e1f4a7d0c3b6e9f2a5d8c1b4e7f0a3d6c9b",
            "417-abandon-zebra-useful",
            "203.0.113.77:4000",
            "C:\\Users\\alice\\tax return.pdf",
            "Alice's laptop\"},{\"x\":\"",
        ];
        for text in planted {
            let mut reply = Reply::fail(Exit::Failed, text, format!("lost: {text}"));
            for key in [
                "id",
                "peer",
                "claims",
                "state",
                "last_problem",
                "names",
                "path",
                "saved",
                "into",
                "unconfirmed",
                "protocol",
                "bytes",
                "link",
                "code",
                "number",
                "label",
            ] {
                reply = reply.with(key, text);
            }
            let item = json!({ "path": text, "status": text, "reason": text });
            let items =
                json!({ "total": 2, "counts": { "saved": 1, text: 1 }, "not_arrived": [item] });
            trace.reply("ended", &reply.with("items", items));
            for path in [
                json!({ "relay": text }),
                json!({ "direct": text }),
                json!(text),
            ] {
                let reply = Reply::ok(json!({ "path": path, "items": text }));
                trace.reply("ended", &reply);
            }
            let relay = ActivePath::Relay(format!("https://{text}/"));
            trace.event(&Event::Path(relay));
        }
        let direct = ActivePath::Direct("203.0.113.77:4000".parse().unwrap());
        trace.event(&Event::Path(direct));
        let written = std::fs::read_to_string(&file).unwrap();
        for text in planted {
            assert!(!written.contains(text), "{text}");
        }
        for part in [
            "pdt", "6b1f", "zebra", "203.0", "4000", "alice", "tax", "Alice", "%",
        ] {
            assert!(!written.contains(part), "{part}: {written}");
        }
        // What remains is of use.
        assert!(written.contains(r#""way":"public""#), "{written}");
        assert!(written.contains(r#""way":"relay""#));
        assert!(written.contains(r#""reason":"other""#));
        assert!(written.contains(r#""saved":1"#));
        assert!(written.contains(r#""peer":7,"#));
        assert!(owner_only::is_private(&file).unwrap());
        // A file of the user's is never written over.
        assert!(Trace::open(Some(&file), &Network::default()).is_err());
    }

    #[test]
    fn dial_hints_count_shared_addresses_without_recording_them() {
        use peerdrop::link::{Link, Mode};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trace");
        let trace = Trace::open(Some(&file), &Network::default()).unwrap();
        let mut link = Link::new("private-id".into(), Mode::Push);
        trace.hints(&link);
        link.addrs.push("100.80.1.2:9876".parse().unwrap());
        link.hosts.push("private.example:9876".into());
        link.relays.push("https://relay.example/".into());
        trace.hints(&link);
        let written = std::fs::read_to_string(&file).unwrap();
        for secret in ["private-id", "100.80", "9876", "example"] {
            assert!(!written.contains(secret));
        }
        let mut hints = written
            .lines()
            .skip(1)
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let empty = hints.next().unwrap();
        let supplied = hints.next().unwrap();
        for key in ["ips", "shared", "hosts", "relays"] {
            assert_eq!(empty[key], 0);
            assert_eq!(supplied[key], 1);
        }
    }

    #[test]
    fn every_reason_there_is_has_its_word() {
        for (known, _) in REASONS {
            assert_eq!(reason(known), known);
        }
        for (name, decline) in DECLINES {
            assert_eq!(wire_name(decline), name);
            assert_eq!(reason(name), name);
        }
        assert_eq!(reason("pdt_x"), "other");
    }

    #[test]
    fn an_address_is_told_by_its_kind_alone() {
        for (addr, wanted) in [
            ("127.0.0.1:1", "loopback"),
            ("[::ffff:10.0.0.1]:1", "private"),
            ("169.254.3.4:1", "private"),
            ("100.71.29.14:1", "shared"),
            ("8.8.8.8:1", "public"),
            ("[fd00::1]:1", "private"),
            ("[2001:db8::1]:1", "public"),
        ] {
            assert_eq!(kind(&addr.parse().unwrap()), wanted, "{addr}");
        }
    }
}
