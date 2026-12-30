//! Both sides on loopback, through the public API, against a mailbox server and
//! a transit relay that follow `server-protocol.md` and `transit.md`. Where a
//! test needs a peer that misbehaves, it is written by hand on the protocol
//! modules.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use data_encoding::HEXLOWER;
use n0_future::boxed::BoxFuture;
use n0_future::{SinkExt, StreamExt};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{
    Accepted, ActivePath, Cancel, Canceller, Destination, Event, Events, Folder, FolderOptions,
    Intent, ItemWriter, Outgoing, SendEnd, Source, SourceReader, from_paths,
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
        incoming.accept(yes, None).await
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
        incoming.accept(yes, None).await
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
        incoming.accept(yes, None).await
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
            incoming.accept(yes, None).await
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

/// The default mode meets a peer that only relays.
#[tokio::test(flavor = "multi_thread")]
async fn direct_or_relay_uses_the_relay_when_that_is_the_way() {
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("a.txt", b"either way")]);
    let either = servers.options(Transit::DirectOrRelay(servers.relay.clone()));
    let pending = offered(items, either).await;
    let code = pending.code.clone();
    let inbox = Inbox::new();
    let (sent, received) = tokio::join!(pending.send(Events::default()), async {
        let incoming = join(&code, servers.relayed()).await.unwrap();
        let yes = inbox.yes(&incoming.id);
        incoming.accept(yes, None).await
    });
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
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
    drop(offered(items.clone(), servers.relayed()).await);
    servers.until(|s| s.released.len() == 2).await;
    // Nor does a code wait for good.
    let sent = offered(items, servers.relayed()).await;
    let sent = sent.send(Events::default()).await;
    assert_eq!(sent.error, Some(Error::TimedOut("the receiver")));
    assert_eq!(sent.items[0].end, SendEnd::NotDelivered);
    servers.until(|s| s.released.len() == 3).await;
}

/// A code does not wait on a mailbox server that is gone without a word.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_mailbox_server_ends_the_wait() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (_, mut ws) = ServerBuilder::new().accept(stream).await.unwrap();
        for said in [
            json!({ "type": "welcome", "welcome": {} }),
            json!({ "type": "allocated", "nameplate": "1" }),
            json!({ "type": "claimed", "mailbox": "m" }),
        ] {
            ws.send(Message::text(said.to_string())).await.unwrap();
        }
        // Open, but it reads and answers nothing more.
        std::future::pending::<()>().await;
        drop(ws);
    });
    let (_keep, items) = files(&[("a.txt", b"a")]);
    let sent = offered(items, options).await.send(Events::default()).await;
    assert_eq!(sent.error, Some(Error::TimedOut("the mailbox server")));
}

/// A source that never says it is empty does not outlive a cancel.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_empty_source_can_be_cancelled() {
    let servers = Servers::start().await;
    let cancel = Canceller::default();
    let stuck = claimed(0, None, vec![], true);
    let pending = allocate(vec![stuck], servers.relayed(), cancel.token())
        .await
        .unwrap();
    let code = pending.code.clone();
    let (sent, received) = tokio::join!(pending.send(Events::default()), async {
        let receiving = join(&code, servers.relayed());
        tokio::join!(receiving, async {
            servers.until(|s| !s.released.is_empty()).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.cancel();
        })
        .0
    });
    assert!(sent.cancelled, "{sent:?}");
    assert_eq!(received.err(), Some(Error::GaveUp));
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
            incoming.accept(yes, None).await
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
    assert_eq!(received.items[0].result.status, Status::Cancelled);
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
                let received = incoming.accept(yes, None).await;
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
    let mut mailbox = mailbox::join(&servers.mailbox, code.expose(), false)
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
    from_hand_staged(offer, records, inbox, None).await
}

async fn from_hand_staged(
    offer: Value,
    records: Vec<Vec<u8>>,
    inbox: &Inbox,
    staging: Option<Staging>,
) -> (Result<ReceiveReport, Error>, Option<Value>) {
    from_hand_into(offer, records, |id| inbox.yes(id), staging).await
}

async fn from_hand_into(
    offer: Value,
    records: Vec<Vec<u8>>,
    yes: impl FnOnce(&str) -> Accepted,
    staging: Option<Staging>,
) -> (Result<ReceiveReport, Error>, Option<Value>) {
    let servers = Servers::start().await;
    let nameplate = mailbox::allocate(&servers.mailbox, "by-hand")
        .await
        .unwrap();
    let code = parse_code(nameplate.code()).unwrap().unwrap();
    let (answer, received) =
        tokio::join!(sender_by_hand(&servers, nameplate, offer, records), async {
            let incoming = join(&code, servers.relayed()).await?;
            let yes = yes(&incoming.id);
            Ok(incoming.accept(yes, staging).await)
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
        assert_eq!(received.items[0].result.status, Status::Failed);
        assert!(matches!(
            received.error,
            Some(Error::Protocol(_) | Error::Connection(_) | Error::GaveUp)
        ));
        assert!(answer.is_none_or(|a| a["ack"] != "ok"));
        assert_eq!(saved(inbox.dir.path()), []);
    }
}

/// A receiver's answer is one short line, and more than that is not read.
#[tokio::test(flavor = "multi_thread")]
async fn an_overlong_acknowledgement_is_refused() {
    let servers = Servers::start().await;
    let (_keep, items) = files(&[("a.bin", b"a")]);
    let pending = offered(items, servers.relayed()).await;
    let code = pending.code.clone();
    let ack = json!({ "ack": "ok", "more": "x".repeat(5000) });
    let (sent, ()) = tokio::join!(
        pending.send(Events::default()),
        receiver_by_hand(&servers, &code, 1, Some(ack))
    );
    assert!(matches!(sent.error, Some(Error::Protocol(_))), "{sent:?}");
    assert_eq!(sent.items[0].end, SendEnd::Unconfirmed);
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

/// A link's server is public, however its address is spelled.
#[test]
fn a_link_server_that_looks_local_is_refused() {
    for server in [
        "127.1",
        "2130706433",
        "0x7f.1",
        "localhost.",
        "LOCALHOST",
        "router.local.",
        "router",
        "nas.lan",
        "nas.home.arpa",
        "nas.internal",
        "100.100.1.1",
        "0.0.0.1",
        "169.254.169.254",
        "[fe80::1%251]",
        "[::ffff:10.0.0.1]",
        "[::127.0.0.1]",
        "[64:ff9b::a00:1]",
        "::1",
        "[::1",
        "127.0.0.1:1:2",
        "example.org\\@127.0.0.1",
    ] {
        let uri = format!("wormhole-transfer:4-a?rendezvous=wss://{server}");
        assert!(parse_code(&uri).unwrap().is_err(), "{server}");
    }
    for server in [
        "example.org.",
        "a.example.org:443",
        "8.8.8.8",
        "[2606:4700::1111]",
    ] {
        let uri = format!("wormhole-transfer:4-a?rendezvous=wss://{server}");
        assert!(parse_code(&uri).unwrap().is_ok(), "{server}");
    }
    for ip in ["10.0.0.1", "127.0.0.1", "::1", "fd00::1", "2002:7f00:1::"] {
        assert!(!is_public(ip.parse().unwrap()), "{ip}");
    }
    assert!(is_public("64:ff9b::808:808".parse().unwrap()));
}

/// A server a link named is checked again at the addresses its name has.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_server_at_a_local_address_is_not_dialled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    let code = Code {
        code: "4-a-b".to_owned(),
        rendezvous: Some(options.mailbox.clone()),
    };
    let error = join(&code, options).await.err();
    assert_eq!(error, Some(Error::ServerNotAllowed));
    let dialled = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(dialled.is_err(), "nothing connects");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endless_upgrade_answer_is_cut_off() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.write_all(b"HTTP/1.1 101 x\r\na: ").await;
        while stream.write_all(&[b'a'; 4096]).await.is_ok() {}
    });
    let code = parse_code("1-a-b").unwrap().unwrap();
    let joined = tokio::time::timeout(Duration::from_secs(5), join(&code, options)).await;
    let error = joined.expect("the answer was read on and on").err();
    assert!(matches!(error, Some(Error::Server(_))), "{error:?}");
}

/// A server that pings and never reads is not read on and on, as each ping
/// would leave a pong waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_only_pings_is_no_longer_read() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    let code = parse_code("1-a-b").unwrap().unwrap();
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let (_, ws) = ServerBuilder::new().accept(stream).await.unwrap();
        let mut stream = ws.into_inner();
        // Pings of 125 bytes, as raw frames: 32 MiB of them.
        let mut ping = vec![0x89, 125];
        ping.resize(127, 0);
        let pings = ping.repeat(500);
        let flood = async {
            for _ in 0..500 {
                if stream.write_all(&pings).await.is_err() {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(3), flood).await
    };
    tokio::select! {
        sent = server => assert!(sent.is_err(), "every ping was read"),
        joined = join(&code, options) => panic!("{:?}", joined.err()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_record_is_refused() {
    let inbox = Inbox::new();
    let records = vec![Vec::new(), b"x".to_vec()];
    let (received, _) = from_hand(a_file("a", 1), records, &inbox).await;
    let received = received.unwrap();
    assert!(!received.arrived(), "{received:?}");
    assert!(matches!(received.error, Some(Error::Protocol(_))));
    assert_eq!(saved(inbox.dir.path()), []);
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

/// The keys as every Wormhole client derives them, computed with OpenSSL.
#[test]
fn derived_keys_match_other_clients() {
    let key: [u8; 32] = std::array::from_fn(|i| i as u8);
    assert_eq!(
        HEXLOWER.encode(&phase_key(&key, "side", "version")),
        "14b8e0a110940d8abe7f720e394f08601ba21d191507b928ab5763fc2173f48e"
    );
    assert_eq!(
        HEXLOWER.encode(&transit_key(&key)),
        "9329a646acaba7172c557c7971191ec6a1e287f84abe58c60dce2659c44c2925"
    );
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

/// What a destination was asked to do, in order, and what it is told to do
/// wrong. Everything else is `Folder`'s.
#[derive(Clone, Default)]
struct Script {
    log: Arc<Mutex<Vec<String>>>,
    fail_finish: bool,
    cancel_on_write: Option<Canceller>,
}

impl Script {
    fn note(&self, line: impl Into<String>) {
        self.log.lock().unwrap().push(line.into());
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn yes(&self, inbox: &Inbox, id: &str) -> Accepted {
        let mut accepted = inbox.yes(id);
        accepted.destination = Box::new(Recording {
            script: self.clone(),
            inner: accepted.destination,
        });
        accepted
    }
}

struct Recording {
    script: Script,
    inner: Box<dyn Destination>,
}

fn path_of(item: &Item) -> String {
    item.path.clone().unwrap_or_default()
}

impl Destination for Recording {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        let mut names: Vec<_> = items.iter().map(path_of).collect();
        names.sort();
        self.script.note(format!("prepare {}", names.join(" ")));
        self.inner.prepare(items)
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.inner.partial(item)
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        self.script.note(format!("open {}", path_of(item)));
        let (script, opening) = (self.script.clone(), self.inner.open(item, offset));
        Box::pin(async move {
            let writer: Box<dyn ItemWriter> = Box::new(Noted {
                script,
                inner: opening.await?,
            });
            Ok(writer)
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.dir(item)
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.inner.text(item)
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        self.script.note("discard_partials");
        self.inner.discard_partials()
    }

    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        self.script.note(format!("finish {whole}"));
        let fail = self.script.fail_finish;
        let finishing = self.inner.finish(whole);
        Box::pin(async move {
            finishing.await?;
            if fail {
                return Err(FailReason::NotSaved);
            }
            Ok(())
        })
    }
}

struct Noted {
    script: Script,
    inner: Box<dyn ItemWriter>,
}

impl ItemWriter for Noted {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        if let Some(cancel) = &self.script.cancel_on_write {
            cancel.cancel();
        }
        self.inner.write(bytes)
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        self.script.note("commit");
        self.inner.commit(intent)
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        self.inner.keep()
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.script.note("discard");
        self.inner.discard()
    }
}

/// A staging folder, which must be empty whenever a receive is over.
struct Room(TempDir);

impl Room {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn staging(&self) -> Option<Staging> {
        Some(Staging::new(self.0.path(), 4 << 20, 16))
    }

    fn is_empty(&self) -> bool {
        std::fs::read_dir(self.0.path()).unwrap().next().is_none()
    }
}

const PHOTOS: [(&str, &[u8]); 3] = [
    ("photos/a.txt", b"first"),
    ("photos/empty", b""),
    ("photos/trip/b.bin", &[9; 600_000]),
];

/// Sends `items` and accepts them as `script` says, with `staging`.
async fn folder_over(
    items: Vec<Outgoing>,
    script: &Script,
    inbox: &Inbox,
    staging: Option<Staging>,
    select: Option<Vec<String>>,
) -> (SendReport, ReceiveReport, Listing) {
    let servers = Servers::start().await;
    let pending = offered(items, servers.relayed()).await;
    let code = pending.code.clone();
    let (sent, (received, listing)) = tokio::join!(pending.send(Events::default()), async {
        let incoming = join(&code, servers.relayed()).await.unwrap();
        let listing = incoming.listing.clone();
        let mut yes = script.yes(inbox, &incoming.id);
        yes.items = select;
        (incoming.accept(yes, staging).await, listing)
    });
    (sent, received, listing)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_checked_whole_and_saved_under_its_real_names() {
    let (_keep, items) = files(&PHOTOS);
    let (script, inbox, room) = (Script::default(), Inbox::new(), Room::new());
    let (sent, received, listing) = folder_over(items, &script, &inbox, room.staging(), None).await;
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
    assert!(
        matches!(&listing, Listing::Folder { name, files: 3, bytes: 600_005, zip_bytes }
            if name == "photos" && *zip_bytes > 600_005),
        "{listing:?}"
    );
    let want = PHOTOS.map(|(name, bytes)| (name.to_owned(), bytes.to_vec()));
    assert_eq!(saved(inbox.dir.path()), want);
    assert!(room.is_empty());
    let log = script.log();
    assert_eq!(
        log[0],
        "prepare photos/a.txt photos/empty photos/trip/b.bin"
    );
    assert_eq!(log.iter().filter(|l| l.starts_with("prepare")).count(), 1);
    assert_eq!(log[log.len() - 2..], ["discard_partials", "finish true"]);
    let done = Event::Progress {
        done: 600_005,
        total: Some(600_005),
    };
    assert!(inbox.events.lock().unwrap().contains(&done));
}

#[tokio::test(flavor = "multi_thread")]
async fn several_files_go_in_a_folder_of_their_own() {
    let (_keep, items) = files(&[("one", b"1"), ("two", b"22")]);
    let (script, inbox, room) = (Script::default(), Inbox::new(), Room::new());
    let (sent, received, listing) = folder_over(items, &script, &inbox, room.staging(), None).await;
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
    assert!(matches!(&listing, Listing::Folder { name, .. } if name == "files"));
    let want = [("files/one", b"1".to_vec()), ("files/two", b"22".to_vec())];
    assert_eq!(
        saved(inbox.dir.path()),
        want.map(|(n, b)| (n.to_owned(), b))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_without_room_is_declined_before_its_bytes_move() {
    for limits in [None, Some((10, 16)), Some((4 << 20, 2))] {
        let (_keep, items) = files(&PHOTOS);
        let (script, inbox, room) = (Script::default(), Inbox::new(), Room::new());
        let staging = limits.map(|(bytes, files)| Staging::new(room.0.path(), bytes, files));
        let (sent, received, _) = folder_over(items, &script, &inbox, staging, None).await;
        assert!(sent.declined, "{sent:?}");
        assert!(matches!(
            received.error,
            Some(Error::Invalid(_) | Error::TooLarge)
        ));
        assert_eq!(script.log(), ["discard_partials", "finish false"]);
        assert!(room.is_empty() && saved(inbox.dir.path()).is_empty());
    }
}

/// A folder of empty files is done from the start, which is said once and not
/// with every record.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_is_said_once() {
    let zip = zip_of(&[("one", b""), ("two", b"")]);
    let records = zip.iter().map(|byte| vec![*byte]).collect();
    let (inbox, room) = (Inbox::new(), Room::new());
    let offer = a_folder(zip.len(), 2, 0);
    let (received, _) = from_hand_staged(offer, records, &inbox, room.staging()).await;
    assert!(received.unwrap().arrived());
    let events = inbox.events.lock().unwrap();
    let said = events
        .iter()
        .filter(|e| matches!(e, Event::Progress { .. }));
    // More only if it takes longer than PROGRESS_EVERY.
    assert!((1..zip.len() / 4).contains(&said.count()), "{events:?}");
}

/// The app takes what it chose, and the sender is not told that all arrived.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_chosen_files_of_a_folder_are_saved() {
    let (_keep, items) = files(&[("d/one", b"1"), ("d/two", b"22")]);
    let (script, inbox, room) = (Script::default(), Inbox::new(), Room::new());
    let chosen = Some(vec!["1".to_owned()]);
    let (sent, received, _) = folder_over(items, &script, &inbox, room.staging(), chosen).await;
    let status: Vec<_> = received.items.iter().map(|i| i.result.status).collect();
    assert_eq!(status, [Status::Skipped, Status::Saved]);
    assert_eq!(saved(inbox.dir.path()).len(), 1);
    assert!(!sent.arrived(), "{sent:?}");
    assert!(room.is_empty());
}

/// A cancel while the files are being saved, and a destination that fails at
/// the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_receive_ends_once_and_cleanly() {
    let (inbox, room) = (Inbox::new(), Room::new());
    let script = Script {
        cancel_on_write: Some(inbox.cancel.clone()),
        ..Script::default()
    };
    let (_keep, items) = files(&PHOTOS);
    let (sent, received, _) = folder_over(items, &script, &inbox, room.staging(), None).await;
    assert!(received.cancelled, "{received:?}");
    assert!(!sent.arrived(), "{sent:?}");
    let log = script.log();
    assert_eq!(
        log[log.len() - 3..],
        ["discard", "discard_partials", "finish false"]
    );
    assert!(room.is_empty());

    // A file whose last write is also its first.
    let inbox = Inbox::new();
    let script = Script {
        cancel_on_write: Some(inbox.cancel.clone()),
        ..Script::default()
    };
    let (_keep, items) = files(&[("one.txt", b"one record")]);
    let (sent, received, _) = folder_over(items, &script, &inbox, None, None).await;
    assert!(received.cancelled && !received.arrived(), "{received:?}");
    assert!(!sent.arrived(), "{sent:?}");
    assert!(!script.log().contains(&"commit".to_owned()));

    let (inbox, room) = (Inbox::new(), Room::new());
    let script = Script {
        fail_finish: true,
        ..Script::default()
    };
    let (_keep, items) = files(&PHOTOS);
    let (sent, received, _) = folder_over(items, &script, &inbox, room.staging(), None).await;
    assert_eq!(received.error, Some(Error::NotSaved(FailReason::NotSaved)));
    assert!(received.items.iter().all(|i| !i.result.arrived()));
    assert_eq!(sent.items[0].end, SendEnd::Failed(FailReason::NotSaved));
    assert!(room.is_empty());
}

/// A zip of these files, as this crate writes it.
fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let sizes = files.iter().map(|(n, d)| ((*n).to_owned(), d.len() as u64));
    let mut plan = zip::Plan::new(sizes.collect()).unwrap();
    let mut out = Vec::new();
    for (i, (_, data)) in files.iter().enumerate() {
        out.extend(plan.local_header(i));
        out.extend_from_slice(data);
        out.extend(plan.descriptor(i, crc32fast::hash(data)));
    }
    out.extend(plan.directory());
    out
}

fn a_folder(zip_bytes: usize, files: u64, bytes: u64) -> Value {
    json!({ "directory": {
        "mode": "zipfile/deflated", "dirname": "d", "zipsize": zip_bytes,
        "numbytes": bytes, "numfiles": files,
    }})
}

/// A one-entry deflated zip of `data` as `x`.
fn deflated(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    let packed = encoder.finish().unwrap();
    // The stored zip of one empty file, with its method, data and descriptor
    // replaced. The central directory is never reached: the bytes are too many.
    let mut out = zip_of(&[("x", b"")]);
    out[8] = 8;
    out.splice(31..31, packed);
    out
}

/// The Python program gives each file the mode that the zip names.
#[test]
fn a_zip_says_its_files_can_be_read() {
    let zip = zip_of(&[("a", b"x")]);
    let central = zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    assert_eq!(zip[central + 5], 3, "made on Unix");
    let mode = u16::from_le_bytes([zip[central + 40], zip[central + 41]]);
    assert_eq!(mode, 0o100_644);
}

/// Zips that lie, climb out, link, repeat a name or blow up, written by hand.
/// Nothing of any of them is saved or left in staging.
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_folder_saves_nothing() {
    let good = zip_of(&[("a", b"hello")]);
    let climbs = zip_of(&[("a", b"hello"), ("../evil", b"x")]);
    let twice = zip_of(&[("a", b"1"), ("a", b"2")]);
    let under_a_file = zip_of(&[("a", b"1"), ("a/b", b"2")]);
    let mut link = zip_of(&[("a", b"/etc/passwd")]);
    let at = link.len() - 22 - 1 - 46 + 38;
    link[at..at + 4].copy_from_slice(&(0o120_777_u32 << 16).to_le_bytes());
    // 8 MiB of zeros deflated to a few KiB, claiming to be 5 bytes.
    let bomb = deflated(&vec![0; 8 << 20]);
    let names: Vec<String> = (0..40).map(|i| i.to_string()).collect();
    let many: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    let many = zip_of(&many);

    let n = good.len();
    let path = Error::Protocol("a path in the folder is not allowed");
    let more = Error::Protocol("more bytes than it offered");
    let other = Error::Protocol("the folder is not what it offered");
    let cases = [
        (a_folder(climbs.len(), 2, 6), climbs, path.clone()),
        (a_folder(twice.len(), 2, 2), twice, path.clone()),
        (a_folder(under_a_file.len(), 2, 2), under_a_file, path),
        (
            a_folder(link.len(), 1, 11),
            link,
            Error::Protocol("a link in the folder"),
        ),
        (a_folder(bomb.len(), 1, 5), bomb, more.clone()),
        (a_folder(many.len(), 1, 0), many, Error::TooLarge),
        // More and less zip than offered.
        (a_folder(n - 1, 1, 5), good.clone(), more.clone()),
        (
            a_folder(n + 1, 1, 5),
            good.clone(),
            Error::Connection("the other side hung up"),
        ),
        // More and fewer files, then bytes, than offered.
        (a_folder(n, 0, 5), good.clone(), other.clone()),
        (a_folder(n, 2, 5), good.clone(), other.clone()),
        (a_folder(n, 1, 4), good.clone(), more),
        (a_folder(n, 1, 6), good.clone(), other),
    ];
    for (offer, zip, why) in cases {
        let (inbox, room) = (Inbox::new(), Room::new());
        let (case, again) = (offer.to_string(), (offer.clone(), zip.clone()));
        let (received, answer) = from_hand_staged(offer, vec![zip], &inbox, room.staging()).await;
        let received = received.unwrap();
        assert_eq!(received.error, Some(why.clone()), "{case}");
        assert!(answer.is_none_or(|a| a["ack"] != "ok"), "{case}");
        assert_eq!(saved(inbox.dir.path()), [], "{case}");
        assert!(room.is_empty(), "{case}");

        // Straight into a private destination, it ends the same.
        let shelf = Shelf::default();
        let (offer, zip) = again;
        let yes = |_: &str| shelf.yes(&inbox);
        let (received, answer) = from_hand_into(offer, vec![zip], yes, shelf.staging()).await;
        assert_eq!(received.unwrap().error, Some(why), "{case}");
        assert!(answer.is_none_or(|a| a["ack"] != "ok"), "{case}");
        shelf.has_ended(false);
        assert!(shelf.0.lock().unwrap().names.is_empty(), "{case}");
    }
    // The same road saves a good one.
    let (inbox, room) = (Inbox::new(), Room::new());
    let offer = a_folder(n, 1, 5);
    let (received, answer) = from_hand_staged(offer, vec![good], &inbox, room.staging()).await;
    assert!(received.unwrap().arrived());
    assert_eq!(answer.unwrap()["ack"], "ok");
    assert_eq!(
        saved(inbox.dir.path()),
        [("d/a".to_owned(), b"hello".to_vec())]
    );
}

/// A private destination: it takes files by their ids, and hears their names
/// at the end.
#[derive(Clone, Default)]
struct Shelf(Arc<Mutex<Shelved>>);

#[derive(Default)]
struct Shelved {
    files: HashMap<String, Vec<u8>>,
    names: Vec<(String, String)>,
    /// Writers that were neither committed nor discarded.
    open: usize,
    ends: Vec<bool>,
    full_after: Option<usize>,
    fail_commit: bool,
}

impl Shelf {
    fn yes(&self, inbox: &Inbox) -> Accepted {
        let mut accepted = Accepted::new(Box::new(self.clone()), inbox.cancel.token());
        accepted.events = recorder(&inbox.events, &inbox.connected);
        accepted
    }

    fn staging(&self) -> Option<Staging> {
        Some(Staging::in_destination(4 << 20, 16))
    }

    fn has_ended(&self, whole: bool) {
        let shelf = self.0.lock().unwrap();
        assert_eq!((shelf.open, &shelf.ends[..]), (0, &[whole][..]));
    }
}

impl Destination for Shelf {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        let mut shelf = self.0.lock().unwrap();
        assert!(shelf.names.is_empty() && shelf.open == 0);
        shelf.names = items.iter().map(|i| (i.id.clone(), path_of(i))).collect();
        Box::pin(async { Ok(()) })
    }

    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }

    fn open(&self, item: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        assert_eq!((&item.path, item.size), (&None, None));
        self.0.lock().unwrap().open += 1;
        let writer = Shelving {
            shelf: self.clone(),
            id: item.id.clone(),
            bytes: Vec::new(),
        };
        Box::pin(async { Ok(Box::new(writer) as Box<dyn ItemWriter>) })
    }

    fn dir(&self, _: &Item) -> BoxFuture<ItemResult> {
        unreachable!("only files")
    }

    fn text(&self, _: &Item) -> BoxFuture<ItemResult> {
        unreachable!("only files")
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }

    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        self.0.lock().unwrap().ends.push(whole);
        Box::pin(async { Ok(()) })
    }
}

struct Shelving {
    shelf: Shelf,
    id: String,
    bytes: Vec<u8>,
}

impl ItemWriter for Shelving {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        self.bytes.extend_from_slice(&bytes);
        let full = self.shelf.0.lock().unwrap().full_after;
        let fits = full.is_none_or(|most| self.bytes.len() <= most);
        Box::pin(async move { fits.then_some(()).ok_or(FailReason::NotSaved) })
    }

    fn commit(self: Box<Self>, _: Intent) -> BoxFuture<ItemResult> {
        let mut shelf = self.shelf.0.lock().unwrap();
        shelf.open -= 1;
        if shelf.fail_commit {
            return Box::pin(async { ItemResult::failed("", FailReason::StorageFull) });
        }
        shelf.files.insert(self.id.clone(), self.bytes.clone());
        Box::pin(async { ItemResult::new("", Status::Received) })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        unreachable!("nothing resumes")
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.shelf.0.lock().unwrap().open -= 1;
        Box::pin(async {})
    }
}

/// Sends `PHOTOS` to `shelf`, of which the app chose `select`.
async fn photos_to(shelf: &Shelf, select: Option<Vec<String>>) -> (SendReport, ReceiveReport) {
    let servers = Servers::start().await;
    let (_keep, items) = files(&PHOTOS);
    let pending = offered(items, servers.relayed()).await;
    let code = pending.code.clone();
    tokio::join!(pending.send(Events::default()), async {
        let incoming = join(&code, servers.relayed()).await.unwrap();
        let mut yes = shelf.yes(&Inbox::new());
        yes.items = select;
        incoming.accept(yes, shelf.staging()).await
    })
}

/// So its room is needed once: nothing else is written anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_private_destination_takes_a_folder_as_it_unpacks() {
    let shelf = Shelf::default();
    let (sent, received) = photos_to(&shelf, None).await;
    assert!(
        sent.arrived() && received.arrived(),
        "{sent:?} {received:?}"
    );
    shelf.has_ended(true);
    let shelved = shelf.0.lock().unwrap();
    let got = shelved.names.iter().map(|(id, name)| {
        assert!(received.items.iter().any(|i| i.result.id == *id));
        (name.as_str(), &shelved.files[id][..])
    });
    let mut got: Vec<_> = got.collect();
    got.sort_unstable();
    assert_eq!(got, PHOTOS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_destination_hears_only_the_chosen_names() {
    let shelf = Shelf::default();
    let (sent, received) = photos_to(&shelf, Some(vec!["1".to_owned()])).await;
    let status: Vec<_> = received.items.iter().map(|i| i.result.status).collect();
    assert_eq!(status, [Status::Skipped, Status::Received, Status::Skipped]);
    assert!(!sent.arrived() && !received.arrived());
    assert_eq!(shelf.0.lock().unwrap().names.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_destination_that_is_full_ends_the_receive() {
    let shelf = Shelf::default();
    shelf.0.lock().unwrap().full_after = Some(300_000);
    let (sent, received) = photos_to(&shelf, None).await;
    let full = Some(Error::NotSaved(FailReason::NotSaved));
    assert_eq!(received.error, full);
    assert!(!sent.arrived(), "{sent:?}");
    shelf.has_ended(false);
    assert!(shelf.0.lock().unwrap().names.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_destination_that_cannot_commit_ends_the_receive() {
    let shelf = Shelf::default();
    shelf.0.lock().unwrap().fail_commit = true;
    let (sent, received) = photos_to(&shelf, None).await;
    let full = Some(Error::NotSaved(FailReason::StorageFull));
    assert_eq!(received.error, full);
    assert!(!sent.arrived(), "{sent:?}");
    shelf.has_ended(false);
    assert!(shelf.0.lock().unwrap().names.is_empty());
}

async fn a_folder_cancel(from_sender: bool, private: bool) {
    let servers = Servers::start().await;
    let mut first = claimed(100, None, vec![1; 100], false);
    first.item.path = Some("d/first".to_owned());
    let mut second = claimed(2 << 20, None, vec![2; 1 << 20], true);
    second.item.path = Some("d/second".to_owned());
    let cancel = Canceller::default();
    let pending = allocate(vec![first, second], servers.relayed(), cancel.token())
        .await
        .unwrap();
    let code = pending.code.clone();
    let (inbox, room, shelf) = (Inbox::new(), Room::new(), Shelf::default());
    let (sent, received, ()) = tokio::join!(
        pending.send(Events::default()),
        async {
            let incoming = join(&code, servers.relayed()).await.unwrap();
            if private {
                incoming.accept(shelf.yes(&inbox), shelf.staging()).await
            } else {
                let yes = inbox.yes(&incoming.id);
                incoming.accept(yes, room.staging()).await
            }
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
    assert!(
        sent.cancelled && received.cancelled,
        "{sent:?} {received:?}"
    );
    assert!(room.is_empty());
    assert_eq!(saved(inbox.dir.path()), []);
    if private {
        shelf.has_ended(false);
        assert!(shelf.0.lock().unwrap().names.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_cancelled_by_either_side_leaves_nothing() {
    for private in [false, true] {
        a_folder_cancel(true, private).await;
        a_folder_cancel(false, private).await;
    }
}

/// A server that hands our own messages back as the other side's gets no offer.
#[tokio::test(flavor = "multi_thread")]
async fn an_echoing_server_gets_no_offer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = at(format!("ws://{}/v1", listener.local_addr().unwrap()));
    let phases = Arc::new(Mutex::new(Vec::new()));
    let seen = phases.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (_, mut ws) = ServerBuilder::new().accept(stream).await.unwrap();
        let say = |v: Value| Message::text(v.to_string());
        let _ = ws
            .send(say(json!({ "type": "welcome", "welcome": {} })))
            .await;
        while let Some(Ok(m)) = ws.next().await {
            let Some(text) = m.as_text() else { continue };
            let m: Value = serde_json::from_str(text).unwrap();
            let reply = match m["type"].as_str().unwrap() {
                "allocate" => json!({ "type": "allocated", "nameplate": "1" }),
                "claim" => json!({ "type": "claimed", "mailbox": "m" }),
                "add" => {
                    seen.lock()
                        .unwrap()
                        .push(m["phase"].as_str().unwrap().to_owned());
                    json!({ "type": "message", "side": "mirror", "phase": m["phase"], "body": m["body"] })
                }
                _ => continue,
            };
            let _ = ws.send(say(reply)).await;
        }
    });
    let (_keep, items) = files(&[("a", b"a")]);
    let report = offered(items, options).await.send(Events::default()).await;
    assert_eq!(report.error, Some(Error::WrongCode));
    assert_eq!(*phases.lock().unwrap(), ["pake", "version"]);
}

/// Changed zips are errors, never a panic or more bytes than offered.
#[test]
fn changed_zips_never_panic() {
    let packed = {
        use std::io::Write;
        let level = flate2::Compression::default();
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), level);
        e.write_all(&[5; 5000]).unwrap();
        e.finish().unwrap()
    };
    let plain = zip_of(&[
        ("a", b"hello"),
        ("b/c", b"PK\x07\x08PK\x07\x08x"),
        ("d/", b""),
    ]);
    let mut flat = zip_of(&[("x", b"")]);
    flat[8] = 8;
    flat.splice(31..31, packed);
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as usize % below
    };
    let edges = [0, 1, 8, 0x7f, 0x80, 0xff, b'P', b'K'];
    for round in 0..3_000 {
        let mut zip = if round % 3 == 0 {
            flat.clone()
        } else {
            plain.clone()
        };
        for _ in 0..=random(4) {
            let at = random(zip.len());
            match random(4) {
                0 => zip[at] = edges[random(edges.len())],
                1 => zip[at] ^= 1 << random(8),
                2 => drop(zip.remove(at)),
                _ => zip.insert(at, edges[random(edges.len())]),
            }
        }
        let mut unpack = zip::Unpack::new(6000, 10);
        let (mut pieces, mut out) = (Vec::new(), 0);
        let size = 1 + random(zip.len());
        let fine = zip.chunks(size).all(|part| {
            let mut more = unpack.feed(part, &mut pieces);
            while let Ok(true) = more {
                more = unpack.more(&mut pieces);
            }
            more.is_ok()
        });
        for piece in &pieces {
            if let zip::Piece::Bytes(b) = piece {
                out += b.len();
            }
        }
        assert!(out <= 6000);
        if fine {
            let _ = unpack.finish();
        }
    }
}

/// What a relay does to the first record of the sender.
#[derive(Clone, Copy, Debug)]
enum Meddle {
    Repeat,
    Swap,
    Flip,
    Cut,
    Reflect,
}

/// A relay that changes, repeats, swaps, cuts or sends back records.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_that_alters_records_saves_nothing() {
    use Meddle::{Cut, Flip, Reflect, Repeat, Swap};
    for how in [Repeat, Swap, Flip, Cut, Reflect] {
        let servers = Servers::start().await;
        let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mode = Transit::RelayOnly(relay.local_addr().unwrap().to_string());
        tokio::spawn(meddle(relay, how));
        // Two records of one size, then a rest.
        let contents = vec![7u8; 2 * RECORD + 10];
        let (_keep, items) = files(&[("big", &contents)]);
        let pending = offered(items, servers.options(mode.clone())).await;
        let code = pending.code.clone();
        let inbox = Inbox::new();
        let (sent, received) = tokio::join!(pending.send(Events::default()), async {
            let incoming = join(&code, servers.options(mode)).await.unwrap();
            let yes = inbox.yes(&incoming.id);
            incoming.accept(yes, None).await
        });
        println!("{how:?}: {:?} / {:?}", sent.error, received.error);
        assert!(!sent.arrived() && !received.arrived(), "{how:?}");
        assert_eq!(saved(inbox.dir.path()), [], "{how:?}");
    }
}

async fn meddle(relay: TcpListener, how: Meddle) {
    let mut ends = Vec::new();
    for _ in 0..2 {
        let (stream, _) = relay.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        ends.push(stream);
    }
    let mut hellos = Vec::new();
    for end in &mut ends {
        end.write_all(b"ok\n").await.unwrap();
        let mut hello = String::new();
        end.read_line(&mut hello).await.unwrap();
        end.read_line(&mut hello).await.unwrap();
        hellos.push(hello);
    }
    if hellos[0].starts_with("transit receiver") {
        ends.swap(0, 1);
        hellos.swap(0, 1);
    }
    let (mut receiver, mut sender) = (ends.pop().unwrap(), ends.pop().unwrap());
    sender.write_all(hellos[1].as_bytes()).await.unwrap();
    receiver.write_all(hellos[0].as_bytes()).await.unwrap();
    let mut go = [0; 3];
    sender.read_exact(&mut go).await.unwrap();
    receiver.write_all(&go).await.unwrap();
    let mut records = Vec::new();
    for _ in 0..2 {
        let len = sender.read_u32().await.unwrap();
        let mut record = len.to_be_bytes().to_vec();
        record.resize(4 + len as usize, 0);
        sender.read_exact(&mut record[4..]).await.unwrap();
        records.push(record);
    }
    match how {
        Meddle::Repeat => records.insert(1, records[0].clone()),
        Meddle::Swap => records.swap(0, 1),
        Meddle::Flip => *records[0].last_mut().unwrap() ^= 1,
        Meddle::Cut => records.truncate(1),
        Meddle::Reflect => {
            let _ = sender.write_all(&records[0]).await;
        }
    }
    if !matches!(how, Meddle::Reflect) {
        for record in &records {
            let _ = receiver.write_all(record).await;
        }
    }
    // Both ends hear the hang-up when this returns.
    let _ = receiver.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
}
