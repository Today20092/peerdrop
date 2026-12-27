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

use std::collections::BTreeSet;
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
    inbox: PathBuf,
}

impl Receiver {
    fn files(&self) -> BTreeSet<PathBuf> {
        std::fs::read_dir(&self.inbox)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .collect()
    }
}

async fn receiver(home: &Path, reuse: bool) -> Receiver {
    let inbox = home.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let host = Arc::new(Takes {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        inbox: inbox.clone(),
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
        inbox,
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

/// Measure both peers' UDP and the time from dial to receipt. Exclude preparation
/// and the independent check that exactly one new file has the right bytes.
async fn give(
    from: &Node,
    to: &Receiver,
    contents: &[u8],
    case: &str,
    outboards: Option<&Outboards>,
    round: usize,
) {
    let named = to.inbox.with_file_name("file.bin");
    std::fs::write(&named, contents).unwrap();
    let mut items = v2::from_paths(&[named]).unwrap().items;
    if let Some(outboards) = outboards {
        assert!(outboards.digest(&mut items[0]).await.unwrap());
    }
    let previous = to.files();
    let before = sent(from) + sent(&to.node);
    let start = Instant::now();
    let session = from
        .connect_v2(&to.link, Duration::from_secs(30), None)
        .await
        .unwrap();
    let options = SendOptions {
        delivery_id: Some(case.into()),
        ..SendOptions::default()
    };
    let report = session.send(items, None, options).await.unwrap();
    let took = start.elapsed();
    let sent = sent(from) + sent(&to.node) - before;
    assert!(report.arrived(), "{report:?}");
    let files = to.files();
    assert_eq!(files.len(), previous.len() + 1, "{case}");
    let mut added = files.difference(&previous);
    let mut hash = blake3::Hasher::new();
    hash.update_reader(std::fs::File::open(added.next().unwrap()).unwrap())
        .unwrap();
    assert!(added.next().is_none(), "{case}");
    assert_eq!(hash.finalize(), blake3::hash(contents), "{case}");
    println!(
        "{}",
        serde_json::json!({
            "round": round, "case": case, "file_mib": contents.len() / MIB,
            "file_bytes": contents.len(), "udp_sent_bytes": sent, "ms": took.as_millis(),
        })
    );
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

async fn round(work: &Path, round: usize, mib: usize) {
    let size = mib * MIB;
    let old = noise(size, 1);
    let outboards = Outboards::open(work.join("outboards"), 1 << 40).unwrap();
    let (a, b) = (sender(1).await, sender(2).await);
    let control = receiver(&work.join("control"), false).await;
    let to = receiver(&work.join("reuse"), true).await;

    // Each receiver keeps the original under file.bin. Later copies get new names.
    let both = async |full: &str, reuse: &str, data: &[u8]| {
        let mut pair = [(&control, full), (&to, reuse)];
        if round % 2 == 1 {
            pair.reverse();
        }
        for (receiver, case) in pair {
            give(&a, receiver, data, case, Some(&outboards), round).await;
        }
    };
    both("full", "first", &old).await;
    both("full-same", "same", &old).await;
    give(&a, &to, &old, "same-mode0", None, round).await;
    // One byte at the start changes either one group or the alignment of every group.
    {
        let mut changed = old.clone();
        changed[0] ^= 1;
        both("full-start", "edit-start", &changed).await;
        changed[0] = old[0];
        changed.insert(0, 1);
        both("full-insert", "insert-start", &changed).await;
    }
    for (name, len) in [("1mib", MIB), ("10pct", size / 10), ("50pct", size / 2)] {
        both(
            &format!("full-{name}"),
            &format!("edit-{name}"),
            &edited(&old, len),
        )
        .await;
    }
    both("full-unrelated", "unrelated", &noise(size, 2)).await;
    // A different sender gets no benefit from the first one's copy.
    give(&b, &to, &old, "other-peer", Some(&outboards), round).await;
    control.serving.abort();
    control.node.close().await;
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
    assert!(mib > 0 && rounds > 0, "need positive --mib and --rounds");
    for n in 0..rounds {
        let work = tempfile::tempdir().unwrap();
        round(work.path(), n, mib).await;
    }
}
