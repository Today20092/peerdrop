//! Model tests for resuming a delivery (v2 §9.3-§9.5), driving the public
//! `peerdrop` command and the public receiver `Host`/`Folder` API.
//! The rules are in docs/agents/delivery-model-rules.md.
#![allow(clippy::unwrap_used)]

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State, StateError, Storage};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemResult, Profile};
use peerdrop::{
    Accepted, Canceller, Connection, Destination, Folder, FolderDelivery, FolderOptions, Host,
    Incoming, Intent, ItemWriter, Node, NodeOptions, ReceiveReport,
};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};

const DELIVERY: &str = "d";
const SIZE: usize = 4 * 1024 * 1024;
const CUT_LIMIT: usize = 512 * 1024;
const BASE_SECS: u64 = 1_800_000_000;
/// The other peer's bytes: `change_file` never gets this far, so no file of the
/// main sender passes for one of the other peer.
const STRANGER: u8 = 250;

/// Keeps the receiver here and the commands, which inherit it, on loopback.
fn runtime() -> tokio::runtime::Runtime {
    static LOOPBACK: Once = Once::new();
    // SAFETY: set once, before the first runtime of this process has threads.
    LOOPBACK.call_once(|| unsafe { std::env::set_var("PEERDROP_TEST_LOOPBACK", "1") });
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn pattern(tag: u8) -> Vec<u8> {
    let head: Vec<u8> = (0..256)
        .map(|n: u16| ((u16::from(tag) * 53 + n * 17) % 251) as u8)
        .collect();
    head.iter().copied().cycle().take(SIZE).collect()
}

fn write_source(path: &Path, data: &[u8], mtime_secs: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
    let time = UNIX_EPOCH + Duration::from_secs(mtime_secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GateMode {
    Cut,
    StopReceiver,
    StopSender,
    Watch,
    /// The file waits there until the gate is disarmed.
    Wait,
}

struct Gate {
    threshold: AtomicU64,
    total: AtomicU64,
    tripped: AtomicBool,
    mode: Mutex<GateMode>,
    dead: Arc<AtomicBool>,
    /// How often it was armed.
    round: AtomicU64,
    /// A stopped sender's bytes come only after the gate is armed again.
    late: AtomicBool,
}

impl Gate {
    fn new(dead: Arc<AtomicBool>) -> Self {
        Self {
            threshold: AtomicU64::new(0),
            total: AtomicU64::new(0),
            tripped: AtomicBool::new(false),
            mode: Mutex::new(GateMode::Cut),
            dead,
            round: AtomicU64::new(0),
            late: AtomicBool::new(false),
        }
    }

    fn arm(&self, mode: GateMode, threshold: u64) {
        self.round.fetch_add(1, SeqCst);
        *self.mode.lock().unwrap() = mode;
        self.threshold.store(threshold, SeqCst);
        self.total.store(0, SeqCst);
        self.tripped.store(false, SeqCst);
    }

    fn disarm(&self) {
        self.threshold.store(0, SeqCst);
        self.total.store(0, SeqCst);
        self.tripped.store(false, SeqCst);
    }

    /// Counts `len` bytes of an offer that came in `round`. What a killed sender
    /// left behind says nothing about the one that runs now.
    async fn pass(&self, round: u64, len: u64, conn: &Connection) {
        if round != self.round.load(SeqCst) {
            return;
        }
        let total = self.total.fetch_add(len, SeqCst) + len;
        let threshold = self.threshold.load(SeqCst);
        if threshold == 0 || total < threshold || self.tripped.swap(true, SeqCst) {
            return;
        }
        let mode = *self.mode.lock().unwrap();
        match mode {
            GateMode::Cut => conn.close(0u32.into(), b""),
            GateMode::StopReceiver => {
                self.dead.store(true, SeqCst);
                conn.close(0u32.into(), b"");
            }
            GateMode::StopSender if self.late.load(SeqCst) => {
                while round == self.round.load(SeqCst) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Box::pin(self.pass(round, len, conn)).await;
            }
            GateMode::StopSender | GateMode::Watch => {}
            GateMode::Wait => {
                while self.threshold.load(SeqCst) > 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }
}

struct GateDestination {
    inner: FolderDelivery,
    gate: Arc<Gate>,
    round: u64,
    conn: Connection,
}

impl Destination for GateDestination {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, peerdrop::SourceReader)>> {
        self.inner.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let gate = self.gate.clone();
        let round = self.round;
        let conn = self.conn.clone();
        let inner = self.inner.open(item, offset);
        Box::pin(async move {
            let writer = inner.await?;
            Ok(Box::new(GateWriter {
                inner: writer,
                gate,
                round,
                conn,
            }) as Box<dyn ItemWriter>)
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.dir(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.text(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        self.inner.discard_partials()
    }

    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        self.inner.finish(whole)
    }
}

struct GateWriter {
    inner: Box<dyn ItemWriter>,
    gate: Arc<Gate>,
    round: u64,
    conn: Connection,
}

impl ItemWriter for GateWriter {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let len = bytes.len() as u64;
        let gate = self.gate.clone();
        let round = self.round;
        let conn = self.conn.clone();
        let write = self.inner.write(bytes);
        Box::pin(async move {
            let result = write.await;
            if result.is_ok() {
                gate.pass(round, len, &conn).await;
            }
            result
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let GateWriter { inner, .. } = *self;
        inner.commit(intent)
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        let GateWriter { inner, .. } = *self;
        inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        let GateWriter { inner, .. } = *self;
        inner.discard()
    }
}

struct Killable {
    files: Files,
    dead: Arc<AtomicBool>,
}

impl Storage for Killable {
    fn load(&self, key: &str) -> peerdrop::state::Result<Option<String>> {
        self.files.load(key)
    }

    fn save(&self, key: &str, value: &str) -> peerdrop::state::Result<()> {
        if self.dead.load(SeqCst) {
            return Err(StateError::new("killed"));
        }
        self.files.save(key, value)
    }

    fn append(&self, key: &str, line: &str) -> peerdrop::state::Result<()> {
        if self.dead.load(SeqCst) {
            return Err(StateError::new("killed"));
        }
        self.files.append(key, line)
    }

    fn remove(&self, key: &str) -> peerdrop::state::Result<()> {
        if self.dead.load(SeqCst) {
            return Err(StateError::new("killed"));
        }
        self.files.remove(key)
    }

    fn list(&self, prefix: &str) -> peerdrop::state::Result<Vec<String>> {
        self.files.list(prefix)
    }
}

struct ModelHost {
    state: Arc<State>,
    inbox: PathBuf,
    gate: Arc<Gate>,
    decline: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    canceller: Canceller,
}

impl Host for ModelHost {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(Profile {
            app: "delivery-model".into(),
            device_name: "receiver".into(),
            ..Profile::default()
        })
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let decline = self.decline.load(SeqCst);
        let hold = self.hold.load(SeqCst);
        let gate = self.gate.clone();
        let round = gate.round.load(SeqCst);
        let inbox = self.inbox.clone();
        let conn = offer.conn.clone();
        let cancel = self.canceller.token();
        Box::pin(async move {
            if decline {
                return Err(DeclineReason::UserDeclined);
            }
            if hold {
                let _ = tokio::time::timeout(Duration::from_secs(5), offer.conn.closed()).await;
                return Err(DeclineReason::UserDeclined);
            }
            let folder = Folder::open(&inbox, FolderOptions::default())
                .map_err(|_| DeclineReason::Internal)?;
            let delivery = folder.delivery(&offer.peer, &offer.delivery_id);
            let destination = GateDestination {
                inner: delivery,
                gate,
                round,
                conn,
            };
            Ok(Accepted::new(Box::new(destination), cancel))
        })
    }

    fn received(&self, _: ReceiveReport) {}
}

struct Receiver {
    node: Node,
    host: Arc<ModelHost>,
    task: tokio::task::JoinHandle<()>,
}

/// The receiver needs its port again after each restart. Systems give out ports from
/// 32768 up by themselves, so below that no other test gets it meanwhile.
fn free_port() -> u16 {
    let start = 20_000 + (std::process::id() % 10_000) as u16;
    (start..32_768)
        .find(|port| UdpSocket::bind(("127.0.0.1", *port)).is_ok())
        .unwrap()
}

impl Receiver {
    async fn start(
        home: PathBuf,
        key: [u8; 32],
        port: u16,
        gate: Arc<Gate>,
        decline: Arc<AtomicBool>,
        hold: Arc<AtomicBool>,
    ) -> Self {
        let files = Files::open(home.join("state")).unwrap();
        let dead = gate.dead.clone();
        let state = Arc::new(State::new(Killable { files, dead }));
        let host = Arc::new(ModelHost {
            state,
            inbox: home.join("inbox"),
            gate,
            decline,
            hold,
            canceller: Canceller::default(),
        });
        let node = Node::start(NodeOptions {
            key: Some(key),
            port: Some(port),
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let task = tokio::spawn({
            let (node, host) = (node.clone(), host.clone());
            async move { node.serve(host).await }
        });
        Self { node, host, task }
    }

    async fn link(&self) -> peerdrop::link::Link {
        self.node.link(Mode::Push, None).await
    }

    async fn close(self) {
        self.host.gate.dead.store(true, SeqCst);
        self.node.close().await;
        let task = self.task;
        task.abort();
        let _ = task.await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Send,
    Retry,
    RetryApproved,
    Check,
    CutAt,
    StopSenderAt,
    StopReceiverAt,
    StopReceiver,
    RestartReceiver,
    LoseReceipt,
    TimeoutApproved,
    ChangeFile,
    StrangerSend,
    StrangerCheck,
    Refuse,
    CancelItem,
    /// Two more commands try the same delivery while one runs it.
    SendBeside,
}

struct Model {
    root: tempfile::TempDir,
    src: PathBuf,
    stranger_src: PathBuf,
    recv_home: PathBuf,
    inbox: PathBuf,
    sender_home: PathBuf,
    stranger_home: PathBuf,
    link_file: PathBuf,
    key: [u8; 32],
    port: u16,
    recv: Option<Receiver>,
    gate: Arc<Gate>,
    decline: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    content: Vec<u8>,
    version: u8,
    saved_snapshot: Option<Vec<u8>>,
    sent_snapshots: Vec<Vec<u8>>,
    started: bool,
    stranger_started: bool,
    stranger_saved: bool,
    cancelled_item: bool,
    uncertain_receiver: bool,
    pending_doubt: bool,
    timeout_while_doubt: bool,
    expect_approval: bool,
    trace: Vec<String>,
}

type R = Result<(), String>;

impl Model {
    async fn new(root: tempfile::TempDir) -> Result<Self, String> {
        let base = root.path().to_path_buf();
        let src = base.join("src").join("big");
        let stranger_src = base.join("other").join("big");
        let content = pattern(0);
        write_source(&src, &content, BASE_SECS);
        write_source(&stranger_src, &pattern(STRANGER), BASE_SECS);
        let dead = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Gate::new(dead));
        let decline = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(AtomicBool::new(false));
        let key = [0x42; 32];
        let port = free_port();
        let recv_home = base.join("receiver");
        let inbox = recv_home.join("inbox");
        let recv = Receiver::start(
            recv_home.clone(),
            key,
            port,
            gate.clone(),
            decline.clone(),
            hold.clone(),
        )
        .await;
        let link_file = base.join("peer.link");
        std::fs::write(&link_file, recv.link().await.expose()).unwrap();
        Ok(Self {
            root,
            src,
            stranger_src,
            recv_home,
            inbox,
            sender_home: base.join("sender"),
            stranger_home: base.join("stranger"),
            link_file,
            key,
            port,
            recv: Some(recv),
            gate,
            decline,
            hold,
            content,
            version: 0,
            saved_snapshot: None,
            sent_snapshots: Vec::new(),
            started: false,
            stranger_started: false,
            stranger_saved: false,
            cancelled_item: false,
            uncertain_receiver: false,
            pending_doubt: false,
            timeout_while_doubt: false,
            expect_approval: false,
            trace: Vec::new(),
        })
    }

    fn fail(&self, rule: &str, message: &str) -> String {
        format!("{rule}: {message}; trace={:?}", self.trace)
    }

    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        collect_files(&self.inbox, &self.inbox, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn contents(&self) -> Vec<Vec<u8>> {
        self.files().into_iter().map(|(_, bytes)| bytes).collect()
    }

    fn partial_bytes(&self) -> u64 {
        let folder = self.inbox.join(".peerdrop-partial");
        let mut total = 0;
        let mut stack = vec![folder];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_none_or(|e| e != "tree") {
                    total += std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                }
            }
        }
        total
    }

    async fn spawn_receiver(&mut self) -> R {
        // iroh gives the port back a moment after the last clone of the old node is gone.
        let free = async {
            while UdpSocket::bind(("127.0.0.1", self.port)).is_err() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let free = tokio::time::timeout(Duration::from_secs(10), free).await;
        free.expect("the stopped receiver gives its port back");
        let dead = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Gate::new(dead));
        let recv = Receiver::start(
            self.recv_home.clone(),
            self.key,
            self.port,
            gate.clone(),
            self.decline.clone(),
            self.hold.clone(),
        )
        .await;
        let link = recv.link().await;
        std::fs::write(&self.link_file, link.expose()).unwrap();
        self.gate = gate;
        self.recv = Some(recv);
        Ok(())
    }

    async fn restart_receiver(&mut self) -> R {
        if let Some(recv) = self.recv.take() {
            recv.close().await;
        }
        self.spawn_receiver().await
    }

    async fn kill_receiver(&mut self) -> R {
        if let Some(recv) = self.recv.take() {
            recv.close().await;
        }
        Ok(())
    }

    fn command(&self, home: &Path, args: &[String]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_peerdrop"));
        command
            .args(args)
            .env("PEERDROP_HOME", home)
            .current_dir(self.root.path())
            .stdin(Stdio::null());
        command
    }

    fn parse(output: &Output) -> (i32, serde_json::Value) {
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text
            .lines()
            .rev()
            .find(|line| line.trim_start().starts_with('{'));
        let value = line
            .and_then(|line| serde_json::from_str(line).ok())
            .unwrap_or(serde_json::Value::Null);
        (output.status.code().unwrap_or(-1), value)
    }

    async fn run_cli(&self, home: PathBuf, args: Vec<String>) -> (i32, serde_json::Value) {
        let mut command = self.command(&home, &args);
        tokio::task::spawn_blocking(move || Self::parse(&command.output().unwrap()))
            .await
            .unwrap()
    }

    fn link_arg(&self) -> String {
        self.link_file.display().to_string()
    }

    fn send_args(&self, source: &Path) -> Vec<String> {
        vec![
            "send".into(),
            source.display().to_string(),
            "--to".into(),
            self.link_arg(),
            "--local".into(),
            "--protocol".into(),
            "2".into(),
            "--id".into(),
            DELIVERY.into(),
            "--attempts".into(),
            "1".into(),
        ]
    }

    fn retry_args(&self, approved: bool, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "retry".into(),
            DELIVERY.into(),
            "--attempts".into(),
            "1".into(),
        ];
        if approved {
            args.push("--accept-copy".into());
        }
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        args
    }

    fn check_args(&self) -> Vec<String> {
        vec!["check".into(), DELIVERY.into()]
    }

    #[allow(clippy::too_many_arguments)]
    fn check_reply(
        &mut self,
        action: &str,
        reply: &serde_json::Value,
        expected: &[u8],
        before_files: &[(String, Vec<u8>)],
        before_partial: u64,
        interrupted_early: bool,
        allow_any: bool,
    ) -> R {
        let files = self.files();
        let contents = self.contents();
        let text = reply.to_string();
        let arrived = reply["state"] == "arrived";
        let saved = reply["items"]["counts"]["saved"].as_u64().unwrap_or(0)
            + reply["items"]["counts"]["received"].as_u64().unwrap_or(0);
        let expected_present = contents.iter().any(|data| data == expected);
        if arrived || saved > 0 {
            let ok = if allow_any {
                self.sent_snapshots.iter().any(|v| contents.contains(v))
            } else {
                expected_present
            };
            if !ok {
                return Err(self.fail(
                    "complete-is-intact",
                    "a reply claims a saved file that is not there",
                ));
            }
        }
        if interrupted_early && (arrived || saved > 0 || text.contains("unconfirmed")) {
            return Err(self.fail(
                "true-claims",
                "a cut before the whole file claimed it was sent or saved",
            ));
        }
        if text.contains("bytes were sent") && !expected_present {
            return Err(self.fail(
                "true-claims",
                "a reply says bytes were sent when only part was sent",
            ));
        }
        if self.cancelled_item {
            let after: Vec<_> = files.iter().map(|(name, _)| name.clone()).collect();
            let before: Vec<_> = before_files.iter().map(|(name, _)| name.clone()).collect();
            if after != before {
                return Err(self.fail("stop-stays-stopped", "a cancelled item was saved"));
            }
            if arrived || saved > 0 {
                return Err(self.fail("stop-stays-stopped", "a cancelled item reported saved"));
            }
        }
        if !before_files.iter().all(|file| files.contains(file)) {
            return Err(self.fail("no-inheritance", "a saved file was changed or removed"));
        }
        if (arrived || saved > 0)
            && !allow_any
            && (self.saved_snapshot.as_ref()).is_some_and(|saved| saved != expected)
        {
            return Err(self.fail("no-inheritance", "a changed file was reported as saved"));
        }
        if reply["declined"] == "user_declined" || reply["reason"] == "user_declined" {
            let after: Vec<_> = files.iter().map(|(name, _)| name.clone()).collect();
            let before: Vec<_> = before_files.iter().map(|(name, _)| name.clone()).collect();
            if after != before || self.partial_bytes() != before_partial {
                return Err(self.fail("stop-stays-stopped", "a refused offer left files or bytes"));
            }
        }
        if self.expect_approval && matches!(action, "check" | "retry_plain" | "send") {
            if reply["recovery"] != "confirm_copy" {
                return Err(self.fail(
                    "copy-asks-first",
                    "a retry that may make a second copy did not ask for approval",
                ));
            }
            let needs = reply["next_steps"][0]["needs"][0] == "approval";
            if reply["recovery"] == "confirm_copy" && !needs {
                return Err(self.fail("copy-asks-first", "approval was not named as needed"));
            }
        }
        if arrived && !self.cancelled_item {
            self.pending_doubt = false;
            self.uncertain_receiver = false;
            self.expect_approval = false;
        }
        // The first offer fixes the items of a delivery (§9.4).
        if (arrived || saved > 0) && self.saved_snapshot.is_none() {
            self.saved_snapshot = self.sent_snapshots.first().cloned();
        }
        Ok(())
    }

    async fn plain_send(&mut self, source: PathBuf, expected: Vec<u8>, stranger: bool) -> R {
        if self.recv.is_none() {
            return Ok(());
        }
        self.gate.disarm();
        let home = if stranger {
            self.stranger_home.clone()
        } else {
            self.sender_home.clone()
        };
        let before = self.files();
        let before_partial = self.partial_bytes();
        let (_, reply) = self.run_cli(home, self.send_args(&source)).await;
        if stranger {
            self.stranger_started = true;
            let was = self.stranger_saved;
            let files = self.files();
            // Nothing interferes with this one, so whatever the main sender did, it arrives.
            if reply["state"] != "arrived" || !self.contents().contains(&expected) {
                return Err(self.fail("no-inheritance", "the other peer's own file did not arrive"));
            }
            self.stranger_saved = true;
            if files.len() != before.len() + usize::from(!was) {
                return Err(self.fail(
                    "no-inheritance",
                    "the other peer inherited or overwrote a file",
                ));
            }
            return Ok(());
        }
        self.started = true;
        self.sent_snapshots.push(expected.clone());
        self.check_reply(
            "send",
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            false,
        )
    }

    async fn retry_plain(&mut self, approved: bool) -> R {
        if self.recv.is_none() || !self.started {
            return Ok(());
        }
        self.gate.disarm();
        let before = self.files();
        let before_partial = self.partial_bytes();
        let args = self.retry_args(approved, &[]);
        let (_, reply) = self.run_cli(self.sender_home.clone(), args).await;
        let expected = self.content.clone();
        self.sent_snapshots.push(expected.clone());
        let action = if approved {
            "retry_approved"
        } else {
            "retry_plain"
        };
        self.check_reply(
            action,
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            false,
        )?;
        if approved {
            self.expect_approval = false;
        }
        Ok(())
    }

    async fn check(&mut self, stranger: bool) -> R {
        if self.recv.is_none() || (!stranger && !self.started) {
            return Ok(());
        }
        if stranger && !self.stranger_started {
            let mut args = self.send_args(&self.stranger_src);
            args.push("--dry-run".into());
            let before = self.files();
            let before_partial = self.partial_bytes();
            let _ = self.run_cli(self.stranger_home.clone(), args).await;
            self.stranger_started = true;
            if self.files() != before || self.partial_bytes() != before_partial {
                return Err(self.fail("no-inheritance", "another peer's dry run left files"));
            }
        }
        let home = if stranger {
            self.stranger_home.clone()
        } else {
            self.sender_home.clone()
        };
        let before = self.files();
        let before_partial = self.partial_bytes();
        let (_, reply) = self.run_cli(home, self.check_args()).await;
        if stranger {
            if !self.stranger_saved && reply["state"] != "unknown" {
                return Err(self.fail("no-inheritance", "another peer saw this delivery"));
            }
            if self.stranger_saved && reply["state"] == "arrived" {
                let contents = self.contents();
                if !contents.contains(&pattern(STRANGER)) {
                    return Err(self.fail(
                        "complete-is-intact",
                        "another peer's saved result has no file",
                    ));
                }
            }
            return Ok(());
        }
        let expected = self.content.clone();
        self.check_reply(
            "check",
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            true,
        )
    }

    async fn lose_receipt(&mut self) -> R {
        // The receiver is stopped while its records are set aside, as a person
        // repairs a disposable home; restart_receiver brings it back.
        if let Some(recv) = self.recv.take() {
            recv.close().await;
        }
        let files = Files::open(self.recv_home.join("state")).unwrap();
        for key in files.list("got-").unwrap() {
            let _ = files.remove(&key);
        }
        if self.pending_doubt {
            self.uncertain_receiver = true;
            if self.timeout_while_doubt {
                self.expect_approval = true;
            }
        }
        Ok(())
    }

    async fn interrupted(&mut self, mode: GateMode, threshold: u64) -> R {
        if self.recv.is_none() {
            return Ok(());
        }
        self.gate.arm(mode, threshold);
        let before = self.files();
        let before_partial = self.partial_bytes();
        let mut child: Child = self
            .command(&self.sender_home, &self.send_args(&self.src))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started_at = std::time::Instant::now();
        while !self.gate.tripped.load(SeqCst) {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if started_at.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(self.fail("true-claims", "the transfer never reached its cut"));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        self.started = true;
        self.sent_snapshots.push(self.content.clone());
        if mode == GateMode::StopSender {
            let _ = child.kill();
        }
        let output = child.wait_with_output().unwrap();
        let (_, reply) = Self::parse(&output);
        if mode == GateMode::StopSender && reply.is_null() {
            self.pending_doubt = true; // stopped before it answered
            return Ok(());
        }
        // QUIC lets 2 MiB, half the file, leave before the receiver takes them. So a
        // cut that resumes a larger part may come after the last byte left.
        let early = mode != GateMode::StopSender
            && self.gate.tripped.load(SeqCst)
            && before_partial <= SIZE as u64 / 4;
        if mode == GateMode::StopReceiver {
            self.kill_receiver().await?;
        }
        let expected = self.content.clone();
        self.check_reply(
            if mode == GateMode::Cut {
                "cut"
            } else {
                "stop_receiver"
            },
            &reply,
            &expected,
            &before,
            before_partial,
            early,
            false,
        )
    }

    /// A delivery belongs to the command that runs it. Others are told so, send
    /// nothing, and leave it alone.
    async fn send_beside(&mut self, required: bool) -> R {
        if self.recv.is_none() {
            assert!(!required);
            return Ok(());
        }
        self.gate.arm(GateMode::Wait, 1);
        if self.gate.late.load(SeqCst) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if self.gate.tripped.load(SeqCst) {
                return Err(self.fail("one-command", "a stopped sender passed for the next one"));
            }
        }
        let before = self.files();
        let before_partial = self.partial_bytes();
        let child = self
            .command(&self.sender_home, &self.send_args(&self.src))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = child.unwrap();
        let start = std::time::Instant::now();
        let runs = loop {
            if self.gate.tripped.load(SeqCst) {
                break true;
            }
            // It was saved or cancelled before, or its file changed.
            if child.try_wait().unwrap().is_some() {
                break false;
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(self.fail("one-command", "the transfer never began"));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        let mut others = Vec::new();
        if runs {
            for args in [self.send_args(&self.src), self.retry_args(true, &[])] {
                others.push(self.run_cli(self.sender_home.clone(), args).await.1);
            }
        }
        let meanwhile = self.files();
        self.gate.disarm();
        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap());
        let (_, reply) = Self::parse(&output.await.unwrap());
        self.started = true;
        self.sent_snapshots.push(self.content.clone());
        if required && !runs {
            return Err(self.fail(
                "one-command",
                "the sender exited before the competing commands ran",
            ));
        }
        if let Some(other) = others.iter().find(|other| other["reason"] != "busy") {
            let what = format!("another command was not told that one runs: {other}");
            return Err(self.fail("one-command", &what));
        }
        if runs && meanwhile != before {
            return Err(self.fail("one-command", "another command saved a file meanwhile"));
        }
        if runs && reply["state"] != "arrived" {
            let what = format!("other commands disturbed the one that ran: {reply}");
            return Err(self.fail("one-command", &what));
        }
        let expected = self.content.clone();
        self.check_reply(
            "send",
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            false,
        )
    }

    async fn timeout_approved(&mut self) -> R {
        if !self.started {
            return Ok(());
        }
        self.gate.disarm();
        let before = self.files();
        let before_partial = self.partial_bytes();
        self.hold.store(true, SeqCst);
        let args = self.retry_args(true, &["--timeout", "1s"]);
        let (_, reply) = self.run_cli(self.sender_home.clone(), args).await;
        self.hold.store(false, SeqCst);
        if self.pending_doubt {
            self.timeout_while_doubt = true;
            if self.uncertain_receiver {
                self.expect_approval = true;
            }
        }
        let expected = self.content.clone();
        self.check_reply(
            "timeout_approved",
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            false,
        )
    }

    async fn change_file(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.content = pattern(self.version);
        write_source(
            &self.src,
            &self.content,
            BASE_SECS + u64::from(self.version),
        );
    }

    async fn refuse(&mut self) -> R {
        if self.recv.is_none() {
            return Ok(());
        }
        let before = self.files();
        let before_partial = self.partial_bytes();
        self.decline.store(true, SeqCst);
        let args = if self.started && !self.expect_approval {
            self.retry_args(true, &[])
        } else {
            self.send_args(&self.src)
        };
        let (_, reply) = self.run_cli(self.sender_home.clone(), args).await;
        self.decline.store(false, SeqCst);
        let expected = self.content.clone();
        self.started = true;
        self.sent_snapshots.push(expected.clone());
        self.check_reply(
            "send",
            &reply,
            &expected,
            &before,
            before_partial,
            false,
            false,
        )
    }

    async fn cancel_item(&mut self) -> R {
        if self.recv.is_none() || self.cancelled_item {
            return Ok(());
        }
        self.gate.arm(GateMode::Watch, 1);
        let before = self.files();
        let before_partial = self.partial_bytes();
        let mut args = self.send_args(&self.src);
        args.extend(["--max-rate".into(), "64K".into()]);
        let mut child = self
            .command(&self.sender_home, &args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !self.gate.tripped.load(SeqCst) {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        self.gate.disarm();
        let _ = self
            .run_cli(
                self.sender_home.clone(),
                vec![
                    "cancel".into(),
                    DELIVERY.into(),
                    "--item".into(),
                    "big".into(),
                ],
            )
            .await;
        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        let (_, reply) = Self::parse(&output);
        self.started = true;
        self.sent_snapshots.push(self.content.clone());
        let text = reply.to_string();
        if text.contains("\"cancelled\"") || reply["reason"] == "cancelled" {
            self.cancelled_item = true;
            let after = self.files();
            let old: Vec<_> = before.iter().map(|(n, _)| n.clone()).collect();
            let new: Vec<_> = after.iter().map(|(n, _)| n.clone()).collect();
            if old != new {
                return Err(self.fail("stop-stays-stopped", "a cancelled item was saved"));
            }
            if self.partial_bytes() > before_partial {
                return Err(self.fail("stop-stays-stopped", "a cancelled item kept a partial file"));
            }
        }
        Ok(())
    }

    async fn apply(&mut self, op: Op, threshold: u64) -> R {
        match op {
            Op::Send => {
                let content = self.content.clone();
                self.plain_send(self.src.clone(), content, false).await
            }
            Op::Retry => self.retry_plain(false).await,
            Op::RetryApproved => self.retry_plain(true).await,
            Op::Check => self.check(false).await,
            Op::CutAt => self.interrupted(GateMode::Cut, threshold).await,
            Op::StopSenderAt => self.interrupted(GateMode::StopSender, threshold).await,
            Op::StopReceiverAt => self.interrupted(GateMode::StopReceiver, threshold).await,
            Op::StopReceiver => self.kill_receiver().await,
            Op::RestartReceiver => self.restart_receiver().await,
            Op::LoseReceipt => self.lose_receipt().await,
            Op::TimeoutApproved => self.timeout_approved().await,
            Op::ChangeFile => {
                self.change_file().await;
                Ok(())
            }
            Op::StrangerSend => {
                let expected = pattern(STRANGER);
                self.plain_send(self.stranger_src.clone(), expected, true)
                    .await
            }
            Op::StrangerCheck => self.check(true).await,
            Op::Refuse => self.refuse().await,
            Op::CancelItem => self.cancel_item().await,
            Op::SendBeside => self.send_beside(false).await,
        }
    }

    fn choices(&self) -> Vec<Op> {
        if self.recv.is_none() {
            if self.expect_approval {
                return vec![Op::RestartReceiver];
            }
            let mut out = vec![
                Op::RestartReceiver,
                Op::RestartReceiver,
                Op::RestartReceiver,
                Op::RestartReceiver,
            ];
            if self.started && self.pending_doubt {
                out.extend(std::iter::repeat_n(Op::TimeoutApproved, 4));
            }
            out.push(Op::LoseReceipt);
            return out;
        }
        if self.expect_approval {
            let mut out = vec![Op::RetryApproved, Op::RestartReceiver];
            out.extend(std::iter::repeat_n(Op::Check, 6));
            out.extend(std::iter::repeat_n(Op::Retry, 6));
            return out;
        }
        let mut out = Vec::new();
        let mut add = |op: Op, weight: usize| out.extend(std::iter::repeat_n(op, weight));
        if self.pending_doubt {
            if !self.uncertain_receiver && !self.timeout_while_doubt {
                add(Op::LoseReceipt, 20);
                add(Op::StopReceiver, 4);
                add(Op::TimeoutApproved, 2);
                add(Op::Check, 2);
                add(Op::Retry, 2);
            } else {
                add(Op::TimeoutApproved, 8);
                add(Op::Check, 5);
                add(Op::Retry, 4);
                add(Op::StopReceiver, 3);
                add(Op::RetryApproved, 1);
            }
            return out;
        }
        if self.cancelled_item {
            add(Op::Check, 6);
            add(Op::Retry, 6);
            add(Op::RetryApproved, 2);
            add(Op::StrangerSend, 2);
            add(Op::StrangerCheck, 2);
            return out;
        }
        if !self.started {
            add(Op::Send, 16);
            add(Op::SendBeside, 6);
            add(Op::CutAt, 5);
            add(Op::StopSenderAt, 8);
            add(Op::StopReceiverAt, 5);
            add(Op::StopReceiver, 2);
            add(Op::CancelItem, 6);
            add(Op::RestartReceiver, 2);
            add(Op::ChangeFile, 2);
            add(Op::StrangerSend, 3);
            add(Op::StrangerCheck, 3);
            add(Op::Refuse, 5);
            return out;
        }
        let saved = self.saved_snapshot.is_some();
        if saved {
            add(Op::StrangerSend, 20);
            add(Op::StrangerCheck, 15);
            add(Op::ChangeFile, 6);
            add(Op::Retry, 3);
            add(Op::RetryApproved, 2);
            add(Op::Check, 2);
            add(Op::Send, 2);
            add(Op::CutAt, 1);
            add(Op::StopSenderAt, 1);
            add(Op::StopReceiverAt, 1);
            add(Op::StopReceiver, 1);
            add(Op::CancelItem, 1);
            add(Op::RestartReceiver, 1);
            add(Op::LoseReceipt, 1);
            add(Op::Refuse, 1);
            return out;
        }
        add(Op::Send, 6);
        add(Op::SendBeside, 5);
        add(Op::Retry, 5);
        add(Op::RetryApproved, 3);
        add(Op::Check, 4);
        add(Op::CancelItem, 4);
        add(Op::LoseReceipt, 2);
        add(Op::CutAt, 4);
        add(Op::StopSenderAt, 6);
        add(Op::StopReceiverAt, 3);
        add(Op::StopReceiver, 2);
        add(Op::RestartReceiver, 2);
        add(Op::ChangeFile, 2);
        add(Op::StrangerSend, 4);
        add(Op::StrangerCheck, 4);
        add(Op::Refuse, 3);
        out
    }

    async fn shutdown(&mut self) {
        if let Some(recv) = self.recv.take() {
            recv.close().await;
        }
    }
}

fn collect_files(root: &Path, at: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != ".peerdrop-partial" {
                collect_files(root, &path, out);
            }
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push((
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                bytes,
            ));
        }
    }
}

async fn run_case(picks: &[(u8, u8)]) -> Result<(), String> {
    let root = tempfile::tempdir().unwrap();
    let mut model = Model::new(root).await?;
    let result = async {
        for (pick, byte) in picks {
            let choices = model.choices();
            if choices.is_empty() {
                break;
            }
            let op = choices[usize::from(*pick) % choices.len()];
            let threshold = u64::from(*byte) * (CUT_LIMIT as u64 / 255).max(1) + 1;
            model.trace.push(format!("{op:?}({threshold})"));
            model.apply(op, threshold).await?;
        }
        Ok(())
    }
    .await;
    model.shutdown().await;
    result
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 8,
        rng_seed: RngSeed::Fixed(4181),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]
    #[test]
    fn delivery_model(picks in prop::collection::vec((any::<u8>(), any::<u8>()), 1..14)) {
        if let Err(error) = runtime().block_on(run_case(&picks)) {
            return Err(TestCaseError::fail(error));
        }
    }
}

/// The random run does not always come here.
#[test]
fn two_commands_and_one_delivery() {
    let run = async {
        let mut model = Model::new(tempfile::tempdir().unwrap()).await?;
        let result = async {
            model.gate.late.store(true, SeqCst);
            model.interrupted(GateMode::StopSender, 1).await?;
            model.send_beside(true).await?;
            model.check(false).await
        }
        .await;
        model.shutdown().await;
        result
    };
    runtime().block_on(run).unwrap();
}

/// Rounds with the seeds from `DELIVERY_MODEL_SEED` up, for `DELIVERY_MODEL_SECONDS`
/// (one round without it). It ends by itself, so that a timeout is a failure.
#[test]
#[ignore = "nightly long random search"]
fn delivery_model_long() {
    let number = |name| std::env::var(name).map_or(0, |v| v.parse::<u64>().expect(name));
    let end = std::time::Instant::now() + Duration::from_secs(number("DELIVERY_MODEL_SECONDS"));
    let runtime = runtime();
    let strategy = prop::collection::vec((any::<u8>(), any::<u8>()), 1..40);
    for seed in number("DELIVERY_MODEL_SEED").. {
        eprintln!("DELIVERY_MODEL_SEED={seed}");
        let config = ProptestConfig {
            cases: 8,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..ProptestConfig::default()
        };
        TestRunner::new(config)
            .run(&strategy, |picks| {
                if let Err(error) = runtime.block_on(run_case(&picks)) {
                    return Err(TestCaseError::fail(error));
                }
                Ok(())
            })
            .unwrap_or_else(|error| panic!("DELIVERY_MODEL_SEED={seed}: {error}"));
        if std::time::Instant::now() >= end {
            break;
        }
    }
}
