//! Shows the KDE Connect devices on this network, and asks here when one wants
//! to pair or to send files, which go into FOLDER. Sends each FILE to the first
//! device that is paired. The pairing is over when this ends.
//!
//! `cargo run -p peerdrop-kdeconnect --example files FOLDER [FILE...]`

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};

use n0_future::boxed::BoxFuture;
use peerdrop::path::visible;
use peerdrop::wire::{DeclineReason, DeviceKind, Item};
use peerdrop::{Accepted, Cancel, Events, Folder};
use peerdrop_kdeconnect::{
    Host, Identity, KdeConnect, Offer, PAIR_ONLY_WHERE_YOU_TRUST, PairQuestion, Paired, Profile,
    ReceiveReport, Seen,
};

struct App {
    saved: Mutex<HashMap<String, String>>,
    folder: Folder,
    /// Who is paired now.
    paired: tokio::sync::watch::Sender<Option<String>>,
}

fn yes() -> bool {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && line.trim() == "y"
}

async fn prompt(gone: Cancel, read: impl FnOnce() -> bool + Send + 'static) -> bool {
    // A terminal read cannot be cancelled. Keep the prompt until that read ends.
    static INPUT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let guard = match INPUT.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            println!("Press Enter to clear the previous question.");
            INPUT.lock().await
        }
    };
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        !gone.is_cancelled() && read()
    })
    .await
    .unwrap_or(false)
}

impl App {
    fn saved(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Host for App {
    fn profile(&self) -> Profile {
        Profile {
            name: "PeerDrop example".into(),
            kind: DeviceKind::Cli,
        }
    }
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
        let all = peerdrop::nearby::networks().into_iter();
        all.filter_map(|(ip, prefix)| match ip {
            IpAddr::V4(ip) => Some((ip, prefix)),
            IpAddr::V6(_) => None,
        })
        .collect()
    }
    fn paired(&self, id: &str) -> Option<String> {
        self.saved().get(id).cloned()
    }
    fn save(&self, paired: Paired) -> bool {
        self.saved().insert(paired.id, paired.fingerprint);
        true
    }
    fn unpaired(&self, id: &str) {
        self.saved().remove(id);
        println!("unpaired");
    }
    fn seen(&self, seen: Seen) {
        println!("connected: \"{}\", paired: {}", seen.info.name, seen.paired);
        if seen.paired {
            self.paired.send_replace(Some(seen.id));
        }
    }
    fn lost(&self, _: &str) {
        println!("disconnected");
    }
    fn pairing(&self, question: PairQuestion, gone: Cancel) -> BoxFuture<bool> {
        Box::pin(prompt(gone, move || {
            println!("\"{}\" wants to pair.", question.device.info.name);
            println!("Does its screen show {}? [y/N]", question.code);
            println!("{PAIR_ONLY_WHERE_YOU_TRUST}");
            yes()
        }))
    }
    fn incoming(&self, offer: Offer, gone: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let delivery = self.folder.delivery(&offer.device.id, &offer.id);
        let asked = prompt(gone, move || {
            let name = visible(offer.first.path.as_deref().unwrap_or_default());
            println!("\"{}\" wants to send \"{name}\".", offer.device.info.name);
            let (count, total) = (offer.count, offer.total);
            println!("It says {count} files, {total} bytes. Other names are not known yet. [y/N]");
            yes()
        });
        Box::pin(async {
            let accepted = Accepted::new(Box::new(delivery), Cancel::never());
            asked
                .await
                .then_some(accepted)
                .ok_or(DeclineReason::UserDeclined)
        })
    }
    fn arriving(&self, _: &str, item: &Item) {
        let name = visible(item.path.as_deref().unwrap_or_default());
        println!("arriving: \"{name}\"");
    }
    fn finished(&self, _: String, report: ReceiveReport) {
        let saved = report.items.iter().filter(|i| i.result.arrived()).count();
        println!("received: {saved} saved, error: {:?}", report.error);
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().ok_or("say a folder to receive into")?;
    let files: Vec<_> = args.map(Into::into).collect();
    let app = Arc::new(App {
        saved: Mutex::default(),
        folder: Folder::open(folder, Default::default())?,
        paired: Default::default(),
    });
    let device = KdeConnect::new(Identity::generate()?);
    let mut paired = app.paired.subscribe();
    let sending = async {
        let id = paired.wait_for(Option::is_some).await;
        let Some(id) = id
            .ok()
            .and_then(|id| id.clone())
            .filter(|_| !files.is_empty())
        else {
            return std::future::pending().await;
        };
        let items = peerdrop::from_paths(&files)?.items;
        let report = device
            .send(&id, items, Cancel::never(), Events::default())
            .await;
        let ends: Vec<_> = report.items.iter().map(|sent| sent.end).collect();
        println!("sent: {ends:?}, error: {:?}", report.error);
        std::future::pending().await
    };
    tokio::select! {
        ended = device.run(app, Cancel::never()) => Ok(ended?),
        ended = sending => ended,
    }
}

#[tokio::test]
async fn a_cancelled_read_finishes_before_the_next_prompt() {
    use tokio::sync::oneshot;

    let (started, reading) = oneshot::channel();
    let (enter, line) = oneshot::channel();
    let first = tokio::spawn(prompt(Cancel::never(), move || {
        let _ = started.send(());
        line.blocking_recv().is_ok()
    }));
    reading.await.expect("first prompt");
    first.abort();
    let _ = first.await;
    let next = prompt(Cancel::never(), || true);
    tokio::pin!(next);
    let wait = std::time::Duration::from_millis(100);
    assert!(tokio::time::timeout(wait, &mut next).await.is_err());
    enter.send(()).expect("first read");
    assert!(next.await);
}
