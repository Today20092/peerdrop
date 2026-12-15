//! The folder that holds this program's identity, its tokens and what it
//! started. Processes talk to each other through files in it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::HEXLOWER;
use peerdrop::link::{BadLink, Link};
use peerdrop::state::{Files, State};
use peerdrop::v2::{self, Code, Outboards, PauseReason, RoutePolicy};
use peerdrop::{Canceller, Lookup, Node, NodeOptions, Private, check_id, owner_only};
use serde::de::value::Error as ValueError;
use serde::de::{DeserializeOwned, IntoDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::reply::{Exit, Reply, Result};
use crate::transfer::{Protocol, SAVED, lock};

/// How often a process looks for word from another one.
pub const POLL: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub struct Home(PathBuf);

/// What `send` and `fetch` keep, so that a later process can check, retry or
/// cancel it. It holds the link's secret and the transfer's own key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub kind: Kind,
    /// The link, with its secret.
    pub link: String,
    #[serde(flatten)]
    pub network: Network,
    /// The PeerDrop version it goes by.
    #[serde(default = "version_1")]
    pub protocol: Protocol,
    /// The identity it was sent with: the receiver ties the delivery to it.
    pub key: String,
    /// Whether it goes to a paired device, which knows this machine's own key.
    #[serde(default)]
    pub paired: bool,
    pub created_ms: u64,
    /// Whether it came from stdin, which cannot be read twice, or went by a
    /// code, which works once.
    #[serde(default)]
    pub once: bool,
    /// What to send, and how it looked at first.
    #[serde(default)]
    pub files: Vec<Stamp>,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub into: Option<PathBuf>,
    /// Whether a fetched file takes the place of one with its name.
    #[serde(default)]
    pub replace: bool,
    /// Where a fetch put files, in all its attempts. The first of very many.
    #[serde(default)]
    pub saved: Vec<String>,
    /// The delivery a fetch got. A send uses its own id.
    #[serde(default)]
    pub delivery: Option<String>,
    /// The last known result.
    #[serde(default)]
    pub outcome: Option<String>,
}

impl Record {
    pub fn add_saved(&mut self, paths: Vec<String>) {
        self.saved.extend(paths);
        self.saved.sort();
        self.saved.dedup();
        self.saved.truncate(SAVED);
    }
}

fn version_1() -> Protocol {
    Protocol::V1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Send,
    Fetch,
}

/// A file as it was when it was first sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub id: String,
    pub path: String,
    pub size: Option<u64>,
    pub modified_ms: Option<u64>,
}

/// Where the running `serve` can be reached.
#[derive(Debug, Serialize, Deserialize)]
pub struct Serving {
    pub peer: String,
    pub relays: Vec<String>,
    pub addrs: Vec<std::net::SocketAddr>,
}

/// An offer that waits for `approve` or `decline`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
    pub peer: String,
    /// What the sender calls itself. Not proven.
    pub claims: String,
    pub items: usize,
    pub bytes: Option<u64>,
    /// The first names, as the sender gave them.
    pub names: Vec<String>,
    pub into: String,
    pub token: Option<String>,
    /// Shown on both devices, if the sender knew the code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// What the user calls the sender, if the two are paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<String>,
    /// The paired device whose name the sender has, with another key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_changed: Option<String>,
}

/// A wish for the process that runs a transfer: to pause it, or to pause or
/// cancel `items` of it. All of it is cancelled with the word `cancel`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Stop {
    pub pause: bool,
    /// Their paths. Empty: the whole transfer.
    pub items: Vec<String>,
}

/// What that process says to it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Stopped {
    /// The transfer speaks v1, which has no way to do this.
    pub cannot: bool,
    /// Names that no item has. Nothing was stopped then.
    pub unknown: Vec<String>,
}

/// The ids of a transfer's items by path. `None`: they can't be stopped. One
/// that fetches hears of them only with the offer.
pub type Items = Mutex<Option<HashMap<String, String>>>;

impl Home {
    /// `$PEERDROP_HOME`, or `.peerdrop` in the user's folder.
    pub fn open(dir: Option<PathBuf>) -> Result<Self> {
        let default = || std::env::home_dir().map(|home| home.join(".peerdrop"));
        let dir = dir.or_else(default).ok_or_else(|| {
            let none = "this user has no home folder; set PEERDROP_HOME";
            Reply::fail(Exit::Failed, "io", none)
        })?;
        // A folder the user made may hold more than this; only what is ours in
        // it becomes private.
        if !dir.exists() {
            owner_only::create_dir(&dir)?;
        }
        for ours in ["transfers", "say"] {
            owner_only::create_dir(&dir.join(ours))?;
        }
        let key = dir.join("key");
        if key.exists() {
            owner_only::protect(&key)?;
        }
        Ok(Self(dir))
    }

    /// The files and folders that hold secrets.
    pub fn secrets(&self) -> Vec<PathBuf> {
        let all = [
            "key",
            "state",
            "transfers",
            "say",
            "serving.json",
            "outboards",
        ];
        let all = all.iter().map(|name| self.0.join(name));
        all.filter(|path| path.exists()).collect()
    }

    pub fn state(&self) -> Result<Arc<State>> {
        Ok(Arc::new(State::new(Files::open(self.0.join("state"))?)))
    }

    /// The digests of files that were sent, so that each is read once for them.
    pub fn outboards(&self) -> Result<Outboards> {
        // Those of 256 GB of files.
        Ok(Outboards::open(self.0.join("outboards"), 1 << 30)?)
    }

    /// This machine's lasting identity, made on first use.
    pub fn key(&self) -> Result<[u8; 32]> {
        let path = self.0.join("key");
        if !path.exists() {
            match write_new(&path, new_key().as_bytes()) {
                // Another process made it first.
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        parse_key(&std::fs::read_to_string(&path)?)
    }

    /// Starts the peer that others know this machine as, on its own port if that
    /// is free: links and pairings made before hold it. Only a `port` that was
    /// asked for has to be free.
    pub async fn start_as_me(&self, network: &Network, port: Option<u16>) -> Result<Node> {
        let key = self.key()?;
        let node = match port.or(self.last_port()) {
            Some(wanted) => match start(key, network, Some(wanted)).await {
                Err(error) if port.is_some() => return Err(error),
                Err(_) => start(key, network, None).await?,
                Ok(node) => node,
            },
            None => start(key, network, None).await?,
        };
        // Not an address from a link: a router may show another port there.
        let sockets = node.endpoint().bound_sockets();
        if let Some(port) = sockets.iter().find(|s| s.is_ipv4()).map(|s| s.port()) {
            self.keep_port(port)?;
        }
        Ok(node)
    }

    pub fn save(&self, record: &Record) -> Result<()> {
        replace(&self.record(&record.id), record)
    }

    pub fn load(&self, id: &str) -> Result<Option<Record>> {
        check_id(id)?;
        Ok(read(&self.record(id))?)
    }

    pub fn find(&self, id: &str) -> Result<Record> {
        self.load(id)?.ok_or_else(|| {
            let none = format!("no transfer has the id {id}");
            Reply::fail(Exit::Failed, "not_found", none).next("peerdrop list")
        })
    }

    /// Every transfer started here, newest first.
    pub fn records(&self) -> Result<Vec<Record>> {
        let mut all: Vec<Record> = Vec::new();
        for entry in std::fs::read_dir(self.0.join("transfers"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                all.extend(read(&path)?);
            }
        }
        all.sort_by_key(|record: &Record| std::cmp::Reverse(record.created_ms));
        Ok(all)
    }

    fn record(&self, id: &str) -> PathBuf {
        self.0.join("transfers").join(format!("t-{id}.json"))
    }

    /// Holds a transfer for this process; `busy` if another one runs it.
    pub fn claim(&self, id: &str) -> Result<File> {
        check_id(id)?;
        let path = self.0.join("transfers").join(format!("t-{id}.lock"));
        let file = File::create(path)?;
        file.try_lock().map_err(|_| {
            let busy = "another process runs this transfer now";
            Reply::fail(Exit::Failed, "busy", busy).next(format!("peerdrop check {id}"))
        })?;
        // Word left over from an earlier run is not for this one.
        self.forget_words(id)?;
        Ok(file)
    }

    /// Takes away what nobody heard.
    pub fn forget_words(&self, id: &str) -> Result<()> {
        for word in ["cancel", "stop", "stopped"] {
            self.take_word(word, id)?;
        }
        Ok(())
    }

    /// Holds the right to serve; `None` if another process has it.
    pub async fn claim_serving(&self) -> Result<Option<File>> {
        let file = File::create(self.0.join("serve.lock"))?;
        // Another command may be looking for a moment; see `serving`.
        for _ in 0..10 {
            if file.try_lock().is_ok() {
                return Ok(Some(file));
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(None)
    }

    pub fn set_serving(&self, serving: &Serving) -> Result<()> {
        replace(&self.0.join("serving.json"), serving)
    }

    /// Where the running `serve` is, if one runs.
    pub fn serving(&self) -> Result<Option<Serving>> {
        // Shared, so that two commands that look at once do not see each other.
        let lock = File::create(self.0.join("serve.lock"))?;
        if lock.try_lock_shared().is_ok() {
            return Ok(None);
        }
        Ok(read(&self.0.join("serving.json"))?)
    }

    /// The port of the last `serve`, so links made then still work.
    pub fn last_port(&self) -> Option<u16> {
        let last = std::fs::read_to_string(self.0.join("port")).ok()?;
        last.trim().parse().ok()
    }

    pub fn keep_port(&self, port: u16) -> Result<()> {
        Ok(std::fs::write(self.0.join("port"), port.to_string())?)
    }

    /// Leaves a word about `id` for the process that runs it.
    pub fn say(&self, word: &str, id: &str) -> Result<()> {
        check_id(id)?;
        Ok(std::fs::write(self.word(word, id), "")?)
    }

    /// Whether that word was there. It is gone then.
    pub fn take_word(&self, word: &str, id: &str) -> Result<bool> {
        match std::fs::remove_file(self.word(word, id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Leaves a word that holds something.
    pub fn say_this(&self, word: &str, id: &str, what: &impl Serialize) -> Result<()> {
        check_id(id)?;
        replace(&self.word(word, id), what)
    }

    /// What that word holds, if it is there. It is gone then.
    pub fn take_this<T: DeserializeOwned>(&self, word: &str, id: &str) -> Result<Option<T>> {
        let said = read(&self.word(word, id))?;
        self.take_word(word, id)?;
        Ok(said)
    }

    /// Whether nobody took that word yet.
    pub fn has_word(&self, word: &str, id: &str) -> bool {
        self.word(word, id).exists()
    }

    fn word(&self, word: &str, id: &str) -> PathBuf {
        self.0.join("say").join(format!("{word}-{id}"))
    }

    /// Stops what `peerdrop cancel` and `peerdrop pause` ask for, until all of
    /// it is cancelled, also by Ctrl-C.
    pub async fn watch_stops(&self, id: &str, items: &Items, canceller: &Canceller) {
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                () = tokio::time::sleep(POLL) => {}
            }
            if self.hear_stop(id, items, canceller) {
                return;
            }
        }
        canceller.cancel();
    }

    /// Does what another process asked of transfer `id`. Whether all of it is
    /// cancelled now.
    pub fn hear_stop(&self, id: &str, items: &Items, canceller: &Canceller) -> bool {
        if self.take_word("cancel", id).unwrap_or(false) {
            canceller.cancel();
            return true;
        }
        let Ok(Some(stop)) = self.take_this::<Stop>("stop", id) else {
            return false;
        };
        let items = lock(items);
        // A fetch learns its items from the offer: a wish about some of them
        // waits for it.
        if !stop.items.is_empty() && items.as_ref().is_some_and(HashMap::is_empty) {
            let _ = self.say_this("stop", id, &stop);
            return false;
        }
        let mut said = Stopped {
            cannot: items.is_none(),
            ..Stopped::default()
        };
        if let Some(items) = &*items {
            let (mut ids, mut unknown) = (Vec::new(), Vec::new());
            for item in stop.items {
                // By its path, or by its id.
                let id = items
                    .get(&item)
                    .or_else(|| items.values().find(|id| **id == item));
                match id {
                    Some(id) => ids.push(id.clone()),
                    None => unknown.push(item),
                }
            }
            match (stop.pause, ids.is_empty()) {
                _ if !unknown.is_empty() => said.unknown = unknown,
                (true, true) => canceller.pause(PauseReason::UserPaused),
                (true, false) => canceller.pause_items(ids, PauseReason::UserPaused),
                (false, _) => canceller.cancel_items(ids),
            }
        }
        let _ = self.say_this("stopped", id, &said);
        false
    }

    /// The text that goes with the share of a token, if it has one.
    pub fn shared_text(&self, token: &str) -> Result<Option<String>> {
        check_id(token)?;
        Ok(read(&self.word("text", token))?)
    }

    pub fn ask(&self, id: &str, question: &Value) -> Result<()> {
        replace(&self.pending_file(id), question)
    }

    pub fn asked(&self, id: &str) -> Result<bool> {
        check_id(id)?;
        Ok(self.pending_file(id).exists())
    }

    pub fn answered(&self, id: &str) {
        let _ = std::fs::remove_file(self.pending_file(id));
    }

    pub fn pending(&self) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir(self.0.join("say"))? {
            let path = entry?.path();
            let name = path.file_name().and_then(|name| name.to_str());
            // Not one that is being written.
            if name.is_some_and(|n| n.starts_with("pending-") && n.ends_with(".json")) {
                all.extend(read(&path)?);
            }
        }
        Ok(all)
    }

    /// Forgets offers a `serve` that died left waiting.
    pub fn forget_pending(&self) -> Result<()> {
        for pending in self.pending()? {
            self.answered(pending["id"].as_str().unwrap_or_default());
        }
        Ok(())
    }

    fn pending_file(&self, id: &str) -> PathBuf {
        self.0.join("say").join(format!("pending-{id}.json"))
    }
}

/// A key in the form the files hold it.
pub fn new_key() -> String {
    let mut key = [0; 32];
    getrandom::fill(&mut key).expect("the system has randomness");
    write_key(&key)
}

pub fn write_key(key: &[u8; 32]) -> String {
    HEXLOWER.encode(key)
}

pub fn parse_key(text: &str) -> Result<[u8; 32]> {
    let bytes = HEXLOWER.decode(text.trim().as_bytes()).ok();
    bytes.and_then(|b| b.try_into().ok()).ok_or_else(|| {
        let damaged = "a key file in the PeerDrop home is damaged";
        Reply::fail(Exit::Failed, "io", damaged)
    })
}

/// Reads a spoken code: from a file, or from stdin (`-`).
pub fn read_code(from: &str) -> Result<Code> {
    if Code::parse(from).is_ok() {
        let message = "others can read a command line; put the code in a file, or pass `-` and \
                       type it";
        return Err(Reply::fail(Exit::Usage, "secret_on_command_line", message));
    }
    let typed = match from {
        "-" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            line
        }
        file => std::fs::read_to_string(file)?,
    };
    Code::parse(&typed).map_err(|e| Reply::fail(Exit::Usage, "code_damaged", e.to_string()))
}

/// Where a transfer may go.
#[derive(Debug, Clone, Default, clap::Args, Serialize, Deserialize)]
pub struct Network {
    /// Use no relay and no lookup: only the addresses in the link
    #[arg(long)]
    pub local: bool,
    /// Which routes to allow. `direct_only`: never over a relay. `local_only`:
    /// only on this local network, not over a VPN. `private_only`: no public
    /// relay or lookup, but those given with --relay and --lookup
    #[arg(
        long = "route-policy",
        value_name = "POLICY",
        default_value = "auto",
        value_parser = route
    )]
    #[serde(default)]
    pub route: RoutePolicy,
    /// A relay for `--route-policy private_only`, such as https://relay.example. Can
    /// be given more than once
    #[arg(long = "relay", value_name = "URL")]
    #[serde(default)]
    pub relays: Vec<String>,
    /// A lookup service for `--route-policy private_only`: the address of a pkarr
    /// server, dns://IP:PORT/DOMAIN, dns://IP for names only, or dht, which is
    /// public. Can be given more than once
    #[arg(long, value_name = "SERVICE", value_parser = lookup)]
    #[serde(default)]
    pub lookup: Vec<String>,
    /// Certificates in PEM to trust for these servers, beside the well-known
    /// authorities
    #[arg(long, value_name = "FILE", value_parser = file)]
    #[serde(default)]
    pub ca: Option<PathBuf>,
}

impl Network {
    fn options(&self, key: [u8; 32], port: Option<u16>) -> Result<NodeOptions> {
        let invalid = |e: peerdrop::Error| Reply::fail(Exit::Usage, "usage", e.to_string());
        let lookup = self.lookup.iter().map(|text| text.parse());
        let authorities = match &self.ca {
            Some(path) => std::fs::read(path)
                .map_err(|e| Reply::fail(Exit::Usage, "io", format!("{}: {e}", path.display())))?,
            None => Vec::new(),
        };
        let options = NodeOptions {
            key: Some(key),
            internet: !self.local,
            port,
            route_policy: self.route,
            private: Private {
                relays: self.relays.clone(),
                lookup: lookup
                    .collect::<std::result::Result<_, _>>()
                    .map_err(invalid)?,
                authorities,
            },
            compress: false,
        };
        options.check().map_err(invalid)?;
        Ok(options)
    }

    /// Whether a peer can start with these and keep to them.
    pub fn check(&self) -> Result<()> {
        self.options([0; 32], None).map(drop)
    }
}

fn lookup(text: &str) -> std::result::Result<String, String> {
    let read = text.parse::<Lookup>().map_err(|e| e.to_string())?;
    Ok(read.to_string())
}

/// Whole, as a retry may run in another folder.
fn file(text: &str) -> io::Result<PathBuf> {
    std::path::absolute(text)
}

fn route(text: &str) -> std::result::Result<RoutePolicy, String> {
    RoutePolicy::deserialize(IntoDeserializer::<ValueError>::into_deserializer(text))
        .map_err(|_| "one of auto, direct_only, local_only, private_only".into())
}

/// Starts a peer.
pub async fn start(key: [u8; 32], network: &Network, port: Option<u16>) -> Result<Node> {
    Ok(Node::start(network.options(key, port)?).await?)
}

/// A link of v1, or also one of v2 where that is what the transfer speaks.
pub fn parse_link(text: &str, protocol: Protocol) -> std::result::Result<Link, BadLink> {
    match Link::parse(text) {
        Err(BadLink::Version) if protocol == Protocol::V2 => v2::link::parse(text),
        read => read,
    }
}

/// Reads a link: from a file, from stdin (`-`), or given as it is if it holds
/// no secret. Others can read a command line, so a secret there is refused.
/// Also says which version it is of; a peer's id alone is of none.
pub fn read_link(from: &str) -> Result<(Link, Option<Protocol>)> {
    let from = from.trim();
    let damaged = |e: BadLink| Reply::fail(Exit::Usage, "link_damaged", e.to_string());
    let parse = |text: &str| match Link::parse(text) {
        Err(BadLink::Version) => v2::link::parse(text).map(|link| (link, Some(Protocol::V2))),
        read => read.map(|link| (link, Some(Protocol::V1))),
    };
    if from.starts_with("peerdrop:") {
        let (link, version) = parse(from).map_err(damaged)?;
        if link.token.is_some() {
            let message = "a link with a token is a secret, and others can read a command line; \
                           put it in a file and pass the file, or pass - and write it to stdin";
            return Err(Reply::fail(Exit::Usage, "secret_on_command_line", message));
        }
        return Ok((link, version));
    }
    if from.len() == 64 && from.bytes().all(|b| b.is_ascii_hexdigit()) {
        let link = Link {
            peer: from.to_ascii_lowercase(),
            mode: peerdrop::link::Mode::Push,
            relays: Vec::new(),
            addrs: Vec::new(),
            hosts: Vec::new(),
            token: None,
        };
        return Ok((link, None));
    }
    let mut text = String::new();
    let source: Box<dyn Read> = if from == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(
            File::open(from).map_err(|e| Reply::fail(Exit::Usage, "io", format!("{from}: {e}")))?,
        )
    };
    // No link is longer; a wrong file may be.
    source.take(64 << 10).read_to_string(&mut text)?;
    parse(text.trim()).map_err(damaged)
}

/// A link's text as `protocol` writes it, secret included.
pub fn write_link(link: &Link, protocol: Protocol) -> String {
    match protocol {
        Protocol::V2 => v2::link::expose(link),
        Protocol::V1 => link.expose(),
    }
}

/// Writes a new file only this user can read. Never replaces one.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = owner_only::create_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replaces a file in one step, so a reader never sees half of it.
fn replace(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", peerdrop::token::new_id()));
    write_new(
        &temporary,
        &serde_json::to_vec(value).map_err(io::Error::from)?,
    )?;
    Ok(std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?)
}

pub fn now_ms() -> u64 {
    let now = std::time::SystemTime::now();
    let since = now.duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}
