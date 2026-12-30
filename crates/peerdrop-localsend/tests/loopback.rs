//! Loopback only, through the public API: the crate against itself, and against
//! a client and a device written by hand after the protocol. No multicast, no
//! fixed port, and nothing that asks a firewall.
#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use n0_future::boxed::BoxFuture;
use peerdrop::token::new_id;
use peerdrop::wire::{DeclineReason, DeviceKind, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{
    Accepted, Cancel, Canceller, Destination, Event, Events, Folder, FolderOptions, Intent,
    ItemWriter, Outgoing, SendEnd, Source, SourceReader,
};
use peerdrop_localsend::{
    Error, Host, Identity, LocalSend, Offer, Peer, Profile, ReceiveReport, Seen, SendReport,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(3);

type Answer = oneshot::Sender<Result<Accepted, DeclineReason>>;

struct TestHost {
    alias: String,
    pin: Option<String>,
    answer_within: Duration,
    offers: mpsc::UnboundedSender<(Offer, Cancel, Answer)>,
    finished: mpsc::UnboundedSender<ReceiveReport>,
    seen: mpsc::UnboundedSender<Seen>,
}

impl Host for TestHost {
    fn profile(&self) -> Profile {
        profile(&self.alias)
    }
    fn interfaces(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    fn pin(&self) -> Option<String> {
        self.pin.clone()
    }
    fn answer_within(&self) -> Duration {
        self.answer_within
    }
    fn seen(&self, seen: Seen) {
        let _ = self.seen.send(seen);
    }
    fn incoming(&self, offer: Offer, gone: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let (answer, answered) = oneshot::channel();
        let _ = self.offers.send((offer, gone, answer));
        Box::pin(async { answered.await.unwrap_or(Err(DeclineReason::UserDeclined)) })
    }
    fn finished(&self, _: String, report: ReceiveReport) {
        let _ = self.finished.send(report);
    }
}

fn profile(alias: &str) -> Profile {
    Profile {
        alias: alias.into(),
        model: Some("Test".into()),
        kind: DeviceKind::Desktop,
    }
}

/// A device that runs, and the folder it saves into.
struct Device {
    local: LocalSend,
    identity: Identity,
    stop: Canceller,
    running: tokio::task::JoinHandle<Result<(), Error>>,
    offers: mpsc::UnboundedReceiver<(Offer, Cancel, Answer)>,
    finished: mpsc::UnboundedReceiver<ReceiveReport>,
    seen: mpsc::UnboundedReceiver<Seen>,
    inbox: tempfile::TempDir,
}

fn device(identity: Identity) -> LocalSend {
    LocalSend::new(identity)
        .listen_on((Ipv4Addr::LOCALHOST, 0).into())
        .idle_timeout(IDLE)
}

async fn start(alias: &str) -> Device {
    start_with(alias, None).await
}

async fn start_with(alias: &str, pin: Option<&str>) -> Device {
    start_as(alias, pin, Duration::from_secs(60)).await
}

async fn start_as(alias: &str, pin: Option<&str>, answer_within: Duration) -> Device {
    let identity = Identity::generate().unwrap();
    start_local(
        alias,
        pin,
        answer_within,
        identity.clone(),
        device(identity),
    )
    .await
}

async fn start_idle(alias: &str, idle: Duration) -> Device {
    let identity = Identity::generate().unwrap();
    let local = device(identity.clone()).idle_timeout(idle);
    start_local(alias, None, WAIT, identity, local).await
}

async fn start_local(
    alias: &str,
    pin: Option<&str>,
    answer_within: Duration,
    identity: Identity,
    local: LocalSend,
) -> Device {
    let (offers_tx, offers) = mpsc::unbounded_channel();
    let (finished_tx, finished) = mpsc::unbounded_channel();
    let (seen_tx, seen) = mpsc::unbounded_channel();
    let host = Arc::new(TestHost {
        alias: alias.into(),
        pin: pin.map(str::to_owned),
        answer_within,
        offers: offers_tx,
        finished: finished_tx,
        seen: seen_tx,
    });
    let stop = Canceller::default();
    let (run, token) = (local.clone(), stop.token());
    let running = tokio::spawn(async move { run.run(host, token).await });
    timeout(WAIT, async {
        while local.port().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    Device {
        local,
        identity,
        stop,
        running,
        offers,
        finished,
        seen,
        inbox: tempfile::tempdir().unwrap(),
    }
}

impl Device {
    fn port(&self) -> u16 {
        self.local.port().unwrap()
    }

    fn peer(&self) -> Peer {
        Peer {
            addr: (Ipv4Addr::LOCALHOST, self.port()).into(),
            fingerprint: self.identity.fingerprint().into(),
        }
    }

    async fn offer(&mut self) -> (Offer, Cancel, Answer) {
        timeout(WAIT, self.offers.recv()).await.unwrap().unwrap()
    }

    /// A yes that saves into the inbox.
    fn yes(&self, cancel: Cancel) -> Accepted {
        let folder = Folder::open(self.inbox.path(), FolderOptions::default()).unwrap();
        Accepted::new(Box::new(folder.delivery("peer", &new_id())), cancel)
    }

    async fn accept(&mut self) -> Offer {
        let (offer, _, answer) = self.offer().await;
        let _ = answer.send(Ok(self.yes(Cancel::never())));
        offer
    }

    async fn report(&mut self) -> ReceiveReport {
        timeout(WAIT, self.finished.recv()).await.unwrap().unwrap()
    }

    /// Every file under the inbox, unfinished ones too.
    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let name = path.strip_prefix(root).unwrap();
                    out.push(name.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(self.inbox.path(), self.inbox.path(), &mut out);
        out.sort();
        out
    }
}

fn outgoing(path: &str, size: u64, source: Source) -> Outgoing {
    Outgoing {
        item: Item {
            id: path.into(),
            kind: ItemKind::File,
            path: Some(path.into()),
            size: Some(size),
            ..Item::default()
        },
        source: Some(source),
    }
}

fn bytes(data: Vec<u8>) -> Source {
    Source::new(move || {
        let data = data.clone();
        Box::pin(async move { Ok(Box::pin(std::io::Cursor::new(data)) as _) })
    })
}

fn file(path: &str, data: &[u8]) -> Outgoing {
    outgoing(path, data.len() as u64, bytes(data.to_vec()))
}

/// A file whose first bytes come, and then nothing more.
fn endless(path: &str) -> Outgoing {
    let source = Source::new(|| {
        Box::pin(async {
            let (mut tx, rx) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let _ = tx.write_all(&[7; 1000]).await;
                std::future::pending::<()>().await;
                drop(tx);
            });
            Ok(Box::pin(rx) as _)
        })
    });
    outgoing(path, 1 << 20, source)
}

type Sending = tokio::task::JoinHandle<SendReport>;

fn send(
    from: &LocalSend,
    to: Peer,
    items: Vec<Outgoing>,
    cancel: Cancel,
    events: Events,
) -> Sending {
    let from = from.clone();
    tokio::spawn(async move {
        from.send(&profile("Sender"), &to, None, items, cancel, events)
            .await
    })
}

async fn done(sending: Sending) -> SendReport {
    timeout(WAIT, sending).await.unwrap().unwrap()
}

fn ends(report: &SendReport) -> Vec<SendEnd> {
    report.items.iter().map(|s| s.end).collect()
}

fn statuses(report: &ReceiveReport) -> Vec<(Status, Option<FailReason>)> {
    report
        .items
        .iter()
        .map(|i| (i.result.status, i.result.reason))
        .collect()
}

/// Events that say when `wanted` happened.
fn when(wanted: fn(&Event) -> bool) -> (Events, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let events = Events::new(move |event| {
        if wanted(&event) {
            let _ = tx.send(());
        }
    });
    (events, rx)
}

#[tokio::test(flavor = "multi_thread")]
async fn several_files_arrive_and_end_as_received_not_saved() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = ["one.txt", "empty", "big.bin"]
        .iter()
        .map(|name| dir.path().join(name))
        .collect();
    std::fs::write(&paths[0], b"one").unwrap();
    std::fs::write(&paths[1], b"").unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&paths[2], &big).unwrap();
    let mut items = peerdrop::from_paths(&paths).unwrap().items;
    items.push(file("pics/sub/two.txt", b"two"));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = Events::new({
        let seen = seen.clone();
        move |event| seen.lock().unwrap().push(event)
    });
    let sending = send(&a, b.peer(), items, Cancel::never(), events);
    let offer = b.accept().await;
    assert_eq!(offer.items.len(), 4);
    // Named by its certificate.
    assert!(offer.sender.proven);
    assert_eq!(offer.sender.info.alias, "Sender");
    let report = done(sending).await;
    assert_eq!(ends(&report), vec![SendEnd::Received; 4]);
    assert_eq!((report.declined, report.error), (None, None));
    assert_eq!(statuses(&b.report().await), vec![(Status::Saved, None); 4]);
    assert_eq!(
        b.files(),
        ["big.bin", "empty", "one.txt", "pics/sub/two.txt"]
    );
    let saved = std::fs::read(b.inbox.path().join("big.bin")).unwrap();
    assert_eq!(saved, big);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], Event::Offered);
    assert!(seen.contains(&Event::Accepted) && seen.contains(&Event::AllSent));
    let total = Some(big.len() as u64 + 6);
    assert!(seen.contains(&Event::Progress {
        done: big.len() as u64 + 6,
        total
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_files_is_taken_and_a_declined_offer_writes_nothing() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a"), file("b.txt", b"b")];

    let sending = send(
        &a,
        b.peer(),
        items.clone(),
        Cancel::never(),
        Events::default(),
    );
    let (offer, _, answer) = b.offer().await;
    let mut accepted = b.yes(Cancel::never());
    let second = offer
        .items
        .iter()
        .find(|i| i.path.as_deref() == Some("b.txt"));
    accepted.items = Some(vec![second.unwrap().id.clone()]);
    let _ = answer.send(Ok(accepted));
    let report = done(sending).await;
    assert_eq!(ends(&report), [SendEnd::Skipped, SendEnd::Received]);
    b.report().await;
    assert_eq!(b.files(), ["b.txt"]);

    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, _, answer) = b.offer().await;
    let _ = answer.send(Err(DeclineReason::UserDeclined));
    let report = done(sending).await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    assert_eq!(ends(&report), [SendEnd::NotDelivered; 2]);
    assert_eq!(b.files(), ["b.txt"]);
    assert!(b.finished.try_recv().is_err(), "nothing was accepted");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_not_what_it_said_never_arrives_whole() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let mut wrong_digest = file("digest.txt", b"hello");
    wrong_digest.item.blake3 = Some("0".repeat(64));
    let cases = [
        (wrong_digest, FailReason::HashMismatch),
        (
            outgoing("longer", 4, bytes(b"hello".to_vec())),
            FailReason::NotReceived,
        ),
        (
            outgoing("shorter", 6, bytes(b"hello".to_vec())),
            FailReason::NotReceived,
        ),
    ];
    for (item, reason) in cases {
        let sending = send(&a, b.peer(), vec![item], Cancel::never(), Events::default());
        b.accept().await;
        let report = done(sending).await;
        assert_eq!(ends(&report), [SendEnd::Failed(reason)]);
        assert_eq!(report.error, Some(Error::Source));
        assert!(!b.report().await.items[0].result.arrived());
        assert_eq!(b.files(), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_from_either_side_leaves_no_unfinished_file() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());

    // The sender stops while the file is on its way.
    let cancel = Canceller::default();
    let items = vec![file("first", b"kept"), endless("big")];
    let sending = send(&a, b.peer(), items, cancel.token(), Events::default());
    let (_, _, answer) = b.offer().await;
    let (events, mut moving) = when(|e| matches!(e, Event::Progress { done, .. } if *done >= 1004));
    let mut accepted = b.yes(Cancel::never());
    accepted.events = events;
    let _ = answer.send(Ok(accepted));
    timeout(WAIT, moving.recv()).await.unwrap();
    cancel.cancel();
    let report = done(sending).await;
    assert!(report.cancelled);
    assert_eq!(report.items[1].end, SendEnd::Cancelled);
    let received = b.report().await;
    assert!(received.cancelled);
    assert!(
        statuses(&received).contains(&(Status::Cancelled, None)),
        "{received:?}"
    );
    // What was saved stays.
    assert_eq!(b.files(), ["first"]);

    // The receiver stops it.
    let cancel = Canceller::default();
    let sending = send(
        &a,
        b.peer(),
        vec![endless("big")],
        Cancel::never(),
        Events::default(),
    );
    let (_, _, answer) = b.offer().await;
    let (events, mut moving) = when(|e| matches!(e, Event::Progress { .. }));
    let mut accepted = b.yes(cancel.token());
    accepted.events = events;
    let _ = answer.send(Ok(accepted));
    timeout(WAIT, moving.recv()).await.unwrap();
    cancel.cancel();
    let report = done(sending).await;
    assert!(report.cancelled, "{report:?}");
    assert_eq!(ends(&report), [SendEnd::Cancelled]);
    assert!(b.report().await.cancelled);
    assert_eq!(b.files(), ["first"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_the_person_chooses_ends_the_question() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let cancel = Canceller::default();
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, b.peer(), items, cancel.token(), Events::default());
    let (_, gone, _answer) = b.offer().await;
    cancel.cancel();
    let report = done(sending).await;
    assert!(report.cancelled);
    assert_eq!(ends(&report), [SendEnd::Cancelled]);
    timeout(WAIT, gone.cancelled()).await.unwrap();
    assert!(b.finished.try_recv().is_err(), "nothing was accepted");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_that_the_app_drops_ends_the_question() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, gone, _answer) = b.offer().await;
    sending.abort();
    timeout(WAIT, gone.cancelled()).await.unwrap();
}

/// `/cancel` without a session id, as LocalSend sends it, counts until the yes.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_without_a_session_ends_only_an_open_question() {
    let mut b = start("Bravo").await;
    let port = b.port();
    let body = offer(json!({ "f": meta("f", "a.txt", 5) }));
    let asked = tokio::spawn(async move { post(port, "prepare-upload", &body).await });
    let (_, gone, _answer) = b.offer().await;
    assert_eq!(post(port, "cancel", b"").await.0, 200);
    timeout(WAIT, gone.cancelled()).await.unwrap();
    assert_eq!(asked.await.unwrap().0, 403);

    let upload = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
    assert_eq!(post(port, "cancel", b"").await.0, 200);
    assert_eq!(post(port, &upload("f"), b"hello").await.0, 200);
    assert!(!b.report().await.cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_offer_hears_busy_while_the_first_is_asked() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a")];
    let first = send(
        &a,
        b.peer(),
        items.clone(),
        Cancel::never(),
        Events::default(),
    );
    let (_, _, answer) = b.offer().await;
    let second = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let report = done(second).await;
    assert_eq!(report.error, Some(Error::Busy));
    assert_eq!(ends(&report), [SendEnd::NotDelivered]);
    let _ = answer.send(Ok(b.yes(Cancel::never())));
    assert_eq!(ends(&done(first).await), [SendEnd::Received]);
    assert!(b.offers.try_recv().is_err(), "the second was never asked");
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_the_transfer_and_the_listener() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let port = b.port();
    let sending = send(
        &a,
        b.peer(),
        vec![endless("big")],
        Cancel::never(),
        Events::default(),
    );
    let (_, _, answer) = b.offer().await;
    let (events, mut moving) = when(|e| matches!(e, Event::Progress { .. }));
    let mut accepted = b.yes(Cancel::never());
    accepted.events = events;
    let _ = answer.send(Ok(accepted));
    timeout(WAIT, moving.recv()).await.unwrap();
    b.stop.cancel();
    timeout(WAIT, &mut b.running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // Cleaned up and reported before `run` returned.
    assert!(b.finished.try_recv().unwrap().cancelled);
    assert_eq!(b.files(), Vec::<String>::new());
    assert_eq!(b.local.port(), None);
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    let report = done(sending).await;
    assert!(
        matches!(
            report.items[0].end,
            SendEnd::Cancelled | SendEnd::NotDelivered
        ),
        "{report:?}"
    );
}

/// Stops the device as soon as it hears of a report, and has room for nothing.
struct Stopping(Folder, Canceller);

impl Host for Stopping {
    fn profile(&self) -> Profile {
        profile("Bravo")
    }
    fn interfaces(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    fn seen(&self, _: Seen) {}
    fn incoming(&self, offer: Offer, _: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let to = self.0.delivery("peer", &offer.id);
        Box::pin(async { Ok(Accepted::new(Box::new(to), Cancel::never())) })
    }
    fn finished(&self, _: String, _: ReceiveReport) {
        self.1.cancel();
    }
}

/// On one thread, so that the stop always comes before the answer goes out.
#[tokio::test]
async fn a_stop_in_the_report_still_lets_the_last_answer_out() {
    let inbox = tempfile::tempdir().unwrap();
    let options = FolderOptions {
        max_bytes: Some(1),
        ..FolderOptions::default()
    };
    let folder = Folder::open(inbox.path(), options).unwrap();
    let identity = Identity::generate().unwrap();
    let (b, stop) = (device(identity.clone()), Canceller::default());
    let host = Arc::new(Stopping(folder, stop.clone()));
    let running = tokio::spawn({
        let (b, stop) = (b.clone(), stop.token());
        async move { b.run(host, stop).await }
    });
    while b.port().is_none() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let peer = Peer {
        addr: (Ipv4Addr::LOCALHOST, b.port().unwrap()).into(),
        fingerprint: identity.fingerprint().into(),
    };
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"too large")];
    let report = done(send(&a, peer, items, Cancel::never(), Events::default())).await;
    assert!(report.declined.is_some(), "{report:?}");
    timeout(WAIT, running).await.unwrap().unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_drops_a_question_that_is_open() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, gone, _answer) = b.offer().await;
    b.stop.cancel();
    timeout(WAIT, gone.cancelled()).await.unwrap();
    timeout(WAIT, &mut b.running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_ne!(ends(&done(sending).await), [SendEnd::Received]);
}

async fn returned(b: &mut Device) {
    let ended = timeout(WAIT, &mut b.running).await.unwrap();
    assert_eq!(ended.unwrap(), Ok(()));
    assert_eq!(b.local.port(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receive_finishes_after_hiding_and_nobody_else_gets_in() {
    let mut b = start("Bravo").await;
    let port = b.port();
    let files = json!({ "f": meta("f", "a.txt", 5), "g": meta("g", "b.txt", 5) });
    let upload = accepted(&mut b, files).await;
    let mut first = open(port, &upload("f"), 5, b"he").await;
    b.local.set_open(false);

    // Not even from the address of the sender.
    let me = info(&"EF".repeat(32)).to_string();
    assert_eq!(post(port, "register", me.as_bytes()).await.0, 403);
    let another = offer(json!({ "h": meta("h", "c.txt", 5) }));
    assert_eq!(post(port, "prepare-upload", &another).await.0, 403);
    assert!(b.offers.try_recv().is_err() && b.seen.try_recv().is_err());

    // Another address does not even get a handshake. macOS has one loopback only.
    #[cfg(not(target_os = "macos"))]
    {
        let stranger = tokio::net::TcpSocket::new_v4().unwrap();
        stranger.bind(([127, 0, 0, 2], 0).into()).unwrap();
        let mut tcp = stranger
            .connect((Ipv4Addr::LOCALHOST, port).into())
            .await
            .unwrap();
        let read = timeout(IDLE, tcp.read(&mut [0; 1])).await;
        assert!(!matches!(read.unwrap(), Ok(n) if n > 0));
    }

    // The file on its way arrives, and so does the one that had not begun.
    first.write_all(b"llo").await.unwrap();
    assert_eq!(answer(first).await.0, 200);
    assert!(!b.running.is_finished());
    assert_eq!(post(port, &upload("g"), b"hello").await.0, 200);
    let report = b.report().await;
    assert_eq!(statuses(&report), [(Status::Saved, None); 2]);
    assert!(!report.cancelled);
    assert_eq!(b.files(), ["a.txt", "b.txt"]);
    returned(&mut b).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn hiding_ends_an_open_question_and_a_run_that_does_nothing() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, gone, _answer) = b.offer().await;
    b.local.set_open(false);
    timeout(WAIT, gone.cancelled()).await.unwrap();
    returned(&mut b).await;
    assert_ne!(ends(&done(sending).await), [SendEnd::Received]);

    // Hidden, it does not start either.
    let hidden = start_hidden(&b.local).await;
    assert_eq!(hidden, Ok(()));
}

/// Runs a device that is hidden already.
async fn start_hidden(local: &LocalSend) -> Result<(), Error> {
    let host = Arc::new(TestHost {
        alias: "Bravo".into(),
        pin: None,
        answer_within: WAIT,
        offers: mpsc::unbounded_channel().0,
        finished: mpsc::unbounded_channel().0,
        seen: mpsc::unbounded_channel().0,
    });
    timeout(WAIT, local.run(host, Cancel::never()))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn shown_again_during_a_receive_it_goes_on_and_takes_offers() {
    let mut b = start("Bravo").await;
    let port = b.port();
    let upload = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
    b.local.set_open(false);
    b.local.set_open(true);
    assert_eq!(post(port, &upload("f"), b"hello").await.0, 200);
    assert!(!b.report().await.cancelled);
    let upload = accepted(&mut b, json!({ "f": meta("f", "b.txt", 5) })).await;
    assert_eq!(post(port, &upload("f"), b"hello").await.0, 200);
    b.report().await;
    assert_eq!(b.files(), ["a.txt", "b.txt"]);
    b.stop.cancel();
    returned(&mut b).await;
}

/// On one thread, so that it is shown again before the question hears of it.
#[tokio::test]
async fn a_question_that_hiding_ended_does_not_count_against_the_sender() {
    let mut b = start("Bravo").await;
    let port = b.port();
    for _ in 0..3 {
        let body = offer(json!({ "f": meta("f", "a.txt", 5) }));
        let asked = tokio::spawn(async move { post(port, "prepare-upload", &body).await });
        let _question = b.offer().await;
        b.local.set_open(false);
        b.local.set_open(true);
        assert_eq!(asked.await.unwrap().0, 403);
    }
    let _upload = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_certificate_than_the_expected_one_gets_nothing() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let mut wrong = b.peer();
    wrong.fingerprint = "AB".repeat(32);
    let items = vec![file("a.txt", b"a")];
    let report = done(send(
        &a,
        wrong.clone(),
        items,
        Cancel::never(),
        Events::default(),
    ))
    .await;
    assert_eq!(report.error, Some(Error::WrongDevice));
    assert_eq!(ends(&report), [SendEnd::NotDelivered]);
    assert_eq!(a.info(&wrong).await, Err(Error::WrongDevice));
    assert!(b.offers.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn register_info_and_probe_say_who_answered() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let registered = a.register(&profile("Alpha"), &b.peer()).await.unwrap();
    assert!(registered.proven);
    assert_eq!(registered.info.alias, "Bravo");
    assert_eq!(registered.peer, b.peer());
    let caller = b.seen.try_recv().unwrap();
    assert!(caller.proven);
    assert_eq!(caller.info.alias, "Alpha");
    assert_eq!(a.info(&b.peer()).await.unwrap(), registered);
    assert_eq!(a.probe(b.peer().addr).await.unwrap(), registered);
    // One device is passed on only so often, whatever it calls itself.
    for n in 0..5 {
        a.register(&profile(&format!("Alpha {n}")), &b.peer())
            .await
            .unwrap();
    }
    let more = std::iter::from_fn(|| b.seen.try_recv().ok()).count();
    assert_eq!(more, 2);
}

/// It is refused at once, and not after the time a connection may take.
#[tokio::test]
async fn an_address_on_no_local_network_is_not_dialled() {
    let a = device(Identity::generate().unwrap());
    let away = "192.0.2.1:9".parse().unwrap();
    let asked = timeout(Duration::from_secs(5), a.probe(away)).await;
    assert!(matches!(asked, Ok(Err(Error::Network))), "{asked:?}");
}

/// A transfer with the longest idle time there is.
#[tokio::test(flavor = "multi_thread")]
async fn an_endless_idle_time_is_shortened_and_empty_files_end_once_sent() {
    let mut b = start_idle("Bravo", Duration::MAX).await;
    let a = device(Identity::generate().unwrap()).idle_timeout(Duration::MAX);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = Events::new({
        let seen = seen.clone();
        move |event| seen.lock().unwrap().push(event)
    });
    let sending = send(&a, b.peer(), vec![file("a", b"")], Cancel::never(), events);
    b.accept().await;
    assert_eq!(ends(&done(sending).await), [SendEnd::Received]);
    assert_eq!(statuses(&b.report().await), [(Status::Saved, None)]);
    let sent = |e: &&Event| **e == Event::AllSent;
    assert_eq!(seen.lock().unwrap().iter().filter(sent).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_localsend_cannot_carry_is_refused_before_anybody_is_asked() {
    let a = device(Identity::generate().unwrap());
    // Nothing listens here: a refusal comes without a connection.
    let nobody = Peer {
        addr: (Ipv4Addr::LOCALHOST, 9).into(),
        fingerprint: "AB".repeat(32),
    };
    let mut unknown = file("a", b"a");
    unknown.item.size = None;
    let text = peerdrop::from_text("hi").unwrap();
    for items in [
        Vec::new(),
        vec![unknown],
        vec![text],
        vec![file("../a", b"a")],
        vec![file("a", b"a"), file("a", b"b")],
    ] {
        let report = a
            .send(
                &profile("Alpha"),
                &nobody,
                None,
                items,
                Cancel::never(),
                Events::default(),
            )
            .await;
        assert!(
            matches!(report.error, Some(Error::Unsupported(_))),
            "{report:?}"
        );
    }
}

// A client written by hand, as a LocalSend app talks.

#[derive(Debug)]
struct Trusting;

impl ServerCertVerifier for Trusting {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[expect(deprecated, reason = "as the crate does")]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

type Tls = tokio_rustls::client::TlsStream<TcpStream>;

fn client_config() -> Arc<rustls::ClientConfig> {
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Trusting))
        .with_no_client_auth();
    Arc::new(config)
}

async fn connect(port: u16, config: Arc<rustls::ClientConfig>) -> Tls {
    let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let name = ServerName::IpAddress(std::net::IpAddr::from(Ipv4Addr::LOCALHOST).into());
    tokio_rustls::TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .unwrap()
}

fn head(path: &str, length: usize) -> String {
    format!(
        "POST /api/localsend/v2/{path} HTTP/1.1\r\nHost: localhost\r\n\
         Content-Length: {length}\r\nConnection: close\r\n\r\n"
    )
}

/// Sends a request head that claims `length` body bytes, then `body`.
async fn open(port: u16, path: &str, length: usize, body: &[u8]) -> Tls {
    let mut tls = connect(port, client_config()).await;
    let mut request = head(path, length).into_bytes();
    request.extend_from_slice(body);
    // The server may answer, and close, before all of a bad body is out.
    let _ = tls.write_all(&request).await;
    let _ = tls.flush().await;
    tls
}

async fn answer(mut tls: Tls) -> (u16, Value) {
    let mut answer = Vec::new();
    let _ = timeout(WAIT, tls.read_to_end(&mut answer)).await.unwrap();
    let text = String::from_utf8_lossy(&answer);
    let status = text
        .get(9..12)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn post(port: u16, path: &str, body: &[u8]) -> (u16, Value) {
    answer(open(port, path, body.len(), body).await).await
}

fn info(fingerprint: &str) -> Value {
    json!({
        "alias": "Phone\u{202e}", "version": "2.1", "deviceModel": "Pixel",
        "deviceType": "mobile", "fingerprint": fingerprint, "port": 53317,
        "protocol": "https", "download": false
    })
}

fn offer(files: Value) -> Vec<u8> {
    json!({ "info": info(&"CD".repeat(32)), "files": files })
        .to_string()
        .into_bytes()
}

fn meta(id: &str, name: &str, size: u64) -> Value {
    json!({ "id": id, "fileName": name, "size": size, "fileType": "text/plain" })
}

/// Offers `files`, which the device takes. Returns the upload paths by id.
async fn accepted(b: &mut Device, files: Value) -> impl Fn(&str) -> String + use<> {
    let port = b.port();
    let body = offer(files);
    let asked = tokio::spawn(async move { post(port, "prepare-upload", &body).await });
    let received = b.accept().await;
    assert!(!received.sender.proven, "no certificate: only its word");
    assert_eq!(received.sender.info.alias, "Phone");
    let (status, session) = asked.await.unwrap();
    assert_eq!(status, 200);
    move |id| {
        format!(
            "upload?sessionId={}&fileId={id}&token={}",
            session["sessionId"].as_str().unwrap(),
            session["files"][id].as_str().unwrap()
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_offers_are_refused_without_a_question() {
    let mut b = start("Bravo").await;
    let port = b.port();
    let one = |name: &str| offer(json!({ "f": meta("f", name, 1) }));
    let many: serde_json::Map<String, Value> = (0..=32 * 1024)
        .map(|i| (i.to_string(), meta(&i.to_string(), &format!("{i}"), 1)))
        .collect();
    let bad = [
        one("../evil.txt"),
        one("/etc/passwd"),
        one("C:/evil"),
        one("a\\b"),
        one(&"x".repeat(1025)),
        offer(json!({})),
        offer(Value::Object(many)),
        offer(json!({ "f": meta("other", "a", 1) })),
        offer(json!({ "a": meta("a", "same", 1), "b": meta("b", "same", 1) })),
        offer(json!({ "a": meta("a", "a", u64::MAX), "b": meta("b", "b", 1) })),
        json!({ "info": info("short"), "files": { "f": meta("f", "a", 1) } })
            .to_string()
            .into_bytes(),
        b"not json".to_vec(),
    ];
    for body in bad {
        let (status, _) = post(port, "prepare-upload", &body).await;
        assert_eq!(
            status,
            400,
            "{}",
            String::from_utf8_lossy(&body[..body.len().min(200)])
        );
    }
    // A body over the limit: cut off, whatever it says.
    let huge = vec![b' '; (4 << 20) + 1];
    let (status, _) = post(port, "prepare-upload", &huge).await;
    assert!(matches!(status, 400 | 0), "{status}");
    for fingerprint in ["x".repeat(64), "A".repeat(4096), String::new()] {
        let body = info(&fingerprint).to_string();
        assert_eq!(post(port, "register", body.as_bytes()).await.0, 400);
    }
    assert!(b.offers.try_recv().is_err());
    assert!(b.seen.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn each_file_ends_on_its_own_by_hand() {
    let mut b = start("Bravo").await;
    let mut files = json!({
        "good": meta("good", "good.txt", 5),
        "sum": meta("sum", "sum.txt", 5),
        "more": meta("more", "more.txt", 5),
        "less": meta("less", "less.txt", 5),
        "no id {}": meta("no id {}", "odd.txt", 5),
    });
    // SHA-256 of "hello".
    files["good"]["sha256"] =
        "2CF24DBA5FB0A30E26E83B2AC5B9E29E1B161E5C1FA7425E73043362938B9824".into();
    files["sum"]["sha256"] = "0".repeat(64).into();
    let upload = accepted(&mut b, files).await;
    let port = b.port();
    let wrong = format!("{}x", upload("good"));
    assert_eq!(post(port, &wrong, b"hello").await.0, 403);
    assert_eq!(post(port, &upload("sum"), b"hello").await.0, 422);
    // Sent again, whole or not: it does not count.
    assert_eq!(post(port, &upload("sum"), b"hello").await.0, 403);
    assert_eq!(post(port, &upload("more"), b"hello world").await.0, 400);
    assert_eq!(post(port, &upload("less"), b"hell").await.0, 400);
    assert_eq!(post(port, &upload("good"), b"hello").await.0, 200);
    let odd = upload("no id {}").replace("no id {}", "no%20id%20%7B%7D");
    assert_eq!(post(port, &odd, b"hello").await.0, 200);
    let report = b.report().await;
    assert!(report.items.iter().all(|i| peerdrop::wire::valid_id(&i.id)));
    let of = |id: &str| {
        let path = format!("{id}.txt");
        let item = report
            .items
            .iter()
            .find(|i| i.path.as_deref() == Some(&path));
        let item = item.unwrap();
        (item.result.status, item.result.reason)
    };
    assert_eq!(of("good"), (Status::Saved, None));
    assert_eq!(of("sum"), (Status::Failed, Some(FailReason::HashMismatch)));
    assert_eq!(of("more"), (Status::Failed, Some(FailReason::NotReceived)));
    assert_eq!(of("less"), (Status::Failed, Some(FailReason::NotReceived)));
    assert_eq!(b.files(), ["good.txt", "odd.txt"]);
    // The session is over.
    assert_eq!(post(port, &upload("good"), b"hello").await.0, 409);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_that_vanishes_leaves_nothing() {
    let mut b = start("Bravo").await;
    let port = b.port();

    // It hangs up while the person chooses.
    let body = offer(json!({ "f": meta("f", "a.txt", 5) }));
    let asking = open(port, "prepare-upload", body.len(), &body).await;
    let (_, gone, _answer) = b.offer().await;
    drop(asking);
    timeout(WAIT, gone.cancelled()).await.unwrap();

    // It hangs up in the middle of a file.
    let upload = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
    drop(open(port, &upload("f"), 5, b"he").await);
    let report = b.report().await;
    assert_eq!(
        statuses(&report),
        [(Status::Failed, Some(FailReason::NotReceived))]
    );
    assert_eq!(b.files(), Vec::<String>::new());

    // It never uploads: the session does not stay.
    let _ = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
    let report = b.report().await;
    assert_eq!(
        statuses(&report),
        [(Status::Failed, Some(FailReason::NotReceived))]
    );
}

// A device written by hand.

struct Fake {
    peer: Peer,
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

async fn fake() -> Fake {
    let identity = Identity::generate().unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(identity.certificate().to_vec())],
            PrivatePkcs8KeyDer::from(identity.private_key().to_vec()).into(),
        )
        .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    Fake {
        peer: Peer {
            addr: listener.local_addr().unwrap(),
            fingerprint: identity.fingerprint().into(),
        },
        listener,
        acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(config)),
    }
}

/// How the fake device answers.
#[derive(Clone, Copy)]
struct Script {
    prepare: u16,
    /// The length of the session id it names.
    session: usize,
    /// `None` reads the file and hangs up without an answer.
    upload: Option<u16>,
}

#[derive(Default)]
struct Counts {
    connections: AtomicUsize,
    now: AtomicUsize,
    most: AtomicUsize,
}

fn serve(fake: Fake, script: Script) -> (Peer, Arc<Counts>) {
    let counts = Arc::new(Counts::default());
    let peer = fake.peer.clone();
    let shared = counts.clone();
    tokio::spawn(async move {
        loop {
            let tcp = fake.listener.accept().await.unwrap().0;
            shared.connections.fetch_add(1, Ordering::SeqCst);
            let Ok(stream) = fake.acceptor.accept(tcp).await else {
                continue;
            };
            let counts = shared.clone();
            let service = hyper::service::service_fn(
                move |request: hyper::Request<hyper::body::Incoming>| {
                    let counts = counts.clone();
                    async move {
                        let prepare = request.uri().path().ends_with("prepare-upload");
                        let (status, reply) = if prepare {
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            let asked: Value = serde_json::from_slice(&body).unwrap();
                            let tokens: serde_json::Map<String, Value> = asked["files"]
                                .as_object()
                                .unwrap()
                                .keys()
                                .map(|id| (id.clone(), "t".into()))
                                .collect();
                            let session = "s".repeat(script.session);
                            let reply = json!({ "sessionId": session, "files": tokens });
                            (script.prepare, reply.to_string())
                        } else {
                            let at_once = counts.now.fetch_add(1, Ordering::SeqCst) + 1;
                            counts.most.fetch_max(at_once, Ordering::SeqCst);
                            // Held long enough for the others to arrive.
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            request.into_body().collect().await.unwrap();
                            counts.now.fetch_sub(1, Ordering::SeqCst);
                            let Some(status) = script.upload else {
                                return Err(std::io::Error::other("hang up"));
                            };
                            (status, String::new())
                        };
                        let mut response = hyper::Response::new(Full::new(Bytes::from(reply)));
                        *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
                        Ok(response)
                    }
                },
            );
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service),
            );
        }
    });
    (peer, counts)
}

async fn send_to(script: Script, items: Vec<Outgoing>) -> (SendReport, Arc<Counts>) {
    let (peer, counts) = serve(fake().await, script);
    let a = device(Identity::generate().unwrap());
    let sending = send(&a, peer, items, Cancel::never(), Events::default());
    (done(sending).await, counts)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_answer_to_an_offer_has_its_own_outcome() {
    for (status, error) in [
        (401, Some(Error::PinRequired)),
        (409, Some(Error::Busy)),
        (429, Some(Error::RateLimited)),
        (500, Some(Error::Status(500))),
        (403, None),
        (204, None),
    ] {
        let script = Script {
            prepare: status,
            session: 1,
            upload: Some(200),
        };
        let (report, _) = send_to(script, vec![file("a", b"a")]).await;
        assert_eq!(report.error, error, "{status}");
        assert_eq!(report.declined.is_some(), status == 403);
        let end = if status == 204 {
            SendEnd::Skipped
        } else {
            SendEnd::NotDelivered
        };
        assert_eq!(ends(&report), [end], "{status}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_with_an_overlong_session_is_unreadable() {
    for (session, error) in [(256, None), (257, Some(Error::Unreadable))] {
        let script = Script {
            prepare: 200,
            session,
            upload: Some(200),
        };
        let (report, _) = send_to(script, vec![file("a", b"a")]).await;
        assert_eq!(report.error, error, "{session}");
    }
}

/// An OK counts only once every offered byte went out of a source that was
/// what it said.
#[tokio::test(flavor = "multi_thread")]
async fn an_early_ok_is_not_received() {
    let short = outgoing("short", BIG as u64, bytes(vec![7; BIG - 1]));
    for item in [file("big", &vec![7; BIG]), short] {
        let (peer, device_side) = not_reading(Some(200)).await;
        let a = device(Identity::generate().unwrap());
        let sending = send(&a, peer, vec![item], Cancel::never(), Events::default());
        let report = done(sending).await;
        assert_eq!(ends(&report), [SendEnd::Failed(FailReason::NotReceived)]);
        device_side.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bytes_that_got_no_answer_are_unconfirmed() {
    let script = Script {
        prepare: 200,
        session: 1,
        upload: None,
    };
    let (report, _) = send_to(script, vec![file("a", b"hello")]).await;
    assert_eq!(ends(&report), [SendEnd::Unconfirmed]);
    assert_eq!(report.error, Some(Error::Network));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_four_at_once_over_connections_that_are_kept() {
    let script = Script {
        prepare: 200,
        session: 1,
        upload: Some(200),
    };
    let items = (0..6)
        .map(|i| file(&format!("{i}"), &vec![i; 10_000 * usize::from(i) + 1]))
        .collect();
    let (report, counts) = send_to(script, items).await;
    assert_eq!(ends(&report), [SendEnd::Received; 6]);
    assert_eq!(counts.most.load(Ordering::SeqCst), 4, "uploads at once");
    assert_eq!(counts.connections.load(Ordering::SeqCst), 4, "connections");
}

/// Empty files move no bytes, but each answer shows that the device is there.
#[tokio::test(flavor = "multi_thread")]
async fn many_empty_files_outlast_the_idle_time() {
    let script = Script {
        prepare: 200,
        session: 1,
        upload: Some(200),
    };
    let (peer, _) = serve(fake().await, script);
    // Four at once, 100 ms each: 1.5 s in all.
    let a = device(Identity::generate().unwrap()).idle_timeout(Duration::from_secs(1));
    let items = (0..60).map(|i| file(&i.to_string(), b"")).collect();
    let report = done(send(&a, peer, items, Cancel::never(), Events::default())).await;
    assert_eq!(report.error, None);
    assert_eq!(ends(&report), [SendEnd::Received; 60]);
}

/// A device that accepts and then reads no file. With a `status` it answers the
/// upload at once all the same, and keeps the connection.
async fn not_reading(status: Option<u16>) -> (Peer, tokio::task::JoinHandle<()>) {
    let fake = fake().await;
    let peer = fake.peer.clone();
    let device_side = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let tcp = fake.listener.accept().await.unwrap().0;
            let mut tls = fake.acceptor.accept(tcp).await.unwrap();
            if held.is_empty() {
                let mut request = Vec::new();
                while !String::from_utf8_lossy(&request).ends_with(r#""2.1"}}"#) {
                    let mut buf = [0; 4096];
                    let n = tls.read(&mut buf).await.unwrap();
                    request.extend_from_slice(&buf[..n]);
                }
                let reply = r#"{"sessionId":"s","files":{"0":"t"}}"#;
                // One request per connection, as some servers do: the upload
                // must come on a new one.
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                tls.write_all(answer.as_bytes()).await.unwrap();
                tls.flush().await.unwrap();
            } else if let Some(status) = status {
                let _ = tls.read(&mut [0; 1024]).await.unwrap();
                let answer = format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\n\r\n");
                tls.write_all(answer.as_bytes()).await.unwrap();
                tls.flush().await.unwrap();
            }
            held.push(tls);
        }
    });
    (peer, device_side)
}

async fn send_big(peer: Peer) -> SendReport {
    let a = device(Identity::generate().unwrap());
    // Far more than the socket buffers hold.
    let items = vec![file("big", &vec![7; BIG])];
    done(send(&a, peer, items, Cancel::never(), Events::default())).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_stops_reading_ends_the_send() {
    let (peer, device_side) = not_reading(None).await;
    let report = send_big(peer).await;
    assert_eq!(report.error, Some(Error::Timeout));
    assert_eq!(ends(&report), [SendEnd::NotDelivered]);
    device_side.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sender_reads_an_answer_that_comes_while_it_writes() {
    for (status, end) in [
        (403, SendEnd::Cancelled),
        (409, SendEnd::Cancelled),
        (422, SendEnd::Failed(FailReason::HashMismatch)),
    ] {
        let (peer, device_side) = not_reading(Some(status)).await;
        let report = send_big(peer).await;
        assert_eq!(ends(&report), [end], "{status}: {report:?}");
        assert_eq!(report.error, None, "{status}");
        device_side.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_is_refused_and_a_taken_port_is_said() {
    let b = start("Bravo").await;
    let (offers, _) = mpsc::unbounded_channel();
    let (finished, _) = mpsc::unbounded_channel();
    let (seen, _) = mpsc::unbounded_channel();
    let host = Arc::new(TestHost {
        alias: "B".into(),
        pin: None,
        answer_within: WAIT,
        offers,
        finished,
        seen,
    });
    assert_eq!(
        b.local.run(host.clone(), Cancel::never()).await,
        Err(Error::Running)
    );
    let taken: SocketAddr = b.peer().addr;
    let other = LocalSend::new(Identity::generate().unwrap()).listen_on(taken);
    assert!(matches!(
        other.run(host, Cancel::never()).await,
        Err(Error::Listen(_))
    ));
}

/// Records what the crate asks of it; its writes take a while and its `finish`
/// fails.
#[derive(Clone)]
struct Recording {
    log: Arc<Mutex<Vec<&'static str>>>,
    writing: mpsc::UnboundedSender<()>,
}

impl Recording {
    fn note(&self, what: &'static str) {
        self.log.lock().unwrap().push(what);
    }
}

impl Destination for Recording {
    fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        self.note("prepare");
        Box::pin(async { Ok(()) })
    }
    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }
    fn open(&self, _: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let writer: Box<dyn ItemWriter> = Box::new(self.clone());
        Box::pin(async { Ok(writer) })
    }
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.text(item)
    }
    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        let failed = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { failed })
    }
    fn discard_partials(&self) -> BoxFuture<()> {
        self.note("discard_partials");
        Box::pin(async {})
    }
    fn finish(&self, whole: bool) -> BoxFuture<Result<(), FailReason>> {
        self.note(if whole { "finish whole" } else { "finish" });
        Box::pin(async { Err(FailReason::NotSaved) })
    }
}

impl ItemWriter for Recording {
    fn write(&mut self, _: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let this = self.clone();
        Box::pin(async move {
            let _ = this.writing.send(());
            tokio::time::sleep(Duration::from_millis(200)).await;
            this.note("written");
            Ok(())
        })
    }
    fn commit(self: Box<Self>, _: Intent) -> BoxFuture<ItemResult> {
        self.note("commit");
        Box::pin(async { ItemResult::new("", Status::Saved) })
    }
    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async {})
    }
    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.note("discard");
        Box::pin(async {})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receive_ends_once_after_its_writes_and_finish_has_the_last_word() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let (writing_tx, mut writing) = mpsc::unbounded_channel();
    let recording = Recording {
        log: Arc::default(),
        writing: writing_tx,
    };
    let log = recording.log.clone();
    let yes = || Accepted::new(Box::new(recording.clone()), Cancel::never());

    // Saved here until `finish` says otherwise; the sender heard 200 by then.
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, _, answer) = b.offer().await;
    let _ = answer.send(Ok(yes()));
    assert_eq!(ends(&done(sending).await), [SendEnd::Received]);
    let report = b.report().await;
    assert_eq!(
        statuses(&report),
        [(Status::Failed, Some(FailReason::NotSaved))]
    );
    let all = [
        "prepare",
        "written",
        "commit",
        "discard_partials",
        "finish whole",
    ];
    assert_eq!(std::mem::take(&mut *log.lock().unwrap()), all);
    writing.try_recv().unwrap();

    // Stopped while a write runs: it ends before anything is cleaned up.
    let items = vec![endless("big")];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, _, answer) = b.offer().await;
    let _ = answer.send(Ok(yes()));
    timeout(WAIT, writing.recv()).await.unwrap();
    b.stop.cancel();
    timeout(WAIT, &mut b.running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let all = [
        "prepare",
        "written",
        "discard",
        "discard_partials",
        "finish",
    ];
    assert_eq!(*log.lock().unwrap(), all);
    assert!(b.finished.try_recv().unwrap().cancelled);
    assert!(b.finished.try_recv().is_err(), "once");
    done(sending).await;
}

const BIG: usize = 64 << 20;

#[tokio::test(flavor = "multi_thread")]
async fn offers_that_end_without_a_yes_are_soon_refused() {
    let mut b = start_as("Bravo", None, Duration::from_secs(1)).await;
    let port = b.port();
    let body = offer(json!({ "f": meta("f", "a.txt", 5) }));
    // A no, a sender that gave up, and a person who never answers.
    for turn in 0..3 {
        let asking = open(port, "prepare-upload", body.len(), &body).await;
        let (_, gone, answer) = b.offer().await;
        match turn {
            0 => {
                let _ = answer.send(Err(DeclineReason::UserDeclined));
                assert_eq!(self::answer(asking).await.0, 403);
            }
            1 => {
                drop(asking);
                timeout(WAIT, gone.cancelled()).await.unwrap();
            }
            _ => {
                timeout(WAIT, gone.cancelled()).await.unwrap();
                assert_eq!(self::answer(asking).await.0, 403);
            }
        }
    }
    // The session is freed a moment after `gone`.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(post(port, "prepare-upload", &body).await.0, 429);
    assert!(b.offers.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_yes_clears_what_ended_without_one() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    for yes in [false, false, true, false, false, true] {
        let items = vec![file("a.txt", b"a")];
        let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
        let (_, _, answer) = b.offer().await;
        let _ = answer.send(if yes {
            Ok(b.yes(Cancel::never()))
        } else {
            Err(DeclineReason::UserDeclined)
        });
        assert_eq!(done(sending).await.error, None);
        if yes {
            b.report().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_returns_at_once_from_a_device_that_says_nothing() {
    // It takes connections and never answers on them.
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let peer = Peer {
        addr: silent.local_addr().unwrap(),
        fingerprint: "AB".repeat(32),
    };
    let a = device(Identity::generate().unwrap());
    let cancel = Canceller::default();
    let (events, mut offered) = when(|e| matches!(e, Event::Offered));
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, peer, items, cancel.token(), events);
    timeout(WAIT, offered.recv()).await.unwrap();
    cancel.cancel();
    let report = timeout(IDLE / 2, sending).await.unwrap().unwrap();
    assert!(report.cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_that_trickles_is_cut_off() {
    let mut b = start("Bravo").await;
    let upload = accepted(&mut b, json!({ "f": meta("f", "a", 1 << 20) })).await;
    let tls = open(b.port(), &upload("f"), 1 << 20, b"x").await;
    let (read, mut write) = tokio::io::split(tls);
    let trickling = tokio::spawn(async move {
        // Never silent for a whole idle period.
        while write.write_all(b"x").await.is_ok() && write.flush().await.is_ok() {
            tokio::time::sleep(IDLE / 6).await;
        }
    });
    let mut status = [0; 12];
    let mut read = read;
    timeout(IDLE * 3, read.read_exact(&mut status))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&status[9..], b"408");
    trickling.abort();
    assert!(!b.report().await.items[0].result.arrived());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_keep_a_connection_for_good() {
    let b = start("Bravo").await;
    let mut tls = connect(b.port(), client_config()).await;
    let asking = async {
        let request = b"GET /api/localsend/v2/info HTTP/1.1\r\nHost: localhost\r\n\r\n";
        while tls.write_all(request).await.is_ok() {
            if !matches!(tls.read(&mut [0; 4096]).await, Ok(n) if n > 0) {
                break;
            }
            tokio::time::sleep(IDLE / 6).await;
        }
    };
    timeout(IDLE * 3, asking).await.unwrap();
}

/// macOS has only one loopback address.
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_sender_gets_in_when_others_hold_every_connection() {
    let mut b = start("Bravo").await;
    let upload = accepted(&mut b, json!({ "f": meta("f", "a.txt", 5) })).await;
    let port = b.port();
    let mut held = Vec::new();
    for n in 2..6 {
        for _ in 0..8 {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket
                .bind((Ipv4Addr::new(127, 0, 0, n), 0).into())
                .unwrap();
            let to = (Ipv4Addr::LOCALHOST, port).into();
            held.push(socket.connect(to).await.unwrap());
        }
    }
    assert_eq!(post(port, &upload("f"), b"hello").await.0, 200);
}

/// A destination that can open no file.
struct NoRoom;

impl Destination for NoRoom {
    fn prepare(&self, _: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }
    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }
    fn open(&self, _: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        Box::pin(async { Err(FailReason::NotSaved) })
    }
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.text(item)
    }
    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        let failed = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { failed })
    }
    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

/// A refusal that comes before the file was read still reaches the sender,
/// also one that is writing far more than the socket buffers hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_reaches_a_sender_that_is_still_writing() {
    let mut b = start("Bravo").await;
    let upload = accepted(&mut b, json!({ "f": meta("f", "big", BIG as u64) })).await;
    let port = b.port();
    let wrong = format!("{}x", upload("f"));
    let other = upload("f").replace("sessionId=", "sessionId=x");
    for (path, status) in [(wrong, 403), (other, 403)] {
        let config = client_config();
        let tls = connect(port, config).await;
        let (mut read, mut write) = tokio::io::split(tls);
        let head = head(&path, BIG);
        let writing = tokio::spawn(async move {
            let _ = write.write_all(head.as_bytes()).await;
            let chunk = vec![7; 64 * 1024];
            for _ in 0..BIG / chunk.len() {
                if write.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });
        let mut got = [0; 12];
        timeout(WAIT, read.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&got[9..], status.to_string().as_bytes());
        writing.abort();
    }
}

/// The crate on both sides: a file that the destination refuses to open.
#[tokio::test(flavor = "multi_thread")]
async fn an_early_refusal_of_a_large_file_is_told_apart() {
    let mut b = start("Bravo").await;
    let a = device(Identity::generate().unwrap());
    let items = vec![file("big", &vec![7; BIG])];
    let sending = send(&a, b.peer(), items, Cancel::never(), Events::default());
    let (_, _, answer) = b.offer().await;
    let _ = answer.send(Ok(Accepted::new(Box::new(NoRoom), Cancel::never())));
    let report = done(sending).await;
    assert_eq!(ends(&report), [SendEnd::Failed(FailReason::NotSaved)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pin_comes_before_the_question_and_does_not_replace_it() {
    // A PIN that has to be encoded in a query.
    let secret = "a &b";
    let mut b = start_with("Bravo", Some(secret)).await;
    let a = device(Identity::generate().unwrap());
    let peer = b.peer();
    let with = |pin: Option<&'static str>| {
        let (a, peer) = (a.clone(), peer.clone());
        async move {
            let items = vec![file("a.txt", b"a")];
            let me = profile("Alpha");
            let cancel = Cancel::never();
            a.send(&me, &peer, pin, items, cancel, Events::default())
                .await
        }
    };
    let refused = |report: SendReport, error| {
        assert_eq!(report.error, Some(error), "{report:?}");
        assert_eq!(ends(&report), [SendEnd::NotDelivered]);
        assert!(!format!("{report:?}").contains("a &b"));
    };

    refused(with(None).await, Error::PinRequired);
    refused(with(Some("0000")).await, Error::PinWrong);
    assert!(b.offers.try_recv().is_err(), "nobody was asked");

    // The right one: asked all the same, and a no is a no.
    let sending = tokio::spawn(with(Some("a &b")));
    let (_, _, answer) = b.offer().await;
    let _ = answer.send(Err(DeclineReason::UserDeclined));
    let report = done(sending).await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    assert_eq!(b.files(), Vec::<String>::new());

    // It also forgot the wrong one before it.
    for _ in 0..3 {
        refused(with(Some("0000")).await, Error::PinWrong);
    }
    refused(with(Some("a &b")).await, Error::RateLimited);
    refused(with(None).await, Error::RateLimited);
    assert!(b.offers.try_recv().is_err());

    // By hand: refused before the offer is even read, whatever it is.
    let (status, _) = post(b.port(), "prepare-upload?pin=a%20%26b", b"not json").await;
    assert_eq!(status, 429);
}

/// LocalSend with encryption off serves plain HTTP on the same port.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_without_encryption_is_told_apart_and_gets_nothing() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let peer = Peer {
        addr: listener.local_addr().unwrap(),
        fingerprint: "AB".repeat(32),
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    tokio::spawn(async move {
        loop {
            let tcp = listener.accept().await.unwrap().0;
            let counted = counted.clone();
            let service = hyper::service::service_fn(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok::<_, std::io::Error>(hyper::Response::new(Full::new(Bytes::new()))) }
            });
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), service),
            );
        }
    });
    let a = device(Identity::generate().unwrap());
    let items = vec![file("a.txt", b"a")];
    let sending = send(&a, peer.clone(), items, Cancel::never(), Events::default());
    assert_eq!(done(sending).await.error, Some(Error::NotEncrypted));
    assert_eq!(a.info(&peer).await, Err(Error::NotEncrypted));
    assert_eq!(a.probe(peer.addr).await, Err(Error::NotEncrypted));
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no plain request");
}
