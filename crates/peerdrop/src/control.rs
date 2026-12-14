//! The control stream, and what every transfer shares: errors, cancelling and
//! progress.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use iroh::TransportAddr;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use n0_future::StreamExt;
use tokio::sync::watch;

use crate::state::StateError;
use crate::v2::PauseReason;
use crate::wire::{DeclineReason, Frames, Message, WireError};

/// How long a peer may take over a message that needs no person.
pub(crate) const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a cancel waits for the receiver's word (§3.2), and how long a
/// receiver keeps the connection for the sender to read `complete`.
pub(crate) const LAST_WORD: Duration = Duration::from_secs(15);

/// Why a session ended early.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("the connection was lost: {0}")]
    Connection(String),
    #[error("the other peer broke the protocol: {0}")]
    Protocol(#[from] WireError),
    #[error("the other peer sent a message that does not belong here")]
    Unexpected,
    #[error("the other peer did not answer in time")]
    Timeout,
    #[error("the other peer declined: {0:?}")]
    Declined(DeclineReason),
    #[error("the other peer does not support {0}")]
    Unsupported(&'static str),
    /// The route policies (v2 §5) leave no way to go, or none any more.
    #[error("no route that both devices allow: {0}")]
    NoRoute(&'static str),
    /// Another key than the one that was paired has this name. Nothing was
    /// paired: a person has to check which one is right (v2 §11.3).
    #[error(
        "`{0}` is paired with another key: that device was set up anew, or another one pretends to be it"
    )]
    KeyChanged(String),
    /// The share behind this link changed or forgot the delivery asked for, so
    /// taking what it offers now may make second copies (§3.7).
    #[error("the sender no longer has that delivery")]
    DeliveryGone,
    #[error("cancelled")]
    Cancelled,
    /// This side paused the whole transfer, and the other peer can only notice
    /// that the connection ended (v2 §4.3).
    #[error("paused")]
    Paused,
    #[error(transparent)]
    State(#[from] StateError),
    #[error("{0}")]
    Invalid(String),
}

impl Error {
    /// Keeps the cause: "connection lost" alone helps nobody.
    pub(crate) fn connection(error: impl std::error::Error) -> Self {
        let mut text = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            let cause_text = cause.to_string();
            if !text.ends_with(&cause_text) {
                text = format!("{text}: {cause_text}");
            }
            source = cause.source();
        }
        Self::Connection(text)
    }
}

/// How an item is stopped. `Cancel` wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Halt {
    Pause(PauseReason),
    Cancel,
}

/// One wish to stop the whole transfer (`None`), or these items of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stop {
    pub(crate) halt: Halt,
    pub(crate) items: Option<BTreeSet<String>>,
}

/// Every wish so far, in order.
type Stops = Vec<Arc<Stop>>;

fn cancels_all(stops: &Stops) -> bool {
    let all = |s: &Arc<Stop>| s.halt == Halt::Cancel && s.items.is_none();
    stops.iter().any(all)
}

fn halt_among<'a>(stops: impl Iterator<Item = &'a Arc<Stop>>) -> Option<Halt> {
    stops
        .map(|stop| stop.halt)
        .reduce(|one, other| if one == Halt::Cancel { one } else { other })
}

fn halt_of(stops: &Stops, id: &str) -> Option<Halt> {
    let named = |s: &&Arc<Stop>| s.items.as_ref().is_none_or(|ids| ids.contains(id));
    halt_among(stops.iter().filter(named))
}

/// Stops transfers, or some of their items: give each transfer a [`Cancel`]
/// from here.
///
/// Only a v2 transfer can be paused, or stopped in part; v1 passes over those
/// wishes. One that comes before the other peer accepted waits until then. To go
/// on with what was paused, send those items again with the same `delivery_id`.
#[derive(Debug, Clone)]
pub struct Canceller(Arc<watch::Sender<Stops>>);

/// A transfer's side of a [`Canceller`].
#[derive(Debug, Clone)]
pub struct Cancel(watch::Receiver<Stops>);

impl Default for Canceller {
    fn default() -> Self {
        Self(Arc::new(watch::channel(Stops::new()).0))
    }
}

impl Canceller {
    pub fn cancel(&self) {
        self.add(Halt::Cancel, None);
    }

    /// Stops these items for good, and deletes what arrived of them. One that
    /// is saved already stays.
    pub fn cancel_items(&self, ids: impl IntoIterator<Item = String>) {
        self.add(Halt::Cancel, Some(ids.into_iter().collect()));
    }

    /// Stops the transfer, and keeps what arrived.
    pub fn pause(&self, reason: PauseReason) {
        self.add(Halt::Pause(reason), None);
    }

    /// Stops these items, and keeps what arrived of them.
    pub fn pause_items(&self, ids: impl IntoIterator<Item = String>, reason: PauseReason) {
        self.add(Halt::Pause(reason), Some(ids.into_iter().collect()));
    }

    fn add(&self, halt: Halt, items: Option<BTreeSet<String>>) {
        // No items are not the whole transfer.
        if items.as_ref().is_none_or(|ids| !ids.is_empty()) {
            self.stop(Stop { halt, items });
        }
    }

    pub(crate) fn stop(&self, stop: Stop) {
        self.0.send_modify(|stops| stops.push(Arc::new(stop)));
    }

    /// How this item was stopped, alone or with the whole transfer.
    pub(crate) fn halt_of(&self, id: &str) -> Option<Halt> {
        halt_of(&self.0.borrow(), id)
    }

    /// How this item was stopped by its name.
    pub(crate) fn halt_by_name(&self, id: &str) -> Option<Halt> {
        let named = |s: &&Arc<Stop>| s.items.as_ref().is_some_and(|ids| ids.contains(id));
        halt_among(self.0.borrow().iter().filter(named))
    }

    /// How the whole transfer was stopped.
    pub(crate) fn halt(&self) -> Option<Halt> {
        halt_among(self.0.borrow().iter().filter(|s| s.items.is_none()))
    }

    #[must_use]
    pub fn token(&self) -> Cancel {
        Cancel(self.0.subscribe())
    }
}

impl Cancel {
    /// For a transfer nobody cancels.
    #[must_use]
    pub fn never() -> Self {
        Self(watch::channel(Stops::new()).1)
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        cancels_all(&self.0.borrow())
    }

    /// Resolves once all of it is cancelled; never, if its [`Canceller`] is
    /// gone.
    pub async fn cancelled(&self) {
        self.until(cancels_all).await;
    }

    /// Resolves once this item is stopped, alone or with the whole transfer.
    pub(crate) async fn halted(&self, id: &str) {
        self.until(|stops| halt_of(stops, id).is_some()).await;
    }

    /// The wish after the first `seen`, which it counts. Safe to drop and call
    /// again.
    pub(crate) async fn next(&self, seen: &mut usize) -> Arc<Stop> {
        let stops = self.until(|stops| stops.len() > *seen).await;
        let next = stops[*seen].clone();
        *seen += 1;
        next
    }

    async fn until(&self, ready: impl Fn(&Stops) -> bool) -> Stops {
        let mut stops = self.0.clone();
        if let Ok(now) = stops.wait_for(|stops| ready(stops)).await {
            return now.clone();
        }
        std::future::pending().await
    }
}

/// Runs `transfer`, which holds a [`Cancel`] of `canceller`. It hears every wish
/// of `cancel`, and is cancelled once `unpaired` resolves. It comes boxed, as it
/// is so large that a few nested ones overflow the main thread's stack, which is
/// 1 MiB on Windows.
pub(crate) async fn unless<T>(
    cancel: &Cancel,
    unpaired: impl Future<Output = ()>,
    canceller: &Canceller,
    mut transfer: std::pin::Pin<Box<impl Future<Output = T>>>,
) -> T {
    tokio::pin!(unpaired);
    let (mut seen, mut trusted) = (0, true);
    loop {
        tokio::select! {
            // A wish from before the start is there before the transfer looks.
            biased;
            stop = cancel.next(&mut seen) => canceller.stop((*stop).clone()),
            () = &mut unpaired, if trusted => {
                trusted = false;
                canceller.cancel();
            }
            done = &mut transfer => return done,
        }
    }
}

/// What a transfer says while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The offer is with the other peer, whose person may have to answer.
    Offered,
    /// The bytes take this way now. It comes first, and again when iroh finds a
    /// better way or loses this one.
    Path(ActivePath),
    /// Bytes move from here on.
    Accepted,
    /// A file goes on from an earlier attempt: this many bytes are not sent
    /// again.
    Resumed(u64),
    Progress {
        done: u64,
        /// `None` when an item has no known length.
        total: Option<u64>,
    },
    /// Every byte is over; the receiver still saves.
    AllSent,
}

/// The way a connection's bytes take.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivePath {
    /// Straight to this address of the other peer, or of its router.
    Direct(std::net::SocketAddr),
    /// Over the relay with this URL.
    Relay(String),
}

impl ActivePath {
    /// `None` while `conn` has no path, or one of another kind.
    fn of(conn: &Connection) -> Option<Self> {
        let paths = conn.paths();
        match paths.iter().find(|path| path.is_selected())?.remote_addr() {
            TransportAddr::Ip(addr) => Some(Self::Direct(*addr)),
            TransportAddr::Relay(url) => Some(Self::Relay(url.to_string())),
            _ => None,
        }
    }
}

/// Runs `work` and tells `events` which way `conn` takes meanwhile. Also
/// returns the last one.
pub(crate) async fn follow<T>(
    conn: &Connection,
    events: &Events,
    work: impl Future<Output = T>,
) -> (T, Option<ActivePath>) {
    let mut changes = conn.path_events();
    let mut last = None;
    tokio::pin!(work);
    loop {
        let now = ActivePath::of(conn);
        if now.is_some() && now != last {
            last.clone_from(&now);
            now.into_iter()
                .for_each(|path| events.emit(Event::Path(path)));
        }
        tokio::select! {
            done = &mut work => return (done, last),
            Some(_) = changes.next() => {}
        }
    }
}

/// Where a transfer's [`Event`]s go. Called from the transfer: return fast.
#[derive(Clone)]
pub struct Events(Arc<dyn Fn(Event) + Send + Sync>);

impl Events {
    pub fn new(f: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub(crate) fn emit(&self, event: Event) {
        (self.0)(event);
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new(|_| {})
    }
}

/// Hears a number of bytes while work goes on.
pub(crate) type Count<'a> = &'a (dyn Fn(u64) + Sync);

/// The bytes that moved, told at most five times a second.
pub(crate) struct Meter {
    events: Events,
    total: Option<u64>,
    seen: std::sync::Mutex<(u64, Option<n0_future::time::Instant>)>,
}

impl Meter {
    pub(crate) fn new(events: Events, total: Option<u64>) -> Self {
        Self {
            events,
            total,
            seen: std::sync::Mutex::default(),
        }
    }

    pub(crate) fn resumed(&self, offset: u64) {
        if offset > 0 {
            self.events.emit(Event::Resumed(offset));
        }
    }

    /// The bytes that moved so far.
    pub(crate) fn done(&self) -> u64 {
        crate::state::lock(&self.seen).0
    }

    pub(crate) fn add(&self, bytes: u64) {
        let mut seen = crate::state::lock(&self.seen);
        seen.0 += bytes;
        let due = seen
            .1
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(200));
        if due || self.total == Some(seen.0) {
            seen.1 = Some(n0_future::time::Instant::now());
            self.events.emit(Event::Progress {
                done: seen.0,
                total: self.total,
            });
        }
    }
}

/// One end of the control stream.
pub(crate) struct Control {
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
}

impl Control {
    pub(crate) async fn open(conn: &Connection) -> Result<Self, Error> {
        let (send, recv) = conn.open_bi().await.map_err(Error::connection)?;
        Ok(Self::new(send, recv))
    }

    pub(crate) async fn accept(conn: &Connection) -> Result<Self, Error> {
        let (send, recv) = conn.accept_bi().await.map_err(Error::connection)?;
        Ok(Self::new(send, recv))
    }

    fn new(send: SendStream, recv: RecvStream) -> Self {
        Self {
            send,
            recv,
            frames: Frames::default(),
        }
    }

    pub(crate) async fn say(&mut self, message: &Message) -> Result<(), Error> {
        let frame = message.frame()?;
        self.send.write_all(&frame).await.map_err(Error::connection)
    }

    /// The next message. Safe to drop and call again: what was read stays.
    pub(crate) async fn hear(&mut self, limit: usize) -> Result<Message, Error> {
        loop {
            if let Some(message) = self.frames.next(limit)? {
                return Ok(message);
            }
            // §3.1: a long frame is read in small steps.
            let chunk = self.recv.read_chunk(16 * 1024).await;
            match chunk.map_err(Error::connection)? {
                Some(bytes) => self.frames.push(&bytes),
                None if self.frames.is_empty() => {
                    return Err(Error::Connection("the other peer hung up".into()));
                }
                None => return Err(WireError::Malformed.into()),
            }
        }
    }

    /// [`hear`](Self::hear), but not forever.
    pub(crate) async fn reply(&mut self, limit: usize) -> Result<Message, Error> {
        n0_future::time::timeout(REPLY_TIMEOUT, self.hear(limit))
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// No more messages from this end.
    pub(crate) fn finish(&mut self) {
        let _ = self.send.finish();
    }
}
