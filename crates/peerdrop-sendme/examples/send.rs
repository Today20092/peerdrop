//! Sends to the `sendme` program: the first argument is a new file for the
//! ticket, which only you can read, and the others are what to send. It uses
//! direct connections only. On the other device: `sendme receive TICKET`.

use std::io::Write;

use iroh::Endpoint;
use iroh::endpoint::presets;
use peerdrop::{Cancel, Events, from_paths, owner_only};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let ticket = args.next().ok_or("name a new file for the ticket")?;
    let files = from_paths(&args.map(Into::into).collect::<Vec<_>>())?.items;
    // Folders are no items of sendme: their files bring them.
    let files = files.into_iter().filter(|f| f.source.is_some()).collect();
    let builder = Endpoint::builder(presets::Minimal);
    let offer = peerdrop_sendme::offer(files, builder, &[], Cancel::never()).await?;
    let mut file = owner_only::create_file(ticket.as_ref())?;
    file.write_all(offer.ticket().expose().as_bytes())?;
    drop(file);
    println!("the ticket is ready");
    let report = offer.send(Events::default()).await;
    println!("sent: {}, error: {:?}", report.sent(), report.error);
    for item in report.items {
        let name = peerdrop::path::visible(item.path.as_deref().unwrap_or_default());
        println!("{name}: {:?}", item.end);
    }
    Ok(())
}
