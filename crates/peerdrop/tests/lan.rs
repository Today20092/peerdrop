//! Transfers over QUIC or TCP on the local network, without an iroh endpoint
//! (`docs/protocol/extensions/lan-bindings.md`).
#![allow(clippy::unwrap_used)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::Duration;

use common::{Receiver, SOON, noise, profile};
use peerdrop::lan_quic::LanQuic;
use peerdrop::lan_tcp::LanTcp;
use peerdrop::link::Mode;
use peerdrop::v2::{self, Session};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    ActivePath, Error, Event, Events, FolderOptions, Host, Node, NodeOptions, SendOptions,
    SendReport, Source, SourceReader, from_paths,
};
use tokio::io::AsyncReadExt;

#[derive(Clone)]
enum Lan {
    Quic(LanQuic),
    Tcp(LanTcp),
}
use Binding::{Quic, Tcp};

#[derive(Clone, Copy, PartialEq)]
enum Binding {
    Quic,
    Tcp,
}

macro_rules! each {
    ($self:ident, $lan:ident => $call:expr) => {
        match $self {
            Lan::Quic($lan) => $call,
            Lan::Tcp($lan) => $call,
        }
    };
}

impl Lan {
    fn bind(binding: Binding, key: &[u8; 32], addr: &str) -> Result<Self, Error> {
        let addr = addr.parse().unwrap();
        match binding {
            Quic => LanQuic::bind(key, addr).map(Lan::Quic),
            Tcp => LanTcp::bind(key, addr).map(Lan::Tcp),
        }
    }

    fn id(&self) -> String {
        each!(self, lan => lan.id())
    }

    fn addr(&self) -> SocketAddr {
        each!(self, lan => lan.addr()).unwrap()
    }

    async fn connect(
        &self,
        peer: &str,
        addrs: &[SocketAddr],
        us: Option<&Profile>,
    ) -> Result<Session, Error> {
        each!(self, lan => lan.connect(peer, addrs, us).await)
    }

    async fn serve(&self, host: Arc<dyn Host>) {
        each!(self, lan => lan.serve(host).await);
    }

    async fn close(&self) {
        each!(self, lan => lan.close().await);
    }
}

/// Runs a test over each binding.
macro_rules! over_both {
    ($($test:ident)*) => {
        mod quic {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $test() {
                super::$test(super::Quic).await;
            })*
        }
        mod tcp {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $test() {
                super::$test(super::Tcp).await;
            })*
        }
    };
}

over_both! {
    files_arrive_without_an_iroh_connection
    another_peer_at_the_address_gets_nothing
    a_dead_address_does_not_hold_the_others_up
    only_a_few_addresses_are_tried_at_once
    nothing_leaves_the_local_network
    a_file_cut_over_iroh_goes_on_here
    a_file_cut_here_goes_on_over_iroh
    files_go_to_the_python_peer
    files_come_from_the_python_peer
}

fn bind(binding: Binding, key: u8) -> Lan {
    Lan::bind(binding, &[key; 32], "127.0.0.1:0").unwrap()
}

/// An address that takes what comes and never answers.
enum Silent {
    Udp(std::net::UdpSocket),
    Tcp(std::net::TcpListener),
}

impl Silent {
    fn new(binding: Binding) -> Self {
        let any = "127.0.0.1:0";
        match binding {
            Quic => Self::Udp(std::net::UdpSocket::bind(any).unwrap()),
            Tcp => Self::Tcp(std::net::TcpListener::bind(any).unwrap()),
        }
    }

    fn addr(&self) -> SocketAddr {
        match self {
            Self::Udp(socket) => socket.local_addr().unwrap(),
            Self::Tcp(listener) => listener.local_addr().unwrap(),
        }
    }

    fn was_tried(&self) -> bool {
        match self {
            Self::Udp(socket) => {
                socket.set_nonblocking(true).unwrap();
                socket.recv(&mut [0; 2000]).is_ok()
            }
            Self::Tcp(listener) => {
                listener.set_nonblocking(true).unwrap();
                listener.accept().is_ok()
            }
        }
    }
}

/// A receiver that also listens on this binding.
async fn listening(binding: Binding, key: u8) -> (Receiver, Lan) {
    let there = Receiver::start(true).await;
    let listener = bind(binding, key);
    let (serving, host) = (listener.clone(), there.host.clone());
    tokio::spawn(async move { serving.serve(host).await });
    (there, listener)
}

async fn files_arrive_without_an_iroh_connection(binding: Binding) {
    let (there, listener) = listening(binding, 1).await;
    let here = bind(binding, 2);
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let files = [("large", noise(20_000_000)), ("empty", Vec::new())];
    for (name, bytes) in &files {
        std::fs::write(folder.join(name), bytes).unwrap();
    }
    let addr = listener.addr();
    let session = here
        .connect(&listener.id(), &[addr], Some(&profile()))
        .await
        .unwrap();

    let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let options = SendOptions {
        events: Events::new({
            let paths = paths.clone();
            move |event| {
                if let Event::Path(path) = event {
                    paths.lock().unwrap().push(path);
                }
            }
        }),
        ..SendOptions::default()
    };
    let items = from_paths(&[folder]).unwrap().items;
    let report = session.send(items, None, options).await.unwrap();
    assert!(report.error.is_none(), "{report:?}");
    let mut found = there.files();
    found.sort();
    let mut expected = files.map(|(name, bytes)| (format!("photos/{name}"), bytes));
    expected.sort();
    assert!(found == expected, "{:?}", there.names());
    // Both sides saw this binding, and who the other one is.
    assert_eq!(*paths.lock().unwrap(), [ActivePath::Direct(addr)]);
    let offers = there.host.offers.lock().unwrap();
    assert!(offers[0].conn.iroh().is_none() && offers[0].is_nearby());
    assert_eq!(offers[0].peer, here.id());
}

async fn another_peer_at_the_address_gets_nothing(binding: Binding) {
    let (there, listener) = listening(binding, 3).await;
    let here = bind(binding, 4);
    let addr = [listener.addr()];
    let wrong = here.connect(&here.id(), &addr, None).await;
    assert!(matches!(wrong, Err(Error::Connection(_))));
    assert!(there.host.offers.lock().unwrap().is_empty());
}

/// An address where nobody answers costs a moment, and only the peer that was
/// wanted hears of the offer.
async fn a_dead_address_does_not_hold_the_others_up(binding: Binding) {
    let (wrong, other) = listening(binding, 12).await;
    let (there, listener) = listening(binding, 13).await;
    let dead = Silent::new(binding);
    let addrs = [dead.addr(), other.addr(), listener.addr()];
    let start = std::time::Instant::now();
    let session = bind(binding, 14)
        .connect(&listener.id(), &addrs, None)
        .await;
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("file");
    std::fs::write(&file, noise(1000)).unwrap();
    let items = from_paths(&[file]).unwrap().items;
    let sent = session.unwrap().send(items, None, SendOptions::default());
    assert!(sent.await.unwrap().arrived());
    assert_eq!(there.host.offers.lock().unwrap().len(), 1);
    assert!(wrong.host.offers.lock().unwrap().is_empty());
}

/// A long list of addresses is not a way to make this device send to all of them.
async fn only_a_few_addresses_are_tried_at_once(binding: Binding) {
    let silent: Vec<_> = (0..12).map(|_| Silent::new(binding)).collect();
    let addrs: Vec<_> = silent.iter().map(Silent::addr).collect();
    let (nobody, dialler) = (bind(binding, 15).id(), bind(binding, 16));
    let dial = dialler.connect(&nobody, &addrs, None);
    let wait = std::time::Duration::from_secs(4);
    assert!(tokio::time::timeout(wait, dial).await.is_err());
    let tried = silent.iter().filter(|to| to.was_tried());
    assert_eq!(tried.count(), 8);
}

async fn nothing_leaves_the_local_network(binding: Binding) {
    let here = bind(binding, 5);
    let far = [
        "192.0.2.7:9".parse().unwrap(),
        "100.64.0.1:9".parse().unwrap(),
    ];
    let start = std::time::Instant::now();
    let refused = here.connect(&bind(binding, 6).id(), &far, None).await;
    assert!(matches!(refused, Err(Error::NoRoute(_))));
    assert!(start.elapsed().as_secs() < 3, "it dialled");
    let public = Lan::bind(binding, &[5; 32], "0.0.0.0:0");
    assert!(matches!(public, Err(Error::NoRoute(_))));
}

/// iroh proves its key in another form, so neither binding takes the other's
/// connection by mistake.
#[tokio::test]
async fn an_iroh_endpoint_is_no_peer_of_this_binding() {
    let binding = Quic;
    let (there, listener) = listening(binding, 7).await;
    let node = common::node(None).await;
    let mut link = there.link(peerdrop::link::Mode::Push, None).await;
    link.peer = listener.id();
    link.addrs = vec![listener.addr()];
    link.relays.clear();
    let dialled = node.connect_v2(&link, SOON / 4, None).await;
    assert!(dialled.is_err());
}

/// Two whole chunks: the sender holds back a small one until more follows.
const PART: usize = 512 * 1024;

/// `there` over this binding too, with the key that it has over iroh.
fn also(binding: Binding, there: &Receiver) -> Lan {
    let key = there.node.endpoint().secret_key().to_bytes();
    let listener = Lan::bind(binding, &key, "127.0.0.1:0").unwrap();
    let (serving, host) = (listener.clone(), there.host.clone());
    tokio::spawn(async move { serving.serve(host).await });
    listener
}

/// A session with the peer behind `to`, over one of its two bindings.
async fn reach((node, lan): (&Node, &Lan), to: (&Receiver, &Lan), here: bool) -> Session {
    let us = profile();
    if here {
        let addr = [to.1.addr()];
        return lan.connect(&to.1.id(), &addr, Some(&us)).await.unwrap();
    }
    let link = to.0.link(Mode::Push, None).await;
    node.connect_v2(&link, SOON, Some(&us)).await.unwrap()
}

/// Sends the file as the delivery `d`, or only its first part if `stuck`. Also
/// returns how many bytes the receiver had already.
async fn deliver(session: Session, path: &Path, stuck: bool) -> (SendReport, u64) {
    let mut items = from_paths(&[path.to_owned()]).unwrap().items;
    if stuck {
        let path = path.to_owned();
        items[0].source = Some(Source::new(move || {
            let path = path.clone();
            Box::pin(async move {
                let part = tokio::fs::File::open(path).await?.take(PART as u64);
                let (more, never) = tokio::io::duplex(1);
                std::mem::forget(more); // dropped, it would end the source
                let reader: SourceReader = Box::pin(part.chain(never));
                Ok(reader)
            })
        }));
    }
    let resumed = Arc::new(std::sync::Mutex::new(0));
    let seen = resumed.clone();
    let options = SendOptions {
        delivery_id: Some("d".into()),
        events: Events::new(move |event| {
            if let Event::Resumed(bytes) = event {
                *seen.lock().unwrap() = bytes;
            }
        }),
        ..SendOptions::default()
    };
    let report = session.send(items, None, options).await.unwrap();
    let resumed = *resumed.lock().unwrap();
    (report, resumed)
}

/// The receiver dies in the middle, and the retry comes over the other binding.
/// Who the sender is decides what goes on, and not how it connects (§9.4).
async fn goes_on_over_the_other_binding(binding: Binding, first_here: bool) {
    let key = [10; 32];
    let (node, lan) = (common::node(Some(key)).await, bind(binding, 10));
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();

    let there = Receiver::start(true).await;
    let listener = also(binding, &there);
    let inbox = there.host.inbox.clone();
    let me = (&node, &lan);
    let session = reach(me, (&there, &listener), first_here).await;
    let ((cut, _), there) = tokio::join!(deliver(session, &path, true), async {
        let long = |m: std::fs::Metadata| m.len() as usize >= PART - 32;
        common::until("the part is on disk", || {
            let parts = common::partials(&inbox);
            parts.iter().flat_map(std::fs::metadata).any(long)
        })
        .await;
        listener.close().await;
        drop(listener);
        there.restart().await
    });
    let listener = also(binding, &there);
    let to = (&there, &listener);
    assert!(!cut.arrived() && there.names().is_empty(), "{cut:?}");

    // Another peer that knows the delivery's name goes on with nothing.
    let refuse = Some(Err(DeclineReason::UserDeclined));
    there.host.answer.send_replace(refuse);
    let stranger = (&common::node(Some([11; 32])).await, &bind(binding, 11));
    let session = reach(stranger, to, !first_here).await;
    let (report, resumed) = deliver(session, &path, false).await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    assert_eq!(resumed, 0);

    // The same peer goes on.
    there.host.answer.send_replace(Some(Ok(())));
    let session = reach(me, to, !first_here).await;
    let (report, resumed) = deliver(session, &path, false).await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(resumed as usize, PART - 32);

    // Over the first binding again: it is saved already, so nobody is asked and
    // there is no copy.
    let asked = there.host.offers.lock().unwrap().len();
    let session = reach(me, to, first_here).await;
    let (report, resumed) = deliver(session, &path, false).await;
    assert!(report.arrived(), "{report:?}");
    assert_eq!(resumed as usize, whole.len());
    assert_eq!(there.host.offers.lock().unwrap().len(), asked);
    assert!(there.files() == [("big".to_owned(), whole)]);
}

async fn a_file_cut_over_iroh_goes_on_here(binding: Binding) {
    goes_on_over_the_other_binding(binding, false).await;
}

async fn a_file_cut_here_goes_on_over_iroh(binding: Binding) {
    goes_on_over_the_other_binding(binding, true).await;
}

/// The Python peer over the same binding, written from the specification alone.
fn python(binding: Binding, home: &Path, args: &[&str]) -> Command {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interop/python");
    // Not through `uv run`, which may leave it behind when it is killed.
    let found = Command::new("uv")
        .args(["run", "--frozen", "python", "-c"])
        .arg("import sys; print(sys.executable)")
        .current_dir(&folder)
        .output()
        .unwrap();
    let mut command = Command::new(String::from_utf8(found.stdout).unwrap().trim());
    command
        .args(["lan.py", "--binding", name(binding), "--home"])
        .arg(home)
        .args(args)
        .current_dir(folder);
    command
}

fn name(binding: Binding) -> &'static str {
    match binding {
        Quic => "lan-quic",
        Tcp => "lan-tcp",
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn files_go_to_the_python_peer(binding: Binding) {
    let home = tempfile::tempdir().unwrap();
    let at = |name: &str| home.path().join(name).to_str().unwrap().to_owned();
    let file = home.path().join("photo.bin");
    std::fs::write(&file, noise(3_000_000)).unwrap();
    let (link, inbox) = (at("link"), at("inbox"));
    let listen = [
        "receive",
        "--address",
        "127.0.0.1",
        "--link-file",
        &link,
        "--into",
        &inbox,
    ];
    let _python = Running(
        python(binding, &home.path().join("state"), &listen)
            .spawn()
            .unwrap(),
    );
    let written = || std::fs::read_to_string(&link).is_ok_and(|text| text.ends_with('\n'));
    common::until("the link of the Python peer", written).await;

    let text = std::fs::read_to_string(&link).unwrap();
    let link = peerdrop::v2::link::parse(&text).unwrap();
    assert!(link.addrs.is_empty(), "those would be of an iroh endpoint");
    let (_, hint) = text.split_once(&format!("x-{}=", name(binding))).unwrap();
    let addr = hint.split(['&', '#']).next().unwrap().parse().unwrap();
    let session = bind(binding, 8)
        .connect(&link.peer, &[addr], None)
        .await
        .unwrap();
    let items = from_paths(std::slice::from_ref(&file)).unwrap().items;
    let sent = session.send(items, link.token.as_ref(), SendOptions::default());
    let report = sent.await.unwrap();
    assert!(report.arrived(), "{report:?}");
    let arrived = std::fs::read(Path::new(&inbox).join("photo.bin")).unwrap();
    assert!(arrived == std::fs::read(file).unwrap());
}

async fn files_come_from_the_python_peer(binding: Binding) {
    let (there, listener) = listening(binding, 9).await;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("photo.bin");
    std::fs::write(&file, noise(3_000_000)).unwrap();
    let link = home.path().join("link");
    let addr = listener.addr();
    let text = format!(
        "peerdrop://v2/{}?m=push&x-{}={addr}\n",
        listener.id(),
        name(binding)
    );
    std::fs::write(&link, text).unwrap();
    let send = [
        "send",
        "--link-file",
        link.to_str().unwrap(),
        file.to_str().unwrap(),
    ];
    let state = home.path().join("state");
    let send = send.map(str::to_owned);
    let sent = tokio::task::spawn_blocking(move || {
        python(binding, &state, &send.each_ref().map(String::as_str)).output()
    });
    let sent = sent.await.unwrap().unwrap();
    assert!(
        sent.status.success(),
        "{}",
        String::from_utf8_lossy(&sent.stdout)
    );
    let bytes = std::fs::read(file).unwrap();
    assert!(there.files() == [("photo.bin".to_owned(), bytes)]);
}

/// A node that also listens for TCP, or not.
fn with_tcp(lan_tcp: bool) -> NodeOptions {
    NodeOptions {
        lan_tcp,
        ..NodeOptions::default()
    }
}

/// UDP reaches nobody here, as the link has the wrong port for it. Then the file
/// goes over TCP, if both peers turned that on, and else the usual way.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_goes_over_tcp_where_udp_does_not_arrive() {
    let there = Receiver::as_peer(with_tcp(true), true, FolderOptions::default()).await;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("file");
    std::fs::write(&file, noise(3_000_000)).unwrap();

    let usual = there.link(Mode::Push, None).await;
    assert!(!usual.lan_tcp.is_empty());
    assert_eq!(
        v2::link::parse(&v2::link::expose(&usual)),
        Ok(usual.clone())
    );
    let short = v2::link::parse(&v2::link::qr(&usual).unwrap()).unwrap();
    assert!(short.lan_tcp.is_empty(), "no room in a QR code");
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut blocked = usual.clone();
    blocked.addrs = vec![silent.local_addr().unwrap()];

    for (link, over_iroh) in [(&usual, true), (&blocked, false)] {
        // A new one each time, as a node remembers where it reached a peer.
        let here = Node::start(with_tcp(true)).await.unwrap();
        let session = here.connect_v2(link, SOON, None).await.unwrap();
        let items = from_paths(std::slice::from_ref(&file)).unwrap().items;
        let sent = session.send(items, None, SendOptions::default());
        assert!(sent.await.unwrap().arrived());
        let offers = there.host.offers.lock().unwrap();
        let last = offers.last().unwrap();
        assert_eq!(last.conn.iroh().is_some(), over_iroh);
        assert_eq!(last.peer, here.id());
    }

    let within = std::time::Duration::from_secs(4);
    let without = Node::start(with_tcp(false)).await.unwrap();
    assert!(without.link(Mode::Push, None).await.lan_tcp.is_empty());
    let refused = without.connect_v2(&blocked, within, None).await;
    assert!(matches!(refused, Err(Error::Timeout)));
    // Another peer at the address is no way out either.
    blocked.peer = without.id();
    let here = Node::start(with_tcp(true)).await.unwrap();
    assert!(here.connect_v2(&blocked, within, None).await.is_err());
    assert_eq!(there.host.offers.lock().unwrap().len(), 2);
}

/// How the way between two peers is now.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Good,
    /// 300 ms each way, and every tenth packet is lost.
    Bad,
    /// Nothing comes through.
    Cut,
}

/// A network between two peers of [`LanQuic`].
struct Network {
    addr: SocketAddr,
    way: tokio::sync::watch::Sender<Way>,
}

impl Network {
    async fn to(there: SocketAddr) -> Self {
        let bind = || tokio::net::UdpSocket::bind("127.0.0.1:0");
        let near = Arc::new(bind().await.unwrap());
        let far = Arc::new(bind().await.unwrap());
        let addr = near.local_addr().unwrap();
        let (way, now) = tokio::sync::watch::channel(Way::Good);
        tokio::spawn(async move {
            let mut here = None;
            let (mut a, mut b) = (vec![0; 65536], vec![0; 65536]);
            for packet in 1u64.. {
                let (bytes, out, to) = tokio::select! {
                    got = near.recv_from(&mut a) => {
                        let Ok((len, from)) = got else { continue };
                        here = Some(from);
                        (a[..len].to_vec(), &far, there)
                    }
                    got = far.recv_from(&mut b) => {
                        let (Ok((len, _)), Some(here)) = (got, here) else { continue };
                        (b[..len].to_vec(), &near, here)
                    }
                };
                match *now.borrow() {
                    Way::Good => drop(out.try_send_to(&bytes, to)),
                    Way::Bad if packet % 10 > 0 => {
                        let out = out.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            let _ = out.send_to(&bytes, to).await;
                        });
                    }
                    Way::Bad | Way::Cut => {}
                }
            }
        });
        Self { addr, way }
    }
}

/// Two programs with one key send one delivery, each over a network of its own.
/// The first one is stuck after [`PART`], and the second waits for its turn.
struct Rivals {
    there: Receiver,
    networks: [Network; 2],
    first: tokio::task::JoinHandle<(SendReport, u64)>,
    second: tokio::task::JoinHandle<(SendReport, u64)>,
    whole: Vec<u8>,
    _home: tempfile::TempDir,
}

impl Rivals {
    async fn start(key: u8) -> Self {
        let (there, listener) = listening(Quic, key).await;
        let id = listener.id();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("big");
        let whole = noise(1_000_000);
        std::fs::write(&path, &whole).unwrap();
        let networks = [
            Network::to(listener.addr()).await,
            Network::to(listener.addr()).await,
        ];
        let dial = async |to: SocketAddr| {
            let me = bind(Quic, key + 1);
            let session = me.connect(&id, &[to], Some(&profile())).await.unwrap();
            (me, session)
        };
        let send = |(me, session): (Lan, Session), stuck| {
            let path = path.clone();
            tokio::spawn(async move {
                let sent = deliver(session, &path, stuck).await;
                me.close().await;
                sent
            })
        };
        let first = send(dial(networks[0].addr).await, true);
        let inbox = there.host.inbox.clone();
        common::until("the part is on disk", || {
            let parts = common::partials(&inbox);
            let mut sizes = parts.iter().flat_map(std::fs::metadata);
            sizes.any(|m| m.len() as usize >= PART - 32)
        })
        .await;
        let second = send(dial(networks[1].addr).await, false);
        // Until its offer is there and waits, which nothing tells.
        tokio::time::sleep(Duration::from_secs(2)).await;
        Self {
            there,
            networks,
            first,
            second,
            whole,
            _home: home,
        }
    }

    /// The first one keeps its turn for longer than a dead one would.
    async fn nobody_ends(&self) {
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!self.first.is_finished() && !self.second.is_finished());
        assert_eq!(self.there.host.offers.lock().unwrap().len(), 1);
    }
}

/// A live sender behind a slow network that loses packets keeps its turn. Once
/// nothing comes from it any more, the retry is let in, and well before the
/// 30 s after which QUIC gives it up.
#[tokio::test(flavor = "multi_thread")]
async fn only_silence_ends_the_turn_of_a_far_sender() {
    let rivals = Rivals::start(20).await;
    rivals.networks[0].way.send_replace(Way::Bad);
    rivals.nobody_ends().await;
    rivals.networks[0].way.send_replace(Way::Cut);
    let soon = tokio::time::timeout(Duration::from_secs(15), rivals.second).await;
    let (report, resumed) = soon.unwrap().unwrap();
    assert!(report.arrived(), "{report:?}");
    assert_eq!(resumed as usize, PART - 32);
    assert!(rivals.there.files() == [("big".to_owned(), rivals.whole)]);
    rivals.first.abort();
}

/// When the retry is silent too, the network is at fault, and nobody is dead.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_network_ends_no_turn() {
    let rivals = Rivals::start(30).await;
    for way in [Way::Cut, Way::Good] {
        for network in &rivals.networks {
            network.way.send_replace(way);
        }
        rivals.nobody_ends().await;
    }
    rivals.first.abort();
    rivals.second.abort();
}
