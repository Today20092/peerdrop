//! Find and pair with [KDE Connect](https://kdeconnect.kde.org) devices on the
//! local network, protocol version 8, and exchange files with them. The rules
//! this crate keeps are in `docs/bindings/adapter-crates.md`.
//!
//! [`KdeConnect::run`] listens, announces and answers, and nothing is open
//! before it starts or after it ends. Every connection is TLS and direct.
//!
//! # Pairing
//!
//! Before a file can go either way, two devices pair. Both screens show the same
//! 8 characters and both people say yes. [`Host::pairing`] asks here, whichever
//! side began, and shows [`PAIR_ONLY_WHERE_YOU_TRUST`] beside them: KDE
//! Connect's protocol makes the code short, so it is no proof against everybody
//! on that network. The app then saves a [`Paired`]. From then on a device with
//! its ID has to prove that it has the same certificate, or it is refused.
//!
//! # Files
//!
//! Only with a paired device that is connected. [`KdeConnect::send`] offers one
//! file after the other. Each nonempty file waits on its own port, where only
//! that device gets it. An empty file needs only the offer.
//! KDE Connect has no receipt: a file that went out whole is
//! [`SendEnd::Unconfirmed`](peerdrop::SendEnd::Unconfirmed), never more.
//!
//! A device that sends several files names one at a time, with the number and
//! the size of all. So [`Host::incoming`] asks once, about an [`Offer`] that
//! knows the first name only. The yes is for that many files with that many
//! bytes in all from this connection, and ends at whichever comes first. What
//! comes past it is refused. [`Host::arriving`] hears each name, and
//! [`Destination::prepare`](peerdrop::Destination::prepare) is called for each
//! selected file, when its turn comes.
//!
//! - One receive at a time. An offer of another device meanwhile is not taken.
//! - A name is one checked part without a folder, the size is known, and the
//!   port is one from 1716 to 1764. Anything else is passed over.
//! - Each file comes over TLS from the address and with the certificate of that
//!   device. No more is read than was offered, a shorter or longer one is
//!   discarded, and so is one that stalls for 30 s.
//! - A refused file is left where it is: this side connects to it and leaves
//!   before its first byte. Without that KDE Connect offers nothing else.
//! - An empty file is made from its offer, as KDE Connect does. KDE Connect
//!   25.12.3 offers no file after an empty one of its own: put it last there.
//! - The wish of a device that a file is opened here is not looked at.
//!
//! # Limits on strangers
//!
//! While it runs, everyone on the network can read this device's name, ID and
//! kind, connect to it and ask to pair. Nothing else that an unpaired device
//! says is looked at.
//!
//! - One question at a time. It ends after 25 s, as KDE Connect's own does after
//!   about 30 s. [`KdeConnect::pair`] takes the place of a stranger's.
//! - Three questions of one address without a yes lock its requests for up to 10
//!   minutes. After twenty from all together, one more is taken every 30 s.
//! - 32 connections are set up at once, in 10 s each, and a new one takes the
//!   place of the oldest. One address has 8 at most, also those that this device
//!   called, and 12 new ones in 5 s. Of the unpaired devices that are connected, a new
//!   one takes the place of the oldest after 16.
//! - An announcement is answered only to the address that it came from, on ports
//!   1716 to 1764, 8 at once and 3 for one address in 5 s. A new call replaces
//!   the oldest pending call when all 8 are busy.
//! - A line has 8 KiB at most before TLS and 64 KiB after.
//!
//! An ID is no proof of who a device is before it is paired. While an unpaired
//! device is connected, another one with its ID is refused. KDE Connect does the
//! same. The code would normally not match, so compare it.
//!
//! `Debug` of sightings prints names and addresses: keep it out of logs that
//! leave the device.
//!
//! # Not supported
//!
//! - Folders, texts and links.
//! - Any other feature of KDE Connect, and protocol version 7.
//! - Discovery by mDNS or Bluetooth, IPv6, and a device that is not on a local
//!   network of this one. [`KdeConnect::call`] reaches one that hears no
//!   broadcast.
//! - Browsers.

#![cfg(not(target_family = "wasm"))]

mod gate;
mod link;
mod net;
mod receive;
mod run;
mod send;
#[cfg(test)]
mod tests;
mod tls;
mod wire;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::wire::{DeclineReason, DeviceKind, Item};
use peerdrop::{Accepted, Cancel, Events, Outgoing};
use tokio::sync::{Notify, mpsc, oneshot};

pub use receive::{ReceiveReport, Received};
pub use send::{SendReport, Sent};
pub use tls::Identity;

/// The protocol's port, for announcements (UDP) and connections (TCP).
pub const PORT: u16 = 1716;
/// The ports that KDE Connect uses, which its users open in a firewall.
const PORTS: RangeInclusive<u16> = PORT..=1764;
const QUIET: Duration = Duration::from_secs(30);
/// How long a pairing may take.
const ANSWER: Duration = Duration::from_secs(25);
/// How long a question about files stays open.
const ASK: Duration = Duration::from_secs(3 * 60);
/// How long a transfer may go without progress.
const IDLE: Duration = Duration::from_secs(30);
const PROGRESS_EVERY: Duration = Duration::from_millis(200);
/// The most files together.
const MAX_FILES: usize = 32 * 1024;

/// What an app shows beside the code of a [`PairQuestion`].
pub const PAIR_ONLY_WHERE_YOU_TRUST: &str = "Pair only on a network you trust.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a device describes itself. Never proof of who it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Up to 32 characters go over, without `"',;:.!?()[]<>`. KDE Connect wants
    /// another device's name shown in quotes, as the other side chose it.
    pub name: String,
    pub kind: DeviceKind,
}

/// A device that is connected. It showed that it holds the key of its
/// certificate, and no more unless it is `paired`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Seen {
    pub id: String,
    /// The hex SHA-256 of its certificate.
    pub fingerprint: String,
    /// What it calls itself, cleaned, or the start of its ID. Display only.
    pub info: Profile,
    pub addr: SocketAddr,
    /// Whether [`Host::paired`] gave this ID with this fingerprint.
    pub paired: bool,
}

/// What an app saves of a device that it paired with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub id: String,
    pub fingerprint: String,
    /// What it called itself then. Display only.
    pub name: String,
}

/// Whether to pair with a device.
#[derive(Clone)]
#[non_exhaustive]
pub struct PairQuestion {
    pub device: Seen,
    /// 8 characters. Yes is right only if the other screen shows the same.
    pub code: String,
    /// [`KdeConnect::pair`] began it, not the other device.
    pub asked_here: bool,
}

impl std::fmt::Debug for PairQuestion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairQuestion")
    }
}

/// Files that a paired device wants to send.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Offer {
    pub id: String,
    pub device: Seen,
    /// The first file, with a checked name as its `path` and a `size`. The name
    /// is still the sender's word, and hidden characters can make a program look
    /// like a picture: show it through [`peerdrop::path::visible`].
    pub first: Item,
    /// How many files the device says it sends, with the first. Say that the
    /// other names are not known yet.
    pub count: usize,
    /// The bytes of all of them, as the device says.
    pub total: u64,
}

/// Why something did not work. No variant holds a name, an address or a code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("no such device is connected")]
    NotConnected,
    #[error("the device is not paired")]
    NotPaired,
    #[error("the other device said no")]
    Declined,
    #[error("the person here said no")]
    Refused,
    #[error("another pairing took its place, or a transfer runs already")]
    Busy,
    #[error("the other device took too long, or nobody answered in time")]
    Timeout,
    #[error("the connection was lost")]
    Network,
    #[error("the pairing could not be saved")]
    NotSaved,
    #[error("the certificate is not that of the device")]
    WrongDevice,
    #[error("KDE Connect cannot carry this: {0}")]
    Unsupported(&'static str),
    #[error("a file could not be read, or is not what was offered")]
    Source,
    #[error("the device sent more than it said")]
    TooMuch,
    #[error("the other side's message is unreadable")]
    Unreadable,
    #[error("the identity is unusable")]
    Identity,
    #[error("this device cannot listen: {0:?}")]
    Listen(std::io::ErrorKind),
    #[error("it runs already")]
    Running,
    #[error("it does not run")]
    NotRunning,
}

/// What an app decides and keeps. All but [`pairing`](Self::pairing) and
/// [`incoming`](Self::incoming) are called between other work and have to return
/// soon.
pub trait Host: Send + Sync + 'static {
    /// How this device shows itself. Asked for each message that says it.
    fn profile(&self) -> Profile;

    /// This device's own address on each local network, with the length of its
    /// prefix, as [`peerdrop::nearby::networks`] gives them. Announcements go
    /// there. Empty: no broadcast, and only devices that know the address find
    /// it.
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)>;

    /// The fingerprint saved for the device `id`. `None`: not paired. Also asked
    /// twice a second during a transfer, which ends with the pairing.
    fn paired(&self, id: &str) -> Option<String>;

    /// Both sides said yes. Returns whether it is saved for good: only then does
    /// the other device hear so.
    fn save(&self, paired: Paired) -> bool;

    /// The pairing with the device `id` is over. Forget it. Also called when one
    /// side asks to pair anew, and by [`KdeConnect::unpair`], so perhaps for a
    /// device that is forgotten already.
    fn unpaired(&self, id: &str);

    /// A device connected, connected anew, or is now paired.
    fn seen(&self, seen: Seen);

    /// The device `id` is not connected any more.
    fn lost(&self, id: &str);

    /// Asks the person whether to pair. They compare the code with the other
    /// screen, also when they began it here. `gone` is cancelled once the
    /// question is over, and the future dropped if it gave no answer by then.
    fn pairing(&self, question: PairQuestion, gone: Cancel) -> BoxFuture<bool>;

    /// Asks the person about files of a paired device. Nothing is fetched
    /// without a yes. `gone` is cancelled, and the future dropped, when the
    /// device or this side gives up meanwhile. [`Accepted::items`] selects files
    /// by zero-based decimal ID in arrival order. [`Accepted::cancel`] stops the transfer.
    fn incoming(&self, offer: Offer, gone: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>>;

    /// The next file of an accepted offer, also the first one: its name was not
    /// known at the yes.
    fn arriving(&self, offer: &str, item: &Item);

    /// A receive that was accepted is over. Called once for each.
    fn finished(&self, offer: String, report: ReceiveReport);
}

/// This device as a KDE Connect device. Clones share it.
#[derive(Clone)]
pub struct KdeConnect {
    shared: Arc<Shared>,
    net: Net,
}

/// Where it listens and calls. Tests change it.
#[derive(Clone)]
struct Net {
    listen: Option<SocketAddr>,
    /// Where it hears announcements.
    udp: SocketAddr,
    /// Where it sends them.
    announce: u16,
    /// How often, after the first few.
    quiet: Duration,
    /// What it calls back.
    ports: RangeInclusive<u16>,
    answer: Duration,
    /// Where files wait to be fetched.
    payload: RangeInclusive<u16>,
    ask: Duration,
    idle: Duration,
}

struct Shared {
    identity: Identity,
    /// The TCP port while it runs, else 0.
    port: AtomicU16,
    announce: Notify,
    /// Who is called by address.
    called: Mutex<Vec<Ipv4Addr>>,
    /// To the run, while there is one.
    orders: Mutex<Option<mpsc::Sender<Order>>>,
    /// Kept over a stop and a new run.
    tries: Mutex<gate::Tries>,
}

enum Order {
    Pair(String, oneshot::Sender<Result<Paired, Error>>),
    Unpair(String, oneshot::Sender<()>),
    Link(String, oneshot::Sender<Result<Link, Error>>),
    Send(send::Job),
}

/// The connection to a paired device, for a transfer.
struct Link {
    seen: Seen,
    /// This device's own address on it.
    at: IpAddr,
    out: mpsc::Sender<String>,
    /// It closed.
    gone: Cancel,
}

impl KdeConnect {
    #[must_use]
    pub fn new(identity: Identity) -> Self {
        Self {
            shared: Arc::new(Shared {
                identity,
                port: AtomicU16::new(0),
                announce: Notify::new(),
                called: Mutex::default(),
                orders: Mutex::default(),
                tries: Mutex::default(),
            }),
            net: Net {
                listen: None,
                udp: (Ipv4Addr::UNSPECIFIED, PORT).into(),
                announce: PORT,
                quiet: QUIET,
                ports: PORTS,
                answer: ANSWER,
                // The protocol names 1739 as the first one for files.
                payload: 1739..=*PORTS.end(),
                ask: ASK,
                idle: IDLE,
            },
        }
    }

    /// Takes connections here, instead of on the first free port from [`PORT`]
    /// to 1764 on every IPv4 address. KDE Connect calls no other ports.
    #[must_use]
    pub fn listen_on(mut self, addr: SocketAddr) -> Self {
        self.net.listen = Some(addr);
        self
    }

    /// The TCP port it listens on, while it runs.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        Some(self.shared.port.load(Ordering::SeqCst)).filter(|port| *port != 0)
    }

    /// Announces at once: the network changed, or the person looks for a device.
    pub fn announce_now(&self) {
        self.shared.announce.notify_one();
    }

    /// From now on announces to this address too, for a network that carries no
    /// broadcast. It has to be a private one.
    pub fn call(&self, device: Ipv4Addr) {
        let mut called = lock(&self.shared.called);
        if net::is_local(device) && !called.contains(&device) {
            called.push(device);
        }
        drop(called);
        self.announce_now();
    }

    /// Asks the connected device `id` to pair, and the person here through
    /// [`Host::pairing`]. Returns when both said yes and it is saved, or at the
    /// first no. A pairing that was there is over at once, as it is for the other
    /// device. Dropping the future does not take the request back.
    pub async fn pair(&self, id: &str) -> Result<Paired, Error> {
        let (reply, answer) = oneshot::channel();
        self.order(Order::Pair(id.to_owned(), reply)).await?;
        answer.await.unwrap_or(Err(Error::NotRunning))
    }

    /// Tells the device `id`, if it is connected, that the pairing is over, and
    /// calls [`Host::unpaired`].
    pub async fn unpair(&self, id: &str) -> Result<(), Error> {
        let (reply, answer) = oneshot::channel();
        self.order(Order::Unpair(id.to_owned(), reply)).await?;
        answer.await.map_err(|_| Error::NotRunning)
    }

    /// Sends `items` to the paired and connected device `id`, one after the
    /// other. Only files with a single name and a known size: the rest is refused
    /// before anybody is contacted. One send at a time to a device. Dropping the
    /// future stops it. Events: `Offered`, then `Path`, `Accepted`, `Progress`
    /// and `AllSent`.
    pub async fn send(
        &self,
        id: &str,
        items: Vec<Outgoing>,
        cancel: Cancel,
        events: Events,
    ) -> SendReport {
        let mut report = SendReport::new(&items);
        let sent = async {
            let files = send::files(&items)?;
            let (reply, answer) = oneshot::channel();
            let job = send::Job {
                id: id.to_owned(),
                files,
                report: report.clone(),
                cancel,
                events,
                reply,
            };
            self.order(Order::Send(job)).await?;
            answer.await.map_err(|_| Error::NotRunning)
        };
        match sent.await {
            Ok(report) => report,
            Err(error) => {
                report.error = Some(error);
                report
            }
        }
    }

    async fn link(&self, id: &str) -> Result<Link, Error> {
        let (reply, answer) = oneshot::channel();
        self.order(Order::Link(id.to_owned(), reply)).await?;
        answer.await.unwrap_or(Err(Error::NotRunning))
    }

    async fn order(&self, order: Order) -> Result<(), Error> {
        let orders = lock(&self.shared.orders).clone();
        let orders = orders.ok_or(Error::NotRunning)?;
        orders.send(order).await.map_err(|_| Error::NotRunning)
    }

    /// Listens, announces and answers until `stop` is cancelled. Then it takes
    /// an open question back, says so to the other device, ends the transfers,
    /// waits until their unfinished files are discarded, and closes every
    /// connection and port before it returns. Dropping it closes them too, but
    /// can leave an unfinished file to the destination.
    pub async fn run(&self, host: Arc<dyn Host>, stop: Cancel) -> Result<(), Error> {
        let (orders, taken) = mpsc::channel(8);
        {
            let mut running = lock(&self.shared.orders);
            if running.is_some() {
                return Err(Error::Running);
            }
            *running = Some(orders);
        }
        let _running = Running(&self.shared);
        run::run(self, host, stop, taken).await
    }
}

/// Also when [`KdeConnect::run`] is dropped instead of stopped.
struct Running<'a>(&'a Shared);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.port.store(0, Ordering::SeqCst);
        *lock(&self.0.orders) = None;
    }
}
