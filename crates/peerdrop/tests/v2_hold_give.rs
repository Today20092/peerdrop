//! A recipient gives a sender its permission for a holder and takes it back
//! and a sender asks a holder for room (v2 §11.11), in sessions over endpoints that only this device can reach.
#![allow(clippy::unwrap_used)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use common::{Fault, Receiver, SOON, mortal_state_in, profile, routed, until};
use iroh::endpoint::{Connection, PortmapperConfig, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, Memory, State, Storage};
use peerdrop::v2::capability::X_PEERDROP_HOLD;
use peerdrop::v2::hold::{
    HeldOffer, HoldAnswer, HoldPlacement, HoldRequest, HoldRoom, HoldState, Holder, HolderChoice,
    Outcome, StrangerLimits,
};
use peerdrop::v2::{self, PathKind, PauseReason, Persistent, RoutePolicy, Session};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Profile};
use peerdrop::{
    Accepted, Cancel, Canceller, Destination, Error, Folder, FolderOptions, Host, Incoming, Intent,
    ItemWriter, NodeOptions, Outgoing, ReceiveReport, SendOptions, SendReport, Server, Source,
    SourceReader,
};
use serde_json::{Map, Value, json};
use tokio::sync::{oneshot, watch};

const HOLDER: u8 = 9;

fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

fn id(seed: u8) -> String {
    key(seed).public().to_string()
}

/// An app that does nothing but keep its sessions.
struct App {
    state: Arc<State>,
    experiments: Vec<String>,
    sessions: Mutex<Vec<Persistent>>,
    /// Messages that the library left to the app.
    heard: Mutex<Vec<String>>,
    /// Whether a question about room waits in `questions`. Otherwise the app
    /// says yes at once.
    waits: AtomicBool,
    questions: Mutex<Vec<(HoldRequest, oneshot::Sender<HoldAnswer>)>>,
    key: SecretKey,
    inbox: Folder,
    /// What a holder brought, and how this app answers: `None` takes it.
    brought: Mutex<Vec<HeldOffer>>,
    refuses: Mutex<Option<DeclineReason>>,
    /// How this app answers an offer that the sender brings itself.
    direct: Mutex<Result<(), DeclineReason>>,
    gate: Arc<Gate>,
    /// What fits on the disk, for a holder.
    free: AtomicU64,
    reports: Mutex<Vec<ReceiveReport>>,
}

/// Holds a writer once `most` bytes went through, until it is `open`.
struct Gate {
    most: AtomicU64,
    seen: AtomicU64,
    /// Instead, once the file has its name.
    named: AtomicBool,
    /// Instead, no more bytes fit on the disk.
    full: AtomicBool,
    open: watch::Sender<bool>,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            most: AtomicU64::new(u64::MAX),
            seen: AtomicU64::new(0),
            named: AtomicBool::new(false),
            full: AtomicBool::new(false),
            open: watch::channel(false).0,
        })
    }

    async fn reached(&self) {
        until("the writer at the gate", || {
            self.seen.load(Ordering::SeqCst) >= self.most.load(Ordering::SeqCst)
        })
        .await;
    }
}

struct Gated<T>(T, Arc<Gate>);

impl Destination for Gated<Box<dyn Destination>> {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.0.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.0.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (opening, gate) = (self.0.open(item, offset), self.1.clone());
        Box::pin(async move { Ok(Box::new(Gated(opening.await?, gate)) as Box<dyn ItemWriter>) })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.0.dir(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.0.text(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        self.0.discard_partials()
    }
}

impl ItemWriter for Gated<Box<dyn ItemWriter>> {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let (len, gate) = (bytes.len() as u64, self.1.clone());
        let most = gate.most.load(Ordering::SeqCst);
        if gate.full.load(Ordering::SeqCst) && gate.seen.load(Ordering::SeqCst) >= most {
            return Box::pin(async { Err(FailReason::StorageFull) });
        }
        let writing = self.0.write(bytes);
        Box::pin(async move {
            writing.await?;
            let seen = gate.seen.fetch_add(len, Ordering::SeqCst) + len;
            if seen >= most && !gate.full.load(Ordering::SeqCst) {
                let _ = gate.open.subscribe().wait_for(|open| *open).await;
            }
            Ok(())
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let (commit, gate) = (self.0.commit(intent), self.1);
        Box::pin(async move {
            let result = commit.await;
            if gate.named.load(Ordering::SeqCst) {
                gate.seen.store(u64::MAX, Ordering::SeqCst);
                let _ = gate.open.subscribe().wait_for(|open| *open).await;
            }
            result
        })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.0.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.0.discard()
    }
}

const YES: HoldAnswer = HoldAnswer::Allow {
    expires_at_ms: None,
};

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let answer = *self.direct.lock().unwrap();
        let to = self.inbox.delivery(&offer.peer, &offer.delivery_id);
        let to: Box<dyn Destination> = Box::new(to);
        let yes = Accepted::new(Box::new(Gated(to, self.gate.clone())), Cancel::never());
        Box::pin(async move { answer.map(|()| yes) })
    }

    fn received(&self, report: ReceiveReport) {
        self.reports.lock().unwrap().push(report);
    }

    fn share(
        &self,
        _: String,
        _: Option<peerdrop::token::Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        Box::pin(async { Ok(vec![outgoing(b"more")]) })
    }

    fn hold_key(&self) -> Option<SecretKey> {
        Some(self.key.clone())
    }

    fn held(&self, offer: HeldOffer) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let to = self.inbox.delivery(&offer.sender, &offer.delivery_id);
        self.brought.lock().unwrap().push(offer);
        let to: Box<dyn Destination> = Box::new(to);
        let yes = Accepted::new(Box::new(Gated(to, self.gate.clone())), Cancel::never());
        let answer = self.refuses.lock().unwrap().map_or(Ok(yes), Err);
        Box::pin(async { answer })
    }

    fn connected(&self, session: Persistent) {
        self.sessions.lock().unwrap().push(session);
    }

    fn experiments(&self) -> Vec<String> {
        self.experiments.clone()
    }

    fn extension(
        &self,
        _: &str,
        kind: &str,
        _: Map<String, Value>,
    ) -> BoxFuture<Option<Map<String, Value>>> {
        self.heard.lock().unwrap().push(kind.to_owned());
        Box::pin(async { None })
    }

    fn hold(&self, request: HoldRequest) -> BoxFuture<HoldAnswer> {
        if !self.waits.load(Ordering::SeqCst) {
            return Box::pin(async { YES });
        }
        let (say, answer) = oneshot::channel();
        self.questions.lock().unwrap().push((request, say));
        Box::pin(async { answer.await.unwrap() })
    }

    fn hold_free(&self) -> Option<u64> {
        Some(self.free.load(Ordering::SeqCst))
    }
}

async fn endpoint(seed: u8) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .secret_key(key(seed))
        .alpns(vec![v2::ALPN.to_vec()])
        .bind()
        .await
        .unwrap()
}

/// One process of a device. Its records stay in `home`.
struct Device {
    seed: u8,
    home: tempfile::TempDir,
    endpoint: Endpoint,
    /// One for each connection that it made.
    dialled: Mutex<Vec<Endpoint>>,
    app: Arc<App>,
    dead: Arc<AtomicBool>,
    serving: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new(seed: u8) -> Self {
        Self::on(tempfile::tempdir().unwrap(), seed, true, None).await
    }

    async fn on(home: tempfile::TempDir, seed: u8, holding: bool, fault: Option<Fault>) -> Self {
        let store = home.path().join("state");
        Self::with_store(home, &store, seed, holding, fault).await
    }

    async fn with_store(
        home: tempfile::TempDir,
        store: &Path,
        seed: u8,
        holding: bool,
        fault: Option<Fault>,
    ) -> Self {
        let endpoint = endpoint(seed).await;
        let (state, dead, _) = mortal_state_in(store, fault, Arc::default(), Arc::default());
        let app = Arc::new(App {
            state: Arc::new(state),
            experiments: holding
                .then(|| X_PEERDROP_HOLD.into())
                .into_iter()
                .collect(),
            sessions: Mutex::default(),
            heard: Mutex::default(),
            waits: AtomicBool::new(false),
            questions: Mutex::default(),
            key: key(seed),
            inbox: Folder::open(home.path().join("inbox"), FolderOptions::default()).unwrap(),
            brought: Mutex::default(),
            refuses: Mutex::default(),
            direct: Mutex::new(Err(DeclineReason::Unauthorized)),
            gate: Gate::new(),
            free: AtomicU64::new(1 << 40),
            reports: Mutex::default(),
        });
        let serving = tokio::spawn({
            let (endpoint, app) = (endpoint.clone(), app.clone());
            async move { Server::default().accept(&endpoint, app).await }
        });
        Self {
            seed,
            home,
            endpoint,
            dialled: Mutex::default(),
            app,
            dead,
            serving,
        }
    }

    async fn close(&self) {
        let dialled = std::mem::take(&mut *self.dialled.lock().unwrap());
        for endpoint in dialled.iter().chain([&self.endpoint]) {
            endpoint.close().await;
        }
    }

    /// The same device after its process died.
    async fn restart(self, fault: Option<Fault>) -> Self {
        self.serving.abort();
        self.close().await;
        // Its tasks run on here, and would write to the same home.
        self.dead.store(true, Ordering::SeqCst);
        Self::on(self.home, self.seed, true, fault).await
    }

    fn state(&self) -> &Arc<State> {
        &self.app.state
    }

    /// Both sessions of one connection that this device makes.
    async fn meet(&self, there: &Self) -> (Persistent, Persistent) {
        let at = there.endpoint.bound_sockets()[0];
        let ours = self.meet_at(there.seed, at).await;
        until("the session on the other side", || {
            !there.app.sessions.lock().unwrap().is_empty()
        })
        .await;
        let theirs = there.app.sessions.lock().unwrap().pop().unwrap();
        (ours, theirs)
    }

    async fn meet_at(&self, seed: u8, at: std::net::SocketAddr) -> Persistent {
        let addr = EndpointAddr::new(key(seed).public()).with_ip_addr(at);
        // An endpoint also dials the address that a peer had before it restarted. Another device
        // may have that port by now, and answers with its own key. A new one knows no old address (#609).
        let from = endpoint(self.seed).await;
        let conn = from.connect(addr, v2::ALPN).await.unwrap();
        self.dialled.lock().unwrap().push(from);
        let listed: Vec<_> = self.app.experiments.iter().map(String::as_str).collect();
        let me = profile();
        let session = Session::open_with(conn, id(self.seed), Some(&me), &listed);
        session.await.unwrap().keep(self.app.clone()).unwrap()
    }

    fn pair(&self, with: u8) {
        let link = Link::new(id(with), Mode::Push);
        let name = format!("device {with}");
        self.state().import_paired(link, &name, 1).unwrap();
    }

    fn choose(&self, sender: u8, choice: Option<HolderChoice>) {
        let chosen = self
            .state()
            .choose_holders(&id(self.seed), &id(sender), choice);
        chosen.unwrap();
    }

    /// The holders that this device may use for `recipient`, with the ids.
    fn may_use(&self, recipient: u8) -> Vec<(String, Holder)> {
        let all = self.state().hold_permissions(&id(recipient)).unwrap();
        let all = all.into_iter().map(|(_, p)| (p.permission_id, p.holder));
        all.collect()
    }
}

fn choice(any: bool) -> HolderChoice {
    HolderChoice {
        holders: vec![id(HOLDER)],
        any,
        max_sealed_bytes: 1 << 30,
        ends_ms: None,
    }
}

const R: u8 = 1;
const S: u8 = 2;

#[tokio::test]
async fn a_permission_is_given_and_taken_back_whoever_connects() {
    for recipient_connects in [true, false] {
        let (r, s) = (Device::new(R).await, Device::new(S).await);
        s.pair(R);
        let (at_r, _at_s) = match recipient_connects {
            true => r.meet(&s).await,
            false => {
                let (at_s, at_r) = s.meet(&r).await;
                (at_r, at_s)
            }
        };
        // Nothing is given before the person chose.
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert!(s.may_use(R).is_empty());

        r.choose(S, Some(choice(true)));
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        let given = s.may_use(R);
        let holders: Vec<_> = given.iter().map(|(_, holder)| holder.clone()).collect();
        assert_eq!(holders, [Holder::Named(id(HOLDER)), Holder::Any]);
        // Again: the same ones.
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert_eq!(s.may_use(R), given);
        for (permission, _) in &given {
            assert!(r.state().is_permitted(permission, &id(HOLDER)).unwrap());
        }

        r.choose(S, Some(choice(false)));
        // At once for the recipient, and for the sender once it hears it.
        assert!(!r.state().is_permitted(&given[1].0, &id(7)).unwrap());
        assert_eq!(s.may_use(R), given);
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert_eq!(s.may_use(R), given[..1]);

        r.choose(S, None);
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert!(s.may_use(R).is_empty());
        // The library answers these. The app never sees one, nor sends one.
        assert!(s.app.heard.lock().unwrap().is_empty());
        let own = at_r.extension(X_PEERDROP_HOLD, Map::new()).await;
        assert!(matches!(own, Err(Error::Unsupported(_))), "{own:?}");
    }
}

#[tokio::test]
async fn a_sender_that_does_not_know_the_recipient_refuses() {
    let (r, s) = (Device::new(R).await, Device::new(S).await);
    r.choose(S, Some(choice(false)));
    let (at_r, _at_s) = r.meet(&s).await;
    assert!(!at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    assert!(s.may_use(R).is_empty());
    // Once they are paired, the next time gives it.
    s.pair(R);
    assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    assert_eq!(s.may_use(R).len(), 1);
    let other = at_r.settle_holding(r.state(), &key(7)).await;
    assert!(matches!(other, Err(Error::Unsupported(_))), "{other:?}");
}

/// A stranger may start only so much that comes to nothing (`OFFERS`).
#[tokio::test]
async fn a_stranger_that_only_takes_back_loses_its_session() {
    for known in [false, true] {
        let (r, s) = (Device::new(R).await, Device::new(S).await);
        if known {
            s.pair(R);
        }
        let there = s.endpoint.bound_sockets()[0];
        let addr = EndpointAddr::new(s.endpoint.id()).with_ip_addr(there);
        let conn = r.endpoint.connect(addr, v2::ALPN).await.unwrap();
        let (me, listed) = (profile(), [X_PEERDROP_HOLD]);
        let session = Session::open_with(conn.clone(), id(R), Some(&me), &listed);
        let _kept = session.await.unwrap().keep(r.app.clone()).unwrap();
        let ask = json!({"type": X_PEERDROP_HOLD, "op": "revoke", "permission_id": "p"});
        let mut answered = 0;
        while answered < 80 && raw(&conn, &ask).await.is_ok_and(|reply| !reply.is_empty()) {
            answered += 1;
        }
        assert_eq!(answered == 80, known, "{answered}");
    }
}

#[tokio::test]
async fn a_peer_without_the_experiment_sees_none_of_it() {
    for (at_recipient, at_sender) in [(true, false), (false, true)] {
        let home = || tempfile::tempdir().unwrap();
        let r = Device::on(home(), R, at_recipient, None).await;
        let s = Device::on(home(), S, at_sender, None).await;
        s.pair(R);
        r.choose(S, Some(choice(false)));
        let (at_r, at_s) = r.meet(&s).await;
        let settled = at_r.settle_holding(r.state(), &key(R)).await;
        assert!(matches!(settled, Err(Error::Unsupported(_))), "{settled:?}");
        assert!(s.may_use(R).is_empty());
        // The session itself is fine.
        assert!(!at_s.negotiated().has(X_PEERDROP_HOLD));
        assert!(at_r.check("unknown").await.is_ok());
    }
}

/// Gives a permission and takes it back, while one of the two dies before or
/// after one of its writes. After it is back, the same act is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn either_peer_may_die_at_every_write() {
    let mut died = 0;
    for (seed, name) in [(R, "hold-given"), (S, "hold-from-")] {
        for nth in 1..=4 {
            for after in [false, true] {
                let what = format!("{name} {nth} {after}");
                let fault = Fault {
                    key: name,
                    nth,
                    after,
                };
                died += usize::from(give_and_take_back(seed, fault, &what).await);
            }
        }
    }
    // The recipient writes its choice, the permission, the new choice and the
    // sender's word; the sender writes what it gets, and that it is gone.
    assert_eq!(died, 2 * (4 + 2));
}

async fn give_and_take_back(seed: u8, fault: Fault, what: &str) -> bool {
    let (mut r, mut s) = (Device::new(R).await, Device::new(S).await);
    s.pair(R);
    match seed {
        R => r = r.restart(Some(fault)).await,
        _ => s = s.restart(Some(fault)).await,
    }
    let mut died = false;
    for wanted in [Some(choice(false)), None] {
        let mut done = false;
        for _ in 0..3 {
            let (at_r, _at_s) = r.meet(&s).await;
            let (state, wanted) = (r.state().clone(), wanted.clone());
            // A task of its own, because a write that kills it panics.
            let act = tokio::spawn(async move {
                state.choose_holders(&id(R), &id(S), wanted).unwrap();
                at_r.settle_holding(&state, &key(R)).await
            });
            done = matches!(
                tokio::time::timeout(Duration::from_secs(2), act).await,
                Ok(Ok(Ok(true)))
            );
            // Whatever happened, the sender never has one that the recipient
            // does not know, but for one that was taken back.
            if wanted_is_on(&r) {
                for (permission, _) in s.may_use(R) {
                    let known = r.state().is_permitted(&permission, &id(HOLDER));
                    assert!(known.unwrap(), "{what}");
                }
            }
            if done {
                break;
            }
            died = true;
            (r, s) = (r.restart(None).await, s.restart(None).await);
        }
        assert!(done, "{what}");
        let left = usize::from(wanted_is_on(&r));
        assert_eq!(s.may_use(R).len(), left, "{what}");
    }
    assert!(!wanted_is_on(&r), "{what}");
    died
}

fn wanted_is_on(recipient: &Device) -> bool {
    let choice = recipient.state().holder_choice(&id(S)).unwrap();
    choice.is_some()
}

fn now_ms() -> u64 {
    let since = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap();
    since.as_millis() as u64
}

fn room(max_bytes: u64) -> HoldRoom {
    HoldRoom {
        max_bytes,
        max_placements: 10,
        strangers_max_bytes: None,
        strangers: StrangerLimits::default(),
    }
}

impl Device {
    /// Places a file of `bytes` for R at the holder.
    fn place(&self, bytes: u64) -> String {
        let ends = now_ms() + 3_600_000;
        let placed = self
            .state()
            .place_hold(&id(self.seed), &id(HOLDER), &id(R), bytes, ends);
        placed.unwrap().expect("a permission").hold_id
    }

    fn placement(&self, hold_id: &str) -> HoldPlacement {
        let mut all = self.state().hold_placements().unwrap().into_iter();
        all.find(|placement| placement.hold_id == hold_id).unwrap()
    }

    async fn questions(&self, count: usize) {
        until("the questions to the app", || {
            self.app.questions.lock().unwrap().len() == count
        })
        .await;
    }

    fn say(&self, answer: HoldAnswer) {
        let (_, say) = self.app.questions.lock().unwrap().remove(0);
        let _ = say.send(answer);
    }
}

/// S, which has a permission of R, and H, which takes 10,000 bytes.
async fn sender_and_holder() -> (Device, Device) {
    let (r, s, h) = (
        Device::new(R).await,
        Device::new(S).await,
        Device::new(HOLDER).await,
    );
    s.pair(R);
    h.pair(S);
    r.choose(S, Some(choice(false)));
    let (at_r, _at_s) = r.meet(&s).await;
    assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    h.state().open_hold_room(Some(room(10_000))).unwrap();
    (s, h)
}

fn settling(
    session: &Persistent,
    sender: &Device,
    hold_id: &str,
) -> tokio::task::JoinHandle<Result<Option<HoldPlacement>, Error>> {
    let (session, state, id) = (session.clone(), sender.state().clone(), hold_id.to_owned());
    tokio::spawn(async move { session.settle_hold(&state, &id).await })
}

fn is_reserved(placement: &HoldPlacement) -> bool {
    matches!(placement.state, HoldState::Reserved { .. })
}

fn upload_item() -> v2::hold::seal::Item {
    v2::hold::seal::Item {
        delivery_id: "delivery".into(),
        item_id: "item".into(),
        name: "private.txt".into(),
        modified_ms: None,
    }
}

#[tokio::test]
async fn a_held_file_survives_restart_until_the_sender_stops_it() {
    let (s, h) = sender_and_holder().await;
    h.state().open_hold_room(Some(room(10 << 20))).unwrap();
    h.state().set_hold_rate(None, Some(2 << 20)).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&vec![77; 8 << 20]).unwrap();
    let snapshot = v2::hold::Snapshot {
        file: &mut file,
        version: "v1",
        item: &upload_item(),
    };
    let placed = s
        .state()
        .place_hold_file(
            &id(S),
            &id(HOLDER),
            &id(R),
            &snapshot,
            now_ms() + 86_400_000,
        )
        .unwrap()
        .unwrap();
    let name = &placed.hold_id;
    let (first, _) = s.meet(&h).await;
    let cut = async {
        until("a synced prefix near halfway", || {
            h.state().hold_received(&id(S), name).unwrap().unwrap_or(0) >= 3 << 20
        })
        .await;
        h.endpoint.close().await;
    };
    let sender_key = key(S);
    let sending = first.upload_hold(
        s.state(),
        &sender_key,
        name,
        &snapshot,
        false,
        Cancel::never(),
    );
    let (interrupted, ()) = tokio::join!(sending, cut);
    assert!(!matches!(interrupted, Ok(Some(p)) if p.state == HoldState::Held));
    drop(first);
    // Unlike in a dead process, both ends work on until they see the end: H writes
    // what it paced, and S seals the rest of its segment.
    until("the last work of the first upload", || {
        [&s, &h].map(|d| Arc::strong_count(d.state())) == [1, 1]
    })
    .await;
    let h = h.restart(None).await;
    let kept = h.state().hold_received(&id(S), name).unwrap().unwrap();
    assert!((1..placed.sealed_bytes).contains(&kept));
    let (session, _) = s.meet(&h).await;
    let result = session
        .upload_hold(s.state(), &key(S), name, &snapshot, false, Cancel::never())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.state, HoldState::Held);
    assert_eq!(h.state().hold_usage().unwrap().held, 1);
    assert_eq!(
        h.state().hold_received(&id(S), name).unwrap(),
        Some(placed.sealed_bytes)
    );
    let (s, h) = (s.restart(None).await, h.restart(None).await);
    let (session, _) = s.meet(&h).await;
    let result = session.settle_hold(s.state(), name).await.unwrap().unwrap();
    assert_eq!(result.state, HoldState::Held);
    assert!(s.state().stop_hold(name).unwrap());
    let result = session.settle_hold(s.state(), name).await.unwrap().unwrap();
    assert_eq!(result.state, HoldState::Gone);
    assert_eq!(h.state().hold_usage().unwrap().bytes, 0);
}

const STORE: &str = "PEERDROP_TEST_HOLDER_STORE";

/// A holder that runs as a program of its own, on a store that others have too.
struct Program {
    child: Child,
    at: std::net::SocketAddr,
}

impl Program {
    fn start(store: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "another_holder", "--nocapture"])
            .env(STORE, store)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let at = lines.find_map(|line| Some(line.unwrap().split_once("holder at ")?.1.parse()));
        let at = at.expect("it says where it is").unwrap();
        Self { child, at }
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What [`Program`] runs, until it is killed. Alone it does nothing.
#[tokio::test]
async fn another_holder() {
    let Ok(store) = std::env::var(STORE) else {
        return;
    };
    // The parent cleans up even when this process is killed.
    let home = tempfile::tempdir_in(&store).unwrap();
    let h = Device::with_store(home, store.as_ref(), HOLDER, true, None).await;
    h.state().set_hold_rate(None, Some(2 << 20)).unwrap();
    println!("holder at {}", h.endpoint.bound_sockets()[0]);
    // If the test that started it is gone, so is this one soon.
    tokio::time::sleep(Duration::from_secs(120)).await;
}

/// Two programs share the store of one holder (#557). While one receives an
/// upload, the other refuses it. When the first is killed, the other goes on.
#[tokio::test(flavor = "multi_thread")]
async fn two_programs_on_one_store_take_turns_at_an_upload() {
    let bytes = content(8 << 20);
    let (r, s, h) = three().await;
    h.serving.abort();
    h.endpoint.close().await;
    h.dead.store(true, Ordering::SeqCst);
    let home = h.home;
    let store = home.path().join("state");
    // Opened twice: clones share the place where they read.
    let source = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(source.path(), &bytes).unwrap();
    let (file, same) = (source.reopen().unwrap(), source.reopen().unwrap());
    let placed = place(&s, &file);
    let name = placed.hold_id.clone();
    let received = || {
        let state = State::new(Files::open(&store).unwrap());
        state.hold_received(&id(S), &name).unwrap().unwrap_or(0)
    };
    let (mut one, two) = tokio::task::block_in_place(|| {
        let start = || Program::start(&store);
        (start(), start())
    });

    let at_one = s.meet_at(HOLDER, one.at).await;
    let first = async {
        let end = hand_over(&at_one, &s, &name, &file).await;
        panic!("it noticed the kill too soon, or none came: {end:?}")
    };
    let second = async {
        until("a part of the upload", || received() >= 2 << 20).await;
        // The sender starts again with what it has on disk, and reaches the other one.
        let again = tempfile::tempdir().unwrap();
        std::fs::create_dir(again.path().join("state")).unwrap();
        for file in std::fs::read_dir(s.home.path().join("state")).unwrap() {
            let file = file.unwrap();
            if file.file_type().unwrap().is_file() {
                let to = again.path().join("state").join(file.file_name());
                std::fs::copy(file.path(), to).unwrap();
            }
        }
        let again = Device::on(again, S, true, None).await;
        let at_two = again.meet_at(HOLDER, two.at).await;
        let refused = hand_over(&at_two, &again, &name, &same).await;
        assert!(
            matches!(refused, Err(Error::Declined(DeclineReason::Busy))),
            "{refused:?}"
        );
        let before = received();
        assert!((2 << 20..placed.sealed_bytes).contains(&before));
        one.kill();
        // At once: the system let go of the lock.
        let held = hand_over(&at_two, &again, &name, &same).await;
        assert_eq!(held.unwrap().unwrap().state, HoldState::Held);
    };
    // The first one would wait for a holder that is silent.
    tokio::select!(() = first => {}, () = second => {});
    assert_eq!(received(), placed.sealed_bytes, "it began again");
    drop(two);

    let h = Device::on(home, HOLDER, true, None).await;
    assert_eq!(h.deliver(&r, &name).await.unwrap(), Some(Outcome::Saved));
    assert_eq!(r.inbox(), [("private.txt".into(), bytes)]);
    assert_eq!(h.private_files(), 0);
}

/// By its id a paired device is found with experiments too, and an unpaired one
/// is not asked at all.
#[tokio::test]
async fn a_paired_peer_is_reached_with_experiments() {
    let (s, h) = (Device::new(S).await, Device::new(HOLDER).await);
    let mut link = Link::new(id(HOLDER), Mode::Push);
    link.addrs = h.endpoint.bound_sockets();
    s.state().import_paired(link, "holder", 1).unwrap();
    h.pair(S);
    let node = routed(Some([S; 32]), RoutePolicy::DirectOnly).await;
    let (holder, me) = (id(HOLDER), profile());
    for lists in [&[X_PEERDROP_HOLD][..], &[]] {
        let session = node.connect_paired_with(s.state(), &holder, SOON, Some(&me), lists);
        let session = session.await.unwrap();
        let both = session.negotiated().has(X_PEERDROP_HOLD);
        assert_eq!(both, !lists.is_empty());
        session.close();
    }
    assert!(s.state().unpair(&holder).unwrap());
    let refused = node.connect_paired_with(s.state(), &holder, SOON, Some(&me), &[]);
    assert!(matches!(refused.await, Err(Error::Invalid(_))));
}

/// What an app gives as [`Host::hold_free`], also before the first upload.
#[test]
fn free_space_is_that_of_the_folder_for_held_files() {
    let home = tempfile::tempdir().unwrap();
    let state = State::new(Files::open(home.path().join("state")).unwrap());
    assert!(state.hold_free().unwrap() > 0);
    assert_eq!(State::new(Memory::default()).hold_free(), None);
}

/// §5.2, step 2: the holder has only a relay to S, which may carry control but
/// no file. It declines before anything is on disk, and the room stays reserved.
#[tokio::test]
async fn an_upload_without_an_allowed_path_leaves_the_reservation_as_it_was() {
    let (s, h) = sender_and_holder().await;
    let node = routed(Some([S; 32]), RoutePolicy::DirectOnly).await;
    let mut link = Link::new(id(HOLDER), Mode::Push);
    link.addrs = h.endpoint.bound_sockets();
    let session = node
        .connect_v2_with(&link, SOON, Some(&profile()), &[X_PEERDROP_HOLD])
        .await
        .unwrap()
        .keep(s.app.clone())
        .unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[77; 2048]).unwrap();
    let snapshot = v2::hold::Snapshot {
        file: &mut file,
        version: "v1",
        item: &upload_item(),
    };
    let ends = now_ms() + 3_600_000;
    let placed = s
        .state()
        .place_hold_file(&id(S), &id(HOLDER), &id(R), &snapshot, ends)
        .unwrap()
        .unwrap();
    let sender_key = key(S);
    let upload = || {
        session.upload_hold(
            s.state(),
            &sender_key,
            &placed.hold_id,
            &snapshot,
            false,
            Cancel::never(),
        )
    };

    let sender = s.endpoint.id();
    v2::see_paths_as(sender, Some(PathKind::PublicRelay));
    let refused = upload().await;
    v2::see_paths_as(sender, None);
    assert!(
        matches!(refused, Err(Error::Declined(DeclineReason::RoutePolicy))),
        "{refused:?}"
    );
    let usage = h.state().hold_usage().unwrap();
    assert_eq!((usage.placements, usage.held), (1, 0));
    assert_eq!(usage.bytes, placed.sealed_bytes);
    let private = h.home.path().join("state/uploads");
    assert!(!private.exists());
    assert!(is_reserved(&s.placement(&placed.hold_id)));
    assert_eq!(upload().await.unwrap().unwrap().state, HoldState::Held);
    assert!(private.exists());
}

#[tokio::test]
async fn a_sender_asks_for_room_looks_and_stops_also_after_restarts() {
    let (mut s, mut h) = sender_and_holder().await;
    let hold_id = s.place(6000);
    let (at_s, _at_h) = s.meet(&h).await;
    let first = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    let first = first.unwrap();
    assert!(is_reserved(&first), "{first:?}");
    let usage = h.state().hold_usage().unwrap();
    assert_eq!((usage.placements, usage.bytes), (1, 6000));

    (s, h) = (s.restart(None).await, h.restart(None).await);
    assert_eq!(s.placement(&hold_id).state, first.state);
    let (at_s, _at_h) = s.meet(&h).await;
    let again = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert_eq!(again.unwrap().state, first.state);
    let full = s.place(6000);
    let said = at_s.settle_hold(s.state(), &full).await.unwrap().unwrap();
    assert_eq!(said.state, HoldState::Full);

    assert!(s.state().stop_hold(&hold_id).unwrap());
    s = s.restart(None).await;
    assert_eq!(s.placement(&hold_id).state, HoldState::Stopping);
    let (at_s, _at_h) = s.meet(&h).await;
    let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert_eq!(said.unwrap().state, HoldState::Gone);
    assert!(!s.state().stop_hold(&hold_id).unwrap());
    // The same request that was full before.
    let said = at_s.settle_hold(s.state(), &full).await.unwrap().unwrap();
    assert!(is_reserved(&said));
    // No permission is for this holder, and H holds nothing for others.
    let ends = now_ms() + 1000;
    let other = s.state().place_hold(&id(S), &id(7), &id(R), 1, ends);
    assert_eq!(other.unwrap(), None);
    h.state().open_hold_room(None).unwrap();
    let denied = s.place(1);
    let said = at_s.settle_hold(s.state(), &denied).await.unwrap();
    assert_eq!(said.unwrap().state, HoldState::Denied);
}

/// The app sees room for either, and says yes to both.
#[tokio::test]
async fn of_two_requests_at_once_the_last_room_goes_to_one() {
    let (s, h) = sender_and_holder().await;
    h.app.waits.store(true, Ordering::SeqCst);
    let (at_s, _at_h) = s.meet(&h).await;
    let ids = [s.place(6000), s.place(6000)];
    let asked = ids.each_ref().map(|id| settling(&at_s, &s, id));
    h.questions(2).await;
    for (request, _) in &*h.app.questions.lock().unwrap() {
        assert_eq!((request.all.bytes, request.known), (0, true));
    }
    h.say(YES);
    h.say(YES);
    let mut states = Vec::new();
    for asked in asked {
        states.push(asked.await.unwrap().unwrap().unwrap());
    }
    assert_eq!(states.iter().filter(|p| is_reserved(p)).count(), 1);
    let full = states.iter().filter(|p| p.state == HoldState::Full);
    assert_eq!(full.count(), 1);
    assert_eq!(h.state().hold_usage().unwrap().bytes, 6000);
}

/// Ten seconds are enough for a person to turn it off.
#[tokio::test]
async fn a_yes_counts_for_nothing_once_the_person_turned_it_off() {
    let acts: [fn(&State); 3] = [
        |holder| holder.open_hold_room(None).unwrap(),
        |holder| assert!(holder.unpair(&id(S)).unwrap()),
        // Smaller than what the app was asked about.
        |holder| holder.open_hold_room(Some(room(99))).unwrap(),
    ];
    let wanted = [HoldState::Denied, HoldState::Denied, HoldState::Full];
    for (act, wanted) in acts.into_iter().zip(wanted) {
        let (s, h) = sender_and_holder().await;
        h.app.waits.store(true, Ordering::SeqCst);
        let (at_s, _at_h) = s.meet(&h).await;
        let asked = settling(&at_s, &s, &s.place(100));
        h.questions(1).await;
        act(h.state());
        h.say(YES);
        assert_eq!(asked.await.unwrap().unwrap().unwrap().state, wanted);
        assert_eq!(h.state().hold_usage().unwrap().placements, 0);
    }
}

#[tokio::test]
async fn an_app_that_says_nothing_reserves_nothing() {
    let (s, h) = sender_and_holder().await;
    h.app.waits.store(true, Ordering::SeqCst);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = s.place(100);
    let start = std::time::Instant::now();
    assert_eq!(at_s.settle_hold(s.state(), &hold_id).await.unwrap(), None);
    // At once when the holder gives up, and not after the sender's own 30 s.
    let waited = start.elapsed().as_secs();
    assert!((9..20).contains(&waited), "{waited}");
    assert_eq!(s.placement(&hold_id).state, HoldState::Reserving);
    // Its answer comes too late.
    assert!(h.app.questions.lock().unwrap().remove(0).1.is_closed());
    assert_eq!(h.state().hold_usage().unwrap().placements, 0);
}

#[tokio::test]
async fn a_stop_that_overtakes_its_request_wins() {
    let (s, h) = sender_and_holder().await;
    h.app.waits.store(true, Ordering::SeqCst);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = s.place(100);
    let asked = settling(&at_s, &s, &hold_id);
    h.questions(1).await;
    assert!(s.state().stop_hold(&hold_id).unwrap());
    let stopped = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert_eq!(stopped.unwrap().state, HoldState::Gone);
    h.say(YES);
    // It hears `reserved`, and stops it again by itself.
    let said = asked.await.unwrap().unwrap().unwrap();
    assert_eq!(said.state, HoldState::Gone);
    assert_eq!(h.state().hold_usage().unwrap().placements, 0);
}

#[tokio::test]
async fn a_sender_stops_what_its_recipient_took_back() {
    let (s, h) = sender_and_holder().await;
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = s.place(100);
    let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert!(is_reserved(&said.unwrap()));
    s.state().unpair(&id(R)).unwrap();
    let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert_eq!(said.unwrap().state, HoldState::Gone);
    assert_eq!(h.state().hold_usage().unwrap().placements, 0);
    // Of another holder, or of none.
    let other = at_s.settle_hold(s.state(), "other").await;
    assert!(matches!(other, Err(Error::Unsupported(_))), "{other:?}");
}

/// Asks for room and stops, while one of the two dies before or after one of its
/// writes. After it is back, the same is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn either_peer_may_die_at_every_write_about_room() {
    let mut died = 0;
    for (seed, name, writes) in [(S, "hold-sent", 3), (HOLDER, "hold-room", 2)] {
        for nth in 1..=writes {
            for after in [false, true] {
                let what = format!("{name} {nth} {after}");
                let (mut s, mut h) = sender_and_holder().await;
                let hold_id = s.place(100);
                let fault = Fault {
                    key: name,
                    nth,
                    after,
                };
                match seed {
                    S => s = s.restart(Some(fault)).await,
                    _ => h = h.restart(Some(fault)).await,
                }
                let mut was_reserved = None;
                for stop in [false, true] {
                    let mut done = false;
                    for _ in 0..3 {
                        let (at_s, _at_h) = s.meet(&h).await;
                        let (state, id) = (s.state().clone(), hold_id.clone());
                        // A task of its own, because a write that kills it panics.
                        let act = tokio::spawn(async move {
                            if stop {
                                state.stop_hold(&id).unwrap();
                            }
                            at_s.settle_hold(&state, &id).await
                        });
                        let act = tokio::time::timeout(Duration::from_secs(2), act).await;
                        done = matches!(act, Ok(Ok(Ok(Some(_)))));
                        if done {
                            break;
                        }
                        died += 1;
                        (s, h) = (s.restart(None).await, h.restart(None).await);
                    }
                    assert!(done, "{what}");
                    let placements = h.state().hold_usage().unwrap().placements;
                    assert_eq!(placements, usize::from(!stop), "{what}");
                    let state = s.placement(&hold_id).state;
                    match stop {
                        false => was_reserved = Some(state),
                        true => assert_eq!(state, HoldState::Gone, "{what}"),
                    }
                }
                let reserved = matches!(was_reserved, Some(HoldState::Reserved { .. }));
                assert!(reserved, "{what}");
            }
        }
    }
    // The sender writes the reply, the stop and its confirmation; the holder
    // writes the reservation and its end.
    assert_eq!(died, 2 * (3 + 2));
}

impl Device {
    /// The name and bytes of each file that arrived here.
    fn inbox(&self) -> Vec<(String, Vec<u8>)> {
        let files = std::fs::read_dir(self.home.path().join("inbox")).unwrap();
        let files = files.map(|file| file.unwrap().path());
        let files = files.filter(|path| path.is_file());
        let mut files: Vec<_> = files
            .map(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, std::fs::read(path).unwrap())
            })
            .collect();
        files.sort();
        files
    }

    /// Where files are that did not arrive whole.
    fn partials(&self) -> std::path::PathBuf {
        self.home.path().join("inbox/.peerdrop-partial")
    }

    /// Brings R what this holder has, over a new session.
    async fn deliver(&self, r: &Self, hold_id: &str) -> Result<Option<Outcome>, Error> {
        let (at_h, _at_r) = self.meet(r).await;
        at_h.deliver_hold(self.state(), &id(S), hold_id).await
    }

    fn held(&self) -> usize {
        self.state().hold_usage().unwrap().held
    }

    fn private_files(&self) -> usize {
        std::fs::read_dir(self.home.path().join("state/uploads")).map_or(0, Iterator::count)
    }

    async fn settle(&self, holder: &Self, hold_id: &str) -> HoldState {
        let (at_s, _at_h) = self.meet(holder).await;
        let said = at_s.settle_hold(self.state(), hold_id).await.unwrap();
        said.unwrap().state
    }
}

/// R, S and H, which holds these `bytes` of S for R.
async fn a_held_file(bytes: &[u8]) -> (Device, Device, Device, String) {
    a_file_at_the_holder(bytes, false).await
}

async fn a_file_at_the_holder(bytes: &[u8], standby: bool) -> (Device, Device, Device, String) {
    let (r, s, h) = three().await;
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &id(R), bytes, standby).await;
    (r, s, h, hold_id)
}

/// R, S and H, which S may use.
async fn three() -> (Device, Device, Device) {
    let (r, s, h) = (
        Device::new(R).await,
        Device::new(S).await,
        Device::new(HOLDER).await,
    );
    s.pair(R);
    r.pair(S);
    h.pair(S);
    r.choose(S, Some(choice(false)));
    let (at_r, _at_s) = r.meet(&s).await;
    assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    h.state().open_hold_room(Some(room(1 << 30))).unwrap();
    (r, s, h)
}

async fn place_file(s: &Device, h: &Device, bytes: &[u8]) -> String {
    let (at_s, _at_h) = s.meet(h).await;
    place_over(&at_s, s, &id(h.seed), &id(R), bytes, false).await
}

/// S leaves a file for `recipient` with `holder`, over their session.
async fn place_over(
    at_s: &Persistent,
    s: &Device,
    holder: &str,
    recipient: &str,
    bytes: &[u8],
    standby: bool,
) -> String {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(bytes).unwrap();
    let snapshot = v2::hold::Snapshot {
        file: &mut file,
        version: "v1",
        item: &upload_item(),
    };
    let ends = now_ms() + 86_400_000;
    let placed = s
        .state()
        .place_hold_file(&id(S), holder, recipient, &snapshot, ends)
        .unwrap()
        .unwrap();
    let held = at_s
        .upload_hold(
            s.state(),
            &key(S),
            &placed.hold_id,
            &snapshot,
            standby,
            Cancel::never(),
        )
        .await
        .unwrap()
        .unwrap();
    let wanted = match standby {
        true => HoldState::Standby,
        false => HoldState::Held,
    };
    assert_eq!(held.state, wanted);
    placed.hold_id
}

/// Bytes that differ from segment to segment.
fn content(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i / 1000) as u8 ^ (i >> 20) as u8)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recipient_gets_a_file_while_its_sender_is_away() {
    for len in [0, (2 << 20) + 5] {
        let bytes = content(len);
        let (r, s, h, hold_id) = a_held_file(&bytes).await;
        s.serving.abort();
        s.close().await;
        let (r, h) = (r.restart(None).await, h.restart(None).await);
        assert_eq!(
            h.state().held_for(&id(R)).unwrap(),
            [(id(S), hold_id.clone())]
        );
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
        assert_eq!(r.inbox(), [("private.txt".into(), bytes)]);
        {
            let brought = r.app.brought.lock().unwrap();
            let [offer] = brought.as_slice() else {
                panic!("asked once")
            };
            assert_eq!((&offer.sender, &offer.holder), (&id(S), &id(HOLDER)));
            assert_eq!(offer.item.size, Some(len as u64));
            assert!(!offer.accepted_before);
            let reports = r.app.reports.lock().unwrap();
            assert_eq!((&reports[0].peer, reports.len()), (&id(S), 1));
            assert!(reports[0].arrived());
        }
        // The holder has nothing left, and nothing to bring.
        assert_eq!((h.held(), h.private_files()), (0, 0));
        let again = h.deliver(&r, &hold_id).await;
        assert!(matches!(again, Err(Error::Unsupported(_))), "{again:?}");

        // The sender is back, and hears it from either of them after restarts.
        let (h, r) = (h.restart(None).await, r.restart(None).await);
        let s = Device::on(s.home, S, true, None).await;
        let (at_s, _at_r) = s.meet(&r).await;
        let said = at_s.hold_result(s.state(), &hold_id).await.unwrap();
        let said = said.unwrap();
        assert_eq!(said.state, HoldState::Saved);
        assert!(said.result.is_some());
        assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
        let straight = at_s.check("delivery").await.unwrap();
        assert!(format!("{straight:?}").contains("Saved"), "{straight:?}");
        assert!(!s.state().stop_hold(&hold_id).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_no_is_signed_and_a_not_now_is_not() {
    let (r, s, h, hold_id) = a_held_file(b"secret").await;
    for reason in [DeclineReason::Busy, DeclineReason::Unauthorized] {
        *r.app.refuses.lock().unwrap() = Some(reason);
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), None);
        assert_eq!(h.held(), 1);
        let (at_s, _at_r) = s.meet(&r).await;
        let none = at_s.hold_result(s.state(), &hold_id).await.unwrap();
        assert_eq!(none, None);
        assert_eq!(s.placement(&hold_id).state, HoldState::Held);
    }
    *r.app.refuses.lock().unwrap() = Some(DeclineReason::UserDeclined);
    let declined = h.deliver(&r, &hold_id).await.unwrap();
    assert_eq!(declined, Some(Outcome::Declined));
    assert_eq!((h.held(), h.private_files()), (0, 0));
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Declined);
    assert!(r.inbox().is_empty());

    // Three files in a day, and the next one waits, also after a restart.
    for name in ["second", "third"] {
        let next = place_named(&s, &h, name).await;
        let declined = h.deliver(&r, &next).await.unwrap();
        assert_eq!(declined, Some(Outcome::Declined));
    }
    let next = place_named(&s, &h, "fourth").await;
    let r = r.restart(None).await;
    assert_eq!(h.deliver(&r, &next).await.unwrap(), None);
    assert!(r.app.brought.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recipient_that_took_its_permission_back_says_so() {
    let (r, s, h, hold_id) = a_held_file(b"secret").await;
    // The person knows this holder, so it hears why.
    r.pair(HOLDER);
    r.choose(S, None);
    let said = h.deliver(&r, &hold_id).await.unwrap();
    assert_eq!(said, Some(Outcome::Withdrawn));
    assert_eq!(h.held(), 0);
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Withdrawn);
    assert!(r.app.brought.lock().unwrap().is_empty());
}

/// The connection ends in the middle. The next attempt brings only the rest, from
/// the first segment that is not as it was written.
#[tokio::test(flavor = "multi_thread")]
async fn a_pick_up_goes_on_after_the_recipient_was_restarted() {
    let bytes = content((9 << 20) + 77);
    for damaged in [false, true] {
        let (r, s, h, hold_id) = a_held_file(&bytes).await;
        let second = place_file(&s, &h, &bytes).await;
        r.app.gate.most.store(5 << 20, Ordering::SeqCst);
        let cut = async {
            r.app.gate.reached().await;
            r.endpoint.close().await;
            r.app.gate.open.send_replace(true);
        };
        let (first, ()) = tokio::join!(h.deliver(&r, &hold_id), cut);
        assert!(!matches!(first, Ok(Some(_))), "{first:?}");
        until("the end of the first attempt", || {
            r.app.reports.lock().unwrap().len() == 1 && Arc::strong_count(r.state()) == 1
        })
        .await;
        assert!(r.inbox().is_empty());
        assert_eq!(h.held(), 2);
        if damaged {
            flip(&r.partials(), (2 << 20) + 9);
        }
        let r = r.restart(None).await;
        // The person said yes to this file, whichever copy of it comes next.
        *r.app.refuses.lock().unwrap() = Some(DeclineReason::Busy);
        assert_eq!(h.deliver(&r, &second).await.unwrap(), None);
        *r.app.refuses.lock().unwrap() = None;
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
        assert_eq!(r.inbox(), [("private.txt".into(), bytes.clone())]);
        let came = r.app.gate.seen.load(Ordering::SeqCst);
        let kept = bytes.len() as u64 - came;
        match damaged {
            true => assert_eq!(kept, 2 << 20),
            false => assert!(kept >= 4 << 20, "{kept}"),
        }
        let brought = r.app.brought.lock().unwrap();
        let before: Vec<_> = brought.iter().map(|offer| offer.accepted_before).collect();
        assert_eq!(before, [true, true]);
    }
}

/// Changes one byte of the only partial file below `path`.
fn flip(path: &Path, at: usize) {
    for entry in std::fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            flip(&path, at);
        } else {
            let mut bytes = std::fs::read(&path).unwrap();
            bytes[at] ^= 1;
            std::fs::write(&path, bytes).unwrap();
        }
    }
}

/// Whoever ends it in the middle, nothing of the file stays with the recipient.
#[tokio::test(flavor = "multi_thread")]
async fn a_pick_up_that_is_ended_in_the_middle_leaves_nothing() {
    for ended_by in ["recipient", "sender", "holder"] {
        let (r, s, h, hold_id) = a_held_file(&content(4 << 20)).await;
        r.app.gate.most.store(2 << 20, Ordering::SeqCst);
        let end = async {
            r.app.gate.reached().await;
            assert!(walk(&r.partials()) > 0, "{ended_by}");
            match ended_by {
                "recipient" => r.choose(S, None),
                "holder" => assert!(h.state().drop_hold(&id(S), &hold_id).unwrap()),
                _ => {
                    assert!(s.state().stop_hold(&hold_id).unwrap());
                    let (at_s, _at_h) = s.meet(&h).await;
                    let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
                    // The recipient has the last word.
                    assert_eq!(said, None);
                    assert_eq!(s.placement(&hold_id).state, HoldState::Stopping);
                }
            }
            r.app.gate.open.send_replace(true);
        };
        let (said, ()) = tokio::join!(h.deliver(&r, &hold_id), end);
        assert!(r.inbox().is_empty(), "{ended_by}");
        assert_eq!(walk(&r.partials()), 0, "{ended_by}");
        let (said, state) = (said.unwrap(), s.settle(&h, &hold_id).await);
        match ended_by {
            // It is no longer let in, so it hears nothing.
            "recipient" => assert_eq!((said, state), (None, HoldState::Held)),
            _ => {
                assert_eq!((said, state), (None, HoldState::Gone), "{ended_by}");
                assert_eq!((h.held(), h.private_files()), (0, 0), "{ended_by}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_that_fills_up_during_a_pick_up_leaves_the_file_to_the_holder() {
    let bytes = content(4 << 20);
    let (r, s, h, hold_id) = a_held_file(&bytes).await;
    r.app.gate.most.store(2 << 20, Ordering::SeqCst);
    r.app.gate.full.store(true, Ordering::SeqCst);
    assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), None);
    assert!(r.app.gate.seen.load(Ordering::SeqCst) >= 2 << 20);
    assert!(r.inbox().is_empty());
    assert_eq!(h.held(), 1);
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Held);
    r.app.gate.most.store(u64::MAX, Ordering::SeqCst);
    assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
}

/// By its limits when it is asked for room, and by its disk when the upload starts.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_holder_says_so_before_the_source_is_read() {
    let (s, h) = sender_and_holder().await;
    let source = tempfile::NamedTempFile::new().unwrap();
    source.as_file().write_all(&[7; 6000]).unwrap();
    let no_reader = std::fs::File::options();
    let no_reader = { no_reader }.write(true).open(source.path()).unwrap();
    let [first, second] = [(); 2].map(|()| place(&s, source.as_file()).hold_id);
    let (at_s, _at_h) = s.meet(&h).await;
    let said = at_s.settle_hold(s.state(), &first).await.unwrap();
    assert!(is_reserved(&said.unwrap()));
    let said = hand_over(&at_s, &s, &second, &no_reader).await;
    assert_eq!(said.unwrap().unwrap().state, HoldState::Full);

    h.app.free.store(0, Ordering::SeqCst);
    let said = hand_over(&at_s, &s, &first, &no_reader).await;
    let full = matches!(said, Err(Error::Declined(DeclineReason::StorageFull)));
    assert!(full, "{said:?}");
    assert!(is_reserved(&s.placement(&first)));
    h.app.free.store(1 << 40, Ordering::SeqCst);
    let said = hand_over(&at_s, &s, &first, source.as_file()).await;
    assert_eq!(said.unwrap().unwrap().state, HoldState::Held);

    // And a source that can't be read ends the placement, so nothing is mixed.
    assert!(s.state().stop_hold(&first).unwrap());
    assert_eq!(s.settle(&h, &first).await, HoldState::Gone);
    let said = hand_over(&at_s, &s, &second, &no_reader).await;
    assert!(!matches!(said, Ok(Some(_))), "{said:?}");
    assert_eq!(s.placement(&second).state, HoldState::Stopping);
    assert_eq!(s.settle(&h, &second).await, HoldState::Gone);
    assert_eq!(h.private_files(), 0);
}

/// The sender stops it when the recipient already has the file.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_wins_over_a_stop() {
    let (r, s, h, hold_id) = a_held_file(b"secret").await;
    r.app.gate.named.store(true, Ordering::SeqCst);
    let stop = async {
        r.app.gate.reached().await;
        assert!(s.state().stop_hold(&hold_id).unwrap());
        let (at_s, _at_h) = s.meet(&h).await;
        let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
        assert_eq!(said, None);
        r.app.gate.open.send_replace(true);
    };
    let (said, ()) = tokio::join!(h.deliver(&r, &hold_id), stop);
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
    assert_eq!((h.held(), h.private_files()), (0, 0));
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
}

/// Two copies of one item, as after a sender that tried a second holder.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_copy_of_a_saved_file_brings_no_bytes() {
    let (r, s, h, first) = a_held_file(b"secret").await;
    let second = place_file(&s, &h, b"secret").await;
    let other = place_file(&s, &h, b"others").await;
    assert_eq!(h.deliver(&r, &first).await.unwrap(), Some(Outcome::Saved));
    let came = r.app.gate.seen.load(Ordering::SeqCst);
    assert_eq!(h.deliver(&r, &second).await.unwrap(), Some(Outcome::Saved));
    // The same ids with other bytes are no item that this record knows.
    assert_eq!(h.deliver(&r, &other).await.unwrap(), None);
    assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
    assert_eq!(r.app.brought.lock().unwrap().len(), 1);
    assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
    assert_eq!(s.settle(&h, &second).await, HoldState::Saved);
    assert_eq!(s.settle(&h, &other).await, HoldState::Held);
}

/// One of the two dies before or after each write of a pick-up. In the end the
/// recipient has the file once, and everyone knows.
#[tokio::test(flavor = "multi_thread")]
async fn either_peer_may_die_at_every_write_of_a_pick_up() {
    let mut cases = tokio::task::JoinSet::new();
    let writes = [
        (R, "hold-accepted-", 2),
        (R, "hold-parts-", 2),
        (R, "got-", 2),
        (R, "will-", 2),
        (HOLDER, "hold-room", 2),
    ];
    for (seed, key, writes) in writes {
        for nth in 1..=writes {
            for after in [false, true] {
                // More of them starve each other where there are few cores.
                if cases.len() == 8 {
                    cases.join_next().await.unwrap().unwrap();
                }
                cases.spawn(die_in_a_pick_up(seed, Fault { key, nth, after }));
            }
        }
    }
    while let Some(case) = cases.join_next().await {
        case.unwrap();
    }
}

async fn die_in_a_pick_up(seed: u8, fault: Fault) {
    let what = format!("{} {} {}", fault.key, fault.nth, fault.after);
    let bytes = content((1 << 20) + 5);
    let (mut r, s, mut h, hold_id) = a_held_file(&bytes).await;
    match seed {
        R => r = r.restart(Some(fault)).await,
        _ => h = h.restart(Some(fault)).await,
    }
    let (at_h, _at_r) = h.meet(&r).await;
    let (state, id_there) = (h.state().clone(), hold_id.clone());
    // A task of its own, because a write that kills it panics.
    let act = tokio::spawn(async move { at_h.deliver_hold(&state, &id(S), &id_there).await });
    let dies = if seed == R { &r } else { &h };
    // Several cases run at once, so a slow machine needs a while to get there.
    until(&format!("the death at {what}"), || {
        dies.dead.load(Ordering::SeqCst)
    })
    .await;
    // The other one may not hear of it.
    let _ = tokio::time::timeout(Duration::from_secs(3), act).await;
    let (r, h) = (r.restart(None).await, h.restart(None).await);
    let mut held = h.state().held_for(&id(R)).unwrap().len();
    if held == 1 {
        let said = h.deliver(&r, &hold_id).await;
        assert!(matches!(said, Ok(Some(Outcome::Saved))), "{what}: {said:?}");
        held = h.held();
    }
    assert_eq!((held, h.private_files()), (0, 0), "{what}");
    assert!(r.inbox() == [("private.txt".into(), bytes)], "{what}");
    assert_eq!(walk(&r.partials()), 0, "{what}");
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved, "{what}");
}

fn outgoing(bytes: &[u8]) -> Outgoing {
    let (bytes, named) = (Bytes::copy_from_slice(bytes), upload_item());
    let item = Item {
        id: named.item_id,
        path: Some(named.name),
        kind: ItemKind::File,
        size: Some(bytes.len() as u64),
        ..Default::default()
    };
    let source = Source::new(move || {
        let reader = std::io::Cursor::new(bytes.clone());
        Box::pin(async { Ok(Box::pin(reader) as SourceReader) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

async fn send_over(at_s: &Persistent, bytes: &[u8]) -> SendReport {
    let options = SendOptions {
        delivery_id: Some(upload_item().delivery_id),
        ..Default::default()
    };
    let sent = at_s.send(vec![outgoing(bytes)], None, options);
    sent.await.unwrap()
}

/// Direct first (§11.11): S offers the file to R itself while H has its copy on standby.
impl Device {
    async fn send_direct(&self, r: &Self, bytes: &[u8]) -> SendReport {
        let (at_s, _at_r) = self.meet(r).await;
        send_over(&at_s, bytes).await
    }

    fn answers_direct(&self, answer: Result<(), DeclineReason>) {
        *self.app.direct.lock().unwrap() = answer;
    }

    async fn commit(&self, holder: &Self, hold_id: &str, standby: bool) -> HoldState {
        let (at_s, _at_h) = self.meet(holder).await;
        let said = at_s.commit_hold(self.state(), hold_id, standby).await;
        said.unwrap().unwrap().state
    }
}

/// Moves on the elapsed time that everything here counts.
async fn elapse(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn a_copy_on_standby_waits_as_long_as_the_sender_renews_it() {
    let (r, s, h, hold_id) = a_file_at_the_holder(b"secret", true).await;
    // Real time goes on as well, so no step comes close to 60 seconds.
    for _ in 0..3 {
        elapse(40).await;
        assert_eq!(s.commit(&h, &hold_id, true).await, HoldState::Standby);
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), None);
        assert!(h.state().held_for(&id(R)).unwrap().is_empty());
    }
    // Longer than the 64 operations without a result that a session may have.
    let (at_s, _at_h) = s.meet(&h).await;
    for _ in 0..70 {
        let said = at_s.commit_hold(s.state(), &hold_id, true).await;
        assert_eq!(said.unwrap().unwrap().state, HoldState::Standby);
    }
    // Only a renewal is free. Anything else still ends the session.
    let mut asked = 0;
    while let Ok(Some(said)) = at_s.settle_hold(s.state(), &hold_id).await {
        assert_eq!(said.state, HoldState::Standby);
        asked += 1;
        assert!(asked <= 64);
    }
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Standby);
    // After a restart the holder counts from the start.
    elapse(40).await;
    let (s, h) = (s.restart(None).await, h.restart(None).await);
    for seconds in [0, 40] {
        elapse(seconds).await;
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), None);
    }
    elapse(20).await;
    assert_eq!(h.state().held_for(&id(R)).unwrap().len(), 1);
    // There is no way back.
    assert_eq!(s.commit(&h, &hold_id, true).await, HoldState::Held);
    assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
}

/// Also when the holder never hears the `stop`.
#[tokio::test]
async fn a_file_that_arrived_directly_is_not_saved_again() {
    for stop_arrives in [true, false] {
        let (r, s, h, hold_id) = a_file_at_the_holder(b"secret", true).await;
        r.answers_direct(Ok(()));
        assert!(s.send_direct(&r, b"secret").await.arrived());
        assert!(s.state().stop_hold(&hold_id).unwrap());
        if stop_arrives {
            assert_eq!(s.settle(&h, &hold_id).await, HoldState::Gone);
        } else {
            let came = r.app.gate.seen.load(Ordering::SeqCst);
            elapse(60).await;
            assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
            assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
            assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
        }
        assert_eq!((h.held(), h.private_files()), (0, 0));
        assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
        assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
    }
}

#[tokio::test]
async fn a_direct_offer_that_fails_leaves_it_to_the_holder_and_a_no_ends_both() {
    for reason in [DeclineReason::Busy, DeclineReason::UserDeclined] {
        let (r, s, h, hold_id) = a_file_at_the_holder(b"secret", true).await;
        r.answers_direct(Err(reason));
        assert_eq!(s.send_direct(&r, b"secret").await.declined, Some(reason));
        if reason == DeclineReason::UserDeclined {
            assert!(s.state().stop_hold(&hold_id).unwrap());
            assert_eq!(s.settle(&h, &hold_id).await, HoldState::Gone);
            elapse(60).await;
            let said = h.deliver(&r, &hold_id).await;
            assert!(matches!(said, Err(Error::Unsupported(_))), "{said:?}");
            assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
            assert!(r.inbox().is_empty());
        } else {
            assert_eq!(s.commit(&h, &hold_id, false).await, HoldState::Held);
            assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
            assert_eq!(r.inbox().len(), 1);
        }
    }
}

/// The holder presents the file too early, in the middle of the direct attempt.
#[tokio::test(flavor = "multi_thread")]
async fn both_ways_at_once_save_one_file() {
    let bytes = content(4 << 20);
    let (r, s, h, hold_id) = a_held_file(&bytes).await;
    r.answers_direct(Ok(()));
    r.app.gate.most.store(2 << 20, Ordering::SeqCst);
    let early = async {
        r.app.gate.reached().await;
        assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), None);
        r.app.gate.open.send_replace(true);
    };
    let (sent, ()) = tokio::join!(s.send_direct(&r, &bytes), early);
    assert!(sent.arrived());
    assert_eq!(h.deliver(&r, &hold_id).await.unwrap(), Some(Outcome::Saved));
    assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
}

/// R takes the direct offer when half of the file is at H.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_upload_goes_on_or_is_stopped() {
    let bytes = content(8 << 20);
    for direct in [true, false] {
        let (r, s, h) = three().await;
        h.state().set_hold_rate(None, Some(2 << 20)).unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let (placed, item) = (place(&s, &file), upload_item());
        let (name, sender_key) = (&placed.hold_id, key(S));
        let snapshot = v2::hold::Snapshot {
            file: &mut file,
            version: "v1",
            item: &item,
        };
        let stops = Canceller::default();
        let received = || h.state().hold_received(&id(S), name).unwrap().unwrap_or(0);
        let (at_s, _at_h) = s.meet(&h).await;
        let half = async {
            until("half of the upload", || received() >= 3 << 20).await;
            stops.pause(PauseReason::UserPaused);
        };
        let upload = at_s.upload_hold(s.state(), &sender_key, name, &snapshot, true, stops.token());
        let (paused, ()) = tokio::join!(upload, half);
        assert_eq!(paused.unwrap(), None);
        assert!((3 << 20..placed.sealed_bytes).contains(&received()));
        if direct {
            r.answers_direct(Ok(()));
            assert!(s.send_direct(&r, &bytes).await.arrived());
            assert!(s.state().stop_hold(name).unwrap());
            assert_eq!(s.settle(&h, name).await, HoldState::Gone);
            assert_eq!(h.private_files(), 0);
        } else {
            h.state().set_hold_rate(None, None).unwrap();
            let never = Cancel::never();
            let upload = at_s.upload_hold(s.state(), &sender_key, name, &snapshot, false, never);
            assert_eq!(upload.await.unwrap().unwrap().state, HoldState::Held);
            assert_eq!(received(), placed.sealed_bytes, "it began again");
            assert_eq!(h.deliver(&r, name).await.unwrap(), Some(Outcome::Saved));
        }
        assert!(r.inbox() == [("private.txt".into(), bytes.clone())]);
    }
}

/// S hands a file over on standby and then ends that, while one of the two dies
/// before or after one of its writes. In the end R gets the file once.
#[tokio::test(flavor = "multi_thread")]
async fn either_peer_may_die_at_every_write_of_a_hand_off_on_standby() {
    let mut cases = tokio::task::JoinSet::new();
    let mut died = [0; 3];
    for nth in 1..=12 {
        for after in [false, true] {
            for (at, key) in ["hold-sent", "hold-room"].into_iter().enumerate() {
                if cases.len() == 8 {
                    died[cases.join_next().await.unwrap().unwrap()] += 1;
                }
                let fault = Fault { key, nth, after };
                cases.spawn(async move {
                    // More than there are writes counts for neither.
                    if die_in_a_hand_off(at, fault).await {
                        at
                    } else {
                        2
                    }
                });
            }
        }
    }
    while let Some(case) = cases.join_next().await {
        died[case.unwrap()] += 1;
    }
    // Each at more than the reservation, the commit and the end of standby, and
    // at its last write too.
    assert!(died[..2].iter().all(|n| (8..24).contains(n)), "{died:?}");
}

/// Whether the device got as far as that write.
async fn die_in_a_hand_off(at: usize, fault: Fault) -> bool {
    let what = format!("{} {} {}", fault.key, fault.nth, fault.after);
    let bytes = content(5000);
    let (r, mut s, mut h) = three().await;
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&bytes).unwrap();
    let hold_id = place(&s, &file).hold_id;
    match at {
        0 => s = s.restart(Some(fault)).await,
        _ => h = h.restart(Some(fault)).await,
    }
    let mut died = false;
    let mut done = false;
    // Whether S asked for the end of the standby, and whether it ended before.
    let (asked, early) = (Arc::new(AtomicBool::new(false)), Arc::default());
    for _ in 0..3 {
        let (at_s, _at_h) = s.meet(&h).await;
        let (state, name) = (s.state().clone(), hold_id.clone());
        let mut file = file.try_clone().unwrap();
        let (asked, early) = (asked.clone(), Arc::<AtomicBool>::clone(&early));
        // A task of its own, because a write that kills it panics.
        let act = tokio::spawn(async move {
            let snapshot = v2::hold::Snapshot {
                file: &mut file,
                version: "v1",
                item: &upload_item(),
            };
            let (never, ours) = (Cancel::never(), key(S));
            let upload = at_s.upload_hold(&state, &ours, &name, &snapshot, true, never);
            let up = upload.await?;
            if !asked.swap(true, Ordering::SeqCst) && up.is_some_and(|p| p.state == HoldState::Held)
            {
                early.store(true, Ordering::SeqCst);
            }
            at_s.commit_hold(&state, &name, false).await
        });
        let act = tokio::time::timeout(Duration::from_secs(5), act).await;
        let dead = [&s, &h].map(|d| d.dead.load(Ordering::SeqCst));
        done = matches!(act, Ok(Ok(Ok(Some(p)))) if p.state == HoldState::Held);
        if done && dead == [false; 2] {
            break;
        }
        died |= dead[at];
        (s, h) = (s.restart(None).await, h.restart(None).await);
    }
    assert!(done, "{what}: {:?}", s.placement(&hold_id));
    assert!(!early.load(Ordering::SeqCst), "{what}: held too early");
    // Its death at a later write is no case of this test.
    let (s, h) = (s.restart(None).await, h.restart(None).await);
    let said = h.deliver(&r, &hold_id).await.unwrap();
    assert_eq!(said, Some(Outcome::Saved), "{what}");
    assert!(r.inbox() == [("private.txt".into(), bytes)], "{what}");
    assert_eq!((h.held(), h.private_files()), (0, 0), "{what}");
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved, "{what}");
    died
}

/// S places this file at H for R, and has not asked yet.
fn place(s: &Device, file: &std::fs::File) -> HoldPlacement {
    place_at(s, &id(HOLDER), file)
}

fn place_at(s: &Device, holder: &str, file: &std::fs::File) -> HoldPlacement {
    let snapshot = v2::hold::Snapshot {
        file: &mut file.try_clone().unwrap(),
        version: "v1",
        item: &upload_item(),
    };
    let ends = now_ms() + 86_400_000;
    let state = s.state();
    let placed = state.place_hold_file(&id(S), holder, &id(R), &snapshot, ends);
    placed.unwrap().unwrap()
}

/// One attempt to bring the whole file of a placement to its holder.
async fn hand_over(
    at_s: &Persistent,
    s: &Device,
    hold_id: &str,
    file: &std::fs::File,
) -> Result<Option<HoldPlacement>, Error> {
    let snapshot = v2::hold::Snapshot {
        file: &mut file.try_clone().unwrap(),
        version: "v1",
        item: &upload_item(),
    };
    let (key, never) = (key(S), Cancel::never());
    let upload = at_s.upload_hold(s.state(), &key, hold_id, &snapshot, false, never);
    upload.await
}

// Several copies of one file (§11.11): three holders, each with its own.

const HOLDERS: [u8; 3] = [HOLDER, 10, 11];

/// R, S and three holders, which S may use. R knows none of them.
async fn with_three_holders() -> (Device, Device, [Device; 3]) {
    let (r, s, first) = three().await;
    let (second, third) = (Device::new(HOLDERS[1]).await, Device::new(HOLDERS[2]).await);
    for h in [&second, &third] {
        h.pair(S);
        h.state().open_hold_room(Some(room(1 << 30))).unwrap();
    }
    let holders = HOLDERS.map(id).to_vec();
    r.choose(
        S,
        Some(HolderChoice {
            holders,
            ..choice(false)
        }),
    );
    let (at_r, _at_s) = r.meet(&s).await;
    assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    (r, s, [first, second, third])
}

/// S leaves one file with each of these holders at the same time, from one snapshot.
async fn leave_copies(s: &Device, holders: &[Device], bytes: &[u8], standby: bool) -> Vec<String> {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(bytes).unwrap();
    let ids = holders
        .iter()
        .map(|h| place_at(s, &id(h.seed), &file).hold_id);
    let ids: Vec<_> = ids.collect();
    let (item, sender_key) = (upload_item(), key(S));
    let snapshot = v2::hold::Snapshot {
        file: &mut file,
        version: "v1",
        item: &item,
    };
    let uploads = holders.iter().zip(&ids).map(async |(h, hold_id)| {
        let (at_s, _at_h) = s.meet(h).await;
        let never = Cancel::never();
        let upload = at_s.upload_hold(s.state(), &sender_key, hold_id, &snapshot, standby, never);
        upload.await.unwrap().unwrap().state
    });
    let wanted = match standby {
        true => HoldState::Standby,
        false => HoldState::Held,
    };
    for state in n0_future::join_all(uploads).await {
        assert_eq!(state, wanted);
    }
    ids
}

/// S leaves a file of another delivery with this holder.
async fn place_named(s: &Device, h: &Device, delivery_id: &str) -> String {
    let item = v2::hold::seal::Item {
        delivery_id: delivery_id.into(),
        ..upload_item()
    };
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"more").unwrap();
    let snapshot = v2::hold::Snapshot {
        file: &mut file,
        version: "v1",
        item: &item,
    };
    let ends = now_ms() + 86_400_000;
    let (at_s, _at_h) = s.meet(h).await;
    let placed = s.state();
    let placed = placed.place_hold_file(&id(S), &id(h.seed), &id(R), &snapshot, ends);
    let hold_id = placed.unwrap().unwrap().hold_id;
    let (key, never) = (key(S), Cancel::never());
    let upload = at_s.upload_hold(s.state(), &key, &hold_id, &snapshot, false, never);
    assert_eq!(upload.await.unwrap().unwrap().state, HoldState::Held);
    hold_id
}

impl Device {
    /// How each copy of the file is, as S knows it.
    fn copies(&self) -> Vec<HoldState> {
        let item = upload_item();
        let copies = self
            .state()
            .hold_copies(&id(R), &item.delivery_id, &item.item_id);
        copies.unwrap().into_iter().map(|copy| copy.state).collect()
    }

    fn stop_copies(&self) -> usize {
        let item = upload_item();
        let stopped = self
            .state()
            .stop_hold_copies(&id(R), &item.delivery_id, &item.item_id);
        stopped.unwrap()
    }
}

/// The goal: the sender is off and one of three holders is gone, and the file arrives.
/// The one that was gone comes back after that.
#[tokio::test(flavor = "multi_thread")]
async fn one_of_three_holders_is_enough() {
    let bytes = content((6 << 20) + 5);
    let (r, s, [gone, second, third]) = with_three_holders().await;
    let holders = [gone, second, third];
    let ids = leave_copies(&s, &holders, &bytes, false).await;
    assert_eq!(s.copies(), [HoldState::Held; 3]);
    let [gone, second, third] = holders;
    for off in [&s, &gone] {
        off.serving.abort();
        off.close().await;
    }

    assert_eq!(
        second.deliver(&r, &ids[1]).await.unwrap(),
        Some(Outcome::Saved)
    );
    let came = r.app.gate.seen.load(Ordering::SeqCst);
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
    // The next one, and the one that was away. Neither brings a byte.
    let gone = gone.restart(None).await;
    for (h, hold_id) in [(&third, &ids[2]), (&gone, &ids[0])] {
        assert_eq!(h.deliver(&r, hold_id).await.unwrap(), Some(Outcome::Saved));
        assert_eq!((h.held(), h.private_files()), (0, 0));
    }
    assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
    assert_eq!(r.app.brought.lock().unwrap().len(), 1, "asked once");
    assert_eq!(r.inbox().len(), 1);

    // The sender is back, and hears it from one of them.
    let s = s.restart(None).await;
    assert_eq!(s.settle(&second, &ids[1]).await, HoldState::Saved);
    assert_eq!(
        s.copies(),
        [HoldState::Held, HoldState::Saved, HoldState::Held]
    );
    // It stops the others. A result wins over that.
    assert_eq!(s.stop_copies(), 2);
    assert_eq!(s.copies()[0], HoldState::Stopping);
    assert_eq!(s.settle(&gone, &ids[0]).await, HoldState::Saved);
    assert_eq!(s.settle(&third, &ids[2]).await, HoldState::Saved);
    assert_eq!(
        (s.stop_copies(), s.copies()),
        (0, vec![HoldState::Saved; 3])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_holders_at_the_same_time_save_one_file() {
    let bytes = content(4 << 20);
    let (r, s, holders) = with_three_holders().await;
    let ids = leave_copies(&s, &holders[..2], &bytes, false).await;
    r.app.gate.most.store(2 << 20, Ordering::SeqCst);
    let meanwhile = async {
        r.app.gate.reached().await;
        // Not now: one attempt at this file runs.
        assert_eq!(holders[1].deliver(&r, &ids[1]).await.unwrap(), None);
        r.app.gate.open.send_replace(true);
    };
    let (said, ()) = tokio::join!(holders[0].deliver(&r, &ids[0]), meanwhile);
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    assert_eq!(
        holders[1].deliver(&r, &ids[1]).await.unwrap(),
        Some(Outcome::Saved)
    );
    assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), bytes.len() as u64);
    assert_eq!(r.app.brought.lock().unwrap().len(), 1, "asked once");
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
}

/// The next one brings all of the file, and the person need not say yes again.
#[tokio::test(flavor = "multi_thread")]
async fn a_holder_that_disappears_in_the_middle_leaves_it_to_the_next() {
    let bytes = content(4 << 20);
    let (r, s, holders) = with_three_holders().await;
    let ids = leave_copies(&s, &holders[..2], &bytes, false).await;
    r.app.gate.most.store(2 << 20, Ordering::SeqCst);
    let dies = async {
        r.app.gate.reached().await;
        holders[0].close().await;
        r.app.gate.most.store(u64::MAX, Ordering::SeqCst);
        r.app.gate.open.send_replace(true);
    };
    let (said, ()) = tokio::join!(holders[0].deliver(&r, &ids[0]), dies);
    assert!(said.is_err(), "{said:?}");
    let mut said = None;
    for _ in 0..50 {
        // R may still be at the end of the first attempt.
        said = holders[1].deliver(&r, &ids[1]).await.unwrap();
        if said.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(said, Some(Outcome::Saved));
    let brought = r.app.brought.lock().unwrap();
    let before: Vec<_> = brought.iter().map(|offer| offer.accepted_before).collect();
    assert_eq!(before, [false, true]);
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
}

/// Whoever brought the file that the person refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_no_counts_for_every_copy() {
    for direct in [false, true] {
        let (mut r, s, holders) = with_three_holders().await;
        let ids = leave_copies(&s, &holders, b"secret", false).await;
        if direct {
            r.answers_direct(Err(DeclineReason::UserDeclined));
            let sent = s.send_direct(&r, b"secret").await;
            assert_eq!(sent.declined, Some(DeclineReason::UserDeclined));
        } else {
            *r.app.refuses.lock().unwrap() = Some(DeclineReason::UserDeclined);
            let said = holders[0].deliver(&r, &ids[0]).await.unwrap();
            assert_eq!(said, Some(Outcome::Declined));
        }
        // They come when the sender is off, and after a restart. This app would say yes.
        r = r.restart(None).await;
        for (h, hold_id) in holders.iter().zip(&ids).skip(usize::from(!direct)) {
            assert_eq!(
                h.deliver(&r, hold_id).await.unwrap(),
                Some(Outcome::Declined)
            );
            assert_eq!((h.held(), h.private_files()), (0, 0));
            assert_eq!(s.settle(h, hold_id).await, HoldState::Declined);
        }
        assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
        assert!(r.inbox().is_empty());
        // That was one no and not three, so another file is still asked about.
        let next = place_named(&s, &holders[0], "other").await;
        assert_eq!(
            holders[0].deliver(&r, &next).await.unwrap(),
            Some(Outcome::Saved)
        );
    }
}

#[tokio::test]
async fn a_fetch_is_no_answer_to_a_held_copy() {
    let (r, s, holders) = with_three_holders().await;
    let (at_r, _at_s) = r.meet(&s).await;
    let (name, delivery) = oneshot::channel();
    let declined = at_r.fetch(r.state(), None, Default::default(), move |offer| {
        name.send(offer.delivery_id).unwrap();
        Box::pin(async { Err(DeclineReason::UserDeclined) })
    });
    assert!(matches!(
        declined.await,
        Err(Error::Declined(DeclineReason::UserDeclined))
    ));
    let delivery = delivery.await.unwrap();
    let files = Files::open(r.home.path().join("state")).unwrap();
    let notes = || files.load(&format!("hold-refused-{}", id(S))).unwrap();
    assert!(notes().is_none());
    let first = place_named(&s, &holders[0], &delivery).await;
    let second = place_named(&s, &holders[1], &delivery).await;
    *r.app.refuses.lock().unwrap() = Some(DeclineReason::UserDeclined);
    assert_eq!(
        holders[0].deliver(&r, &first).await.unwrap(),
        Some(Outcome::Declined)
    );
    let before = notes().unwrap();
    let options = peerdrop::FetchOptions {
        delivery_id: Some(delivery.clone()),
        ..Default::default()
    };
    let to = r.app.inbox.delivery(&id(S), &delivery);
    let fetched = at_r.fetch(r.state(), None, options, move |offer| {
        Box::pin(async move { Ok((offer.items, Box::new(to) as Box<dyn Destination>)) })
    });
    assert!(fetched.await.unwrap().arrived());
    assert_eq!(notes(), Some(before));
    assert_eq!(holders[1].deliver(&r, &second).await.unwrap(), None);
    assert_eq!(r.app.brought.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_directory_takes_no_place_among_refused_files() {
    let (r, s, _h) = three().await;
    r.answers_direct(Err(DeclineReason::UserDeclined));
    let (at_s, _at_r) = s.meet(&r).await;
    let item = Item {
        id: "1".into(),
        kind: ItemKind::Dir,
        path: Some("folder".into()),
        ..Default::default()
    };
    let sent = at_s.send(
        vec![Outgoing { item, source: None }],
        None,
        Default::default(),
    );
    assert_eq!(
        sent.await.unwrap().declined,
        Some(DeclineReason::UserDeclined)
    );
    let files = Files::open(r.home.path().join("state")).unwrap();
    assert!(files.list("hold-refused-").unwrap().is_empty());
}

/// A person may change their mind when the sender itself asks again.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_to_the_sender_ends_an_earlier_no() {
    let (r, s, holders) = with_three_holders().await;
    let ids = leave_copies(&s, &holders[..1], b"secret", false).await;
    r.answers_direct(Err(DeclineReason::UserDeclined));
    assert!(!s.send_direct(&r, b"secret").await.arrived());
    // It takes the file now, and then its disk refuses the bytes.
    r.answers_direct(Ok(()));
    r.app.gate.full.store(true, Ordering::SeqCst);
    r.app.gate.most.store(0, Ordering::SeqCst);
    assert!(!s.send_direct(&r, b"secret").await.arrived());
    r.app.gate.most.store(u64::MAX, Ordering::SeqCst);
    let said = holders[0].deliver(&r, &ids[0]).await.unwrap();
    assert_eq!(said, Some(Outcome::Saved));
}

/// A direct save stops every copy, also one whose holder is away.
#[tokio::test(flavor = "multi_thread")]
async fn a_direct_save_stops_every_copy() {
    let (r, s, holders) = with_three_holders().await;
    let ids = leave_copies(&s, &holders, b"secret", true).await;
    r.answers_direct(Ok(()));
    assert!(s.send_direct(&r, b"secret").await.arrived());
    assert_eq!(s.stop_copies(), 3);
    let s = s.restart(None).await;
    assert_eq!(s.copies(), [HoldState::Stopping; 3]);
    for (h, hold_id) in holders.iter().zip(&ids) {
        assert_eq!(s.settle(h, hold_id).await, HoldState::Gone);
        assert_eq!((h.held(), h.private_files()), (0, 0));
    }
    assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
}

/// Only what fits is asked for, and nobody else gets a copy in place of a holder that refuses.
#[tokio::test(flavor = "multi_thread")]
async fn no_copy_is_made_that_the_app_did_not_ask_for() {
    let (_r, s, holders) = with_three_holders().await;
    holders[1].state().open_hold_room(None).unwrap();
    let file = tempfile::tempfile().unwrap();
    let wanted = holders[..2]
        .iter()
        .map(|h| (h, place_at(&s, &id(h.seed), &file)));
    for (h, copy) in wanted.collect::<Vec<_>>() {
        let (at_s, _at_h) = s.meet(h).await;
        hand_over(&at_s, &s, &copy.hold_id, &file).await.unwrap();
    }
    assert_eq!(s.copies(), [HoldState::Held, HoldState::Denied]);
    assert_eq!(s.state().hold_placements().unwrap().len(), 2);
    assert_eq!(holders[2].held(), 0);
}

/// How many bytes are in the files below `path`.
fn walk(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let sizes = entries.map(|entry| {
        let entry = entry.unwrap();
        match entry.file_type().unwrap().is_dir() {
            true => walk(&entry.path()),
            // Windows lists a file that is still open with an old size.
            false => std::fs::metadata(entry.path()).unwrap().len(),
        }
    });
    sizes.sum()
}

/// A Python peer at 127.0.0.1 that does what it is told, one JSON line each.
const PYTHON: &str = r#"
import asyncio, json, sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd()))
from iroh import iroh_ffi as iroh
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import persistent, pickup, seal, upload
from peerdrop_py.v2.holding import Choice
from peerdrop_py.v2.room import Answer, Totals

options = iroh.EndpointOptions
iroh.EndpointOptions = lambda **given: options(**given | {"bind_addr": "127.0.0.1:0"})

HOLD = "x-peerdrop-hold"
# What goes wrong next, each once: the connection ends, or the bytes stand still, after so many
# bytes of a file, and the reply with this state gets lost.
faults = {"cut": None, "still": None, "lose": None}
lies = {}  # by operation: what its replies say instead
still, going = asyncio.Event(), asyncio.Event()

async def main():
    peer = await Peer.open(Path(sys.argv[1]), True)
    peer.holding, met = True, asyncio.Queue()
    says, asked, offered, opened = "yes", [], [], [0]

    def hang_up():
        session.conn.close(0, b"")
        raise rules.Lost

    def faulty(body):
        async def taking(read, *args):
            async def some(most):
                for fault in ("cut", "still"):
                    if faults[fault] == 0:
                        faults[fault] = None
                        if fault == "cut":
                            hang_up()
                        still.set()
                        await going.wait()
                    elif faults[fault]:
                        data = await read(min(most, faults[fault]))
                        faults[fault] -= len(data)
                        return data
                return await read(most)
            return await body(some, *args)
        return taking

    def loses(reply):
        lost = reply and reply.get("type") == HOLD and reply.get("state") == faults["lose"] is not None
        if lost:
            faults["lose"] = None
        return lost

    say, ask_hold, open_segment = persistent.Control.say, persistent.Session._ask_hold, seal.open_segment

    async def saying(self, message):
        if loses(message):
            hang_up()
        if message.get("type") == HOLD and "state" in message:
            message = message | lies.get(message["op"], {})
        await say(self, message)

    async def asking(self, request):
        reply = await ask_hold(self, request)
        return None if loses(reply) else reply

    def opening(secret, verified, i, sealed):
        opened[0] += len(sealed)
        return open_segment(secret, verified, i, sealed)

    persistent.Control.say, persistent.Session._ask_hold, seal.open_segment = saying, asking, opening
    upload.read_file_body = pickup.rules.read_file_body = faulty(rules.read_file_body)

    async def connected(session, first):
        met.put_nowait(session)
        await session.run(first)

    async def ask(message):
        """The reply to one message, or how the stream ended without one."""
        async with session._operation() as control:
            await control.say({"type": HOLD, **message})
            try:
                return await control.hear(10)
            except rules.Lost as end:
                return type(end).__name__

    peer.connected = connected
    serving = asyncio.create_task(peer.serve())
    session, said = None, {"id": peer.id, "addr": peer.endpoint.bound_sockets()[0]}
    while True:
        print(json.dumps(said), flush=True)
        line = await asyncio.to_thread(sys.stdin.readline)
        if not line:
            break
        order, *args = json.loads(line)
        said = None
        if order == "connect":
            link = rules.Link(args[0], "push", [], [args[1]], None)
            session = await persistent.connect(peer, link)
        elif order == "met":
            session = await met.get()
        elif order == "pair":
            peer.trust.pin(args[0], [], args[0][:16])
        elif order == "choose":
            sender, holders, any = args
            choice = Choice(tuple(holders), any, 2**30) if holders or any else None
            peer.holds.choose(peer.id, sender, choice)
        elif order == "settle":
            said = await session.settle_holding()
        elif order == "usable":
            said = [p.holder for p in peer.holds.usable(args[0])]
        elif order == "open":
            async def yes(request):
                return Answer("yes")
            peer.room.open(Totals(args[0], 10))
            peer.hold, peer.hold_free = yes, lambda: 2**40
        elif order == "taken":
            said = peer.room.taken()
        elif order == "held":
            said = peer.room.held()
        elif order == "received":  # with what came twice
            [said] = [p["received"] for p in peer.room._load()[1]]
        elif order in ("place_file", "upload", "push"):
            file = Path(sys.argv[1]) / "private.txt"
            if order == "place_file" and (size := args.pop()) is not None:  # else the same file again
                file.write_bytes(b"x" * size)
            made = file.stat().st_mtime_ns // 1_000_000
            snapshot = seal.Snapshot("v1", seal.Item("delivery", "1", file.name, made))
            with file.open("rb") as source:
                if order == "place_file":
                    holder, recipient, ends = args
                    said = peer.placements.place_file(peer.id, holder, recipient, snapshot, source, ends)
                elif order == "upload":
                    said = await session.upload_hold(args[0], snapshot, source, standby=args[1])
                else:
                    said = await session.push([file], delivery="delivery")
        elif order == "commit":
            said = await session.commit_hold(args[0], standby=args[1])
        elif order == "place":
            said = peer.placements.place(peer.id, *args)
        elif order == "stop":
            peer.placements.stop(args[0])
        elif order == "placed":
            said = list(peer.placements.all())
        elif order == "deliver":
            said = await session.deliver_hold(*args)
        elif order == "result":
            said = await session.hold_result(args[0])
        elif order == "take":
            async def take(offer):
                asked.append(offer)
                return says
            peer.held, peer.inbox = take, Path(args[0])
        elif order == "says":
            says = args[0]
        elif order == "take_direct":
            async def take_direct(offer):
                offered.append(offer)
                return True
            peer.ask = take_direct
        elif order == "asked":
            said = [len(offered), len(asked)]
        elif order == "opened":
            said, opened[0] = opened[0], 0
        elif order == "fault":
            faults[args[0]] = args[1]
        elif order == "lies":
            lies[args[0]] = args[1]
        elif order == "copies":
            said = [p["state"] for p in peer.placements.copies(args[0], "delivery", "1").values()]
        elif order == "stop_copies":
            said = peer.placements.stop_copies(args[0], "delivery", "1")
        elif order == "stands_still":
            await still.wait()
        elif order == "goes_on":
            going.set()
        elif order == "settle_hold":
            said = await session.settle_hold(args[0])
        elif order == "ask":
            said = await ask(args[0])
    serving.cancel()
    await peer.endpoint.close()

asyncio.run(main())
"#;

struct Python {
    child: Child,
    orders: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
    id: String,
    addr: std::net::SocketAddr,
}

impl Python {
    fn start(home: &Path) -> Self {
        let script = home.join("peer.py");
        std::fs::write(&script, PYTHON).unwrap();
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interop/python");
        let mut child = Command::new("uv")
            .args(["run", "--frozen", "python"])
            .args([&script, &home.join("home")])
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut replies = BufReader::new(child.stdout.take().unwrap());
        let hello = Self::reply(&mut replies);
        Self {
            orders: child.stdin.take(),
            child,
            replies,
            id: hello["id"].as_str().unwrap().into(),
            addr: hello["addr"].as_str().unwrap().parse().unwrap(),
        }
    }

    fn reply(replies: &mut BufReader<ChildStdout>) -> Value {
        let mut line = String::new();
        replies.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("the Python peer still runs")
    }

    fn order(&mut self, order: &Value) -> Value {
        // The tasks of this side go on while the thread waits.
        tokio::task::block_in_place(|| {
            writeln!(self.orders.as_mut().unwrap(), "{order}").unwrap();
            Self::reply(&mut self.replies)
        })
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        // The end of its input ends it.
        self.orders.take();
        let _ = self.child.wait();
    }
}

/// What this peer hears after `message` on a new control stream of `conn`: the
/// frame of a reply, or how the stream ended without one.
async fn raw(conn: &Connection, message: &Value) -> Result<Vec<u8>, String> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    let text = message.to_string();
    let length = u32::try_from(text.len()).unwrap().to_be_bytes();
    let _ = send.write_all(&length).await;
    let _ = send.write_all(text.as_bytes()).await;
    let _ = send.finish();
    let heard = tokio::time::timeout(SOON, recv.read_to_end(1 << 16)).await;
    heard.unwrap().map_err(|error| error.to_string())
}

/// A live session between the two implementations, in all four ways.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_give_a_permission_and_take_it_back() {
    for rust_connects in [true, false] {
        for rust_is_recipient in [true, false] {
            let what = format!("connects {rust_connects}, recipient {rust_is_recipient}");
            let home = tempfile::tempdir().unwrap();
            let rust = Device::new(R).await;
            let mut python = tokio::task::block_in_place(|| Python::start(home.path()));
            let there = python.id.clone();
            let mut raw_conn = None;
            let session = if rust_connects {
                let addr = EndpointAddr::new(there.parse().unwrap()).with_ip_addr(python.addr);
                let conn = rust.endpoint.connect(addr, v2::ALPN).await.unwrap();
                raw_conn = Some(conn.clone());
                let me = profile();
                let listed = [X_PEERDROP_HOLD];
                let session = Session::open_with(conn, id(R), Some(&me), &listed);
                let session = session.await.unwrap().keep(rust.app.clone()).unwrap();
                python.order(&json!(["met"]));
                session
            } else {
                let at = rust.endpoint.bound_sockets()[0].to_string();
                python.order(&json!(["connect", id(R), at]));
                until("the session of the Rust peer", || {
                    !rust.app.sessions.lock().unwrap().is_empty()
                })
                .await;
                rust.app.sessions.lock().unwrap().pop().unwrap()
            };

            if rust_is_recipient {
                let choose = |choice| rust.state().choose_holders(&id(R), &there, choice);
                let rust_key = key(R);
                let settle = || session.settle_holding(rust.state(), &rust_key);
                let usable = json!(["usable", id(R)]);
                choose(Some(choice(false))).unwrap();
                // Not paired yet.
                assert!(!settle().await.unwrap(), "{what}");
                assert_eq!(python.order(&usable), json!([]), "{what}");
                python.order(&json!(["pair", id(R)]));
                assert!(settle().await.unwrap(), "{what}");
                assert_eq!(python.order(&usable), json!([id(HOLDER)]), "{what}");
                choose(None).unwrap();
                assert!(settle().await.unwrap(), "{what}");
                assert_eq!(python.order(&usable), json!([]), "{what}");
                if let Some(conn) = &raw_conn {
                    let mut asked = json!({"type": X_PEERDROP_HOLD, "op": "later"});
                    assert_eq!(raw(conn, &asked).await, Ok(vec![]), "{what}");
                    asked["op"] = json!("revoke");
                    let refused = raw(conn, &asked).await;
                    assert!(refused.is_err(), "{what}: {refused:?}");
                }
            } else {
                let usable = || {
                    let all = rust.state().hold_permissions(&there).unwrap();
                    all.into_iter().map(|(_, p)| p.holder).collect::<Vec<_>>()
                };
                python.order(&json!(["choose", id(R), [id(HOLDER)], false]));
                assert_eq!(python.order(&json!(["settle"])), json!(false), "{what}");
                assert_eq!(usable(), [], "{what}");
                let link = Link::new(there.clone(), Mode::Push);
                rust.state().import_paired(link, "Phone", 1).unwrap();
                assert_eq!(python.order(&json!(["settle"])), json!(true), "{what}");
                assert_eq!(usable(), [Holder::Named(id(HOLDER))], "{what}");
                python.order(&json!(["choose", id(R), [], false]));
                assert_eq!(python.order(&json!(["settle"])), json!(true), "{what}");
                assert_eq!(usable(), [], "{what}");
                // `Ended` is a finished stream, and `Lost` one that was reset.
                for (op, end) in [("later", "Ended"), ("revoke", "Lost")] {
                    let heard = python.order(&json!(["ask", {"op": op}]));
                    assert_eq!(heard, json!(end), "{what}: {op}");
                }
            }
            // Neither a missing reply nor a malformed request ended the session.
            assert!(session.check("unknown").await.is_ok(), "{what}");
        }
    }
}

/// R is a Rust peer. Of S and H, one is the Python peer and the other a Rust one.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_ask_each_other_for_room() {
    for rust_is_holder in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let r = Device::new(R).await;
        let rust = Device::new(if rust_is_holder { HOLDER } else { S }).await;
        let mut python = tokio::task::block_in_place(|| Python::start(home.path()));
        let there = python.id.clone();
        let (sender, holder) = match rust_is_holder {
            true => (there.clone(), id(HOLDER)),
            false => (id(S), there.clone()),
        };
        let mut given = choice(false);
        given.holders = vec![holder.clone()];
        r.state()
            .choose_holders(&id(R), &sender, Some(given))
            .unwrap();
        let ends = now_ms() + 3_600_000;
        let pair = |device: &Device| {
            let link = Link::new(there.clone(), Mode::Push);
            device.state().import_paired(link, "Phone", 1).unwrap();
        };
        if rust_is_holder {
            python.order(&json!(["pair", id(R)]));
            let at = |device: &Device| device.endpoint.bound_sockets()[0].to_string();
            python.order(&json!(["connect", id(R), at(&r)]));
            until("the session of R", || {
                !r.app.sessions.lock().unwrap().is_empty()
            })
            .await;
            let at_r = r.app.sessions.lock().unwrap().pop().unwrap();
            assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
            pair(&rust);
            rust.state().open_hold_room(Some(room(10_000))).unwrap();
            python.order(&json!(["connect", id(HOLDER), at(&rust)]));
            let place = json!(["place", id(HOLDER), id(R), 6000, ends]);
            let first = python.order(&place);
            let second = python.order(&place);
            for (wanted, about) in [
                ("reserved", &first),
                ("reserved", &first),
                ("full", &second),
            ] {
                assert_eq!(python.order(&json!(["settle_hold", about])), json!(wanted));
            }
            assert_eq!(rust.state().hold_usage().unwrap().bytes, 6000);
            python.order(&json!(["stop", first]));
            for (wanted, about) in [("gone", &first), ("reserved", &second)] {
                assert_eq!(python.order(&json!(["settle_hold", about])), json!(wanted));
            }
            assert_eq!(rust.state().hold_usage().unwrap().placements, 1);
            let placed = python.order(&json!(["place_file", id(HOLDER), id(R), ends, 2048]));
            let upload = json!(["upload", placed, false]);
            assert_eq!(python.order(&upload), json!("held"));
            assert_eq!(rust.state().hold_usage().unwrap().held, 1);
        } else {
            rust.pair(R);
            let (at_r, _at_s) = r.meet(&rust).await;
            assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
            python.order(&json!(["pair", id(S)]));
            python.order(&json!(["open", 10_000]));
            let addr = EndpointAddr::new(there.parse().unwrap()).with_ip_addr(python.addr);
            let conn = rust.endpoint.connect(addr, v2::ALPN).await.unwrap();
            let me = profile();
            let session = Session::open_with(conn, id(S), Some(&me), &[X_PEERDROP_HOLD]);
            let session = session.await.unwrap().keep(rust.app.clone()).unwrap();
            let place = || {
                let placed = rust.state().place_hold(&id(S), &there, &id(R), 6000, ends);
                placed.unwrap().unwrap().hold_id
            };
            let settle = |hold_id: &str| {
                let hold_id = hold_id.to_owned();
                let (session, state) = (&session, rust.state());
                async move {
                    let said = session.settle_hold(state, &hold_id).await;
                    said.unwrap().unwrap()
                }
            };
            let (first, second) = (place(), place());
            assert!(is_reserved(&settle(&first).await));
            assert!(is_reserved(&settle(&first).await));
            assert_eq!(settle(&second).await.state, HoldState::Full);
            assert_eq!(python.order(&json!(["taken"])), json!([1, 6000]));
            assert!(rust.state().stop_hold(&first).unwrap());
            assert_eq!(settle(&first).await.state, HoldState::Gone);
            assert!(is_reserved(&settle(&second).await));
            assert_eq!(python.order(&json!(["taken"])), json!([1, 6000]));
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[77; 2048]).unwrap();
            let snapshot = v2::hold::Snapshot {
                file: &mut file,
                version: "v1",
                item: &upload_item(),
            };
            let placed = rust
                .state()
                .place_hold_file(&id(S), &there, &id(R), &snapshot, ends)
                .unwrap()
                .unwrap();
            let outcome = session
                .upload_hold(
                    rust.state(),
                    &key(S),
                    &placed.hold_id,
                    &snapshot,
                    false,
                    Cancel::never(),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(outcome.state, HoldState::Held);
            assert_eq!(python.order(&json!(["held"])), json!(1));
        }
    }
}

/// One of the three is the Python peer, and the others are Rust ones.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_bring_each_other_a_held_file() {
    let mut roles = tokio::task::JoinSet::new();
    for any in [false, true] {
        roles.spawn(python_picks_up(any));
        roles.spawn(python_holds(any));
        roles.spawn(python_sends(any));
    }
    all_end(roles).await;
}

async fn all_end(mut cases: tokio::task::JoinSet<()>) {
    while let Some(case) = cases.join_next().await {
        case.unwrap();
    }
}

impl Python {
    /// A session that this peer makes, at the other side.
    async fn meets(&mut self, device: &Device) -> Persistent {
        let at = device.endpoint.bound_sockets()[0].to_string();
        self.order(&json!(["connect", id(device.seed), at]));
        let sessions = &device.app.sessions;
        until("the session with the Python peer", || {
            !sessions.lock().unwrap().is_empty()
        })
        .await;
        sessions.lock().unwrap().pop().unwrap()
    }

    fn is_paired_with(&mut self, device: &Device) {
        self.order(&json!(["pair", id(device.seed)]));
        let link = Link::new(self.id.clone(), Mode::Push);
        device.state().import_paired(link, "Phone", 1).unwrap();
    }
}

/// The Python peer in this role, and the other two, in the order R, S, H. All
/// three know what they need to, and R permits this holder by its name or `any`.
async fn with_python(role: u8, any: bool) -> (tempfile::TempDir, Python, Device, Device) {
    let home = tempfile::tempdir().unwrap();
    let mut python = tokio::task::block_in_place(|| Python::start(home.path()));
    let there = python.id.clone();
    let others = [R, S, HOLDER].into_iter().filter(|seed| *seed != role);
    let [a, b] = others.collect::<Vec<_>>()[..] else {
        unreachable!()
    };
    let (a, b) = (Device::new(a).await, Device::new(b).await);
    let given = |holder: &str| HolderChoice {
        holders: if any { vec![] } else { vec![holder.into()] },
        ..choice(any)
    };
    match role {
        R => {
            python.is_paired_with(&a);
            b.pair(S);
            let holders = if any { json!([]) } else { json!([id(HOLDER)]) };
            python.order(&json!(["choose", id(S), holders, any]));
            python.meets(&a).await;
            assert_eq!(python.order(&json!(["settle"])), json!(true));
        }
        HOLDER => {
            b.pair(R);
            a.pair(S);
            a.choose(S, Some(given(&there)));
            let (at_r, _at_s) = a.meet(&b).await;
            assert!(at_r.settle_holding(a.state(), &key(R)).await.unwrap());
            python.order(&json!(["pair", id(S)]));
            python.order(&json!(["open", 1 << 30]));
        }
        _ => {
            python.is_paired_with(&a);
            python.is_paired_with(&b);
            let chosen = Some(given(&id(HOLDER)));
            a.state().choose_holders(&id(R), &there, chosen).unwrap();
            let at_r = python.meets(&a).await;
            assert!(at_r.settle_holding(a.state(), &key(R)).await.unwrap());
        }
    }
    if role != HOLDER {
        b.state().open_hold_room(Some(room(1 << 30))).unwrap();
    }
    (home, python, a, b)
}

async fn python_picks_up(any: bool) {
    let (home, mut python, s, h) = with_python(R, any).await;
    let bytes = content((1 << 20) + 5);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, &bytes, false).await;
    let at_h = python.meets(&h).await;
    let sender = id(S);
    let deliver = || at_h.deliver_hold(h.state(), &sender, &hold_id);
    // Its app takes nothing yet.
    assert_eq!(deliver().await.unwrap(), None);
    python.takes(&home);
    assert_eq!(deliver().await.unwrap(), Some(Outcome::Saved));
    assert!(saved(&home) == [bytes]);
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
    let at_s = python.meets(&s).await;
    let said = at_s.hold_result(s.state(), &hold_id).await.unwrap();
    assert_eq!(said.unwrap().state, HoldState::Saved);
}

async fn python_holds(any: bool) {
    let (_home, mut python, r, s) = with_python(HOLDER, any).await;
    let bytes = content((1 << 20) + 5);
    let at_s = python.meets(&s).await;
    let hold_id = place_over(&at_s, &s, &python.id, &id(R), &bytes, true).await;
    python.meets(&r).await;
    let deliver = json!(["deliver", id(S), hold_id]);
    assert_eq!(python.order(&deliver), json!("later"));
    for (standby, state) in [(true, HoldState::Standby), (false, HoldState::Held)] {
        let said = at_s.commit_hold(s.state(), &hold_id, standby).await;
        assert_eq!(said.unwrap().unwrap().state, state);
    }
    assert_eq!(python.order(&deliver), json!("saved"));
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
    assert_eq!(python.order(&json!(["held"])), json!(0));
    assert_eq!(python.hears(&s, &hold_id).await, Some(HoldState::Saved));
}

async fn python_sends(any: bool) {
    let (_home, mut python, r, h) = with_python(S, any).await;
    let hold_id = python.places(2048);
    python.meets(&h).await;
    let upload = json!(["upload", hold_id, true]);
    assert_eq!(python.order(&upload), json!("standby"));

    let there = python.id.clone();
    let (at_h, _at_r) = h.meet(&r).await;
    let deliver = || at_h.deliver_hold(h.state(), &there, &hold_id);
    assert_eq!(deliver().await.unwrap(), None);
    for (standby, state) in [(true, "standby"), (false, "held")] {
        let commit = json!(["commit", hold_id, standby]);
        assert_eq!(python.order(&commit), json!(state));
    }
    assert_eq!(deliver().await.unwrap(), Some(Outcome::Saved));
    assert_eq!(r.inbox(), [("private.txt".into(), vec![b'x'; 2048])]);
    let settle = json!(["settle_hold", hold_id]);
    assert_eq!(python.order(&settle), json!("saved"));
    python.meets(&r).await;
    let result = json!(["result", hold_id]);
    assert_eq!(python.order(&result), json!("saved"));
}

// The same three roles, when something else happens on the way.

impl Python {
    /// As R: its app takes what a holder brings.
    fn takes(&mut self, home: &tempfile::TempDir) {
        self.order(&json!(["take", home.path().join("inbox")]));
    }

    /// As S: a new file of this many bytes for R, with no word to H yet.
    fn places(&mut self, size: usize) -> String {
        let ends = now_ms() + 3_600_000;
        let placed = self.order(&json!(["place_file", id(HOLDER), id(R), ends, size]));
        placed.as_str().unwrap().to_owned()
    }

    /// What S hears from this holder, over a new session.
    async fn hears(&mut self, s: &Device, hold_id: &str) -> Option<HoldState> {
        let at_s = self.meets(s).await;
        let said = at_s.settle_hold(s.state(), hold_id).await.unwrap();
        said.map(|placement| placement.state)
    }
}

/// The files that the Python peer saved.
fn saved(home: &tempfile::TempDir) -> Vec<Vec<u8>> {
    let Ok(files) = std::fs::read_dir(home.path().join("inbox")) else {
        return vec![];
    };
    let files = files.map(|file| file.unwrap().path());
    let files = files.filter(|path| path.is_file());
    files.map(|path| std::fs::read(path).unwrap()).collect()
}

/// R takes the file from S itself while H has a copy, which then brings nothing.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_save_a_file_once_that_came_straight() {
    let mut roles = tokio::task::JoinSet::new();
    for stops in [true, false] {
        roles.spawn(python_gets_it_straight(stops));
        roles.spawn(python_holds_what_came_straight(stops));
        roles.spawn(python_sends_it_straight(stops));
    }
    all_end(roles).await;
}

async fn python_gets_it_straight(stops: bool) {
    let (home, mut python, s, h) = with_python(R, false).await;
    python.takes(&home);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, b"secret", stops).await;
    let at_s = python.meets(&s).await;
    // Nobody lets it in yet.
    assert!(send_over(&at_s, b"secret").await.declined.is_some());
    python.order(&json!(["take_direct"]));
    assert!(send_over(&at_s, b"secret").await.arrived());
    if stops {
        assert!(s.state().stop_hold(&hold_id).unwrap());
        assert_eq!(s.settle(&h, &hold_id).await, HoldState::Gone);
    } else {
        let at_h = python.meets(&h).await;
        python.order(&json!(["opened"]));
        let said = at_h.deliver_hold(h.state(), &id(S), &hold_id).await;
        assert_eq!(said.unwrap(), Some(Outcome::Saved));
        assert_eq!(python.order(&json!(["opened"])), json!(0));
        assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
    }
    assert_eq!((h.held(), h.private_files()), (0, 0));
    assert_eq!(python.order(&json!(["asked"])), json!([1, 0]));
    assert_eq!(saved(&home), [b"secret"]);
}

async fn python_holds_what_came_straight(stops: bool) {
    let (_home, mut python, r, s) = with_python(HOLDER, false).await;
    let at_s = python.meets(&s).await;
    let hold_id = place_over(&at_s, &s, &python.id, &id(R), b"secret", stops).await;
    r.answers_direct(Ok(()));
    assert!(s.send_direct(&r, b"secret").await.arrived());
    if stops {
        assert!(s.state().stop_hold(&hold_id).unwrap());
        assert_eq!(python.hears(&s, &hold_id).await, Some(HoldState::Gone));
    } else {
        let came = r.app.gate.seen.load(Ordering::SeqCst);
        python.meets(&r).await;
        let deliver = json!(["deliver", id(S), hold_id]);
        assert_eq!(python.order(&deliver), json!("saved"));
        assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
        assert_eq!(python.hears(&s, &hold_id).await, Some(HoldState::Saved));
    }
    assert_eq!(python.order(&json!(["taken"])), json!([0, 0]));
    assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
    assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
}

async fn python_sends_it_straight(stops: bool) {
    let (_home, mut python, r, h) = with_python(S, false).await;
    let hold_id = python.places(2048);
    python.meets(&h).await;
    let word = if stops { "standby" } else { "held" };
    let upload = json!(["upload", hold_id, stops]);
    assert_eq!(python.order(&upload), json!(word));
    r.answers_direct(Ok(()));
    python.meets(&r).await;
    let report = python.order(&json!(["push"]));
    assert_eq!(report["items"][0]["status"], "saved", "{report}");
    if stops {
        python.order(&json!(["stop", hold_id]));
    } else {
        let came = r.app.gate.seen.load(Ordering::SeqCst);
        let (at_h, _at_r) = h.meet(&r).await;
        let said = at_h.deliver_hold(h.state(), &python.id, &hold_id).await;
        assert_eq!(said.unwrap(), Some(Outcome::Saved));
        assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
    }
    python.meets(&h).await;
    let settled = python.order(&json!(["settle_hold", hold_id]));
    assert_eq!(settled, json!(if stops { "gone" } else { "saved" }));
    assert_eq!((h.held(), h.private_files()), (0, 0));
    assert!(r.app.brought.lock().unwrap().is_empty(), "asked twice");
    assert_eq!(r.inbox(), [("private.txt".into(), vec![b'x'; 2048])]);
}
/// S takes its file back once H has it, and in the middle of its way to R.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_stop_a_held_file() {
    let mut roles = tokio::task::JoinSet::new();
    roles.spawn(python_loses_a_stopped_file());
    roles.spawn(python_holds_a_stopped_file());
    roles.spawn(python_stops_its_file());
    all_end(roles).await;
}

async fn python_loses_a_stopped_file() {
    let (home, mut python, s, h) = with_python(R, false).await;
    python.takes(&home);
    let (at_s, _at_h) = s.meet(&h).await;
    let bytes = content(4 << 20);
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, &bytes, false).await;
    let at_h = python.meets(&h).await;
    python.order(&json!(["fault", "still", 2 << 20]));
    let (state, name) = (h.state().clone(), hold_id.clone());
    let act = tokio::spawn(async move { at_h.deliver_hold(&state, &id(S), &name).await });
    python.order(&json!(["stands_still"]));
    assert!(s.state().stop_hold(&hold_id).unwrap());
    // R has the last word, so H can't confirm it yet.
    let said = at_s.settle_hold(s.state(), &hold_id).await.unwrap();
    assert_eq!(said, None);
    assert_eq!(s.placement(&hold_id).state, HoldState::Stopping);
    python.order(&json!(["goes_on"]));
    assert_eq!(act.await.unwrap().unwrap(), None);
    assert_eq!(walk(&home.path().join("inbox")), 0);
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Gone);
    assert_eq!((h.held(), h.private_files()), (0, 0));
}

async fn python_holds_a_stopped_file() {
    let (_home, mut python, r, s) = with_python(HOLDER, false).await;
    let bytes = content(4 << 20);
    for on_its_way in [false, true] {
        let at_s = python.meets(&s).await;
        let hold_id = place_over(&at_s, &s, &python.id, &id(R), &bytes, false).await;
        assert_eq!(python.order(&json!(["held"])), json!(1));
        if on_its_way {
            r.app.gate.most.store(2 << 20, Ordering::SeqCst);
            python.meets(&r).await;
            let (gate, state) = (r.app.gate.clone(), s.state().clone());
            let name = hold_id.clone();
            let stop = tokio::spawn(async move {
                gate.reached().await;
                assert!(state.stop_hold(&name).unwrap());
                let said = at_s.settle_hold(&state, &name).await.unwrap();
                assert_eq!(said, None);
                gate.open.send_replace(true);
            });
            let said = python.order(&json!(["deliver", id(S), hold_id]));
            assert_eq!(said, json!("later"));
            stop.await.unwrap();
            assert_eq!(s.placement(&hold_id).state, HoldState::Stopping);
        } else {
            assert!(s.state().stop_hold(&hold_id).unwrap());
        }
        assert_eq!(python.hears(&s, &hold_id).await, Some(HoldState::Gone));
        assert_eq!(python.order(&json!(["taken"])), json!([0, 0]));
        assert!(r.inbox().is_empty());
        assert_eq!(walk(&r.partials()), 0);
    }
}

async fn python_stops_its_file() {
    let (_home, mut python, r, h) = with_python(S, false).await;
    for on_its_way in [false, true] {
        let hold_id = python.places(4 << 20);
        python.meets(&h).await;
        let upload = json!(["upload", hold_id, false]);
        assert_eq!(python.order(&upload), json!("held"));
        let (stop, settle) = (json!(["stop", hold_id]), json!(["settle_hold", hold_id]));
        if on_its_way {
            r.app.gate.most.store(2 << 20, Ordering::SeqCst);
            let (at_h, _at_r) = h.meet(&r).await;
            let (state, there, name) = (h.state().clone(), python.id.clone(), hold_id.clone());
            let act = tokio::spawn(async move { at_h.deliver_hold(&state, &there, &name).await });
            r.app.gate.reached().await;
            python.order(&stop);
            assert_eq!(python.order(&settle), json!(null));
            r.app.gate.open.send_replace(true);
            assert_eq!(act.await.unwrap().unwrap(), None);
        } else {
            python.order(&stop);
        }
        assert_eq!(python.order(&settle), json!("gone"));
        assert_eq!((h.held(), h.private_files()), (0, 0));
        assert!(r.inbox().is_empty());
        assert_eq!(walk(&r.partials()), 0);
    }
}

/// The connection ends in the middle of a file, on each of its two ways. The
/// next attempt brings only the rest.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_go_on_after_a_cut() {
    let mut roles = tokio::task::JoinSet::new();
    roles.spawn(python_picks_up_the_rest());
    roles.spawn(python_holds_and_brings_the_rest());
    roles.spawn(python_sends_the_rest());
    all_end(roles).await;
}

/// Of these, 5 MiB arrive before the cut.
const LONG: usize = (9 << 20) + 77;

async fn python_picks_up_the_rest() {
    let (home, mut python, s, h) = with_python(R, false).await;
    python.takes(&home);
    let bytes = content(LONG);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, &bytes, false).await;
    python.order(&json!(["fault", "cut", 5 << 20]));
    let sealed = s.placement(&hold_id).sealed_bytes;
    let mut before = 0;
    for whole in [false, true] {
        let at_h = python.meets(&h).await;
        let said = at_h.deliver_hold(h.state(), &id(S), &hold_id).await;
        let came = python.order(&json!(["opened"])).as_u64().unwrap();
        if whole {
            assert_eq!(said.unwrap(), Some(Outcome::Saved));
            assert_eq!(before + came, sealed, "it opened a part twice");
        } else {
            assert!(!matches!(said, Ok(Some(_))), "{said:?}");
            assert!((4 << 20..5 << 20).contains(&came), "{came}");
            before = came;
            assert!(saved(&home).is_empty());
        }
    }
    assert!(saved(&home) == [bytes]);
    assert_eq!(python.order(&json!(["asked"])), json!([0, 2]));
}

async fn python_holds_and_brings_the_rest() {
    let (_home, mut python, r, s) = with_python(HOLDER, false).await;
    let bytes = content(LONG);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&bytes).unwrap();
    let placed = place_at(&s, &python.id, &file);
    python.order(&json!(["fault", "cut", 5 << 20]));
    let at_s = python.meets(&s).await;
    let first = hand_over(&at_s, &s, &placed.hold_id, &file).await;
    assert!(!matches!(first, Ok(Some(_))), "{first:?}");
    // It counts what it lets come, and after the cut only what came.
    until("the last save of the Python holder", || {
        python.order(&json!(["received"])) == json!(5 << 20)
    })
    .await;
    let at_s = python.meets(&s).await;
    let second = hand_over(&at_s, &s, &placed.hold_id, &file).await;
    assert_eq!(second.unwrap().unwrap().state, HoldState::Held);
    let came = python.order(&json!(["received"]));
    assert_eq!(came, json!(placed.sealed_bytes), "it began again");

    r.app.gate.most.store(5 << 20, Ordering::SeqCst);
    python.meets(&r).await;
    let (gate, endpoint) = (r.app.gate.clone(), r.endpoint.clone());
    let cut = tokio::spawn(async move {
        gate.reached().await;
        endpoint.close().await;
        gate.open.send_replace(true);
    });
    let deliver = json!(["deliver", id(S), placed.hold_id]);
    assert_eq!(python.order(&deliver), json!(null));
    cut.await.unwrap();
    until("the end of the first attempt", || {
        r.app.reports.lock().unwrap().len() == 1 && Arc::strong_count(r.state()) == 1
    })
    .await;
    let r = r.restart(None).await;
    python.meets(&r).await;
    assert_eq!(python.order(&deliver), json!("saved"));
    assert!(r.inbox() == [("private.txt".into(), bytes)]);
    let came = r.app.gate.seen.load(Ordering::SeqCst);
    assert!(came <= LONG as u64 - (4 << 20), "{came}");
}

async fn python_sends_the_rest() {
    let (_home, mut python, r, h) = with_python(S, false).await;
    let hold_id = python.places(LONG);
    h.state().set_hold_rate(None, Some(4 << 20)).unwrap();
    python.meets(&h).await;
    let (state, endpoint) = (h.state().clone(), h.endpoint.clone());
    let (there, name) = (python.id.clone(), hold_id.clone());
    let cut = tokio::spawn(async move {
        until("half of the upload", || {
            let came = state.hold_received(&there, &name).unwrap();
            came.is_some_and(|came| came >= 4 << 20)
        })
        .await;
        endpoint.close().await;
    });
    let upload = json!(["upload", hold_id, false]);
    assert_eq!(python.order(&upload), json!(null));
    cut.await.unwrap();
    // A dead process writes nothing, but here the first attempt works on until it sees the end.
    until("the end of the first attempt", || {
        Arc::strong_count(h.state()) == 1
    })
    .await;
    let h = h.restart(None).await;
    python.meets(&h).await;
    assert_eq!(python.order(&upload), json!("held"));
    let came = h.state().hold_received(&python.id, &hold_id).unwrap();
    assert!(came.unwrap() < 10 << 20, "it began again: {came:?}");
    let (at_h, _at_r) = h.meet(&r).await;
    let said = at_h.deliver_hold(h.state(), &python.id, &hold_id).await;
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    assert!(r.inbox() == [("private.txt".into(), vec![b'x'; LONG])]);
}

/// The answer to `commit`, or the result of R, gets lost after the other side
/// wrote it down. Whoever asked hears it the next time, and nothing happens twice.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_ask_again_after_a_lost_answer() {
    let mut roles = tokio::task::JoinSet::new();
    roles.spawn(python_says_again_that_it_saved());
    roles.spawn(python_says_again_that_it_holds());
    roles.spawn(python_asks_again_what_is_held());
    all_end(roles).await;
}

async fn python_says_again_that_it_saved() {
    let (home, mut python, s, h) = with_python(R, false).await;
    python.takes(&home);
    let (at_s, _at_h) = s.meet(&h).await;
    let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, b"secret", false).await;
    python.order(&json!(["fault", "lose", "ended"]));
    let at_h = python.meets(&h).await;
    let lost = at_h.deliver_hold(h.state(), &id(S), &hold_id).await;
    assert!(!matches!(lost, Ok(Some(_))), "{lost:?}");
    assert_eq!((h.held(), saved(&home)), (1, vec![b"secret".to_vec()]));
    python.order(&json!(["opened"]));
    let at_h = python.meets(&h).await;
    let said = at_h.deliver_hold(h.state(), &id(S), &hold_id).await;
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    assert_eq!(python.order(&json!(["opened"])), json!(0));
    assert_eq!(python.order(&json!(["asked"])), json!([0, 1]));
    assert_eq!(saved(&home), [b"secret"]);
    assert_eq!(s.settle(&h, &hold_id).await, HoldState::Saved);
}

async fn python_says_again_that_it_holds() {
    let (_home, mut python, r, s) = with_python(HOLDER, false).await;
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"secret").unwrap();
    let placed = place_at(&s, &python.id, &file);
    python.order(&json!(["fault", "lose", "held"]));
    let at_s = python.meets(&s).await;
    let lost = hand_over(&at_s, &s, &placed.hold_id, &file).await;
    assert!(!matches!(lost, Ok(Some(_))), "{lost:?}");
    assert_eq!(python.order(&json!(["held"])), json!(1));
    assert_ne!(s.placement(&placed.hold_id).state, HoldState::Held);
    let at_s = python.meets(&s).await;
    let said = hand_over(&at_s, &s, &placed.hold_id, &file).await;
    assert_eq!(said.unwrap().unwrap().state, HoldState::Held);
    let came = python.order(&json!(["received"]));
    assert_eq!(came, json!(placed.sealed_bytes), "it came again");

    // As H it asks R again.
    python.order(&json!(["fault", "lose", "ended"]));
    let deliver = json!(["deliver", id(S), placed.hold_id]);
    python.meets(&r).await;
    assert_eq!(python.order(&deliver), json!(null));
    assert_eq!(python.order(&json!(["held"])), json!(1));
    let came = r.app.gate.seen.load(Ordering::SeqCst);
    assert_eq!(python.order(&deliver), json!("saved"));
    assert_eq!(r.app.gate.seen.load(Ordering::SeqCst), came);
    assert_eq!(r.app.brought.lock().unwrap().len(), 1);
    assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
    assert_eq!(
        python.hears(&s, &placed.hold_id).await,
        Some(HoldState::Saved)
    );
}

async fn python_asks_again_what_is_held() {
    let (_home, mut python, r, h) = with_python(S, false).await;
    let hold_id = python.places(2048);
    python.meets(&h).await;
    python.order(&json!(["fault", "lose", "held"]));
    let upload = json!(["upload", hold_id, false]);
    assert_eq!(python.order(&upload), json!(null));
    assert_eq!(h.held(), 1);
    let came = h.state().hold_received(&python.id, &hold_id).unwrap();
    assert_eq!(python.order(&upload), json!("held"));
    let after = h.state().hold_received(&python.id, &hold_id).unwrap();
    assert_eq!(after, came);
    let (at_h, _at_r) = h.meet(&r).await;
    let said = at_h.deliver_hold(h.state(), &python.id, &hold_id).await;
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    // H lost the file, so only the signed result can say this. It gets lost once.
    python.order(&json!(["fault", "lose", "ended"]));
    let settle = json!(["settle_hold", hold_id]);
    assert_eq!(python.order(&settle), json!(null));
    assert_eq!(python.order(&settle), json!("saved"));
}

/// R says no, and later takes its permission back. S hears each from H, signed by R.
#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_pass_on_a_signed_no() {
    let mut roles = tokio::task::JoinSet::new();
    roles.spawn(python_says_no());
    roles.spawn(python_passes_on_a_no());
    roles.spawn(python_hears_a_no());
    all_end(roles).await;
}

async fn python_says_no() {
    let (home, mut python, s, h) = with_python(R, false).await;
    python.takes(&home);
    // It tells only a holder that it knows why.
    python.is_paired_with(&h);
    python.order(&json!(["says", "no"]));
    let (at_s, _at_h) = s.meet(&h).await;
    for (outcome, state) in [
        (Outcome::Declined, HoldState::Declined),
        (Outcome::Withdrawn, HoldState::Withdrawn),
    ] {
        let hold_id = place_over(&at_s, &s, &id(HOLDER), &python.id, b"secret", false).await;
        if outcome == Outcome::Withdrawn {
            python.order(&json!(["choose", id(S), [], false]));
        }
        let at_h = python.meets(&h).await;
        let said = at_h.deliver_hold(h.state(), &id(S), &hold_id).await;
        assert_eq!(said.unwrap(), Some(outcome));
        assert_eq!(s.settle(&h, &hold_id).await, state);
        assert!(s.placement(&hold_id).result.is_some());
        assert_eq!((h.held(), h.private_files()), (0, 0));
    }
    assert!(saved(&home).is_empty());
    assert_eq!(python.order(&json!(["asked"])), json!([0, 1]));
}

async fn python_passes_on_a_no() {
    let (_home, mut python, r, s) = with_python(HOLDER, false).await;
    let link = Link::new(python.id.clone(), Mode::Push);
    r.state().import_paired(link, "Phone", 1).unwrap();
    *r.app.refuses.lock().unwrap() = Some(DeclineReason::UserDeclined);
    for (word, state) in [
        ("declined", HoldState::Declined),
        ("withdrawn", HoldState::Withdrawn),
    ] {
        let at_s = python.meets(&s).await;
        let hold_id = place_over(&at_s, &s, &python.id, &id(R), b"secret", false).await;
        if word == "withdrawn" {
            r.choose(S, None);
        }
        python.meets(&r).await;
        let deliver = json!(["deliver", id(S), hold_id]);
        assert_eq!(python.order(&deliver), json!(word));
        assert_eq!(python.hears(&s, &hold_id).await, Some(state));
        assert!(s.placement(&hold_id).result.is_some());
        assert_eq!(python.order(&json!(["held"])), json!(0));
    }
    assert!(r.inbox().is_empty());
}

async fn python_hears_a_no() {
    let (_home, mut python, r, h) = with_python(S, false).await;
    r.pair(HOLDER);
    *r.app.refuses.lock().unwrap() = Some(DeclineReason::UserDeclined);
    for (outcome, word) in [
        (Outcome::Declined, "declined"),
        (Outcome::Withdrawn, "withdrawn"),
    ] {
        let hold_id = python.places(2048);
        python.meets(&h).await;
        let upload = json!(["upload", hold_id, false]);
        assert_eq!(python.order(&upload), json!("held"));
        if outcome == Outcome::Withdrawn {
            r.state().choose_holders(&id(R), &python.id, None).unwrap();
        }
        let (at_h, _at_r) = h.meet(&r).await;
        let said = at_h.deliver_hold(h.state(), &python.id, &hold_id).await;
        assert_eq!(said.unwrap(), Some(outcome));
        let settle = json!(["settle_hold", hold_id]);
        assert_eq!(python.order(&settle), json!(word));
    }
    assert!(r.inbox().is_empty());
}

// Three holders, with the Python peer in each of the three roles.

#[tokio::test(flavor = "multi_thread")]
async fn rust_and_python_share_three_holders() {
    let mut roles = tokio::task::JoinSet::new();
    roles.spawn(python_picks_up_one_of_three());
    roles.spawn(python_is_one_of_three_and_lies());
    roles.spawn(python_leaves_three_copies());
    all_end(roles).await;
}

/// Another Rust holder, which takes files of this sender.
async fn holder_for(seed: u8, python_sender: Option<&mut Python>) -> Device {
    let h = Device::new(seed).await;
    match python_sender {
        Some(python) => python.is_paired_with(&h),
        None => h.pair(S),
    }
    h.state().open_hold_room(Some(room(1 << 30))).unwrap();
    h
}

async fn python_picks_up_one_of_three() {
    for no in [false, true] {
        let (home, mut python, s, first) = with_python(R, true).await;
        python.takes(&home);
        let (second, third) = (holder_for(10, None).await, holder_for(11, None).await);
        let bytes = content((1 << 20) + 5);
        let mut ids = Vec::new();
        for h in [&first, &second, &third] {
            let (at_s, _at_h) = s.meet(h).await;
            let there = id(h.seed);
            ids.push(place_over(&at_s, &s, &there, &python.id, &bytes, false).await);
        }
        // The first is gone for good.
        first.serving.abort();
        first.close().await;
        if no {
            python.order(&json!(["says", "no"]));
        }
        let outcome = if no {
            Outcome::Declined
        } else {
            Outcome::Saved
        };
        for (h, hold_id) in [(&second, &ids[1]), (&third, &ids[2])] {
            let at_h = python.meets(h).await;
            let said = at_h.deliver_hold(h.state(), &id(S), hold_id).await;
            assert_eq!(said.unwrap(), Some(outcome));
            assert_eq!((h.held(), h.private_files()), (0, 0));
        }
        assert_eq!(python.order(&json!(["asked"])), json!([0, 1]));
        assert!(saved(&home) == if no { vec![] } else { vec![bytes] });
    }
}

/// It says that the file was saved, with a result of another copy. Nobody believes it.
async fn python_is_one_of_three_and_lies() {
    let (_home, mut python, r, s) = with_python(HOLDER, true).await;
    let (second, third) = (holder_for(10, None).await, holder_for(11, None).await);
    let at_s = python.meets(&s).await;
    let lying = place_over(&at_s, &s, &python.id, &id(R), b"secret", false).await;
    let honest = place_file(&s, &second, b"secret").await;
    let last = place_file(&s, &third, b"secret").await;
    assert_eq!(s.copies(), [HoldState::Held; 3]);

    assert_eq!(
        second.deliver(&r, &honest).await.unwrap(),
        Some(Outcome::Saved)
    );
    assert_eq!(s.settle(&second, &honest).await, HoldState::Saved);
    let result = s.placement(&honest).result;
    let wrong = [
        json!({"state": "ended", "result": result}),
        json!({"state": "held", "sealed_blake3": "ab".repeat(32)}),
    ];
    for reply in wrong {
        python.order(&json!(["lies", "status", reply]));
        let said = at_s.settle_hold(s.state(), &lying).await.unwrap();
        assert_eq!(said, None);
        assert_eq!(s.placement(&lying).state, HoldState::Held);
    }
    python.order(&json!(["lies", "status", {}]));
    python.meets(&r).await;
    let deliver = json!(["deliver", id(S), lying]);
    assert_eq!(python.order(&deliver), json!("saved"));
    assert_eq!(
        third.deliver(&r, &last).await.unwrap(),
        Some(Outcome::Saved)
    );
    assert_eq!(r.app.brought.lock().unwrap().len(), 1, "asked once");
    assert_eq!(r.inbox(), [("private.txt".into(), b"secret".to_vec())]);
    assert_eq!(python.order(&json!(["held"])), json!(0));
}

async fn python_leaves_three_copies() {
    let (_home, mut python, r, first) = with_python(S, true).await;
    let second = holder_for(10, Some(&mut python)).await;
    let third = holder_for(11, Some(&mut python)).await;
    let holders = [&first, &second, &third];
    let mut ids = Vec::new();
    for h in holders {
        let ends = now_ms() + 3_600_000;
        let order = if ids.is_empty() {
            json!(2048)
        } else {
            json!(null)
        };
        let placed = python.order(&json!(["place_file", id(h.seed), id(R), ends, order]));
        ids.push(placed.as_str().unwrap().to_owned());
        python.meets(h).await;
        let upload = json!(["upload", ids.last(), false]);
        assert_eq!(python.order(&upload), json!("held"));
    }
    let copies = json!(["copies", id(R)]);
    assert_eq!(python.order(&copies), json!(["held", "held", "held"]));
    first.serving.abort();
    first.close().await;

    let there = python.id.clone();
    let (at_h, _at_r) = second.meet(&r).await;
    let said = at_h.deliver_hold(second.state(), &there, &ids[1]).await;
    assert_eq!(said.unwrap(), Some(Outcome::Saved));
    python.meets(&r).await;
    assert_eq!(python.order(&json!(["result", ids[1]])), json!("saved"));
    // Its app stops the others. The one that is gone may still hear it.
    assert_eq!(python.order(&json!(["stop_copies", id(R)])), json!(2));
    python.meets(&third).await;
    assert_eq!(python.order(&json!(["settle_hold", ids[2]])), json!("gone"));
    assert_eq!((third.held(), third.private_files()), (0, 0));
    assert_eq!(python.order(&copies), json!(["stopping", "saved", "gone"]));
    assert_eq!(r.inbox(), [("private.txt".into(), vec![b'x'; 2048])]);
}

/// Over a `Node`, which every network can reach.
#[tokio::test]
async fn a_node_gives_no_permission_for_any_under_another_policy_than_auto() {
    let r = Receiver::routed(RoutePolicy::DirectOnly, true, FolderOptions::default()).await;
    let s = Receiver::as_peer(NodeOptions::default(), true, FolderOptions::default()).await;
    for peer in [&r, &s] {
        *peer.host.experiments.lock().unwrap() = vec![X_PEERDROP_HOLD.into()];
    }
    let link = Link::new(r.node.id(), Mode::Push);
    s.host.state.import_paired(link, "Phone", 1).unwrap();
    let me = r.node.id();
    let chosen = r
        .host
        .state
        .choose_holders(&me, &s.node.id(), Some(choice(true)));
    chosen.unwrap();
    let link = r.link(Mode::Push, None).await;
    let mut addr = EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = s.node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let about = profile();
    let session = Session::open_with(conn, s.node.id(), Some(&about), &[X_PEERDROP_HOLD]);
    let _ours = session.await.unwrap().keep(s.host.clone()).unwrap();
    until("the session of the recipient", || {
        r.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let at_r = r.host.sessions.lock().unwrap().pop().unwrap();
    let key = r.node.endpoint().secret_key().clone();
    let settled = tokio::time::timeout(SOON, at_r.settle_holding(&r.host.state, &key));
    let settled = settled.await.unwrap();
    assert!(matches!(settled, Err(Error::Unsupported(_))), "{settled:?}");
    let given = s.host.state.hold_permissions(&me).unwrap();
    let holders: Vec<_> = given.into_iter().map(|(_, p)| p.holder).collect();
    assert_eq!(holders, [Holder::Named(id(HOLDER))]);
}
