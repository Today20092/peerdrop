//! Both sides on loopback, through the public API, against a mailbox server and
//! a transit relay that follow `server-protocol.md` and `transit.md`. Where a
//! test needs a peer that misbehaves, it is written by hand on the protocol
//! modules.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::HEXLOWER;
use n0_future::{SinkExt, StreamExt};
use peerdrop::wire::{Item, ItemKind};
use peerdrop::{
    Accepted, ActivePath, Cancel, Canceller, Destination, Event, Events, Folder, FolderOptions,
    Outgoing, SendEnd, Source, SourceReader, from_paths,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio_websockets::{Message, ServerBuilder};

use super::transit::{self, Hints, Pipe, Role};
use super::*;

#[derive(Default)]
struct Rendezvous {
    next_nameplate: u32,
    /// Nameplate to mailbox.
    nameplates: HashMap<String, String>,
    /// Each mailbox's messages so far, and who has it open.
    mail: HashMap<String, Vec<String>>,
    open: HashMap<String, Vec<mpsc::UnboundedSender<String>>>,
    /// Nameplates released and the moods mailboxes closed with, in order.
    released: Vec<String>,
    moods: Vec<String>,
}

struct Servers {
    mailbox: String,
    relay: String,
    state: Arc<Mutex<Rendezvous>>,
    relayed: Arc<AtomicUsize>,
}

impl Servers {
    /// Starts both on loopback.
    async fn start() -> Self {
        let mailbox = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let servers = Self {
            mailbox: format!("ws://{}/v1", mailbox.local_addr().unwrap()),
            relay: relay.local_addr().unwrap().to_string(),
            state: Arc::default(),
            relayed: Arc::default(),
        };
        let state = servers.state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = mailbox.accept().await {
                tokio::spawn(serve_mailbox(stream, state.clone()));
            }
        });
        let relayed = servers.relayed.clone();
        tokio::spawn(async move {
            let waiting = Waiting::default();
            while let Ok((stream, _)) = relay.accept().await {
                relayed.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve_relay(stream, waiting.clone()));
            }
        });
        servers
    }

    fn options(&self, transit: Transit) -> Options {
        let mut options = Options::default();
        options.mailbox.clone_from(&self.mailbox);
        options.transit = transit;
        options
    }

    /// Through the loopback relay only: nothing else listens or connects.
    fn relayed(&self) -> Options {
        self.options(Transit::RelayOnly(self.relay.clone()))
    }

    /// Until `check` holds of the mailbox server.
    async fn until(&self, check: impl Fn(&Rendezvous) -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !check(&self.state.lock().unwrap()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the mailbox server never got there");
    }
}

async fn serve_mailbox(stream: TcpStream, state: Arc<Mutex<Rendezvous>>) {
    let Ok((_, mut ws)) = ServerBuilder::new().accept(stream).await else {
        return;
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let send = |v: Value| Message::text(v.to_string());
    let _ = ws
        .send(send(json!({ "type": "welcome", "welcome": {} })))
        .await;
    let (mut side, mut opened) = (String::new(), None::<String>);
    loop {
        let message = tokio::select! {
            m = ws.next() => match m {
                Some(Ok(m)) => m,
                _ => return,
            },
            Some(out) = rx.recv() => {
                let _ = ws.send(Message::text(out)).await;
                continue;
            }
        };
        let Some(text) = message.as_text() else {
            continue;
        };
        let m: Value = serde_json::from_str(text).unwrap();
        let _ = ws.send(send(json!({ "type": "ack", "id": m["id"] }))).await;
        let reply = {
            let mut s = state.lock().unwrap();
            match m["type"].as_str().unwrap() {
                "bind" => {
                    side = m["side"].as_str().unwrap().to_owned();
                    None
                }
                "allocate" => {
                    s.next_nameplate += 1;
                    let nameplate = s.next_nameplate.to_string();
                    Some(json!({ "type": "allocated", "nameplate": nameplate }))
                }
                "claim" => {
                    let nameplate = m["nameplate"].as_str().unwrap().to_owned();
                    let count = s.nameplates.len();
                    let mailbox = s
                        .nameplates
                        .entry(nameplate)
                        .or_insert_with(|| format!("mailbox{count}"))
                        .clone();
                    Some(json!({ "type": "claimed", "mailbox": mailbox }))
                }
                "open" => {
                    let mailbox = m["mailbox"].as_str().unwrap().to_owned();
                    for old in s.mail.get(&mailbox).into_iter().flatten() {
                        let _ = tx.send(old.clone());
                    }
                    s.open.entry(mailbox.clone()).or_default().push(tx.clone());
                    opened = Some(mailbox);
                    None
                }
                "add" => {
                    let mailbox = opened.clone().unwrap();
                    let out = json!({
                        "type": "message", "side": side, "phase": m["phase"],
                        "body": m["body"], "id": m["id"],
                    })
                    .to_string();
                    s.mail.entry(mailbox.clone()).or_default().push(out.clone());
                    for member in s.open.get(&mailbox).into_iter().flatten() {
                        let _ = member.send(out.clone());
                    }
                    None
                }
                "release" => {
                    s.released.push(m["nameplate"].as_str().unwrap().to_owned());
                    Some(json!({ "type": "released" }))
                }
                "close" => {
                    s.moods.push(m["mood"].as_str().unwrap().to_owned());
                    Some(json!({ "type": "closed" }))
                }
                _ => None,
            }
        };
        if let Some(reply) = reply {
            let _ = ws.send(send(reply)).await;
        }
    }
}

type Waiting = Arc<Mutex<HashMap<String, (String, TcpStream)>>>;

/// Pairs two connections that ask for the same channel from different sides.
async fn serve_relay(stream: TcpStream, waiting: Waiting) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    if stream.read_line(&mut line).await.is_err() {
        return;
    }
    let mut stream = stream.into_inner();
    let Some((channel, side)) = line
        .trim_end()
        .strip_prefix("please relay ")
        .and_then(|rest| rest.split_once(" for side "))
    else {
        return;
    };
    let mut other = {
        let mut waiting = waiting.lock().unwrap();
        match waiting.remove(channel) {
            Some((s, other)) if s != side => other,
            _ => {
                waiting.insert(channel.to_owned(), (side.to_owned(), stream));
                return;
            }
        }
    };
    let _ = other.write_all(b"ok\n").await;
    let _ = stream.write_all(b"ok\n").await;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut other).await;
}

/// Every file of `dir` with its path below it, in order.
fn saved(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy();
            // The partial files of `Folder` are hidden.
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((name.replace('\\', "/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// The default options, with another mailbox server.
fn at(mailbox: String) -> Options {
    Options {
        mailbox,
        ..Options::default()
    }
}

/// A receiver's folder, and a yes that saves into it.
struct Inbox {
    dir: TempDir,
    cancel: Canceller,
    events: Arc<Mutex<Vec<Event>>>,
    connected: Arc<Notify>,
}

impl Inbox {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            cancel: Canceller::default(),
            events: Arc::default(),
            connected: Arc::default(),
        }
    }

    fn yes(&self, id: &str) -> Accepted {
        let folder = Folder::open(self.dir.path(), FolderOptions::default()).unwrap();
        let destination: Box<dyn Destination> = Box::new(folder.delivery("wormhole", id));
        let mut accepted = Accepted::new(destination, self.cancel.token());
        accepted.events = recorder(&self.events, &self.connected);
        accepted
    }
}

fn recorder(events: &Arc<Mutex<Vec<Event>>>, connected: &Arc<Notify>) -> Events {
    let (events, connected) = (events.clone(), connected.clone());
    Events::new(move |event| {
        if matches!(event, Event::Path(_)) {
            connected.notify_one();
        }
        events.lock().unwrap().push(event);
    })
}

/// Files with these names and bytes, as `peerdrop` reads them from disk.
fn files(files: &[(&str, &[u8])]) -> (TempDir, Vec<Outgoing>) {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|(name, bytes)| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            dir.path().join(name.split('/').next().unwrap())
        })
        .collect();
    let items = from_paths(&paths).unwrap().items;
    (dir, items)
}

/// An item whose source gives `bytes`, whatever `size` and `blake3` it claims.
/// With `hang` it then never ends.
fn claimed(size: u64, blake3: Option<String>, bytes: Vec<u8>, hang: bool) -> Outgoing {
    let source = Source::new(move || {
        let bytes = bytes.clone();
        Box::pin(async move {
            let head = std::io::Cursor::new(bytes);
            let reader: SourceReader = if hang {
                let (never, rest) = tokio::io::duplex(64);
                // Held open for ever: the read after the bytes waits.
                std::mem::forget(never);
                Box::pin(head.chain(rest))
            } else {
                Box::pin(head)
            };
            Ok(reader)
        })
    });
    Outgoing {
        item: Item {
            id: "claimed".to_owned(),
            kind: ItemKind::File,
            path: Some("claimed.bin".to_owned()),
            size: Some(size),
            blake3,
            ..Item::default()
        },
        source: Some(source),
    }
}

async fn offered(items: Vec<Outgoing>, options: Options) -> Pending {
    allocate(items, options, Cancel::never()).await.unwrap()
}

async fn join(code: &Code, options: Options) -> Result<Incoming, Error> {
    receive(code.clone(), options, Cancel::never()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_across_and_arrives_whole() {
    let servers = Servers::start().await;
    let contents = vec![42u8; 700_000];
    let (_keep, items) = files(&[("big.bin", &contents)]);
    let pending = offered(items, servers.relayed()).await;
    let code = pending.code.clone();
    assert!(!format!("{code:?}").contains(code.expose()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sent = pending.send(recorder(&events, &Arc::default()));
    let inbox = Inbox::new();
    let received = async {
        let incoming = join(&code, servers.relayed()).await.unwrap();
        assert_eq!(
            incoming.listing,
            Listing::File {
                name: "big.bin".into(),
                size: 700_000
            }
        );
        let yes = inbox.yes(&incoming.id);
        incoming.accept(yes).await
    };
    let (sent, received) = tokio::join!(sent, received);
    assert!(sent.arrived(), "{sent:?}");
    assert_eq!(sent.items[0].end, SendEnd::Received);
    assert!(received.arrived(), "{received:?}");
    assert_eq!(saved(inbox.dir.path()), [("big.bin".to_owned(), contents)]);
    let relay = ActivePath::Relay(servers.relay.clone());
    assert_eq!(
        (sent.path, received.path),
        (Some(relay.clone()), Some(relay))
    );

    let done = Event::Progress {
        done: 700_000,
        total: Some(700_000),
    };
    for (events, first) in [(&events, Event::Offered), (&inbox.events, Event::Accepted)] {
        let events = events.lock().unwrap();
        assert_eq!(events.first(), Some(&first), "{events:?}");
        assert!(events.contains(&Event::Accepted) && events.contains(&done));
        assert_eq!(events.last(), Some(&Event::AllSent), "{events:?}");
    }
    servers.until(|s| s.moods.len() == 2).await;
    assert_eq!(servers.state.lock().unwrap().moods, ["happy", "happy"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_goes_across() {
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("empty", b"")]);
    let pending = offered(items, servers.relayed()).await;
    let code = pending.code.clone();
    let inbox = Inbox::new();
    let (sent, received) = tokio::join!(pending.send(Events::default()), async {
        let incoming = join(&code, servers.relayed()).await.unwrap();
        let yes = inbox.yes(&incoming.id);
        incoming.accept(yes).await
    });
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
    assert_eq!(saved(inbox.dir.path()), [("empty".to_owned(), Vec::new())]);
}

/// Direct TCP between the two, through this machine's own address. Without a
/// network there is none, and the test says so.
#[tokio::test(flavor = "multi_thread")]
async fn direct_only_goes_direct() {
    let route = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9"));
    if route.is_err() {
        eprintln!("no network: not checked");
        return;
    }
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("a.txt", b"straight")]);
    let pending = offered(items, servers.options(Transit::DirectOnly)).await;
    let code = pending.code.clone();
    let inbox = Inbox::new();
    let (sent, received) = tokio::join!(pending.send(Events::default()), async {
        let incoming = join(&code, servers.options(Transit::DirectOnly))
            .await
            .unwrap();
        let yes = inbox.yes(&incoming.id);
        incoming.accept(yes).await
    });
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
    assert!(matches!(sent.path, Some(ActivePath::Direct(_))));
    assert_eq!(servers.relayed.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_only_neither_offers_nor_uses_a_relay() {
    for sender_is_direct in [true, false] {
        let servers = Servers::start().await;
        let (_keep, items) = files(&[("a.txt", b"not through there")]);
        let direct = servers.options(Transit::DirectOnly);
        let (ours, theirs) = if sender_is_direct {
            (direct, servers.relayed())
        } else {
            (servers.relayed(), direct)
        };
        let pending = offered(items, ours).await;
        let code = pending.code.clone();
        let inbox = Inbox::new();
        let (sent, received) = tokio::join!(pending.send(Events::default()), async {
            let incoming = join(&code, theirs).await.unwrap();
            let yes = inbox.yes(&incoming.id);
            incoming.accept(yes).await
        });
        assert!(
            !sent.arrived() && !received.arrived(),
            "{sent:?} {received:?}"
        );
        assert_eq!(saved(inbox.dir.path()), []);
        // Only the side that may relay went there.
        assert_eq!(servers.relayed.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_or_dropped_offer_ends_the_send() {
    let servers = Servers::start().await;
    for drop_it in [false, true] {
        let (_keep, items) = files(&[("unwanted.txt", b"no thanks")]);
        let pending = offered(items, servers.relayed()).await;
        let code = pending.code.clone();
        let (sent, ()) = tokio::join!(pending.send(Events::default()), async {
            let incoming = join(&code, servers.relayed()).await.unwrap();
            if drop_it {
                drop(incoming);
            } else {
                incoming.decline().await;
            }
        });
        assert!(sent.declined && !sent.cancelled, "{sent:?}");
        assert_eq!(sent.items[0].end, SendEnd::NotDelivered);
    }
    assert_eq!(servers.relayed.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_fails_on_both_sides() {
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("secret.txt", b"not for you")]);
    let pending = offered(items, servers.relayed()).await;
    let nameplate = pending.code.expose().split('-').next().unwrap();
    let wrong = parse_code(&format!("{nameplate}-wrong-guess"))
        .unwrap()
        .unwrap();
    let (sent, received) = tokio::join!(
        pending.send(Events::default()),
        join(&wrong, servers.relayed())
    );
    assert_eq!(received.err(), Some(Error::WrongCode));
    assert_eq!(sent.error, Some(Error::WrongCode));
}

/// A send cancelled while it waits for someone to type the code frees its
/// nameplate and closes its mailbox. So does a code that is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_nobody_typed_is_given_back() {
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("later.txt", b"maybe later")]);
    let cancel = Canceller::default();
    let pending = allocate(items.clone(), servers.relayed(), cancel.token())
        .await
        .unwrap();
    let (sent, ()) = tokio::join!(pending.send(Events::default()), async {
        servers.until(|s| !s.open.is_empty()).await;
        cancel.cancel();
    });
    assert!(sent.cancelled, "{sent:?}");
    assert_eq!(sent.items[0].end, SendEnd::Cancelled);
    servers
        .until(|s| s.released.len() == 1 && s.moods == ["errory"])
        .await;
    drop(offered(items, servers.relayed()).await);
}

/// A transfer that stops in the middle: the source gives some bytes and then
/// waits for ever.
async fn cancel_in_the_middle(from_sender: bool) {
    let servers = Servers::start().await;
    let item = claimed(2 << 20, None, vec![1; 1 << 20], true);
    let cancel = Canceller::default();
    let pending = allocate(vec![item], servers.relayed(), cancel.token())
        .await
        .unwrap();
    let code = pending.code.clone();
    let inbox = Inbox::new();
    let (sent, received, ()) = tokio::join!(
        pending.send(Events::default()),
        async {
            let incoming = join(&code, servers.relayed()).await.unwrap();
            let yes = inbox.yes(&incoming.id);
            incoming.accept(yes).await
        },
        async {
            inbox.connected.notified().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            if from_sender {
                cancel.cancel();
            } else {
                inbox.cancel.cancel();
            }
        }
    );
    let (here, there) = if from_sender {
        (sent.error.clone(), received.error.clone())
    } else {
        (received.error.clone(), sent.error.clone())
    };
    assert_eq!(here, Some(Error::Cancelled), "{sent:?} {received:?}");
    assert_eq!(there, Some(Error::GaveUp), "{sent:?} {received:?}");
    assert!(sent.cancelled && received.cancelled);
    assert_eq!(sent.items[0].end, SendEnd::Cancelled);
    assert!(!received.items[0].result.arrived());
    assert_eq!(saved(inbox.dir.path()), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_from_the_sender_reaches_the_receiver() {
    cancel_in_the_middle(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_from_the_receiver_reaches_the_sender() {
    cancel_in_the_middle(false).await;
}

/// A source that is shorter or longer than its item says, or has another hash,
/// fails, and the receiver keeps nothing: not even a file cut short.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_changed_is_never_delivered() {
    let servers = Servers::start().await;
    let wrong = blake3::hash(b"something else").to_hex().to_string();
    for item in [
        claimed(RECORD as u64 * 2, None, vec![1; RECORD * 2 + 1], false),
        claimed(10, None, vec![1; 9], false),
        claimed(10, Some(wrong), vec![1; 10], false),
        claimed(0, None, vec![1], false),
    ] {
        let pending = offered(vec![item], servers.relayed()).await;
        let code = pending.code.clone();
        let inbox = Inbox::new();
        let (sent, ()) = tokio::join!(pending.send(Events::default()), async {
            if let Ok(incoming) = join(&code, servers.relayed()).await {
                let yes = inbox.yes(&incoming.id);
                let received = incoming.accept(yes).await;
                assert!(!received.arrived(), "{received:?}");
            }
        });
        assert_eq!(sent.error, Some(Error::Source), "{sent:?}");
        assert!(matches!(sent.items[0].end, SendEnd::Failed(_)), "{sent:?}");
        assert_eq!(saved(inbox.dir.path()), []);
    }
}

/// A receiver written by hand: takes the offer, reads every byte and answers
/// with `ack`, or hangs up without a word.
async fn receiver_by_hand(servers: &Servers, code: &Code, size: usize, ack: Option<Value>) {
    let mut mailbox = mailbox::join(&servers.mailbox, code.expose())
        .await
        .unwrap();
    let mode = Transit::RelayOnly(servers.relay.clone());
    let listener = transit::listen(&mode, &[]).await.unwrap();
    let hints = listener.hints.to_json(&mode);
    mailbox.send(&json!({ "transit": hints })).await.unwrap();
    mailbox
        .send(&json!({ "answer": { "file_ack": "ok" } }))
        .await
        .unwrap();
    let theirs = their_hints(&mut mailbox, "offer").await;
    let key = transit_key(&mailbox.key);
    let (mut pipe, _) = transit::connect(key, Role::Receiver, listener, &theirs, &mode)
        .await
        .unwrap();
    let mut got = 0;
    while got < size {
        got += pipe.read().await.unwrap().len();
    }
    if let Some(ack) = ack {
        pipe.send(ack.to_string().as_bytes()).await.unwrap();
    }
    pipe.shutdown().await;
}

/// Reads messages until one has `last`; returns the hints seen on the way.
async fn their_hints(mailbox: &mut mailbox::Mailbox, last: &str) -> Hints {
    let mut theirs = Hints::default();
    loop {
        let message = mailbox.read().await.unwrap();
        if let Some(transit) = message.get("transit") {
            theirs = Hints::from_json(transit);
        }
        if message.get(last).is_some() {
            return theirs;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_is_only_as_sure_as_the_answer() {
    let servers = Servers::start().await;
    let bytes = vec![3; 100_000];
    let sha256 = HEXLOWER.encode(&Sha256::digest(&bytes));
    for (ack, end) in [
        (None, SendEnd::Unconfirmed),
        (
            Some(json!({ "ack": "ok", "sha256": sha256 })),
            SendEnd::Received,
        ),
        (
            Some(json!({ "ack": "ok", "sha256": "00" })),
            SendEnd::Failed(peerdrop::wire::FailReason::HashMismatch),
        ),
        (
            Some(json!({ "ack": "failed" })),
            SendEnd::Failed(peerdrop::wire::FailReason::NotSaved),
        ),
    ] {
        let (_keep, items) = files(&[("a.bin", &bytes)]);
        let pending = offered(items, servers.relayed()).await;
        let code = pending.code.clone();
        let (sent, ()) = tokio::join!(
            pending.send(Events::default()),
            receiver_by_hand(&servers, &code, bytes.len(), ack)
        );
        assert_eq!(sent.items[0].end, end, "{sent:?}");
        assert!(sent.error.is_some() != sent.arrived());
    }
}

/// A sender written by hand: offers `offer`, then sends `records` if the
/// receiver says yes. Returns what the receiver answered at the end, if it did.
async fn sender_by_hand(
    servers: &Servers,
    nameplate: mailbox::Pending,
    offer: Value,
    records: Vec<Vec<u8>>,
) -> Option<Value> {
    let mut mailbox = nameplate.exchange().await.unwrap();
    let mode = Transit::RelayOnly(servers.relay.clone());
    let listener = transit::listen(&mode, &[]).await.unwrap();
    let hints = listener.hints.to_json(&mode);
    mailbox.send(&json!({ "transit": hints })).await.unwrap();
    mailbox.send(&json!({ "offer": offer })).await.unwrap();
    let mut theirs = Hints::default();
    loop {
        let message = mailbox.read().await.unwrap();
        if message.get("error").is_some() {
            return None;
        }
        if let Some(transit) = message.get("transit") {
            theirs = Hints::from_json(transit);
        }
        if message.get("answer").is_some() {
            break;
        }
    }
    let key = transit_key(&mailbox.key);
    let (mut pipe, _): (Pipe, _) = transit::connect(key, Role::Sender, listener, &theirs, &mode)
        .await
        .unwrap();
    for record in records {
        if pipe.send(&record).await.is_err() {
            return None;
        }
    }
    // Nothing more comes: a receiver that wants more hears the end.
    let ack = tokio::time::timeout(Duration::from_millis(500), pipe.read()).await;
    pipe.shutdown().await;
    serde_json::from_slice(&ack.ok()?.ok()?).ok()
}

/// Receives what a hand-written sender offers. `None` when [`receive`] itself
/// refused it.
async fn from_hand(
    offer: Value,
    records: Vec<Vec<u8>>,
    inbox: &Inbox,
) -> (Result<ReceiveReport, Error>, Option<Value>) {
    let servers = Servers::start().await;
    let nameplate = mailbox::allocate(&servers.mailbox, "by-hand")
        .await
        .unwrap();
    let code = parse_code(nameplate.code()).unwrap().unwrap();
    let (answer, received) =
        tokio::join!(sender_by_hand(&servers, nameplate, offer, records), async {
            let incoming = join(&code, servers.relayed()).await?;
            let yes = inbox.yes(&incoming.id);
            Ok(incoming.accept(yes).await)
        });
    (received, answer)
}

fn a_file(name: &str, size: u64) -> Value {
    json!({ "file": { "filename": name, "filesize": size } })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_offer_is_refused_before_anything_moves() {
    let inbox = Inbox::new();
    for offer in [
        json!(null),
        json!("file"),
        json!({}),
        json!({ "file": null }),
        json!({ "file": { "filename": "a.txt" } }),
        json!({ "file": { "filename": "a.txt", "filesize": -1 } }),
        json!({ "file": { "filename": "a.txt", "filesize": "5" } }),
        json!({ "file": { "filename": 7, "filesize": 5 } }),
        a_file("../a.txt", 5),
        a_file("sub/a.txt", 5),
        a_file("sub\\a.txt", 5),
        a_file("", 5),
        a_file("..", 5),
        json!({ "message": "hi" }),
    ] {
        let (received, answer) = from_hand(offer.clone(), Vec::new(), &inbox).await;
        assert!(
            matches!(received, Err(Error::Protocol(_) | Error::Unsupported(_))),
            "{offer}: {received:?}"
        );
        assert_eq!(answer, None);
    }
    assert_eq!(saved(inbox.dir.path()), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn more_or_fewer_bytes_than_offered_save_nothing() {
    for sent in [11, 9] {
        let inbox = Inbox::new();
        let (received, answer) = from_hand(a_file("a.bin", 10), vec![vec![1; sent]], &inbox).await;
        let received = received.unwrap();
        assert!(!received.arrived(), "{sent}: {received:?}");
        assert!(matches!(
            received.error,
            Some(Error::Protocol(_) | Error::Connection(_) | Error::GaveUp)
        ));
        assert!(answer.is_none_or(|a| a["ack"] != "ok"));
        assert_eq!(saved(inbox.dir.path()), []);
    }
}

/// A server that welcomes, then says something bigger than any Wormhole
/// message.
#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_mailbox_message_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (_, mut ws) = ServerBuilder::new().accept(stream).await.unwrap();
        let huge = json!({ "type": "welcome", "welcome": { "motd": "x".repeat(2 << 20) } });
        let _ = ws.send(Message::text(huge.to_string())).await;
        while ws.next().await.is_some() {}
    });
    let code = parse_code("1-a-b").unwrap().unwrap();
    let error = join(&code, options).await.err();
    assert!(matches!(error, Some(Error::Server(_))), "{error:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_a_link_names_is_used_only_when_allowed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    let link = "wormhole-transfer:4-a-b?rendezvous=wss%3A%2F%2Fexample.org%3A4000";
    let code = parse_code(link).unwrap().unwrap();
    assert_eq!(code.rendezvous(), Some("wss://example.org:4000/v1"));
    let error = join(&code, options).await.err();
    assert_eq!(error, Some(Error::ServerNotAllowed));
    let dialled = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(dialled.is_err(), "nothing connects");
}

#[tokio::test]
async fn what_cannot_be_sent_is_refused_before_anybody_is_contacted() {
    // Nothing listens there: a try to connect would be another error.
    let options = at("ws://127.0.0.1:1/v1".to_owned());
    let unknown_size = {
        let mut item = claimed(1, None, vec![1], false);
        item.item.size = None;
        item
    };
    let with_kind = |kind| {
        let mut item = claimed(1, None, vec![1], false);
        item.item.kind = kind;
        item
    };
    let named = |name: &str| {
        let mut item = claimed(1, None, vec![1], false);
        item.item.path = Some(name.to_owned());
        item
    };
    for items in [
        Vec::new(),
        vec![unknown_size],
        vec![with_kind(ItemKind::Text)],
        vec![with_kind(ItemKind::Dir)],
        vec![named("../a")],
    ] {
        let error = allocate(items, options.clone(), Cancel::never())
            .await
            .err();
        assert!(
            matches!(error, Some(Error::Invalid(_) | Error::Unsupported(_))),
            "{error:?}"
        );
    }
}

#[test]
fn codes_and_uris_parse() {
    let code = |s: &str| parse_code(s).map(|r| r.unwrap().expose().to_owned());
    assert_eq!(
        code(" 7-guitarist-revenge\n").as_deref(),
        Some("7-guitarist-revenge")
    );
    assert_eq!(code("15-a").as_deref(), Some("15-a"));
    assert_eq!(
        code("wormhole-transfer:4-hurricane-equipment").as_deref(),
        Some("4-hurricane-equipment")
    );
    let uri = "wormhole-transfer:4-hurricane-equipment?version=0\
               &rendezvous=wss%3A%2F%2Fexample.org%3A4000&role=follower";
    let parsed = parse_code(uri).unwrap().unwrap();
    assert_eq!(parsed.rendezvous(), Some("wss://example.org:4000/v1"));
    // Only a public server over TLS.
    for server in [
        "ws://example.org:4000",
        "wss://localhost:4000",
        "wss://127.0.0.1",
        "wss://192.168.1.2:4000",
        "wss://[::1]:4000",
        "wss://router.local",
        "wss://user@example.org",
        "http://example.org",
    ] {
        let uri = format!("wormhole-transfer:4-a?rendezvous={server}");
        assert!(parse_code(&uri).unwrap().is_err(), "{server}");
    }
    for not_a_code in [
        "",
        "7",
        "guitarist-revenge",
        "7-",
        "7--x",
        "waft://receive#abc",
        "7-a b",
    ] {
        assert!(parse_code(not_a_code).is_none(), "{not_a_code:?}");
    }
    for bad in ["role=leader", "color=blue"] {
        let uri = format!("wormhole-transfer:4-a?{bad}");
        assert!(parse_code(&uri).unwrap().is_err(), "{bad}");
    }
}

#[test]
fn sealed_boxes_open_only_with_their_key() {
    let key = [1; 32];
    let sealed = seal(&key, b"hello");
    assert_eq!(open(&key, &sealed).unwrap(), b"hello");
    assert!(open(&[2; 32], &sealed).is_none());
    assert!(open(&key, &sealed[..10]).is_none());
}

#[test]
fn hints_round_trip() {
    let hints = Hints {
        direct: vec![("192.168.1.5".into(), 4000)],
        relays: vec![("transit.example".into(), 4001)],
    };
    let mode = Transit::DirectOrRelay("transit.example:4001".into());
    assert_eq!(Hints::from_json(&hints.to_json(&mode)), hints);
}
