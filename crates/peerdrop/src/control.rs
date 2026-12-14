//! The control stream, and what every transfer shares: errors, cancelling and
//! progress.

use std::sync::Arc;
use std::time::Duration;

use iroh::TransportAddr;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use n0_future::StreamExt;
use tokio::sync::watch;

use crate::state::StateError;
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

/// Stops transfers: give each one a [`Cancel`] from here.
#[derive(Debug, Clone)]
pub struct Canceller(Arc<watch::Sender<bool>>);

/// A transfer's side of a [`Canceller`].
#[derive(Debug, Clone)]
pub struct Cancel(watch::Receiver<bool>);

impl Default for Canceller {
    fn default() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }
}

impl Canceller {
    pub fn cancel(&self) {
        self.0.send_replace(true);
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
        Self(watch::channel(false).1)
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once cancelled; never, if its [`Canceller`] is gone.
    pub async fn cancelled(&self) {
        let mut seen = self.0.clone();
        if seen.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Runs `transfer`, which holds a [`Cancel`] of `canceller`, and cancels it
/// once `stopped` resolves. It comes boxed, as it is so large that a few nested
/// ones overflow the main thread's stack, which is 1 MiB on Windows.
pub(crate) async fn unless<T>(
    stopped: impl Future<Output = ()>,
    canceller: &Canceller,
    mut transfer: std::pin::Pin<Box<impl Future<Output = T>>>,
) -> T {
    tokio::select! {
        done = &mut transfer => done,
        () = stopped => {
            canceller.cancel();
            transfer.await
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
