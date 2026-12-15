//! 10,000 files of 1 KiB (#35): how long the receiver's disk work takes alone
//! (`disk`: each file through `FolderDelivery`, 8 at a time as over the data
//! streams), and one v2 transfer of them over loopback (`wire`). Their
//! difference is what streams and messages cost beyond the disk.
//!
//! ```text
//! cargo bench -p peerdrop --bench many -- [--files 10000] [--rounds 3]
//! ```
//!
//! Loopback on one PC: never a claim about a real network (#34).
//! `docs/benchmarks/many.md` holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::wire::{DeclineReason, Item, ItemKind, Profile, Status};
use peerdrop::{
    Accepted, Cancel, Destination, Events, Folder, FolderOptions, Host, Incoming, Intent, Node,
    NodeOptions, Outgoing, ReceiveReport, SendOptions, Source, SourceReader,
};

const SIZE: usize = 1024;
/// As many files at once as a peer has data streams.
const STREAMS: usize = 8;

fn item(n: usize) -> Item {
    Item {
        id: format!("{n}"),
        kind: ItemKind::File,
        path: Some(format!("{n}.bin")),
        size: Some(SIZE as u64),
        ..Item::default()
    }
}

/// Every file through the destination, `STREAMS` at a time.
async fn disk(inbox: &Path, files: usize) -> Duration {
    let folder = Folder::open(inbox, FolderOptions::default()).unwrap();
    let to = Arc::new(folder.delivery("bench", "many"));
    let start = Instant::now();
    let mut lanes = Vec::new();
    for lane in 0..STREAMS {
        let to = to.clone();
        lanes.push(tokio::spawn(async move {
            for n in (lane..files).step_by(STREAMS) {
                let mut writer = to.open(&item(n), 0).await.unwrap();
                writer.write(Bytes::from(vec![7; SIZE])).await.unwrap();
                let saved = writer.commit(Intent::default()).await;
                assert_eq!(saved.status, Status::Saved);
            }
        }));
    }
    for lane in lanes {
        lane.await.unwrap();
    }
    start.elapsed()
}

/// Takes every offer into its inbox.
struct Takes {
    state: Arc<State>,
    inbox: PathBuf,
}

impl Host for Takes {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(Profile {
            app: "many".into(),
            device_name: "bench".into(),
            ..Profile::default()
        })
    }
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.inbox, FolderOptions::default()).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move {
            Ok(Accepted {
                items: None,
                destination,
                cancel: Cancel::never(),
                events: Events::new(|_| {}),
            })
        })
    }
    fn received(&self, _: ReceiveReport) {}
}

/// One transfer of every file, timed from `send` to the last receipt.
async fn wire(home: &Path, files: usize) -> Duration {
    let source = home.join("source.bin");
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(&source, vec![7; SIZE]).unwrap();
    let host = Arc::new(Takes {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        inbox: home.join("inbox"),
    });
    let receiver = Node::start(NodeOptions::default()).await.unwrap();
    let serving = tokio::spawn({
        let receiver = receiver.clone();
        async move { receiver.serve(host).await }
    });
    let sender = Node::start(NodeOptions::default()).await.unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let items = (0..files)
        .map(|n| {
            let source = source.clone();
            Outgoing {
                item: item(n),
                source: Some(Source::new(move || {
                    let source = source.clone();
                    Box::pin(async move {
                        let reader: SourceReader = Box::pin(tokio::fs::File::open(source).await?);
                        Ok(reader)
                    })
                })),
            }
        })
        .collect();
    let session = sender
        .connect_v2(&link, Duration::from_secs(30), None)
        .await
        .unwrap();
    let start = Instant::now();
    let report = session
        .send(items, None, SendOptions::default())
        .await
        .unwrap();
    let took = start.elapsed();
    assert!(report.arrived());
    sender.close().await;
    serving.abort();
    receiver.close().await;
    took
}

fn arg(args: &[String], name: &str) -> Option<usize> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1)?.parse().ok()
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    // `cargo test` passes no `--bench`: a short run that checks the files arrive.
    let bench = args.iter().any(|a| a == "--bench");
    // As `ttfb`: nextest lists nothing here, and a named test that is not this one skips it.
    let named = args.iter().skip(1).find(|a| !a.starts_with('-'));
    let other = !bench && named.is_some_and(|name| !"many".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let files = arg(&args, "--files").unwrap_or(if bench { 10_000 } else { 200 });
    let rounds = arg(&args, "--rounds").unwrap_or(if bench { 3 } else { 1 });
    for round in 0..rounds {
        let work = tempfile::tempdir().unwrap();
        let on_disk = disk(&work.path().join("disk"), files).await;
        let over_wire = wire(&work.path().join("wire"), files).await;
        println!(
            "{{\"round\":{round},\"files\":{files},\"disk_ms\":{},\"wire_ms\":{}}}",
            on_disk.as_millis(),
            over_wire.as_millis()
        );
    }
}
