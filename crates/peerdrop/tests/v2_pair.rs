//! Pairing (v2 §11.3), over loopback: the scenarios of `pairing-v2.json`, which
//! the Python peer plays too, and what a peer that breaks the rules gets.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "v2_pair/model.rs"]
mod model;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Receiver, SOON, files_in, until};
use iroh::endpoint::{Connection, QuicTransportConfig, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, RelayUrl, SecretKey};
use iroh_relay::server::{RelayConfig, ServerConfig};
use n0_future::boxed::BoxFuture;
use n0_future::future::FutureExt;
use n0_future::join_all;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::token::{Grant, Policy, Secret, Token};
use peerdrop::v2::capability::X_PAKE_PAIR;
use peerdrop::v2::{
    self, Code, FrameLimits, Frames, Hello, Limits, Message, PairAs, PairBy, PairRequest,
    PairedPeer, Trust,
};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Error, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, Outgoing,
    ReceiveReport, SendOptions, SendReport, Server,
};
use serde_json::Value;

const MINUTE: Duration = Duration::from_secs(60);

fn fixture() -> Value {
    load("pairing-v2")
}

fn load(name: &str) -> Value {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol/fixtures");
    let file = format!("{folder}/{name}.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("text: {value}"))
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// What a person answers, in a step.
#[derive(Clone, Default)]
struct Answer {
    says: String,
    label: Option<String>,
    /// Another device than the one shown, as a person might pick by mistake.
    replace: Option<String>,
}

impl Answer {
    fn of(step: &Value, device: &str) -> Self {
        let says = step["says"][device].as_str().unwrap_or("yes");
        Self {
            says: says.into(),
            label: step["label"][device].as_str().map(str::to_owned),
            replace: None,
        }
    }

    /// `shown` is the device that the question named, if any.
    fn how(&self, shown: Option<&PairedPeer>) -> PairAs {
        let shown = shown.map(|p| p.peer.clone());
        PairAs {
            label: self.label.clone(),
            replace: (self.says == "replace")
                .then(|| self.replace.clone().or(shown))
                .flatten(),
        }
    }
}

/// An app that takes nothing from strangers.
struct Person {
    /// Whether strangers see it. It hides from them at first.
    visible: AtomicBool,
    /// How many peers asked who it is.
    greeted: AtomicUsize,
    name: String,
    state: Arc<State>,
    home: Arc<tempfile::TempDir>,
    pairing: Mutex<Option<PairBy>>,
    /// The one peer that may pair, if only one may.
    only: Mutex<Option<String>>,
    /// The secret that a link has to prove before anyone is asked, if any.
    secret: Mutex<Option<Secret>>,
    /// By the id of the other peer.
    answers: Mutex<HashMap<String, Answer>>,
    requests: Mutex<Vec<PairRequest>>,
    paired: Mutex<Vec<PairedPeer>>,
    /// How long it has to answer.
    answer_within: Mutex<Duration>,
    /// What it says to the next offers: `yes`, `no` or `waits`.
    to_offers: Mutex<String>,
    /// What happens just before the next yes to an offer.
    before_yes: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    asked: Mutex<Vec<Incoming>>,
    sessions: Mutex<Vec<v2::Persistent>>,
    share: Mutex<Vec<Outgoing>>,
    /// Whether that needs no token.
    shares_openly: AtomicBool,
}

impl Person {
    fn profile(&self) -> Profile {
        Profile {
            app: "test".into(),
            device_name: self.name.clone(),
            ..Profile::default()
        }
    }
}

impl Host for Person {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, peer: &str, _: bool) -> Option<Profile> {
        self.greeted.fetch_add(1, Ordering::Relaxed);
        let visible = self.visible.load(Ordering::Relaxed);
        let shown = visible || self.state.paired(peer).unwrap().is_some();
        shown.then(|| Person::profile(self))
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        if offer.paired.is_none() && offer.token.is_none() {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let folder = Folder::open(self.home.path().join("inbox"), FolderOptions::default());
        let delivery = folder.unwrap().delivery(&offer.peer, &offer.delivery_id);
        self.asked.lock().unwrap().push(offer);
        let says = self.to_offers.lock().unwrap().clone();
        let before_yes = self.before_yes.lock().unwrap().take();
        Box::pin(async move {
            if let Some(happens) = before_yes {
                happens();
            }
            match says.as_str() {
                "yes" => Ok(Accepted::new(Box::new(delivery), peerdrop::Cancel::never())),
                "no" => Err(DeclineReason::UserDeclined),
                _ => std::future::pending().await,
            }
        })
    }

    fn answer_within(&self) -> Duration {
        *self.answer_within.lock().unwrap()
    }

    fn connected(&self, session: v2::Persistent) {
        self.sessions.lock().unwrap().push(session);
    }

    fn received(&self, _: ReceiveReport) {}

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        let may = token.is_some() || self.shares_openly.load(Ordering::Relaxed);
        let items = may.then(|| self.share.lock().unwrap().clone());
        Box::pin(async { items.ok_or(DeclineReason::Unauthorized) })
    }

    fn pairing(&self) -> Option<PairBy> {
        *self.pairing.lock().unwrap()
    }

    fn pairing_for(&self, peer: &str) -> Option<PairBy> {
        let only = self.only.lock().unwrap().clone();
        only.is_none_or(|only| only == peer)
            .then(|| self.pairing())
            .flatten()
    }

    fn pair(&self, request: PairRequest) -> BoxFuture<Result<(Profile, PairAs), DeclineReason>> {
        // As a host without a person: the link's secret is the yes.
        if let Some(secret) = self.secret.lock().unwrap().as_ref() {
            let proof = request.link_proof.as_ref();
            if !proof.is_some_and(|proof| proof.proves(secret)) {
                self.requests.lock().unwrap().push(request);
                return Box::pin(async { Err(DeclineReason::Unauthorized) });
            }
        }
        let answer = self.answers.lock().unwrap()[&request.peer].clone();
        let how = answer.how(request.key_changed.as_ref());
        self.requests.lock().unwrap().push(request);
        let profile = Person::profile(self);
        Box::pin(async move {
            match answer.says.as_str() {
                "no" => Err(DeclineReason::UserDeclined),
                "waits" => std::future::pending().await,
                _ => Ok((profile, how)),
            }
        })
    }

    fn paired(&self, peer: PairedPeer) {
        self.paired.lock().unwrap().push(peer);
    }
}

struct Device {
    node: Node,
    person: Arc<Person>,
    key: [u8; 32],
    task: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new(name: &str) -> Self {
        let home = Arc::new(tempfile::tempdir().unwrap());
        Self::start(name, home, fresh_key(), None).await
    }

    async fn start(
        name: &str,
        home: Arc<tempfile::TempDir>,
        key: [u8; 32],
        port: Option<u16>,
    ) -> Self {
        let options = NodeOptions {
            key: Some(key),
            port,
            ..NodeOptions::default()
        };
        Self::start_with(name, home, options).await
    }

    async fn start_with(name: &str, home: Arc<tempfile::TempDir>, options: NodeOptions) -> Self {
        let state = State::new(Files::open(home.path().join("state")).unwrap());
        Self::start_on(state, name, home, options).await
    }

    async fn start_on(
        state: State,
        name: &str,
        home: Arc<tempfile::TempDir>,
        options: NodeOptions,
    ) -> Self {
        let (key, port) = (options.key.unwrap(), options.port);
        let start = async || loop {
            match Node::start(options.clone()).await {
                // The last connections of the old process may hold it still.
                Err(_) if port.is_some() => tokio::time::sleep(Duration::from_millis(50)).await,
                started => break started.unwrap(),
            }
        };
        let node = tokio::time::timeout(SOON, start()).await.unwrap();
        let person = Arc::new(Person {
            visible: AtomicBool::new(false),
            greeted: AtomicUsize::new(0),
            name: name.into(),
            state: Arc::new(state),
            home,
            pairing: Mutex::default(),
            only: Mutex::default(),
            secret: Mutex::default(),
            answers: Mutex::default(),
            requests: Mutex::default(),
            paired: Mutex::default(),
            answer_within: Mutex::new(MINUTE),
            to_offers: Mutex::default(),
            before_yes: Mutex::default(),
            asked: Mutex::default(),
            sessions: Mutex::default(),
            share: Mutex::default(),
            shares_openly: AtomicBool::new(false),
        });
        let task = tokio::spawn({
            let (node, person) = (node.clone(), person.clone());
            async move { node.serve(person).await }
        });
        Self {
            node,
            person,
            key,
            task,
        }
    }

    /// Its process starts again, at the same place.
    async fn restart(self) -> Self {
        let sockets = self.node.endpoint().bound_sockets();
        let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
        self.task.abort();
        let _ = self.task.await;
        // Each holds its connection, and that the port.
        self.person.sessions.lock().unwrap().clear();
        self.node.close().await;
        drop(self.node);
        let (name, home) = (&self.person.name, self.person.home.clone());
        Self::start(name, home, self.key, Some(port)).await
    }

    async fn link(&self) -> Link {
        self.node.link(Mode::Push, None).await
    }

    fn state(&self) -> &Arc<State> {
        &self.person.state
    }

    fn open(&self, by: PairBy) {
        *self.person.pairing.lock().unwrap() = Some(by);
    }

    fn open_code(&self) -> Code {
        let code = self.state().open_code(X_PAKE_PAIR, MINUTE, &HashSet::new());
        code.unwrap()
    }

    fn trusts(&self) -> BTreeSet<String> {
        let peers = self.state().peers().unwrap().into_iter();
        let paired = peers.filter(|peer| peer.trust == Trust::Paired);
        paired.map(|peer| peer.peer).collect()
    }
}

/// Pairs both, whose people say yes.
async fn befriend(guest: &Device, host: &Device) {
    pair_as(guest, host, Answer::default()).await.unwrap();
    let id = guest.node.id();
    until("the host knows", || host.trusts().contains(&id)).await;
}

/// `guest` pairs with `host`, whose person answers `theirs`.
async fn pair_as(guest: &Device, host: &Device, theirs: Answer) -> Result<PairedPeer, Error> {
    host.open(PairBy::Qr);
    let answers = &host.person.answers;
    answers.lock().unwrap().insert(guest.node.id(), theirs);
    let link = host.link().await;
    let pairing = guest.node.pair(&link, SOON, guest.state(), None).await;
    let (profile, how) = (guest.person.profile(), PairAs::default());
    pairing?.confirm(guest.state(), &profile, how).await
}

/// Where the record of a paired peer says that it is.
#[cfg(feature = "lan-tcp")]
fn kept(on: &Device, peer: &Device) -> Link {
    let record = on.state().paired(&peer.node.id()).unwrap().unwrap();
    let record = serde_json::to_value(record).unwrap();
    v2::link::parse(text(&record["link"])).unwrap()
}

/// UDP reaches nobody here. Two devices pair over TCP, and then each still
/// reaches the other by its id, though one never had a link of the other.
#[cfg(feature = "lan-tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn paired_devices_reach_each_other_over_tcp() {
    let device = async |name: &str, lan_tcp| {
        let options = NodeOptions {
            key: Some(fresh_key()),
            lan_tcp,
            ..NodeOptions::default()
        };
        Device::start_with(name, Arc::new(tempfile::tempdir().unwrap()), options).await
    };
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let (host, guest) = (device("desk", true).await, device("laptop", true).await);
    host.open(PairBy::Code);
    let code = host.open_code();
    let answers = &host.person.answers;
    answers
        .lock()
        .unwrap()
        .insert(guest.node.id(), Answer::default());
    let mut link = host.link().await;
    link.addrs = vec![silent.local_addr().unwrap()];
    let pairing = guest.node.pair(&link, SOON, guest.state(), Some(&code));
    let (profile, how) = (guest.person.profile(), PairAs::default());
    let pairing = pairing.await.unwrap();
    pairing.confirm(guest.state(), &profile, how).await.unwrap();
    for (one, other) in [(&host, &guest), (&guest, &host)] {
        assert_eq!(kept(one, other).lan_tcp, other.node.lan_tcp_addresses());
        let to = other.node.id();
        let session = one.node.connect_paired(one.state(), &to, SOON, &profile);
        session.await.unwrap().close();
    }
    // A pairing over the usual way tells it too, and only who has it on.
    let phone = device("phone", false).await;
    pair_as(&phone, &host, Answer::default()).await.unwrap();
    assert_eq!(kept(&phone, &host).lan_tcp, host.node.lan_tcp_addresses());
    assert!(kept(&host, &phone).lan_tcp.is_empty());
}

/// An app may listen without a node. What it says replaces what its link said.
#[cfg(feature = "lan-tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_without_a_node_says_where_it_listens() {
    let host = Device::new("desk").await;
    let options = NodeOptions {
        key: Some(fresh_key()),
        lan_tcp: true,
        ..NodeOptions::default()
    };
    let home = Arc::new(tempfile::tempdir().unwrap());
    let guest = Device::start_with("laptop", home, options).await;
    let tcp = peerdrop::lan_tcp::LanTcp::bind(&host.key, "127.0.0.1:0".parse().unwrap()).unwrap();
    let (serving, person) = (tcp.clone(), host.person.clone());
    let task = tokio::spawn(async move { serving.serve(person).await });
    host.open(PairBy::Qr);
    let (answers, yes) = (&host.person.answers, Answer::default());
    answers.lock().unwrap().insert(guest.node.id(), yes);

    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let outdated = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut link = Link::new(tcp.id(), Mode::Push);
    link.addrs = vec![silent.local_addr().unwrap()];
    link.lan_tcp = vec![outdated.local_addr().unwrap(), tcp.addr().unwrap()];
    let pairing = guest.node.pair(&link, SOON, guest.state(), None);
    let (profile, how) = (guest.person.profile(), PairAs::default());
    let pairing = pairing.await.unwrap();
    pairing.confirm(guest.state(), &profile, how).await.unwrap();
    assert_eq!(kept(&guest, &host).lan_tcp, [tcp.addr().unwrap()]);
    tcp.close().await;
    task.await.unwrap();
}

/// A paired device may say that it listens where others do. This device then
/// goes there, but says nothing that is for the paired one.
#[cfg(feature = "lan-tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_that_names_others_gets_nothing_said_to_them() {
    let device = async |name: &str| {
        let options = NodeOptions {
            key: Some(fresh_key()),
            lan_tcp: true,
            ..NodeOptions::default()
        };
        Device::start_with(name, Arc::new(tempfile::tempdir().unwrap()), options).await
    };
    let (host, other) = (device("desk").await, device("other").await);
    let liar = common::node(None).await;
    let other_program = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut addrs = vec!["192.0.2.1:9".to_owned()];
    addrs.push(other_program.local_addr().unwrap().to_string());
    addrs.extend(
        other
            .node
            .lan_tcp_addresses()
            .iter()
            .map(ToString::to_string),
    );
    let first = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let (mut stream, _) = other_program.accept().await.unwrap();
        // One TLS record, whose head ends in its length.
        let mut said = vec![0; 5];
        stream.read_exact(&mut said).await.unwrap();
        let len = u16::from_be_bytes([said[3], said[4]]);
        said.resize(5 + usize::from(len), 0);
        stream.read_exact(&mut said[5..]).await.unwrap();
        said
    });

    host.open(PairBy::Qr);
    let answers = &host.person.answers;
    let yes = Answer::default();
    answers.lock().unwrap().insert(liar.id(), yes);
    let pair = |addrs: &[String]| {
        let said = serde_json::json!({"type": "x-pair", "device_name": "b", "x-lan-tcp": addrs});
        read(&said)
    };
    pair(&vec!["192.168.1.2:9".to_owned(); 17]).unwrap_err();
    let said = answer_to(&host, &liar, pair(&addrs).unwrap()).await;
    assert!(matches!(said, Some(Message::Pair(_))), "{said:?}");
    let id = liar.id();
    liar.close().await;

    let within = Duration::from_secs(5);
    let reached = host.node.probe_paired(host.state(), &id, within);
    assert!(!matches!(reached.await, Ok(Some(_))));
    // The start of a TLS handshake, which names neither device. The library
    // checks the wanted id as a name in two parts, which must not go out.
    let said = tokio::time::timeout(SOON, first).await.unwrap().unwrap();
    assert_eq!(said[..2], [22, 3]);
    let has = |what: &[u8]| said.windows(what.len()).any(|part| part == what);
    for id in [&id, &host.node.id()] {
        let key: iroh::EndpointId = id.parse().unwrap();
        assert!(!has(key.as_bytes()) && !has(b"invalid"));
        assert!(!has(&id.as_bytes()[..32]) && !has(&id.as_bytes()[32..]));
    }
    assert_eq!(other.person.greeted.load(Ordering::Relaxed), 0);
    // The same address does work for who listens there.
    let mut link = other.link().await;
    link.addrs.clear();
    host.node.probe_v2(&link, SOON).await.unwrap();
    assert_eq!(other.person.greeted.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_new_key_replaces_only_the_device_that_the_person_saw() {
    let host = Device::new("desk").await;
    let (old, other) = (Device::new("laptop").await, Device::new("phone").await);
    befriend(&old, &host).await;
    befriend(&other, &host).await;
    let new = Device::new("laptop").await;
    let replace = |device: Option<&Device>| Answer {
        says: "replace".into(),
        replace: device.map(|d| d.node.id()),
        ..Answer::default()
    };
    // The person picked another device than the one the question named.
    let ended = pair_as(&new, &host, replace(Some(&other))).await;
    assert!(matches!(
        ended,
        Err(Error::Declined(DeclineReason::Unauthorized))
    ));
    let both = BTreeSet::from([old.node.id(), other.node.id()]);
    assert_eq!(host.trusts(), both);
    pair_as(&new, &host, replace(None)).await.unwrap();
    let now = BTreeSet::from([new.node.id(), other.node.id()]);
    until("the new key took the place", || host.trusts() == now).await;
}

fn fresh_key() -> [u8; 32] {
    *blake3::hash(Secret::generate().expose().as_bytes()).as_bytes()
}

struct Play {
    devices: BTreeMap<String, Device>,
    /// The ids, also of devices that have a new key since.
    ids: HashMap<String, String>,
}

impl Play {
    async fn new(names: &Value) -> Self {
        let mut play = Self {
            devices: BTreeMap::new(),
            ids: HashMap::new(),
        };
        for (who, name) in names.as_object().unwrap() {
            let device = Device::new(text(name)).await;
            play.ids.insert(who.clone(), device.node.id());
            play.devices.insert(who.clone(), device);
        }
        play
    }

    async fn step(&mut self, step: &Value) {
        let who = step["who"].as_str();
        match text(&step["do"]) {
            "pair" => {
                let ended = self.pair(step, None).await;
                assert_eq!(ended, text(&step["ends"]));
                let (starts, accepts) = (who.unwrap(), text(&step["with"]));
                if ended == "key_changed" {
                    return;
                }
                let warned = self.devices[accepts].person.requests.lock().unwrap();
                let warned = warned
                    .last()
                    .is_some_and(|r| r.peer == self.ids[starts] && r.key_changed.is_some());
                let expected = list(&step["warned"]).iter().any(|w| w == accepts);
                assert_eq!(warned, expected, "the warning");
            }
            "probe" => {
                let (from, of) = (
                    &self.devices[who.unwrap()],
                    &self.devices[text(&step["of"])],
                );
                let id = of.node.id();
                // Trusted ones are found with what was kept of them.
                let found = match from.state().paired(&id).unwrap() {
                    Some(_) => from.node.probe_paired(from.state(), &id, SOON).await,
                    None => from.node.probe_v2(&of.link().await, SOON).await,
                };
                let name = found.unwrap().map(|found| found.profile.device_name);
                let expected = (step["hears"] == "profile").then(|| of.person.name.clone());
                assert_eq!(name, expected);
            }
            "offer" => self.offer(step).await,
            "trusts" => {
                for (who, peers) in step["who"].as_object().into_iter().flatten() {
                    let peers = list(peers).iter().map(|peer| self.ids[text(peer)].clone());
                    assert_eq!(self.devices[who].trusts(), peers.collect(), "{who}");
                }
                for (who, count) in step["count"].as_object().into_iter().flatten() {
                    assert_eq!(self.devices[who].trusts().len() as u64, *count, "{who}");
                }
            }
            "unpair" => self.unpair(step),
            "new_key" => {
                let who = who.unwrap();
                let device = Device::new(&self.devices[who].person.name).await;
                let old = self.ids.insert(who.into(), device.node.id()).unwrap();
                self.ids.insert(format!("old {who}"), old);
                self.devices.insert(who.into(), device);
            }
            "restart" => {
                let who = who.unwrap();
                let device = self.devices.remove(who).unwrap().restart().await;
                self.devices.insert(who.into(), device);
            }
            "files" => {
                for (who, count) in step["who"].as_object().unwrap() {
                    let inbox = self.devices[who].person.home.path().join("inbox");
                    assert_eq!(files_in(&inbox).len() as u64, *count, "{who}");
                }
            }
            "at_once" => {
                let steps = list(&step["steps"]);
                let code = (step["one_code"] == true)
                    .then(|| self.devices[text(&steps[0]["with"])].open_code());
                let pairs = steps.iter().map(|one| self.pair(one, code.clone()));
                let ended = join_all(pairs).await;
                let paired = ended.iter().filter(|ended| **ended == "paired").count();
                let wins = step["wins"].as_u64().unwrap_or(steps.len() as u64);
                assert_eq!(paired as u64, wins, "{ended:?}");
            }
            other => panic!("a step this runner does not know: {other}"),
        }
    }

    fn unpair(&self, step: &Value) {
        let state = self.devices[text(&step["who"])].state();
        assert!(state.unpair(&self.ids[text(&step["of"])]).unwrap());
    }

    /// Plays both sides and both people. Returns how it ended for the one who
    /// started.
    async fn pair(&self, step: &Value, code: Option<Code>) -> &'static str {
        let (who, with) = (text(&step["who"]), text(&step["with"]));
        let (from, to) = (&self.devices[who], &self.devices[with]);
        let by_code = step["by"] == "code";
        to.open(if by_code { PairBy::Code } else { PairBy::Qr });
        let theirs = Answer::of(step, with);
        let answers = &to.person.answers;
        answers.lock().unwrap().insert(from.node.id(), theirs);
        let code = by_code.then(|| code.unwrap_or_else(|| to.open_code()));
        let link = to.link().await;
        let pairing = from.node.pair(&link, SOON, from.state(), code.as_ref());
        let pairing = match pairing.await {
            Ok(pairing) => pairing,
            Err(Error::Declined(_)) => return "declined",
            Err(error) => panic!("{error}"),
        };
        assert_eq!(pairing.number().is_some(), by_code);
        let number = pairing.number().map(str::to_owned);
        let ours = Answer::of(step, who);
        if ours.says == "no" {
            pairing.decline().await;
            return "declined";
        }
        let profile = from.person.profile();
        let ended = pairing
            .confirm(from.state(), &profile, ours.how(None))
            .await;
        {
            let requests = to.person.requests.lock().unwrap();
            let id = from.node.id();
            let request = requests.iter().rfind(|request| request.peer == id).unwrap();
            assert_eq!(request.number, number, "both see one number");
            let name = request.claims.device_name.as_ref();
            assert_eq!(name, Some(&from.person.name));
            assert_eq!(request.fingerprint, v2::fingerprint(&id.parse().unwrap()));
        }
        match ended {
            Ok(paired) => {
                assert_eq!(paired.peer, to.node.id());
                assert_eq!(paired.label, ours.label.unwrap_or(to.person.name.clone()));
                "paired"
            }
            Err(Error::Declined(_)) => "declined",
            Err(Error::KeyChanged(_)) => "key_changed",
            Err(error) => panic!("{error}"),
        }
    }

    async fn offer(&self, step: &Value) {
        let (from, to) = (
            &self.devices[text(&step["who"])],
            &self.devices[text(&step["to"])],
        );
        *to.person.to_offers.lock().unwrap() = text(&step["says"]).into();
        let asked = || to.person.asked.lock().unwrap().len();
        let before = asked();
        let (id, profile) = (to.node.id(), from.person.profile());
        let expected = text(&step["ends"]);
        let trusted = from.state().paired(&id).unwrap().is_some();
        let session = if trusted || expected == "not_paired" {
            let connecting = from.node.connect_paired(from.state(), &id, SOON, &profile);
            connecting.await
        } else {
            let link = to.link().await;
            from.node.connect_v2(&link, SOON, Some(&profile)).await
        };
        let ended = match session {
            Err(Error::Invalid(_)) => "not_paired",
            Err(error) => panic!("{error}"),
            Ok(session) => {
                let during = step.get("during");
                // The writer stays: a file that never ends.
                let (reader, _writer) = tokio::io::duplex(64);
                let item: Outgoing = match during {
                    Some(_) => v2::from_reader("endless", Box::pin(reader)),
                    None => v2::from_text("hello"),
                };
                let sending = session.send(vec![item], None, SendOptions::default());
                let meanwhile = async {
                    if let Some(during) = during {
                        until("the person is asked", || asked() > before).await;
                        if step["says"] == "yes" {
                            let partial = to.person.home.path().join("inbox");
                            until("it runs", || !common::partials(&partial).is_empty()).await;
                        }
                        self.unpair(during);
                    }
                };
                let both = async { tokio::join!(sending, meanwhile).0 };
                let report = tokio::time::timeout(SOON, both).await;
                end(&report.expect("it ends soon").unwrap())
            }
        };
        assert_eq!(ended, expected);
        assert_eq!(asked() > before, step["asked"] == true, "asked");
    }
}

fn end(report: &SendReport) -> &'static str {
    match report {
        r if r.cancelled => "cancelled",
        r if r.declined == Some(DeclineReason::UserDeclined) => "user_declined",
        r if r.declined == Some(DeclineReason::Unauthorized) => "unauthorized",
        r if r.arrived() => "saved",
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_scenario_ends_as_the_fixture_says() {
    let fixture = fixture();
    // One at a time, to see which one fails: PAIR_SCENARIO=by_qr.
    let only = std::env::var("PAIR_SCENARIO").ok();
    let mut failed = Vec::new();
    for scenario in list(&fixture["scenarios"]) {
        let name = text(&scenario["name"]);
        if only.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let mut play = Play::new(&fixture["names"]).await;
        for (at, step) in list(&scenario["steps"]).iter().enumerate() {
            let played = std::panic::AssertUnwindSafe(play.step(step));
            if played.catch_unwind().await.is_err() {
                failed.push(format!("{name}, step {at}: {step}"));
                break;
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

fn read(message: &Value) -> Result<Message, String> {
    let body = serde_json::to_vec(message).unwrap();
    let mut frame = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    frame.extend(body);
    let mut frames = Frames::default();
    frames.push(&frame);
    let read = frames.next(FrameLimits::of(&Limits::OURS));
    read.map(Option::unwrap).map_err(|error| error.to_string())
}

#[test]
fn its_message_is_read_as_the_fixture_says() {
    let mut all = vec![fixture()["messages"].clone()];
    // Without the binding, a peer ignores what these say.
    if cfg!(feature = "lan-tcp") {
        all.push(load("bindings-draft")["pairing"].clone());
    }
    for messages in all {
        for case in list(&messages["valid"]) {
            let message = read(&case["message"]).unwrap();
            assert_eq!(serde_json::to_value(message).unwrap(), case["message"]);
        }
        for case in list(&messages["malformed"]) {
            assert!(read(&case["message"]).is_err(), "{}", case["name"]);
        }
    }
}

/// What the host answers to what `node` says after both `hello`s; `None` if it
/// hung up.
async fn answer_to(host: &Device, node: &Node, said: Message) -> Option<Message> {
    let link = host.link().await;
    let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let mut hello = Hello::ours(None);
    hello.capabilities = vec![X_PAKE_PAIR.into()];
    let limits = FrameLimits::of(&Limits::OURS);
    let mut frames = Frames::default();
    let mut last = None;
    for message in [Message::Hello(hello), said] {
        let frame = message.frame(limits).unwrap();
        send.write_all(&frame).await.unwrap();
        last = loop {
            if let Some(message) = frames.next(limits).unwrap() {
                break Some(message);
            }
            let chunk = tokio::time::timeout(SOON, recv.read_chunk(1 << 16)).await;
            match chunk.unwrap().ok().flatten() {
                Some(bytes) => frames.push(&bytes),
                None => break None,
            }
        };
    }
    last
}

#[tokio::test]
async fn nobody_gets_around_the_switch_or_the_code() {
    let host = Device::new("host").await;
    let stranger = common::node(None).await;
    let bare = || read(&serde_json::json!({"type": "x-pair", "device_name": "b"})).unwrap();
    assert_eq!(answer_to(&host, &stranger, bare()).await, None, "it is off");
    host.open(PairBy::Code);
    let no = Message::Decline(v2::Decline {
        transfer_id: None,
        reason: DeclineReason::Unauthorized,
    });
    assert_eq!(answer_to(&host, &stranger, bare()).await, Some(no));
    assert!(host.person.requests.lock().unwrap().is_empty());

    // Its codes end with the switch, too.
    let code = host.open_code();
    *host.person.pairing.lock().unwrap() = None;
    let guest = Device::new("guest").await;
    let link = host.link().await;
    let pairing = guest.node.pair(&link, SOON, guest.state(), Some(&code));
    assert!(matches!(
        pairing.await,
        Err(Error::Unsupported(X_PAKE_PAIR))
    ));
    assert!(host.trusts().is_empty() && guest.trusts().is_empty());
}

#[tokio::test]
async fn an_unpaired_peer_stays_out_over_v1_as_well() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let id = guest.node.id();
    host.open(PairBy::Qr);
    let yes = Answer::default();
    host.person.answers.lock().unwrap().insert(id.clone(), yes);
    let link = host.link().await;
    let pairing = guest.node.pair(&link, SOON, guest.state(), None).await;
    let profile = guest.person.profile();
    let how = PairAs::default();
    let paired = pairing.unwrap().confirm(guest.state(), &profile, how).await;
    let paired = paired.unwrap();
    assert_eq!(host.person.paired.lock().unwrap()[0].peer, id);
    let probe = async || guest.node.connect(&link, SOON).await.unwrap().probe().await;
    assert!(probe().await.unwrap().is_some());

    // A token is another kind of right, and neither touches the other.
    let token = Token::new(Grant::Push("in".into()), Policy::AutoAccept);
    host.state().issue(&token).unwrap();
    assert!(host.state().unpair(&id).unwrap());
    assert!(!host.state().unpair(&id).unwrap(), "once");
    // Also where every stranger sees the host.
    host.person.visible.store(true, Ordering::Relaxed);
    assert!(probe().await.unwrap().is_none());
    assert!(guest.node.probe_v2(&link, SOON).await.unwrap().is_none());
    // It hears that before anything about its items (§6.4).
    let items = ["1", "2"].map(|id| serde_json::json!({"id": id, "kind": "file", "path": "a"}));
    let twice = serde_json::json!({"type": "offer", "transfer_id": "t", "items": items});
    let no = Message::Decline(v2::Decline {
        transfer_id: Some("t".into()),
        reason: DeclineReason::Unauthorized,
    });
    let answer = answer_to(&host, &guest.node, read(&twice).unwrap()).await;
    assert_eq!(answer, Some(no));
    let stranger = common::node(None).await;
    assert!(stranger.probe_v2(&link, SOON).await.unwrap().is_some());
    assert!(host.state().token(&token.id()).unwrap().is_some());
    assert!(guest.state().unpair(&paired.peer).unwrap());
    let known = guest.state().peer(&paired.peer).unwrap().unwrap();
    assert_eq!(known.trust, Trust::Revoked);
    assert!(known.revoked_ms.unwrap() >= known.paired_ms);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strangers_open_only_so_many_pairing_questions() {
    let host = Device::new("host").await;
    host.open(PairBy::Qr);
    let link = host.link().await;
    let confirm = async |guest: Device| {
        let waits = Answer {
            says: "waits".into(),
            ..Answer::default()
        };
        let id = guest.node.id();
        host.person.answers.lock().unwrap().insert(id, waits);
        let pairing = guest.node.pair(&link, SOON, guest.state(), None).await;
        let (profile, how) = (guest.person.profile(), PairAs::default());
        pairing.unwrap().confirm(guest.state(), &profile, how).await
    };
    let asked = || host.person.requests.lock().unwrap().len();
    let waiting = join_all((0..8).map(|_| async { confirm(Device::new("guest").await).await }));
    let one_more = async {
        until("eight questions are open", || asked() == 8).await;
        confirm(Device::new("guest").await).await
    };
    let refused = tokio::select! {
        _ = waiting => panic!("the person has not answered"),
        refused = one_more => refused,
    };
    assert!(matches!(refused, Err(Error::Declined(DeclineReason::Busy))));
    assert_eq!(asked(), 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pairing_that_nobody_answers_was_not_declined() {
    let (guest, host) = (Device::new("guest").await, Device::new("host").await);
    *host.person.answer_within.lock().unwrap() = Duration::from_millis(200);
    let waits = Answer {
        says: "waits".into(),
        ..Answer::default()
    };
    let ended = pair_as(&guest, &host, waits).await;
    let late = matches!(ended, Err(Error::Declined(DeclineReason::NoAnswer)));
    assert!(late, "{ended:?}");
    assert!(guest.trusts().is_empty() && host.trusts().is_empty());
}

/// A peer that is paired and holds a token: each lets it in, and each ends, by
/// itself.
#[tokio::test]
async fn a_pairing_and_a_token_are_two_ways_in() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let id = guest.node.id();
    let link = host.link().await;
    let profile = guest.person.profile();
    let pair = async || {
        host.open(PairBy::Qr);
        let answers = &host.person.answers;
        let yes = Answer::default();
        answers.lock().unwrap().insert(id.clone(), yes);
        let pairing = guest.node.pair(&link, SOON, guest.state(), None).await;
        let how = PairAs::default();
        let paired = pairing.unwrap().confirm(guest.state(), &profile, how).await;
        paired.unwrap();
        until("the host knows", || host.trusts().contains(&id)).await;
    };
    let issue = || {
        let token = Token::new(Grant::Push("in".into()), Policy::AutoAccept);
        host.state().issue(&token).unwrap();
        token
    };
    let send = async |item: Outgoing, token: Option<&Token>| {
        let session = guest.node.connect_v2(&link, SOON, Some(&profile)).await;
        let token = token.map(|token| &token.secret);
        let sending = session
            .unwrap()
            .send(vec![item], token, SendOptions::default());
        let report = tokio::time::timeout(SOON, sending).await;
        let report = report.expect("it ends soon").unwrap();
        // Only seen when the test fails.
        println!("{report:?}");
        report
    };
    let hi = async |token: Option<&Token>| send(v2::from_text("hi"), token).await;
    let says = |answer: &str| *host.person.to_offers.lock().unwrap() = answer.into();
    let asked = || host.person.asked.lock().unwrap().len();
    let refused = |reason| move |r: &SendReport| r.declined == Some(reason);
    let unauthorized = refused(DeclineReason::Unauthorized);
    let invalid = refused(DeclineReason::TokenInvalid);
    /// What is taken back while an offer with the token is open.
    #[derive(Clone, Copy, PartialEq)]
    enum Gone {
        Pairing,
        Token,
    }

    for (gone, says_what) in [
        (Gone::Pairing, "waits"),
        (Gone::Token, "waits"),
        (Gone::Pairing, "yes"),
        (Gone::Token, "yes"),
    ] {
        if host.trusts().is_empty() {
            pair().await;
        }
        let token = issue();
        says("yes");
        assert!(hi(None).await.arrived() && hi(Some(&token)).await.arrived());

        says(says_what);
        let before = asked();
        // The writer stays: a file that never ends.
        let (reader, _writer) = tokio::io::duplex(64);
        let endless = v2::from_reader("endless", Box::pin(reader));
        let take_back = async {
            until("the person is asked", || asked() > before).await;
            let inbox = host.person.home.path().join("inbox");
            if says_what == "yes" {
                until("it runs", || !common::partials(&inbox).is_empty()).await;
            }
            match gone {
                Gone::Pairing => assert!(host.state().unpair(&id).unwrap()),
                Gone::Token => assert!(host.state().revoke(&token.id()).unwrap()),
            }
        };
        let (report, ()) = tokio::join!(send(endless, Some(&token)), take_back);
        let ended = match (says_what, gone) {
            ("yes", _) => report.cancelled,
            (_, Gone::Pairing) => unauthorized(&report),
            (_, Gone::Token) => invalid(&report),
        };
        assert!(ended, "{says_what}: {report:?}");

        // The other way stands, and does not stand in for the one that is gone.
        says("yes");
        let (bare, with_token) = (hi(None).await, hi(Some(&token)).await);
        match gone {
            Gone::Pairing => assert!(unauthorized(&bare) && with_token.arrived()),
            Gone::Token => assert!(bare.arrived() && invalid(&with_token)),
        }
        // Without both, nothing is left.
        host.state().unpair(&id).unwrap();
        host.state().revoke(&token.id()).unwrap();
        let before = asked();
        assert!(unauthorized(&hi(None).await) && invalid(&hi(Some(&token)).await));
        assert_eq!(asked(), before);
    }
}

/// How the sender came to the connection makes no difference (§11.3).
#[tokio::test]
async fn unpairing_stops_what_this_side_sends() {
    #[derive(Debug, Clone, Copy)]
    enum Over {
        /// One that the other peer opened.
        Theirs,
        Kept,
        Link,
    }
    for over in [Over::Theirs, Over::Kept, Over::Link] {
        let (host, guest) = (Device::new("host").await, Device::new("guest").await);
        befriend(&guest, &host).await;
        for device in [&host, &guest] {
            *device.person.to_offers.lock().unwrap() = "yes".into();
        }
        let (link, profile) = (host.link().await, guest.person.profile());
        let session = async || {
            let session = guest.node.connect_v2(&link, SOON, Some(&profile)).await;
            session.unwrap()
        };
        let (from, to) = match over {
            Over::Theirs => (&host, &guest),
            _ => (&guest, &host),
        };
        // The writer stays: a file that never ends.
        let (reader, _writer) = tokio::io::duplex(64);
        let sending = async {
            let items = vec![v2::from_reader("endless", Box::pin(reader))];
            let options = SendOptions::default();
            match over {
                Over::Link => {
                    let session = session().await.trusting(from.state()).unwrap();
                    session.send(items, None, options).await
                }
                _ => {
                    let kept = session().await.keep(guest.person.clone()).unwrap();
                    let opened = || host.person.sessions.lock().unwrap().last().cloned();
                    until("both have it", || opened().is_some()).await;
                    let session = match over {
                        Over::Theirs => &opened().unwrap(),
                        _ => &kept,
                    };
                    assert!(
                        session
                            .send(vec![v2::from_text("hi")], None, SendOptions::default())
                            .await
                            .unwrap()
                            .arrived()
                    );
                    session.send(items, None, options).await
                }
            }
        };
        let unpair = async {
            let inbox = to.person.home.path().join("inbox");
            until("it runs", || !common::partials(&inbox).is_empty()).await;
            assert!(from.state().unpair(&to.node.id()).unwrap());
        };
        let both = async { tokio::join!(sending, unpair).0 };
        let report = tokio::time::timeout(SOON, both).await;
        let report = report.unwrap_or_else(|_| panic!("{over:?} went on"));
        assert!(report.unwrap().cancelled, "{over:?}");
    }
}

/// The person thinks, one side unpairs the other, and the yes comes in the same
/// second.
#[tokio::test]
async fn a_yes_right_after_the_unpairing_brings_nothing() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    *host.person.to_offers.lock().unwrap() = "yes".into();
    let token = Token::new(Grant::Push("in".into()), Policy::Ask);
    host.state().issue(&token).unwrap();
    for (v2, by_sender) in [(true, true), (false, false), (true, false)] {
        let say = format!("v2: {v2}, by the sender: {by_sender}");
        befriend(&guest, &host).await;
        let (at, whom) = match by_sender {
            true => (guest.state().clone(), host.node.id()),
            false => (host.state().clone(), guest.node.id()),
        };
        let unpair = move || assert!(at.unpair(&whom).unwrap());
        *host.person.before_yes.lock().unwrap() = Some(Box::new(unpair));
        // In memory, so all of it is ready at the first look.
        let flow = Arc::new(common::Flow::default());
        let mut items = vec![common::Generated::file("a", 5, &flow)];
        let options = SendOptions::default();
        let report = if v2 {
            let (link, profile) = (host.link().await, guest.person.profile());
            let session = guest.node.connect_v2(&link, SOON, Some(&profile)).await;
            let session = session.unwrap().trusting(guest.state()).unwrap();
            session.send(items, None, options).await
        } else {
            items.push(peerdrop::from_text("in the offer itself").unwrap());
            let link = host.node.link(Mode::Push, Some(token.secret.clone()));
            let mut session = guest.node.connect(&link.await, SOON).await.unwrap();
            session.greet(&guest.person.profile()).await.unwrap();
            session.send(items, Some(&token.secret), options).await
        };
        let report = report.unwrap();
        assert!(host.person.before_yes.lock().unwrap().is_none(), "{say}");
        let inbox = files_in(&host.person.home.path().join("inbox"));
        assert_eq!(inbox, [], "{say}: {report:?}");
        assert_eq!(flow.made.load(Ordering::Relaxed), 0, "{say}: {report:?}");
        assert_eq!(report.cancelled, by_sender, "{say}: {report:?}");
        let expected = (!by_sender).then_some(DeclineReason::Unauthorized);
        assert_eq!(report.declined, expected, "{say}: {report:?}");
    }
}

/// Also what a token let in (§11.3).
#[tokio::test]
async fn unpairing_stops_what_runs_over_v1() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let id = guest.node.id();
    let issue = |grant| {
        let token = Token::new(grant, Policy::AutoAccept);
        host.state().issue(&token).unwrap();
        token.secret
    };
    let push = host
        .node
        .link(Mode::Push, Some(issue(Grant::Push("in".into()))));
    let pull = host
        .node
        .link(Mode::Pull, Some(issue(Grant::Pull("it".into()))));
    let (push, pull) = tokio::join!(push, pull);
    for says in ["waits", "yes", "fetch"] {
        befriend(&guest, &host).await;
        // The writer stays: a file that never ends.
        let (reader, _writer) = tokio::io::duplex(64);
        let endless = peerdrop::from_reader("endless", Box::pin(reader)).unwrap();
        *host.person.to_offers.lock().unwrap() = says.into();
        *host.person.share.lock().unwrap() = vec![endless.clone()];
        let (home, to) = (host.person.home.path(), guest.person.home.path());
        let (to, inbox) = (to.join("fetched"), home.join("inbox"));
        let asked = || host.person.asked.lock().unwrap().len();
        let before = asked();
        let running = async {
            if says == "fetch" {
                let options = peerdrop::FetchOptions::default();
                let fetched = common::fetch(&guest.node, &pull, guest.state(), &to, options);
                return (None, fetched.await.unwrap().cancelled);
            }
            let mut session = guest.node.connect(&push, SOON).await.unwrap();
            session.greet(&guest.person.profile()).await.unwrap();
            let options = SendOptions::default();
            let sent = session.send(vec![endless], push.token.as_ref(), options);
            let sent = sent.await.unwrap();
            (sent.declined, sent.cancelled)
        };
        let unpair = async {
            match says {
                "waits" => until("the person is asked", || asked() > before).await,
                "yes" => until("it runs", || !common::partials(&inbox).is_empty()).await,
                _ => until("it runs", || !common::partials(&to).is_empty()).await,
            }
            assert!(host.state().unpair(&id).unwrap());
        };
        let both = async { tokio::join!(running, unpair).0 };
        let ended = tokio::time::timeout(SOON, both).await;
        let ended = ended.unwrap_or_else(|_| panic!("{says}: it went on"));
        let expected = match says {
            "waits" => (Some(DeclineReason::Unauthorized), false),
            _ => (None, true),
        };
        assert_eq!(ended, expected, "{says}");
    }
}

/// Faster than iroh looks for paths again.
const PROMPTLY: Duration = Duration::from_secs(3);

/// An endpoint with `key` that has only a relay, so nothing of it is ever local,
/// or only its sockets.
async fn endpoint(key: [u8; 32], relay: Option<&RelayUrl>) -> Endpoint {
    let builder = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&key))
        .alpns(vec![v2::ALPN.to_vec()]);
    let builder = match relay {
        Some(relay) => builder
            .relay_mode(RelayMode::custom([relay.clone()]))
            .clear_ip_transports(),
        None => builder.relay_mode(RelayMode::Disabled),
    };
    builder.bind().await.unwrap()
}

async fn relay() -> (iroh_relay::server::Server, RelayUrl) {
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::new(([127, 0, 0, 1], 0)));
    let server = iroh_relay::server::Server::spawn(config).await.unwrap();
    let url = format!("http://{}", server.http_addr().unwrap());
    (server, url.parse().unwrap())
}

/// Both ends of a connection from `guest` to `host`.
async fn join(guest: &Endpoint, host: &Endpoint, relay: Option<&RelayUrl>) -> [Connection; 2] {
    let mut to = EndpointAddr::new(host.id());
    match relay {
        Some(relay) => to = to.with_relay_url(relay.clone()),
        None => {
            let sockets = host.bound_sockets();
            let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
            to = to.with_ip_addr(([127, 0, 0, 1], port).into());
        }
    }
    let accepted = async { host.accept().await.unwrap().await.unwrap() };
    let (dialled, accepted) = tokio::join!(guest.connect(to, v2::ALPN), accepted);
    [dialled.unwrap(), accepted]
}

/// Sends a text over `conn`, whose other end `server` serves for `host`.
async fn say_hi(conn: [Connection; 2], server: &Server, host: &dyn Host) {
    say_hi_after(Duration::ZERO, conn, server, host).await;
}

/// The same, on a connection that was open for `open` before that.
async fn say_hi_after(
    open: Duration,
    [dialled, accepted]: [Connection; 2],
    server: &Server,
    host: &dyn Host,
) {
    let (me, them) = (accepted.remote_id(), dialled.remote_id().to_string());
    let sending = async {
        let session = v2::Session::open(dialled, me.to_string(), Some(&common::profile())).await;
        let session = session.unwrap();
        tokio::time::sleep(open).await;
        let items = vec![v2::from_text("hi")];
        let sent = session.send(items, None, SendOptions::default());
        assert!(sent.await.unwrap().arrived());
    };
    let (served, ()) = tokio::join!(server.serve(accepted, &them, host), sending);
    served.unwrap();
}

/// Where it is decides nothing for it, so its person isn't kept waiting.
#[tokio::test]
async fn the_person_is_asked_at_once_about_a_paired_peer_that_is_far_away() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let id = guest.node.id();
    host.open(PairBy::Qr);
    let answers = &host.person.answers;
    answers
        .lock()
        .unwrap()
        .insert(id.clone(), Answer::default());
    let link = host.link().await;
    let pairing = guest.node.pair(&link, SOON, guest.state(), None).await;
    let (profile, how) = (guest.person.profile(), PairAs::default());
    let paired = pairing.unwrap().confirm(guest.state(), &profile, how).await;
    paired.unwrap();
    until("the host knows", || host.trusts().contains(&id)).await;
    tokio::join!(host.node.close(), guest.node.close());

    let (_relay, url) = relay().await;
    let (near, far) = tokio::join!(
        endpoint(host.key, Some(&url)),
        endpoint(guest.key, Some(&url))
    );
    *host.person.to_offers.lock().unwrap() = "yes".into();
    let conn = join(&far, &near, Some(&url)).await;
    let server = Server::default();
    let hi = say_hi(conn, &server, &*host.person);
    tokio::time::timeout(PROMPTLY, hi).await.expect("no wait");
    assert!(!host.person.asked.lock().unwrap()[0].is_nearby());
    tokio::join!(near.close(), far.close());
}

/// Where a stranger is takes a while to find out. Until then nobody is asked,
/// so the neighbours keep their places.
#[tokio::test]
async fn strangers_from_elsewhere_hold_up_no_neighbour() {
    let receiver = Receiver::start(true).await;
    let host = &receiver.host;
    let (_relay, url) = relay().await;
    let server = Server::default();
    let (home, neighbour, home_far, far) = tokio::join!(
        endpoint(fresh_key(), None),
        endpoint(fresh_key(), None),
        endpoint(fresh_key(), Some(&url)),
        endpoint(fresh_key(), Some(&url)),
    );
    let greeted = AtomicUsize::new(0);
    let offers = join_all((0..8).map(|_| async {
        let [dialled, accepted] = join(&far, &home_far, Some(&url)).await;
        let me = accepted.remote_id().to_string();
        let sending = async {
            let session = v2::Session::open(dialled, me, Some(&common::profile())).await;
            let session = session.unwrap();
            greeted.fetch_add(1, Ordering::Relaxed);
            let items = vec![v2::from_text("hi")];
            session.send(items, None, SendOptions::default()).await
        };
        let them = home_far.id().to_string();
        tokio::join!(server.serve(accepted, &them, &**host), sending)
    }));
    let next_door = async {
        until("all of them connected", || {
            greeted.load(Ordering::Relaxed) == 8
        })
        .await;
        // Nothing shows that an offer waits.
        tokio::time::sleep(Duration::from_secs(1)).await;
        say_hi(join(&neighbour, &home, None).await, &server, &**host).await;
    };
    tokio::select! {
        _ = offers => panic!("they were told at once"),
        () = next_door => {}
    }
    let offers = host.offers.lock().unwrap();
    assert!(offers.len() == 1 && offers[0].is_nearby());
}

/// iroh looks for the local path only every 5 s, so a person who sends again
/// would wait for the rest of them.
#[tokio::test]
async fn a_peer_that_was_here_a_moment_ago_is_nearby_at_once_and_no_other_is() {
    let receiver = Receiver::start(true).await;
    let host = &receiver.host;
    let (_relay, url) = relay().await;
    let (key, server) = (fresh_key(), Server::default());
    let (home, guest) = tokio::join!(endpoint(fresh_key(), None), endpoint(key, None));
    // Set up the relay before starting the six-second local-path lifetime.
    // A slow handshake on CI must not turn this into an expiry test.
    let (home_far, guest_far, other) = tokio::join!(
        endpoint(fresh_key(), Some(&url)),
        endpoint(key, Some(&url)),
        endpoint(fresh_key(), Some(&url)),
    );
    let relayed = join(&guest_far, &home_far, Some(&url)).await;
    let local = join(&guest, &home, None).await;
    let began = std::time::Instant::now();
    say_hi(local, &server, &**host).await;
    assert!(host.offers.lock().unwrap()[0].is_nearby());

    let first = began.elapsed();
    let again = say_hi(relayed, &server, &**host);
    if tokio::time::timeout(PROMPTLY, again).await.is_err() {
        let offers = host.offers.lock().unwrap();
        let nearby = offers.get(1).map(Incoming::is_nearby);
        panic!(
            "second exchange exceeded {PROMPTLY:?}, first took {first:?}, second offer nearby {nearby:?}"
        );
    }
    assert!(host.offers.lock().unwrap()[1].is_nearby());
    say_hi(join(&other, &home_far, Some(&url)).await, &server, &**host).await;
    assert!(!host.offers.lock().unwrap()[2].is_nearby());
    for endpoint in [home, guest, home_far, guest_far, other] {
        endpoint.close().await;
    }
}

/// It counts from when the peer was last here. Counted from the start, a person
/// whose first files took longer than the 6 s would wait again.
#[tokio::test]
async fn a_peer_whose_long_transfer_just_ended_is_still_nearby() {
    let receiver = Receiver::start(true).await;
    let host = &receiver.host;
    let (_relay, url) = relay().await;
    let (key, server) = (fresh_key(), Server::default());
    let (home, guest, home_far, guest_far) = tokio::join!(
        endpoint(fresh_key(), None),
        endpoint(key, None),
        endpoint(fresh_key(), Some(&url)),
        endpoint(key, Some(&url)),
    );
    let relayed = join(&guest_far, &home_far, Some(&url)).await;
    let local = join(&guest, &home, None).await;
    say_hi_after(Duration::from_secs(7), local, &server, &**host).await;
    let again = say_hi(relayed, &server, &**host);
    tokio::time::timeout(PROMPTLY, again)
        .await
        .expect("no wait");
    assert!(host.offers.lock().unwrap()[1].is_nearby());
    for endpoint in [home, guest, home_far, guest_far] {
        endpoint.close().await;
    }
}

/// One that fell silent left some time before its connection timed out, also
/// where the session itself ended well.
#[tokio::test]
async fn a_peer_whose_connection_timed_out_is_no_longer_nearby() {
    let receiver = Receiver::start(true).await;
    let host = &receiver.host;
    let (_relay, url) = relay().await;
    let (key, server) = (fresh_key(), Server::default());
    let (home, home_far, guest_far) = tokio::join!(
        endpoint(fresh_key(), None),
        endpoint(fresh_key(), Some(&url)),
        endpoint(key, Some(&url)),
    );
    let relayed = join(&guest_far, &home_far, Some(&url)).await;

    // Its own runtime, which stops without a goodbye, as a device that leaves.
    let device = tokio::runtime::Runtime::new().unwrap();
    let port = home
        .bound_sockets()
        .iter()
        .find(|s| s.is_ipv4())
        .unwrap()
        .port();
    let to = EndpointAddr::new(home.id()).with_ip_addr(([127, 0, 0, 1], port).into());
    let me = home.id().to_string();
    let dialling = device.spawn(async move {
        let idle = Duration::from_secs(8).try_into().unwrap();
        let transport = QuicTransportConfig::builder().max_idle_timeout(Some(idle));
        let guest = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&key))
            .relay_mode(RelayMode::Disabled)
            .transport_config(transport.build())
            .bind()
            .await
            .unwrap();
        let conn = guest.connect(to, v2::ALPN).await.unwrap();
        let session = v2::Session::open(conn, me, Some(&common::profile())).await;
        (guest, session.unwrap())
    });
    let accepted = home.accept().await.unwrap().await.unwrap();
    let them = home.id().to_string();
    let leaving = async {
        let here = dialling.await.unwrap();
        device.shutdown_background();
        here
    };
    let (served, _here) = tokio::join!(server.serve(accepted, &them, &**host), leaving);
    served.unwrap();

    let again = say_hi(relayed, &server, &**host);
    assert!(tokio::time::timeout(PROMPTLY, again).await.is_err());
    assert!(host.offers.lock().unwrap().is_empty());
    tokio::join!(home.close(), home_far.close(), guest_far.close());
}

/// `guest` pairs with the peer behind `link` over a connection of its own
/// endpoint, as an app that runs none of `Node` does.
async fn pair_over_own_connection(guest: &Device, link: &Link) -> Result<PairedPeer, Error> {
    let mut addr = EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = guest.node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let me = guest.node.id();
    let pairing = v2::Pairing::open(conn, &me, link, guest.state(), None).await?;
    let profile = guest.person.profile();
    pairing
        .confirm(guest.state(), &profile, PairAs::default())
        .await
}

#[tokio::test]
async fn a_host_without_a_person_pairs_only_with_who_knows_its_secret() {
    let (host, guest) = (Device::new("holder").await, Device::new("guest").await);
    let id = guest.node.id();
    host.open(PairBy::Qr);
    host.person
        .answers
        .lock()
        .unwrap()
        .insert(id.clone(), Answer::default());
    let secret = Secret::generate();
    *host.person.secret.lock().unwrap() = Some(secret.clone());
    let unauthorized = |paired: Result<PairedPeer, Error>| {
        matches!(paired, Err(Error::Declined(DeclineReason::Unauthorized)))
    };

    let bare = host.link().await;
    assert!(unauthorized(pair_over_own_connection(&guest, &bare).await));
    let mut wrong = bare.clone();
    wrong.token = Some(Secret::generate());
    assert!(unauthorized(pair_over_own_connection(&guest, &wrong).await));
    assert!(host.trusts().is_empty() && guest.trusts().is_empty());
    {
        let requests = host.person.requests.lock().unwrap();
        assert!(requests[0].link_proof.is_none());
        let proof = requests[1].link_proof.as_ref().unwrap();
        assert!(!proof.proves(&secret) && proof.proves(&wrong.token.clone().unwrap()));
    }

    let mut invited = bare;
    invited.token = Some(secret.clone());
    let paired = pair_over_own_connection(&guest, &invited).await.unwrap();
    assert_eq!(paired.peer, host.node.id());
    until("the host knows", || host.trusts().contains(&id)).await;
    let requests = host.person.requests.lock().unwrap();
    let proof = requests.last().unwrap().link_proof.as_ref().unwrap();
    assert_eq!(proof.token_id(), v2::token_id(&secret));
}

/// Review for #169: without a `challenge` there is no proof, and the initiator
/// says nothing more in place of it (§11.3).
#[tokio::test]
async fn a_link_with_a_secret_needs_a_challenge() {
    let host = Node::start(NodeOptions::default()).await.unwrap();
    let guest = Device::new("guest").await;
    let mut link = host.link(Mode::Push, None).await;
    link.token = Some(Secret::generate());
    let limits = FrameLimits::of(&Limits::OURS);
    let hosting = async {
        let conn = host.endpoint().accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let mut hello = Hello::ours(None);
        hello.capabilities = vec![X_PAKE_PAIR.into()];
        hello.challenge = None;
        let hello = Message::Hello(hello).frame(limits).unwrap();
        send.write_all(&hello).await.unwrap();
        let (mut frames, mut heard) = (Frames::default(), Vec::new());
        while let Ok(Some(chunk)) = recv.read_chunk(1 << 16).await {
            frames.push(&chunk);
            while let Some(message) = frames.next(limits).unwrap() {
                heard.push(message);
            }
        }
        heard
    };
    let (heard, paired) = tokio::join!(
        tokio::time::timeout(SOON, hosting),
        pair_over_own_connection(&guest, &link)
    );
    assert!(matches!(paired, Err(Error::Unsupported(_))));
    assert!(matches!(heard.unwrap()[..], [Message::Hello(_)]));
    assert!(guest.trusts().is_empty());
}

#[tokio::test]
async fn a_pairing_refuses_a_connection_to_another_peer_than_the_link() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let other = Device::new("other").await;
    host.open(PairBy::Qr);
    let to = host.link().await;
    let mut addr = EndpointAddr::new(to.peer.parse().unwrap());
    for ip in &to.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = guest.node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let (me, link) = (guest.node.id(), other.link().await);
    let pairing = v2::Pairing::open(conn, &me, &link, guest.state(), None).await;
    assert!(matches!(pairing, Err(Error::Invalid(_))));
    assert!(guest.trusts().is_empty() && host.trusts().is_empty());
}

/// An app can fill in the id itself, and `EndpointId` reads base32 too.
#[tokio::test]
async fn a_pairing_stores_the_usual_spelling_of_an_id() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let (id, me) = (host.node.id(), guest.node.id());
    host.open(PairBy::Qr);
    host.person
        .answers
        .lock()
        .unwrap()
        .insert(me, Answer::default());
    let mut link = host.link().await;
    let bytes = *id.parse::<iroh::EndpointId>().unwrap().as_bytes();
    link.peer = data_encoding::BASE32_NOPAD.encode(&bytes);
    let paired = pair_over_own_connection(&guest, &link).await.unwrap();
    assert_eq!(paired.peer, id);
    assert!(guest.state().paired(&id).unwrap().is_some());
}

#[tokio::test]
async fn a_host_lets_pair_only_the_peers_it_chose() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    let other = Device::new("other").await;
    *host.person.only.lock().unwrap() = Some(other.node.id());
    let pairing = pair_as(&guest, &host, Answer::default()).await;
    assert!(matches!(pairing, Err(Error::Unsupported(X_PAKE_PAIR))));
    assert!(host.person.requests.lock().unwrap().is_empty());

    *host.person.only.lock().unwrap() = Some(guest.node.id());
    befriend(&guest, &host).await;
    assert!(guest.trusts().contains(&host.node.id()));
}

#[tokio::test]
async fn a_pairing_by_code_opens_over_a_connection_of_the_app() {
    let (host, guest) = (Device::new("host").await, Device::new("guest").await);
    host.open(PairBy::Code);
    let id = guest.node.id();
    host.person
        .answers
        .lock()
        .unwrap()
        .insert(id.clone(), Answer::default());
    let code = host.open_code();
    let link = host.link().await;
    let mut addr = EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = guest.node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let pairing = v2::Pairing::open(conn, &id, &link, guest.state(), Some(&code));
    let pairing = pairing.await.unwrap();
    assert_eq!(pairing.number().unwrap().len(), 7);
    let profile = guest.person.profile();
    pairing
        .confirm(guest.state(), &profile, PairAs::default())
        .await
        .unwrap();
    until("the host knows", || host.trusts().contains(&id)).await;
    let requests = host.person.requests.lock().unwrap();
    assert!(requests[0].number.is_some() && requests[0].link_proof.is_none());
}
