//! Transfers over QUIC on the local network, without an iroh endpoint
//! (`docs/protocol/extensions/lan-bindings.md`).
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;

use common::{Receiver, SOON, noise, profile};
use peerdrop::lan_quic::LanQuic;
use peerdrop::{ActivePath, Error, Event, Events, SendOptions, from_paths};

fn bind(key: u8) -> LanQuic {
    LanQuic::bind(&[key; 32], "127.0.0.1:0".parse().unwrap()).unwrap()
}

/// A receiver that also listens on this binding.
async fn listening(key: u8) -> (Receiver, LanQuic) {
    let there = Receiver::start(true).await;
    let listener = bind(key);
    let (serving, host) = (listener.clone(), there.host.clone());
    tokio::spawn(async move { serving.serve(host).await });
    (there, listener)
}

#[tokio::test]
async fn files_arrive_without_an_iroh_connection() {
    let (there, listener) = listening(1).await;
    let here = bind(2);
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let files = [("large", noise(20_000_000)), ("empty", Vec::new())];
    for (name, bytes) in &files {
        std::fs::write(folder.join(name), bytes).unwrap();
    }
    let addr = listener.addr().unwrap();
    let session = here
        .connect(&listener.id(), &[addr], Some(&profile()))
        .await
        .unwrap();

    let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let options = SendOptions {
        events: Events::new({
            let paths = paths.clone();
            move |event| {
                if let Event::Path(path) = event {
                    paths.lock().unwrap().push(path);
                }
            }
        }),
        ..SendOptions::default()
    };
    let items = from_paths(&[folder]).unwrap().items;
    let report = session.send(items, None, options).await.unwrap();
    assert!(report.error.is_none(), "{report:?}");
    let mut found = there.files();
    found.sort();
    let mut expected = files.map(|(name, bytes)| (format!("photos/{name}"), bytes));
    expected.sort();
    assert!(found == expected, "{:?}", there.names());
    // Both sides saw this binding, and who the other one is.
    assert_eq!(*paths.lock().unwrap(), [ActivePath::Direct(addr)]);
    let offers = there.host.offers.lock().unwrap();
    assert!(offers[0].conn.iroh().is_none() && offers[0].is_nearby());
    assert_eq!(offers[0].peer, here.id());
}

#[tokio::test]
async fn another_peer_at_the_address_gets_nothing() {
    let (there, listener) = listening(3).await;
    let here = bind(4);
    let addr = [listener.addr().unwrap()];
    let wrong = here.connect(&here.id(), &addr, None).await;
    assert!(matches!(wrong, Err(Error::Connection(_))));
    assert!(there.host.offers.lock().unwrap().is_empty());
}

/// An address where nobody answers costs a moment, and only the peer that was
/// wanted hears of the offer.
#[tokio::test]
async fn a_dead_address_does_not_hold_the_others_up() {
    let (wrong, other) = listening(12).await;
    let (there, listener) = listening(13).await;
    let dead = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addrs = [
        dead.local_addr().unwrap(),
        other.addr().unwrap(),
        listener.addr().unwrap(),
    ];
    let start = std::time::Instant::now();
    let session = bind(14).connect(&listener.id(), &addrs, None).await;
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("file");
    std::fs::write(&file, noise(1000)).unwrap();
    let items = from_paths(&[file]).unwrap().items;
    let sent = session.unwrap().send(items, None, SendOptions::default());
    assert!(sent.await.unwrap().arrived());
    assert_eq!(there.host.offers.lock().unwrap().len(), 1);
    assert!(wrong.host.offers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_leaves_the_local_network() {
    let here = bind(5);
    let far = [
        "192.0.2.7:9".parse().unwrap(),
        "100.64.0.1:9".parse().unwrap(),
    ];
    let start = std::time::Instant::now();
    let refused = here.connect(&bind(6).id(), &far, None).await;
    assert!(matches!(refused, Err(Error::NoRoute(_))));
    assert!(start.elapsed().as_secs() < 3, "it dialled");
    let public = LanQuic::bind(&[5; 32], "0.0.0.0:0".parse().unwrap());
    assert!(matches!(public, Err(Error::NoRoute(_))));
}

/// iroh proves its key in another form, so neither binding takes the other's
/// connection by mistake.
#[tokio::test]
async fn an_iroh_endpoint_is_no_peer_of_this_binding() {
    let (there, listener) = listening(7).await;
    let node = common::node(None).await;
    let mut link = there.link(peerdrop::link::Mode::Push, None).await;
    link.peer = listener.id();
    link.addrs = vec![listener.addr().unwrap()];
    link.relays.clear();
    let dialled = node.connect_v2(&link, SOON / 4, None).await;
    assert!(dialled.is_err());
}

/// The Python peer over the same binding, which another QUIC library carries.
fn python(home: &Path, args: &[&str]) -> Command {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interop/python");
    // Not through `uv run`, which may leave it behind when it is killed.
    let found = Command::new("uv")
        .args(["run", "--frozen", "python", "-c"])
        .arg("import sys; print(sys.executable)")
        .current_dir(&folder)
        .output()
        .unwrap();
    let mut command = Command::new(String::from_utf8(found.stdout).unwrap().trim());
    command
        .args(["lan.py", "--binding", "lan-quic", "--home"])
        .arg(home)
        .args(args)
        .current_dir(folder);
    command
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn files_go_to_the_python_peer() {
    let home = tempfile::tempdir().unwrap();
    let at = |name: &str| home.path().join(name).to_str().unwrap().to_owned();
    let file = home.path().join("photo.bin");
    std::fs::write(&file, noise(3_000_000)).unwrap();
    let (link, inbox) = (at("link"), at("inbox"));
    let listen = [
        "receive",
        "--address",
        "127.0.0.1",
        "--link-file",
        &link,
        "--into",
        &inbox,
    ];
    let _python = Running(python(&home.path().join("state"), &listen).spawn().unwrap());
    let written = || std::fs::read_to_string(&link).is_ok_and(|text| text.ends_with('\n'));
    common::until("the link of the Python peer", written).await;

    let text = std::fs::read_to_string(&link).unwrap();
    let link = peerdrop::v2::link::parse(&text).unwrap();
    assert!(link.addrs.is_empty(), "those would be of an iroh endpoint");
    let (_, hint) = text.split_once("x-lan-quic=").unwrap();
    let addr = hint.split(['&', '#']).next().unwrap().parse().unwrap();
    let session = bind(8).connect(&link.peer, &[addr], None).await.unwrap();
    let items = from_paths(std::slice::from_ref(&file)).unwrap().items;
    let sent = session.send(items, link.token.as_ref(), SendOptions::default());
    let report = sent.await.unwrap();
    assert!(report.arrived(), "{report:?}");
    let arrived = std::fs::read(Path::new(&inbox).join("photo.bin")).unwrap();
    assert!(arrived == std::fs::read(file).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn files_come_from_the_python_peer() {
    let (there, listener) = listening(9).await;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("photo.bin");
    std::fs::write(&file, noise(3_000_000)).unwrap();
    let link = home.path().join("link");
    let addr = listener.addr().unwrap();
    let text = format!("peerdrop://v2/{}?m=push&x-lan-quic={addr}\n", listener.id());
    std::fs::write(&link, text).unwrap();
    let send = [
        "send",
        "--link-file",
        link.to_str().unwrap(),
        file.to_str().unwrap(),
    ];
    let state = home.path().join("state");
    let send = send.map(str::to_owned);
    let sent = tokio::task::spawn_blocking(move || {
        python(&state, &send.each_ref().map(String::as_str)).output()
    });
    let sent = sent.await.unwrap().unwrap();
    assert!(
        sent.status.success(),
        "{}",
        String::from_utf8_lossy(&sent.stdout)
    );
    let bytes = std::fs::read(file).unwrap();
    assert!(there.files() == [("photo.bin".to_owned(), bytes)]);
}
