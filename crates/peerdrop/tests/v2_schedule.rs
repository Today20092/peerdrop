//! Which files take the streams of a transfer (v2 §6.4, §7).
#![allow(clippy::unwrap_used)]

mod common;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use common::{
    Flow, Generated, RawAcceptor, Receiver, SOON, Sink, fetch_into, known, node, noise, on_the_lan,
    profile, state_in, until,
};
use peerdrop::link::Mode;
use peerdrop::v2::{Accept, AcceptItem, DataHeader, Limits, Message, Persistent, from_reader};
use peerdrop::wire::{Item, ItemKind, Status};
use peerdrop::{
    Canceller, FetchOptions, Node, Outgoing, SendEnd, SendOptions, Source, SourceReader,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

/// A large file whose bytes are not there until `open` is true.
fn held(name: &str, size: usize, open: &watch::Receiver<bool>) -> Outgoing {
    let item = Item {
        id: name.into(),
        kind: ItemKind::File,
        path: Some(name.into()),
        size: Some(size as u64),
        ..Item::default()
    };
    let open = open.clone();
    let source = Source::new(move || {
        let mut open = open.clone();
        Box::pin(async move {
            open.wait_for(|open| *open).await.unwrap();
            let reader: SourceReader = Box::pin(std::io::Cursor::new(noise(size)));
            Ok(reader)
        })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// Four large files ahead of it in `accept` hold every stream but one.
#[tokio::test]
async fn a_small_file_does_not_wait_behind_four_large_ones() {
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let (open, opened) = watch::channel(false);
    let mut items: Vec<_> = (0..4)
        .map(|n| held(&format!("large{n}"), 8 << 20, &opened))
        .collect();
    items.push(known("small", 1000));
    let sending = session.send(items, None, SendOptions::default());
    let small_first = async {
        until("the small file", || {
            receiver.names().contains(&"small".to_owned())
        })
        .await;
        open.send_replace(true);
    };
    let (report, ()) = tokio::join!(sending, small_first);
    let report = report.unwrap();
    assert!(
        report.items.iter().all(|i| i.end == SendEnd::Saved),
        "{report:?}"
    );
    assert_eq!(receiver.report().await.items.len(), 5);
    sender.close().await;
    receiver.node.close().await;
}

/// Two streams share one rate, and a rate so slow that a whole chunk would
/// take longer than the receiver's patience still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_capped_rate_holds_over_every_stream_and_times_nothing_out() {
    // The receiver gives up after 5 s without a byte. Each file is one chunk,
    // which takes 8 s at this rate. 2 s was too tight for GitHub's Windows.
    // SAFETY: nextest runs each test in its own process, and this one sets it
    // before it starts a thread or reads it.
    unsafe { std::env::set_var("PEERDROP_TEST_SILENCE", "5") };
    const RATE: u64 = 16 << 10;
    let mut receiver = Receiver::start(true).await;
    let sender = node(None).await;
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    let items: Vec<_> = (0..2).map(|n| known(&format!("f{n}"), 128 << 10)).collect();
    let options = SendOptions {
        max_rate: std::num::NonZeroU64::new(RATE),
        ..SendOptions::default()
    };
    let start = std::time::Instant::now();
    let report = session.send(items, None, options).await.unwrap();
    let took = start.elapsed().as_secs_f64();
    assert!(
        report.items.iter().all(|i| i.end == SendEnd::Saved),
        "{report:?}"
    );
    assert!(report.error.is_none(), "{report:?}");
    // 256 KiB is 16 s at the rate. The first piece of 4 KiB goes at once.
    let rate = f64::from(256 << 10) / took;
    assert!(took >= 15.75, "{took} s");
    assert!(rate >= 0.8 * RATE as f64, "{rate} bytes/s");
    assert_eq!(receiver.report().await.items.len(), 2);
    sender.close().await;
    receiver.node.close().await;
}

/// With one stream there is no last free one for a small file to take (§7).
#[tokio::test]
async fn one_stream_takes_the_files_in_the_order_of_accept() {
    let receiver = RawAcceptor::start().await;
    let link = receiver.link().await;
    let (flow, sender) = (Arc::<Flow>::default(), node(None).await);
    let sizes = [("small", 10), ("large", 6 << 20), ("medium", 5000)];
    let items = sizes.map(|(name, size)| Generated::file(name, size, &flow));
    let sending = async {
        let session = sender.connect_v2(&link, SOON, None).await.unwrap();
        let sending = session.send(items.into(), None, SendOptions::default());
        sending.await.unwrap()
    };
    let order = ["large", "medium", "small"];
    let taking = async {
        let limits = Limits {
            max_concurrent_streams: 1,
            ..Limits::OURS
        };
        let mut peer = receiver.accept(limits).await;
        let Some(Message::Offer(offer)) = peer.hear().await else {
            panic!("no offer");
        };
        // `known` makes the id of an item from its name.
        let items = order.iter().map(|id| AcceptItem::whole(id)).collect();
        let accept = Accept::new(&offer.transfer_id, items);
        peer.say(&Message::Accept(accept)).await;
        let mut came = Vec::new();
        for _ in order {
            let mut stream = peer.conn.accept_uni().await.unwrap();
            let bytes = stream.read_to_end(8 << 20).await.unwrap();
            let (header, _) = DataHeader::parse(&bytes).unwrap().unwrap();
            came.push(header.item_id);
        }
        peer.conn.close(0u32.into(), b"");
        came
    };
    let (report, came) = tokio::join!(sending, taking);
    assert_eq!(came, order);
    assert_eq!(flow.most_open.load(Relaxed), 1);
    // It never said what became of them.
    let unsure = |sent: &peerdrop::Sent| sent.end == SendEnd::Unconfirmed;
    assert!(report.items.iter().all(unsure), "{report:?}");
    sender.close().await;
    receiver.node.close().await;
}

async fn kept(receiver: &Receiver, sender: &Node) -> Persistent {
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender.connect_v2(&link, SOON, Some(&profile())).await;
    session.unwrap().keep_outbound().unwrap()
}

/// Small files keep coming, in transfers of their own, and four large ones
/// beside them each go on after every one.
#[tokio::test]
async fn large_files_move_on_while_small_ones_keep_arriving() {
    let (receiver, sender) = (Receiver::start(true).await, node(None).await);
    let session = kept(&receiver, &sender).await;
    let (mut ends, mut items) = (Vec::new(), Vec::new());
    for n in 0..4 {
        let (end, reader) = tokio::io::duplex(1 << 10);
        ends.push(end);
        items.push(from_reader(&format!("large{n}"), Box::pin(reader)));
    }
    let large = session.send(items, None, SendOptions::default());
    let step = noise(512 << 10);
    let feeding = async {
        for round in 0..8 {
            let small = vec![known(&format!("small{round}"), 1000)];
            let small = session.send(small, None, SendOptions::default());
            assert!(small.await.unwrap().arrived());
            for end in &mut ends {
                // Done only once the sender has read all but the last 1 KiB.
                let fed = tokio::time::timeout(SOON, end.write_all(&step)).await;
                fed.expect("a large file stands still").unwrap();
            }
        }
        assert_eq!(receiver.names().len(), 8, "only the small ones are over");
        drop(ends);
    };
    let (large, ()) = tokio::join!(large, feeding);
    assert!(large.unwrap().arrived());
    let files = receiver.files();
    let large = files.iter().filter(|(name, _)| name.starts_with("large"));
    let sizes: Vec<_> = large.map(|(_, bytes)| bytes.len()).collect();
    assert_eq!(sizes, [8 * step.len(); 4]);
    session.end().await;
    sender.close().await;
    receiver.node.close().await;
}

/// Near, a transfer has four streams. Each has a window of 2 MiB, and both
/// sides hold chunks of 256 KiB, so twice the window is room enough.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_destination_bounds_the_open_files_and_the_bytes_on_their_way() {
    const STREAMS: usize = 4;
    const AHEAD: u64 = 4 << 20;
    let (flow, there) = (Arc::<Flow>::default(), Receiver::start(true).await);
    let files = (0..7).map(|n| Generated::file(&format!("f{n}"), 5 << 20, &flow));
    *there.host.extra.lock().unwrap() = files.collect();
    let (here, home) = (node(None).await, tempfile::tempdir().unwrap());
    let state = Arc::new(state_in(home.path(), None));
    let sink = Sink::new(&flow, false, Ok(Status::Saved));
    let options = FetchOptions::default();
    let (report, held) = tokio::join!(fetch_into(&here, &there, &state, &sink, options), async {
        let held = flow.stands_still().await;
        assert_eq!(flow.opened.load(Relaxed), STREAMS, "the rest wait");
        sink.gate.send_replace(true);
        held
    });
    assert!(report.arrived(), "{report:?}");
    println!("held at {held}, peak {} bytes", flow.peak.load(Relaxed));
    assert!(held <= STREAMS as u64 * AHEAD, "{held}");
    assert!(flow.peak.load(Relaxed) <= STREAMS as u64 * AHEAD);
    assert_eq!(flow.most_open.load(Relaxed), STREAMS);
    assert!(sink.exact.load(Relaxed));
    here.close().await;
    there.node.close().await;
}

/// More transfers are cancelled than a session may have at once, so each has to
/// give its place back. The rate still holds for the one after them.
#[tokio::test]
async fn a_cancelled_transfer_gives_its_place_back_and_the_rate_still_holds() {
    const RATE: u64 = 64 << 10;
    let (mut receiver, sender) = (Receiver::start(true).await, node(None).await);
    let session = kept(&receiver, &sender).await;
    let flow = Arc::<Flow>::default();
    let capped = |canceller: &Canceller| SendOptions {
        max_rate: NonZeroU64::new(RATE),
        cancel: canceller.token(),
        ..SendOptions::default()
    };
    let rounds = 2 * Limits::OURS.max_concurrent_transfers.unwrap() as usize;
    for round in 1..=rounds {
        let canceller = Canceller::default();
        let file = Generated::file("stopped", 8 << 20, &flow);
        let sending = session.send(vec![file], None, capped(&canceller));
        let (report, ()) = tokio::join!(sending, async {
            until("it is under way", || flow.opened.load(Relaxed) == round).await;
            canceller.cancel();
        });
        assert!(report.unwrap().cancelled);
        assert_eq!(flow.open.load(Relaxed), 0, "its source is let go");
        assert!(receiver.report().await.cancelled);
    }
    let start = std::time::Instant::now();
    let file = Generated::file("whole", 96 << 10, &flow);
    let sending = session.send(vec![file], None, capped(&Canceller::default()));
    assert!(sending.await.unwrap().arrived());
    // Its first quarter of a second goes at once. It can take longer, not less.
    assert!(start.elapsed().as_secs_f64() >= 1.25 - 0.05);
    assert_eq!(receiver.names(), ["whole"]);
    session.end().await;
    sender.close().await;
    receiver.node.close().await;
}
