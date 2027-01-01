//! Model tests for giving and withdrawing permission (v2 §8.2-§8.4), through
//! the public `Host`, `Session` and `State` APIs.
//! The rules are in docs/agents/permission-model-rules.md.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use common::{SOON, Then, files_in, profile, until};
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, Memory, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::{Chosen, from_text};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Canceller, Destination, Error, FetchOptions, Folder, FolderOptions, Host, Incoming,
    Node, NodeOptions, Outgoing, ReceiveReport, SendOptions, from_paths,
};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const SIZE: usize = 1000;

/// What a token is given with: the most uses, the most bytes, and its peer.
const KINDS: [(Option<u32>, Option<u64>, Bound); 9] = [
    (Some(1), None, Bound::Nobody),
    (Some(2), None, Bound::Nobody),
    (None, Some(SIZE as u64), Bound::Nobody),
    (None, Some(2 * SIZE as u64 + 1), Bound::Nobody),
    (Some(2), Some(SIZE as u64), Bound::Nobody),
    (Some(1), None, Bound::First),
    (Some(2), None, Bound::Named),
    (None, None, Bound::First),
    (None, None, Bound::Nobody),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    Nobody,
    First,
    Named,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Issue,
    Use,
    Refuse,
    Wait,
    SayYes,
    SayNo,
    HangUp,
    WrongOperation,
    Revoke,
    /// By another process, just after this one stored that it lets a peer in.
    RevokeInside,
    Expire,
    Forget,
    Restart,
}

const WEIGHTS: [(Op, usize); 13] = [
    (Op::Issue, 4),
    (Op::Use, 10),
    (Op::Refuse, 3),
    (Op::Wait, 6),
    (Op::SayYes, 4),
    (Op::SayNo, 3),
    (Op::HangUp, 3),
    (Op::WrongOperation, 2),
    (Op::Revoke, 3),
    (Op::RevokeInside, 2),
    (Op::Expire, 1),
    (Op::Forget, 2),
    (Op::Restart, 3),
];

/// Keeps every node of this process on loopback.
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

enum Says {
    Yes,
    No,
    Later(oneshot::Receiver<bool>),
}

/// Answers offers: for a push at the issuer, for a fetch at the holder.
#[derive(Default)]
struct Person {
    asked: AtomicUsize,
    says: Mutex<Option<Says>>,
}

impl Person {
    fn ask(&self) -> BoxFuture<bool> {
        self.asked.fetch_add(1, SeqCst);
        let says = self.says.lock().unwrap().take();
        Box::pin(async move {
            match says {
                Some(Says::Yes) => true,
                Some(Says::Later(answer)) => answer.await.unwrap_or(false),
                Some(Says::No) | None => false,
            }
        })
    }
}

struct Issuer {
    state: Arc<State>,
    root: PathBuf,
    person: Arc<Person>,
    then: Arc<Mutex<Option<Then>>>,
}

impl Host for Issuer {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(profile())
    }

    /// Takes files from strangers too: a bad token must not fall back to that.
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = match offer.token.as_ref().map(|token| &token.grant) {
            Some(Grant::Push(folder)) => folder.clone(),
            _ => "inbox".into(),
        };
        let folder = Folder::open(self.root.join(folder), FolderOptions::default()).unwrap();
        let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        let answer = self.person.ask();
        Box::pin(async move {
            let yes = answer.await;
            yes.then(|| Accepted::new(to, Canceller::default().token()))
                .ok_or(DeclineReason::UserDeclined)
        })
    }

    fn received(&self, _: ReceiveReport) {}

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        let items = match token.map(|token| token.grant) {
            // Every other one is a text from memory: all of it is ready at the first look.
            Some(Grant::Pull(share)) => match share.ends_with(['1', '3', '5', '7', '9']) {
                true => {
                    let text = std::fs::read_to_string(self.root.join(share)).unwrap();
                    Ok(vec![from_text(&text)])
                }
                false => Ok(from_paths(&[self.root.join(share)]).unwrap().items),
            },
            _ => Err(DeclineReason::Unauthorized),
        };
        Box::pin(async { items })
    }
}

/// A peer, and one of its deliveries.
type Slot = (usize, usize);

/// What the issuer promised, and what is gone of it.
struct Given {
    token: Token,
    push: bool,
    first: bool,
    holder: Option<String>,
    revoked: bool,
    expired: bool,
    /// One use and `SIZE` bytes each.
    spent: HashSet<Slot>,
    /// The delivery ids that fetches were given.
    ids: HashMap<Slot, String>,
}

enum Got {
    /// With the delivery's id.
    Saved(String),
    Declined(DeclineReason),
    Else(String),
}

impl std::fmt::Debug for Got {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Saved(_) => f.write_str("saved"),
            Self::Declined(reason) => reason.fmt(f),
            Self::Else(what) => f.write_str(what),
        }
    }
}

/// A delivery whose person has not answered. It reserves what it needs.
struct Waiting {
    on: usize,
    slot: Slot,
    answer: oneshot::Sender<bool>,
    task: JoinHandle<Got>,
}

/// Why the issuer must refuse now, if it must, and the rule that says so.
type Expected = (Option<DeclineReason>, &'static str);
type R = Result<(), String>;

struct Model {
    root: tempfile::TempDir,
    node: Node,
    host: Arc<Issuer>,
    serving: JoinHandle<()>,
    holders: [Node; 2],
    fetched: Arc<State>,
    person: Arc<Person>,
    given: Vec<Given>,
    waiting: Vec<Waiting>,
    /// Whether another process does what the issuer's person wants, as a command
    /// beside the receiver. Each one opens the store anew.
    there: bool,
    /// The issuer may not have heard yet that a delivery ended.
    settling: bool,
    trace: Vec<String>,
}

async fn open(root: &std::path::Path, person: &Arc<Person>) -> (Node, Arc<Issuer>, JoinHandle<()>) {
    let options = NodeOptions {
        key: Some([7; 32]),
        ..NodeOptions::default()
    };
    let node = Node::start(options).await.unwrap();
    let then = Arc::default();
    let (state, ..) =
        common::mortal_state_in(&root.join("state"), None, Arc::clone(&then), Arc::default());
    let host = Arc::new(Issuer {
        state: Arc::new(state),
        root: root.to_owned(),
        person: person.clone(),
        then,
    });
    let serving = tokio::spawn({
        let (node, host) = (node.clone(), host.clone());
        async move { node.serve(host).await }
    });
    (node, host, serving)
}

async fn open_holders() -> [Node; 2] {
    [
        common::node(Some([8; 32])).await,
        common::node(Some([9; 32])).await,
    ]
}

impl Model {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let person = Arc::new(Person::default());
        let (node, host, serving) = open(root.path(), &person).await;
        Self {
            root,
            node,
            host,
            serving,
            holders: open_holders().await,
            fetched: Arc::new(State::new(Memory::default())),
            person,
            given: Vec::new(),
            waiting: Vec::new(),
            there: false,
            settling: false,
            trace: Vec::new(),
        }
    }

    fn fail(&self, rule: &str, message: &str) -> String {
        format!("{rule}: {message}; steps={:?}", self.trace)
    }

    fn by_person(&self) -> Arc<State> {
        if self.there {
            Arc::new(State::new(
                Files::open(self.root.path().join("state")).unwrap(),
            ))
        } else {
            self.host.state.clone()
        }
    }

    /// The model: what the issuer owes this attempt.
    fn expected(&mut self, on: usize, slot: Slot, push: bool) -> Expected {
        use DeclineReason::{Busy, TokenExpired, TokenInvalid, TokenUsedUp};
        let holder = self.holders[slot.0].id();
        let reserved = self.waiting.iter().filter(|w| w.on == on).count();
        let given = &mut self.given[on];
        if given.revoked {
            return (Some(TokenInvalid), "revoked-stays-revoked");
        }
        if given.push != push || given.holder.as_ref().is_some_and(|only| *only != holder) {
            return (Some(TokenInvalid), "only-its-holder");
        }
        if given.expired {
            return (Some(TokenExpired), "limits-hold");
        }
        if given.first {
            given.holder = Some(holder); // the first right proof binds it, whatever comes after
        }
        if given.spent.contains(&slot) {
            return (None, "retry-is-free");
        }
        let uses = given.token.max_uses.map(|n| n as usize);
        let fits = given.token.max_total_bytes.map(|n| n as usize / SIZE);
        for limit in [uses, fits].into_iter().flatten() {
            if given.spent.len() >= limit {
                return (Some(TokenUsedUp), "limits-hold");
            }
            if given.spent.len() + reserved >= limit {
                return (Some(Busy), "limits-hold");
            }
        }
        (None, "given-back")
    }

    fn content(&self, on: usize, slot: Slot) -> Vec<u8> {
        let what = match self.given[on].push {
            true => format!("push {on} {slot:?} "),
            false => format!("share {on} "),
        };
        what.bytes().cycle().take(SIZE).collect()
    }

    /// Where a delivery goes: the folder of its push token, or one for each fetch.
    fn folder(&self, on: usize, slot: Slot) -> String {
        match self.given[on].push {
            true => format!("in-{on}"),
            false => format!("out-{on}-{}-{}", slot.0, slot.1),
        }
    }

    /// Every token's folder holds what was accepted on it, and there is nothing
    /// else anywhere.
    fn check_files(&self) -> R {
        if !files_in(&self.root.path().join("inbox")).is_empty() {
            return Err(self.fail("only-its-holder", "a file came in without its token"));
        }
        for (on, given) in self.given.iter().enumerate() {
            let saved = given.spent.iter();
            let saved = saved.map(|slot| (self.folder(on, *slot), self.content(on, *slot)));
            let saved: HashSet<_> = saved.collect();
            let mut here = HashSet::new();
            for entry in std::fs::read_dir(self.root.path()).unwrap().flatten() {
                let folder = entry.file_name().into_string().unwrap();
                if folder == format!("in-{on}") || folder.starts_with(&format!("out-{on}-")) {
                    let files = files_in(&entry.path()).into_iter();
                    here.extend(files.map(|(_, bytes)| (folder.clone(), bytes)));
                }
            }
            if !here.is_subset(&saved) {
                let what = format!("token {on} let in more than was accepted");
                return Err(self.fail("limits-hold", &what));
            }
            if here != saved {
                let what = format!("token {on} lacks a file that was accepted");
                return Err(self.fail("given-back", &what));
            }
            let limited = given.token.max_uses.is_some() || given.token.max_total_bytes.is_some();
            let uses = self.host.state.uses(&given.token.id()).unwrap();
            if limited && !given.revoked && uses != given.spent.len() {
                let what = format!("token {on} counts {uses} uses, not {}", given.spent.len());
                return Err(self.fail("limits-hold", &what));
            }
        }
        Ok(())
    }

    fn issue(&mut self, kind: usize, push: bool) {
        let on = self.given.len();
        let (max_uses, max_total_bytes, bound) = KINDS[kind];
        let grant = match push {
            true => Grant::Push(format!("in-{on}")),
            false => Grant::Pull(format!("share-{on}")),
        };
        let mut token = Token::new(grant, Policy::Ask);
        token.max_uses = max_uses;
        token.max_total_bytes = max_total_bytes;
        token.lock_to_first_peer = bound == Bound::First;
        token.allowed_peer = (bound == Bound::Named).then(|| self.holders[on % 2].id());
        self.by_person().issue(&token).unwrap();
        self.given.push(Given {
            holder: token.allowed_peer.clone(),
            token,
            push,
            first: bound == Bound::First,
            revoked: false,
            expired: false,
            spent: HashSet::new(),
            ids: HashMap::new(),
        });
        if !push {
            let share = self.root.path().join(format!("share-{on}"));
            std::fs::write(share, self.content(on, (0, 0))).unwrap();
        }
    }

    /// One push or fetch by the holder `slot.0`, as it reports it.
    async fn attempt(&self, on: usize, slot: Slot, push: bool) -> JoinHandle<Got> {
        let given = &self.given[on];
        let holder = self.holders[slot.0].clone();
        let secret = given.token.secret.clone();
        let mode = if push { Mode::Push } else { Mode::Pull };
        let link = self.node.link(mode, Some(secret.clone())).await;
        let me = profile();
        if push {
            let name = format!("source-{on}-{}-{}", slot.0, slot.1);
            let source = self.root.path().join(name);
            if !source.exists() {
                std::fs::write(&source, self.content(on, slot)).unwrap();
            }
            let options = SendOptions {
                delivery_id: Some(format!("d{on}-{}", slot.1)),
                ..SendOptions::default()
            };
            return tokio::spawn(async move {
                let session = match holder.connect_v2(&link, SOON, Some(&me)).await {
                    Ok(session) => session,
                    Err(error) => return Got::Else(format!("{error:?}")),
                };
                let items = from_paths(&[source]).unwrap().items;
                match session.send(items, Some(&secret), options).await {
                    Ok(report) if report.arrived() => Got::Saved(report.delivery_id),
                    Ok(report) => match report.declined {
                        Some(reason) => Got::Declined(reason),
                        None => Got::Else(format!("{report:?}")),
                    },
                    Err(error) => Got::Else(format!("{error:?}")),
                }
            });
        }
        let options = FetchOptions {
            delivery_id: given.ids.get(&slot).cloned(),
            ..FetchOptions::default()
        };
        let folder = self.root.path().join(self.folder(on, slot));
        let folder = Folder::open(folder, FolderOptions::default()).unwrap();
        let (person, state) = (self.person.clone(), self.fetched.clone());
        let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
            let to: Box<dyn Destination> =
                Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
            let answer = person.ask();
            Box::pin(async move {
                let yes = answer.await;
                yes.then_some((offer.items, to))
                    .ok_or(DeclineReason::UserDeclined)
            })
        };
        tokio::spawn(async move {
            let session = match holder.connect_v2(&link, SOON, Some(&me)).await {
                Ok(session) => session,
                Err(error) => return Got::Else(format!("{error:?}")),
            };
            match session.fetch(&state, Some(&secret), options, choose).await {
                Ok(report) if report.arrived() => Got::Saved(report.delivery_id),
                Err(Error::Declined(reason)) => Got::Declined(reason),
                other => Got::Else(format!("{other:?}")),
            }
        })
    }

    /// An attempt, whose answer must be the one of the model.
    async fn act_on(&mut self, on: usize, slot: Slot, push: bool, op: Op) -> R {
        let (refusal, why) = self.expected(on, slot, push);
        // Nobody is asked, unless something is wrong or the issuer forgot the results.
        let decided = refusal.is_some() || self.given[on].spent.contains(&slot);
        let op = if decided { Op::Use } else { op };
        let asked = self.person.asked.load(SeqCst);
        let mut tries = 0;
        let got = loop {
            let (answer, later) = oneshot::channel();
            let says = match op {
                Op::Wait => Says::Later(later),
                Op::Refuse => Says::No,
                _ => Says::Yes,
            };
            *self.person.says.lock().unwrap() = Some(says);
            let task = self.attempt(on, slot, push).await;
            if op == Op::Wait {
                let person = &self.person;
                until("the person is asked, or it ends", || {
                    person.asked.load(SeqCst) > asked || task.is_finished()
                })
                .await;
                if !task.is_finished() {
                    self.waiting.push(Waiting {
                        on,
                        slot,
                        answer,
                        task,
                    });
                    return Ok(());
                }
            }
            let got = task.await.unwrap();
            // What a broken connection or a refused fetch held is free once the
            // issuer hears of it.
            let busy = matches!(got, Got::Declined(DeclineReason::Busy));
            tries += 1;
            if !(self.settling && busy && refusal != Some(DeclineReason::Busy) && tries < 500) {
                break got;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        self.settling = false;
        self.check(on, slot, got, (refusal, why), op != Op::Refuse, asked)
    }

    fn check(
        &mut self,
        on: usize,
        slot: Slot,
        got: Got,
        (refusal, why): Expected,
        yes: bool,
        asked: usize,
    ) -> R {
        if let Some(refusal) = refusal {
            if !matches!(got, Got::Declined(reason) if reason == refusal) {
                return Err(self.fail(why, &format!("expected {refusal:?}, got {got:?}")));
            }
            if self.person.asked.load(SeqCst) != asked {
                let what = format!("a person was asked about an offer that is {refusal:?}");
                return Err(self.fail("only-its-holder", &what));
            }
            return Ok(());
        }
        match got {
            Got::Saved(id) if yes => {
                self.given[on].spent.insert(slot);
                self.given[on].ids.insert(slot, id);
                Ok(())
            }
            Got::Declined(DeclineReason::UserDeclined) if !yes => {
                self.settling = !self.given[on].push;
                Ok(())
            }
            got if !yes => {
                Err(self.fail("given-back", &format!("expected UserDeclined, got {got:?}")))
            }
            got => {
                let what = format!("an offer that fits was not saved: {got:?}");
                Err(self.fail(why, &what))
            }
        }
    }

    async fn finish(&mut self, yes: bool) -> R {
        let waiting = self.waiting.remove(0);
        waiting.answer.send(yes).unwrap();
        let got = waiting.task.await.unwrap();
        // It was let in before anything that came after: only its person counts now.
        let asked = self.person.asked.load(SeqCst);
        let owed = (None, "given-back");
        self.check(waiting.on, waiting.slot, got, owed, yes, asked)
    }

    async fn revoke(&mut self, on: usize) -> R {
        let id = self.given[on].token.id();
        self.by_person().revoke(&id).unwrap();
        self.after_revoke(on).await
    }

    async fn after_revoke(&mut self, on: usize) -> R {
        let id = self.given[on].token.id();
        if self.host.state.token(&id).unwrap().is_some() {
            return Err(self.fail("revoked-stays-revoked", "the issuer still sees the token"));
        }
        self.given[on].revoked = true;
        let all = std::mem::take(&mut self.waiting);
        let (gone, stay) = all.into_iter().partition(|w| w.on == on);
        self.waiting = stay;
        for waiting in gone {
            let Waiting { answer, task, .. } = waiting;
            let _ = answer.send(true); // too late
            if let Got::Saved(_) = task.await.unwrap() {
                let what = "an offer that waited was saved";
                return Err(self.fail("revoked-stays-revoked", what));
            }
        }
        Ok(())
    }

    /// What was let in before may be saved or not. After it nothing is.
    async fn revoke_inside(&mut self, on: usize, slot: Slot) -> R {
        let push = self.given[on].push;
        let first = self.given[on].first && self.given[on].holder.is_none();
        if self.expected(on, slot, push).0.is_some() || self.given[on].spent.contains(&slot) {
            return self.revoke(on).await;
        }
        let (dir, id) = (self.root.path().join("state"), self.given[on].token.id());
        let revoke = move |_: &Files| {
            let other = State::new(Files::open(dir).unwrap());
            assert!(other.revoke(&id).unwrap());
        };
        let key = if first { "holder-" } else { "use-" };
        *self.host.then.lock().unwrap() = Some((key, Box::new(revoke)));
        *self.person.says.lock().unwrap() = Some(Says::Yes);
        let got = self.attempt(on, slot, push).await.await.unwrap();
        self.settling = false;
        let missed = self.host.then.lock().unwrap().take().is_some();
        if let Got::Saved(id) = got {
            let token = &self.given[on].token;
            if missed && (first || token.max_uses.is_some() || token.max_total_bytes.is_some()) {
                return Err(self.fail(
                    "revoked-stays-revoked",
                    "the write never triggered revocation",
                ));
            }
            self.given[on].spent.insert(slot);
            self.given[on].ids.insert(slot, id);
        }
        // Only revoke here if the write never happened, as with an unlimited token.
        if missed {
            return self.revoke(on).await;
        }
        self.after_revoke(on).await
    }

    /// The same devices after their processes died.
    async fn restart(&mut self) {
        self.stop().await;
        (self.node, self.host, self.serving) = open(self.root.path(), &self.person).await;
        self.holders = open_holders().await;
    }

    async fn stop(&mut self) {
        self.serving.abort();
        self.node.close().await;
        for waiting in std::mem::take(&mut self.waiting) {
            drop(waiting.answer);
            let _ = waiting.task.await;
        }
        let host = &self.host;
        until("the old connections end", || {
            Arc::strong_count(host) == 1 && Arc::strong_count(&host.state) == 1
        })
        .await;
        // The holders too: they would also dial the old port of the issuer,
        // and another program of this computer may have it by now.
        for holder in &self.holders {
            holder.close().await;
        }
    }

    async fn apply(&mut self, op: Op, on: usize, slot: Slot) -> R {
        let push = self.given[on].push;
        match op {
            Op::Issue => unreachable!("done by `step`"),
            Op::Use | Op::Refuse | Op::Wait => self.act_on(on, slot, push, op).await?,
            Op::WrongOperation => self.act_on(on, slot, !push, Op::Use).await?,
            Op::SayYes | Op::SayNo => self.finish(op == Op::SayYes).await?,
            Op::HangUp => {
                let waiting = self.waiting.remove(0);
                waiting.task.abort();
                let _ = waiting.task.await;
                self.settling = true;
            }
            Op::Revoke => self.revoke(on).await?,
            Op::RevokeInside => self.revoke_inside(on, slot).await?,
            // Its time is over: as if the clock had moved.
            Op::Expire => {
                self.given[on].token.expires_ms = Some(1);
                self.by_person().issue(&self.given[on].token).unwrap();
                self.given[on].expired = true;
            }
            // Results are kept for a time only, uses for as long as the token.
            Op::Forget => {
                let state = std::fs::read_dir(self.root.path().join("state")).unwrap();
                for entry in state.flatten() {
                    if entry.file_name().to_string_lossy().starts_with("got-") {
                        std::fs::remove_file(entry.path()).unwrap();
                    }
                }
            }
            Op::Restart => self.restart().await,
        }
        self.check_files()
    }

    async fn step(&mut self, pick: Pick) -> R {
        let mut op = pick.op;
        self.there = pick.there;
        if op == Op::Issue || self.given.is_empty() {
            let push = pick.delivery != 0;
            self.trace
                .push(format!("Issue push={push} {:?}", KINDS[pick.kind]));
            self.issue(pick.kind, push);
            return Ok(());
        }
        // The newest: old ones are used up.
        let on = self.given.len() - 1 - pick.token % self.given.len();
        if matches!(op, Op::SayYes | Op::SayNo | Op::HangUp) && self.waiting.is_empty() {
            op = Op::Wait;
        }
        if op == Op::Expire && self.given[on].revoked {
            op = Op::Use; // there is no record left
        }
        let mut slot = (pick.holder, pick.delivery);
        while self.waiting.iter().any(|w| w.on == on && w.slot == slot) {
            slot.1 += 3; // one attempt at a delivery runs at a time
        }
        self.trace.push(format!(
            "{op:?} token={on} slot={slot:?} there={}",
            self.there
        ));
        match tokio::time::timeout(Duration::from_secs(15), self.apply(op, on, slot)).await {
            Ok(done) => done,
            Err(_) => Err(self.fail("given-back", "this step never ended")),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Pick {
    op: Op,
    token: usize,
    holder: usize,
    delivery: usize,
    kind: usize,
    there: bool,
}

fn picks(steps: usize) -> impl Strategy<Value = Vec<Pick>> {
    let ops = WEIGHTS.map(|(op, weight)| (weight as u32, Just(op)));
    let op = proptest::strategy::Union::new_weighted(ops.to_vec());
    let there = any::<bool>();
    let pick = (op, 0..3usize, 0..2usize, 0..3usize, 0..KINDS.len(), there).prop_map(
        |(op, token, holder, delivery, kind, there)| Pick {
            op,
            token,
            holder,
            delivery,
            kind,
            there,
        },
    );
    prop::collection::vec(pick, 1..steps)
}

async fn run_case(picks: Vec<Pick>) -> R {
    let mut model = Model::new().await;
    let mut result = Ok(());
    for pick in picks {
        result = model.step(pick).await;
        if result.is_err() {
            break;
        }
    }
    model.stop().await;
    result
}

fn config(seed: u64) -> ProptestConfig {
    ProptestConfig {
        cases: 25,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        // A step that never ends is slow to repeat.
        max_shrink_time: 60_000,
        ..ProptestConfig::default()
    }
}

fn search(seed: u64, steps: usize) {
    let runtime = runtime();
    TestRunner::new(config(seed))
        .run(&picks(steps), |picks| {
            runtime
                .block_on(run_case(picks))
                .map_err(TestCaseError::fail)
        })
        .unwrap_or_else(|error| panic!("PERMISSION_MODEL_SEED={seed}: {error}"));
}

#[test]
fn revoke_while_another_offer_waits() {
    let picks = [Op::Issue, Op::Wait, Op::RevokeInside, Op::Use].map(|op| Pick {
        op,
        token: 0,
        holder: 0,
        delivery: 1,
        kind: 1, // two uses
        there: false,
    });
    runtime().block_on(run_case(picks.into())).unwrap();
}

#[test]
fn permission_model() {
    search(4182, 30);
}

/// Rounds with the seeds from `PERMISSION_MODEL_SEED` up, for
/// `PERMISSION_MODEL_SECONDS` (one round without it). It ends by itself, so that
/// a timeout is a failure.
#[test]
#[ignore = "nightly long random search"]
fn permission_model_long() {
    let number = |name| std::env::var(name).map_or(0, |v| v.parse::<u64>().expect(name));
    let end = std::time::Instant::now() + Duration::from_secs(number("PERMISSION_MODEL_SECONDS"));
    for seed in number("PERMISSION_MODEL_SEED").. {
        eprintln!("PERMISSION_MODEL_SEED={seed}");
        search(seed, 60);
        if std::time::Instant::now() >= end {
            break;
        }
    }
}
