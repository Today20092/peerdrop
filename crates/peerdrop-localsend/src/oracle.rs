//! What the receiver promises to any sender, checked against a simple model
//! over random histories of offers, uploads and cancels, also hostile ones.
//!
//! The laws:
//!
//! 1. One transfer runs at a time. Another good offer gets 409.
//! 2. An offer gives a token for each of its files. One without files, with a
//!    name that is not safe, or with a name twice gets 400.
//! 3. An upload gets 200 only from the address of the offer, with its session
//!    and token, once, and with exactly the size and digest offered. A wrong
//!    size gets 400 and a wrong digest 422, and neither may be tried again.
//! 4. Only the address that made the offer cancels it, and only by its name.
//! 5. The folder holds the bytes of every upload that got 200, and no others.
//!    What was there before stays, and nothing is written outside of it.
//! 6. Each accepted offer ends in one report, which names the same files.
//!
//! Not checked here: PINs, a no, silence, connections that break and two
//! requests at the same moment. `tests/loopback.rs` has those.
//!
//! `ORACLE_SEED=N` runs one history again.
#![allow(clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use data_encoding::HEXLOWER;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use n0_future::boxed::BoxFuture;
use peerdrop::wire::{DeclineReason, DeviceKind};
use peerdrop::{Accepted, Cancel, Canceller, Folder, FolderOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::wire::API;
use crate::{Host, Identity, LocalSend, Offer, Profile, ReceiveReport, Seen};

const HISTORIES: u64 = 60;
const STEPS: usize = 25;
/// Where the two senders are. macOS has only the first of these addresses.
const FROM: [Ipv4Addr; 2] = [
    Ipv4Addr::LOCALHOST,
    Ipv4Addr::new(127, 0, 0, if cfg!(target_os = "macos") { 1 } else { 2 }),
];

struct Yes(Folder, mpsc::UnboundedSender<ReceiveReport>);

impl Host for Yes {
    fn profile(&self) -> Profile {
        Profile {
            alias: "there".into(),
            model: None,
            kind: DeviceKind::Cli,
        }
    }
    fn interfaces(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    fn seen(&self, _: Seen) {}
    fn incoming(&self, offer: Offer, _: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let to = self.0.delivery(&offer.sender.peer.fingerprint, &offer.id);
        Box::pin(async move { Ok(Accepted::new(Box::new(to), Cancel::never())) })
    }
    fn finished(&self, _: String, report: ReceiveReport) {
        let _ = self.1.send(report);
    }
}

/// Small numbers that are the same for one seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.roll(of.len())]
    }

    /// `right`, and now and then something else.
    fn mostly(&mut self, right: &str) -> (String, bool) {
        match self.roll(8) {
            0 => ("wrong".to_owned(), false),
            _ => (right.to_owned(), true),
        }
    }
}

const SAFE: [&str; 6] = [
    "a.txt",
    "A.TXT",
    "trip/b.bin",
    "trip/größe & más.txt",
    "mine.txt",
    "c",
];
const UNSAFE: [&str; 8] = [
    "",
    "../out.txt",
    "trip/../../out.txt",
    "..\\out.txt",
    "/out.txt",
    "C:\\out.txt",
    "trip//d",
    "nul\0.txt",
];

struct Part {
    bytes: Vec<u8>,
    token: String,
    digest: bool,
    over: bool,
}

/// The transfer that runs, as the model knows it.
struct Open {
    by: usize,
    session: String,
    parts: HashMap<String, Part>,
}

/// The two senders, and the receiver they talk to.
struct World {
    tls: tokio_rustls::TlsConnector,
    port: u16,
}

impl World {
    /// `None` if the connection closed before an answer came.
    async fn post(&self, by: usize, path: &str, body: Vec<u8>) -> Option<(u16, Value)> {
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind((FROM[by], 0).into()).unwrap();
        let tcp = socket.connect(to).await.unwrap();
        let name = rustls::pki_types::ServerName::from(to.ip());
        let tls = self.tls.connect(name, tcp).await.unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .unwrap();
        tokio::spawn(connection);
        let request = hyper::Request::post(format!("{API}{path}"))
            .header(hyper::header::HOST, "there")
            .body(Full::new(Bytes::from(body)))
            .unwrap();
        let answer = sender.send_request(request).await.ok()?;
        let status = answer.status().as_u16();
        let body = answer.into_body().collect().await.ok()?.to_bytes();
        Some((status, serde_json::from_slice(&body).unwrap_or_default()))
    }
}

fn contents(at: &Path) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(at).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(contents(&path));
        } else {
            all.push(std::fs::read(path).unwrap());
        }
    }
    all.sort();
    all
}

/// An offer, and the files in it if it is a good one.
fn offer(dice: &mut Dice) -> (Value, Option<HashMap<String, Part>>) {
    let (mut files, mut parts) = (serde_json::Map::new(), HashMap::new());
    let (mut names, mut good) = (HashSet::new(), true);
    for n in 0..dice.roll(5) {
        let bad = dice.roll(12) == 0;
        let name = *dice.pick(if bad { &UNSAFE[..] } else { &SAFE });
        good &= !bad && names.insert(name);
        let size = *dice.pick(&[0, 1, 1000, 300_000]);
        let bytes: Vec<u8> = (0..size).map(|_| dice.roll(256) as u8).collect();
        let digest = dice.roll(2) == 0;
        let id = format!("f{n}");
        let sha256 = digest.then(|| HEXLOWER.encode(&Sha256::digest(&bytes)));
        let file = json!({ "id": id, "fileName": name, "size": size, "sha256": sha256 });
        files.insert(id.clone(), file);
        let part = Part {
            bytes,
            token: String::new(),
            digest,
            over: false,
        };
        parts.insert(id, part);
    }
    good &= !parts.is_empty();
    let info = json!({
        "alias": "here", "version": "2.1", "fingerprint": "AB".repeat(32), "protocol": "https",
    });
    let offer = json!({ "info": info, "files": files });
    (offer, good.then_some(parts))
}

async fn history(seed: u64, own: Identity) {
    let mut dice = Dice(seed);
    let around = tempfile::tempdir().unwrap();
    let inbox = around.path().join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    std::fs::write(inbox.join("mine.txt"), "mine").unwrap();
    let mut saved = vec![b"mine".to_vec()];
    let (tell, mut reports) = mpsc::unbounded_channel();
    let folder = Folder::open(&inbox, FolderOptions::default()).unwrap();
    let tls = own.client_config(None).unwrap().into();
    let local = LocalSend::new(own).listen_on((Ipv4Addr::LOCALHOST, 0).into());
    let stop = Canceller::default();
    let running = tokio::spawn({
        let (local, token) = (local.clone(), stop.token());
        async move { local.run(Arc::new(Yes(folder, tell)), token).await }
    });
    let port = loop {
        match local.port() {
            Some(port) => break port,
            None => tokio::time::sleep(Duration::from_millis(1)).await,
        }
    };
    let world = World { tls, port };

    let mut open: Option<Open> = None;
    for step in 0..STEPS {
        let at = format!("ORACLE_SEED={seed}, step {step}");
        let by = dice.roll(2);
        match dice.roll(10) {
            // Offers come more often than there is room for them.
            0..=2 => {
                let (offer, parts) = offer(&mut dice);
                let sent = world.post(by, "/prepare-upload", offer.to_string().into());
                let (status, answer) = sent.await.unwrap();
                let wanted = match (&open, &parts) {
                    (_, None) => 400,
                    (Some(_), _) => 409,
                    (None, _) => 200,
                };
                assert_eq!(status, wanted, "{at}: offer");
                if status == 200 {
                    let mut parts = parts.unwrap();
                    let given = answer["files"].as_object().unwrap();
                    assert_eq!(given.len(), parts.len(), "{at}: tokens");
                    for (id, part) in &mut parts {
                        part.token = given[id].as_str().unwrap().to_owned();
                    }
                    let session = answer["sessionId"].as_str().unwrap().to_owned();
                    open = Some(Open { by, session, parts });
                }
            }
            3 => {
                let right = open.as_ref().map_or("none", |open| &open.session);
                let (path, named) = match dice.roll(4) {
                    0 => ("/cancel".to_owned(), false),
                    1 => ("/cancel?sessionId=other".to_owned(), false),
                    _ => (format!("/cancel?sessionId={right}"), true),
                };
                let (status, _) = world.post(by, &path, Vec::new()).await.unwrap();
                assert_eq!(status, 200, "{at}: cancel");
                let heard = |open: &mut Open| named && FROM[open.by] == FROM[by];
                if let Some(this) = open.take_if(heard) {
                    let report = next(&local, &mut reports, &at).await;
                    assert!(report.cancelled, "{at}");
                    assert_eq!(report.items.len(), this.parts.len(), "{at}");
                }
            }
            _ => {
                let Some(this) = &mut open else {
                    let path = "/upload?sessionId=s&fileId=f0&token=t";
                    let (status, _) = world.post(by, path, Vec::new()).await.unwrap();
                    assert_eq!(status, 409, "{at}: upload to nothing");
                    continue;
                };
                // Mostly the right device, session and token.
                let by = if dice.roll(8) == 0 { by } else { this.by };
                let mut ids: Vec<_> = this.parts.keys().cloned().collect();
                ids.sort();
                let id = dice.pick(&ids);
                let part = this.parts.get_mut(id).unwrap();
                let (session, named) = dice.mostly(&this.session);
                let (token, held) = dice.mostly(&part.token);
                let mut bytes = part.bytes.clone();
                match dice.roll(6) {
                    0 => bytes.push(0),
                    1 if !bytes.is_empty() => drop(bytes.pop()),
                    2 if !bytes.is_empty() => bytes[0] ^= 1,
                    _ => {}
                }
                let allowed = named && held && FROM[by] == FROM[this.by] && !part.over;
                let wanted = if !allowed {
                    403
                } else if bytes.len() != part.bytes.len() {
                    400
                } else if bytes != part.bytes && part.digest {
                    422
                } else {
                    200
                };
                let path = format!("/upload?sessionId={session}&fileId={id}&token={token}");
                let status = match world.post(by, &path, bytes.clone()).await {
                    Some((status, _)) => status,
                    None if wanted != 200 => wanted,
                    None => panic!("{at}: no answer to a good upload"),
                };
                assert_eq!(status, wanted, "{at}: upload");
                part.over |= allowed;
                if wanted == 200 {
                    // Without a digest, nobody can know that a bit is wrong.
                    saved.push(bytes);
                }
                if this.parts.values().all(|part| part.over) {
                    let report = next(&local, &mut reports, &at).await;
                    assert!(!report.cancelled, "{at}");
                    assert_eq!(report.items.len(), this.parts.len(), "{at}");
                    open = None;
                }
            }
        }
    }
    // A stop ends what is open, and returns only after its report.
    stop.cancel();
    running.await.unwrap().unwrap();
    let last = reports.try_recv().is_ok();
    assert_eq!(last, open.is_some(), "ORACLE_SEED={seed}: the last report");
    let more = reports.try_recv().is_ok();
    assert!(!more, "ORACLE_SEED={seed}: a report too many");
    saved.sort();
    // Not the bytes themselves: they fill the screen.
    let right = contents(&inbox) == saved && contents(around.path()) == saved;
    assert!(right, "ORACLE_SEED={seed}: the folder is not what got 200");
    assert_eq!(std::fs::read(inbox.join("mine.txt")).unwrap(), b"mine");
}

/// Waits also until the receiver has room for the next offer.
async fn next(
    local: &LocalSend,
    reports: &mut mpsc::UnboundedReceiver<ReceiveReport>,
    at: &str,
) -> ReceiveReport {
    let report = tokio::time::timeout(Duration::from_secs(10), reports.recv()).await;
    let mut session = local.shared.session.subscribe();
    session.wait_for(Option::is_none).await.unwrap();
    report.expect(at).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_receiver_keeps_its_laws_in_every_history() {
    let own = Identity::generate().unwrap();
    let one = std::env::var("ORACLE_SEED").ok();
    let seeds = match one.and_then(|seed| seed.parse().ok()) {
        Some(seed) => seed..seed + 1,
        None => 0..HISTORIES,
    };
    let mut all = tokio::task::JoinSet::new();
    for seed in seeds {
        all.spawn(history(seed, own.clone()));
    }
    while let Some(ended) = all.join_next().await {
        ended.unwrap();
    }
}
