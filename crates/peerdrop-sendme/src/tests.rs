use std::path::Path;
use std::sync::{Arc, Mutex};

use iroh::endpoint::{RelayMode, presets};
use iroh::protocol::Router;
use iroh_blobs::BlobsProtocol;
use iroh_blobs::format::collection::Collection;
use iroh_blobs::store::mem::MemStore;
use peerdrop::{Canceller, Destination, Folder, FolderOptions, ItemWriter, SourceReader};

use super::*;

async fn endpoint() -> Endpoint {
    let builder = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![iroh_blobs::ALPN.to_vec()]);
    let builder = builder.clear_ip_transports();
    builder
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// What `sendme send` does with these files, by the same library.
async fn share(files: &[(&str, Vec<u8>)]) -> (Router, Ticket) {
    let store = MemStore::new();
    let mut collection = Collection::default();
    for (name, bytes) in files {
        let added = store.add_bytes(bytes.clone()).await.unwrap();
        collection.push((*name).to_owned(), added.hash);
    }
    let root = collection.store(&store).await.unwrap();
    let endpoint = endpoint().await;
    let ticket = BlobTicket::new(endpoint.addr(), root.hash(), BlobFormat::HashSeq);
    std::mem::forget(root);
    let blobs = BlobsProtocol::new(&store, None);
    let router = Router::builder(endpoint)
        .accept(iroh_blobs::ALPN, blobs)
        .spawn();
    (router, ticket.to_string().parse().unwrap())
}

fn into(at: &Path, id: &str) -> Accepted {
    let folder = Folder::open(at, FolderOptions::default()).unwrap();
    Accepted::new(Box::new(folder.delivery("sendme", id)), Cancel::never())
}

/// Every file below `at` with its bytes, hidden folders of partials too.
fn files(at: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut dirs = vec![at.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(at).unwrap().to_str().unwrap();
                found.push((name.replace('\\', "/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

async fn ask(ticket: &Ticket) -> Result<Incoming, Error> {
    receive(&endpoint().await, ticket, &[], Cancel::never()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_file_arrives_in_its_folder() {
    let big: Vec<u8> = (0..3_000_001u32).map(|i| (i % 251) as u8).collect();
    let sent = [
        ("trip/big.bin", big),
        ("trip/empty", Vec::new()),
        ("trip/sub/größe & más.txt", b"abc".to_vec()),
    ];
    let (_sender, ticket) = share(&sent).await;
    let incoming = ask(&ticket).await.unwrap();
    let sizes: Vec<_> = incoming.files().iter().map(|f| f.size.unwrap()).collect();
    assert_eq!(sizes, [3_000_001, 0, 3]);
    let to = tempfile::tempdir().unwrap();
    let mut accepted = into(to.path(), &incoming.id);
    let events = Arc::new(Mutex::new(Vec::new()));
    let heard = events.clone();
    accepted.events = Events::new(move |event| heard.lock().unwrap().push(event));
    let report = incoming.accept(accepted).await;
    assert!(report.arrived(), "{report:?}");
    assert!(matches!(report.path, Some(ActivePath::Direct(_))));
    let sent = sent.map(|(name, bytes)| (name.to_owned(), bytes));
    assert_eq!(files(to.path()), sent);
    let last = events.lock().unwrap().pop();
    let whole = Some(3_000_004);
    assert!(matches!(last, Some(Event::Progress { done: 3_000_004, total }) if total == whole));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_chosen_files_are_fetched() {
    let sent = ["a", "b", "c", "d"].map(|name| (name, vec![name.as_bytes()[0]; 40_000]));
    let (_sender, ticket) = share(&sent).await;
    let incoming = ask(&ticket).await.unwrap();
    let to = tempfile::tempdir().unwrap();
    let mut accepted = into(to.path(), &incoming.id);
    accepted.items = Some(vec!["3".into(), "1".into()]);
    let report = incoming.accept(accepted).await;
    assert_eq!(report.error, None);
    let status: Vec<_> = report.items.iter().map(|i| i.result.status).collect();
    use Status::{Saved, Skipped};
    assert_eq!(status, [Skipped, Saved, Skipped, Saved]);
    let names: Vec<_> = files(to.path()).into_iter().map(|f| f.0).collect();
    assert_eq!(names, ["b", "d"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_that_is_gone_is_unreachable() {
    let (sender, ticket) = share(&[("a", b"a".to_vec())]).await;
    sender.shutdown().await.unwrap();
    assert_eq!(ask(&ticket).await.unwrap_err(), Error::Unreachable);
}

type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

/// A folder that refuses the files at first, or cannot hand them over at last.
struct Refusing(Box<dyn Destination>, Option<DeclineReason>);

impl Destination for Refusing {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        match self.1 {
            Some(reason) => Box::pin(async move { Err(reason) }),
            None => self.0.prepare(items),
        }
    }
    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        self.0.partial(item)
    }
    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        self.0.open(item, offset)
    }
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.0.dir(item)
    }
    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.0.text(item)
    }
    fn discard_partials(&self) -> BoxFuture<()> {
        self.0.discard_partials()
    }
    fn finish(&self, _: bool) -> BoxFuture<Result<(), FailReason>> {
        let done = self.1.map(|_| ()).ok_or(FailReason::StorageFull);
        Box::pin(async move { done })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_arrived_when_the_destination_refuses_or_cannot_finish() {
    let (_sender, ticket) = share(&[("a", b"a".to_vec())]).await;
    let (full, failed) = (DeclineReason::StorageFull, FailReason::StorageFull);
    for (refuses, error, reason) in [
        (Some(full), Error::Declined(full), FailReason::NotReceived),
        (None, Error::NotSaved(failed), failed),
    ] {
        let incoming = ask(&ticket).await.unwrap();
        let to = tempfile::tempdir().unwrap();
        let mut accepted = into(to.path(), &incoming.id);
        accepted.destination = Box::new(Refusing(accepted.destination, refuses));
        let report = incoming.accept(accepted).await;
        assert!(!report.arrived());
        assert_eq!(report.error, Some(error));
        assert_eq!(report.items[0].result.reason, Some(reason));
    }
}

#[tokio::test]
async fn a_relay_is_used_only_when_the_app_allows_it() {
    let relay: RelayUrl = "https://relay.example".parse().unwrap();
    let id = iroh::SecretKey::generate().public();
    let addr = EndpointAddr::new(id).with_relay_url(relay.clone());
    let ticket = BlobTicket::new(addr, Hash::new(b""), BlobFormat::HashSeq);
    let ticket: Ticket = ticket.to_string().parse().unwrap();
    assert_eq!(ticket.relays(), std::slice::from_ref(&relay));
    let way = TransportAddr::Relay(relay.clone());
    assert!(permitted(&way, &[relay]) && !permitted(&way, &[]));
    assert_eq!(ask(&ticket).await.unwrap_err(), Error::RelayNotAllowed);
    assert_eq!(format!("{ticket:?}"), "Ticket(…)");
}

#[test]
fn every_open_way_counts_while_none_is_selected() {
    let ok = only_permitted;
    assert!(ok(&[(true, true), (false, false)]));
    assert!(!ok(&[(true, false), (false, true)]));
    assert!(!ok(&[(false, true), (false, false)]));
    assert!(ok(&[(false, true)]) && ok(&[]));
}

#[test]
fn a_false_number_of_names_is_refused_before_they_are_read() {
    let two = [("a", Hash::new(b"a")), ("b", Hash::new(b"b"))];
    let meta = two.into_iter().collect::<Collection>().to_blobs();
    let meta = meta.into_iter().next().unwrap();
    assert_eq!(names(&meta, 2).unwrap().names(), ["a", "b"]);
    let wrong = Err(Error::Protocol("another number of names than files"));
    assert_eq!(names(&meta, 1), wrong);
    let many = [&meta[..13], &[0xff, 0xff, 0xff, 0x7f], &[0; 64]].concat();
    assert_eq!(names(&many, 2), wrong);
    assert!(names(&meta[..5], 2).is_err());
}

#[test]
fn other_texts_are_no_ticket() {
    let refused = |text: &str| text.parse::<Ticket>().unwrap_err();
    assert_eq!(refused("7-guitarist-revenge"), Error::NotATicket);
    let addr = EndpointAddr::new(iroh::SecretKey::generate().public());
    let raw = BlobTicket::new(addr, Hash::new(b"x"), BlobFormat::Raw);
    assert!(matches!(refused(&raw.to_string()), Error::Unsupported(_)));
}

/// A sender that answers its first request with the listing of `files`, and the
/// second with `reply`. Blobs of at most 1 KiB have no hash tree on the wire:
/// each is its size and its bytes.
async fn liar(files: &[(&str, &[u8])], reply: Vec<u8>, then_wait: bool) -> (Endpoint, Ticket) {
    let hashed = files.iter().map(|(name, b)| (*name, Hash::new(b)));
    let collection: Collection = hashed.collect();
    let blobs: Vec<Bytes> = collection.to_blobs().collect();
    let root = Hash::new(&blobs[1]);
    let mut listing = Vec::new();
    let content = files.iter().map(|(_, b)| *b);
    for blob in [&blobs[1][..], &blobs[0]].into_iter().chain(content) {
        listing.extend(wire(blob));
    }
    let endpoint = endpoint().await;
    let ticket = BlobTicket::new(endpoint.addr(), root, BlobFormat::HashSeq);
    let serving = endpoint.clone();
    tokio::spawn(async move {
        let conn = serving.accept().await.unwrap().await.unwrap();
        let answers = [(listing, false), (reply, then_wait)];
        for (bytes, wait) in answers {
            let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                return;
            };
            recv.read_to_end(1 << 20).await.unwrap();
            send.write_all(&bytes).await.unwrap();
            if wait {
                conn.closed().await;
            }
            let _ = send.finish();
        }
        conn.closed().await;
    });
    (endpoint, ticket.to_string().parse().unwrap())
}

fn wire(blob: &[u8]) -> Vec<u8> {
    [&(blob.len() as u64).to_le_bytes(), blob].concat()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_false_byte_a_cut_and_another_size_save_nothing_false() {
    let sent: [(&str, &[u8]); 2] = [("one", b"first"), ("two", b"second")];
    let whole = [wire(b"first"), wire(b"second")].concat();
    let cases = [
        ([wire(b"first"), wire(b"sEcond")].concat(), Error::Damaged),
        ([wire(b"first"), wire(b"second!")].concat(), Error::Damaged),
        (whole[..whole.len() - 1].to_vec(), Error::ConnectionLost),
    ];
    for (reply, error) in cases {
        let (_sender, ticket) = liar(&sent, reply, false).await;
        let incoming = ask(&ticket).await.unwrap();
        let to = tempfile::tempdir().unwrap();
        let accepted = into(to.path(), &incoming.id);
        let report = incoming.accept(accepted).await;
        assert_eq!(report.error, Some(error));
        assert!(report.items[0].result.arrived());
        let second = &report.items[1].result;
        assert_eq!(second.reason, Some(FailReason::NotReceived));
        assert_eq!(files(to.path()), [("one".to_owned(), b"first".to_vec())]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_leads_outside_is_refused_before_the_question() {
    for name in ["../up", "/etc/passwd", "a/../../b", "C:\\x", ""] {
        let (_sender, ticket) = liar(&[(name, b"x")], Vec::new(), false).await;
        let refused = ask(&ticket).await.unwrap_err();
        let why = "a file name that is not allowed";
        assert_eq!(refused, Error::Protocol(why), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_or_silence_leaves_nothing_unfinished() {
    let sent: [(&str, &[u8]); 2] = [("one", b"first"), ("two", b"second")];
    for (stop, error, status) in [
        (true, Error::Cancelled, Status::Cancelled),
        (false, Error::TimedOut, Status::Failed),
    ] {
        // The second file is open here when its bytes stay away.
        let begun = [wire(b"first"), 6u64.to_le_bytes().to_vec()].concat();
        let (_sender, ticket) = liar(&sent, begun, true).await;
        let incoming = ask(&ticket).await.unwrap();
        let to = tempfile::tempdir().unwrap();
        let mut accepted = into(to.path(), &incoming.id);
        let canceller = Canceller::default();
        let cancel = canceller.token();
        accepted.cancel = cancel;
        if stop {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                canceller.cancel();
            });
        }
        let report = incoming.accept(accepted).await;
        assert_eq!(report.error, Some(error));
        assert_eq!(report.items[1].result.status, status);
        for (name, _) in files(to.path()) {
            assert_eq!(name, "one", "an unfinished file stayed");
        }
    }
}
