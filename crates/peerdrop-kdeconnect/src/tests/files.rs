//! Files both ways, what is refused first.

use std::path::PathBuf;

use peerdrop::wire::{FailReason, ItemKind, Status};
use peerdrop::{Event, Events, Folder, FolderOptions, Outgoing, SendEnd, Source};

use super::*;
use crate::{Received, SendReport};

/// A folder to receive into.
struct Inbox(tempfile::TempDir);

impl Inbox {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn yes(&self, cancel: Cancel) -> Answer {
        let folder = Folder::open(self.0.path(), Default::default()).unwrap();
        let id = peerdrop::token::new_id();
        Ok(Accepted::new(
            Box::new(folder.delivery("phone", &id)),
            cancel,
        ))
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.0.path().join(name)).unwrap()
    }

    /// Every file below it, also an unfinished one.
    fn files(&self) -> Vec<PathBuf> {
        let (mut found, mut left) = (Vec::new(), vec![self.0.path().to_path_buf()]);
        while let Some(dir) = left.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    left.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }
}

impl Here {
    async fn offered(&mut self) -> (Offer, Cancel, oneshot::Sender<Answer>) {
        match soon(self.files.recv()).await {
            Some(Files::Asked(offer, gone, answer)) => (offer, gone, answer),
            Some(Files::Arriving(name)) => panic!("{name} arrives"),
            Some(Files::Finished(report)) => panic!("{report:?}"),
            None => panic!("gone"),
        }
    }

    /// The names that arrived, and the report.
    async fn finished(&mut self) -> (Vec<String>, ReceiveReport) {
        let mut names = Vec::new();
        loop {
            match soon(self.files.recv()).await {
                Some(Files::Arriving(name)) => names.push(name),
                Some(Files::Finished(report)) => return (names, report),
                Some(Files::Asked(offer, ..)) => panic!("{offer:?}"),
                None => panic!("gone"),
            }
        }
    }

    async fn nothing_offered(&mut self) {
        let asked = tokio::time::timeout(NEVER, self.files.recv()).await;
        assert!(asked.is_err(), "asked");
    }

    /// With a device that is paired and connected.
    async fn paired(change: impl FnOnce(&mut KdeConnect)) -> (Self, Identity, Phone) {
        let mut here = Self::with(change, false).await;
        let me = Identity::generate().unwrap();
        here.save(&me);
        let phone = Phone::connect(&here, &me).await;
        assert!(here.seen().await.paired);
        (here, me, phone)
    }
}

fn short_idle(kde: &mut KdeConnect) {
    kde.net.idle = Duration::from_millis(400);
}

fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

/// A packet that offers a file.
fn share(name: &str, size: usize, port: u16, (count, total): (usize, usize)) -> Value {
    json!({ "id": 0, "type": "kdeconnect.share.request", "payloadSize": size,
        "payloadTransferInfo": { "port": port },
        "body": { "filename": name, "numberOfFiles": count, "totalPayloadSize": total,
            "open": true } })
}

async fn port() -> (TcpListener, u16) {
    let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Gives `bytes` to who comes, as `me`. Returns once the other side closed.
async fn give(listener: &TcpListener, me: &Identity, bytes: &[u8]) {
    let (tcp, _) = soon(listener.accept()).await.unwrap();
    let config = me.server_config().unwrap();
    let Ok(mut stream) = soon(TlsAcceptor::from(config).accept(tcp)).await else {
        return;
    };
    let _ = stream.write_all(bytes).await;
    let _ = stream.shutdown().await;
    while soon(stream.read(&mut [0; 64])).await.is_ok_and(|n| n > 0) {}
}

/// Offers a file and gives it.
async fn gives(phone: &mut Phone, me: &Identity, name: &str, bytes: &[u8], all: (usize, usize)) {
    let (listener, port) = port().await;
    phone.send(&share(name, bytes.len(), port, all)).await;
    give(&listener, me, bytes).await;
}

fn results(report: &ReceiveReport) -> Vec<(Status, Option<FailReason>)> {
    let result = |item: &Received| (item.result.status, item.result.reason);
    report.items.iter().map(result).collect()
}

#[tokio::test]
async fn a_file_comes_only_after_a_yes_and_replaces_nothing() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    std::fs::write(inbox.0.path().join("a.bin"), b"mine").unwrap();
    let (listener, port) = port().await;
    let sent = bytes(300_000);
    let all = (1, sent.len());
    phone.send(&share("a.bin", sent.len(), port, all)).await;
    let (offer, _, answer) = here.offered().await;
    assert_eq!(offer.first.path.as_deref(), Some("a.bin"));
    assert_eq!((offer.count, offer.total), (1, 300_000));
    let early = tokio::time::timeout(NEVER, listener.accept()).await;
    assert!(early.is_err(), "nobody came before the yes");
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &sent).await;
    let (names, report) = here.finished().await;
    assert_eq!(names, ["a.bin"]);
    assert_eq!(results(&report), [(Status::Saved, None)]);
    assert_eq!((report.refused, report.error), (0, None));
    assert_eq!(inbox.read("a.bin"), b"mine");
    assert_eq!(inbox.read("a (2).bin"), sent);
    assert_eq!(inbox.files().len(), 2);
}

#[tokio::test]
async fn after_a_no_each_file_is_left_there_and_the_rest_is_not_asked_about() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let (listener, port) = port().await;
    phone.send(&share("a", 1, port, (3, 3))).await;
    let (.., answer) = here.offered().await;
    let early = tokio::time::timeout(NEVER, listener.accept()).await;
    assert!(early.is_err(), "nobody came before the no");
    answer.send(Err(DeclineReason::UserDeclined)).ok().unwrap();
    // It comes and leaves, so that the device goes on.
    left_there(&listener, &me).await;
    for name in ["b", "c"] {
        phone.send(&share(name, 1, port, (3, 3))).await;
        left_there(&listener, &me).await;
    }
    here.nothing_offered().await;
    // The person there tries again.
    phone.send(&share("a", 1, port, (3, 3))).await;
    here.offered().await;
}

#[tokio::test]
async fn a_new_offer_during_a_refusal_gets_its_own_question() {
    for decline in [true, false] {
        let (mut here, _, mut phone) = Here::paired(|_| ()).await;
        let inbox = Inbox::new();
        let (listener, port) = port().await;
        phone.send(&share("a", 1, port, (1, 1))).await;
        let (.., answer) = here.offered().await;
        let reply = if decline {
            Err(DeclineReason::UserDeclined)
        } else {
            let options = FolderOptions {
                max_bytes: Some(0),
                ..Default::default()
            };
            let folder = Folder::open(inbox.0.path(), options).unwrap();
            Ok(Accepted::new(
                Box::new(folder.delivery("phone", "1")),
                Cancel::never(),
            ))
        };
        answer.send(reply).ok().unwrap();
        let (tcp, _) = soon(listener.accept()).await.unwrap();
        phone.send(&share("b", 1, port, (1, 1))).await;
        tokio::time::sleep(NEVER).await;
        drop(tcp);
        if !decline {
            assert_eq!(here.finished().await.1.refused, 0);
        }
        let (offer, ..) = tokio::time::timeout(Duration::from_secs(3), here.offered())
            .await
            .unwrap();
        assert_eq!(offer.first.path.as_deref(), Some("b"));
        assert!(inbox.files().is_empty());
    }
}

#[tokio::test]
async fn a_refusal_stops_on_disconnect_or_unpair() {
    for disconnect in [true, false] {
        let (mut here, me, mut phone) = Here::paired(|_| ()).await;
        let (listener, port) = port().await;
        phone.send(&share("a", 1, port, (2, 2))).await;
        let (.., answer) = here.offered().await;
        phone.send(&share("b", 1, port, (2, 2))).await;
        answer.send(Err(DeclineReason::UserDeclined)).ok().unwrap();
        let (mut tcp, _) = soon(listener.accept()).await.unwrap();
        if disconnect {
            drop(phone);
        } else {
            here.kde.unpair(me.device_id()).await.unwrap();
        }
        let mut bytes = Vec::new();
        let closed = tcp.read_to_end(&mut bytes);
        let _ = tokio::time::timeout(Duration::from_secs(3), closed)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(NEVER, listener.accept())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn queued_refusals_share_one_deadline_and_leave_the_next_device_its_turn() {
    let (mut here, _, mut phone) = Here::paired(short_idle).await;
    let other = Identity::generate().unwrap();
    here.save(&other);
    let mut second = Phone::connect(&here, &other).await;
    here.seen().await;
    let (listener, port) = port().await;
    phone.send(&share("a", 1, port, (2, 2))).await;
    let (.., answer) = here.offered().await;
    phone.send(&share("b", 1, port, (2, 2))).await;
    tokio::time::sleep(NEVER).await;
    answer.send(Err(DeclineReason::UserDeclined)).ok().unwrap();
    let _stalled = soon(listener.accept()).await.unwrap();
    second.send(&share("c", 1, port, (1, 1))).await;
    let (offer, ..) = tokio::time::timeout(Duration::from_secs(3), here.offered())
        .await
        .unwrap();
    assert_eq!(offer.device.id, other.device_id());
    assert!(
        tokio::time::timeout(NEVER, listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_new_batch_cannot_use_a_previous_yes() {
    for reconnect in [false, true] {
        let (mut here, me, mut phone) = Here::paired(short_idle).await;
        let inbox = Inbox::new();
        let (listener, port) = port().await;
        phone.send(&share("a", 1, port, (2, 2))).await;
        let (.., answer) = here.offered().await;
        answer.send(inbox.yes(Cancel::never())).ok().unwrap();
        let (tcp, _) = soon(listener.accept()).await.unwrap();
        let batch = if reconnect {
            let new = Phone::connect(&here, &me).await;
            here.seen().await;
            phone = new;
            (2, 2)
        } else {
            (1, 1)
        };
        phone.send(&share("b", 1, port, batch)).await;
        tokio::time::sleep(NEVER).await;
        drop(tcp);
        let (names, report) = here.finished().await;
        assert_eq!(names, ["a"]);
        assert_eq!(report.refused, 0);
        assert_eq!(here.offered().await.0.first.path.as_deref(), Some("b"));
    }
}

#[tokio::test]
async fn only_selected_files_are_saved() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    let (listener, port) = port().await;
    phone.send(&share("a", 1, port, (2, 2))).await;
    let (offer, _, answer) = here.offered().await;
    let mut yes = inbox.yes(Cancel::never()).unwrap();
    yes.items = Some(vec![offer.first.id]);
    answer.send(Ok(yes)).ok().unwrap();
    give(&listener, &me, b"a").await;
    gives(&mut phone, &me, "b", b"b", (2, 2)).await;
    let (_, report) = here.finished().await;
    assert_eq!(
        results(&report),
        [(Status::Saved, None), (Status::Skipped, None)]
    );
    assert_eq!(inbox.files(), [inbox.0.path().join("a")]);
}

#[tokio::test]
async fn an_offer_that_breaks_a_rule_is_passed_over() {
    let (mut here, _, mut phone) = Here::paired(|kde| kde.net.ports = crate::PORTS).await;
    let all = (1, 1);
    let mut no_size = share("a", 1, 1739, all);
    no_size["payloadSize"] = (-1).into();
    for wrong in [
        share("../a", 1, 1739, all),
        share("a/b", 1, 1739, all),
        share("a\\b", 1, 1739, all),
        share("", 1, 1739, all),
        share("a", 1, 22, all),
        share("a", 2, 1739, (2, 1)),
        share("a", 1, 1739, (0, 1)),
        share("a", 1, 1739, (usize::MAX, 1)),
        no_size,
        json!({ "type": "kdeconnect.share.request", "body": { "url": "http://localhost" } }),
        json!({ "type": "kdeconnect.share.request", "body": { "text": "a" } }),
        json!({ "type": "kdeconnect.share.request", "body": [1] }),
    ] {
        phone.send(&wrong).await;
    }
    here.nothing_offered().await;
}

#[tokio::test]
async fn one_yes_is_for_the_whole_batch_and_no_more() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    let all = (3, 30);
    let (listener, first) = port().await;
    phone.send(&share("a", 10, first, all)).await;
    let (offer, _, answer) = here.offered().await;
    assert_eq!((offer.count, offer.total), (3, 30));
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &bytes(10)).await;
    gives(&mut phone, &me, "b", &bytes(10), all).await;
    // One more than said, before the last one is over.
    let (listener, last) = port().await;
    phone.send(&share("c", 10, last, all)).await;
    let (extra, other) = port().await;
    phone.send(&share("d", 0, other, all)).await;
    tokio::time::sleep(NEVER).await;
    give(&listener, &me, &bytes(10)).await;
    let (names, report) = here.finished().await;
    assert_eq!(names, ["a", "b", "c"]);
    assert_eq!(results(&report), [(Status::Saved, None); 3]);
    assert_eq!(report.refused, 1);
    here.nothing_offered().await;
    let came = tokio::time::timeout(NEVER, extra.accept()).await;
    assert!(came.is_err());
    assert_eq!(inbox.files().len(), 3);
}

#[tokio::test]
async fn the_yes_ends_at_its_size() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    let all = (3, 20);
    let (listener, first) = port().await;
    phone.send(&share("a", 10, first, all)).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &bytes(10)).await;
    let (listener, big) = port().await;
    phone.send(&share("b", 11, big, all)).await;
    let (names, report) = here.finished().await;
    assert_eq!(names, ["a", "b"]);
    let too_large = (Status::Failed, Some(FailReason::TooLarge));
    assert_eq!(results(&report), [(Status::Saved, None), too_large]);
    assert_eq!(report.error, Some(Error::TooMuch));
    phone.send(&share("c", 1, big, all)).await;
    left_there(&listener, &me).await;
    here.nothing_offered().await;
}

#[tokio::test]
async fn a_file_without_room_is_left_there_and_the_next_one_comes() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    let options = FolderOptions {
        max_bytes: Some(5),
        ..Default::default()
    };
    let folder = Folder::open(inbox.0.path(), options).unwrap();
    let delivery = Box::new(folder.delivery("phone", "1"));
    let (listener, port) = port().await;
    phone.send(&share("a", 10, port, (2, 11))).await;
    let (.., answer) = here.offered().await;
    let yes = Accepted::new(delivery, Cancel::never());
    answer.send(Ok(yes)).ok().unwrap();
    left_there(&listener, &me).await;
    gives(&mut phone, &me, "b", &bytes(1), (2, 11)).await;
    let (_, report) = here.finished().await;
    let too_large = (Status::Failed, Some(FailReason::TooLarge));
    assert_eq!(results(&report), [too_large, (Status::Saved, None)]);
    let only = [inbox.0.path().join("b")];
    assert_eq!(inbox.files(), only, "nothing of the other one");
}

/// Only Linux has more than one local address without a set-up.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_refused_file_makes_nobody_call_another_address() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let (listener, port) = port().await;
    let other = TcpListener::bind(("127.0.0.2", port)).await.unwrap();
    let mut offer = share("a", 1, port, (1, 1));
    for field in ["host", "ip", "address"] {
        offer["payloadTransferInfo"][field] = "127.0.0.2".into();
        offer["body"][field] = "127.0.0.2".into();
    }
    phone.send(&offer).await;
    let (.., answer) = here.offered().await;
    answer.send(Err(DeclineReason::UserDeclined)).ok().unwrap();
    left_there(&listener, &me).await;
    let called = tokio::time::timeout(NEVER, other.accept()).await;
    assert!(called.is_err());
}

#[tokio::test]
async fn the_yes_ends_with_the_connection_or_when_nothing_more_comes() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    let all = (2, 20);
    let (listener, first) = port().await;
    phone.send(&share("a", 10, first, all)).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &bytes(10)).await;
    let mut phone = Phone::connect(&here, &me).await;
    let (_, report) = here.finished().await;
    assert_eq!(results(&report), [(Status::Saved, None)]);
    assert_eq!(report.error, Some(Error::Network));
    // The next one needs a yes of its own.
    phone.send(&share("b", 10, first, all)).await;
    let (offer, ..) = here.offered().await;
    assert_eq!(offer.first.path.as_deref(), Some("b"));

    let (mut here, me, mut phone) = Here::paired(short_idle).await;
    let (listener, first) = port().await;
    phone.send(&share("a", 10, first, all)).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &bytes(10)).await;
    let (_, report) = here.finished().await;
    assert_eq!(report.error, Some(Error::Timeout));
}

#[tokio::test]
async fn a_question_ends_with_the_connection_the_pairing_or_its_time() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    phone.send(&share("a", 1, 1739, (1, 1))).await;
    let (_, gone, answer) = here.offered().await;
    drop(phone);
    soon(gone.cancelled()).await;
    soon(async {
        while !answer.is_closed() {
            tokio::task::yield_now().await
        }
    })
    .await;
    let mut phone = Phone::connect(&here, &me).await;
    phone.send(&share("a", 1, 1739, (1, 1))).await;
    let (_, gone, _answer) = here.offered().await;
    phone.pair(json!({ "pair": false })).await;
    soon(gone.cancelled()).await;
    // And nothing more without a pairing.
    phone.send(&share("a", 1, 1739, (1, 1))).await;
    here.nothing_offered().await;

    let short = |kde: &mut KdeConnect| kde.net.ask = Duration::from_millis(100);
    let (mut here, _, mut phone) = Here::paired(short).await;
    phone.send(&share("a", 1, 1739, (1, 1))).await;
    let (_, gone, _answer) = here.offered().await;
    soon(gone.cancelled()).await;
}

/// Nothing of any of them is left.
#[tokio::test]
async fn a_wrong_file_is_discarded() {
    let (mut here, me, mut phone) = Here::paired(|kde| {
        kde.net.idle = Duration::from_secs(2);
    })
    .await;
    let inbox = Inbox::new();
    let other = Identity::generate().unwrap();
    let not_received = (Status::Failed, Some(FailReason::NotReceived));
    for (from, sent, error) in [
        (&other, 1000, Error::WrongDevice),
        (&me, 999, Error::Network),
        (&me, 1001, Error::TooMuch),
    ] {
        let (listener, port) = port().await;
        phone.send(&share("a", 1000, port, (1, 1000))).await;
        let (.., answer) = here.offered().await;
        answer.send(inbox.yes(Cancel::never())).ok().unwrap();
        give(&listener, from, &bytes(sent)).await;
        let (_, report) = here.finished().await;
        assert_eq!(results(&report), [not_received]);
        assert_eq!(report.error, Some(error));
        assert_eq!(inbox.files(), Vec::<PathBuf>::new());
    }

    // It stops in the middle.
    let (listener, port) = port().await;
    phone.send(&share("a", 1000, port, (1, 1000))).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    let _stalled = half(&listener, &me).await;
    let (_, report) = here.finished().await;
    assert_eq!(results(&report), [not_received]);
    assert_eq!(report.error, Some(Error::Timeout));
    assert_eq!(inbox.files(), Vec::<PathBuf>::new());

    // Nobody is there any more.
    drop(listener);
    phone.send(&share("a", 1000, port, (1, 1000))).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    let (_, report) = here.finished().await;
    assert_eq!(results(&report), [not_received]);
}

/// Somebody comes for the file and hangs up before a byte of it.
async fn left_there(listener: &TcpListener, me: &Identity) {
    let (tcp, _) = soon(listener.accept()).await.unwrap();
    let config = me.server_config().unwrap();
    if let Ok(mut stream) = soon(TlsAcceptor::from(config).accept(tcp)).await {
        let read = soon(stream.read(&mut [0; 64])).await;
        assert!(!matches!(read, Ok(n) if n > 0));
    }
}

/// Gives 500 bytes and says no more.
async fn half(listener: &TcpListener, me: &Identity) -> impl Sized + use<> {
    let (tcp, _) = soon(listener.accept()).await.unwrap();
    let config = me.server_config().unwrap();
    let mut stream = soon(TlsAcceptor::from(config).accept(tcp)).await.unwrap();
    stream.write_all(&bytes(500)).await.unwrap();
    stream.flush().await.unwrap();
    stream
}

/// In the middle of a file: from here, by the end of the pairing, by a stop.
#[tokio::test]
async fn a_receive_that_is_stopped_leaves_nothing() {
    for how in 0..3 {
        let (mut here, me, mut phone) = Here::paired(|_| ()).await;
        let inbox = Inbox::new();
        let (listener, port) = port().await;
        phone.send(&share("a", 1000, port, (2, 2000))).await;
        let (.., answer) = here.offered().await;
        let cancel = Canceller::default();
        answer.send(inbox.yes(cancel.token())).ok().unwrap();
        let _stalled = half(&listener, &me).await;
        match how {
            0 => cancel.cancel(),
            1 => phone.pair(json!({ "pair": false })).await,
            _ => {
                here.stop.cancel();
                // It waits for the cleanup.
                assert_eq!(soon(&mut here.running).await.unwrap(), Ok(()));
                assert_eq!(inbox.files(), Vec::<PathBuf>::new());
            }
        }
        let (_, report) = here.finished().await;
        assert!(report.cancelled);
        assert_eq!(results(&report), [(Status::Cancelled, None)]);
        assert_eq!(inbox.files(), Vec::<PathBuf>::new());
    }
}

#[tokio::test]
async fn another_device_waits_for_its_turn_and_has_no_say() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let other = Identity::generate().unwrap();
    here.save(&other);
    let mut second = Phone::connect(&here, &other).await;
    here.seen().await;
    let inbox = Inbox::new();
    let (listener, first) = port().await;
    phone.send(&share("a", 10, first, (2, 20))).await;
    let (.., answer) = here.offered().await;
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    give(&listener, &me, &bytes(10)).await;
    // As if it were the next file of the batch.
    second.send(&share("x", 10, first, (2, 20))).await;
    tokio::time::sleep(NEVER).await;
    gives(&mut phone, &me, "b", &bytes(10), (2, 20)).await;
    let (names, report) = here.finished().await;
    assert_eq!(names, ["a", "b"]);
    assert_eq!(report.refused, 0);
}

/// Each needs its own yes, and none is lost while the last one is being saved.
#[tokio::test]
async fn offers_one_right_after_the_other_are_all_asked_about() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let inbox = Inbox::new();
    for n in 0..8 {
        let name = n.to_string();
        let (listener, port) = port().await;
        phone.send(&share(&name, 1, port, (1, 1))).await;
        let (offer, _, answer) = loop {
            match soon(here.files.recv()).await.unwrap() {
                Files::Asked(offer, gone, answer) => break (offer, gone, answer),
                Files::Arriving(_) => {}
                Files::Finished(report) => assert_eq!(report.refused, 0),
            }
        };
        assert_eq!(offer.first.path, Some(name));
        answer.send(inbox.yes(Cancel::never())).ok().unwrap();
        give(&listener, &me, b"x").await;
    }
    here.finished().await;
    assert_eq!(inbox.files().len(), 8);
}

/// An item whose source has `bytes`, and that says it has `size`.
fn outgoing(name: &str, bytes: Vec<u8>, size: u64) -> Outgoing {
    let source = Source::new(move || {
        let bytes = bytes.clone();
        Box::pin(async move {
            let reader: peerdrop::SourceReader = Box::pin(std::io::Cursor::new(bytes));
            Ok(reader)
        })
    });
    Outgoing {
        item: Item {
            id: name.into(),
            kind: ItemKind::File,
            path: Some(name.into()),
            size: Some(size),
            ..Item::default()
        },
        source: Some(source),
    }
}

fn ends(report: &SendReport) -> Vec<SendEnd> {
    report.items.iter().map(|sent| sent.end).collect()
}

/// Sends from here to `me`, beside the test.
fn sends(
    here: &Here,
    me: &Identity,
    items: Vec<Outgoing>,
    cancel: Cancel,
) -> JoinHandle<SendReport> {
    let (kde, id) = (here.kde.clone(), me.device_id().to_owned());
    tokio::spawn(async move { kde.send(&id, items, cancel, Events::default()).await })
}

/// Fetches the file of an offer, as `me`: what came until the end.
async fn fetch(offer: &Value, me: &Identity) -> Option<Vec<u8>> {
    let port = offer["payloadTransferInfo"]["port"].as_u64()?;
    let tcp = TcpStream::connect((LOCALHOST, port as u16)).await.ok()?;
    let config = me.client_config().unwrap();
    let name = ServerName::IpAddress(LOCALHOST.into());
    let mut stream = soon(TlsConnector::from(config).connect(name, tcp))
        .await
        .ok()?;
    let mut got = Vec::new();
    let _ = soon(stream.read_to_end(&mut got)).await;
    Some(got)
}

#[tokio::test]
async fn files_go_out_one_by_one_and_are_never_called_received() {
    let (here, me, mut phone) = Here::paired(|_| ()).await;
    let files = [("a", bytes(200_000)), ("b", Vec::new()), ("c", bytes(7))];
    let items = files
        .iter()
        .map(|(name, bytes)| outgoing(name, bytes.clone(), bytes.len() as u64));
    let sending = sends(&here, &me, items.collect(), Cancel::never());
    for (name, bytes) in &files {
        let offer = phone.hear().await.unwrap();
        assert_eq!(offer["type"], "kdeconnect.share.request");
        assert_eq!(offer["body"]["filename"], *name);
        assert_eq!(offer["body"]["numberOfFiles"], 3);
        assert_eq!(offer["body"]["totalPayloadSize"], 200_007);
        if bytes.is_empty() {
            assert!(offer["payloadTransferInfo"].is_null());
        } else {
            assert_eq!(offer["payloadSize"], bytes.len());
            assert_eq!(fetch(&offer, &me).await.as_ref(), Some(bytes));
        }
    }
    let report = soon(sending).await.unwrap();
    assert_eq!(ends(&report), [SendEnd::Unconfirmed; 3]);
    assert_eq!((report.error, report.cancelled), (None, false));
}

#[tokio::test]
async fn what_cannot_go_is_refused_before_the_device_hears_of_it() {
    let (mut here, me, mut phone) = Here::paired(|_| ()).await;
    let good = || outgoing("a", bytes(1), 1);
    let change = |change: fn(&mut Outgoing)| {
        let mut item = good();
        change(&mut item);
        item
    };
    for wrong in [
        vec![],
        vec![good(), good()],
        vec![good(), outgoing("dir/b", bytes(1), 1)],
        vec![good(), outgoing("..", bytes(1), 1)],
        vec![good(), change(|o| o.item.kind = ItemKind::Dir)],
        vec![good(), change(|o| o.item.size = None)],
        vec![good(), change(|o| o.source = None)],
        vec![outgoing("b", bytes(1), u64::MAX), good()],
    ] {
        let sent = sends(&here, &me, wrong, Cancel::never());
        let report = soon(sent).await.unwrap();
        assert!(matches!(report.error, Some(Error::Unsupported(_))));
        assert!(
            ends(&report)
                .iter()
                .all(|end| *end == SendEnd::NotDelivered)
        );
    }
    let stranger = Identity::generate().unwrap();
    let sent = sends(&here, &stranger, vec![good()], Cancel::never());
    assert_eq!(soon(sent).await.unwrap().error, Some(Error::NotConnected));
    let mut other = Phone::connect(&here, &stranger).await;
    here.seen().await;
    let sent = sends(&here, &stranger, vec![good()], Cancel::never());
    assert_eq!(soon(sent).await.unwrap().error, Some(Error::NotPaired));

    // What each hears next is the first thing it hears.
    let _sending = sends(
        &here,
        &me,
        vec![outgoing("z", bytes(1), 1)],
        Cancel::never(),
    );
    let offer = phone.hear().await.unwrap();
    assert_eq!(offer["body"]["filename"], "z");
    let again = sends(&here, &me, vec![good()], Cancel::never());
    assert_eq!(soon(again).await.unwrap().error, Some(Error::Busy));
    let more = tokio::time::timeout(NEVER, other.stream.read(&mut [0])).await;
    assert!(more.is_err());
}

#[tokio::test]
async fn only_the_paired_device_gets_the_file() {
    let (here, me, mut phone) = Here::paired(|_| ()).await;
    let sent = bytes(1000);
    let items = vec![outgoing("a", sent.clone(), 1000)];
    let sending = sends(&here, &me, items, Cancel::never());
    let offer = phone.hear().await.unwrap();
    let thief = Identity::generate().unwrap();
    assert!(fetch(&offer, &thief).await.is_none_or(|got| got.is_empty()));
    let port = offer["payloadTransferInfo"]["port"].as_u64().unwrap() as u16;
    let _silent = TcpStream::connect((LOCALHOST, port)).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), fetch(&offer, &me)).await;
    assert_eq!(got.unwrap(), Some(sent));
    assert_eq!(ends(&soon(sending).await.unwrap()), [SendEnd::Unconfirmed]);
}

#[tokio::test]
async fn a_device_that_does_not_come_ends_the_send() {
    let (here, me, mut phone) = Here::paired(|kde| {
        kde.net.ask = Duration::ZERO;
        kde.net.idle = Duration::from_millis(400);
    })
    .await;
    let items = |names: [&str; 2]| names.map(|name| outgoing(name, bytes(9), 9)).to_vec();
    let sending = sends(&here, &me, items(["a", "b"]), Cancel::never());
    let offer = phone.hear().await.unwrap();
    assert_eq!(fetch(&offer, &me).await, Some(bytes(9)));
    phone.hear().await.unwrap();
    let report = soon(sending).await.unwrap();
    assert_eq!(ends(&report), [SendEnd::Unconfirmed, SendEnd::NotDelivered]);
    assert_eq!(report.error, Some(Error::Timeout));
}

#[tokio::test]
async fn a_source_that_is_not_what_it_said_never_arrives_whole() {
    let (here, me, mut phone) = Here::paired(|_| ()).await;
    let mut hashed = outgoing("a", bytes(1000), 1000);
    hashed.item.blake3 = Some(blake3::hash(b"other").to_hex().to_string());
    for (item, why) in [
        (outgoing("a", bytes(999), 1000), FailReason::NotReceived),
        (outgoing("a", bytes(1001), 1000), FailReason::NotReceived),
        (hashed, FailReason::HashMismatch),
    ] {
        let size = item.item.size.unwrap();
        let sending = sends(&here, &me, vec![item], Cancel::never());
        let offer = phone.hear().await.unwrap();
        let got = fetch(&offer, &me).await.unwrap_or_default();
        assert!((got.len() as u64) < size);
        let report = soon(sending).await.unwrap();
        assert_eq!(ends(&report), [SendEnd::Failed(why)]);
        assert_eq!(report.error, Some(Error::Source));
    }
    // The offer of an empty file is all of it, so this one is not even offered.
    let wrong = vec![outgoing("a", bytes(1), 0)];
    let report = soon(sends(&here, &me, wrong, Cancel::never()));
    let report = report.await.unwrap();
    assert_eq!(ends(&report), [SendEnd::Failed(FailReason::NotReceived)]);
    let _sending = sends(
        &here,
        &me,
        vec![outgoing("z", bytes(1), 1)],
        Cancel::never(),
    );
    assert_eq!(phone.hear().await.unwrap()["body"]["filename"], "z");
}

/// KDE Connect makes an empty file from its offer and never comes for it.
#[tokio::test]
async fn an_empty_file_does_not_wait_for_the_device() {
    let (here, me, mut phone) = Here::paired(|kde| kde.net.idle = NEVER).await;
    let items = ["a", "b"].map(|name| outgoing(name, Vec::new(), 0));
    let items = items.into_iter().chain([outgoing("c", bytes(9), 9)]);
    let sending = sends(&here, &me, items.collect(), Cancel::never());
    for _ in 0..2 {
        let empty = phone.hear().await.unwrap();
        assert!(empty["payloadTransferInfo"].is_null());
        assert!(empty["payloadSize"].is_null());
    }
    let offer = phone.hear().await.unwrap();
    // The person there still has to answer, which takes longer than `idle`.
    tokio::time::sleep(2 * NEVER).await;
    assert_eq!(fetch(&offer, &me).await, Some(bytes(9)));
    let report = soon(sending).await.unwrap();
    assert_eq!(ends(&report), [SendEnd::Unconfirmed; 3]);
    assert_eq!(report.error, None);
}

/// The sender may have closed its port by the time of the yes.
#[tokio::test]
async fn an_empty_file_is_saved_without_its_port() {
    let (mut here, _me, mut phone) = Here::paired(|_| ()).await;
    let (listener, port) = port().await;
    drop(listener);
    phone.send(&share("a", 0, port, (1, 0))).await;
    let (_, _, answer) = here.offered().await;
    let inbox = Inbox::new();
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    let (_, report) = here.finished().await;
    assert_eq!(results(&report), [(Status::Saved, None)]);
    assert_eq!((report.error, inbox.read("a")), (None, Vec::new()));
}

/// From here, by a caller that left, by the end of the pairing, by a stop.
#[tokio::test]
async fn a_send_that_is_stopped_leaves_no_port_open() {
    for how in 0..4 {
        let (mut here, me, mut phone) = Here::paired(|_| ()).await;
        let cancel = Canceller::default();
        let items = vec![outgoing("a", bytes(9), 9)];
        let sending = sends(&here, &me, items, cancel.token());
        let offer = phone.hear().await.unwrap();
        match how {
            0 => cancel.cancel(),
            1 => sending.abort(),
            2 => phone.pair(json!({ "pair": false })).await,
            _ => {
                here.stop.cancel();
                assert_eq!(soon(&mut here.running).await.unwrap(), Ok(()));
            }
        }
        if let Ok(report) = soon(sending).await {
            assert!(report.cancelled);
            assert_eq!(ends(&report), [SendEnd::Cancelled]);
        }
        let port = offer["payloadTransferInfo"]["port"].as_u64().unwrap() as u16;
        soon(async {
            while TcpStream::connect((LOCALHOST, port)).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }
}

/// Both sides are this crate.
#[tokio::test]
async fn two_of_these_exchange_files() {
    let mut there = Here::start().await;
    let to = there.udp.port();
    let here = Here::with(|kde| kde.net.announce = to, false).await;
    here.save(&there.kde.shared.identity);
    there.save(&here.kde.shared.identity);
    here.kde.call(LOCALHOST);
    assert!(there.seen().await.paired);
    let id = there.kde.shared.identity.device_id().to_owned();
    soon(async {
        while here.kde.link(&id).await.is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let files = [
        ("a", bytes(3_000_000)),
        ("empty", Vec::new()),
        ("c", bytes(1)),
    ];
    let items: Vec<_> = files
        .iter()
        .map(|(name, bytes)| outgoing(name, bytes.clone(), bytes.len() as u64))
        .collect();
    let (told, heard) = std::sync::mpsc::channel();
    let events = Events::new(move |event| drop(told.send(event)));
    let kde = here.kde.clone();
    let sending = tokio::spawn(async move { kde.send(&id, items, Cancel::never(), events).await });
    let inbox = Inbox::new();
    let (offer, _, answer) = there.offered().await;
    assert_eq!((offer.count, offer.total), (3, 3_000_001));
    answer.send(inbox.yes(Cancel::never())).ok().unwrap();
    let (names, report) = there.finished().await;
    assert_eq!(names, ["a", "empty", "c"]);
    assert_eq!(results(&report), [(Status::Saved, None); 3]);
    assert_eq!((report.error, report.refused), (None, 0));
    for (name, bytes) in &files {
        assert_eq!(inbox.read(name), *bytes);
    }
    let report = soon(sending).await.unwrap();
    assert_eq!(ends(&report), [SendEnd::Unconfirmed; 3]);
    let heard: Vec<_> = heard.try_iter().collect();
    assert!(matches!(heard[..2], [Event::Offered, Event::Path(_)]));
    assert!(matches!(heard.last(), Some(Event::AllSent)));
}
