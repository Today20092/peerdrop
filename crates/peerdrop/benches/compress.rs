//! `x-compress-zstd` (#37): one v2 transfer of one file over loopback, with
//! compression off and on, for a file that shrinks (log text) and one that
//! does not (noise, as a photo or a zip is). Per run: time, bytes on the
//! wire, processor time and memory of both peers, which share this process.
//!
//! ```text
//! cargo bench -p peerdrop --bench compress -- [--mib 256] [--rounds 3] [--rate MB/s]
//! ```
//!
//! `--rate` paces the sender with `SendOptions::max_rate`, which stands in for
//! a slow link: it limits bytes on the wire, not the delay of a real one.
//! Loopback on one PC: never a claim about a real network (#34).
//! `docs/benchmarks/compression.md` holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::wire::{DeclineReason, Item, ItemKind, Profile};
use peerdrop::{
    Accepted, Cancel, Events, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, Outgoing,
    ReceiveReport, SendOptions, Source, SourceReader,
};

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
            app: "compress".into(),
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

/// Log lines of a few words each, picked by a fixed generator: they pack to
/// about a quarter, as logs and source code do, not to nothing.
fn text(len: usize) -> Vec<u8> {
    const WORDS: [&str; 32] = [
        "peer",
        "stream",
        "accepted",
        "offer",
        "range",
        "digest",
        "saved",
        "item",
        "folder",
        "relay",
        "direct",
        "path",
        "token",
        "session",
        "bytes",
        "window",
        "connection",
        "pause",
        "resume",
        "cancel",
        "complete",
        "header",
        "frame",
        "limit",
        "error",
        "retry",
        "local",
        "remote",
        "fetch",
        "share",
        "proof",
        "delivery",
    ];
    let mut out = Vec::with_capacity(len + 200);
    let (mut seed, mut line) = (0x9E37_79B9_7F4A_7C15_u64, 0u64);
    while out.len() < len {
        line += 1;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let level = ["INFO", "DEBUG", "WARN"][(next() % 3) as usize];
        let at = 1_700_000_000_000 + line * 37 + next() % 37;
        out.extend_from_slice(format!("{at} {level} peerdrop:").as_bytes());
        for _ in 0..(4 + next() % 6) {
            out.push(b' ');
            out.extend_from_slice(WORDS[(next() % 32) as usize].as_bytes());
        }
        out.extend_from_slice(
            format!(" id={:08x} n={}\n", next() as u32, next() % 100_000).as_bytes(),
        );
    }
    out.truncate(len);
    out
}

fn noise(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    bytes
}

/// Bytes in memory now: the working set, which counts what zstd's C code holds too.
#[cfg(windows)]
fn ram() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: every bit pattern is a valid PROCESS_MEMORY_COUNTERS.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&counters) as u32;
    // SAFETY: `counters` is writable and `size` is its size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    assert!(ok != 0, "no memory information");
    counters.WorkingSetSize as u64
}

#[cfg(not(windows))]
fn ram() -> u64 {
    0
}

/// The processor time that this process has used, in seconds.
#[cfg(windows)]
fn cpu_time() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: all four are writable.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) };
    assert!(ok != 0, "no process times");
    let seconds = |t: &FILETIME| {
        let ticks = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        ticks as f64 / 1e7
    };
    seconds(kernel) + seconds(user)
}

#[cfg(not(windows))]
fn cpu_time() -> f64 {
    0.0
}

struct Run {
    took: Duration,
    wire: u64,
    cpu: f64,
    /// The most the working set grew while it ran.
    ram: u64,
}

/// Sends `file` from one node to another, both with `compress`.
async fn run(home: &Path, file: &Path, compress: bool, rate: Option<NonZeroU64>) -> Run {
    let host = Arc::new(Takes {
        state: Arc::new(State::new(Files::open(home.join("state")).unwrap())),
        inbox: home.join("inbox"),
    });
    let options = NodeOptions {
        compress,
        ..NodeOptions::default()
    };
    let receiver = Node::start(options.clone()).await.unwrap();
    let serving = tokio::spawn({
        let receiver = receiver.clone();
        async move { receiver.serve(host).await }
    });
    let sender = Node::start(options).await.unwrap();
    let link = receiver.link(Mode::Push, None).await;
    let size = std::fs::metadata(file).unwrap().len();
    let source = file.to_path_buf();
    let item = Item {
        id: "1".into(),
        kind: ItemKind::File,
        path: file.file_name().map(|n| n.to_string_lossy().into_owned()),
        size: Some(size),
        ..Item::default()
    };
    let outgoing = Outgoing {
        item,
        source: Some(Source::new(move || {
            let source = source.clone();
            Box::pin(async move {
                let reader: SourceReader = Box::pin(tokio::fs::File::open(source).await?);
                Ok(reader)
            })
        })),
    };
    let session = sender
        .connect_v2(&link, Duration::from_secs(30), None)
        .await
        .unwrap();
    let options = SendOptions {
        max_rate: rate,
        ..SendOptions::default()
    };
    let (base, peak, stop) = (
        ram(),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let watch = std::thread::spawn({
        let (peak, stop) = (peak.clone(), stop.clone());
        move || {
            while !stop.load(Relaxed) {
                peak.fetch_max(ram(), Relaxed);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let (start, worked) = (Instant::now(), cpu_time());
    let report = session.send(vec![outgoing], None, options).await.unwrap();
    let (took, cpu) = (start.elapsed(), cpu_time() - worked);
    stop.store(true, Relaxed);
    watch.join().unwrap();
    assert!(report.arrived());
    let socket = &sender.endpoint().metrics().socket;
    let wire = socket.send_ipv4.get() + socket.send_ipv6.get();
    sender.close().await;
    serving.abort();
    receiver.close().await;
    let name = file.file_name().unwrap();
    let got = std::fs::read(home.join("inbox").join(name)).unwrap();
    assert!(got == std::fs::read(file).unwrap(), "the file differs");
    Run {
        took,
        wire,
        cpu,
        ram: peak.load(Relaxed).saturating_sub(base),
    }
}

fn arg(args: &[String], name: &str) -> Option<u64> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1)?.parse().ok()
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    // `cargo test` passes no `--bench`: a short run that checks the files arrive.
    let bench = args.iter().any(|a| a == "--bench");
    let named = args.iter().skip(1).find(|a| !a.starts_with('-'));
    let other = !bench && named.is_some_and(|name| !"compress".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    let mib = arg(&args, "--mib").unwrap_or(if bench { 256 } else { 4 });
    let rounds = arg(&args, "--rounds").unwrap_or(if bench { 3 } else { 1 });
    let rate = arg(&args, "--rate").and_then(|mb| NonZeroU64::new(mb * 1_000_000));
    let len = (mib << 20) as usize;
    let work = tempfile::tempdir().unwrap();
    let files = [("log.txt", text(len)), ("noise.bin", noise(len))];
    for (name, bytes) in &files {
        std::fs::write(work.path().join(name), bytes).unwrap();
    }
    for round in 0..rounds {
        for (name, _) in &files {
            // Off and on in turn, so a slow moment of the PC hits both alike.
            for compress in [false, true] {
                let home = work.path().join(format!("{round}-{name}-{compress}"));
                let file = work.path().join(name);
                let run = run(&home, &file, compress, rate).await;
                let mb_s = len as f64 / 1e6 / run.took.as_secs_f64();
                println!(
                    "{{\"round\":{round},\"file\":\"{name}\",\"compress\":{compress},\"mib\":{mib},\"rate_mb_s\":{},\"ms\":{},\"mb_s\":{mb_s:.0},\"wire_bytes\":{},\"cpu_s\":{:.2},\"ram_mib\":{}}}",
                    rate.map_or(0, |r| r.get() / 1_000_000),
                    run.took.as_millis(),
                    run.wire,
                    run.cpu,
                    run.ram >> 20,
                );
                std::fs::remove_dir_all(&home).unwrap();
            }
        }
    }
}
