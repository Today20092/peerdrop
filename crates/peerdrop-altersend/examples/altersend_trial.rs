//! Private-network driver for interop/altersend. Only digests go to stdout.
use peerdrop::{
    Accepted, Cancel, Canceller, Event, Events, Folder, FolderOptions, SendEnd, from_paths,
};
use peerdrop_altersend::{Code, Error, Network, Offer};
use sha2::{Digest, Sha256};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
    time::Duration,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or("mode")?;
    let port = args.next().ok_or("bootstrap")?.parse()?;
    let dir = PathBuf::from(args.next().ok_or("directory")?);
    let paths: Vec<_> = args.map(|name| dir.join(name)).collect();
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let code: Code = input.trim().parse()?;
    let net = Network::default()
        .bootstrap(vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)])
        .search_for(Duration::from_secs(if mode == "wrong" { 5 } else { 30 }));
    if mode == "receive" || mode == "wrong" {
        let folder = Folder::open(dir, FolderOptions::default())?;
        let host = |offer: Offer| {
            let dest = folder.delivery("altersend", &offer.id);
            async move { Ok(Accepted::new(Box::new(dest), Cancel::never())) }
        };
        let result = net.receive(&code, &host, Cancel::never()).await;
        if mode == "wrong" {
            return if matches!(result, Err(Error::NoDirectPath)) {
                Ok(())
            } else {
                Err("unexpected peer".into())
            };
        }
        let report = result?;
        if let Some(err) = report.error {
            return Err(err.into());
        }
        if report.items.len() != paths.len() || !report.items.iter().all(|i| i.arrived()) {
            return Err("incomplete".into());
        }
    } else {
        let files = from_paths(&paths)?.items;
        let stop = Canceller::default();
        let cancel = stop.token();
        let cancelling = mode == "cancel";
        let events = Events::new(move |event| {
            if cancelling && matches!(event,Event::Progress{done,..} if done>0) {
                stop.cancel();
            }
        });
        let report = net.send(&code, files, cancel, events).await?;
        if mode == "cut" || cancelling {
            let expected = if cancelling {
                Error::Cancelled
            } else {
                Error::Disconnected
            };
            return if report.error == Some(expected)
                && !report.items.iter().any(|i| i.end == SendEnd::Received)
            {
                Ok(())
            } else {
                Err("unexpected interruption result".into())
            };
        }
        if let Some(err) = report.error {
            return Err(err.into());
        }
        if !report.items.iter().all(|i| i.end == SendEnd::Received) {
            return Err("missing receipt".into());
        }
    }
    for path in paths {
        println!("{}", hex::encode(Sha256::digest(std::fs::read(path)?)));
    }
    Ok(())
}
