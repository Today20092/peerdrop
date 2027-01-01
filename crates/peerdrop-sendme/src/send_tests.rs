use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use iroh::endpoint::{Builder, QuicTransportConfig, RelayMode, VarInt, presets};
use iroh_blobs::protocol::{GetManyRequest, ObserveRequest, PushRequest, Request};
use noq_proto::congestion::{Controller, ControllerFactory};
use peerdrop::{Canceller, Folder, FolderOptions, Outgoing, SendEnd, Source, SourceReader};
use tokio::io::AsyncReadExt;

use super::*;

#[test]
fn a_ticket_holds_no_secret_in_the_address_of_a_relay() {
    let at = |url: &str| TransportAddr::Relay(url.parse().unwrap());
    let fine = [
        at("https://relay.example/"),
        TransportAddr::Ip(([192, 0, 2, 7], 4000).into()),
    ];
    let secret = [
        at("https://me:made-up@relay.example/"),
        at("https://relay.example/?token=made-up"),
    ];
    let id = iroh::SecretKey::generate().public();
    let addr = EndpointAddr::from_parts(id, secret.into_iter().chain(fine.clone()));
    let told = EndpointAddr::from_parts(id, fine);
    assert_eq!(crate::send::on_ticket(addr), told);
}

fn builder() -> Builder {
    let builder = Endpoint::builder(presets::Minimal).clear_ip_transports();
    builder.bind_addr("127.0.0.1:0").unwrap()
}

async fn device() -> Endpoint {
    let builder = builder().relay_mode(RelayMode::Disabled);
    builder.bind().await.unwrap()
}

/// A file whose bytes a test can change.
type Held = Arc<Mutex<Vec<u8>>>;

fn file(path: &str, bytes: &Held) -> Outgoing {
    let item = Item {
        id: format!("id of {path}"),
        kind: ItemKind::File,
        path: Some(path.to_owned()),
        size: Some(bytes.lock().unwrap().len() as u64),
        ..Item::default()
    };
    let bytes = bytes.clone();
    let open = move || -> BoxFuture<std::io::Result<SourceReader>> {
        let bytes = std::io::Cursor::new(bytes.lock().unwrap().clone());
        Box::pin(async move { Ok(Box::pin(bytes) as SourceReader) })
    };
    Outgoing {
        item,
        source: Some(Source::new(open)),
    }
}

type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

fn held(bytes: Vec<u8>) -> Held {
    Arc::new(Mutex::new(bytes))
}

fn noise(len: u32) -> Vec<u8> {
    let next = |i: u32| (i.wrapping_mul(2_654_435_761) >> 13) as u8;
    (0..len).map(next).collect()
}

struct Sending {
    ticket: Ticket,
    ended: tokio::task::JoinHandle<SendReport>,
}

async fn sending(files: Vec<Outgoing>, cancel: Cancel) -> Sending {
    sending_from(builder(), files, cancel).await
}

async fn sending_from(builder: Builder, files: Vec<Outgoing>, cancel: Cancel) -> Sending {
    let offer = offer(files, builder, &[], cancel).await.unwrap();
    let ticket = offer.ticket().expose().parse().unwrap();
    let ended = tokio::spawn(offer.send(Events::default()));
    Sending { ticket, ended }
}

impl Sending {
    async fn connect(&self, from: &Endpoint) -> Connection {
        let addr = self.ticket.0.addr().clone();
        from.connect(addr, iroh_blobs::ALPN).await.unwrap()
    }

    fn root(&self) -> Hash {
        self.ticket.0.hash()
    }

    /// Receives all of it, and gives what is in the folder by then.
    async fn receive(&self) -> Vec<(String, Vec<u8>)> {
        let device = device().await;
        let incoming = receive(&device, &self.ticket, &[], Cancel::never());
        let incoming = incoming.await.unwrap();
        let to = tempfile::tempdir().unwrap();
        let folder = Folder::open(to.path(), FolderOptions::default()).unwrap();
        let paths: Vec<_> = (incoming.files().iter())
            .map(|file| file.path.clone().unwrap())
            .collect();
        let delivery = folder.delivery("sendme", &incoming.id);
        let accepted = Accepted::new(Box::new(delivery), Cancel::never());
        let report = incoming.accept(accepted).await;
        // Without this, its last acknowledgement may never go out.
        device.close().await;
        assert!(report.arrived(), "{report:?}");
        let read = |path: String| {
            let bytes = std::fs::read(to.path().join(&path)).unwrap();
            (path, bytes)
        };
        paths.into_iter().map(read).collect()
    }
}

async fn write(conn: &Connection, request: Request) -> iroh::endpoint::RecvStream {
    let (mut send, recv) = conn.open_bi().await.unwrap();
    let bytes = postcard::to_allocvec(&request).unwrap();
    send.write_all(&bytes).await.unwrap();
    send.finish().unwrap();
    recv
}

/// Asks for `ranges` and reads the answer to its end.
async fn get(conn: &Connection, root: Hash, ranges: ChunkRangesSeq) -> usize {
    let mut answer = write(conn, GetRequest::new(root, ranges).into()).await;
    answer.read_to_end(1 << 30).await.unwrap().len()
}

/// Its place is free once the other side saw the end.
async fn leave(conn: Connection) {
    conn.close(0u32.into(), b"");
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn ends(report: &SendReport) -> Vec<SendEnd> {
    report.items.iter().map(|item| item.end).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_file_goes_once_and_then_the_ticket_ends() {
    let files = [
        ("trip/long.bin", noise(9_000_001)),
        ("trip/empty", Vec::new()),
        ("trip/sub/größe & más.txt", b"abc".to_vec()),
        ("trip/the same", b"abc".to_vec()),
        ("trip/two blocks", noise(32 * 1024)),
    ];
    let items = files
        .each_ref()
        .map(|(path, b)| file(path, &held(b.clone())));
    let sending = sending(items.into(), Cancel::never()).await;
    let arrived = sending.receive().await;
    assert!(arrived == files.map(|(path, bytes)| (path.to_owned(), bytes)));
    let report = sending.ended.await.unwrap();
    assert!(report.sent(), "{report:?}");
    assert_eq!(ends(&report), [SendEnd::Unconfirmed; 5]);
    assert_eq!(report.items[0].id, "id of trip/long.bin");
    assert!(matches!(report.path, Some(ActivePath::Direct(_))));
    let again = receive(&device().await, &sending.ticket, &[], Cancel::never()).await;
    assert_eq!(again.unwrap_err(), Error::Unreachable);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_connection_goes_on_from_another_identity() {
    let sending = sending(vec![file("a", &held(noise(100_000)))], Cancel::never()).await;
    let all = ChunkRanges::all;
    let half = ChunkRanges::from(..bao_tree::ChunkNum(50));
    let rest = ChunkRanges::from(bao_tree::ChunkNum(50)..);
    for file in [half, rest] {
        assert!(!sending.ended.is_finished());
        let from = device().await;
        let conn = sending.connect(&from).await;
        let ranges = ChunkRangesSeq::from_ranges([all(), all(), file]);
        assert!(get(&conn, sending.root(), ranges).await > 45_000);
        leave(conn).await;
    }
    assert!(sending.ended.await.unwrap().sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn asking_for_the_sizes_does_not_end_a_broken_send() {
    // All of it could be acknowledged before the receiver leaves otherwise.
    let line = Line::default();
    let files = vec![file("a", &held(noise(100_000)))];
    let sending = sending_from(line.builder(), files, Cancel::never()).await;
    let from = device().await;
    // All of it is written, and the receiver leaves without reading it.
    let conn = sending.connect(&from).await;
    let mut lost = write(&conn, GetRequest::all(sending.root()).into()).await;
    lost.read_exact(&mut [0; 8]).await.unwrap();
    lost.stop(VarInt::from_u32(0)).unwrap();
    leave(conn).await;
    line.open.store(true, Ordering::Relaxed);
    let conn = sending.connect(&from).await;
    get(
        &conn,
        sending.root(),
        ChunkRangesSeq::verified_child_sizes(),
    )
    .await;
    leave(conn).await;
    assert_eq!(sending.receive().await, [("a".to_owned(), noise(100_000))]);
    assert!(sending.ended.await.unwrap().sent());
}

/// A line that takes 30 kB and then nothing, until it is `open`.
#[derive(Debug, Clone, Default)]
struct Line {
    open: Arc<AtomicBool>,
    sent: u64,
}

impl Line {
    fn builder(&self) -> Builder {
        let config = QuicTransportConfig::builder()
            .congestion_controller_factory(Arc::new(self.clone()))
            .build();
        builder().transport_config(config)
    }
}

impl ControllerFactory for Line {
    fn build(self: Arc<Self>, _: std::time::Instant, _: u16) -> Box<dyn Controller> {
        self.clone_box()
    }
}

impl Controller for Line {
    fn on_sent(&mut self, _: std::time::Instant, bytes: u64, _: u64) {
        self.sent += bytes;
    }

    fn on_congestion_event(
        &mut self,
        _: std::time::Instant,
        _: std::time::Instant,
        _: bool,
        _: bool,
        _: u64,
        _: u64,
    ) {
    }

    fn on_mtu_update(&mut self, _: u16) {}

    fn window(&self) -> u64 {
        if self.sent < 30_000 || self.open.load(Ordering::Relaxed) {
            self.initial_window()
        } else {
            // Too little for a packet, and 0 is not allowed.
            1
        }
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        15_000
    }

    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

/// Its place is free once it closed, and what it did not acknowledge is missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_stopped_an_answer_and_left_can_come_back_at_once() {
    let line = Line::default();
    let files = vec![file("a", &held(noise(500_000)))];
    let sending = sending_from(line.builder(), files, Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let mut lost = write(&conn, GetRequest::all(sending.root()).into()).await;
    lost.read_exact(&mut [0; 8]).await.unwrap();
    // The sender wrote all of it, and then hears that nobody reads, before the end.
    tokio::time::sleep(Duration::from_millis(200)).await;
    lost.stop(VarInt::from_u32(0)).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    conn.close(0u32.into(), b"");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!sending.ended.is_finished());
    line.open.store(true, Ordering::Relaxed);
    assert_eq!(sending.receive().await, [("a".to_owned(), noise(500_000))]);
    let report = sending.ended.await.unwrap();
    assert!(report.sent(), "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_source_does_not_keep_the_place_of_one_that_left() {
    let mut stuck = file("a", &held(noise(100_000)));
    let inner = stuck.source.take().unwrap();
    let opened = AtomicUsize::new(0);
    stuck.source = Some(Source::new(
        move || -> BoxFuture<std::io::Result<SourceReader>> {
            let inner = inner.clone();
            // The first is for the hash, and the second gives four blocks and then nothing.
            let sticks = opened.fetch_add(1, Ordering::Relaxed) == 1;
            Box::pin(async move {
                let all = inner.open().await?;
                if !sticks {
                    return Ok(all);
                }
                let (nothing, open) = tokio::io::duplex(1);
                std::mem::forget(open);
                Ok(Box::pin(all.take(64 << 10).chain(nothing)) as SourceReader)
            })
        },
    ));
    let sending = sending(vec![stuck], Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let mut cut = write(&conn, GetRequest::all(sending.root()).into()).await;
    cut.read_exact(&mut vec![0; 64 << 10]).await.unwrap();
    leave(conn).await;
    // It has the four blocks, and asks for the rest.
    let rest = ChunkRanges::from(bao_tree::ChunkNum(64)..);
    let none = ChunkRanges::empty;
    let ranges = ChunkRangesSeq::from_ranges([none(), none(), rest]);
    let back = timeout(SILENCE, sending.connect(&from)).await;
    let conn = back.expect("its place is still taken");
    get(&conn, sending.root(), ranges).await;
    leave(conn).await;
    let report = timeout(SILENCE, sending.ended).await;
    let report = report.expect("it still waits").unwrap();
    assert_eq!(report.error, Some(Error::Unproven));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_broken_connection_brought_has_no_proof() {
    let sending = sending(vec![file("a", &held(noise(60 << 20)))], Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let mut answer = write(&conn, GetRequest::all(sending.root()).into()).await;
    let mut part = vec![0; 5 << 20];
    answer.read_exact(&mut part).await.unwrap();
    leave(conn).await;
    // It has the first 4 MiB, cuts one answer short, and asks for the rest.
    let rest = ChunkRanges::from(bao_tree::ChunkNum(4 << 10)..);
    let none = ChunkRanges::empty;
    let ranges = ChunkRangesSeq::from_ranges([none(), none(), rest]);
    let conn = sending.connect(&from).await;
    let mut cut = write(&conn, GetRequest::all(sending.root()).into()).await;
    cut.stop(VarInt::from_u32(0)).unwrap();
    get(&conn, sending.root(), ranges).await;
    assert!(!sending.ended.is_finished());
    leave(conn).await;
    let report = sending.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::Unproven));
    assert_eq!(ends(&report), [SendEnd::Unconfirmed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_was_cut_short_is_no_doubt_about_the_files() {
    let sending = sending(vec![file("a", &held(noise(40 << 20)))], Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    // It has the list and the names, and ends that answer inside the file.
    let mut cut = write(&conn, GetRequest::all(sending.root()).into()).await;
    cut.read_exact(&mut [0; 1_000]).await.unwrap();
    cut.stop(VarInt::from_u32(0)).unwrap();
    let none = ChunkRanges::empty;
    let ranges = ChunkRangesSeq::from_ranges([none(), none(), ChunkRanges::all()]);
    get(&conn, sending.root(), ranges).await;
    leave(conn).await;
    let report = sending.ended.await.unwrap();
    assert!(report.sent(), "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_vanishes_after_the_last_byte_has_all_of_it() {
    let sending = sending(vec![file("a", &held(noise(100_000)))], Cancel::never()).await;
    let (ticket, root) = (sending.ticket.clone(), sending.root());
    let there = tokio::runtime::Runtime::new().unwrap();
    let got = there.spawn(async move {
        let from = device().await;
        let to = from.connect(ticket.0.addr().clone(), iroh_blobs::ALPN);
        let conn = to.await.unwrap();
        let got = get(&conn, root, ChunkRangesSeq::all()).await;
        (got, from, conn)
    });
    let (got, from, conn) = got.await.unwrap();
    assert!(got > 100_000);
    // Time for the last acknowledgement, then it is gone without a word.
    tokio::time::sleep(Duration::from_millis(200)).await;
    there.shutdown_background();
    std::mem::forget((from, conn));
    let report = timeout(SILENCE * 2, sending.ended).await.unwrap().unwrap();
    assert!(report.sent(), "{report:?}");
}

/// As sendme does: it knows the sizes, so it never reads up to the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_leaves_at_the_last_byte_has_all_of_it() {
    let files = || {
        let mut empty = file("empty", &held(Vec::new()));
        // It is opened after the last byte went out, to see whether it grew.
        empty.source = Some(Source::new(
            || -> BoxFuture<std::io::Result<SourceReader>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Ok(Box::pin(tokio::io::empty()) as SourceReader)
                })
            },
        ));
        vec![file("a", &held(noise(100_000))), empty]
    };
    let from = device().await;
    let first = sending(files(), Cancel::never()).await;
    let conn = first.connect(&from).await;
    let mut bytes = vec![0; get(&conn, first.root(), ChunkRangesSeq::all()).await];
    for stays in [Duration::ZERO, Duration::from_millis(100)] {
        let sending = sending(files(), Cancel::never()).await;
        let conn = sending.connect(&from).await;
        let mut answer = write(&conn, GetRequest::all(sending.root()).into()).await;
        answer.read_exact(&mut bytes).await.unwrap();
        drop(answer);
        // Its word that it wants no more comes before its last acknowledgement.
        tokio::time::sleep(stays).await;
        leave(conn).await;
        let report = timeout(Duration::from_secs(2), sending.ended).await;
        let report = report.expect("it still waits").unwrap();
        assert!(report.sent(), "{report:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_device_at_a_time_and_none_that_is_silent_keeps_the_place() {
    let sending = sending(vec![file("a", &held(noise(40 << 20)))], Cancel::never()).await;
    let from = device().await;
    // No ticket is needed for this, so it takes no place.
    let mute = sending.connect(&from).await;
    // This one asks, and then reads nothing.
    let stuck = sending.connect(&from).await;
    let _unread = write(&stuck, GetRequest::all(sending.root()).into()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let other = device().await;
    let refused = receive(&other, &sending.ticket, &[], Cancel::never()).await;
    assert_eq!(refused.unwrap_err(), Error::Unreachable);
    timeout(SILENCE * 2, stuck.closed()).await.unwrap();
    timeout(SILENCE * 2, mute.closed()).await.unwrap();
    assert_eq!(sending.receive().await[0].1.len(), 40 << 20);
    assert!(sending.ended.await.unwrap().sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn anything_but_the_files_ends_that_connection_only() {
    let sending = sending(vec![file("a", &held(noise(3_000)))], Cancel::never()).await;
    let from = device().await;
    let (root, other) = (sending.root(), Hash::new(b"another"));
    let all = ChunkRangesSeq::all;
    let refused = [
        postcard::to_allocvec(&Request::from(GetRequest::all(other))),
        postcard::to_allocvec(&Request::from(GetRequest::blob(Hash::new(noise(3_000))))),
        postcard::to_allocvec(&Request::from(PushRequest::new(root, all()))),
        postcard::to_allocvec(&Request::from(ObserveRequest::new(root))),
        postcard::to_allocvec(&Request::from(GetManyRequest::new(vec![root], all()))),
        Ok(vec![0xff; 100]),
        Ok(vec![0; 2 << 20]),
        Ok(Vec::new()),
    ];
    for bytes in refused.map(Result::unwrap) {
        let conn = sending.connect(&from).await;
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        // The end can come while this still writes.
        _ = send.write_all(&bytes).await;
        _ = send.finish();
        let end = timeout(Duration::from_secs(2), conn.closed())
            .await
            .unwrap();
        let iroh::endpoint::ConnectionError::ApplicationClosed(end) = end else {
            panic!("{end:?}");
        };
        assert_eq!(end.error_code, VarInt::from_u32(1));
    }
    // Far more children than there are is an answer that ends early.
    let conn = sending.connect(&from).await;
    let asked = ChunkRangesSeq::from_ranges(vec![ChunkRanges::last_chunk(); 5_000]);
    assert!(get(&conn, root, asked).await < 2_500);
    leave(conn).await;
    assert_eq!(sending.receive().await, [("a".to_owned(), noise(3_000))]);
    assert!(sending.ended.await.unwrap().sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_far_away_is_an_answer_without_it() {
    let sending = sending(vec![file("a", &held(noise(3_000)))], Cancel::never()).await;
    // Only what the other side writes can say this: the gap, then all of it.
    let far = postcard::to_allocvec(&[(1_u64 << 60, [0_u64].as_slice())].as_slice()).unwrap();
    let far = postcard::from_bytes(&far).unwrap();
    let from = device().await;
    let conn = sending.connect(&from).await;
    let answer = get(&conn, sending.root(), far);
    let answer = timeout(Duration::from_secs(2), answer).await;
    assert_eq!(answer.expect("it still looks for the child"), 0);
    leave(conn).await;
    assert_eq!(sending.receive().await, [("a".to_owned(), noise(3_000))]);
    assert!(sending.ended.await.unwrap().sent());
}

#[tokio::test(flavor = "multi_thread")]
async fn asking_again_and_again_ends_the_send() {
    let sending = sending(vec![file("a", &held(noise(2 << 20)))], Cancel::never()).await;
    let from = device().await;
    let all = ChunkRanges::all;
    // Never the first chunk, so that it is never whole.
    let most = ChunkRanges::from(bao_tree::ChunkNum(1)..);
    let ranges = ChunkRangesSeq::from_ranges([all(), all(), most]);
    let mut asked = 0;
    while !sending.ended.is_finished() {
        let conn = sending.connect(&from).await;
        let request = GetRequest::new(sending.root(), ranges.clone());
        let answer = write(&conn, request.into())
            .await
            .read_to_end(1 << 30)
            .await;
        asked += 1;
        assert!(asked < 20);
        leave(conn).await;
        if answer.is_err() {
            break;
        }
    }
    // 4 times 2 MiB, and 16 MiB.
    assert!(asked >= 11, "{asked}");
    let report = sending.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::TooMuch));
    assert_eq!(ends(&report), [SendEnd::NotDelivered]);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_connection_has_a_number_of_requests() {
    let sending = sending(vec![file("a", &held(b"a".to_vec()))], Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let list = || GetRequest::new(sending.root(), ChunkRangesSeq::root());
    let mut answered = 0;
    while let Ok((mut send, mut recv)) = conn.open_bi().await {
        let request = postcard::to_allocvec(&Request::from(list())).unwrap();
        if send.write_all(&request).await.is_err() || send.finish().is_err() {
            break;
        }
        if recv.read_to_end(1_000).await.is_err() {
            break;
        }
        answered += 1;
    }
    assert_eq!(answered, 64);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changed_sends_nothing_false() {
    let bytes = held(noise(3_000_000));
    let files = vec![file("same", &held(vec![7; 10])), file("changed", &bytes)];
    let sending = sending(files, Cancel::never()).await;
    bytes.lock().unwrap()[2_000_000] ^= 1;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let mut answer = write(&conn, GetRequest::all(sending.root()).into()).await;
    let got = answer.read_to_end(1 << 30).await;
    assert!(got.is_err());
    let report = sending.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::Source));
    let changed = SendEnd::Failed(FailReason::HashMismatch);
    assert_eq!(ends(&report), [SendEnd::Unconfirmed, changed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changed_after_it_arrived_is_no_success() {
    let bytes = held(b"a".to_vec());
    let sending = sending(vec![file("a", &bytes)], Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    get(&conn, sending.root(), ChunkRangesSeq::all()).await;
    bytes.lock().unwrap()[0] = b'b';
    let mut answer = write(&conn, GetRequest::all(sending.root()).into()).await;
    assert!(answer.read_to_end(1_000).await.is_err());
    let report = sending.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::Source));
    assert!(!report.sent());
    let changed = SendEnd::Failed(FailReason::HashMismatch);
    assert_eq!(ends(&report), [changed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_another_length_ends_the_send() {
    for (before, after) in [(0, 1), (3_000, 3_001), (9_000_001, 9_000_002), (3_000, 0)] {
        let bytes = held(noise(before));
        let sending = sending(vec![file("a", &bytes)], Cancel::never()).await;
        *bytes.lock().unwrap() = noise(after);
        let from = device().await;
        let conn = sending.connect(&from).await;
        let mut answer = write(&conn, GetRequest::all(sending.root()).into()).await;
        assert!(answer.read_to_end(1 << 30).await.is_err(), "{before}");
        let report = sending.ended.await.unwrap();
        assert_eq!(report.error, Some(Error::Source));
        // Its bytes were not compared with the hash, so they do not differ.
        let unread = SendEnd::Failed(FailReason::NotReceived);
        assert_eq!(ends(&report), [unread], "{before}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn long_names_do_not_use_up_the_limit() {
    let empty = held(Vec::new());
    // 4.5 MB of names, so that four answers are more than 16 MiB.
    let files = (0..4_500).map(|i| file(&format!("{i:01000}"), &empty));
    let sending = sending(files.collect(), Cancel::never()).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    let all = ChunkRanges::all;
    for _ in 0..4 {
        let names = ChunkRangesSeq::from_ranges([all(), all()]);
        assert!(get(&conn, sending.root(), names).await > 4_500_000);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_counts_each_byte_once() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = Events::new({
        let seen = seen.clone();
        move |event| {
            if let Event::Progress { done, .. } = event {
                seen.lock().unwrap().push(done);
            }
        }
    });
    let files = vec![file("a", &held(noise(2_048)))];
    let offer = offer(files, builder(), &[], Cancel::never()).await.unwrap();
    let ticket = offer.ticket().expose().parse().unwrap();
    let ended = tokio::spawn(offer.send(events));
    let sending = Sending { ticket, ended };
    let from = device().await;
    let conn = sending.connect(&from).await;
    let none = ChunkRanges::empty;
    let half = ChunkRanges::from(..bao_tree::ChunkNum(1));
    for file in [half.clone(), half, ChunkRanges::all()] {
        let ranges = ChunkRangesSeq::from_ranges([none(), none(), file]);
        get(&conn, sending.root(), ranges).await;
    }
    leave(conn).await;
    // Before and after each answer.
    assert_eq!(
        *seen.lock().unwrap(),
        [0, 1_024, 1_024, 1_024, 1_024, 2_048]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn it_waits_again_after_each_visit() {
    let sending = sending(vec![file("a", &held(b"a".to_vec()))], Cancel::never()).await;
    // The ticket waits for 10 seconds here.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let from = device().await;
    let conn = sending.connect(&from).await;
    get(&conn, sending.root(), ChunkRangesSeq::root()).await;
    leave(conn).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    sending.receive().await;
    let report = sending.ended.await.unwrap();
    assert!(report.sent(), "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_ends_when_stopped_or_when_nobody_comes() {
    let one = || vec![file("a", &held(b"a".to_vec()))];
    let canceller = Canceller::default();
    let (stopped, forgotten) = tokio::join!(
        sending(one(), canceller.token()),
        sending(one(), Cancel::never())
    );
    canceller.cancel();
    let report = stopped.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::Cancelled));
    assert_eq!(ends(&report), [SendEnd::Cancelled]);
    let report = forgotten.ended.await.unwrap();
    assert_eq!(report.error, Some(Error::NobodyCame));
    assert_eq!(ends(&report), [SendEnd::NotDelivered]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_sent_is_refused_first() {
    let good = || file("a", &held(b"abc".to_vec()));
    let with = |change: fn(&mut Item)| {
        let mut file = good();
        change(&mut file.item);
        file
    };
    let no_source = Outgoing {
        source: None,
        ..good()
    };
    for (files, invalid) in [
        (vec![], true),
        (vec![good(), good()], true),
        (vec![no_source], true),
        (vec![with(|item| item.path = Some("../a".into()))], true),
        (vec![with(|item| item.path = None)], true),
        (vec![with(|item| item.size = None)], false),
        (vec![with(|item| item.kind = ItemKind::Dir)], false),
    ] {
        let error = offer(files, builder(), &[], Cancel::never()).await;
        let error = error.unwrap_err();
        assert_eq!(matches!(error, Error::Invalid(_)), invalid, "{error}");
        assert_eq!(matches!(error, Error::Unsupported(_)), !invalid, "{error}");
    }
    for wrong in [
        with(|item| item.size = Some(2)),
        with(|item| item.size = Some(4)),
        with(|item| item.size = Some(0)),
        with(|item| item.blake3 = Some("0".repeat(64))),
    ] {
        let error = offer(vec![wrong], builder(), &[], Cancel::never()).await;
        assert_eq!(error.unwrap_err(), Error::Source);
    }
}
