//! A whole program on the library: fetches what a link shares, or sends a
//! file to a link, over version 2.
//!
//! ```text
//! swap send  LINK_FILE FILE
//! swap fetch LINK_FILE FOLDER
//! ```
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::wire::Profile;
use peerdrop::{FetchOptions, Folder, FolderOptions, Incoming, Node, NodeOptions, SendOptions, v2};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [command, link_file, path] = args.as_slice() else {
        return Err("usage: swap send|fetch LINK_FILE PATH".into());
    };
    let link = v2::link::parse(&std::fs::read_to_string(link_file)?)?;
    if !matches!(
        (command.as_str(), link.mode),
        ("send", Mode::Push) | ("fetch", Mode::Pull)
    ) {
        println!("link_damaged");
        return Err("use send with a receiver link or fetch with a share link".into());
    }
    let path = PathBuf::from(path);
    let node = Node::start(NodeOptions::default()).await?;
    let me = Profile {
        app: "swap-example".into(),
        ..Profile::default()
    };
    let soon = Duration::from_secs(20);
    let session = node.connect_v2(&link, soon, Some(&me)).await?;
    let token = link.token.as_ref();
    let (arrived, cancelled, error) = if command == "send" {
        let items = v2::from_paths(&[path])?.items;
        let report = session.send(items, token, SendOptions::default()).await?;
        (report.arrived(), report.cancelled, report.error)
    } else {
        // Keep this folder to carry a fetch on after a restart.
        let state = Arc::new(State::new(Files::open(path.join(".state"))?));
        let folder = Folder::open(&path, FolderOptions::default())?;
        let options = FetchOptions::default();
        let fetching = session.fetch(&state, token, options, move |offer: Incoming| {
            let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
            Box::pin(async move { Ok((offer.items, to as _)) })
        });
        let report = fetching.await?;
        (report.arrived(), report.cancelled, report.error)
    };
    node.close().await;
    if !arrived && error.is_some() {
        return Err("the transfer ended without a final result".into());
    }
    if cancelled && !arrived {
        println!("cancelled");
        return Err("the transfer was cancelled".into());
    }
    println!("arrived: {arrived}");
    if arrived {
        Ok(())
    } else {
        Err("not every item arrived".into())
    }
}
