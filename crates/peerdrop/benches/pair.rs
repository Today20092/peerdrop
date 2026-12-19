//! Where pairing two fresh peers spends its time (v2 §11.3), from the moment
//! a person asks for an invitation until both peers trust each other. Both
//! peers run in this process, so one monotonic clock times every phase, and
//! no person's time is in any of them: the host says yes at once.
//!
//! ```text
//! cargo bench -p peerdrop --bench pair -- --trials 30
//! ```
//!
//! `docs/benchmarks/pair.md` explains every number and holds the results.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::token::Secret;
use peerdrop::v2::capability::X_PAKE_PAIR;
use peerdrop::v2::{PairAs, PairBy, PairRequest, PairedPeer, Persistent};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{Accepted, Host, Incoming, Node, NodeOptions, ReceiveReport};
use serde::Serialize;

/// A trial that has not ended by then counts as a timeout.
const TRIAL: Duration = Duration::from_secs(30);
/// How long an invitation works.
const INVITE: Duration = Duration::from_secs(600);

/// An app whose person says yes to who proves the invitation's secret, or
/// knows its code.
struct App {
    state: Arc<State>,
    by: Mutex<Option<PairBy>>,
    secret: Mutex<Option<Secret>>,
    /// The moment this side trusted the other.
    knows: Mutex<Option<Instant>>,
    home: tempfile::TempDir,
}

impl App {
    fn new() -> Arc<Self> {
        let home = tempfile::tempdir().unwrap();
        Arc::new(Self {
            state: Arc::new(State::new(Files::open(home.path().join("state")).unwrap())),
            by: Mutex::default(),
            secret: Mutex::default(),
            knows: Mutex::default(),
            home,
        })
    }

    /// Waits until the password of the code in `slot` is made and kept. A
    /// code comes back before that, and the work that is left would run into
    /// the next trial, which no person starts a few milliseconds later.
    async fn made(&self, slot: u16) {
        let record = self
            .home
            .path()
            .join("state")
            .join(format!("code-{slot}.json"));
        for _ in 0..5_000 {
            let kept = std::fs::read_to_string(&record).unwrap_or_default();
            if kept.contains("\"password\":\"") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("the password of a code was never made");
    }

    fn shown() -> Profile {
        Profile {
            app: "pair".into(),
            device_name: "bench".into(),
            ..Profile::default()
        }
    }
}

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }
    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }
    fn incoming(&self, _: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }
    fn connected(&self, _: Persistent) {}
    fn received(&self, _: ReceiveReport) {}
    fn pairing(&self) -> Option<PairBy> {
        *self.by.lock().unwrap()
    }
    fn pair(&self, request: PairRequest) -> BoxFuture<Result<(Profile, PairAs), DeclineReason>> {
        let secret = self.secret.lock().unwrap();
        let proved = match (request.number, request.link_proof, secret.as_ref()) {
            (Some(_), _, _) => true,
            (None, Some(proof), Some(secret)) => proof.proves(secret),
            _ => false,
        };
        Box::pin(async move {
            if proved {
                Ok((App::shown(), PairAs::default()))
            } else {
                Err(DeclineReason::Unauthorized)
            }
        })
    }
    fn paired(&self, _: PairedPeer) {
        *self.knows.lock().unwrap() = Some(Instant::now());
    }
}

struct Device {
    node: Node,
    app: Arc<App>,
    serving: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn start() -> Self {
        let app = App::new();
        let node = Node::start(NodeOptions::default()).await.unwrap();
        let (serving, served) = (node.clone(), app.clone());
        let serving = tokio::spawn(async move { serving.serve(served).await });
        Self { node, app, serving }
    }

    async fn stop(self) {
        self.serving.abort();
        self.node.close().await;
    }
}

/// How the guest got the invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum By {
    /// It scanned or opened a link that holds a secret. No code is made.
    Link,
    /// As `Link`, by an app that makes a code beside every link, in case the
    /// guest would rather type one.
    Both,
    /// It typed the code.
    Code,
}

impl By {
    fn name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Both => "both",
            Self::Code => "code",
        }
    }
}

/// One trial. Only numbers and words: no ids, addresses, links or codes.
#[derive(Debug, Clone, Serialize)]
struct Sample {
    by: By,
    outcome: &'static str,
    /// Until the host holds what it shows: the link, and the code if it
    /// makes one.
    invite_us: Option<u64>,
    /// Until the guest reached the host and both said hello; by code, until
    /// it proved the code as well.
    open_us: Option<u64>,
    /// Until the guest trusts the host, which its person's yes follows at once.
    confirm_us: Option<u64>,
    /// From the request for an invitation until both trust each other.
    total_us: Option<u64>,
}

async fn trial(by: By) -> Sample {
    let (host, guest) = (Device::start().await, Device::start().await);
    let mut sample = Sample {
        by,
        outcome: "failed",
        invite_us: None,
        open_us: None,
        confirm_us: None,
        total_us: None,
    };
    let pairing = async {
        let us = |from: Instant| Some(from.elapsed().as_micros() as u64);
        let start = Instant::now();
        let secret = Secret::generate();
        let code = if by == By::Link {
            None
        } else {
            let state = host.app.state.clone();
            // As an app does it: making a code's password blocks.
            let opened = tokio::task::spawn_blocking(move || {
                state.close_codes(X_PAKE_PAIR).unwrap();
                state.open_code(X_PAKE_PAIR, INVITE, &HashSet::new())
            });
            Some(opened.await.unwrap().unwrap())
        };
        let typed = by == By::Code;
        // A code that is typed waited for its password already.
        let unused = code.as_ref().filter(|_| !typed);
        let slot = unused.map(peerdrop::v2::Code::slot);
        *host.app.by.lock().unwrap() = Some(if typed { PairBy::Code } else { PairBy::Qr });
        *host.app.secret.lock().unwrap() = Some(secret.clone());
        let link = host.node.link(Mode::Push, (!typed).then_some(secret)).await;
        sample.invite_us = us(start);

        let at = Instant::now();
        let code = code.filter(|_| typed);
        let state = &guest.app.state;
        let pairing = guest.node.pair(&link, TRIAL, state, code.as_ref()).await?;
        sample.open_us = us(at);

        let at = Instant::now();
        let shown = App::shown();
        pairing.confirm(state, &shown, PairAs::default()).await?;
        sample.confirm_us = us(at);
        while host.app.knows.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
        sample.total_us = us(start);
        if let Some(slot) = slot {
            host.app.made(slot).await;
        }
        Ok::<_, peerdrop::Error>(())
    };
    sample.outcome = match tokio::time::timeout(TRIAL, pairing).await {
        Err(_) => "timeout",
        Ok(Err(_)) => "failed",
        Ok(Ok(())) => "ok",
    };
    let trusts = |device: &Device, other: &Device| {
        let paired = device.app.state.paired(&other.node.id());
        paired.unwrap().is_some()
    };
    if sample.outcome == "ok" && !(trusts(&host, &guest) && trusts(&guest, &host)) {
        sample.outcome = "failed";
    }
    guest.stop().await;
    host.stop().await;
    sample
}

/// Nearest rank: the smallest value with at least `p` of them at or below it.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.max(1) - 1]
}

#[derive(Serialize)]
struct Summary {
    by: By,
    trials: usize,
    ok: usize,
    invite_median_us: Option<u64>,
    open_median_us: Option<u64>,
    confirm_median_us: Option<u64>,
    total_median_us: Option<u64>,
    total_p95_us: Option<u64>,
}

fn summary(by: By, samples: &[Sample]) -> Summary {
    let at = |of: fn(&Sample) -> Option<u64>, p: f64| {
        let mut all: Vec<_> = samples.iter().filter_map(of).collect();
        all.sort_unstable();
        (!all.is_empty()).then(|| percentile(&all, p))
    };
    Summary {
        by,
        trials: samples.len(),
        ok: samples.iter().filter(|s| s.outcome == "ok").count(),
        invite_median_us: at(|s| s.invite_us, 0.5),
        open_median_us: at(|s| s.open_us, 0.5),
        confirm_median_us: at(|s| s.confirm_us, 0.5),
        total_median_us: at(|s| s.total_us, 0.5),
        total_p95_us: at(|s| s.total_us, 0.95),
    }
}

/// The most memory this process held so far, where the system says.
fn peak_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn ms(us: Option<u64>) -> String {
    us.map_or("–".into(), |us| format!("{:.1}", us as f64 / 1000.0))
}

/// The short run of `cargo test`: each way pairs, and its phases are there.
async fn check() {
    for by in [By::Link, By::Code] {
        let sample = trial(by).await;
        assert_eq!(sample.outcome, "ok", "{sample:?}");
        let phases = [sample.invite_us, sample.open_us, sample.confirm_us];
        let sum: u64 = phases.into_iter().map(Option::unwrap).sum();
        assert!(sum <= sample.total_us.unwrap(), "{sample:?}");
    }
    println!("Two fresh peers pair by link and by code.");
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `cargo bench` says so. `cargo test` does not, and may name one test.
    let full = args.iter().any(|a| a == "--bench");
    let named = args.iter().find(|a| !a.starts_with('-'));
    let other = !full && named.is_some_and(|name| !"pair".contains(name.as_str()));
    if other || args.iter().any(|a| a == "--list") {
        return;
    }
    if !full {
        return check().await;
    }
    let value = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    };
    let trials: usize = value("--trials").map_or(30, |n| n.parse().unwrap());
    // One way alone shows what it holds in memory.
    let ways = match value("--by").as_deref() {
        None => vec![By::Link, By::Both, By::Code],
        Some("link") => vec![By::Link],
        Some("both") => vec![By::Both],
        Some("code") => vec![By::Code],
        Some(other) => panic!("--by link, both or code, not {other}"),
    };
    let mut report = Vec::new();
    println!(
        "| Invitation | Paired | Invitation | Reach and hello | Trust | Whole, median | Whole, p95 |"
    );
    println!("| --- | --- | ---: | ---: | ---: | ---: | ---: |");
    for by in ways {
        // The first of a process loads what the others find loaded.
        let _ = trial(by).await;
        let mut samples = Vec::new();
        for _ in 0..trials {
            samples.push(trial(by).await);
        }
        let all = summary(by, &samples);
        println!(
            "| {} | {} of {} | {} ms | {} ms | {} ms | {} ms | {} ms |",
            by.name(),
            all.ok,
            all.trials,
            ms(all.invite_median_us),
            ms(all.open_median_us),
            ms(all.confirm_median_us),
            ms(all.total_median_us),
            ms(all.total_p95_us),
        );
        report.push(serde_json::json!({ "summary": all, "samples": samples }));
    }
    if let Some(kb) = peak_kb() {
        println!("\nMost memory held: {} MiB.", kb / 1024);
    }
    if let Some(out) = value("--out") {
        let report = serde_json::json!({
            // Both peers are in this process: the packets never leave the machine.
            "network": "loopback",
            "build": if cfg!(debug_assertions) { "debug" } else { "optimised" },
            "system": std::env::consts::OS,
            "peak_kb": peak_kb(),
            "ways": report,
        });
        std::fs::write(out, serde_json::to_string_pretty(&report).unwrap() + "\n").unwrap();
    }
}
