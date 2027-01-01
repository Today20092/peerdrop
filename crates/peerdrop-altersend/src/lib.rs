//! Direct, single-use file exchanges with AlterSend 2.2.0. See the crate README.
//! The sender hosts a fresh [Code]. The receiver joins and asks its [Host].
//! Possession of the code proves neither a person's name nor a PeerDrop pairing.
//! AlterSend supplies no content hash. Never delete originals based on a receipt.
#![cfg(not(target_family = "wasm"))]

mod code;
mod network;
mod receive;
mod send;
mod wire;

pub use code::{Code, InvalidCode};
pub use network::Network;
pub use receive::{Host, Offer, ReceiveReport};
pub use send::{SendReport, Sent};

use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{Cancel, Event, Events};
use std::time::Duration;
use tokio::time::timeout;

type Result<T> = std::result::Result<T, Error>;

/// Fixed diagnostics only. Neither peer text nor local I/O errors escape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid or unsupported files")]
    Invalid,
    #[error("no direct connection with a peer proving the code")]
    NoDirectPath,
    #[error("the connection ended")]
    Disconnected,
    #[error("invalid AlterSend message")]
    Protocol,
    #[error("the peer did not answer in time")]
    Timeout,
    #[error("cancelled")]
    Cancelled,
    #[error("declined: {0:?}")]
    Declined(DeclineReason),
    #[error("source changed or could not be read")]
    Source,
    #[error("destination failed: {0:?}")]
    NotSaved(FailReason),
}

const IDLE: Duration = Duration::from_secs(30);
const CONSENT: Duration = Duration::from_secs(180);

async fn wait<T>(
    cancel: &Cancel,
    limit: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        done = timeout(limit, work) => done.map_err(|_| Error::Timeout)?,
    }
}

struct Progress<'a> {
    events: &'a Events,
    done: u64,
    total: Option<u64>,
}

impl Progress<'_> {
    fn add(&mut self, bytes: usize) {
        self.done += bytes as u64;
        self.events.emit(Event::Progress {
            done: self.done,
            total: self.total,
        });
    }
}

#[cfg(test)]
mod tests;
