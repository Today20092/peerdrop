//! `peerdrop send` leaves a connection in the middle of a file, because its
//! relay died. That counts as a lost connection, and the next attempt goes on
//! over the other relay, from what arrived.

#![cfg(debug_assertions)]
#![allow(clippy::unwrap_used)]

#[path = "../../peerdrop/tests/common/door.rs"]
mod door;
#[path = "../../peerdrop/tests/common/private.rs"]
mod servers;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use door::{Relay, Way};
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::RoutePolicy;
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Canceller, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, Private,
    ReceiveReport,
};
use serde_json::Value;

const MIB: u64 = 1024 * 1024;
const SOON: Duration = Duration::from_secs(60);

/// Puts every file in a folder.
struct Inbox {
    state: Arc<State>,
    folder: PathBuf,
    first: OnceLock<ReceiveReport>,
}

impl Host for Inbox {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.folder, FolderOptions::default()).unwrap();
        let destination = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok(Accepted::new(destination, Canceller::default().token())) })
    }

    fn received(&self, report: ReceiveReport) {
        let _ = self.first.set(report);
    }
}

/// The largest part of a file in `folder`. Windows keeps an old size in the
/// folder itself, so it asks the file.
fn kept(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let sizes = entries.map(|e| match std::fs::metadata(e.path()) {
        Ok(found) if found.is_file() => found.len(),
        _ => kept(&e.path()),
    });
    sizes.max().unwrap_or(0)
}

struct Sent {
    reply: Value,
    /// What the command said meanwhile.
    said: String,
    /// Why the receiver's first attempt ended.
    first_end: String,
    kept: u64,
}

/// Sends a file with the command. Once a part came, it hears nothing more over
/// its relay. The receiver does, also that the command leaves.
async fn send(attempts: &str) -> Sent {
    // SAFETY: each test here sets the same value, before it starts anything.
    unsafe { std::env::set_var("PEERDROP_TEST_LOOPBACK", "relays") };
    for mib in [4, 16, 64] {
        if let Some(sent) = try_send(attempts, mib).await {
            return sent;
        }
    }
    panic!("every file arrived before the relay cut");
}

/// Try a larger file only if this one arrived before the cut.
async fn try_send(attempts: &str, mib: u64) -> Option<Sent> {
    let first = Relay::start(Way::Late(Duration::from_millis(20))).await;
    let other = Relay::start(Way::Closed).await;
    let certificates = [&first, &other].map(|r| r.servers.certificate.as_str());
    let node = Node::start(NodeOptions {
        internet: true,
        route_policy: RoutePolicy::PrivateOnly,
        private: Private {
            relays: vec![first.url.clone(), other.url.clone()],
            authorities: certificates.concat().into_bytes(),
            ..Private::default()
        },
        ..NodeOptions::default()
    })
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let host = Arc::new(Inbox {
        state: Arc::new(State::new(Files::open(at("state")).unwrap())),
        folder: at("inbox"),
        first: OnceLock::new(),
    });
    // A stranger without a token would wait 6 s for a local path (§9.1).
    let token = Token::new(Grant::Push(".".into()), Policy::AutoAccept);
    host.state.issue(&token).unwrap();
    let mut link = loop {
        let link = node.link(Mode::Push, Some(token.secret.clone())).await;
        if link.relays.first() == Some(&first.url) {
            break link;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    other.set(Way::Open);
    // Only a receiver with relays of volunteers names a second one itself.
    link.relays.push(other.url.clone());
    let serving = tokio::spawn({
        let (node, host) = (node.clone(), host.clone());
        async move { node.serve(host).await }
    });

    // Xorshift, which no compression makes smaller.
    let mut noise = 1u64;
    let mut next = || {
        noise ^= noise << 13;
        noise ^= noise >> 7;
        noise ^= noise << 17;
        noise as u8
    };
    let content: Vec<u8> = (0..mib * MIB).map(|_| next()).collect();
    std::fs::write(at("big"), &content).unwrap();
    std::fs::write(at("peer.link"), peerdrop::v2::link::expose(&link)).unwrap();
    std::fs::write(at("ca.pem"), certificates.concat()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_peerdrop"));
    command
        .args(["send", "big", "--to", "peer.link", "--id", "big"])
        .args(["--max-rate", "1M", "--attempts", attempts, "--ca", "ca.pem"])
        .args(["--relay", &other.url, "--relay", &first.url])
        .args(["--route-policy", "private_only"])
        .current_dir(dir.path())
        .env("PEERDROP_HOME", at("home"));
    let before = first.calls.load(Ordering::Relaxed);
    let sending = tokio::task::spawn_blocking(move || command.output().unwrap());
    let begun = Instant::now();
    while kept(&host.folder) < MIB && !sending.is_finished() {
        assert!(begun.elapsed() < SOON, "no part came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The other relay is the faster one, so a new measurement leads there.
    let url = other.url.parse::<iroh::RelayUrl>().unwrap();
    let config = Arc::new(url.clone().into());
    node.endpoint().insert_relay(url, config).await;
    while !sending.is_finished()
        && node.link(Mode::Push, None).await.relays.first() != Some(&other.url)
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Not by size: the unfinished file can have all of it from the start.
    let late = sending.is_finished() || at("inbox/big").exists();
    let cut = Instant::now();
    if !late {
        first.set(Way::LaterDeaf(before));
    }
    let output = sending.await.unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The last bytes can be on disk before the file gets its final name.
    let report = host.first.get();
    if late || report.is_some_and(ReceiveReport::arrived) {
        serving.abort();
        if !late && attempts == "1" && reply["ok"] == false {
            assert_eq!(reply["reason"], "unconfirmed", "{reply}");
        } else {
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(reply["state"], "arrived", "{reply}");
        }
        println!("{mib} MiB arrived on the first attempt");
        return None;
    }
    println!("ended {:?} after the cut", cut.elapsed());
    if reply["ok"] == true {
        assert_eq!(reply["state"], "arrived", "{reply}");
        assert!(reply["resumed_bytes"].as_u64() > Some(0), "{reply}");
        assert_eq!(reply["path"]["relay"], other.url, "{reply}");
        assert!(std::fs::read(at("inbox/big")).unwrap() == content);
    }
    Some(Sent {
        reply,
        said: String::from_utf8(output.stderr).unwrap(),
        first_end: report.map(|r| format!("{:?}", r.error)).unwrap_or_default(),
        kept: kept(&host.folder),
    })
}

/// `serve` with a relay whose address holds a password: no link, line or error
/// shows it, and the owner hears why the relay is missing.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_reads_the_password_in_the_address_of_a_relay() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;

    let relay = Relay::start(Way::Open).await;
    let url = relay.url.replace("https://", "https://me:made-up@");
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("ca.pem"), &relay.servers.certificate).unwrap();
    std::fs::write(at("a.txt"), "hello").unwrap();
    let peerdrop = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_peerdrop"));
        command
            .args(args)
            .current_dir(dir.path())
            .env("PEERDROP_TEST_LOOPBACK", "relays")
            .env("PEERDROP_HOME", at("home"));
        command
    };
    let own = ["--route-policy", "private_only", "--ca", "ca.pem"];
    let own = [&own[..], &["--relay", &url]].concat();
    let mut serve = peerdrop(&[&["serve"], &own[..]].concat());
    serve.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut serve = Serving(serve.spawn().unwrap());
    let mut ready = String::new();
    let mut lines = BufReader::new(serve.0.stdout.take().unwrap());
    lines.read_line(&mut ready).unwrap();
    assert!(ready.contains("\"ready\""), "serve did not report ready");
    let text = |output: std::process::Output| {
        let out = String::from_utf8(output.stdout).unwrap();
        (out, String::from_utf8(output.stderr).unwrap())
    };
    let token = |file, protocol| {
        let args = ["token", "create", "--share", "a.txt", "--link-file", file];
        let args = [&args[..], &["--protocol", protocol]].concat();
        text(peerdrop(&args).output().unwrap())
    };
    let made = [token("1.link", "1"), token("2.link", "2")];
    let (doctor, noted) = text(
        peerdrop(&[&["doctor"], &own[..]].concat())
            .output()
            .unwrap(),
    );
    let mut errors = serve.0.stderr.take().unwrap();
    drop(serve);
    let mut said = String::new();
    errors.read_to_string(&mut said).unwrap();

    assert!(relay.calls.load(Ordering::Relaxed) > 0, "it is in use");
    assert!(doctor.contains("\"relay_answers\":true"));
    let why = "a relay was left out of the link";
    for notes in [&said, &made[0].1, &made[1].1] {
        assert_eq!(notes.matches(why).count(), 1);
        assert!(notes.contains("another relay or a direct connection"));
    }
    for line in [&ready, &made[0].0, &made[1].0] {
        let reply: Value = serde_json::from_str(line).unwrap();
        assert_eq!(reply["warnings"][0]["reason"], "relay_left_out");
    }
    for name in ["1.link", "2.link"] {
        let link = std::fs::read_to_string(at(name)).unwrap();
        assert!(!link.contains("made-up"), "private relay in {name}");
    }
    let shown = [&ready, &said, &doctor, &noted].into_iter();
    for text in shown.chain(made.iter().flat_map(|(out, err)| [out, err])) {
        assert!(!text.contains("made-up"), "private relay in command output");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_goes_on_over_the_other_relay() {
    let sent = send("3").await;
    assert_eq!(sent.reply["ok"], true, "{}", sent.reply);
    assert!(sent.said.contains("attempt 2 follows"), "{}", sent.said);
    assert!(!sent.said.contains("attempt 3 follows"), "{}", sent.said);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_attempt_ends_with_a_lost_connection_that_can_be_retried() {
    let sent = send("1").await;
    assert_eq!(sent.reply["reason"], "connection_lost", "{}", sent.reply);
    assert_eq!(sent.reply["next"][0], "peerdrop retry big");
    assert!(sent.kept >= MIB);
    // It heard that the command left, and did not time out.
    let heard = "connection lost: closed";
    assert!(sent.first_end.contains(heard), "{}", sent.first_end);
}

struct Serving(std::process::Child);

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A helper at home starts before its network after a power cut. Links made
/// later need the relay that it found since.
#[tokio::test(flavor = "multi_thread")]
async fn a_serve_that_started_before_its_relay_saves_it_later() {
    let relay = Relay::start(Way::Closed).await;
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("ca.pem"), &relay.servers.certificate).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_peerdrop"));
    command
        .args(["serve", "--inbox", "inbox", "--ca", "ca.pem"])
        .args(["--relay", &relay.url, "--route-policy", "private_only"])
        .current_dir(dir.path())
        .env("PEERDROP_TEST_LOOPBACK", "relays")
        .env("PEERDROP_HOME", at("home"))
        .stdout(std::process::Stdio::null());
    let _serving = Serving(command.spawn().unwrap());
    let saved = || {
        let text = std::fs::read(at("home/serving.json")).ok()?;
        serde_json::from_slice::<Value>(&text).ok()
    };
    let begun = Instant::now();
    while saved().is_none() {
        assert!(begun.elapsed() < SOON, "it did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(saved().unwrap()["relays"], serde_json::json!([]));
    relay.set(Way::Open);
    let opened = Instant::now();
    while saved().unwrap()["relays"][0] != relay.url {
        let calls = relay.calls.load(Ordering::Relaxed);
        assert!(
            opened.elapsed() < SOON,
            "{calls} calls, {}",
            saved().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
