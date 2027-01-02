//! Two kinds of peers for the tests: a receiver with a folder, and a raw one
//! that writes its own frames, so it can break the rules.
#![allow(dead_code, clippy::unwrap_used)]

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{ConnectOptions, Connection, RecvStream, SendStream};
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{self, Files, State, StateError, Storage};
use peerdrop::token::{Grant, Policy, Secret, Token};
use peerdrop::v2::{Chosen, Limits, Persistent, RoutePolicy};
use peerdrop::wire::{
    DeclineReason, FailReason, Frames, Hello, Item, ItemKind, ItemResult, MAX_LIST_MESSAGE,
    Message, Offer, PROTOCOL, Profile, Status,
};
use peerdrop::{
    Accepted, Budget, Canceller, Destination, Error, FetchOptions, Folder, FolderOptions, Host,
    Incoming, Intent, ItemWriter, Node, NodeOptions, Outgoing, ReceiveReport, SendOptions,
    SendReport, Session, Source, SourceReader, from_paths, v2,
};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

pub const SOON: Duration = Duration::from_secs(20);

/// The folder of a receiver. One without the second stays when it is over.
struct Home(PathBuf, Option<tempfile::TempDir>);

impl Home {
    fn new() -> Arc<Self> {
        let dir = tempfile::tempdir().unwrap();
        Arc::new(Self(dir.path().to_owned(), Some(dir)))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

/// A receiver whose state survives [`Receiver::restart`].
pub struct Receiver {
    pub node: Node,
    pub host: Arc<TestHost>,
    pub reports: mpsc::UnboundedReceiver<ReceiveReport>,
    home: Arc<Home>,
    peer: NodeOptions,
    task: tokio::task::JoinHandle<()>,
}

pub type Then = (&'static str, Box<dyn FnOnce(&Files) + Send>);

pub struct TestHost {
    pub state: Arc<State>,
    /// Its process was killed: the state takes no more writes.
    pub dead: Arc<AtomicBool>,
    /// The most bytes that kept pages of paged offers took at once.
    pub pages_peak: Arc<AtomicUsize>,
    pub inbox: PathBuf,
    pub options: FolderOptions,
    /// Takes offers that come without a token.
    pub open: bool,
    /// Whether it meets peers by spoken code.
    pub short_code: AtomicBool,
    /// Whether it hands its files on, like a page that fills a download.
    pub hands_on: AtomicBool,
    /// Offers wait here until it holds an answer.
    pub answer: watch::Sender<Option<Result<(), DeclineReason>>>,
    /// The paths it wants of an offer; `None` takes all of it.
    /// How long its person has to answer.
    pub answer_within: Mutex<Duration>,
    pub takes: Mutex<Option<Vec<String>>>,
    pub offers: Mutex<Vec<Incoming>>,
    pub canceller: Mutex<Canceller>,
    pub share: Mutex<Vec<PathBuf>>,
    pub text: Mutex<Option<String>>,
    /// Shared too, as a file whose length nobody knows.
    pub pipe: Mutex<Option<Vec<u8>>>,
    /// Gives what it shares a digest, if there is this much time to read it. A
    /// read of `Duration::MAX` never ends.
    pub reads: Mutex<Option<(v2::Outboards, Duration)>>,
    /// How long each retry may read, and which files.
    pub read_again: Mutex<Vec<(Vec<String>, Duration)>>,
    /// Whom it unpairs just before it says what it shares.
    pub unpairs: Mutex<Option<String>>,
    /// Shares without a token too.
    pub shares_openly: AtomicBool,
    /// Shared as well, as they are.
    pub extra: Mutex<Vec<Outgoing>>,
    /// Answers requests for previews (v2 §11.5).
    pub previews: AtomicBool,
    pub sharing: Mutex<Vec<Item>>,
    pub shared: Mutex<Vec<SendReport>>,
    pub refused: Mutex<Vec<DeclineReason>>,
    /// Those that can carry several transfers.
    pub sessions: Mutex<Vec<Persistent>>,
    /// The experiments of §11.4 that its person turned on.
    pub metadata: Mutex<Vec<&'static str>>,
    /// Its app's own experiments (§11.7). It answers their messages with
    /// their fields and `"answered": true`, and notes each `kind` here.
    pub experiments: Mutex<Vec<String>>,
    pub extensions: Mutex<Vec<String>>,
    /// Keeps every session open while nothing runs.
    pub keeps: AtomicBool,
    /// Its person turned on receive grants.
    pub grants: AtomicBool,
    /// The deliveries a grant accepted.
    pub granted: Mutex<Vec<String>>,
    /// What happens right after the next write to a key that starts so.
    pub then: Arc<Mutex<Option<Then>>>,
    /// Waits this long before each write to a key that starts so: another
    /// process may use the time between a look at the store and the write.
    pub slow: Arc<Mutex<Option<(&'static str, Duration)>>>,
    reports: mpsc::UnboundedSender<ReceiveReport>,
}

impl Host for TestHost {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        self.open.then(|| Profile {
            app: "test".into(),
            device_name: "receiver".into(),
            ..Profile::default()
        })
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        self.offers.lock().unwrap().push(offer.clone());
        if !self.open && offer.token.is_none() && offer.met_by_code.is_none() {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let root = match offer.token.as_ref().map(|t| &t.grant) {
            Some(Grant::Push(folder)) => self.inbox.join(folder),
            _ => self.inbox.clone(),
        };
        let folder = Folder::open(root, self.options.clone()).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        let cancel = self.canceller.lock().unwrap().token();
        let takes = self.takes.lock().unwrap().clone().map(|paths| {
            let wanted = |item: &Item| item.path.as_ref().is_some_and(|p| paths.contains(p));
            let items = offer.items.iter().filter(|i| wanted(i));
            items.map(|i| i.id.clone()).collect()
        });
        let mut answer = self.answer.subscribe();
        Box::pin(async move {
            let answer = *answer.wait_for(Option::is_some).await.unwrap();
            answer.unwrap()?;
            let mut accepted = Accepted::new(destination, cancel);
            accepted.items = takes;
            Ok(accepted)
        })
    }

    #[cfg(feature = "unstable-receive-grants")]
    fn receive_grants(&self) -> bool {
        self.grants.load(Ordering::Relaxed)
    }

    #[cfg(feature = "unstable-receive-grants")]
    fn granted(&self, offer: v2::grants::GrantedOffer) -> (peerdrop::Cancel, peerdrop::Events) {
        self.granted.lock().unwrap().push(offer.offer.delivery_id);
        let cancel = self.canceller.lock().unwrap().token();
        (cancel, peerdrop::Events::default())
    }

    fn answer_within(&self) -> Duration {
        *self.answer_within.lock().unwrap()
    }

    fn connected(&self, session: Persistent) {
        self.sessions.lock().unwrap().push(session);
    }

    fn short_code(&self) -> bool {
        self.short_code.load(Ordering::Relaxed)
    }

    fn metadata(&self) -> Vec<&'static str> {
        self.metadata.lock().unwrap().clone()
    }

    fn keeps(&self, _: &str) -> bool {
        self.keeps.load(Ordering::Relaxed)
    }

    fn experiments(&self) -> Vec<String> {
        self.experiments.lock().unwrap().clone()
    }

    fn extension(
        &self,
        _: &str,
        kind: &str,
        mut body: serde_json::Map<String, serde_json::Value>,
    ) -> BoxFuture<Option<serde_json::Map<String, serde_json::Value>>> {
        self.extensions.lock().unwrap().push(kind.to_owned());
        let answers = body.remove("silent").is_none();
        body.insert("answered".into(), true.into());
        Box::pin(async move { answers.then_some(body) })
    }

    fn keeps_parts(&self) -> bool {
        !self.hands_on.load(Ordering::Relaxed)
    }

    fn previews(&self) -> bool {
        self.previews.load(Ordering::Relaxed)
    }

    fn refused(&self, reason: DeclineReason) {
        self.refused.lock().unwrap().push(reason);
    }

    fn received(&self, report: ReceiveReport) {
        let _ = self.reports.send(report);
    }

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        let paths = self.share.lock().unwrap().clone();
        let text = self.text.lock().unwrap().clone();
        let pipe = self.pipe.lock().unwrap().clone();
        let extra = self.extra.lock().unwrap().clone();
        let (state, unpairs) = (self.state.clone(), self.unpairs.lock().unwrap().take());
        let allowed = token.is_some() || self.shares_openly.load(Ordering::Relaxed);
        Box::pin(async move {
            allowed.then_some(()).ok_or(DeclineReason::Unauthorized)?;
            let mut items = match paths.is_empty() {
                true => Vec::new(),
                false => from_paths(&paths).unwrap().items,
            };
            items.extend(text.map(|t| peerdrop::from_text(&t).unwrap()));
            let pipe = pipe.map(|bytes| Box::pin(std::io::Cursor::new(bytes)));
            items.extend(pipe.map(|reader| peerdrop::v2::from_reader("pipe", reader)));
            items.extend(extra);
            if let Some(peer) = unpairs {
                assert!(state.unpair(&peer).unwrap());
            }
            Ok(items)
        })
    }

    fn digest_first_offer(&self, items: Vec<Outgoing>) -> BoxFuture<Vec<Outgoing>> {
        self.digested(items, Duration::MAX)
    }

    fn digest_again(&self, items: Vec<Outgoing>, within: Duration) -> BoxFuture<Vec<Outgoing>> {
        let ids = items.iter().map(|o| o.item.id.clone()).collect();
        self.read_again.lock().unwrap().push((ids, within));
        self.digested(items, within)
    }

    fn sharing(&self, sharing: peerdrop::Sharing) {
        *self.sharing.lock().unwrap() = sharing.items;
    }

    fn shared(&self, _: String, report: SendReport) {
        self.shared.lock().unwrap().push(report);
    }
}

impl TestHost {
    fn digested(&self, mut items: Vec<Outgoing>, within: Duration) -> BoxFuture<Vec<Outgoing>> {
        let reads = self.reads.lock().unwrap().clone();
        Box::pin(async move {
            if reads
                .as_ref()
                .is_some_and(|(_, takes)| *takes == Duration::MAX)
            {
                std::future::pending::<()>().await;
            }
            if let Some((outboards, _)) = reads.filter(|(_, takes)| *takes <= within) {
                for item in &mut items {
                    outboards.digest(item).await.unwrap();
                }
            }
            items
        })
    }
}

/// Where a receiver can die around the final name of a file (§9.3).
pub const BEFORE_THE_NAME: Fault = Fault {
    key: "will-",
    nth: 1,
    after: true,
};
/// The first write makes the record, and the second has the results.
pub const BEFORE_THE_NOTE: Fault = Fault {
    key: "got-",
    nth: 2,
    after: false,
};
pub const AFTER_THE_NOTE: Fault = Fault {
    after: true,
    ..BEFORE_THE_NOTE
};

/// The state write at which a process dies: the `nth` one to a key that starts
/// with `key`, right before it or right after.
#[derive(Clone, Copy)]
pub struct Fault {
    pub key: &'static str,
    pub nth: usize,
    pub after: bool,
}

/// State of a process that dies: from then on it writes nothing.
struct Dying {
    files: Files,
    fault: Option<Fault>,
    seen: Mutex<usize>,
    /// Set when the process is killed from outside, or died at `fault`.
    dead: Arc<AtomicBool>,
    pages_peak: Arc<AtomicUsize>,
    then: Arc<Mutex<Option<Then>>>,
    slow: Arc<Mutex<Option<(&'static str, Duration)>>>,
}

impl Dying {
    fn write(&self, key: &str, write: impl FnOnce() -> state::Result<()>) -> state::Result<()> {
        let slow = *self.slow.lock().unwrap();
        if let Some((_, time)) = slow.filter(|(at, _)| key.starts_with(at)) {
            std::thread::sleep(time);
        }
        self.write_or_die(key, write)?;
        let then = self
            .then
            .lock()
            .unwrap()
            .take_if(|(at, _)| key.starts_with(*at));
        if let Some((_, then)) = then {
            then(&self.files);
        }
        Ok(())
    }

    fn write_or_die(
        &self,
        key: &str,
        write: impl FnOnce() -> state::Result<()>,
    ) -> state::Result<()> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(StateError::new("the process is dead"));
        }
        let Some(fault) = self.fault else {
            return write();
        };
        let seen = {
            let mut seen = self.seen.lock().unwrap();
            *seen += usize::from(key.starts_with(fault.key) || *seen >= fault.nth);
            *seen
        };
        match seen.cmp(&fault.nth) {
            std::cmp::Ordering::Less => write(),
            std::cmp::Ordering::Equal => {
                if fault.after {
                    write()?;
                }
                self.dead.store(true, Ordering::SeqCst);
                panic!("the process dies here, as the test wants");
            }
            std::cmp::Ordering::Greater => Err(StateError::new("the process is dead")),
        }
    }
}

impl Storage for Dying {
    #[cfg(feature = "unstable-receive-grants")]
    fn directory(&self) -> Option<std::path::PathBuf> {
        self.files.directory()
    }

    #[cfg(feature = "unstable-hold")]
    fn hold_directory(&self) -> Option<std::path::PathBuf> {
        self.files.hold_directory()
    }

    fn load(&self, key: &str) -> state::Result<Option<String>> {
        self.files.load(key)
    }

    fn save(&self, key: &str, value: &str) -> state::Result<()> {
        self.write(key, || self.files.save(key, value))
    }

    fn append(&self, key: &str, line: &str) -> state::Result<()> {
        if self.files.load(key)?.is_none() {
            return Err(StateError::new("nothing to append to"));
        }
        self.write(key, || self.files.append(key, line))?;
        if key.starts_with("page-") {
            let pages = self.files.list("page-")?.into_iter();
            let held = pages.flat_map(|key| self.files.load(&key)).flatten();
            let held = held.map(|text| text.len()).sum();
            self.pages_peak.fetch_max(held, Ordering::SeqCst);
        }
        Ok(())
    }

    fn run(&self, key: &str) -> state::Result<Option<state::Running>> {
        self.files.run(key)
    }

    fn is_running(&self, key: &str) -> state::Result<bool> {
        self.files.is_running(key)
    }

    fn exclusive(&self) -> state::Result<Box<dyn std::any::Any>> {
        self.files.exclusive()
    }

    fn remove(&self, key: &str) -> state::Result<()> {
        self.write(key, || self.files.remove(key))
    }

    fn list(&self, prefix: &str) -> state::Result<Vec<String>> {
        self.files.list(prefix)
    }
}

/// What a process finds in `dir`, until it dies at `fault`.
pub fn state_in(dir: &Path, fault: Option<Fault>) -> State {
    mortal_state_in(dir, fault, Arc::default(), Arc::default()).0
}

/// [`state_in`], and the switch that kills it.
pub fn mortal_state_in(
    dir: &Path,
    fault: Option<Fault>,
    then: Arc<Mutex<Option<Then>>>,
    slow: Arc<Mutex<Option<(&'static str, Duration)>>>,
) -> (State, Arc<AtomicBool>, Arc<AtomicUsize>) {
    let (dead, pages_peak) = (Arc::default(), Arc::default());
    let state = State::new(Dying {
        files: Files::open(dir).unwrap(),
        fault,
        seen: Mutex::default(),
        dead: Arc::clone(&dead),
        pages_peak: Arc::clone(&pages_peak),
        then,
        slow,
    });
    (state, dead, pages_peak)
}

impl Receiver {
    pub async fn start(open: bool) -> Self {
        Self::with(open, FolderOptions::default()).await
    }

    pub async fn with(open: bool, options: FolderOptions) -> Self {
        Self::routed(RoutePolicy::Auto, open, options).await
    }

    pub async fn routed(route_policy: RoutePolicy, open: bool, options: FolderOptions) -> Self {
        let peer = NodeOptions {
            route_policy,
            ..NodeOptions::default()
        };
        Self::as_peer(peer, open, options).await
    }

    pub async fn as_peer(mut peer: NodeOptions, open: bool, options: FolderOptions) -> Self {
        let home = Home::new();
        peer.key = Some(*blake3::hash(Secret::generate().expose().as_bytes()).as_bytes());
        Self::on(home, peer, open, options, Vec::new(), None).await
    }

    /// With a key that the node makes for itself, as a meeting needs (§11.12).
    pub async fn for_a_meeting(peer: NodeOptions) -> Self {
        let home = Home::new();
        Self::on(home, peer, true, FolderOptions::default(), Vec::new(), None).await
    }

    /// In the folder of another process, which serves the same store and inbox.
    pub async fn at(home: &Path) -> Self {
        let peer = NodeOptions {
            key: Some(*blake3::hash(Secret::generate().expose().as_bytes()).as_bytes()),
            ..NodeOptions::default()
        };
        let home = Arc::new(Home(home.to_owned(), None));
        Self::on(home, peer, true, FolderOptions::default(), Vec::new(), None).await
    }

    /// As if another process served the same store and inbox, with a key of its
    /// own, so that a link says which one it means.
    pub async fn beside(&self) -> Self {
        let mut peer = self.peer.clone();
        peer.key = Some(*blake3::hash(Secret::generate().expose().as_bytes()).as_bytes());
        let (home, options) = (Arc::clone(&self.home), self.host.options.clone());
        Self::on(home, peer, self.host.open, options, Vec::new(), None).await
    }

    async fn on(
        home: Arc<Home>,
        peer: NodeOptions,
        open: bool,
        options: FolderOptions,
        share: Vec<PathBuf>,
        fault: Option<Fault>,
    ) -> Self {
        let (tx, reports) = mpsc::unbounded_channel();
        let (then, slow) = (Arc::default(), Arc::default());
        let at = home.path().join("state");
        let (state, dead, pages_peak) =
            mortal_state_in(&at, fault, Arc::clone(&then), Arc::clone(&slow));
        let host = Arc::new(TestHost {
            state: Arc::new(state),
            dead,
            pages_peak,
            inbox: home.path().join("inbox"),
            options,
            open,
            short_code: AtomicBool::default(),
            hands_on: AtomicBool::default(),
            answer: watch::channel(Some(Ok(()))).0,
            answer_within: Mutex::new(Duration::from_secs(60)),
            takes: Mutex::default(),
            offers: Mutex::default(),
            canceller: Mutex::default(),
            share: Mutex::new(share),
            text: Mutex::default(),
            pipe: Mutex::default(),
            reads: Mutex::default(),
            read_again: Mutex::default(),
            unpairs: Mutex::default(),
            shares_openly: AtomicBool::default(),
            extra: Mutex::default(),
            previews: AtomicBool::default(),
            sharing: Mutex::default(),
            shared: Mutex::default(),
            refused: Mutex::default(),
            sessions: Mutex::default(),
            metadata: Mutex::default(),
            experiments: Mutex::default(),
            extensions: Mutex::default(),
            keeps: AtomicBool::default(),
            grants: AtomicBool::default(),
            granted: Mutex::default(),
            then,
            slow,
            reports: tx,
        });
        let node = Node::start(peer.clone()).await.unwrap();
        let task = tokio::spawn({
            let (node, host) = (node.clone(), host.clone());
            async move { node.serve(host).await }
        });
        Self {
            node,
            host,
            reports,
            home,
            peer,
            task,
        }
    }

    /// The same device after its process died.
    pub async fn restart(self) -> Self {
        self.restart_to_die(None).await
    }

    /// And that dies again at `fault`.
    pub async fn restart_to_die(self, fault: impl Into<Option<Fault>>) -> Self {
        // A process that is killed writes nothing as its connections end.
        self.host.dead.store(true, Ordering::SeqCst);
        self.task.abort();
        self.node.close().await;
        // The v2 sessions it was given keep the state too.
        self.host.sessions.lock().unwrap().clear();
        // Each connection runs in a task of its own, which that does not stop,
        // and a file may still be on its way to its name in a thread. A dead
        // process writes nothing more, so these have to end first.
        until("the old connections end", || {
            Arc::strong_count(&self.host) == 1 && Arc::strong_count(&self.host.state) == 1
        })
        .await;
        let (open, options) = (self.host.open, self.host.options.clone());
        let share = self.host.share.lock().unwrap().clone();
        Self::on(self.home, self.peer, open, options, share, fault.into()).await
    }

    pub async fn link(&self, mode: Mode, token: Option<&Token>) -> Link {
        self.node.link(mode, token.map(|t| t.secret.clone())).await
    }

    pub fn token(&self, grant: Grant, max_uses: Option<u32>) -> Token {
        let mut token = Token::new(grant, Policy::AutoAccept);
        token.max_uses = max_uses;
        self.host.state.issue(&token).unwrap();
        token
    }

    pub async fn report(&mut self) -> ReceiveReport {
        tokio::time::timeout(SOON, self.reports.recv())
            .await
            .expect("a report")
            .unwrap()
    }

    /// Every finished file in the inbox, by relative path.
    pub fn files(&self) -> Vec<(String, Vec<u8>)> {
        files_in(&self.host.inbox)
    }

    /// The folder everything of this device is in.
    pub fn home(&self) -> &Path {
        self.home.path()
    }

    /// How many items the records on disk call saved.
    pub fn remembered(&self) -> usize {
        let state = std::fs::read_dir(self.home.path().join("state")).unwrap();
        let records = state.flatten().filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("got-") && name.ends_with(".json")
        });
        let texts = records.flat_map(|entry| std::fs::read_to_string(entry.path()));
        texts.map(|text| text.matches(r#""saved""#).count()).sum()
    }

    /// How many keys of its state start with `prefix`.
    pub fn state_keys(&self, prefix: &str) -> usize {
        let files = Files::open(self.home.path().join("state")).unwrap();
        files.list(prefix).unwrap().len()
    }

    /// As if the deliveries were so old that they were dropped.
    pub fn forget_deliveries(&self) {
        let state = std::fs::read_dir(self.home.path().join("state")).unwrap();
        for entry in state.flatten() {
            if entry.file_name().to_string_lossy().starts_with("got-") {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.files().into_iter().map(|(name, _)| name).collect()
    }
}

/// Two whole chunks: the sender holds back a small one until more follows.
pub const PART: usize = 512 * 1024;

/// The first bytes of a file, and no more.
pub fn stuck(path: PathBuf) -> Source {
    Source::new(move || {
        let path = path.clone();
        Box::pin(async move {
            let part = tokio::fs::File::open(path).await?.take(PART as u64);
            let (more, never) = tokio::io::duplex(1);
            // Dropped, it would end the source.
            std::mem::forget(more);
            let reader: SourceReader = Box::pin(part.chain(never));
            Ok(reader)
        })
    })
}

/// Every finished file in a folder, by relative path.
pub fn files_in(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    collect(folder, folder, &mut files);
    files.sort();
    files
}

fn collect(root: &Path, at: &Path, files: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = [".peerdrop-partial", ".peerdrop-reuse"];
        if path.is_dir() && !ours.iter().any(|name| entry.file_name() == *name) {
            collect(root, &path, files);
        } else if path.is_file() {
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            files.push((name.replace('\\', "/"), std::fs::read(&path).unwrap()));
        }
    }
}

/// A folder that leads elsewhere. A junction needs no rights, unlike a symlink.
pub fn lead(at: &Path, to: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, at).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap()
            .status
            .success()
    );
}

/// The unfinished files that wait in a folder.
pub fn partials(folder: &Path) -> Vec<PathBuf> {
    let deliveries = std::fs::read_dir(folder.join(".peerdrop-partial"));
    let files = deliveries.into_iter().flatten().flatten();
    files
        .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
        .map(|f| f.path())
        .collect()
}

pub async fn node(key: Option<[u8; 32]>) -> Node {
    routed(key, RoutePolicy::Auto).await
}

pub async fn routed(key: Option<[u8; 32]>, route_policy: RoutePolicy) -> Node {
    let options = NodeOptions {
        key,
        route_policy,
        ..NodeOptions::default()
    };
    Node::start(options).await.unwrap()
}

pub fn profile() -> Profile {
    Profile {
        app: "test".into(),
        device_name: "sender".into(),
        ..Profile::default()
    }
}

/// A greeted session from `node` to the peer behind `link`.
pub async fn dial(node: &Node, link: &Link) -> Session {
    let mut session = node.connect(link, SOON).await.unwrap();
    session.greet(&profile()).await.unwrap();
    session
}

pub async fn send(node: &Node, link: &Link, paths: &[&Path], delivery: &str) -> SendReport {
    let paths: Vec<_> = paths.iter().map(|p| p.to_path_buf()).collect();
    let options = SendOptions {
        delivery_id: Some(delivery.to_owned()),
        ..SendOptions::default()
    };
    let items = from_paths(&paths).unwrap().items;
    let session = dial(node, link).await;
    session
        .send(items, link.token.as_ref(), options)
        .await
        .unwrap()
}

pub async fn fetch(
    node: &Node,
    link: &Link,
    state: &Arc<State>,
    to: &Path,
    options: FetchOptions,
) -> Result<ReceiveReport, Error> {
    let folder = Folder::open(to, FolderOptions::default()).unwrap();
    let peer = link.peer.clone();
    let session = dial(node, link).await;
    let choose = async move |offer: &Offer, items: Vec<Item>| {
        let to: Box<dyn Destination> = Box::new(folder.delivery(&peer, offer.delivery()));
        Ok((items, to))
    };
    session
        .fetch(state, link.token.as_ref(), options, choose)
        .await
}

/// [`fetch`] over v2, with this `token`.
pub async fn fetch_v2(
    node: &Node,
    link: &Link,
    token: Option<&Secret>,
    state: &Arc<State>,
    to: &Path,
    options: FetchOptions,
) -> Result<ReceiveReport, Error> {
    let folder = Folder::open(to, FolderOptions::default()).unwrap();
    let session = node.connect_v2(link, SOON, Some(&profile())).await?;
    let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
        let to: Box<dyn Destination> = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok((offer.items, to)) })
    };
    session.fetch(state, token, options, choose).await
}

/// Keeps the addresses where a `local_only` script can be: not those of a VPN.
pub fn on_the_lan(mut link: Link) -> Link {
    link.addrs.retain(|addr| match addr.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    });
    link
}

/// Bytes that differ everywhere, so a shifted part is noticed.
pub fn noise(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    bytes
}

/// Waits for what no message tells.
///
/// It waits longer than a dial may take, so a dial that fails says so first.
pub async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < 2 * SOON, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// An endpoint also dials the port that a peer had before it restarted. Another device of a test may
/// have it by now, and answers with its own key. A `Dialer` then tries each address alone (#609).
async fn dialled(node: &Node, link: &Link, alpn: &[u8]) -> Connection {
    let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let dialer = peerdrop::Dialer::new(node.endpoint().clone());
    dialer
        .connect(addr, alpn, ConnectOptions::new())
        .await
        .unwrap()
}

/// A peer that writes its own messages.
pub struct Raw {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    frames: Frames,
}

impl Raw {
    pub async fn dial(node: &Node, link: &Link) -> Self {
        let conn = dialled(node, link, peerdrop::ALPN).await;
        let (send, recv) = conn.open_bi().await.unwrap();
        Self {
            conn,
            send,
            recv,
            frames: Frames::default(),
        }
    }

    pub async fn say(&mut self, message: Message) {
        let frame = message.frame().unwrap();
        self.send.write_all(&frame).await.unwrap();
    }

    /// The next message; `None` once the peer hung up.
    pub async fn hear(&mut self) -> Option<Message> {
        tokio::time::timeout(SOON, async {
            loop {
                if let Some(message) = self.frames.next(MAX_LIST_MESSAGE).unwrap() {
                    return Some(message);
                }
                let chunk = self.recv.read_chunk(1 << 16).await.ok().flatten()?;
                self.frames.push(&chunk);
            }
        })
        .await
        .expect("the peer answers")
    }

    /// Greets with `capabilities`, and returns the peer's hello.
    pub async fn greet(&mut self, capabilities: &[&str]) -> Hello {
        let hello = Hello::new(Some(profile()), capabilities, None);
        self.say(Message::Hello(hello)).await;
        match self.hear().await {
            Some(Message::Hello(hello)) => hello,
            other => panic!("{other:?}"),
        }
    }
}

pub fn file(id: &str, path: &str, size: Option<u64>) -> Item {
    Item {
        id: id.into(),
        kind: ItemKind::File,
        path: Some(path.into()),
        size,
        ..Item::default()
    }
}

pub fn offer(transfer: &str, delivery: &str, items: Vec<Item>) -> Offer {
    Offer {
        protocol: PROTOCOL,
        transfer_id: transfer.into(),
        delivery_id: Some(delivery.into()),
        sender: None,
        auth: None,
        items,
    }
}

/// A receiver on a drive whose free space is made up, so no drive is filled.
pub struct Drive {
    pub receiver: Receiver,
    pub link: Link,
    pub sender: Node,
    pub free: Arc<AtomicU64>,
}

impl Drive {
    pub async fn with(free: u64, max_bytes: Option<u64>) -> Self {
        let free = Arc::new(AtomicU64::new(free));
        let left = free.clone();
        // Unfinished files take from it. Finished ones do not, so that each
        // case finds the same drive.
        let budget = Budget::with_free_space(move |inbox| {
            let parts = partials(inbox).into_iter().map(std::fs::metadata);
            let used: u64 = parts.flatten().map(|m| m.len()).sum();
            Some(left.load(Relaxed).saturating_sub(used))
        });
        let options = FolderOptions {
            max_bytes,
            budget: Some(Arc::new(budget)),
            ..FolderOptions::default()
        };
        let receiver = Receiver::with(true, options).await;
        // Over a VPN, the receiver would first look for a local path.
        let link = on_the_lan(receiver.link(Mode::Push, None).await);
        Self {
            receiver,
            link,
            sender: node(None).await,
            free,
        }
    }

    pub async fn offer(&self, items: Vec<Outgoing>, options: SendOptions) -> SendReport {
        let me = profile();
        let session = self.sender.connect_v2(&self.link, SOON, Some(&me));
        let session = session.await.unwrap();
        session.send(items, None, options).await.unwrap()
    }

    pub async fn send(&self, items: Vec<Outgoing>) -> SendReport {
        self.offer(items, SendOptions::default()).await
    }
}

pub fn known(name: &str, size: usize) -> Outgoing {
    let item = Item {
        id: name.into(),
        kind: ItemKind::File,
        path: Some(name.into()),
        size: Some(size as u64),
        ..Item::default()
    };
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(std::io::Cursor::new(noise(size)));
        Box::pin(async { Ok(reader) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

pub fn pipe(name: &str, size: usize) -> Outgoing {
    v2::from_reader(name, Box::pin(std::io::Cursor::new(noise(size))))
}

/// A raw v2 acceptor that advertises limits of the test's own.
pub struct RawAcceptor {
    pub node: Node,
}

pub struct RawPeer {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    frames: v2::Frames,
    pub limits: Limits,
}

impl RawAcceptor {
    pub async fn start() -> Self {
        Self {
            node: node(None).await,
        }
    }

    pub async fn link(&self) -> peerdrop::link::Link {
        self.node.link(Mode::Push, None).await
    }

    /// Accepts one v2 connection, replies with `Hello` advertising
    /// `limits` and `paged_manifest` (no `multi_transfer`).
    pub async fn accept(&self, limits: Limits) -> RawPeer {
        let conn = self.node.endpoint().accept().await.unwrap().await.unwrap();
        let (send, recv) = conn.accept_bi().await.unwrap();
        let mut peer = RawPeer {
            conn,
            send,
            recv,
            frames: v2::Frames::default(),
            limits,
        };
        let hello = peer.hear().await.unwrap();
        assert!(matches!(hello, v2::Message::Hello(_)));
        let mut ours = v2::Hello::ours(None);
        ours.capabilities = vec![v2::capability::PAGED_MANIFEST.into()];
        ours.limits = limits;
        peer.say(&v2::Message::Hello(ours)).await;
        peer
    }
}

impl RawPeer {
    /// Connects, and says that it takes `paged_manifest` (no `multi_transfer`).
    pub async fn dial(node: &Node, link: &peerdrop::link::Link) -> Self {
        let conn = dialled(node, link, v2::ALPN).await;
        let (send, recv) = conn.open_bi().await.unwrap();
        let mut raw = Self {
            conn,
            send,
            recv,
            frames: v2::Frames::default(),
            limits: Limits::OURS,
        };
        let mut ours = v2::Hello::ours(None);
        ours.capabilities = vec![v2::capability::PAGED_MANIFEST.into()];
        raw.say(&v2::Message::Hello(ours)).await;
        assert!(matches!(raw.hear().await, Some(v2::Message::Hello(_))));
        raw
    }

    pub async fn say(&mut self, message: &v2::Message) {
        let frame = message.frame(v2::FrameLimits::of(&self.limits)).unwrap();
        let _ = self.send.write_all(&frame).await;
    }

    pub async fn hear(&mut self) -> Option<v2::Message> {
        self.hear_within(SOON).await.expect("a message in time")
    }

    pub async fn hear_within(
        &mut self,
        wait: Duration,
    ) -> Result<Option<v2::Message>, tokio::time::error::Elapsed> {
        let limits = v2::FrameLimits::of(&self.limits);
        let next = async {
            loop {
                if let Some(message) = self.frames.next(limits).unwrap() {
                    return Some(message);
                }
                let chunk = self.recv.read_chunk(1 << 16).await.ok().flatten()?;
                self.frames.push(&chunk);
            }
        };
        tokio::time::timeout(wait, next).await
    }

    pub async fn closed(&self) -> u64 {
        let closed = tokio::time::timeout(SOON, self.conn.closed()).await;
        match closed.unwrap() {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => close.error_code.into(),
            other => panic!("expected ApplicationClosed, got {other:?}"),
        }
    }
}

/// What went into a transfer and what came out of it, in bytes.
#[derive(Default)]
pub struct Flow {
    pub made: AtomicU64,
    pub taken: AtomicU64,
    /// The most that was made and not taken yet.
    pub peak: AtomicU64,
    /// Readers that are open, and the most that ever were at once.
    pub open: AtomicUsize,
    pub most_open: AtomicUsize,
    pub opened: AtomicUsize,
    pub closed: AtomicUsize,
}

impl Flow {
    /// Waits until the source makes no more, and returns how much that was.
    pub async fn stands_still(&self) -> u64 {
        let (mut last, mut same) = (0, 0);
        while same < 20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let now = self.made.load(Relaxed);
            same = if now == last && now > 0 { same + 1 } else { 0 };
            last = now;
        }
        last
    }
}

/// Bytes that are made as they are read. It can't seek.
pub struct Generated {
    at: u64,
    len: u64,
    flow: Arc<Flow>,
}

impl Generated {
    pub fn new(len: u64, flow: &Arc<Flow>) -> Self {
        flow.opened.fetch_add(1, Relaxed);
        let open = flow.open.fetch_add(1, Relaxed) + 1;
        flow.most_open.fetch_max(open, Relaxed);
        let flow = flow.clone();
        Self { at: 0, len, flow }
    }

    pub fn byte(at: u64) -> u8 {
        (at % 251) as u8
    }

    /// As an item of known size that opens a new reader each time.
    pub fn file(name: &str, len: u64, flow: &Arc<Flow>) -> Outgoing {
        let mut outgoing = known(name, 0);
        outgoing.item.size = Some(len);
        let flow = flow.clone();
        outgoing.source = Some(Source::new(move || {
            let reader: SourceReader = Box::pin(Self::new(len, &flow));
            Box::pin(async { Ok(reader) })
        }));
        outgoing
    }
}

impl Drop for Generated {
    fn drop(&mut self) {
        self.flow.open.fetch_sub(1, Relaxed);
        self.flow.closed.fetch_add(1, Relaxed);
    }
}

impl tokio::io::AsyncRead for Generated {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let end = self.len.min(self.at + buf.remaining() as u64);
        let bytes: Vec<u8> = (self.at..end).map(Self::byte).collect();
        buf.put_slice(&bytes);
        self.at = end;
        let made = self.flow.made.fetch_add(bytes.len() as u64, Relaxed) + bytes.len() as u64;
        let taken = self.flow.taken.load(Relaxed);
        let ahead = made.saturating_sub(taken);
        self.flow.peak.fetch_max(ahead, Relaxed);
        std::task::Poll::Ready(Ok(()))
    }
}

/// Storage of an app that is no folder: it takes bytes while `gate` is open,
/// can't go on with an unfinished file, and answers a commit with `end`.
#[derive(Clone)]
pub struct Sink {
    pub flow: Arc<Flow>,
    pub gate: watch::Sender<bool>,
    pub end: Result<Status, FailReason>,
    /// The provider takes only this many bytes, then rejects the rest.
    pub write_limit: Option<(u64, FailReason)>,
    pub writing: Arc<AtomicBool>,
    /// A batch handoff may still fail after each individual commit.
    pub finish: Result<(), FailReason>,
    /// What was called on it, in order.
    pub calls: Arc<Mutex<Vec<&'static str>>>,
    /// The offsets at which files were opened.
    pub offsets: Arc<Mutex<Vec<u64>>>,
    /// Handles that were let go.
    pub released: Arc<AtomicUsize>,
    /// Whether every byte was the one that [`Generated`] makes there.
    pub exact: Arc<AtomicBool>,
}

impl Sink {
    pub fn new(flow: &Arc<Flow>, open: bool, end: Result<Status, FailReason>) -> Self {
        Self {
            flow: flow.clone(),
            gate: watch::channel(open).0,
            end,
            write_limit: None,
            writing: Arc::default(),
            finish: Ok(()),
            calls: Arc::default(),
            offsets: Arc::default(),
            released: Arc::default(),
            exact: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn called(&self, name: &'static str) {
        self.calls.lock().unwrap().push(name);
    }

    fn unused(item: &Item) -> BoxFuture<ItemResult> {
        let failed = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { failed })
    }
}

impl Destination for Sink {
    fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }

    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        self.offsets.lock().unwrap().push(offset);
        let handle = Handle {
            sink: self.clone(),
            id: item.id.clone(),
            at: offset,
        };
        Box::pin(async { Ok(Box::new(handle) as _) })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        Self::unused(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        Self::unused(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }

    fn finish(&self, _: bool) -> BoxFuture<Result<(), FailReason>> {
        Box::pin(std::future::ready(self.finish))
    }
}

struct Handle {
    sink: Sink,
    id: String,
    at: u64,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.sink.released.fetch_add(1, Relaxed);
    }
}

impl ItemWriter for Handle {
    fn write(&mut self, bytes: bytes::Bytes) -> BoxFuture<Result<(), FailReason>> {
        let right = (self.at..).zip(&bytes);
        if !right.into_iter().all(|(at, b)| *b == Generated::byte(at)) {
            self.sink.exact.store(false, Relaxed);
        }
        let start = self.at;
        self.at += bytes.len() as u64;
        let limit = self.sink.write_limit.filter(|(at, _)| self.at > *at);
        let writing = self.sink.writing.clone();
        let (mut gate, flow) = (self.sink.gate.subscribe(), self.sink.flow.clone());
        Box::pin(async move {
            writing.store(true, Relaxed);
            gate.wait_for(|open| *open).await.unwrap();
            writing.store(false, Relaxed);
            if let Some((at, reason)) = limit {
                flow.taken.fetch_add(at.saturating_sub(start), Relaxed);
                return Err(reason);
            }
            flow.taken.fetch_add(bytes.len() as u64, Relaxed);
            Ok(())
        })
    }

    fn commit(self: Box<Self>, _: Intent) -> BoxFuture<ItemResult> {
        self.sink.called("commit");
        let result = match self.sink.end {
            Ok(status) => ItemResult::new(&self.id, status),
            Err(reason) => ItemResult::failed(&self.id, reason),
        };
        Box::pin(async { result })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.sink.called("keep");
        Box::pin(async {})
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.sink.called("discard");
        Box::pin(async {})
    }
}

/// Fetches all that `there` shares openly into `sink`.
pub async fn fetch_into(
    node: &Node,
    there: &Receiver,
    state: &Arc<State>,
    sink: &Sink,
    options: FetchOptions,
) -> ReceiveReport {
    there.host.shares_openly.store(true, Relaxed);
    let link = there.link(Mode::Pull, None).await;
    let session = node.connect_v2(&link, SOON, Some(&profile())).await;
    let sink = sink.clone();
    let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
        Box::pin(async move { Ok((offer.items, Box::new(sink) as Box<dyn Destination>)) })
    };
    let fetching = session.unwrap().fetch(state, None, options, choose);
    fetching.await.unwrap()
}
