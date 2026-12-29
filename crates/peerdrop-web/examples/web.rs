//! What the web page in `interop/web/peer` needs beside its files.
//!
//! ```sh
//! cargo build -p peerdrop-web --target wasm32-unknown-unknown --release
//! cargo run -p peerdrop-web --example web -- bundle target/wasm32-unknown-unknown/release/peerdrop_web.wasm OUT
//! cargo run -p peerdrop-web --example web -- relay
//! cargo run -p peerdrop-web --example web -- send RELAY PEER FILE
//! cargo run -p peerdrop-web --example web -- receive LOCAL_RELAY PEER NEW_FOLDER
//! cargo run -p peerdrop-web --example web -- relay-speed RELAY MIB
//! ```
//!
//! `bundle` writes the module that the page loads into the folder `OUT`, and
//! copies the page beside it. `relay` is a relay for tests, without
//! encryption of its own and only for this device. It prints its URL, and ends
//! with its stdin. `send` sends `FILE` to the page `PEER` through `RELAY`, as a
//! native peer of the library, and prints how long each step took as JSON
//! (`interop/python/browser/bench_relay.py`). `relay-speed` is its control:
//! `MIB` on one QUIC stream between two native endpoints that have only that
//! relay, no peerdrop and no browser. `receive` is the return trip in the
//! browser test. It takes one small file from the named page on loopback.

#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use iroh::endpoint::{RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, RelayUrl};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use n0_future::boxed::BoxFuture;
use peerdrop::state::{Files, State};
use peerdrop::v2::{self, Session};
use peerdrop::wire::{DeclineReason, Profile, Status};
use peerdrop::{
    Accepted, Cancel, Folder, FolderOptions, Host, Incoming, ReceiveReport, SendOptions,
};
use tokio::io::AsyncReadExt;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["bundle", wasm, out] => bundle(wasm, Path::new(out), false),
        ["bundle", "--strip", wasm, out] => bundle(wasm, Path::new(out), true),
        ["relay"] => relay("127.0.0.1:0").await,
        ["relay", at] => relay(at).await,
        ["send", relay, peer, file] => send(relay, peer, file).await,
        ["receive", relay, peer, folder] => receive(relay, peer, Path::new(folder)).await,
        ["relay-speed", relay, mib] => relay_speed(relay, mib.parse().unwrap()).await,
        _ => panic!(
            "needs `bundle [--strip] WASM OUT`, `relay`, `send RELAY PEER FILE`, `receive LOCAL_RELAY PEER NEW_FOLDER` or `relay-speed RELAY MIB`"
        ),
    }
}

fn bundle(wasm: &str, out: &Path, strip: bool) {
    // A shared Cargo target can reuse a helper built in a different worktree.
    let page = Path::new("interop/web/peer");
    let fallback = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interop/web/peer");
    let page = if page.is_dir() { page } else { &fallback };
    std::fs::create_dir_all(out).unwrap();
    for file in std::fs::read_dir(page).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), out.join(file.file_name())).unwrap();
    }
    let mut bindgen = wasm_bindgen_cli_support::Bindgen::new();
    bindgen.web(true).unwrap().typescript(false);
    bindgen.remove_producers_section(true);
    if strip {
        bindgen.remove_name_section(true);
    }
    bindgen.input_path(wasm).generate(out).unwrap();
    if strip {
        let bg = out.join("peerdrop_web_bg.wasm");
        if let Ok(status) = std::process::Command::new("wasm-opt")
            .args(["-Oz", "--enable-simd", "--enable-bulk-memory"])
            .arg(&bg)
            .arg("-o")
            .arg(&bg)
            .status()
        {
            assert!(status.success(), "wasm-opt failed");
        }
    }
}

async fn relay(at: &str) {
    let at: std::net::SocketAddr = at.parse().unwrap();
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::new(at));
    let server = Server::spawn(config).await.unwrap();
    println!("http://{}/", server.http_addr().unwrap());
    let _ = tokio::io::stdin().read_to_end(&mut Vec::new()).await;
}

/// An endpoint that has only `relay`, and no other way out.
async fn relayed(relay: &RelayUrl, alpns: Vec<Vec<u8>>) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::custom([relay.clone()]))
        .clear_ip_transports()
        .transport_config(v2::transport())
        .alpns(alpns)
        .bind()
        .await
        .unwrap();
    endpoint.online().await;
    endpoint
}

async fn relay_speed(relay: &str, mib: usize) {
    let relay: RelayUrl = relay.parse().unwrap();
    let (from, to) = (
        relayed(&relay, Vec::new()).await,
        relayed(&relay, vec![b"x".to_vec()]).await,
    );
    let addr = EndpointAddr::new(to.id()).with_relay_url(relay);
    let reading = tokio::spawn(async move {
        let mut stream = to
            .accept()
            .await
            .unwrap()
            .await
            .unwrap()
            .accept_uni()
            .await
            .unwrap();
        stream.read_to_end(usize::MAX).await.unwrap().len()
    });
    let conn = from.connect(addr, b"x").await.unwrap();
    let start = Instant::now();
    let mut stream = conn.open_uni().await.unwrap();
    stream.write_all(&vec![7; mib << 20]).await.unwrap();
    stream.finish().unwrap();
    assert_eq!(reading.await.unwrap(), mib << 20);
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "{}",
        serde_json::json!({ "bytes": mib << 20, "seconds": seconds })
    );
}

async fn send(relay: &str, peer: &str, file: &str) {
    let relay: RelayUrl = relay.parse().unwrap();
    let start = Instant::now();
    let endpoint = relayed(&relay, Vec::new()).await;
    let online = start.elapsed();
    let to = EndpointAddr::new(peer.parse().unwrap()).with_relay_url(relay);
    let conn = endpoint.connect(to, v2::ALPN).await.unwrap();
    let connected = start.elapsed();
    let session = Session::open(conn, endpoint.id().to_string(), None)
        .await
        .unwrap();
    let greeted = start.elapsed();
    let items = v2::from_paths(&[PathBuf::from(file)]).unwrap().items;
    let report = session
        .send(items, None, SendOptions::default())
        .await
        .unwrap();
    let seconds = |d: std::time::Duration| d.as_secs_f64();
    let said = serde_json::json!({
        "arrived": report.arrived(),
        "online_s": seconds(online),
        "connect_s": seconds(connected - online),
        "hello_s": seconds(greeted - connected),
        "send_s": seconds(start.elapsed() - greeted),
    });
    println!("{said}");
    endpoint.close().await;
}

struct Inbox {
    state: Arc<State>,
    folder: Folder,
    page: String,
}

impl Host for Inbox {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let small =
            matches!(offer.items.as_slice(), [item] if item.size.is_some_and(|n| n <= 2 << 20));
        if offer.peer != self.page || !small {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let delivery = self.folder.delivery(&offer.peer, &offer.delivery_id);
        Box::pin(async move { Ok(Accepted::new(Box::new(delivery), Cancel::never())) })
    }

    fn received(&self, report: ReceiveReport) {
        let saved =
            matches!(report.items.as_slice(), [item] if item.result.status == Status::Saved);
        println!("{}", serde_json::json!({"saved": saved}));
    }
}

async fn receive(relay: &str, page: &str, root: &Path) {
    let relay: RelayUrl = relay.parse().unwrap();
    assert_eq!(relay.host_str(), Some("127.0.0.1"));
    std::fs::create_dir(root).unwrap();
    let inbox = Inbox {
        state: Arc::new(State::new(Files::open(root.join("state")).unwrap())),
        folder: Folder::open(root.join("inbox"), FolderOptions::default()).unwrap(),
        page: page.to_owned(),
    };
    let endpoint = relayed(&relay, vec![v2::ALPN.to_vec()]).await;
    let me = endpoint.id().to_string();
    println!("{me}");
    let connection = endpoint.accept().await.unwrap().await.unwrap();
    assert_eq!(connection.remote_id().to_string(), page);
    peerdrop::Server::default()
        .serve(connection, &me, &inbox)
        .await
        .unwrap();
    endpoint.close().await;
}
