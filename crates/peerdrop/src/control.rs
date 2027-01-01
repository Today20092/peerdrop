//! The control stream, and what every transfer shares: errors, cancelling and
//! progress.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use crate::connection::{RecvStream, SendStream};
use iroh::TransportAddr;

use crate::connection::Connection;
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
#[non_exhaustive]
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
    /// Nothing that answered speaks a version of PeerDrop that this peer offered,
    /// and no other way led to the peer. What answered did not prove its key, so
    /// it can also be another program at an old address of the peer.
    #[error("what answered there speaks no version of PeerDrop that this device offered")]
    Incompatible,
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

/// Every wish so far that changed something, in order, and what they make of
/// the whole transfer and of each item. The other peer may say the same for
/// ever: a wish that adds nothing is not kept, and none is read twice.
#[derive(Debug, Default)]
struct Stops {
    all: Vec<Arc<Stop>>,
    whole: Option<Halt>,
    named: HashMap<String, Halt>,
}

/// Of two, cancel wins; of two pauses, the first.
fn both(one: Option<Halt>, other: Option<Halt>) -> Option<Halt> {
    match (one, other) {
        (Some(Halt::Cancel), _) | (_, Some(Halt::Cancel)) => Some(Halt::Cancel),
        _ => one.or(other),
    }
}

impl Stops {
    /// Adds what `stop` changes. Whether it changed anything.
    fn add(&mut self, mut stop: Stop) -> bool {
        let halt = stop.halt;
        let done = |now: Option<Halt>| now == both(now, Some(halt)) && now.is_some();
        if done(self.whole) {
            return false;
        }
        match &mut stop.items {
            None => self.whole = both(self.whole, Some(halt)),
            Some(ids) => {
                ids.retain(|id| !done(self.named.get(id).copied()));
                if ids.is_empty() {
                    return false;
                }
                for id in ids.iter() {
                    let now = self.named.get(id).copied();
                    self.named
                        .insert(id.clone(), both(now, Some(halt)).unwrap_or(halt));
                }
            }
        }
        self.all.push(Arc::new(stop));
        true
    }
}

fn cancels_all(stops: &Stops) -> bool {
    stops.whole == Some(Halt::Cancel)
}

fn halt_of(stops: &Stops, id: &str) -> Option<Halt> {
    both(stops.whole, stops.named.get(id).copied())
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
        Self(Arc::new(watch::channel(Stops::default()).0))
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
        self.0.send_if_modified(|stops| stops.add(stop));
    }

    /// How this item was stopped, alone or with the whole transfer.
    pub(crate) fn halt_of(&self, id: &str) -> Option<Halt> {
        halt_of(&self.0.borrow(), id)
    }

    /// How this item was stopped by its name.
    pub(crate) fn halt_by_name(&self, id: &str) -> Option<Halt> {
        self.0.borrow().named.get(id).copied()
    }

    /// How the whole transfer was stopped.
    pub(crate) fn halt(&self) -> Option<Halt> {
        self.0.borrow().whole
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
        Self(watch::channel(Stops::default()).1)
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

    /// Resolves when the whole transfer is paused or cancelled. Stopping
    /// individual items leaves this pending. Use [`Self::is_cancelled`] to
    /// distinguish cancellation from a pause.
    pub async fn halted_all(&self) {
        self.until(|stops| stops.whole.is_some()).await;
    }

    /// Resolves once this item is stopped, alone or with the whole transfer.
    pub(crate) async fn halted(&self, id: &str) {
        self.until(|stops| halt_of(stops, id).is_some()).await;
    }

    /// How the whole transfer was stopped.
    pub(crate) fn halt(&self) -> Option<Halt> {
        self.0.borrow().whole
    }

    /// How this item was stopped, alone or with the whole transfer.
    pub(crate) fn halt_of(&self, id: &str) -> Option<Halt> {
        halt_of(&self.0.borrow(), id)
    }

    /// The wish after the first `seen`, which it counts. Safe to drop and call
    /// again.
    pub(crate) async fn next(&self, seen: &mut usize) -> Arc<Stop> {
        let mut stops = self.0.clone();
        let now = stops.wait_for(|stops| stops.all.len() > *seen).await;
        let Some(next) = now.ok().map(|now| now.all[*seen].clone()) else {
            return std::future::pending().await;
        };
        *seen += 1;
        next
    }

    async fn until(&self, ready: impl Fn(&Stops) -> bool) {
        let mut stops = self.0.clone();
        let ready = stops.wait_for(|stops| ready(stops)).await.is_ok();
        if !ready {
            std::future::pending::<()>().await;
        }
    }
}

/// Runs `transfer`, which holds a [`Cancel`] of `canceller`. It hears every wish
/// of `cancel`, and is cancelled once `over` resolves. It comes boxed, as it
/// is so large that a few nested ones overflow the main thread's stack, which is
/// 1 MiB on Windows.
pub(crate) async fn unless<T>(
    cancel: &Cancel,
    over: impl Future<Output = ()>,
    canceller: &Canceller,
    mut transfer: std::pin::Pin<Box<impl Future<Output = T>>>,
) -> T {
    tokio::pin!(over);
    let (mut seen, mut open) = (0, true);
    loop {
        tokio::select! {
            // A wish from before the start is there before the transfer looks.
            biased;
            stop = cancel.next(&mut seen) => canceller.stop((*stop).clone()),
            () = &mut over, if open => {
                open = false;
                canceller.cancel();
            }
            done = &mut transfer => return done,
        }
    }
}

/// What a transfer says while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// The offer is with the other peer, whose person may have to answer.
    Offered,
    /// The bytes take this way now. It comes first, and again when iroh finds a
    /// better way or loses this one.
    Path(ActivePath),
    /// Bytes move from here on.
    Accepted,
    /// How a version 2 sender spreads the accepted files over data streams, and
    /// the round trip it chose that for (docs/benchmarks/scheduling.md).
    #[non_exhaustive]
    Planned {
        round_trip: std::time::Duration,
        /// The most data streams at once.
        streams: usize,
        /// Files that go whole, or from an offset on.
        files: usize,
        ranges: usize,
        /// Streams that hold several small files.
        batches: usize,
        /// Files that shrink are compressed.
        compress: bool,
    },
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
    /// A snapshot when the operation ends on iroh. These are this endpoint's
    /// totals over the connection, including other transfers on that connection.
    #[non_exhaustive]
    Packets {
        sent: u64,
        /// QUIC packets this endpoint declared lost, including spurious losses.
        lost: u64,
        /// The last selected path, if it is still open.
        round_trip: Option<Duration>,
    },
}

/// The way a connection's bytes take.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActivePath {
    /// Straight to this address of the other peer, or of its router.
    Direct(std::net::SocketAddr),
    /// Over the relay with this URL, without a password or the like in it.
    Relay(String),
}

impl ActivePath {
    /// `None` while `conn` has no path, or one of another kind.
    pub(crate) fn of(conn: &Connection) -> Option<Self> {
        let paths = conn.paths();
        match &paths.iter().find(|path| path.selected)?.remote {
            TransportAddr::Ip(addr) => Some(Self::Direct(*addr)),
            TransportAddr::Relay(url) => Some(Self::Relay(crate::link::without_secret(url))),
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
            done = &mut work => {
                if let Some(iroh) = conn.iroh() {
                    let stats = iroh.stats();
                    let round_trip = iroh.paths().iter().find(|p| p.is_selected()).map(|p| p.rtt());
                    events.emit(Event::Packets {
                        sent: stats.sent_packets,
                        lost: stats.lost_packets,
                        round_trip,
                    });
                }
                return (done, last);
            }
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

    /// Tells the app. For an adapter of another protocol, which reports with
    /// the events that a native transfer has.
    pub fn emit(&self, event: Event) {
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
    /// `(bytes_seen, last_emitted_bytes, last_emitted_at)`
    seen: std::sync::Mutex<(u64, u64, Option<n0_future::time::Instant>)>,
    pace: Option<Pace>,
}

/// The most bytes per second over every stream of a transfer, and when the
/// next of them may go.
pub(crate) struct Pace {
    per_second: std::num::NonZeroU64,
    next: std::sync::Mutex<n0_future::time::Instant>,
}

/// A late wake-up is made up for, up to this much: a sleep wakes 1 ms late or
/// more, about 15 ms on Windows, which at a high rate is many pieces.
const CATCH_UP: Duration = Duration::from_millis(100);

impl Pace {
    pub(crate) fn new(per_second: std::num::NonZeroU64) -> Self {
        Self {
            per_second,
            next: std::sync::Mutex::new(n0_future::time::Instant::now()),
        }
    }

    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    pub(crate) fn rate(&self) -> u64 {
        self.per_second.get()
    }
    /// When a piece of `len` bytes may go, asked at `now`.
    pub(crate) fn turn(
        &self,
        len: usize,
        now: n0_future::time::Instant,
    ) -> n0_future::time::Instant {
        let mut next = crate::state::lock(&self.next);
        let at = (*next).max(now.checked_sub(CATCH_UP).unwrap_or(now));
        *next = at + Duration::from_secs_f64(len as f64 / self.per_second.get() as f64);
        at
    }
}

impl Meter {
    pub(crate) fn new(events: Events, total: Option<u64>) -> Self {
        Self {
            events,
            total,
            seen: std::sync::Mutex::default(),
            pace: None,
        }
    }

    /// Sends no faster than `per_second`, when there is one.
    pub(crate) fn paced(mut self, per_second: Option<std::num::NonZeroU64>) -> Self {
        self.pace = per_second.map(Pace::new);
        self
    }

    /// Writes `bytes` and counts them. When paced, in pieces of a quarter
    /// second at most, so a slow rate never leaves a stream silent for long
    /// (§3.4). Each piece waits its turn before it is written, so QUIC's flow
    /// control never holds more than one piece of it.
    pub(crate) async fn write(
        &self,
        out: &mut SendStream,
        bytes: bytes::Bytes,
    ) -> Result<(), iroh::endpoint::WriteError> {
        let len = bytes.len() as u64;
        self.write_as(out, bytes, len).await
    }

    /// [`write`](Self::write) for `bytes` that stand for `counted` bytes of a
    /// file, fewer or more: a packed stream (v2 §11.6) is paced by what goes
    /// on the wire, and counted by the file.
    pub(crate) async fn write_as(
        &self,
        out: &mut SendStream,
        mut bytes: bytes::Bytes,
        mut counted: u64,
    ) -> Result<(), iroh::endpoint::WriteError> {
        let Some(pace) = self.pace.as_ref().filter(|_| !bytes.is_empty()) else {
            if !bytes.is_empty() {
                out.write_chunk(bytes).await?;
            }
            self.add(counted);
            return Ok(());
        };
        let rate = pace.per_second.get();
        let piece = (rate / 4).clamp(1, crate::send::CHUNK as u64) as usize;
        while !bytes.is_empty() {
            let part = bytes.split_to(piece.min(bytes.len()));
            let now = n0_future::time::Instant::now();
            let at = pace.turn(part.len(), now);
            if at > now {
                n0_future::time::sleep(at - now).await;
            }
            let len = (part.len() as u64).min(counted);
            out.write_chunk(part).await?;
            counted -= len;
            self.add(len);
        }
        if counted > 0 {
            self.add(counted);
        }
        Ok(())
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
            .2
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(200));
        if due || self.total == Some(seen.0) {
            seen.1 = seen.0;
            seen.2 = Some(n0_future::time::Instant::now());
            self.events.emit(Event::Progress {
                done: seen.0,
                total: self.total,
            });
        }
    }

    /// Emits any unreported progress once the throttle window has elapsed, so
    /// a fast burst that then stalls or pauses still reports its true count.
    pub(crate) fn flush(&self) {
        let mut seen = crate::state::lock(&self.seen);
        let due = seen
            .2
            .is_none_or(|at| at.elapsed() >= Duration::from_millis(200));
        if due && seen.0 > seen.1 {
            seen.1 = seen.0;
            seen.2 = Some(n0_future::time::Instant::now());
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod stop_tests {
    use super::*;

    fn ids(ids: &[&str]) -> impl Iterator<Item = String> {
        ids.iter().map(|id| (*id).to_owned())
    }

    /// #36 review: a sleep that wakes 15 ms late, as on Windows, must not cut
    /// a high rate to one piece for each wake-up.
    #[test]
    fn a_high_rate_is_kept_when_each_sleep_wakes_late() {
        let (rate, piece) = (64u64 << 20, 256usize << 10);
        let start = n0_future::time::Instant::now();
        let pace = Pace {
            per_second: std::num::NonZeroU64::new(rate).unwrap(),
            next: std::sync::Mutex::new(start),
        };
        let mut now = start;
        for _ in 0..64 {
            let at = pace.turn(piece, now);
            if at > now {
                now = at + Duration::from_millis(15);
            }
        }
        // 16 MiB at 64 MiB/s: 250 ms, and one late wake-up at the end.
        let took = now - start;
        assert!(took < Duration::from_millis(300), "{took:?}");
        // Nor faster than the rate, beyond what it may catch up.
        assert!(took >= Duration::from_millis(250) - CATCH_UP, "{took:?}");
    }

    /// The other peer may say the same for ever (§6.7).
    #[test]
    fn a_wish_said_again_is_kept_once() {
        let canceller = Canceller::default();
        for _ in 0..1000 {
            canceller.pause_items(ids(&["a", "b"]), PauseReason::UserPaused);
            canceller.pause_items(ids(&["a"]), PauseReason::RoutePolicy);
            canceller.pause(PauseReason::UserPaused);
        }
        canceller.cancel_items(ids(&["b"]));
        canceller.cancel_items(ids(&["b"]));
        assert_eq!(canceller.0.borrow().all.len(), 3);
        assert_eq!(canceller.halt_of("b"), Some(Halt::Cancel));
        assert_eq!(
            canceller.halt_by_name("a"),
            Some(Halt::Pause(PauseReason::UserPaused))
        );
        assert_eq!(
            canceller.halt_of("c"),
            Some(Halt::Pause(PauseReason::UserPaused))
        );
        canceller.cancel();
        assert_eq!(canceller.halt_of("c"), Some(Halt::Cancel));
        canceller.pause_items(ids(&["c"]), PauseReason::UserPaused);
        assert_eq!(canceller.0.borrow().all.len(), 4);
    }
}
