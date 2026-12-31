//! A relay behind a door that a test can shut, or open to one side only.
#![allow(dead_code, clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::servers::PrivateServers;

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// What the network does with the bytes between the peers and one relay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Way {
    Open,
    /// The relay's process died: connections end, and nothing listens.
    Closed,
    /// Every packet is lost. Nothing closes.
    Silent,
    /// Each piece comes this late.
    Late(Duration),
    /// And one in twenty another 600 ms later, as when TCP sends a lost packet again.
    Lossy(Duration),
    /// All connections after the first ones, this many, hear nothing from the
    /// relay. What they say arrives.
    LaterDeaf(usize),
}

const AGAIN: Duration = Duration::from_millis(600);

/// A relay behind a door that a test can shut.
pub struct Relay {
    pub servers: PrivateServers,
    pub url: String,
    way: watch::Sender<Way>,
    /// How many connections came to it.
    pub calls: Arc<AtomicUsize>,
}

impl Relay {
    pub async fn start(way: Way) -> Self {
        let calls = Arc::<AtomicUsize>::default();
        let called = calls.clone();
        let door = TcpListener::bind((HERE, 0)).await.unwrap();
        let at = door.local_addr().unwrap();
        let url = format!("https://{at}/");
        let servers = PrivateServers::known_as(HERE, None, Some(&url)).await;
        let inside = servers.relay["https://".len()..].trim_end_matches('/');
        let inside = inside.to_owned();
        let (way, seen) = watch::channel(way);
        tokio::spawn(async move {
            let mut door = Some(door);
            loop {
                let mut now = seen.clone();
                if *now.borrow_and_update() == Way::Closed {
                    door = None;
                    if now.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
                if door.is_none() {
                    door = Some(TcpListener::bind(at).await.unwrap());
                }
                tokio::select! {
                    came = door.as_ref().unwrap().accept() => {
                        let near = came.unwrap().0;
                        let nth = called.fetch_add(1, Ordering::Relaxed);
                        tokio::spawn(pass(nth, near, inside.clone(), seen.clone()));
                    }
                    changed = now.changed() => if changed.is_err() { return },
                }
            }
        });
        Self {
            servers,
            url,
            way,
            calls,
        }
    }

    pub fn set(&self, way: Way) {
        self.way.send_replace(way);
    }
}

async fn pass(nth: usize, near: TcpStream, inside: String, way: watch::Receiver<Way>) {
    let (mut end, mut open) = (way.clone(), way.clone());
    let through = async {
        if open.wait_for(|way| *way != Way::Silent).await.is_err() {
            return;
        }
        let far = TcpStream::connect(inside).await.unwrap();
        let ((a, b), (c, d)) = (near.into_split(), far.into_split());
        tokio::select! {
            () = carry(a, d, way.clone(), None) => {}
            () = carry(c, b, way, Some(nth)) => {}
        }
    };
    tokio::select! {
        () = through => {}
        _ = end.wait_for(|way| *way == Way::Closed) => {}
    }
}

/// `to_peer` is which connection this is, if these bytes come from the relay.
async fn carry(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    mut way: watch::Receiver<Way>,
    to_peer: Option<usize>,
) {
    let lost = move |way: &Way| match (*way, to_peer) {
        (Way::Silent, _) => true,
        (Way::LaterDeaf(count), Some(nth)) => nth >= count,
        _ => false,
    };

    let (tx, mut rx) = mpsc::channel::<(tokio::time::Instant, Vec<u8>)>(256);
    let late = way.clone();
    let read = async move {
        for nth in 1u32.. {
            let mut bytes = vec![0; 16 * 1024];
            let len = from.read(&mut bytes).await.unwrap_or(0);
            bytes.truncate(len);
            let late = match *late.borrow() {
                Way::Lossy(late) if nth.is_multiple_of(20) => late + AGAIN,
                Way::Late(late) | Way::Lossy(late) => late,
                _ => Duration::ZERO,
            };
            let due = tokio::time::Instant::now() + late;
            if len == 0 || tx.send((due, bytes)).await.is_err() {
                return;
            }
        }
    };
    let write = async move {
        while let Some((due, bytes)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            let open = way.wait_for(|way| !lost(way)).await.is_ok();
            if !open || to.write_all(&bytes).await.is_err() {
                return;
            }
        }
    };
    tokio::join!(read, write);
}
