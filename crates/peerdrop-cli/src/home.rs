//! The folder that holds this program's identity, its tokens and what it
//! started. Processes talk to each other through files in it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::HEXLOWER;
use peerdrop::state::{Files, State};
use peerdrop::v2::{Outboards, PauseReason};
use peerdrop::{Canceller, Node, check_id, owner_only};
use peerdrop_localsend::Identity;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::keys::{Keys, SealedState, Store};
use crate::network::{Network, start};
use crate::reply::{Exit, Recovery, Reply, Result};
use crate::transfer::{Protocol, SAVED, lock};

/// How often a process looks for word from another one.
pub const POLL: Duration = Duration::from_millis(300);

/// How long a command waits for another program that changes the same home.
const LOCK: Duration = Duration::from_secs(10);

/// How large the log of `serve` gets, in bytes.
const MOST_SERVED: u64 = 1 << 20;

#[derive(Debug, Clone)]
pub struct Home(PathBuf, Arc<Keys>);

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
    /// Receiver consent to reuse a previous copy from this peer.
    #[serde(default)]
    pub reuse: bool,
    /// Keep execute bits, with a peer that does too.
    #[serde(default)]
    pub exec: bool,
    /// Prepare digests even before the first v2 send.
    #[serde(default)]
    pub ranges: bool,
    /// Where a fetch put files, in all its attempts. The first of very many.
    #[serde(default)]
    pub saved: Vec<String>,
    /// The delivery a fetch got. A send uses its own id.
    #[serde(default)]
    pub delivery: Option<String>,
    /// The last known result.
    #[serde(default)]
    pub outcome: Option<String>,
    /// A person can stop a send whose delivery is still unconfirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_problem: Option<String>,
    /// A receiver's selection is not a request to retry the rest.
    #[serde(default)]
    pub skipped: u64,
    /// The fields that a program has to know before it may act on this record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// What a newer version wrote here. It stays when this one saves.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Record {
    fn read(keys: &Keys, path: &Path) -> io::Result<Option<Self>> {
        let record = keys.read(path)?;
        let record = record.map(|bytes| serde_json::from_slice::<Self>(&bytes));
        let record = record.transpose()?;
        // Reject unknown requirements and a required proxy with no saved path.
        if let Some(r) = &record
            && r.needs != r.network.requirements()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(record)
    }

    pub fn add_saved(&mut self, paths: Vec<String>) {
        self.saved.extend(paths);
        self.saved.sort();
        self.saved.dedup();
        self.saved.truncate(SAVED);
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde asks for a reference
fn none(count: &usize) -> bool {
    *count == 0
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
    #[serde(default)]
    pub lan_tcp: Vec<std::net::SocketAddr>,
    /// Links lack a relay, as its address holds a secret.
    #[serde(default)]
    pub relay_left_out: bool,
    /// Whether it looks at receive grants.
    #[serde(default)]
    pub grants: bool,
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
    /// How many of the files will be able to run.
    #[serde(default, skip_serializing_if = "none")]
    pub executables: usize,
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
    /// Why the receive grant of the sender does not cover this offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_covered: Option<String>,
}

/// A wish for the process that runs a transfer: to pause it, or to pause or
/// cancel `items` of it. All of it is cancelled with the word `cancel`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Stop {
    pub pause: bool,
    #[serde(default)]
    pub backgrounded: bool,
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
    pub fn open(dir: Option<PathBuf>) -> Result<Self> {
        Self::with(Self::prepare(dir)?, &Store::System)
    }

    /// The home in `dir`, whose key is in `store` if it is in none of its files.
    pub fn with(dir: PathBuf, store: &Store) -> Result<Self> {
        let keys = Arc::new(Keys::open(&dir, store)?);
        Ok(Self(dir, keys))
    }

    /// `$PEERDROP_HOME`, or `.peerdrop` in the user's folder. Makes it, and
    /// makes it private, but reads no secret.
    pub fn prepare(dir: Option<PathBuf>) -> Result<PathBuf> {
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
        Ok(dir)
    }

    /// The files and folders that hold secrets.
    pub fn secrets(&self) -> Vec<PathBuf> {
        let all = [
            "key",
            "localsend.json",
            "state",
            "transfers",
            "say",
            "serving.json",
            "served.jsonl",
            "connections.json",
            "outboards",
            "relay",
            "wormhole",
        ];
        let all = all.iter().map(|name| self.0.join(name));
        all.filter(|path| path.exists()).collect()
    }

    /// Whether the identity key is in the system's store.
    pub fn key_in_store(&self) -> bool {
        self.1.in_store()
    }

    /// Where this home is.
    pub fn folder(&self) -> &Path {
        &self.0
    }

    /// The folder of the relay that runs from this home: its key, settings,
    /// count and list. Made on first use.
    pub fn relay(&self) -> Result<PathBuf> {
        let dir = self.0.join("relay");
        owner_only::create_dir(&dir)?;
        Ok(dir)
    }

    /// Where a folder from Magic Wormhole is unpacked before any of it is saved.
    ///
    /// shortcut: a receive that is killed leaves its files here; clear old ones
    /// at the start if that ever fills a disk.
    pub fn wormhole(&self) -> Result<PathBuf> {
        let dir = self.0.join("wormhole");
        owner_only::create_dir(&dir)?;
        Ok(dir)
    }

    pub fn state(&self) -> Result<Arc<State>> {
        let folder = self.0.join("state");
        let files = Files::open(&folder)?.wait_at_most(LOCK);
        Ok(Arc::new(match self.key_in_store() {
            false => State::new(files),
            true => State::new(SealedState {
                files,
                folder,
                keys: self.1.clone(),
            }),
        }))
    }

    /// Range indexes for sent files. Each new offer checks the file again.
    pub fn outboards(&self) -> Result<Outboards> {
        // Those of 256 GB of files.
        Ok(Outboards::open(self.0.join("outboards"), 1 << 30)?)
    }

    /// This machine's lasting identity, made on first use.
    pub fn key(&self) -> Result<[u8; 32]> {
        self.1.identity()
    }

    /// The certificate that LocalSend devices know this machine by, made on
    /// first use. It has nothing to do with [`key`](Self::key).
    pub fn localsend(&self) -> Result<Identity> {
        let path = self.0.join("localsend.json");
        if !path.exists() {
            let made = Identity::generate()?;
            let both = [made.certificate(), made.private_key()].map(|der| HEXLOWER.encode(der));
            let text = serde_json::to_vec(&both).map_err(io::Error::from)?;
            // Publish only a complete identity, without replacing another command's.
            let mut file = tempfile::Builder::new().make_in(&self.0, owner_only::create_file)?;
            file.write_all(&text)?;
            file.as_file().sync_all()?;
            if let Err(e) = file.persist_noclobber(&path)
                && e.error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e.error.into());
            }
        }
        // An older command may still be writing directly to the final path.
        let begun = std::time::Instant::now();
        loop {
            match read_localsend(&path) {
                Err(_) if begun.elapsed() < Duration::from_millis(500) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                done => return done,
            }
        }
    }

    /// Starts the peer that others know this machine as, on its own port if that
    /// is free: links and pairings made before hold it. Only a `port` that was
    /// asked for has to be free.
    pub async fn start_as_me(&self, network: &Network, port: Option<u16>) -> Result<Node> {
        let node = self.bind_as_me(network, port).await?;
        self.remember_port(&node)?;
        Ok(node)
    }

    async fn bind_as_me(&self, network: &Network, port: Option<u16>) -> Result<Node> {
        let key = self.key()?;
        match port.or_else(|| self.last_port()) {
            Some(wanted) => match start(key, network, Some(wanted)).await {
                Err(_) if port.is_none() => start(key, network, None).await,
                result => result,
            },
            None => start(key, network, None).await,
        }
    }

    /// A first pairing can choose a port. Never overwrite one saved by `serve`.
    pub async fn start_beside(&self, network: &Network) -> Result<Node> {
        let node = self.bind_as_me(network, None).await?;
        let lock = File::create(self.0.join("serve.lock"))?;
        // An exclusive lock would make status readers see a running receiver.
        if lock.try_lock_shared().is_ok()
            && let Some(port) = bound_port(&node)
            && let Err(error) = write_new(&self.0.join("port"), port.to_string().as_bytes())
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        Ok(node)
    }

    /// A network change can leave other addresses in earlier links reachable.
    /// Keep their TCP listeners while replacing the UDP endpoint.
    pub async fn reopen(&self, node: Node, network: &Network, port: Option<u16>) -> Result<Node> {
        let next = match node.rebind_local().await {
            Ok(next) => next,
            Err(_) if port.unwrap_or(0) == 0 => return self.start_as_me(network, None).await,
            Err(error) => return Err(error.into()),
        };
        self.remember_port(&next)?;
        Ok(next)
    }

    fn remember_port(&self, node: &Node) -> Result<()> {
        if let Some(port) = bound_port(node) {
            std::fs::write(self.0.join("port"), port.to_string())?;
        }
        Ok(())
    }

    pub fn save(&self, record: &Record) -> Result<()> {
        let path = self.record(&record.id);
        let bytes = serde_json::to_vec(record).map_err(io::Error::from)?;
        replace_with(&path, &self.1.sealed(&path, bytes))
    }

    pub fn load(&self, id: &str) -> Result<Option<Record>> {
        check_id(id)?;
        Record::read(&self.1, &self.record(id)).map_err(|error| unreadable(id, &error.kind()))
    }

    pub fn find(&self, id: &str) -> Result<Record> {
        self.load(id)?.ok_or_else(|| self.no_transfer(id))
    }

    /// Nothing here has the id of a transfer that was given.
    pub fn no_transfer(&self, id: &str) -> Reply {
        let (known, _) = self.records().unwrap_or_default();
        let known = known.into_iter().map(|r| r.id);
        Reply::not_found(format!("no transfer here has the id {id}"), id, known)
            .next("peerdrop list")
    }

    /// Every transfer started here, newest first, and the ids of those that
    /// this version cannot read.
    pub fn records(&self) -> Result<(Vec<Record>, Vec<String>)> {
        let (mut all, mut unreadable) = (Vec::<Record>::new(), Vec::new());
        for entry in std::fs::read_dir(self.0.join("transfers"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                match Record::read(&self.1, &path) {
                    Ok(record) => all.extend(record),
                    Err(_) => {
                        let name = path.file_stem().unwrap_or_default().to_string_lossy();
                        unreadable.push(name.trim_start_matches("t-").to_owned());
                    }
                }
            }
        }
        // A time still to come is from before the clock was set back: older than all others.
        let now = now_ms();
        let age = |record: &Record| (record.created_ms <= now, record.created_ms);
        all.sort_by_key(|record| std::cmp::Reverse(age(record)));
        unreadable.sort();
        Ok((all, unreadable))
    }

    fn record(&self, id: &str) -> PathBuf {
        self.0.join("transfers").join(format!("t-{id}.json"))
    }

    /// Holds a transfer for this process; `busy` if another one runs it.
    pub fn claim(&self, id: &str) -> Result<File> {
        let file = self.lock(id)?;
        // Word left over from an earlier run is not for this one.
        let _stopping = self.stopping(id)?;
        self.forget_words(id)?;
        Ok(file)
    }

    /// Only one command can use or clear the stop messages for a transfer.
    pub fn stopping(&self, id: &str) -> Result<File> {
        check_id(id)?;
        let file = File::create(self.0.join("transfers").join(format!("stop-{id}.lock")))?;
        file.try_lock().map_err(|_| {
            Reply::fail(
                Exit::Failed,
                "busy",
                "another command is stopping this transfer",
            )
            .recover(id, Recovery::Check)
        })?;
        Ok(file)
    }

    /// Like [`claim`](Self::claim), but leaves the words, to tell whether the
    /// process that ran it heard them.
    pub fn lock(&self, id: &str) -> Result<File> {
        check_id(id)?;
        let path = self.0.join("transfers").join(format!("t-{id}.lock"));
        let file = File::create(path)?;
        file.try_lock().map_err(|_| busy(id))?;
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
                // Pairing holds the same lock but publishes no receiver address.
                if let Err(error) = std::fs::remove_file(self.0.join("serving.json"))
                    && error.kind() != io::ErrorKind::NotFound
                {
                    return Err(error.into());
                }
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
        if !self.claimed()? {
            return Ok(None);
        }
        let mut serving = read::<Serving>(&self.0.join("serving.json"))?;
        // A receiver started before an upgrade may have saved the full address.
        if let Some(info) = &mut serving {
            let count = info.relays.len();
            info.relays.retain(|text| {
                text.parse()
                    .is_ok_and(|url| peerdrop::link::may_share(&url))
            });
            info.relay_left_out |= info.relays.len() != count;
        }
        Ok(serving)
    }

    /// Whether a command that asks about offers runs: `serve`, `pair open` or
    /// `localsend receive`.
    pub fn claimed(&self) -> Result<bool> {
        // Shared, so that two commands that look at once do not see each other.
        let lock = File::create(self.0.join("serve.lock"))?;
        Ok(lock.try_lock_shared().is_err())
    }

    /// Notes what `serve` did, for `list --served`. Only the `serve` that holds
    /// this home writes here.
    pub fn note_served(&self, line: &Value) -> Result<()> {
        let path = self.0.join("served.jsonl");
        if !path.exists() {
            write_new(&path, b"")?;
        }
        let mut file = File::options().read(true).append(true).open(&path)?;
        // A crash can cut a line short: the next one starts on its own.
        let mut last = *b"\n";
        if file.metadata()?.len() != 0 {
            file.seek(io::SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
        }
        let start = if last == *b"\n" { "" } else { "\n" };
        file.write_all(format!("{start}{line}\n").as_bytes())?;
        if file.metadata()?.len() > MOST_SERVED {
            // The older half goes.
            let all = std::fs::read(&path)?;
            let lines = all.split_inclusive(|&byte| byte == b'\n');
            let skip = lines.clone().count() / 2;
            let start: usize = lines.take(skip).map(<[u8]>::len).sum();
            let shorter = path.with_extension("tmp");
            let _ = std::fs::remove_file(&shorter);
            write_new(&shorter, &all[start..])?;
            drop(file);
            std::fs::rename(&shorter, &path)?;
        }
        Ok(())
    }

    /// What was noted, newest first.
    pub fn served(&self) -> Result<Vec<Value>> {
        let all = match std::fs::read(self.0.join("served.jsonl")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            all => all?,
        };
        // A line that a crash cut short, maybe inside a letter, is left out.
        Ok(all
            .split(|&byte| byte == b'\n')
            .rev()
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect())
    }

    /// The port of the last `serve`, so links made then still work.
    pub fn last_port(&self) -> Option<u16> {
        let last = std::fs::read_to_string(self.0.join("port")).ok()?;
        last.trim().parse().ok()
    }

    /// Leaves a word about `id` for the process that runs it.
    pub fn say(&self, word: &str, id: &str) -> Result<()> {
        check_id(id)?;
        Ok(std::fs::write(self.word(word, id), "")?)
    }

    /// The file's presence still means that bytes may have arrived, even if
    /// the optional port was never written or an older sender left it empty.
    pub fn mark_sent(&self, id: &str, port: Option<u16>) -> Result<()> {
        if let Some(port) = port
            && self.say_this("sent", id, &port).is_ok()
        {
            return Ok(());
        }
        self.say("sent", id)
    }

    pub fn sent_port(&self, id: &str) -> Option<u16> {
        self.said_this::<u16>("sent", id)
            .ok()
            .flatten()
            .filter(|p| *p >= 1024)
    }

    /// Whether that word was there. It is gone then.
    pub fn take_word(&self, word: &str, id: &str) -> Result<bool> {
        match std::fs::remove_file(self.word(word, id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Take a decline and leave the command waiting for the sender in one step.
    pub fn declining(&self, id: &str) -> Result<()> {
        check_id(id)?;
        Ok(std::fs::rename(
            self.word("decline", id),
            self.word("declining", id),
        )?)
    }

    /// Leaves a word that holds something.
    pub fn say_this(&self, word: &str, id: &str, what: &impl Serialize) -> Result<()> {
        check_id(id)?;
        replace(&self.word(word, id), what)
    }

    /// What that word holds, if it is there. It stays.
    pub fn said_this<T: DeserializeOwned>(&self, word: &str, id: &str) -> Result<Option<T>> {
        Ok(read(&self.word(word, id))?)
    }

    /// What that word holds, if it is there. It is gone then.
    pub fn take_this<T: DeserializeOwned>(&self, word: &str, id: &str) -> Result<Option<T>> {
        let said = self.said_this(word, id)?;
        // A message can arrive between a missing read and a removal.
        if said.is_some() {
            self.take_word(word, id)?;
        }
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
                (true, true) if stop.backgrounded => canceller.pause(PauseReason::Backgrounded),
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

    /// Keep two local commands from answering one question at the same time.
    pub fn answering(&self, id: &str) -> Result<Option<(File, Value)>> {
        check_id(id)?;
        let pending = self.pending_file(id);
        if !pending.exists() {
            return Ok(None);
        }
        let file = File::create(self.word("answering", id))?;
        file.try_lock().map_err(|_| {
            Reply::fail(
                Exit::Failed,
                "busy",
                "another command is answering this question",
            )
        })?;
        let Some(question) = read(&pending)? else {
            let _ = self.take_word("answering", id);
            return Ok(None);
        };
        Ok(Some((file, question)))
    }

    pub fn answered(&self, id: &str) {
        // After a crash the question ID can come from a damaged record.
        if check_id(id).is_err() {
            return;
        }
        let _ = std::fs::remove_file(self.pending_file(id));
        let _ = self.take_word("answering", id);
        let _ = self.take_word("request", id);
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

/// A router may show another port in a link.
pub fn bound_port(node: &Node) -> Option<u16> {
    let sockets = node.endpoint().bound_sockets();
    sockets.iter().find(|s| s.is_ipv4()).map(|s| s.port())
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

fn read_localsend(path: &Path) -> Result<Identity> {
    let damaged = || {
        Reply::fail(
            Exit::Failed,
            "io",
            "localsend.json in the PeerDrop home is damaged",
        )
    };
    let both: Option<[String; 2]> = read(path).map_err(|_| damaged())?;
    let der = |hex: &String| HEXLOWER.decode(hex.as_bytes()).map_err(|_| damaged());
    let [certificate, secret] = both.ok_or_else(damaged)?;
    Identity::from_der(der(&certificate)?, der(&secret)?).map_err(|_| damaged())
}

/// Another process holds transfer `id`.
pub fn busy(id: &str) -> Reply {
    let busy = "another process runs this transfer now";
    Reply::fail(Exit::Failed, "busy", busy).recover(id, Recovery::Check)
}

/// Writes a new file only this user can read. Never replaces one.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = owner_only::create_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The same for a link or a ticket, in the file that the user named.
pub fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    write_new(path, bytes).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => is_there(path),
        _ => error.into(),
    })
}

pub fn is_there(path: &Path) -> Reply {
    let message = format!("{} is there already", path.display());
    Reply::fail(Exit::Failed, "link_file_exists", message).with("file", path.display().to_string())
}

/// A record that stays as it is: what became of that transfer is not known.
/// Not the parser's own words, which can repeat a link's secret.
pub fn unreadable(id: &str, error: &dyn std::fmt::Display) -> Reply {
    let message = format!(
        "cannot read the record of transfer {id} ({error}). A newer peerdrop may have written it: \
         use that version, and do not send this again until you know what arrived"
    );
    Reply::fail(Exit::Failed, "io", message)
        .with("id", id)
        .next("peerdrop list")
}

fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replaces a file in one step, so a reader never sees half of it.
pub fn replace(path: &Path, value: &impl Serialize) -> Result<()> {
    replace_with(path, &serde_json::to_vec(value).map_err(io::Error::from)?)
}

fn replace_with(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", peerdrop::token::new_id()));
    let written = write_new(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, path));
    Ok(written.inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?)
}

pub fn now_ms() -> u64 {
    let now = std::time::SystemTime::now();
    let since = now.duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_replacement_leaves_only_the_previous_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("serving.json");
        replace(&path, &true).unwrap();
        // JSON cannot encode a pair as a map key.
        let invalid = HashMap::from([((1, 2), true)]);
        assert!(replace(&path, &invalid).is_err());
        assert_eq!(read::<bool>(&path).unwrap(), Some(true));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("serving.json");
        // A file cannot replace a directory, even after a successful write.
        std::fs::create_dir(&path).unwrap();
        assert!(replace(&path, &true).is_err());
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_private_relay_saved_by_an_older_receiver_stays_out_of_links() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let _running = home.claim_serving().await.unwrap().unwrap();
        let old = serde_json::json!({
            "peer": "previous", "addrs": [],
            "relays": ["https://relay.example/?made-up", "https://relay.example/"]
        });
        replace(&root.path().join("serving.json"), &old).unwrap();
        let serving = home.serving().unwrap().unwrap();
        assert!(serving.relay_left_out);
        assert_eq!(serving.relays, ["https://relay.example/"]);
    }

    #[tokio::test]
    async fn a_pairing_claim_does_not_advertise_a_previous_receiver() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let running = home.claim_serving().await.unwrap().unwrap();
        home.set_serving(&Serving {
            peer: "previous".into(),
            relays: vec![],
            addrs: vec![],
            lan_tcp: vec![],
            relay_left_out: false,
            grants: false,
        })
        .unwrap();
        assert!(home.serving().unwrap().is_some());
        drop(running);
        let _pairing = home.claim_serving().await.unwrap().unwrap();
        assert!(home.serving().unwrap().is_none());
    }

    #[test]
    fn the_log_of_serve_stays_small_and_keeps_the_newest() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        assert!(home.served().unwrap().is_empty());
        let long = "x".repeat(100_000);
        for n in 0..30 {
            let line = serde_json::json!({ "n": n, "long": long });
            home.note_served(&line).unwrap();
        }
        let size = root.path().join("served.jsonl").metadata().unwrap().len();
        assert!(size <= MOST_SERVED, "{size}");
        let all = home.served().unwrap();
        assert!(all.len() > 3);
        assert_eq!((&all[0]["n"], &all[1]["n"]), (&29.into(), &28.into()));
    }

    #[test]
    fn one_command_at_a_time_can_answer_a_pending_question() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        home.ask("job", &serde_json::json!({"id": "job"})).unwrap();
        let (guard, _) = home.answering("job").unwrap().unwrap();
        assert_eq!(home.answering("job").unwrap_err().reason(), Some("busy"));
        drop(guard);
        let (guard, _) = home.answering("job").unwrap().unwrap();
        home.say_this("request", "job", &true).unwrap();
        home.answered("job");
        drop(guard);
        assert!(home.answering("job").unwrap().is_none());
        assert!(!home.has_word("request", "job"));
        assert!(!home.has_word("answering", "job"));
    }

    #[test]
    fn a_line_cut_short_does_not_take_the_next_one_with_it() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        home.note_served(&serde_json::json!({ "n": 1 })).unwrap();
        let log = root.path().join("served.jsonl");
        let mut file = File::options().append(true).open(log).unwrap();
        file.write_all(b"{\"n\":2,\"\xc3").unwrap();
        home.note_served(&serde_json::json!({ "n": 3 })).unwrap();
        let all = home.served().unwrap();
        assert_eq!(
            all,
            [serde_json::json!({ "n": 3 }), serde_json::json!({ "n": 1 })]
        );
    }

    #[test]
    fn a_damaged_path_is_skipped_before_and_after_trimming() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let mut log = vec![b' '; MOST_SERVED as usize];
        log.extend_from_slice(b"{}\n{\"saved\":[\"bad\xff\"]}\n");
        std::fs::write(root.path().join("served.jsonl"), log).unwrap();
        assert_eq!(home.served().unwrap(), [serde_json::json!({})]);
        let newest = serde_json::json!({ "n": 3 });
        home.note_served(&newest).unwrap();
        assert_eq!(home.served().unwrap(), [newest]);
    }

    #[test]
    fn first_localsend_commands_share_one_private_certificate() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let together = std::sync::Barrier::new(2);
        let first = || {
            together.wait();
            home.localsend().unwrap()
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(first);
            assert_eq!(first().certificate(), other.join().unwrap().certificate());
        });
        assert!(owner_only::is_private(&root.path().join("localsend.json")).unwrap());
    }

    #[test]
    fn a_certificate_that_another_command_still_writes_is_waited_for() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let made = home.localsend().unwrap();
        let path = root.path().join("localsend.json");
        let all = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::write(&path, &all).unwrap();
            });
            let read = home.localsend().unwrap_or_else(|e| panic!("{}", e.line()));
            assert_eq!(read.certificate(), made.certificate());
        });
    }

    #[tokio::test]
    async fn a_first_pairing_saves_its_port_during_a_status_check() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let reader = File::create(root.path().join("serve.lock")).unwrap();
        reader.try_lock_shared().unwrap();
        let network = Network {
            local: true,
            ..Network::default()
        };
        let joining = home.start_beside(&network).await.unwrap();
        assert!(home.last_port().is_some());
        assert!(owner_only::is_private(&root.path().join("port")).unwrap());
        joining.close().await;
    }

    #[tokio::test]
    async fn a_second_node_leaves_the_port_of_the_first() {
        let root = tempfile::tempdir().unwrap();
        let home = Home::open(Some(root.path().to_owned())).unwrap();
        let network = Network {
            local: true,
            ..Network::default()
        };
        let serving = home.start_as_me(&network, None).await.unwrap();
        let file = root.path().join("port");
        // Even writing the same number back would leave a window for a restart.
        let saved = format!("{}\n", home.last_port().unwrap());
        std::fs::write(&file, &saved).unwrap();
        let joining = home.start_beside(&network).await.unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), saved);
        joining.close().await;
        serving.close().await;
    }
}
