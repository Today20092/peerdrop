//! Sends to and receives from a Magic Wormhole program. It is for trying out
//! and for `interop/studies/wormhole_crate.py`, not for use: it says yes to
//! every offer. Each line it prints is JSON.
//!
//! ```text
//! cargo run -p peerdrop-wormhole --example wormhole -- MAILBOX ROUTE send PATH...
//! cargo run -p peerdrop-wormhole --example wormhole -- MAILBOX ROUTE receive INTO STAGING
//! ```
//!
//! `ROUTE` is `direct`, or the `host:port` of a transit relay, which is then
//! the only way. `receive` reads the code from its input. `cancel` as the next
//! line of input stops either one.

use std::path::PathBuf;

use peerdrop::{Accepted, Canceller, Event, Events, Folder, FolderOptions, from_paths};
use peerdrop_wormhole::{Options, Staging, Transit, allocate, parse_code, receive};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};

const MAX_BYTES: u64 = 1 << 30;
const MAX_FILES: u64 = 10_000;

fn cancel_on_input(mut lines: Lines<BufReader<Stdin>>, canceller: Canceller) {
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim() == "cancel" {
                canceller.cancel();
            }
        }
        // Kept, as dropping it would be no reason to stop.
        std::future::pending::<()>().await;
        drop(canceller);
    });
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [mailbox, route, verb, paths @ ..] = &args[..] else {
        return Err("see the top of examples/wormhole.rs".into());
    };
    let mut options = Options::default();
    options.mailbox.clone_from(mailbox);
    options.transit = match route.as_str() {
        "direct" => Transit::DirectOnly,
        relay => Transit::RelayOnly(relay.to_owned()),
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let canceller = Canceller::default();
    let cancel = canceller.token();
    let events = Events::new(|event| {
        if let Event::Progress { .. } = event {
            println!("{}", json!({ "moving": true }));
        }
    });
    let said = match (verb.as_str(), paths) {
        ("send", [_, ..]) => {
            cancel_on_input(lines, canceller);
            let paths: Vec<_> = paths.iter().map(PathBuf::from).collect();
            let pending = allocate(from_paths(&paths)?.items, options, cancel).await?;
            println!("{}", json!({ "code": pending.code.expose() }));
            let report = pending.send(events).await;
            json!({
                "arrived": report.arrived(),
                "ends": report.items.iter().map(|i| format!("{:?}", i.end)).collect::<Vec<_>>(),
                "declined": report.declined,
                "cancelled": report.cancelled,
                "error": report.error.map(|e| e.to_string()),
                "path": report.path.map(|p| format!("{p:?}")),
            })
        }
        ("receive", [into, staging]) => {
            let typed = lines.next_line().await?.unwrap_or_default();
            let code = parse_code(&typed).ok_or("that is no code")??;
            cancel_on_input(lines, canceller);
            match receive(code, options, cancel.clone()).await {
                Err(error) => json!({ "arrived": false, "error": error.to_string() }),
                Ok(incoming) => {
                    println!(
                        "{}",
                        json!({ "listing": format!("{:?}", incoming.listing) })
                    );
                    let folder = Folder::open(into, FolderOptions::default())?;
                    let to = folder.delivery("wormhole", &incoming.id);
                    let mut accepted = Accepted::new(Box::new(to), cancel);
                    accepted.events = events;
                    let staging = Staging::new(staging, MAX_BYTES, MAX_FILES);
                    let report = incoming.accept(accepted, Some(staging)).await;
                    json!({
                        "arrived": report.arrived(),
                        "cancelled": report.cancelled,
                        "error": report.error.map(|e| e.to_string()),
                        "path": report.path.map(|p| format!("{p:?}")),
                    })
                }
            }
        }
        _ => return Err("see the top of examples/wormhole.rs".into()),
    };
    println!("{said}");
    // The thread that reads the input would keep the program open.
    std::process::exit(0)
}
