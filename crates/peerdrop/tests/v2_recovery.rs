//! What a v2 transfer keeps over a crash, and when it may not use it: §7.2 and
//! §9.4 of the specification. `benches/recovery.rs` kills real processes, and
//! `scenarios-v2.json` has the conversations.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::token::Grant;
use peerdrop::wire::{DeclineReason, FailReason, Status};
use peerdrop::{
    Answer, Canceller, Event, Events, FetchOptions, Node, SendEnd, SendOptions, SendReport, Source,
    SourceReader, v2,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Two whole chunks: the sender holds back a small one until more follows.
const PART: usize = 512 * 1024;

struct Sender {
    node: Node,
    dir: tempfile::TempDir,
    /// The bytes that the last attempt did not have to send.
    resumed: Arc<AtomicU64>,
}

impl Sender {
    async fn new() -> Self {
        Self::with(None).await
    }

    async fn with(key: Option<[u8; 32]>) -> Self {
        Self {
            node: node(key).await,
            dir: tempfile::tempdir().unwrap(),
            resumed: Arc::default(),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("big")
    }

    async fn send(&self, link: &Link, source: Option<Source>) -> SendReport {
        let mut items = v2::from_paths(&[self.path()]).unwrap().items;
        if source.is_some() {
            items[0].source = source;
        }
        self.resumed.store(0, Relaxed);
        let resumed = self.resumed.clone();
        let options = SendOptions {
            delivery_id: Some("d".into()),
            events: Events::new(move |event| {
                if let Event::Resumed(bytes) = event {
                    resumed.store(bytes, Relaxed);
                }
            }),
            ..SendOptions::default()
        };
        let session = self
            .node
            .connect_v2(link, SOON, Some(&profile()))
            .await
            .unwrap();
        session
            .send(items, link.token.as_ref(), options)
            .await
            .unwrap()
    }

    /// What the receiver knows of the delivery, once it found that out itself.
    async fn check(&self, link: &Link) -> Answer {
        loop {
            let us = profile();
            let session = self.node.connect_v2(link, SOON, Some(&us)).await;
            let mut session = session.unwrap();
            let answer = session.check("d").await.unwrap();
            session.close();
            if !matches!(answer, Answer::Active) {
                return answer;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// The first bytes of the file, and no more.
    fn stuck(&self) -> Source {
        stuck(self.path())
    }

    /// Sends a part of the file and no more, until `receiver` has it on disk
    /// and dies.
    async fn cut(&self, receiver: Receiver) -> Receiver {
        let link = receiver.link(Mode::Push, None).await;
        let inbox = receiver.host.inbox.clone();
        self.cut_at(receiver, &link, &inbox).await
    }

    async fn cut_at(&self, receiver: Receiver, link: &Link, inbox: &Path) -> Receiver {
        let (report, receiver) = tokio::join!(self.send(link, Some(self.stuck())), async {
            until("the part is on disk", || part(inbox).1.len() >= PART - 32).await;
            receiver.restart().await
        });
        assert_eq!(report.items[0].end, SendEnd::NotDelivered);
        receiver
    }
}

/// The first bytes of a file, and no more.
fn stuck(path: PathBuf) -> Source {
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

/// The one unfinished file, beside its outboard.
fn part(inbox: &Path) -> (PathBuf, Vec<u8>) {
    let mut all = partials(inbox).into_iter();
    let path = all.find(|path| path.extension().is_none());
    let path = path.unwrap_or_default();
    let bytes = std::fs::read(&path).unwrap_or_default();
    (path, bytes)
}

/// Changes one byte of a file, and neither its length nor its time.
fn edit(path: &Path, at: usize) -> Vec<u8> {
    let before = std::fs::metadata(path).unwrap();
    let mut bytes = std::fs::read(path).unwrap();
    bytes[at] ^= 1;
    std::fs::write(path, &bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
    let after = file.metadata().unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    bytes
}

#[tokio::test]
async fn a_cut_file_resumes_and_is_saved_once() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    assert!(receiver.names().is_empty(), "nothing looks finished");
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, PART - 32);
    // And once more, after another crash: the sender may not have heard it.
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, whole.len());
    assert!(receiver.files() == [("big".to_owned(), whole)]);
    assert!(partials(&receiver.host.inbox).is_empty());
    assert!(receiver.host.offers.lock().unwrap().is_empty(), "not asked");
}

#[cfg(feature = "lan-tcp")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_file_resumes_on_tcp_fallback_and_a_lost_answer_is_settled() {
    use peerdrop::{FolderOptions, NodeOptions};

    let key = Some([7; 32]);
    let mut sender = Sender::with(key).await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let options = NodeOptions {
        lan_tcp: true,
        ..NodeOptions::default()
    };
    let receiver = Receiver::as_peer(options.clone(), true, FolderOptions::default()).await;
    let receiver = sender.cut(receiver).await;
    assert!(receiver.names().is_empty());

    // A fresh endpoint remembers no working UDP address for this peer.
    let next = Node::start(NodeOptions { key, ..options }).await.unwrap();
    assert_eq!(next.id(), sender.node.id());
    let before = ports(&sender.node);
    assert!(ports(&next).iter().all(|port| !before.contains(port)));
    std::mem::replace(&mut sender.node, next).close().await;
    let receiver = receiver.restart_to_die(AFTER_THE_NOTE).await;
    // Only TCP can answer. Let connect_v2 choose it on the retry.
    let mut link = receiver.link(Mode::Push, None).await;
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    link.addrs = vec![silent.local_addr().unwrap()];
    assert!(!link.lan_tcp.is_empty());
    let report = sender.send(&link, None).await;
    {
        let offers = receiver.host.offers.lock().unwrap();
        assert_eq!(offers.len(), 1);
        assert!(offers[0].conn.iroh().is_none(), "expected a TCP retry");
    }
    assert_eq!(sender.resumed.load(Relaxed) as usize, PART - 32);
    assert_eq!(report.items[0].end, SendEnd::Unconfirmed);

    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, None).await;
    let Answer::Ended(known) = sender.check(&link).await else {
        panic!("no answer");
    };
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].status, Status::Saved);
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, whole.len());
    assert!(receiver.host.offers.lock().unwrap().is_empty());
    assert!(receiver.files() == [("big".to_owned(), whole)]);
    assert!(partials(&receiver.host.inbox).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_around_the_final_name_makes_no_second_file() {
    for (fault, saved) in [
        (BEFORE_THE_NAME, 0),
        (BEFORE_THE_NOTE, 1),
        (AFTER_THE_NOTE, 1),
    ] {
        let sender = Sender::new().await;
        let whole = noise(100_000);
        std::fs::write(sender.path(), &whole).unwrap();
        let receiver = Receiver::start(true).await.restart_to_die(fault).await;
        let link = receiver.link(Mode::Push, None).await;
        let report = sender.send(&link, None).await;
        assert_eq!(report.items[0].end, SendEnd::Unconfirmed, "never told");
        let receiver = receiver.restart().await;
        assert_eq!(receiver.files().len(), saved);
        let link = receiver.link(Mode::Push, None).await;
        let Answer::Ended(known) = sender.check(&link).await else {
            panic!("no answer");
        };
        // Nothing is said of what can't be proved.
        let known: Vec<_> = known.iter().map(|r| r.status).collect();
        assert_eq!(known, vec![Status::Saved; saved]);
        let stranger = Sender::new().await;
        assert!(matches!(stranger.check(&link).await, Answer::Unknown));
        assert!(sender.send(&link, None).await.arrived());
        assert_eq!(receiver.names(), ["big"]);
        assert_eq!(receiver.host.offers.lock().unwrap().len(), 1 - saved);
        assert_eq!(receiver.state_keys("will-"), 0, "names do not stay");
        if saved == 1 {
            assert_eq!(sender.resumed.load(Relaxed) as usize, whole.len());
        }
    }
}

/// With so many items, results are not written one by one.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_before_many_notes_makes_no_second_files() {
    let sender = Sender::new().await;
    std::fs::create_dir(sender.path()).unwrap();
    for n in 0..250 {
        std::fs::write(sender.path().join(n.to_string()), n.to_string()).unwrap();
    }
    let receiver = Receiver::start(true).await;
    let receiver = receiver.restart_to_die(BEFORE_THE_NOTE).await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(!sender.send(&link, None).await.arrived());
    let receiver = receiver.restart().await;
    let before = receiver.names();
    assert!(!before.is_empty());
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    let after = receiver.names();
    assert_eq!(after.len(), 250);
    assert!(before.iter().all(|name| after.contains(name)));
}

/// The way to settle a lost `complete`, until nobody remembers it.
#[tokio::test]
async fn a_check_settles_what_the_sender_did_not_hear() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), b"hello").unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(matches!(sender.check(&link).await, Answer::Unknown));
    assert!(sender.send(&link, None).await.arrived());
    // One session asks, and then sends.
    let us = profile();
    let session = sender.node.connect_v2(&link, SOON, Some(&us)).await;
    let mut session = session.unwrap();
    let answer = session.check("d").await.unwrap();
    let Answer::Ended(known) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].status, Status::Saved);
    let options = SendOptions {
        delivery_id: Some("d".into()),
        ..SendOptions::default()
    };
    let items = v2::from_paths(&[sender.path()]).unwrap().items;
    assert!(session.send(items, None, options).await.unwrap().arrived());
    assert_eq!(receiver.names(), ["big"]);
    receiver.forget_deliveries();
    assert!(matches!(sender.check(&link).await, Answer::Unknown));
}

/// `unknown` is for what can't be proved. How an item ended that was not saved
/// is known, so a sender that died can go on without asking anybody (§9.5).
#[tokio::test]
async fn a_check_tells_how_items_ended_that_were_not_saved() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1_000_000)).unwrap();
    let mut receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    type Stop = fn(&Canceller);
    let stops: [(Status, Stop); 3] = [
        (Status::Paused, |c| c.pause(v2::PauseReason::UserPaused)),
        (Status::Cancelled, Canceller::cancel),
        (Status::Failed, |_| {}),
    ];
    for (status, stop) in stops {
        let inbox = receiver.host.inbox.clone();
        let canceller = Canceller::default();
        *receiver.host.canceller.lock().unwrap() = canceller.clone();
        let sending = sender.send(&link, Some(sender.stuck()));
        tokio::select! {
            _ = sending => {}
            () = async {
                until("a part is on disk", || !part(&inbox).1.is_empty()).await;
                stop(&canceller);
                if status != Status::Failed {
                    std::future::pending::<()>().await;
                }
            } => {} // dropped, as if the process had died
        }
        receiver.report().await;
        let Answer::Ended(known) = sender.check(&link).await else {
            panic!("no answer");
        };
        let known: Vec<_> = known.iter().map(|r| r.status).collect();
        assert_eq!(known, [status]);
    }
    assert!(sender.send(&link, None).await.arrived());
}

/// So is what a person left out.
#[tokio::test]
async fn a_check_tells_what_was_skipped() {
    let sender = Sender::new().await;
    std::fs::create_dir(sender.path()).unwrap();
    for name in ["a", "b"] {
        std::fs::write(sender.path().join(name), name).unwrap();
    }
    let receiver = Receiver::start(true).await;
    *receiver.host.takes.lock().unwrap() = Some(vec!["big/a".into()]);
    let link = receiver.link(Mode::Push, None).await;
    sender.send(&link, None).await;
    let Answer::Ended(known) = sender.check(&link).await else {
        panic!("no answer");
    };
    let mut known: Vec<_> = known.iter().map(|r| r.status).collect();
    known.sort_by_key(|status| format!("{status:?}"));
    assert_eq!(known, [Status::Saved, Status::Skipped]);
}

#[tokio::test]
async fn an_edit_behind_the_saved_part_arrives_as_edited() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1_000_000)).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    let edited = edit(&sender.path(), 900_000);
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert!(sender.resumed.load(Relaxed) > 0);
    assert!(receiver.files() == [("big".to_owned(), edited)]);
}

#[tokio::test]
async fn an_edit_of_a_delivered_file_gets_no_receipt() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    edit(&sender.path(), 900_000);
    let report = sender.send(&link, None).await;
    let refused = SendEnd::Failed(FailReason::HashMismatch);
    assert_eq!(report.items[0].end, refused);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test]
async fn a_damaged_part_is_thrown_away() {
    let sender = Sender::new().await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = sender.cut(Receiver::start(true).await).await;
    let (path, mut bytes) = part(&receiver.host.inbox);
    bytes[300_000] ^= 1;
    std::fs::write(path, bytes).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed), 0);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test]
async fn without_ranges_only_a_part_still_on_disk_saves_bytes() {
    for evicted in [true, false] {
        let sender = Sender::new().await;
        let whole = noise(1_000_000);
        std::fs::write(sender.path(), &whole).unwrap();
        let receiver = sender.cut(Receiver::start(true).await).await;
        if evicted {
            std::fs::remove_file(part(&receiver.host.inbox).0).unwrap();
        }
        // No pause or ranges on this attempt. A verified prefix is baseline (§7.2).
        receiver.host.hands_on.store(true, Relaxed);
        let link = receiver.link(Mode::Push, None).await;
        assert!(sender.send(&link, None).await.arrived());
        let expected = if evicted { 0 } else { PART - 32 };
        assert_eq!(sender.resumed.load(Relaxed) as usize, expected);
        assert!(receiver.files() == [("big".to_owned(), whole)]);
        assert!(partials(&receiver.host.inbox).is_empty());
    }
}

#[tokio::test]
async fn a_restart_does_not_extend_an_expired_grant() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1_000_000)).unwrap();
    let receiver = Receiver::start(true).await;
    let mut token = receiver.token(Grant::Push("in".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    let inbox = receiver.host.inbox.join("in");
    let receiver = sender.cut_at(receiver, &link, &inbox).await;
    token.expires_ms = Some(1);
    receiver.host.state.issue(&token).unwrap();
    let link = receiver.link(Mode::Push, Some(&token)).await;
    let report = sender.send(&link, None).await;
    assert_eq!(report.declined, Some(DeclineReason::TokenExpired));
    assert!(receiver.names().is_empty());
    assert_eq!(sender.resumed.load(Relaxed), 0);
}

/// The grant a delivery came with stays part of it, also once that grant is
/// gone: without one, its part and its results are out of reach.
#[tokio::test]
async fn a_delivery_of_a_revoked_token_is_not_carried_on() {
    let sender = Sender::new().await;
    std::fs::write(sender.path(), noise(1000)).unwrap();
    let receiver = Receiver::start(true).await;
    let token = receiver.token(Grant::Push("in".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    assert!(sender.send(&link, None).await.arrived());
    receiver.host.state.revoke(&token.id()).unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let report = sender.send(&link, None).await;
    assert_eq!(report.declined, Some(DeclineReason::DeliveryConflict));
    assert_eq!(receiver.names(), ["in/big"]);
}

/// The ports that a node listens on.
fn ports(node: &Node) -> Vec<u16> {
    let sockets = node.endpoint().bound_sockets();
    sockets.iter().map(std::net::SocketAddr::port).collect()
}

/// Both peers come back on other ports. Who they are, and not where, decides
/// what they may hear of the delivery and go on with (§9.4, §9.5).
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_is_settled_on_other_ports_and_only_for_the_same_peer() {
    let key = Some([7; 32]);
    let mut sender = Sender::with(key).await;
    let whole = noise(300_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let receiver = receiver.restart_to_die(AFTER_THE_NOTE).await;
    let before = (ports(&receiver.node), ports(&sender.node));
    let link = receiver.link(Mode::Push, None).await;
    let report = sender.send(&link, None).await;
    assert_eq!(report.items[0].end, SendEnd::Unconfirmed, "never told");

    // The new sockets are open before the old ones close, so none is the same.
    let there = node(key).await;
    std::mem::replace(&mut sender.node, there).close().await;
    let receiver = receiver.restart().await;
    let after = (ports(&receiver.node), ports(&sender.node));
    assert!(before.1.iter().all(|port| !after.1.contains(port)));
    println!("receiver {:?} -> {:?}", before.0, after.0);
    let link = receiver.link(Mode::Push, None).await;

    // Another peer that knows the delivery's name hears nothing of it, and what
    // it sends is a delivery of its own, which a person is asked about.
    let stranger = Sender::new().await;
    std::fs::write(stranger.path(), &whole).unwrap();
    assert!(matches!(stranger.check(&link).await, Answer::Unknown));
    let refuse = Some(Err(DeclineReason::UserDeclined));
    receiver.host.answer.send_replace(refuse);
    let report = stranger.send(&link, None).await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    assert_eq!(stranger.resumed.load(Relaxed), 0);

    // The same peer needs no person, and no second copy.
    let asked = receiver.host.offers.lock().unwrap().len();
    let Answer::Ended(known) = sender.check(&link).await else {
        panic!("no answer");
    };
    assert_eq!(known[0].status, Status::Saved);
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(sender.resumed.load(Relaxed) as usize, whole.len());
    assert_eq!(receiver.host.offers.lock().unwrap().len(), asked);

    // Other content under the same name gets no receipt for the old one.
    edit(&sender.path(), 200_000);
    let report = sender.send(&link, None).await;
    let refused = SendEnd::Failed(FailReason::HashMismatch);
    assert_eq!(report.items[0].end, refused);

    // Once nobody remembers, asking changes nothing. Only a yes makes a copy.
    std::fs::write(sender.path(), &whole).unwrap();
    receiver.forget_deliveries();
    assert!(matches!(sender.check(&link).await, Answer::Unknown));
    let report = sender.send(&link, None).await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    let (name, bytes) = receiver.files().pop().unwrap();
    assert_eq!((name.as_str(), receiver.names().len()), ("big", 1));
    assert_eq!(blake3::hash(&bytes), blake3::hash(&whole));
    receiver.host.answer.send_replace(Some(Ok(())));
    assert!(sender.send(&link, None).await.arrived());
    assert_eq!(receiver.names().len(), 2, "the person said yes to a copy");
}

/// Who dies in the tests below, and comes back.
const MORTAL: [u8; 32] = [26; 32];
/// Set for a process that is started to be killed: what it does, the link and
/// its folder.
const DOOMED: &str = "PEERDROP_TEST_DOOMED";
/// Far below the 30 s after which the transport gives a silent peer up, with
/// room for a busy machine.
const QUICK: Duration = Duration::from_secs(15);

fn carry_on() -> FetchOptions {
    FetchOptions {
        carry_on: true,
        ..FetchOptions::default()
    }
}

/// Not a test: the process that [`doom`] starts. It never ends by itself.
#[tokio::test(flavor = "multi_thread")]
async fn doomed() {
    let Ok(what) = std::env::var(DOOMED) else {
        return;
    };
    let [role, link, dir] = what.split('\n').collect::<Vec<_>>()[..] else {
        panic!("{DOOMED}");
    };
    let (link, dir) = (v2::link::parse(link).unwrap(), Path::new(dir));
    let me = node(Some(MORTAL)).await;
    if role == "send" {
        let mut items = v2::from_paths(&[dir.join("big")]).unwrap().items;
        items[0].source = Some(stuck(dir.join("big")));
        let options = SendOptions {
            delivery_id: Some("d".into()),
            ..SendOptions::default()
        };
        let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
        let _ = session.send(items, None, options).await;
    } else {
        let state = Arc::new(State::new(Files::open(dir.join("state")).unwrap()));
        let (to, token) = (dir.join("to"), link.token.as_ref());
        let _ = fetch_v2(&me, &link, token, &state, &to, carry_on()).await;
    }
}

/// Runs [`doomed`] until a part of the file is in `inbox`, and kills it: it
/// closes nothing.
async fn doom(role: &str, link: &Link, dir: &Path, inbox: &Path) {
    let what = [role, &v2::link::expose(link), dir.to_str().unwrap()].join("\n");
    let mut process = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "doomed"])
        .env(DOOMED, what)
        .spawn()
        .unwrap();
    until("the part is on disk", || part(inbox).1.len() >= PART - 32).await;
    process.kill().unwrap();
    process.wait().unwrap();
}

/// The receiver does not wait for the transport to give the dead sender up.
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_sender_is_let_in_again_soon() {
    let sender = Sender::with(Some(MORTAL)).await;
    let whole = noise(1_000_000);
    std::fs::write(sender.path(), &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    doom("send", &link, sender.dir.path(), &receiver.host.inbox).await;

    let start = Instant::now();
    assert!(sender.send(&link, None).await.arrived());
    let took = start.elapsed();
    println!("let in after {took:?}");
    assert!(took < QUICK, "{took:?}");
    assert_eq!(sender.resumed.load(Relaxed) as usize, PART - 32);
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_fetch_is_let_in_again_soon() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big");
    let whole = noise(1_000_000);
    std::fs::write(&path, &whole).unwrap();
    let sharer = Receiver::start(false).await;
    let mut item = v2::from_paths(std::slice::from_ref(&path))
        .unwrap()
        .items
        .remove(0);
    let source = item.source.replace(stuck(path));
    sharer.host.extra.lock().unwrap().push(item);
    let token = sharer.token(Grant::Pull("album".into()), None);
    let link = sharer.link(Mode::Pull, Some(&token)).await;
    let to = dir.path().join("to");
    doom("fetch", &link, dir.path(), &to).await;

    sharer.host.extra.lock().unwrap()[0].source = source;
    let me = node(Some(MORTAL)).await;
    let state = Arc::new(State::new(Files::open(dir.path().join("state")).unwrap()));
    let start = Instant::now();
    let secret = link.token.as_ref();
    let report = fetch_v2(&me, &link, secret, &state, &to, carry_on()).await;
    let took = start.elapsed();
    println!("let in after {took:?}");
    assert!(report.unwrap().arrived());
    assert!(took < QUICK, "{took:?}");
    assert!(files_in(&to) == [("big".to_owned(), whole)]);
}

/// Two programs with one key and one delivery. The first says nothing for long,
/// as its file does not come, but it lives: it keeps its turn, and there is one
/// copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_sender_that_says_nothing_keeps_its_turn() {
    let first = Sender::with(Some(MORTAL)).await;
    let second = node(Some(MORTAL)).await;
    let whole = noise(1_000_000);
    std::fs::write(first.path(), &whole).unwrap();
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let (mut more, rest) = tokio::io::duplex(1024);
    let (path, rest) = (first.path(), std::sync::Mutex::new(Some(rest)));
    let slow = Source::new(move || {
        let (path, rest) = (path.clone(), rest.lock().unwrap().take().unwrap());
        Box::pin(async move {
            let part = tokio::fs::File::open(path).await?.take(PART as u64);
            let reader: SourceReader = Box::pin(part.chain(rest));
            Ok(reader)
        })
    });
    let inbox = &receiver.host.inbox;
    let retry = async {
        until("the part is on disk", || part(inbox).1.len() >= PART - 32).await;
        let items = v2::from_paths(&[first.path()]).unwrap().items;
        let options = SendOptions {
            delivery_id: Some("d".into()),
            ..SendOptions::default()
        };
        let session = second.connect_v2(&link, SOON, Some(&profile())).await;
        let mut sending = Box::pin(session.unwrap().send(items, None, options));
        let early = tokio::time::timeout(Duration::from_secs(10), &mut sending).await;
        assert!(early.is_err(), "{early:?}");
        assert_eq!(receiver.host.offers.lock().unwrap().len(), 1);
        more.write_all(&whole[PART..]).await.unwrap();
        drop(more);
        sending.await.unwrap()
    };
    let (sent, retried) = tokio::join!(first.send(&link, Some(slow)), retry);
    assert!(sent.arrived() && retried.arrived(), "{sent:?} {retried:?}");
    assert!(receiver.files() == [("big".to_owned(), whole)]);
}
