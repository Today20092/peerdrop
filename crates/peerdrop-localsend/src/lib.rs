//! Exchange files with the [LocalSend](https://github.com/localsend/protocol)
//! app, protocol version 2.1, with the sources, destinations, cancel button and
//! progress events of `peerdrop`. The rules this crate keeps are in
//! `docs/bindings/adapter-crates.md`.
//!
//! Tested with the LocalSend 1.19.1 command line program. **Not yet tested**
//! with its phone or desktop app, or with its PIN.
//!
//! [`LocalSend::run`] listens, announces and receives, and [`LocalSend::send`]
//! sends. Nothing listens, announces or connects before one of them or
//! [`LocalSend::register`], [`LocalSend::info`] or [`LocalSend::probe`] is
//! called. Every connection is HTTPS and direct.
//!
//! # PIN
//!
//! An app that wants one says it in [`Host::pin`], and [`LocalSend::send`] takes
//! the receiver's. A sender hears [`Error::PinRequired`], [`Error::PinWrong`] or
//! [`Error::RateLimited`]. A right PIN only lets the offer be asked: the person
//! still says yes or no.
//!
//! # Limits on strangers
//!
//! - Three wrong PINs from one address lock its offers for up to 10 minutes;
//!   after twenty from all together, one more is taken every 30 s. Offers that
//!   end without a yes count the same way, until that address hears a yes.
//! - A question stays open for 3 minutes, or as long as the app chooses, 10 at
//!   most ([`Host::answer_within`]). Only one is open at a time.
//! - An accepted sender moves 16 KiB in each idle period, or the rest of a file.
//! - A connection of an address without the open session lasts two idle periods
//!   at most.
//! - [`Host::seen`] hears of one device, or of one address, only a few times in
//!   5 s.
//!
//! `Debug` of offers, reports and sightings prints names and addresses: keep it
//! out of logs that leave the device.
//!
//! # Not supported
//!
//! - Protocol version 1 and 3, plain HTTP, and the browser "download" direction.
//! - A device with encryption turned off: it ends with [`Error::NotEncrypted`].
//! - Text messages: one received is a file, and none can be sent. Folders travel
//!   as their files' paths, so an empty folder cannot be sent.
//! - Sending a SHA-256 (a received one is checked), and resuming.
//! - A device that is not on a local network of this one, such as one reached over
//!   a VPN in `100.64.0.0/10`: the listener drops it, and a call to it ends with
//!   [`Error::Network`]. Connections go out over the local network also when a VPN
//!   has a route to the same addresses.
//! - Scanning a subnet. Multicast discovery is IPv4.
//! - Forgetting a device that went quiet: [`Host::seen`] reports sightings, and
//!   the app expires them (LocalSend devices answer every announcement, 30 s apart).
//! - Browsers.

#![cfg(not(target_family = "wasm"))]

mod client;
mod discovery;
#[cfg(test)]
mod oracle;
mod pin;
mod receive;
mod server;
mod tls;
mod wire;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::wire::{DeclineReason, DeviceKind, Item};
use peerdrop::{Accepted, Cancel, Canceller};
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

pub use client::{SendReport, Sent};
pub use receive::{ReceiveReport, Received};
pub use tls::Identity;

/// The protocol's port, for HTTPS (TCP) and multicast (UDP).
pub const PORT: u16 = 53317;
/// How long a transfer may go without progress.
const IDLE: Duration = Duration::from_secs(30);
/// The most an app can set: a clock cannot count to any `Duration`.
const MOST_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const PROGRESS_EVERY: Duration = Duration::from_millis(200);
/// The most files in one offer.
const MAX_FILES: usize = 32 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a device describes itself. Never proof of who it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub alias: String,
    pub model: Option<String>,
    pub kind: DeviceKind,
}

/// Where a LocalSend device listens, and who it must prove to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub addr: SocketAddr,
    /// The hex SHA-256 of its certificate, checked in the TLS handshake.
    pub fingerprint: String,
}

/// A device that was heard from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub peer: Peer,
    /// What it calls itself, cleaned. Display only.
    pub info: Profile,
    /// Whether it showed that it holds the key of `peer.fingerprint`. Without
    /// that it only claims it: never let such a sighting rename or move a
    /// device that was proven.
    pub proven: bool,
}

/// Files that a device wants to send.
#[derive(Debug, Clone)]
pub struct Offer {
    pub id: String,
    pub sender: Seen,
    /// Files, each with a checked `path` and a `size`. The names are still the
    /// sender's words, and hidden characters can make a program look like a
    /// picture: show them through [`peerdrop::path::visible`].
    pub items: Vec<Item>,
}

/// Why something ended early. No variant holds a name, an address or a token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("the device asks for a PIN")]
    PinRequired,
    #[error("the PIN is wrong")]
    PinWrong,
    /// The protocol's "too many requests": LocalSend after wrong PINs, this
    /// crate also after offers that ended without a yes.
    #[error("too many wrong PINs or refused offers: the device takes none for now")]
    RateLimited,
    #[error("the device is busy with another transfer")]
    Busy,
    #[error("the device could not be reached, or the connection was lost")]
    Network,
    /// A person can turn encryption on in that device's settings.
    #[error("the device answers without encryption, which is never used")]
    NotEncrypted,
    #[error("the device's certificate does not have the expected fingerprint")]
    WrongDevice,
    #[error("the device did not answer in time")]
    Timeout,
    #[error("the device answered {0}")]
    Status(u16),
    #[error("the device's answer is unreadable")]
    Unreadable,
    #[error("LocalSend cannot carry this: {0}")]
    Unsupported(&'static str),
    #[error("a file could not be read, or is not what was offered")]
    Source,
    #[error("the destination refused: {0:?}")]
    Refused(DeclineReason),
    #[error("the identity is unusable")]
    Identity,
    #[error("this device cannot listen: {0:?}")]
    Listen(std::io::ErrorKind),
    #[error("it runs already")]
    Running,
}

/// What an app decides.
pub trait Host: Send + Sync + 'static {
    /// How this device shows itself. Asked for every message that says it.
    fn profile(&self) -> Profile;

    /// This device's addresses to announce on, one per network. Empty: no
    /// multicast at all, and only devices that know the address find it. Asked
    /// every 30 s and on [`LocalSend::announce_now`].
    fn interfaces(&self) -> Vec<Ipv4Addr>;

    /// The PIN that a sender has to give before this device asks about its
    /// offer. `None` or empty: none. Asked for every offer.
    fn pin(&self) -> Option<String> {
        None
    }

    /// How long the person has to answer: 3 minutes by default, 10 at most. No
    /// other offer is asked about meanwhile, so with a longer time a stranger who
    /// lets each question run out can keep others waiting for longer.
    fn answer_within(&self) -> Duration {
        receive::PROMPT
    }

    /// A device announced itself or introduced itself.
    fn seen(&self, seen: Seen);

    /// Asks the person about an offer. Nothing is accepted without a yes.
    /// `gone` is cancelled, and the future dropped, when the sender or this
    /// side gives up meanwhile. [`Accepted::items`] are item ids of the offer,
    /// and [`Accepted::cancel`] stops the transfer from here.
    fn incoming(&self, offer: Offer, gone: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>>;

    /// A receive that was accepted is over. Called once for each.
    fn finished(&self, id: String, report: ReceiveReport);
}

/// This device as a LocalSend device. Clones share it.
#[derive(Clone)]
pub struct LocalSend {
    shared: Arc<Shared>,
    listen: Option<SocketAddr>,
    idle: Duration,
}

struct Shared {
    identity: Identity,
    /// The TCP port while it runs, else 0.
    port: AtomicU16,
    announce_now: Notify,
    running: AtomicBool,
    /// Set while it stops: no new offer is taken.
    closing: AtomicBool,
    /// See [`LocalSend::set_open`].
    open: watch::Sender<bool>,
    /// The one incoming session that LocalSend allows at a time.
    session: watch::Sender<Option<Arc<receive::Session>>>,
    /// Wrong PINs, and offers that ended without a yes. Kept over a stop and a
    /// new run.
    tries: Mutex<pin::Tries>,
    noes: Mutex<pin::Tries>,
    /// What was heard lately, from devices that did not prove who they are and
    /// from those that did, so that made-up ones cannot crowd these out.
    heard: Mutex<discovery::Heard>,
    proven: Mutex<discovery::Heard>,
}

impl LocalSend {
    #[must_use]
    pub fn new(identity: Identity) -> Self {
        Self {
            shared: Arc::new(Shared {
                identity,
                port: AtomicU16::new(0),
                announce_now: Notify::new(),
                running: AtomicBool::new(false),
                closing: AtomicBool::new(false),
                open: watch::Sender::new(true),
                session: watch::Sender::new(None),
                tries: Mutex::default(),
                noes: Mutex::default(),
                heard: Mutex::default(),
                proven: Mutex::default(),
            }),
            listen: None,
            idle: IDLE,
        }
    }

    /// Listens here instead of on [`PORT`] on every IPv4 address (or on a free
    /// port when another program, such as LocalSend, has it).
    #[must_use]
    pub fn listen_on(mut self, addr: SocketAddr) -> Self {
        self.listen = Some(addr);
        self
    }

    /// How long a transfer may go without progress before it ends, 30 s by
    /// default and a day at most.
    #[must_use]
    pub fn idle_timeout(mut self, idle: Duration) -> Self {
        self.idle = idle.min(MOST_IDLE);
        self
    }

    /// The port it listens on, while it runs.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        Some(self.shared.port.load(Ordering::SeqCst)).filter(|port| *port != 0)
    }

    /// Announces at once: the network changed.
    pub fn announce_now(&self) {
        self.shared.announce_now.notify_one();
    }

    /// With `false`, hides this device but lets the receive that runs finish, as
    /// when the person switches it off meanwhile. An open question ends, nothing
    /// is announced, and only the sender of an accepted offer still gets in. Once
    /// its receive is over, [`run`](Self::run) returns, and until `true` it
    /// returns at once. With `true` before that, `run` goes on as if nothing
    /// happened. `true` at first.
    pub fn set_open(&self, open: bool) {
        self.shared.open.send_replace(open);
        // An offer that comes in now sees the new value, or is seen here.
        if let Some(session) = self.shared.session.borrow().as_ref()
            && !open
            && !session.accepted.load(Ordering::SeqCst)
        {
            session.hidden.store(true, Ordering::SeqCst);
            session.stop.cancel();
        }
    }

    fn is_open(&self) -> bool {
        *self.shared.open.borrow()
    }

    /// Whether a new offer is refused: it stops, or it is not open.
    fn refuses(&self) -> bool {
        self.shared.closing.load(Ordering::SeqCst) || !self.is_open()
    }

    /// Listens, announces and receives until `stop` is cancelled. Then it takes
    /// no new offer, cancels the running receive, waits until its unfinished
    /// files are discarded and [`Host::finished`] was called, lets the last
    /// answers out for up to a second, and closes every connection. Sends have
    /// their own [`Cancel`] and go on. To let a receive finish instead, see
    /// [`set_open`](Self::set_open).
    pub async fn run(&self, host: Arc<dyn Host>, stop: Cancel) -> Result<(), Error> {
        if self.shared.running.swap(true, Ordering::SeqCst) {
            return Err(Error::Running);
        }
        let _running = Running(&self.shared);
        if !self.is_open() {
            return Ok(());
        }
        self.shared.closing.store(false, Ordering::SeqCst);
        let listener = self.bind().await.map_err(|e| Error::Listen(e.kind()))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::Listen(e.kind()))?
            .port();
        let tls = self.shared.identity.server_config()?;
        self.shared.port.store(port, Ordering::SeqCst);
        let over = Canceller::default();
        let serving = server::serve(self.clone(), listener, tls, host.clone(), over.token());
        let announcing = self.announce(host);
        let hidden = self.hidden();
        tokio::pin!(serving, announcing, hidden);
        tokio::select! {
            () = &mut serving => return Ok(()),
            () = &mut announcing => {}
            () = &mut hidden => {}
            () = stop.cancelled() => {}
        }
        // The connections stay until the receive has cleaned up.
        self.close();
        let mut session = self.shared.session.subscribe();
        let _ = session.wait_for(Option::is_none).await;
        // The app may stop at the report, which comes before the last answer.
        over.cancel();
        serving.await;
        Ok(())
    }

    /// Announces and listens for others while it is open.
    async fn announce(&self, host: Arc<dyn Host>) {
        let mut open = self.shared.open.subscribe();
        while open.wait_for(|open| *open).await.is_ok() {
            tokio::select! {
                () = discovery::run(self.clone(), host.clone()) => return,
                _ = open.wait_for(|open| !*open) => {}
            }
        }
    }

    /// Returns once it is not open and nothing is being received.
    async fn hidden(&self) {
        let mut open = self.shared.open.subscribe();
        let mut session = self.shared.session.subscribe();
        while open.wait_for(|open| !*open).await.is_ok() {
            tokio::select! {
                // It may have been shown again before the session was free.
                _ = session.wait_for(Option::is_none) => if !self.is_open() {
                    return;
                },
                _ = open.wait_for(|open| *open) => {}
            }
        }
    }

    async fn bind(&self) -> std::io::Result<TcpListener> {
        if let Some(addr) = self.listen {
            return TcpListener::bind(addr).await;
        }
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).await {
            Ok(listener) => Ok(listener),
            // Announcements carry the port.
            Err(_) => TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await,
        }
    }

    /// Whether `seen` is passed on now.
    fn news(&self, seen: &Seen) -> bool {
        let heard = if seen.proven {
            &self.shared.proven
        } else {
            &self.shared.heard
        };
        lock(heard).news(&seen.peer, std::time::Instant::now())
    }

    /// Whether the open or accepted offer is from `ip`.
    fn in_session(&self, ip: std::net::IpAddr) -> bool {
        let session = self.shared.session.borrow();
        session.as_ref().is_some_and(|session| session.ip == ip)
    }

    fn close(&self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        if let Some(session) = self.shared.session.borrow().as_ref() {
            session.stop.cancel();
        }
    }
}

/// Also when [`LocalSend::run`] is dropped instead of stopped.
struct Running<'a>(&'a Shared);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.closing.store(true, Ordering::SeqCst);
        if let Some(session) = self.0.session.borrow().as_ref() {
            session.stop.cancel();
        }
        self.0.port.store(0, Ordering::SeqCst);
        self.0.running.store(false, Ordering::SeqCst);
    }
}
