//! Two kinds of peers for the tests: a receiver with a folder, and a raw one
//! that writes its own frames, so it can break the rules.
#![allow(dead_code, clippy::unwrap_used)]

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{self, Files, State, StateError, Storage};
use peerdrop::token::{Grant, Policy, Secret, Token};
use peerdrop::v2::{Chosen, Persistent, RoutePolicy};
use peerdrop::wire::{
    DeclineReason, Frames, Hello, Item, ItemKind, MAX_LIST_MESSAGE, Message, Offer, PROTOCOL,
    Profile,
};
use peerdrop::{
    Accepted, Budget, Canceller, Destination, Error, FetchOptions, Folder, FolderOptions, Host,
    Incoming, Node, NodeOptions, Outgoing, ReceiveReport, SendOptions, SendReport, Session, Source,
    SourceReader, from_paths, v2,
};
use tokio::sync::{mpsc, watch};

pub const SOON: Duration = Duration::from_secs(20);

/// A receiver whose state survives [`Receiver::restart`].
pub struct Receiver {
    pub node: Node,
    pub host: Arc<TestHost>,
    pub reports: mpsc::UnboundedReceiver<ReceiveReport>,
    home: tempfile::TempDir,
    peer: NodeOptions,
    task: tokio::task::JoinHandle<()>,
}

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
    /// Shares without a token too.
    pub shares_openly: AtomicBool,
    /// Shared as well, as they are.
    pub extra: Mutex<Vec<Outgoing>>,
    /// Answers requests for previews (v2 §11.5).
    pub previews: AtomicBool,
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
            Ok(items)
        })
    }

    fn shared(&self, _: String, report: SendReport) {
        self.shared.lock().unwrap().push(report);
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
    /// Set when the process is killed from outside.
    dead: Arc<AtomicBool>,
    pages_peak: Arc<AtomicUsize>,
}

impl Dying {
    fn write(&self, key: &str, write: impl FnOnce() -> state::Result<()>) -> state::Result<()> {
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
                panic!("the process dies here, as the test wants");
            }
            std::cmp::Ordering::Greater => Err(StateError::new("the process is dead")),
        }
    }
}

impl Storage for Dying {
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

    fn remove(&self, key: &str) -> state::Result<()> {
        self.write(key, || self.files.remove(key))
    }

    fn list(&self, prefix: &str) -> state::Result<Vec<String>> {
        self.files.list(prefix)
    }
}

/// What a process finds in `dir`, until it dies at `fault`.
pub fn state_in(dir: &Path, fault: Option<Fault>) -> State {
    mortal_state_in(dir, fault).0
}

/// [`state_in`], and the switch that kills it.
fn mortal_state_in(dir: &Path, fault: Option<Fault>) -> (State, Arc<AtomicBool>, Arc<AtomicUsize>) {
    let (dead, pages_peak) = (Arc::default(), Arc::default());
    let state = State::new(Dying {
        files: Files::open(dir).unwrap(),
        fault,
        seen: Mutex::default(),
        dead: Arc::clone(&dead),
        pages_peak: Arc::clone(&pages_peak),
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
        let home = tempfile::tempdir().unwrap();
        peer.key = Some(*blake3::hash(Secret::generate().expose().as_bytes()).as_bytes());
        Self::on(home, peer, open, options, Vec::new(), None).await
    }

    async fn on(
        home: tempfile::TempDir,
        peer: NodeOptions,
        open: bool,
        options: FolderOptions,
        share: Vec<PathBuf>,
        fault: Option<Fault>,
    ) -> Self {
        let (tx, reports) = mpsc::unbounded_channel();
        let (state, dead, pages_peak) = mortal_state_in(&home.path().join("state"), fault);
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
            shares_openly: AtomicBool::default(),
            extra: Mutex::default(),
            previews: AtomicBool::default(),
            shared: Mutex::default(),
            refused: Mutex::default(),
            sessions: Mutex::default(),
            metadata: Mutex::default(),
            experiments: Mutex::default(),
            extensions: Mutex::default(),
            keeps: AtomicBool::default(),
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
pub async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < SOON, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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
        let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for ip in &link.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        let conn = node.endpoint().connect(addr, peerdrop::ALPN).await.unwrap();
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
