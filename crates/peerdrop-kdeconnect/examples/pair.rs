//! Shows the KDE Connect devices on this network, and asks here when one wants
//! to pair. Nothing is kept: the pairing is over when this ends.
//!
//! `cargo run -p peerdrop-kdeconnect --example pair [ADDRESS]`

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};

use n0_future::boxed::BoxFuture;
use peerdrop::Cancel;
use peerdrop::wire::DeviceKind;
use peerdrop_kdeconnect::{
    Host, Identity, KdeConnect, PAIR_ONLY_WHERE_YOU_TRUST, PairQuestion, Paired, Profile, Seen,
};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Default)]
struct App(Mutex<HashMap<String, String>>);

impl App {
    fn saved(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
    }
    fn lost(&self, _: &str) {
        println!("disconnected");
    }
    fn pairing(&self, question: PairQuestion, _: Cancel) -> BoxFuture<bool> {
        println!("\"{}\" wants to pair.", question.device.info.name);
        println!("Does its screen show {}? [y/N]", question.code);
        println!("{PAIR_ONLY_WHERE_YOU_TRUST}");
        Box::pin(async {
            let mut line = String::new();
            let mut input = BufReader::new(tokio::io::stdin());
            input.read_line(&mut line).await.is_ok() && line.trim() == "y"
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let device = KdeConnect::new(Identity::generate()?);
    if let Some(address) = std::env::args().nth(1) {
        device.call(address.parse()?);
    }
    device
        .run(Arc::new(App::default()), Cancel::never())
        .await?;
    Ok(())
}
