//! PeerDrop: an open protocol for sending files straight from one device to
//! another, with direct connections or encrypted relay fallback.
//!
//! The wire rules ([`wire`], [`path`], [`link`], [`token`]) are pure and know
//! nothing of a transport. [`Session`] and [`Server`] speak them over an iroh
//! connection. [`Folder`] saves what arrives, and [`Node`] is the shortest way
//! to a working peer.
//!
//! The specification is `docs/protocol/peerdrop-v1.md` in the repository; a
//! `§` in these docs is a section of it.

mod client;
mod congestion;
mod connection;
mod control;
mod counted;
mod delivery;
mod dial;
#[cfg(not(target_family = "wasm"))]
mod dir;
#[cfg(not(target_family = "wasm"))]
mod failover;
#[cfg(not(target_family = "wasm"))]
mod folder;
#[cfg(not(target_family = "wasm"))]
mod lan;
#[cfg(feature = "lan-quic")]
pub mod lan_quic;
#[cfg(feature = "lan-tcp")]
pub mod lan_tcp;
pub mod link;
#[cfg(not(target_family = "wasm"))]
mod mdns;
#[cfg(feature = "lan-tcp")]
mod mux;
#[cfg(not(target_family = "wasm"))]
pub mod nearby;
#[cfg(not(target_family = "wasm"))]
mod node;
#[cfg(not(target_family = "wasm"))]
pub mod owner_only;
mod parts;
pub mod path;
#[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
mod path_choice;
#[cfg(not(target_family = "wasm"))]
mod private;
#[cfg(not(target_family = "wasm"))]
mod proxy;
mod receive;
#[cfg(all(feature = "relay-server", not(target_family = "wasm")))]
pub mod relay_server;
mod send;
mod serve;
#[cfg(not(target_family = "wasm"))]
mod source;
mod standstill;
pub mod state;
mod timers;
pub mod token;
pub mod v2;
pub mod wire;

pub use client::{Answer, FetchOptions, Probed, SendOptions, Session, check_id};
pub use connection::Connection;
pub use control::{ActivePath, Cancel, Canceller, Error, Event, Events};
pub use delivery::Intent;
pub use dial::Dialer;
#[cfg(not(target_family = "wasm"))]
pub use folder::{Budget, Folder, FolderDelivery, FolderOptions};
#[cfg(all(debug_assertions, not(target_family = "wasm")))]
#[doc(hidden)]
pub use lan::force_loopback;
#[cfg(not(target_family = "wasm"))]
pub use node::{Node, NodeOptions};
pub use parts::{Opened, PartReader, PartWriter, Stored};
#[cfg(not(target_family = "wasm"))]
pub use private::{Lookup, Private};
pub use receive::{Destination, ItemWriter, ReceiveReport, Received};
pub use send::{Outgoing, SendEnd, SendReport, Sent, Source, SourceReader};
pub use serve::{Accepted, Host, Incoming, Server, Sharing};
#[cfg(not(target_family = "wasm"))]
pub use source::{Keep, LeftOut, Paths, Why, from_paths, from_reader, from_text};

/// The iroh binding's protocol name (§4.1).
pub const ALPN: &[u8] = b"/peerdrop/1";

/// Milliseconds since 1970.
pub(crate) fn now_ms() -> u64 {
    use n0_future::time::SystemTime;
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
