//! Receives from the `sendme` program: the folder to save in is the argument,
//! and the ticket comes on standard input, where no other program sees it. It
//! uses direct connections only.

use iroh::Endpoint;
use iroh::endpoint::{RelayMode, presets};
use peerdrop::{Accepted, Cancel, Folder, FolderOptions};
use peerdrop_sendme::{Ticket, receive};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let into = std::env::args_os().nth(1).ok_or("name a folder")?;
    let mut ticket = String::new();
    std::io::stdin().read_line(&mut ticket)?;
    let ticket: Ticket = ticket.parse()?;
    let direct = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled);
    let endpoint = direct.bind().await?;
    let incoming = receive(&endpoint, &ticket, &[], Cancel::never()).await?;
    for file in incoming.files() {
        let name = peerdrop::path::visible(file.path.as_deref().unwrap_or_default());
        println!("{name}: {} bytes", file.size.unwrap_or_default());
    }
    let folder = Folder::open(into, FolderOptions::default())?;
    let delivery = folder.delivery("sendme", &incoming.id);
    let report = incoming
        .accept(Accepted::new(Box::new(delivery), Cancel::never()))
        .await;
    println!("arrived: {}, error: {:?}", report.arrived(), report.error);
    endpoint.close().await;
    Ok(())
}
