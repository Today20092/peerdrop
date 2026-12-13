//! A whole program on the library: fetches what a link shares, or sends a
//! file to a link.
//!
//! ```text
//! swap send  LINK_FILE FILE
//! swap fetch LINK_FILE FOLDER
//! ```
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use peerdrop::link::Link;
use peerdrop::state::{Files, State};
use peerdrop::wire::Profile;
use peerdrop::{
    Destination, FetchOptions, Folder, FolderOptions, Node, NodeOptions, SendOptions, from_paths,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [command, link_file, path] = args.as_slice() else {
        return Err("usage: swap send|fetch LINK_FILE PATH".into());
    };
    let link = Link::parse(std::fs::read_to_string(link_file)?.trim())?;
    let path = PathBuf::from(path);
    let node = Node::start(NodeOptions::default()).await?;
    let mut session = node.connect(&link, Duration::from_secs(20)).await?;
    let me = Profile {
        app: "swap-example".into(),
        ..Profile::default()
    };
    session.greet(&me).await?;
    let token = link.token.as_ref();
    let arrived = if command == "send" {
        let items = from_paths(&[path])?.items;
        let report = session.send(items, token, SendOptions::default()).await?;
        report.arrived()
    } else {
        // Keep this folder to carry a fetch on after a restart.
        let state = Arc::new(State::new(Files::open(path.join(".state"))?));
        let folder = Folder::open(&path, FolderOptions::default())?;
        let choose = async |offer: &peerdrop::wire::Offer, items| {
            let to: Box<dyn Destination> = Box::new(folder.delivery(&link.peer, offer.delivery()));
            Ok((items, to))
        };
        let options = FetchOptions::default();
        session
            .fetch(&state, token, options, choose)
            .await?
            .arrived()
    };
    node.close().await;
    println!("arrived: {arrived}");
    if arrived {
        Ok(())
    } else {
        Err("not every item arrived".into())
    }
}
