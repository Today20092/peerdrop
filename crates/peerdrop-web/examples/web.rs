//! What the web page in `interop/web/peer` needs beside its files.
//!
//! ```sh
//! cargo build -p peerdrop-web --target wasm32-unknown-unknown --release
//! cargo run -p peerdrop-web --example web -- bundle target/wasm32-unknown-unknown/release/peerdrop_web.wasm OUT
//! cargo run -p peerdrop-web --example web -- relay
//! ```
//!
//! `bundle` writes the module that the page loads into the folder `OUT`, and
//! copies the page beside it. `relay` is a relay for tests, without
//! encryption of its own and only for this device. It prints its URL, and ends
//! with its stdin.

#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::Path;

use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use tokio::io::AsyncReadExt;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["bundle", wasm, out] => bundle(wasm, Path::new(out)),
        ["relay"] => relay().await,
        _ => panic!("needs `bundle WASM OUT` or `relay`"),
    }
}

fn bundle(wasm: &str, out: &Path) {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../interop/web/peer");
    std::fs::create_dir_all(out).unwrap();
    for file in std::fs::read_dir(page).unwrap().flatten() {
        std::fs::copy(file.path(), out.join(file.file_name())).unwrap();
    }
    let mut bindgen = wasm_bindgen_cli_support::Bindgen::new();
    bindgen.web(true).unwrap().typescript(false);
    bindgen.input_path(wasm).generate(out).unwrap();
}

async fn relay() {
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::new(([127, 0, 0, 1], 0)));
    let server = Server::spawn(config).await.unwrap();
    println!("http://{}/", server.http_addr().unwrap());
    let _ = tokio::io::stdin().read_to_end(&mut Vec::new()).await;
}
