//! What reusing a file that the same peer sent before saves (#38, v2 §9.6):
//! an exact copy, and files with a part changed, against sending them whole.
//! Also what another peer pays to send a file that is already there: as much
//! as for any other, as nothing of it may be reused.
//!
//! ```text
//! cargo bench -p peerdrop --bench reuse -- [--mib 256] [--rounds 3]
//! ```
//!
//! Loopback on one PC: never a claim about a real network (#34).
//! `docs/benchmarks/content-reuse.md` holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::v2::{self, Outboards};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Cancel, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, ReceiveReport,
    SendOptions,
};

const MIB: usize = 1 << 20;

/// Takes every offer into its inbox.
struct Takes {
    state: Arc<State>,
    inbox: PathBuf,
    reuse: bool,
}

impl Host for Takes {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        Some(Profile {
            app: "reuse".into(),
            device_name: "bench".into(),
            ..Profile::default()
        })
    }
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let options = FolderOptions {
            reuse: self.reuse,
            ..FolderOptions::default()
        };
        let folder = Folder::open(&self.inbox, options).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok(Accepted::new(destination, Cancel::never())) })
    }
    fn received(&self, _: ReceiveReport) {}
}

struct Receiver {
    node: Node,
    serving: tokio::task::JoinHandle<()>,
    link: Link,
}

async fn receiver(home: &Path, reuse: bool) -> Receiver {
    let host = Arc::new(Takes {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        inbox: home.join("inbox"),
        reuse,
    });
    let node = Node::start(NodeOptions::default()).await.unwrap();
    let serving = tokio::spawn({
        let node = node.clone();
        async move { node.serve(host).await }
    });
    let link = node.link(Mode::Push, None).await;
    Receiver {
        node,
        serving,
        link,
    }
}

async fn sender(key: u8) -> Node {
    let options = NodeOptions {
        key: Some([key; 32]),
        ..NodeOptions::default()
    };
    Node::start(options).await.unwrap()
}

fn sent(node: &Node) -> u64 {
    let socket = &node.endpoint().metrics().socket;
    socket.send_ipv4.get() + socket.send_ipv6.get()
}

/// One delivery of `file` as `file.bin`: the bytes that both sides sent over
/// UDP, and the time from `send` to the result.
async fn give(
    from: &Node,
    to: &Receiver,
    file: &Path,
    delivery: &str,
    outboards: Option<&Outboards>,
) -> (u64, Duration) {
    let named = file.with_file_name("file.bin");
    std::fs::write(&named, std::fs::read(file).unwrap()).unwrap();
    let mut items = v2::from_paths(&[named]).unwrap().items;
    if let Some(outboards) = outboards {
        assert!(outboards.digest(&mut items[0]).await.unwrap());
    }
    let before = sent(from) + sent(&to.node);
    let start = Instant::now();
    let session = from
        .connect_v2(&to.link, Duration::from_secs(30), None)
        .await
        .unwrap();
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        ..SendOptions::default()
    };
    let report = session.send(items, None, options).await.unwrap();
    let took = start.elapsed();
    assert!(report.arrived(), "{report:?}");
    (sent(from) + sent(&to.node) - before, took)
}

fn arg(args: &[String], name: &str) -> Option<usize> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1)?.parse().ok()
}

fn noise(len: usize, seed: u8) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[seed]);
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

/// `old` with `len` bytes changed from the middle on.
fn edited(old: &[u8], len: usize) -> Vec<u8> {
    let mut new = old.to_vec();
    let from = (old.len() - len) / 2;
    new[from..from + len]
        .iter_mut()
        .for_each(|byte| *byte ^= 0x5a);
    new
}

fn line(round: usize, case: &str, mib: usize, (bytes, took): (u64, Duration)) {
    println!(
        "{{\"round\":{round},\"case\":\"{case}\",\"file_mib\":{mib},\"udp_sent_bytes\":{bytes},\"ms\":{}}}",
        took.as_millis()
    );
}

async fn round(work: &Path, round: usize, mib: usize) {
    let size = mib * MIB;
    let old = noise(size, 1);
    let files = work.join("files");
    std::fs::create_dir_all(&files).unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let path = files.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let v1 = write("v1", &old);
    let edits = [("1mib", MIB), ("10pct", size / 10), ("50pct", size / 2)];
    let outboards = Outboards::open(work.join("outboards"), 1 << 40).unwrap();
    let (a, b) = (sender(1).await, sender(2).await);

    // Without reuse, each one goes whole: the control.
    let control = receiver(&work.join("control"), false).await;
    line(
        round,
        "full",
        mib,
        give(&a, &control, &v1, "v1", Some(&outboards)).await,
    );
    for (name, len) in edits {
        let new = write(name, &edited(&old, len));
        let took = give(&a, &control, &new, name, Some(&outboards)).await;
        line(round, &format!("full-{name}"), mib, took);
    }
    control.serving.abort();
    control.node.close().await;
    std::fs::remove_dir_all(work.join("control")).unwrap();

    let to = receiver(&work.join("reuse"), true).await;
    line(
        round,
        "first",
        mib,
        give(&a, &to, &v1, "v1", Some(&outboards)).await,
    );
    let same = give(&a, &to, &v1, "v1-again", Some(&outboards)).await;
    line(round, "same", mib, same);
    // Without its digest a file can only go whole, so the copy is proved in mode 0.
    line(
        round,
        "same-mode0",
        mib,
        give(&a, &to, &v1, "v1-mode0", None).await,
    );
    // A patch at byte 0 used to need a separate look at each tree level.
    let mut changed = old.clone();
    changed[0] ^= 1;
    let early = write("early", &changed);
    drop(changed);
    line(
        round,
        "edit-start",
        mib,
        give(&a, &to, &early, "early", Some(&outboards)).await,
    );
    for (name, _) in edits {
        let new = files.join(name);
        line(
            round,
            &format!("edit-{name}"),
            mib,
            give(&a, &to, &new, name, Some(&outboards)).await,
        );
    }
    // Unrelated bytes at the same path: the copy differs everywhere.
    let unrelated = write("unrelated", &noise(size, 2));
    line(
        round,
        "unrelated",
        mib,
        give(&a, &to, &unrelated, "unrelated", Some(&outboards)).await,
    );
    // Another peer: the copy of `a` here is not its to reuse.

    line(
        round,
        "other-peer",
        mib,
        give(&b, &to, &v1, "v1", Some(&outboards)).await,
    );
    to.serving.abort();
    to.node.close().await;
    a.close().await;
    b.close().await;
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    // `cargo test` passes no `--bench`: a short run that checks the files arrive.
    let bench = args.iter().any(|a| a == "--bench");
    // As `ttfb`: nextest lists nothing here, and a named test that is not this one skips it.
    let named = args.iter().skip(1).find(|a| !a.starts_with('-'));
    let other = !bench && named.is_some_and(|name| !"reuse".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let mib = arg(&args, "--mib").unwrap_or(if bench { 256 } else { 4 });
    let rounds = arg(&args, "--rounds").unwrap_or(if bench { 3 } else { 1 });
    for n in 0..rounds {
        let work = tempfile::tempdir().unwrap();
        round(work.path(), n, mib).await;
    }
}
