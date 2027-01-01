#![allow(clippy::unwrap_used)]
use super::*;
use peerdrop::{
    Accepted, Canceller, Folder, FolderOptions, Outgoing, SendEnd, Source,
    wire::{Item, ItemKind, Status},
};
use peeroxide::{SwarmConfig, SwarmHandle};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddrV4};
use wire::{CONTROL, DRIVE};

async fn local() -> (Network, SwarmHandle) {
    let (net, node) = local_default().await;
    (net.search_for(Duration::from_secs(12)), node)
}

async fn local_default() -> (Network, SwarmHandle) {
    let mut config = SwarmConfig::default();
    config.dht.dht.host = Ipv4Addr::LOCALHOST.to_string();
    config.dht.dht.firewalled = false;
    config.dht.dht.ephemeral = Some(false);
    let (_, node, _) = peeroxide::spawn(config).await.unwrap();
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, node.dht().local_port().await.unwrap());
    (Network::default().bootstrap(vec![addr]), node)
}

fn file(size: usize) -> Outgoing {
    Outgoing {
        item: Item {
            id: size.to_string(),
            kind: ItemKind::File,
            path: Some(format!("f{size}")),
            size: Some(size as u64),
            ..Item::default()
        },
        source: Some(Source::new(move || {
            Box::pin(async move {
                Ok(Box::pin(std::io::Cursor::new(vec![7u8; size])) as peerdrop::SourceReader)
            })
        })),
    }
}

fn folder() -> (tempfile::TempDir, Folder) {
    let dir = tempfile::tempdir().unwrap();
    let dest = Folder::open(dir.path(), FolderOptions::default()).unwrap();
    (dir, dest)
}

#[tokio::test]
async fn select_and_stream_boundaries() {
    let (net, _node) = local().await;
    let code = Code::generate();
    let (dir, folder) = folder();
    let sizes = [0, 1, 65536, 65537, 2_000_000];
    let host = |o: Offer| {
        assert_eq!(o.items.len(), sizes.len());
        let mut answer = Accepted::new(Box::new(folder.delivery("test", &o.id)), Cancel::never());
        answer.items = Some(
            o.items
                .into_iter()
                .filter(|item| item.size != Some(1))
                .map(|item| item.id)
                .collect(),
        );
        async move { Ok(answer) }
    };
    let (sent, received) = tokio::join!(
        net.send(
            &code,
            sizes.map(file).into(),
            Cancel::never(),
            Events::default()
        ),
        net.receive(&code, &host, Cancel::never())
    );
    let received = received.unwrap();
    let sent = sent.unwrap();
    assert_eq!(received.error, None);
    assert_eq!(sent.error, None);
    for (i, size) in sizes.into_iter().enumerate() {
        let path = dir.path().join(format!("f{size}"));
        if size == 1 {
            assert_eq!(received.items[i].status, Status::Skipped);
            assert_eq!(sent.items[i].end, SendEnd::Skipped);
            assert!(!path.exists());
        } else {
            assert!(received.items[i].arrived());
            assert_eq!(sent.items[i].end, SendEnd::Received);
            assert!(std::fs::read(path).unwrap() == vec![7; size]);
        }
    }
}

#[tokio::test]
async fn refused_before_open() {
    let (net, _node) = local().await;
    let code = Code::generate();
    let mut out = file(1);
    out.source = Some(Source::new(|| panic!("opened before consent")));
    let host = |_: Offer| async { Err(DeclineReason::UserDeclined) };
    let (sent, got) = tokio::join!(
        net.send(&code, vec![out], Cancel::never(), Events::default()),
        net.receive(&code, &host, Cancel::never())
    );
    assert_eq!(
        got.err(),
        Some(Error::Declined(DeclineReason::UserDeclined))
    );
    assert_eq!(sent.unwrap().items[0].end, SendEnd::NotDelivered);
}

#[tokio::test]
async fn host_still_accepts_after_a_minute() {
    let (hosting, _node) = local_default().await;
    let net = hosting.clone().search_for(Duration::from_secs(12));
    let code = Code::generate();
    let (_dir, folder) = folder();
    let host = |o: Offer| {
        let dest = folder.delivery("test", &o.id);
        async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
    };
    let (sent, received) = tokio::join!(
        biased;
        hosting.send(&code, vec![file(1)], Cancel::never(), Events::default()),
        async {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::time::resume();
            net.receive(&code, &host, Cancel::never()).await
        }
    );
    assert_eq!(sent.unwrap().items[0].end, SendEnd::Received);
    assert!(received.unwrap().items[0].arrived());
}

#[tokio::test]
async fn wrong_code_has_a_deadline() {
    let (net, _node) = local().await;
    let net = net.search_for(Duration::from_secs(2));
    let (a, b) = (Code::generate(), Code::generate());
    let host = |_: Offer| async { panic!("offer with wrong code") };
    let (sent, got) = tokio::join!(
        net.send(&a, vec![file(1)], Cancel::never(), Events::default()),
        net.receive(&b, &host, Cancel::never())
    );
    assert_eq!(got.err(), Some(Error::NoDirectPath));
    assert_eq!(sent.err(), Some(Error::NoDirectPath));
}

#[tokio::test]
async fn bad_proof_does_not_take_the_place() {
    let (net, node) = local().await;
    let code = Code::generate();
    let (_dir, folder) = folder();
    let host = |o: Offer| {
        let dest = folder.delivery("test", &o.id);
        async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
    };
    let clients = async {
        let mut config = SwarmConfig::default();
        config.dht.dht.host = Ipv4Addr::LOCALHOST.to_string();
        config.dht.dht.bootstrap = vec![
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, node.dht().local_port().await.unwrap())
                .to_string(),
        ];
        let (_, stranger, _) = peeroxide::spawn(config).await.unwrap();
        let mut peer = loop {
            let replies = stranger.dht().lookup(network::topic(&code)).await.unwrap();
            if let Some(target) = replies.iter().flat_map(|r| &r.peers).next()
                && let Some((peer, _)) = network::dial(stranger.dht(), target.public_key).await
            {
                break peer;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(
            peer.authenticate(&Code::generate(), 2).await,
            Err(Error::Protocol)
        );
        drop(peer);
        net.receive(&code, &host, Cancel::never()).await
    };
    let (sent, got) = tokio::join!(
        net.send(&code, vec![file(1)], Cancel::never(), Events::default()),
        timeout(Duration::from_secs(15), clients)
    );
    assert!(got.unwrap().unwrap().items[0].arrived());
    assert_eq!(sent.unwrap().items[0].end, SendEnd::Received);
}

#[tokio::test]
async fn cancel_from_either_side_discards_the_partial() {
    let (net, _node) = local().await;
    for sending in [true, false] {
        let code = Code::generate();
        let (dir, folder) = folder();
        let stop = Canceller::default();
        let token = stop.token();
        let events = Events::new(move |event| {
            if matches!(event, Event::Progress { .. }) {
                stop.cancel()
            }
        });
        let host = |o: Offer| {
            let mut answer = Accepted::new(
                Box::new(folder.delivery("test", &o.id)),
                if sending {
                    Cancel::never()
                } else {
                    token.clone()
                },
            );
            if !sending {
                answer.events = events.clone();
            }
            async move { Ok(answer) }
        };
        let (sent, got) = tokio::join!(
            net.send(
                &code,
                vec![file(65537)],
                if sending {
                    token.clone()
                } else {
                    Cancel::never()
                },
                if sending {
                    events.clone()
                } else {
                    Events::default()
                }
            ),
            net.receive(&code, &host, Cancel::never())
        );
        let got = got.unwrap();
        assert_eq!(got.error, Some(Error::Cancelled));
        assert_eq!(got.items[0].status, Status::Cancelled);
        assert!(!dir.path().join("f65537").exists());
        assert_eq!(sent.unwrap().error, Some(Error::Cancelled));
    }
}

#[tokio::test]
async fn changed_source_never_completes() {
    let (net, _node) = local().await;
    for size in [0, 1, 2] {
        let code = Code::generate();
        let (dir, folder) = folder();
        let mut out = file(size);
        out.item.size = Some(1);
        out.item.blake3 = Some(blake3::hash(&[8]).to_hex().to_string());
        let host = |o: Offer| {
            let dest = folder.delivery("test", &o.id);
            async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
        };
        let (sent, got) = tokio::join!(
            net.send(&code, vec![out], Cancel::never(), Events::default()),
            net.receive(&code, &host, Cancel::never())
        );
        assert_eq!(sent.unwrap().error, Some(Error::Source));
        assert!(!got.unwrap().items[0].arrived());
        assert!(!dir.path().join(format!("f{size}")).exists());
    }
}

// A scripted peer on the same private DHT. Only this side speaks raw frames.
#[tokio::test]
async fn bad_offers_never_reach_the_host() {
    let (net, _node) = local().await;
    for bad in ["name", "path", "size", "count", "length"] {
        let code = Code::generate();
        let host = |_: Offer| async { panic!("host saw a bad offer") };
        let sender = async {
            let mut conn = net.connect(&code, true, &Cancel::never()).await.unwrap();
            let peer = &mut conn.peer;
            if bad == "length" {
                let mut msg = vec![CONTROL, 0, 254];
                msg.extend(1_048_577u32.to_le_bytes());
                msg.resize(msg.len() + 1_048_577, b' ');
                peer.write(&msg).await.unwrap();
            } else {
                let count = if bad == "count" { 10001 } else { 1 };
                peer.send(CONTROL,json!({"type":"transfer-start","transferId":"t","totalFiles":count,"totalBytes":1})).await.unwrap();
                if bad != "count" {
                    let mut f = json!({"kind":"file","transferId":"t","id":"a","name":"f","path":"/f","size":1});
                    f[bad] = match bad {
                        "name" => json!("../escape"),
                        "path" => json!("/../escape"),
                        _ => json!(u64::MAX),
                    };
                    peer.send(
                        CONTROL,
                        json!({"type":"transfer-ready","transferId":"t","files":[f]}),
                    )
                    .await
                    .unwrap();
                }
            }
            conn.close().await;
        };
        let (_, result) = tokio::join!(sender, net.receive(&code, &host, Cancel::never()));
        assert_eq!(result.err(), Some(Error::Protocol), "{bad}");
    }
}

#[tokio::test]
async fn short_long_extra_and_cut_chunks_are_discarded() {
    let (net, _node) = local().await;
    for bad in ["short", "long", "extra", "cut", "valid"] {
        let (dir, folder) = folder();
        let code = Code::generate();
        let host = |o: Offer| {
            let dest = folder.delivery("test", &o.id);
            async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
        };
        let sender = async {
            let mut conn = net.connect(&code, true, &Cancel::never()).await.unwrap();
            let peer = &mut conn.peer;
            peer.send(
                CONTROL,
                json!({"type":"transfer-start","transferId":"t","totalFiles":1,"totalBytes":2}),
            )
            .await
            .unwrap();
            let f =
                json!({"kind":"file","transferId":"t","id":"a","name":"f","path":"/f","size":2});
            peer.send(
                CONTROL,
                json!({"type":"transfer-ready","transferId":"t","files":[f]}),
            )
            .await
            .unwrap();
            peer.message(CONTROL, "download-request").await.unwrap();
            peer.send(
                DRIVE,
                json!({"type":"start","transferId":"a","name":"f","size":2,"chunkSize":65536}),
            )
            .await
            .unwrap();
            peer.message(DRIVE, "need").await.unwrap();
            peer.send(CONTROL, json!({"type":"recognition"}))
                .await
                .unwrap();
            let mut chunk = vec![DRIVE, 1, 1, b'a', 0, 7, 7];
            match bad {
                "short" => {
                    chunk.pop();
                }
                "long" => chunk.push(7),
                "extra" => peer.write(&chunk).await.unwrap(),
                _ => {}
            }
            peer.write(&chunk).await.unwrap();
            if bad == "valid" {
                peer.send(DRIVE, json!({"type":"complete","transferId":"a"}))
                    .await
                    .unwrap();
                peer.message(DRIVE, "ack").await.unwrap();
            }
            conn.close().await;
        };
        let (_, report) = tokio::join!(sender, net.receive(&code, &host, Cancel::never()));
        let report = report.unwrap();
        if bad == "valid" {
            assert_eq!(report.error, None);
            assert!(report.items[0].arrived());
            continue;
        }
        assert_eq!(
            report.error,
            Some(if bad == "cut" {
                Error::Disconnected
            } else {
                Error::Protocol
            }),
            "{bad}"
        );
        assert!(!report.items[0].arrived());
        assert!(!dir.path().join("f").exists());
    }
}

async fn request(peer: &mut wire::Peer, f: &serde_json::Value) {
    peer.send(
        CONTROL,
        json!({
            "type":"download-request", "fileId":f["id"], "transferId":f["transferId"],
            "fileName":f["name"], "path":f["path"], "totalBytes":f["size"]
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn overlapping_requests_are_served_once_in_arrival_order() {
    let (net, _node) = local().await;
    for duplicate in [false, true] {
        let code = Code::generate();
        let receiver = async {
            let mut conn = net.connect(&code, false, &Cancel::never()).await.unwrap();
            let peer = &mut conn.peer;
            peer.message(CONTROL, "transfer-start").await.unwrap();
            let offer = peer.message(CONTROL, "transfer-ready").await.unwrap();
            let files = &offer["files"];
            request(peer, &files[2]).await;
            for i in [2, 0, 1, 3] {
                if i == 3 {
                    // Let the previous ack reach the host, then cross the old idle limit.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(31)).await;
                    tokio::time::resume();
                    request(peer, &files[i]).await;
                }
                let id = &files[i]["id"];
                let start = peer.message(DRIVE, "start").await.unwrap();
                assert_eq!(&start["transferId"], id);
                if i == 2 {
                    request(peer, &files[0]).await;
                    if duplicate {
                        request(peer, &files[0]).await;
                        conn.close().await;
                        return;
                    }
                }
                peer.send(DRIVE, json!({"type":"need","transferId":id,"indices":[0]}))
                    .await
                    .unwrap();
                assert_eq!(peer.reader.read().await.unwrap().last(), Some(&7));
                peer.message(DRIVE, "complete").await.unwrap();
                if i == 2 {
                    request(peer, &files[1]).await;
                }
                peer.send(DRIVE, json!({"type":"ack","transferId":id}))
                    .await
                    .unwrap();
            }
            conn.close().await;
        };
        let (sent, _) = tokio::join!(
            net.send(
                &code,
                [1, 2, 3, 4].map(file).into(),
                Cancel::never(),
                Events::default()
            ),
            receiver
        );
        let report = sent.unwrap();
        if duplicate {
            assert_eq!(report.error, Some(Error::Protocol));
            assert!(report.items.iter().all(|s| s.end == SendEnd::NotDelivered));
        } else {
            assert_eq!(report.error, None);
            assert!(report.items.iter().all(|s| s.end == SendEnd::Received));
        }
    }
}

#[tokio::test]
async fn no_receipt_is_unconfirmed() {
    let (net, _node) = local().await;
    let code = Code::generate();
    let receiver = async {
        let mut conn = net.connect(&code, false, &Cancel::never()).await.unwrap();
        let peer = &mut conn.peer;
        peer.message(CONTROL, "transfer-start").await.unwrap();
        let offer = peer.message(CONTROL, "transfer-ready").await.unwrap();
        let f = &offer["files"][0];
        request(peer, f).await;
        peer.message(DRIVE, "start").await.unwrap();
        peer.send(
            DRIVE,
            json!({"type":"need","transferId":f["id"],"indices":[0]}),
        )
        .await
        .unwrap();
        assert_eq!(peer.reader.read().await.unwrap().last(), Some(&7));
        peer.message(DRIVE, "complete").await.unwrap();
        conn.close().await;
    };
    let (sent, _) = tokio::join!(
        net.send(&code, vec![file(1)], Cancel::never(), Events::default()),
        receiver
    );
    let report = sent.unwrap();
    assert_eq!(report.items[0].end, SendEnd::Unconfirmed);
    assert_eq!(report.error, Some(Error::Disconnected));
}

type Done<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

// A destination that publishes a whole batch at finish, and fails there.
struct Batch(
    peerdrop::FolderDelivery,
    std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
);

impl peerdrop::Destination for Batch {
    fn prepare(&self, items: &[Item]) -> Done<std::result::Result<(), DeclineReason>> {
        assert_eq!(items.len(), 2);
        self.1.lock().unwrap().push("prepare");
        self.0.prepare(items)
    }
    fn open(
        &self,
        item: &Item,
        offset: u64,
    ) -> Done<std::result::Result<Box<dyn peerdrop::ItemWriter>, FailReason>> {
        assert_eq!(offset, 0);
        self.1.lock().unwrap().push("open");
        self.0.open(item, offset)
    }
    fn partial(&self, _: &Item) -> Done<Option<(u64, peerdrop::SourceReader)>> {
        panic!()
    }
    fn dir(&self, _: &Item) -> Done<peerdrop::wire::ItemResult> {
        panic!()
    }
    fn text(&self, _: &Item) -> Done<peerdrop::wire::ItemResult> {
        panic!()
    }
    fn discard_partials(&self) -> Done<()> {
        self.1.lock().unwrap().push("discard");
        self.0.discard_partials()
    }
    fn finish(&self, whole: bool) -> Done<std::result::Result<(), FailReason>> {
        assert!(whole);
        self.1.lock().unwrap().push("finish");
        Box::pin(async { Err(FailReason::NotSaved) })
    }
}

#[tokio::test]
async fn finish_failure_overrules_commits_but_not_receipt_of_bytes() {
    let (net, _node) = local().await;
    let code = Code::generate();
    let (_dir, folder) = folder();
    let order = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let host = |o: Offer| {
        let dest = Batch(folder.delivery("test", &o.id), order.clone());
        async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
    };
    let (sent, got) = tokio::join!(
        net.send(
            &code,
            vec![file(0), file(1)],
            Cancel::never(),
            Events::default()
        ),
        net.receive(&code, &host, Cancel::never())
    );
    let got = got.unwrap();
    assert_eq!(got.error, Some(Error::NotSaved(FailReason::NotSaved)));
    assert!(
        got.items
            .iter()
            .all(|i| i.reason == Some(FailReason::NotSaved))
    );
    assert!(
        sent.unwrap()
            .items
            .iter()
            .all(|i| i.end == SendEnd::Received)
    );
    assert_eq!(
        *order.lock().unwrap(),
        ["prepare", "open", "open", "discard", "finish"]
    );
}
