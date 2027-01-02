//! A session that carries many transfers, from both sides, over one connection
//! (§4.2). Each has a control stream of its own, so one that fails, stalls or
//! stops leaves the others alone.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{ControllerFactory, QuicTransportConfig};

use crate::connection::Connection;
use n0_future::boxed::BoxFuture;
use n0_future::time::{Instant, sleep_until, timeout};
use n0_future::{FuturesUnordered, StreamExt};
use tokio::sync::{Semaphore, SemaphorePermit, watch};

use super::client::protocol_error;
use super::route::{Ours, is_local};
use super::serve::{Handled, OFFERS, Serving, opens, status};
use super::session::{Control, broken};
use super::streams::{Inboxes, Reader, Streams, UNFINISHED};
use super::{
    Chosen, Close, Decline, Extension, Limits, Message, Negotiated, PairedPeer, capability,
    status as found,
};
use crate::client::{Answer, FetchOptions, SendOptions};
use crate::control::{Error, LAST_WORD, REPLY_TIMEOUT};
use crate::receive::ReceiveReport;
use crate::send::{Outgoing, SendReport};
use crate::serve::{Host, Incoming, Slot};
use crate::state::{Memory, State, lock};
use crate::token::Secret;
use crate::wire::DeclineReason;

/// The most operations that the other peer may start in one session: every id
/// is remembered until its end.
const OPERATIONS: usize = 10_000;
/// How long the other peer has to finish a stream that is over.
const FAREWELL: Duration = Duration::from_secs(5);
/// How long an app has to say whether it holds a file (§11.11).
#[cfg(feature = "unstable-hold")]
const HOLD_ANSWER: Duration = Duration::from_secs(10);
/// The most that may be on its way in one stream. noq ends the connection once
/// a stream holds more than 1024 parts with holes between them, and a burst of
/// loss makes a hole per two packets of 1200 bytes, so more than about 2.3 MB
/// is not safe (n0-computer/noq#891). It allows 20 MiB/s at 100 ms.
pub(crate) const WINDOW: u32 = 2 << 20;
/// How many data streams one transfer has at once. Each holds at most
/// [`WINDOW`], so this many of them allow 160 MiB/s at 100 ms. 16 and 32 were
/// no faster (docs/benchmarks/long-distance.md).
const STREAMS: u32 = Limits::OURS.max_concurrent_streams as u32;

/// Aggregate QUIC send window for one transfer, matching `receive_window` so
/// `STREAMS` parallel streams do not share a single 2 MiB send budget while
/// `stream_receive_window` stays at `WINDOW` (2 MiB, n0-computer/noq#891).
const SEND_WINDOW: u64 = (STREAMS * WINDOW) as u64;

/// The same limits for the binding without iroh.
#[cfg(feature = "lan-quic")]
pub(crate) const ROOM: u32 = STREAMS * WINDOW;
#[cfg(feature = "lan-quic")]
pub(crate) const WAITING: u32 = UNFINISHED as u32;

/// Use PeerDrop's BBR controller when an app sets its own QUIC windows or
/// keep-alive interval. [`transport`] already includes it.
///
/// ```
/// let config = iroh::endpoint::QuicTransportConfig::builder()
///     .congestion_controller_factory(peerdrop::v2::congestion())
///     .build();
/// ```
pub fn congestion() -> Arc<dyn ControllerFactory + Send + Sync> {
    Arc::new(crate::congestion::IdleAware)
}

/// What an endpoint needs that carries PeerDrop, for a program that makes its
/// own. A `Node` has it already.
///
/// BBR, not CUBIC, which reads every lost packet as congestion: on a busy PC,
/// 10 MB over loopback went from 8-40 s to 2-3 s.
pub fn transport() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        // Stream 0 and the operations of §4.2, with room to see one too many.
        .max_concurrent_bidi_streams(8u32.into())
        // As many as may wait with an unfinished header, and more than those
        // that bring files at once.
        .max_concurrent_uni_streams((UNFINISHED as u32).into())
        .stream_receive_window(WINDOW.into())
        // Of one transfer. A session makes more room for more of them (§4.2).
        .receive_window((STREAMS * WINDOW).into())
        // Match the aggregate receive window of one transfer while keeping
        // peers with larger windows bounded.
        .send_window(SEND_WINDOW)
        .keep_alive_interval(Duration::from_secs(10))
        .congestion_controller_factory(congestion())
        .build()
}

/// A file this large fills the window of its stream many times over.
const LARGE: u64 = 4 * WINDOW as u64;
/// Below this round trip one stream allows 100 MiB/s or more, and reading the
/// files first would gain nothing.
const FAR: Duration = Duration::from_millis(20);
const NEAR_STREAMS: u64 = 4;
/// The other peer waits 30 s for an offer (§3.4).
pub(super) const DIGESTS: Duration = Duration::from_secs(15);

/// How many streams of one transfer to have at once. Near, a few fill the
/// network, and more of them only cost the disk and processor time (a folder of
/// 10 MiB files took a sixth longer over 8 than over 4).
pub(super) fn lanes(rtt: Duration, allowed: u64) -> usize {
    let most = if rtt < FAR { NEAR_STREAMS } else { allowed };
    allowed.min(most) as usize
}

/// How long to read the large files of a first offer for their digests while the
/// other peer waits for it.
pub(super) fn digests_pay(
    rtt: Duration,
    negotiated: &Negotiated,
    items: &[Outgoing],
) -> Option<Duration> {
    Some(digests_worth(rtt, negotiated, items)?.min(DIGESTS))
}

/// How long it pays to read them, if nobody waits. With a digest, a file comes
/// in ranges over all the streams (§7.4). Without, it has one stream, and so one
/// [`WINDOW`] for each round trip.
///
/// At most a quarter of the time that the largest file needs on one stream.
/// `None` where it does not pay: the peer is near, there are files enough for
/// all the streams, or ranges would lose the compression.
pub(super) fn digests_worth(
    rtt: Duration,
    negotiated: &Negotiated,
    items: &[Outgoing],
) -> Option<Duration> {
    let large = items.iter().filter(|o| is_large(o));
    let sizes: Vec<u64> = large.filter_map(|o| o.item.size).collect();
    let largest = *sizes.iter().max()?;
    let streams = negotiated.limits().max_concurrent_streams;
    if rtt < FAR
        || sizes.len() as u64 >= streams
        || !negotiated.has(capability::BAO_RANGES)
        || negotiated.has(capability::X_COMPRESS_ZSTD)
    {
        return None;
    }
    let trips = largest as f64 / f64::from(WINDOW);
    Some(rtt.mul_f64(trips / 4.0))
}

/// Whether a file gains from a digest on a far connection, and has none yet.
pub(super) fn is_large(outgoing: &Outgoing) -> bool {
    outgoing.item.blake3.is_none() && fills_a_window(outgoing)
}

pub(super) fn fills_a_window(outgoing: &Outgoing) -> bool {
    outgoing.item.size.is_some_and(|size| size >= LARGE)
}

/// The round trip of the path in use, or of the best one before that is known.
pub(super) fn round_trip(conn: &Connection) -> Duration {
    let paths = conn.paths();
    let used = paths.iter().find(|path| path.selected);
    let rtt = used.map(|path| path.rtt);
    let best = || paths.iter().map(|path| path.rtt).min();
    rtt.or_else(best).unwrap_or_default()
}

/// What every operation of a connection shares.
pub(crate) struct Hub {
    pub(super) conn: Connection,
    /// This endpoint's own id, which token proofs bind.
    pub(super) me: String,
    pub(super) negotiated: Negotiated,
    pub(super) ours: Ours,
    /// The experiments of §11.4 and §11.10 to apply to what this side fetches.
    pub(super) applies: Vec<&'static str>,
    /// What the people may compare, if they met by code.
    pub(super) number: Option<String>,
    /// Whether the code still invites an offer: it lets the other device send
    /// once (§11.2).
    invited: AtomicBool,
    /// Unpairing this peer stops what this side sends. With the pairing that the
    /// session started with.
    pub(super) trust: Option<(Arc<State>, Option<PairedPeer>)>,
    /// Whether this side connected.
    pub(super) initiator: bool,
    /// Kept once this side took, gave or started anything: then the other peer
    /// is no stranger who may have to make room.
    pub(super) slot: Slot,
    /// The `transfer_id` of every operation so far, from either side (§4.2).
    used: Mutex<HashSet<String>>,
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    reserved: Mutex<std::collections::HashMap<String, super::hold::HoldMessage>>,
    inboxes: Inboxes,
    /// How many more operations this side may open now.
    pub(super) slots: Semaphore,
    /// Whether one side wants to end the session.
    ending: watch::Sender<bool>,
}

impl Hub {
    pub(super) fn new(
        conn: Connection,
        me: String,
        negotiated: Negotiated,
        ours: Ours,
        initiator: bool,
    ) -> Self {
        Self {
            conn,
            me,
            slots: Semaphore::new(most(&negotiated)),
            negotiated,
            ours,
            applies: Vec::new(),
            number: None,
            // A code invites who typed it, and never who showed it (§11.2).
            invited: AtomicBool::new(!initiator),
            trust: None,
            initiator,
            slot: Slot::alone(),
            used: Mutex::default(),
            #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
            reserved: Mutex::default(),
            inboxes: Inboxes::default(),
            ending: watch::channel(false).0,
        }
    }

    /// Goes by `state`, unless the trust is known already.
    pub(super) fn trusting(&mut self, state: &Arc<State>) -> Result<(), Error> {
        if self.trust.is_none() {
            let paired = state.paired(&self.negotiated.peer().to_string())?;
            self.trust = Some((state.clone(), paired));
        }
        Ok(())
    }

    /// The pairing that what this side sends now depends on. It may have come
    /// after the session.
    pub(super) fn paired(&self) -> Result<Option<PairedPeer>, Error> {
        Ok(match &self.trust {
            Some((state, None)) => state.paired(&self.negotiated.peer().to_string())?,
            Some((_, paired)) => paired.clone(),
            None => None,
        })
    }

    pub(super) fn persistent(&self) -> bool {
        self.negotiated.has(capability::MULTI_TRANSFER)
    }

    /// Whether `transfer_id` is new in this session.
    pub(super) fn claim(&self, transfer_id: &str) -> bool {
        lock(&self.used).insert(transfer_id.to_owned())
    }

    /// Where the data streams of `transfer_id` arrive from now on.
    pub(super) fn streams(&self, transfer_id: &str) -> Streams {
        match self.persistent() {
            true => self.inboxes.open(transfer_id),
            false => Streams::Alone(Reader::new(&self.conn)),
        }
    }

    /// Nothing new starts. Both sides finish stream 0 once what they started is
    /// over.
    fn end(&self) {
        self.ending.send_replace(true);
    }

    fn is_ending(&self) -> bool {
        *self.ending.borrow()
    }

    /// Whether this side can start something here.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn is_open(&self) -> bool {
        !self.is_ending() && self.conn.close_reason().is_none()
    }

    /// Whether something runs that this side started.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn is_busy(&self) -> bool {
        self.slots.available_permits() < most(&self.negotiated)
    }

    /// Whether the peer is paired in `state` as it was when the session started:
    /// not unpaired, paired or paired anew since.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn same_trust(&self, state: &State) -> bool {
        let then = self.trust.as_ref().and_then(|(_, paired)| paired.as_ref());
        let now = state.paired(&self.negotiated.peer().to_string());
        now.is_ok_and(|now| now.map(|p| p.paired_ms) == then.map(|p| p.paired_ms))
    }

    /// `error`, or [`Error::NoRoute`] if the session closed for its route.
    fn why(&self, error: Error) -> Error {
        super::route::why_closed(&self.conn, &self.ours, error)
    }

    /// A control stream for something this side starts, once fewer than
    /// `max_concurrent_transfers` of them run.
    async fn open(&self) -> Result<Operation<'_>, Error> {
        let over = || self.why(Error::Connection("the session is over".into()));
        let slot = self.slots.acquire().await.map_err(|_| over())?;
        if self.is_ending() {
            return Err(over());
        }
        super::route::recheck_control(&self.conn, &self.ours, self.negotiated.routes())?;
        self.slot.keep();
        let mut control = Control::open(&self.conn).await.map_err(|e| self.why(e))?;
        control.greeted(&self.negotiated);
        Ok(Operation {
            control,
            _slot: slot,
        })
    }

    /// Asks what became of a delivery (§9.5).
    pub(super) async fn check(&self, delivery_id: &str) -> Result<Answer, Error> {
        self.negotiated.require(capability::DELIVERY)?;
        let mut operation = self.open().await?;
        let limits = self.negotiated.limits();
        let answer = found::ask(&mut operation.control, delivery_id, limits).await;
        operation.over(answer.as_ref().err()).await;
        answer.map_err(|e| self.why(e))
    }

    /// Runs what the other peer starts on one control stream. Whether the host
    /// let it do something.
    async fn serve(&self, mut control: Control, side: &Answers<'_>) -> bool {
        control.greeted(&self.negotiated);
        let handled = self.handle(&mut control, side).await;
        match &handled {
            Err(error) if broken(error) => control.refuse(),
            _ => control.finish(),
        }
        matches!(handled, Ok(Handled::Over))
    }

    async fn handle(&self, control: &mut Control, side: &Answers<'_>) -> Result<Handled, Error> {
        let message = control.reply().await?;
        if let Message::Extension(extension) = message {
            return self.extension(control, side, extension).await;
        }
        #[cfg(feature = "unstable-hold")]
        if let Message::Hold(asked) = &message {
            return self.hold(control, side, asked).await;
        }
        if let Message::DeliveryCheck(check) = &message {
            let state = side.host.map(|host| host.state().clone());
            // Without a host it takes nothing, so it knows of nothing.
            let state = state.unwrap_or_else(|| Arc::new(State::new(Memory::default())));
            status(control, &state, check, &self.negotiated).await?;
            return Ok(Handled::Refused);
        }
        let id = opens(&message)?.to_owned();
        if !self.claim(&id) {
            return Err(Error::Unexpected);
        }
        // Even a declined private upload counts as the first offer (§11.2).
        let number = self.number.as_ref().filter(|_| {
            matches!(message, Message::Offer(_)) && self.invited.swap(false, Ordering::Relaxed)
        });
        let handled = match side.host.filter(|_| !self.is_ending()) {
            #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
            Some(host) if matches!(&message,Message::Offer(o) if o.hold_id.is_some()) => {
                let Message::Offer(offer) = message else {
                    return Err(Error::Unexpected);
                };
                // Only once for each reservation, or `ready`.
                let asked = lock(&self.reserved).remove(offer.delivery());
                match asked {
                    Some(asked) if super::hold::is_present(&asked) => {
                        let serving = self.serving(control, host, side, &id, None);
                        Box::pin(self.receive_pickup(serving, &offer, &asked)).await?
                    }
                    Some(asked) => self.receive_upload(control, host, &offer, &asked).await?,
                    None => Handled::Declined(DeclineReason::Unauthorized),
                }
            }
            Some(host) => {
                let mut serving = self.serving(control, host, side, &id, number.cloned());
                serving.handle(message, &self.negotiated).await?
            }
            None => Handled::Declined(DeclineReason::Busy),
        };
        if let Handled::Declined(reason) = handled {
            let decline = Decline {
                transfer_id: Some(id),
                reason,
            };
            control.say(&Message::Decline(decline)).await?;
        }
        Ok(handled)
    }

    /// What takes the operation `id` of the other peer.
    fn serving<'a>(
        &'a self,
        control: &'a mut Control,
        host: &'a dyn Host,
        side: &Answers<'_>,
        id: &str,
        number: Option<String>,
    ) -> Serving<'a> {
        Serving {
            conn: &self.conn,
            control,
            streams: self.streams(id),
            me: &self.me,
            host,
            slot: &self.slot,
            number,
            nearby: side.nearby.clone(),
            route: &self.ours,
            fetching: false,
            initiator: self.initiator,
            wanted: None,
        }
    }

    /// Hands a message of an app's own experiment (§11.7) to the host, and says
    /// its answer. One that is answered counts as taken.
    async fn extension(
        &self,
        control: &mut Control,
        side: &Answers<'_>,
        Extension { kind, body }: Extension,
    ) -> Result<Handled, Error> {
        let answer = match side.host.filter(|_| !self.is_ending()) {
            Some(host) => {
                let peer = self.negotiated.peer().to_string();
                let asked = host.extension(&peer, &kind, body);
                timeout(REPLY_TIMEOUT, asked).await.ok().flatten()
            }
            None => None,
        };
        let Some(body) = answer else {
            return Ok(Handled::Refused);
        };
        control
            .say(&Message::Extension(Extension { kind, body }))
            .await?;
        Ok(Handled::Over)
    }

    /// Answers a recipient that gives a permission or takes it back, a sender
    /// that asks for room, or a holder that brings a file (§11.11).
    #[cfg(feature = "unstable-hold")]
    async fn hold(
        &self,
        control: &mut Control,
        side: &Answers<'_>,
        asked: &super::hold::HoldMessage,
    ) -> Result<Handled, Error> {
        let peer = self.negotiated.peer().to_string();
        let answer = match side.host.filter(|_| !self.is_ending()) {
            #[cfg(not(target_family = "wasm"))]
            Some(host) if super::hold::is_present(asked) => {
                self.hold_presented(host, asked, &peer).await?
            }
            Some(host) if super::hold::is_for_a_holder(asked) => {
                // The same peer may be the recipient of this sender.
                #[cfg(not(target_family = "wasm"))]
                let told = host.state().hold_told(asked, &peer)?;
                #[cfg(target_family = "wasm")]
                let told = None;
                match told {
                    Some(told) => Some((told, false)),
                    None => self.hold_room(host, asked, &peer).await?,
                }
            }
            Some(host) => host.state().answer_holding(asked, &self.me, &peer)?,
            None => None,
        };
        let Some((answer, done)) = answer else {
            return Ok(Handled::Refused);
        };
        #[cfg(not(target_family = "wasm"))]
        let answer = {
            let mut answer = answer;
            if let (Some(host), Some(id)) = (side.host, asked.hold_id.as_ref())
                && host.state().storage().hold_directory().is_some()
            {
                if asked.op == "reserve"
                    && matches!(answer.state.as_deref(), Some("reserved" | "partial"))
                    && let Some(upload_id) = &asked.upload_id
                {
                    self.expect(upload_id, asked);
                    answer.upload_id = Some(upload_id.clone());
                    answer.max_rate = host.state().hold_rate(&peer, id);
                } else if asked.op == "stop" {
                    let stopped = |a: &super::hold::HoldMessage| {
                        a.op == "reserve" && a.hold_id == asked.hold_id
                    };
                    lock(&self.reserved).retain(|_, a| !stopped(a));
                }
            }
            answer
        };
        // A sender renews its standby as long as its direct attempt runs.
        let renewed = asked.op == "commit" && answer.state.as_deref() == Some("standby");
        control.say(&Message::Hold(Box::new(answer))).await?;
        Ok(match done || renewed {
            true => Handled::Over,
            false => Handled::Refused,
        })
    }

    /// Remembers what the offer with this `delivery_id` has to fit.
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    fn expect(&self, delivery_id: &str, asked: &super::hold::HoldMessage) {
        let mut reserved = lock(&self.reserved);
        // Abandoned ones must not grow a session without bound.
        if reserved.len() >= 64 {
            reserved.clear();
        }
        reserved.insert(delivery_id.to_owned(), asked.clone());
    }

    /// Where the other peer connected from, or `None` for a relay.
    #[cfg(feature = "unstable-hold")]
    fn address(&self) -> Option<std::net::IpAddr> {
        let paths = self.conn.paths();
        let used = paths.iter().find(|path| path.selected);
        crate::serve::came_from(used.and_then(|path| match &path.remote {
            iroh::TransportAddr::Ip(addr) => Some(addr.ip()),
            _ => None,
        }))
    }

    /// The recipient's answer to a holder, and whether it lets it go on or signed
    /// something. `None`: it says nothing, as an app without a key always does.
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    async fn hold_presented(
        &self,
        host: &dyn Host,
        asked: &super::hold::HoldMessage,
        peer: &str,
    ) -> Result<Option<(super::hold::HoldMessage, bool)>, Error> {
        let key = host
            .hold_key()
            .filter(|k| k.public().to_string() == self.me);
        let Some(key) = key else {
            return Ok(None);
        };
        let auto = self.ours.policy == super::RoutePolicy::Auto;
        let from = (peer, self.address());
        let answer = host
            .state()
            .hold_presented(&key, auto, asked, from, crate::now_ms)
            .await?;
        let Some(answer) = answer else {
            return Ok(None);
        };
        let ready = answer.state.as_deref() == Some("ready");
        if let Some(pickup_id) = asked.pickup_id.as_ref().filter(|_| ready) {
            self.expect(pickup_id, asked);
        }
        let done = answer.state.as_deref() != Some("later");
        Ok(Some((answer, done)))
    }

    /// The holder's answer, and whether it reserved room. `None` if its app gave
    /// none in time or the sender left.
    #[cfg(feature = "unstable-hold")]
    async fn hold_room(
        &self,
        host: &dyn Host,
        asked: &super::hold::HoldMessage,
        peer: &str,
    ) -> Result<Option<(super::hold::HoldMessage, bool)>, Error> {
        use super::hold::Step;
        let address = self.address();
        let (state, clock) = (host.state(), crate::now_ms);
        let (request, _question) = match state.hold_asked(asked, &self.me, peer, address, clock)? {
            Step::Say(reply) => return Ok(Some((*reply, false))),
            Step::Ask(request, question) => (request, question),
        };
        let answer = tokio::select! {
            answer = timeout(HOLD_ANSWER, host.hold(request)) => answer.ok(),
            _ = self.conn.closed() => None,
        };
        let Some(answer) = answer else {
            return Ok(None);
        };
        let free = host.hold_free();
        let decided = state.hold_decided(asked, &self.me, (peer, address), answer, free, clock);
        decided.map(Some)
    }

    /// Runs the session to its end: accepts what the other peer starts, and
    /// hands every data stream to its transfer. `control` is stream 0, and
    /// `first` a control stream that came already.
    pub(super) async fn run(
        &self,
        control: Control,
        side: Answers<'_>,
        first: Option<Control>,
    ) -> Result<(), Error> {
        let ran = self.drive(control, side, first).await;
        self.end();
        // Who waits for one hears that it is over.
        self.slots.close();
        match &ran {
            Err(error) if broken(error) => protocol_error(&self.conn),
            Ok(()) if !self.initiator => {
                let _ = timeout(LAST_WORD, self.conn.closed()).await;
                self.conn.close(Close::Done.into(), b"");
            }
            _ => self.conn.close(Close::Done.into(), b""),
        }
        match ran {
            // It said all it had to, or is gone.
            Err(Error::Connection(_)) => Ok(()),
            ran => ran,
        }
    }

    /// Room for every data stream that may be open at once, of both sides'
    /// transfers: files that wait for a slow disk must not hold up the transfers
    /// beside them. A stranger could fill it, and gets none.
    ///
    /// `iroh::endpoint::Connection` (1.6) exposes `set_receive_window` and
    /// `set_max_concurrent_uni_streams`, but not `set_send_window`, so the
    /// connection's `send_window` stays at `SEND_WINDOW` from `transport()`.
    fn make_room(&self, most: usize) {
        let streams = 2 * STREAMS * most as u32;
        self.conn.set_receive_window((streams * WINDOW).into());
        self.conn.set_max_concurrent_uni_streams(streams.into());
    }

    async fn drive(
        &self,
        mut control: Control,
        side: Answers<'_>,
        first: Option<Control>,
    ) -> Result<(), Error> {
        let most = most(&self.negotiated);
        let side = &side;
        let mut reader = Reader::new(&self.conn);
        let mut serving = FuturesUnordered::new();
        if let Some(first) = first {
            serving.push(self.serve(first, side));
        }
        let (mut started, mut refused) = (serving.len(), 0);
        // Which sides of stream 0 are open yet.
        let (mut ours, mut theirs) = (true, true);
        let done = async {
            let _ = self.ending.subscribe().wait_for(|ending| *ending).await;
            // All of them: nothing that this side started runs any more.
            drop(self.slots.acquire_many(most as u32).await);
        };
        tokio::pin!(done);
        let mut since = Instant::now();
        let mut roomy = false;
        let ran = async {
            while ours || theirs || !serving.is_empty() {
                let idle = serving.is_empty();
                // One who started nothing yet may not stay for long, and one who
                // has to say goodbye neither.
                let stranger = idle && ours && !self.slot.kept();
                let left = idle && !ours;
                let patience = since + if ours { REPLY_TIMEOUT } else { FAREWELL };
                tokio::select! {
                    // What is over counts as over before the next one is counted.
                    biased;
                    Some(good) = serving.next() => {
                        since = Instant::now();
                        refused += usize::from(!good);
                        if refused >= OFFERS || started >= OPERATIONS {
                            self.end();
                        }
                    }
                    () = &mut done, if ours => {
                        since = Instant::now();
                        control.finish();
                        ours = false;
                    }
                    // Nothing more may come on it (§4.2, rule 1).
                    ended = control.ended(), if theirs => {
                        ended?;
                        theirs = false;
                        self.end();
                    }
                    opened = self.conn.accept_bi() => {
                        let (send, recv) = opened.map_err(Error::connection)?;
                        let mut control = Control::new(send, recv);
                        if serving.len() >= most {
                            control.refuse();
                            continue;
                        }
                        started += 1;
                        serving.push(self.serve(control, side));
                    }
                    // A header that breaks the rules could be for any of them.
                    arrived = reader.next() => {
                        let arrived = arrived?;
                        if (arrived.header.zstd
                            && !self.negotiated.has(capability::X_COMPRESS_ZSTD))
                            || (arrived.header.mode == super::Mode::SmallBatch
                                && !self.negotiated.has(capability::X_SMALL_BATCH))
                        {
                            return Err(crate::wire::WireError::BadHeader.into());
                        }
                        if !roomy && self.slot.kept() {
                            roomy = true;
                            self.make_room(most);
                        }
                        self.inboxes.pass_on(arrived);
                    }
                    () = sleep_until(patience), if stranger || left => {
                        if left {
                            break;
                        }
                        self.end();
                        since = Instant::now();
                    }
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = &ran {
            // What runs hears that nothing more comes, and notes how it ended.
            match broken(error) {
                true => protocol_error(&self.conn),
                false => self.conn.close(Close::Done.into(), b""),
            }
            while serving.next().await.is_some() {}
        }
        ran
    }
}

/// How many unfinished operations each side may have opened.
fn most(negotiated: &Negotiated) -> usize {
    let most = negotiated.limits().max_concurrent_transfers;
    most.map_or(1, |most| most as usize)
}

/// Who answers what the other peer starts. Without a host, it is declined.
pub(super) struct Answers<'a> {
    pub(super) host: Option<&'a dyn Host>,
    /// Whether a local path was found yet.
    pub(super) nearby: watch::Receiver<bool>,
}

/// One that this side opened.
struct Operation<'a> {
    control: Control,
    _slot: SemaphorePermit<'a>,
}

impl Operation<'_> {
    /// Finishes the stream. It frees its place once the other peer finished its
    /// side too, which says that it counts this one as over (§4.2, rule 3).
    async fn over(mut self, error: Option<&Error>) {
        if error.is_some_and(broken) {
            self.control.refuse();
            return;
        }
        self.control.finish();
        let _ = timeout(FAREWELL, self.control.drained()).await;
    }
}

/// A connection that stays for any number of transfers, from both sides, one
/// after another or at once. [`Session::keep`](super::Session::keep) makes one,
/// and [`Host::connected`] gets one.
///
/// A transfer that fails, stalls or is stopped leaves the others alone. Files
/// that come up while one runs go with another [`send`](Self::send): a transfer
/// of its own, with its own consent, proof and results.
#[derive(Clone)]
pub struct Persistent {
    pub(super) hub: Arc<Hub>,
    /// Ends a session that this side opened, when the last clone goes.
    _kept: Option<Arc<Kept>>,
}

struct Kept(Arc<Hub>);

impl Drop for Kept {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl std::fmt::Debug for Persistent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Persistent")
            .field(&self.hub.negotiated.peer())
            .finish()
    }
}

impl Persistent {
    /// On the side that connected.
    pub(super) fn start(hub: Hub, control: Control, host: Option<Arc<dyn Host>>) -> Self {
        let hub = Arc::new(hub);
        // Its own person chose this peer.
        hub.slot.keep();
        // Only a host answering an incoming request needs a proximity check.
        let nearby = host.is_some() && hub.conn.paths().iter().any(|path| is_local(&path.remote));
        let running = hub.clone();
        n0_future::task::spawn(async move {
            let side = Answers {
                host: host.as_deref(),
                nearby: watch::channel(nearby).1,
            };
            let _ = Box::pin(running.run(control, side, None)).await;
        });
        Self {
            _kept: Some(Arc::new(Kept(hub.clone()))),
            hub,
        }
    }

    /// On the side that was connected to, which runs `hub` itself.
    pub(super) fn of(hub: &Arc<Hub>) -> Self {
        Self {
            hub: hub.clone(),
            _kept: None,
        }
    }

    /// Who the other peer is, and what both can do, take and allow.
    #[must_use]
    pub fn negotiated(&self) -> &Negotiated {
        &self.hub.negotiated
    }

    /// The number, such as `064-096`, that both devices show after they met by
    /// code.
    #[must_use]
    pub fn number(&self) -> Option<&str> {
        self.hub.number.as_deref()
    }

    /// Offers `items` and sends what the receiver takes, as
    /// [`Session::send`](super::Session::send) does. It waits for its turn while
    /// this side runs as many transfers as both peers allow at once.
    pub async fn send(
        &self,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
    ) -> Result<SendReport, Error> {
        self.send_items(items, token, options, None).await
    }

    async fn send_items(
        &self,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
        hold_id: Option<String>,
    ) -> Result<SendReport, Error> {
        self.hub.ready(token).await?;
        let mut operation = self.hub.open().await?;
        let sent = self
            .hub
            .send(&mut operation.control, items, token, options, hold_id);
        let sent = sent.await;
        let error = sent.as_ref().map_or_else(Some, |r| r.error.as_ref());
        operation.over(error).await;
        sent
    }

    /// Asks for a share, and takes what `choose` picks of it, as
    /// [`Session::fetch`](super::Session::fetch) does.
    pub async fn fetch(
        &self,
        state: &Arc<State>,
        token: Option<&Secret>,
        options: FetchOptions,
        choose: impl FnOnce(Incoming) -> BoxFuture<Chosen> + Send + 'static,
    ) -> Result<ReceiveReport, Error> {
        self.hub.can_fetch(token).await?;
        let mut operation = self.hub.open().await?;
        let choose = Box::new(choose);
        let control = &mut operation.control;
        let fetched = self.hub.fetch(control, state, token, options, choose);
        let fetched = Box::pin(fetched).await;
        let error = fetched.as_ref().map_or_else(Some, |r| r.error.as_ref());
        operation.over(error).await;
        fetched.map_err(|e| self.hub.why(e))
    }

    /// Asks what became of a delivery, as [`Session::check`](super::Session::check)
    /// does. It may be one that this connection carries.
    pub async fn check(&self, delivery_id: &str) -> Result<Answer, Error> {
        self.hub.check(delivery_id).await
    }

    /// Sends a message of this app's own experiment `kind` (§11.7) on a control
    /// stream of its own, and waits for the other host's answer:
    /// [`Host::extension`]. `None`: it gave none. `kind` has to be negotiated,
    /// so ask [`negotiated`](Self::negotiated) first, and fits `body` with its
    /// `type` into `max_control_bytes`.
    pub async fn extension(
        &self,
        kind: &str,
        body: serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<serde_json::Map<String, serde_json::Value>>, Error> {
        if !capability::is_app(kind) || !self.hub.negotiated.has(kind) {
            return Err(Error::Unsupported("this app's experiment"));
        }
        let asked = Message::Extension(Extension::new(kind, body));
        self.ask(&asked, |answer| match answer {
            Message::Extension(answer) if answer.kind == kind => Some(answer.body),
            _ => None,
        })
        .await
    }

    /// Sends one message on a control stream of its own (§11.7), and waits for
    /// the answer, which `read` takes if it has the right type.
    async fn ask<T>(
        &self,
        asked: &Message,
        read: impl FnOnce(Message) -> Option<T>,
    ) -> Result<Option<T>, Error> {
        let mut operation = self.hub.open().await?;
        let control = &mut operation.control;
        let answer = async {
            control.say(asked).await?;
            match control.reply_or_end().await? {
                Some(answer) => read(answer).map(Some).ok_or(Error::Unexpected),
                None => Ok(None),
            }
        };
        let answer = answer.await;
        operation.over(answer.as_ref().err()).await;
        answer.map_err(|e| self.hub.why(e))
    }

    /// Tells the other peer, a sender, what this peer's person lets it do while
    /// this one is away (§11.11): what was taken back, and the permission for
    /// each holder, signed anew if less than half of its time is left. Call it
    /// whenever a session with that sender starts, and after
    /// [`State::choose_holders`]. `key` is the key of this endpoint.
    ///
    /// `true`: the sender confirmed all of it. `false`: it refused something or
    /// gave no reply, so call it again when the two next meet.
    ///
    /// [`Error::Unsupported`] if the two did not both turn `x-peerdrop-hold` on.
    /// Also if the person chose any holder while the route policy is not `auto`:
    /// an unknown holder could not find this peer, so that permission alone is
    /// not signed or sent, and the rest is done.
    #[cfg(feature = "unstable-hold")]
    pub async fn settle_holding(
        &self,
        state: &State,
        key: &iroh::SecretKey,
    ) -> Result<bool, Error> {
        let negotiated = &self.hub.negotiated;
        negotiated.require(capability::X_PEERDROP_HOLD)?;
        if key.public().to_string() != self.hub.me {
            return Err(Error::Unsupported("the key of another peer"));
        }
        let sender = negotiated.peer().to_string();
        let auto = self.hub.ours.policy == super::RoutePolicy::Auto;
        let (mut tried, mut confirmed) = (Vec::new(), true);
        while let Some(due) = state.holding_due(key, &sender, auto, &tried, crate::now_ms())? {
            let asked = Message::Hold(Box::new(due.message.clone()));
            let answer = self.ask(&asked, |answer| match answer {
                Message::Hold(answer) => Some(*answer),
                _ => None,
            });
            let done = answer.await?.is_some_and(|a| a.confirms(&due.message));
            if done && due.message.permission_id.is_some() {
                state.holding_ended(&due.id)?;
            }
            confirmed &= done;
            tried.push(due.id);
        }
        let any = state.holder_choice(&sender)?.is_some_and(|c| c.any);
        if any && !auto {
            return Err(Error::Unsupported("any holder under this route policy"));
        }
        Ok(confirmed)
    }

    #[cfg(feature = "unstable-hold")]
    async fn ask_hold(
        &self,
        asked: &super::hold::HoldMessage,
    ) -> Result<Option<super::hold::HoldMessage>, Error> {
        self.ask(
            &Message::Hold(Box::new(asked.clone())),
            |answer| match answer {
                Message::Hold(answer) => Some(*answer),
                _ => None,
            },
        )
        .await
    }

    /// Upload or resume the immutable file of [`State::place_hold_file`].
    /// Call again only with consent to resume. Only [`super::hold::HoldState::Held`]
    /// and [`super::hold::HoldState::Standby`] confirm custody. On silence or
    /// connection loss use [`Self::settle_hold`]. Not while the direct attempt
    /// runs: it can end the standby, so call this again or [`Self::commit_hold`].
    ///
    /// `standby`: this peer tries the recipient directly meanwhile. It goes on
    /// with [`Self::commit_hold`], also after
    /// [`super::hold::HoldState::Reserved`]: then the holder has all bytes but
    /// does not know standby, so it was not told yet that they are whole.
    /// `cancel` ends this upload alone. After a pause the holder keeps what
    /// arrived for 15 idle minutes, after a cancel nothing.
    #[cfg(feature = "unstable-hold")]
    pub async fn upload_hold(
        &self,
        state: &Arc<State>,
        key: &iroh::SecretKey,
        hold_id: &str,
        snapshot: &super::hold::Snapshot<'_>,
        standby: bool,
        cancel: crate::Cancel,
    ) -> Result<Option<super::hold::HoldPlacement>, Error> {
        use super::hold::HoldState::{Reserved, Stopping};
        self.hub.negotiated.require(capability::X_PEERDROP_HOLD)?;
        let me = &self.hub.me;
        let holder = self.hub.negotiated.peer().to_string();
        let place = state
            .hold_placement(hold_id)?
            .ok_or(Error::Unsupported("unknown placement"))?;
        if place.holder != holder || key.public().to_string() != *me {
            return Err(Error::Unsupported("placement of another peer"));
        }
        if place.commit.is_some()
            || !matches!(
                place.state,
                super::hold::HoldState::Reserving | super::hold::HoldState::Full | Reserved { .. }
            )
        {
            return self.commit_hold(state, hold_id, standby).await;
        }
        if matches!(place.state, Reserved { .. }) {
            let checked = self.settle_hold(state, hold_id).await?;
            if !checked
                .as_ref()
                .is_some_and(|p| matches!(p.state, Reserved { .. }) && p.commit.is_none())
            {
                return Ok(checked);
            }
            if place.uploaded {
                return self.commit_hold(state, hold_id, standby).await;
            }
        }
        let Some((_, Some(due))) = state.hold_due(me, hold_id, crate::now_ms())? else {
            return Ok(state.hold_placement(hold_id)?);
        };
        if due.op == "stop" {
            return self.settle_hold(state, hold_id).await;
        }
        let reserve = place.reserve(me);
        let Some(reply) = self.ask_hold(&reserve).await? else {
            return Ok(None);
        };
        let Some(p) = state.hold_heard(&reserve, &reply, crate::now_ms())? else {
            return Ok(None);
        };
        if p.state == Stopping {
            return self.settle_hold(state, hold_id).await;
        }
        if !matches!(p.state, Reserved { .. }) || p.commit.is_some() {
            return Ok(Some(p));
        }
        if reply.upload_id != reserve.upload_id
            || !matches!(reply.state.as_deref(), Some("reserved" | "partial"))
        {
            return Ok(None);
        }
        let file = p.outgoing(state, key, snapshot)?;
        let options = SendOptions {
            delivery_id: Some(p.upload_id),
            cancel,
            ..Default::default()
        };
        let sent = self
            .send_items(vec![file], None, options, Some(hold_id.into()))
            .await?;
        if let Some(error) = sent.error.or(sent.declined.map(Error::Declined)) {
            return Err(error);
        }
        if !matches!(sent.items.as_slice(), [item] if item.end == crate::SendEnd::Saved) {
            return Ok(None);
        }
        state.hold_uploaded(hold_id)?;
        self.commit_hold(state, hold_id, standby).await
    }

    /// After an upload, tells the holder what to do with the whole file. Of a
    /// file that is not there whole it only asks how that is. With
    /// `standby` it does not bring it to the recipient for 60 seconds, so call
    /// this about every 20 while the direct attempt runs. Without, it brings it
    /// from now on, and there is no way back.
    ///
    /// After a direct save, or a no of the recipient's person, call
    /// [`State::stop_hold`] and [`Self::settle_hold`] instead. The direct offer
    /// needs the delivery, item id, name and time of the snapshot: otherwise the
    /// recipient takes the two for different files.
    #[cfg(feature = "unstable-hold")]
    pub async fn commit_hold(
        &self,
        state: &State,
        hold_id: &str,
        standby: bool,
    ) -> Result<Option<super::hold::HoldPlacement>, Error> {
        self.hub.negotiated.require(capability::X_PEERDROP_HOLD)?;
        let holder = self.hub.negotiated.peer().to_string();
        let place = state.hold_placement(hold_id)?;
        if place.is_none_or(|place| place.holder != holder) {
            return Err(Error::Unsupported("a placement at another holder"));
        }
        let now = crate::now_ms();
        let Some(commit) = state.hold_commit(&self.hub.me, hold_id, now, standby)? else {
            return self.settle_hold(state, hold_id).await;
        };
        let Some(answer) = self.ask_hold(&commit).await? else {
            return Ok(None);
        };
        let heard = state.hold_heard(&commit, &answer, crate::now_ms())?;
        if heard
            .as_ref()
            .is_some_and(|p| p.state == super::hold::HoldState::Stopping)
        {
            return self.settle_hold(state, hold_id).await;
        }
        Ok(heard)
    }

    /// Tells the other peer, a holder, what is due for a placement of
    /// [`State::place_hold`] (§11.11): asks for room, asks how it is, or stops
    /// it. Call it whenever the two meet, with growing waits after no reply.
    ///
    /// `None`: no reply. The holder may have reserved room all the same, so ask
    /// again, or [`State::stop_hold`] it before another holder gets the file.
    /// An error of the connection leaves it just as open.
    ///
    /// [`Error::Unsupported`] if the two did not both turn `x-peerdrop-hold` on,
    /// or if this session is not with the holder of that placement.
    #[cfg(feature = "unstable-hold")]
    pub async fn settle_hold(
        &self,
        state: &State,
        hold_id: &str,
    ) -> Result<Option<super::hold::HoldPlacement>, Error> {
        let negotiated = &self.hub.negotiated;
        negotiated.require(capability::X_PEERDROP_HOLD)?;
        let holder = negotiated.peer().to_string();
        loop {
            let due = state.hold_due(&self.hub.me, hold_id, crate::now_ms())?;
            let asked = match due {
                Some((at, asked)) if at == holder => asked,
                _ => return Err(Error::Unsupported("a placement at another holder")),
            };
            let Some(asked) = asked else {
                return Ok(state.hold_placement(hold_id)?);
            };
            let Some(answer) = self.ask_hold(&asked).await? else {
                return Ok(None);
            };
            let mut heard = state.hold_heard(&asked, &answer, crate::now_ms())?;
            if answer.state.as_deref() == Some("partial")
                && heard.as_ref().is_some_and(|p| p.commit.is_some())
                && let Some(commit) =
                    state.hold_commit(&self.hub.me, hold_id, crate::now_ms(), false)?
            {
                let Some(reply) = self.ask_hold(&commit).await? else {
                    return Ok(None);
                };
                heard = state.hold_heard(&commit, &reply, crate::now_ms())?;
            }
            match heard {
                // Room for something that was stopped meanwhile.
                Some(placement) if placement.state == super::hold::HoldState::Stopping => {}
                heard => return Ok(heard),
            }
        }
    }

    /// Asks the other peer, a recipient, whether it signed how a held file ended
    /// (§11.11). The holder tells it too, with [`settle_hold`](Self::settle_hold).
    ///
    /// `None`: it has no result, which says nothing about the file or the copy
    /// at the holder.
    ///
    /// [`Error::Unsupported`] if the two did not both turn `x-peerdrop-hold` on,
    /// or if the file is not for the other peer.
    #[cfg(feature = "unstable-hold")]
    pub async fn hold_result(
        &self,
        state: &State,
        hold_id: &str,
    ) -> Result<Option<super::hold::HoldPlacement>, Error> {
        let negotiated = &self.hub.negotiated;
        negotiated.require(capability::X_PEERDROP_HOLD)?;
        let recipient = negotiated.peer().to_string();
        let ours = state.hold_placement(hold_id)?;
        if ours.is_none_or(|placement| placement.recipient != recipient) {
            return Err(Error::Unsupported("a held file for this peer"));
        }
        let asked = super::hold::HoldMessage::look(hold_id, &self.hub.me);
        let answer = self.ask_hold(&asked).await?;
        // Nothing else that a recipient says counts.
        match answer.filter(|answer| answer.state.as_deref() == Some("ended")) {
            Some(answer) => Ok(state.hold_heard(&asked, &answer, crate::now_ms())?),
            None => Ok(None),
        }
    }

    /// Brings the other peer, a recipient, a file that this peer holds for it
    /// (§11.11): one of [`State::held_for`]. Call it whenever the two meet, with
    /// growing waits after `None` until the file is gone.
    ///
    /// `Some`: how the recipient ended it. That is signed and on disk, the sender
    /// hears it from [`State`] when it asks, and the sealed copy is deleted.
    /// `None`: it does not take the file now, and says no reason. An error of the
    /// connection leaves it just as open.
    ///
    /// [`Error::Unsupported`] if the two did not both turn `x-peerdrop-hold` on,
    /// or if this peer holds no such file for the other one.
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    pub async fn deliver_hold(
        &self,
        state: &Arc<State>,
        sender: &str,
        hold_id: &str,
    ) -> Result<Option<super::hold::Outcome>, Error> {
        let negotiated = &self.hub.negotiated;
        negotiated.require(capability::X_PEERDROP_HOLD)?;
        let recipient = negotiated.peer().to_string();
        let Some(delivery) = state.begin_delivery(sender, hold_id, &recipient)? else {
            return Ok(None);
        };
        // One offer for each call, so that growing waits stay the app's.
        let (mut offered, mut failed) = (false, None);
        loop {
            let Some(reply) = self.ask_hold(&delivery.present).await? else {
                return failed.map_or(Ok(None), Err);
            };
            if let Some(outcome) = delivery.heard(&reply)? {
                return Ok(Some(outcome));
            }
            let ready = reply.state.as_deref() == Some("ready") && !offered;
            if !ready || !delivery.stands() {
                return failed.map_or(Ok(None), Err);
            }
            offered = true;
            let options = SendOptions {
                delivery_id: delivery.present.pickup_id.clone(),
                cancel: delivery.cancel.token(),
                ..Default::default()
            };
            let items = vec![delivery.outgoing()?];
            let sending = self.send_items(items, None, options, Some(hold_id.into()));
            tokio::pin!(sending);
            let mut look = n0_future::time::interval(Duration::from_secs(1));
            // However it went, only the recipient says how the file ended.
            failed = loop {
                tokio::select! {
                    sent = &mut sending => break sent.map_or_else(Some, |report| report.error),
                    _ = look.tick() => if !delivery.stands() {
                        delivery.cancel.cancel();
                    }
                }
            };
        }
    }

    /// Ends the session once every transfer is over. Nothing new starts on
    /// either side. Returns when the connection is closed.
    pub async fn end(&self) {
        self.hub.end();
        self.hub.conn.closed().await;
    }

    /// Waits until the connection is closed, by whichever side.
    pub async fn closed(&self) {
        self.hub.conn.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::Hello;
    use super::*;

    fn debug_field(debug: &str, name: &str) -> u64 {
        let needle = format!(", {name}: ");
        let start = debug
            .find(&needle)
            .unwrap_or_else(|| panic!("missing {name} in {debug}"))
            + needle.len();
        let digits: String = debug[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits
            .parse()
            .unwrap_or_else(|e| panic!("invalid {name} value {digits:?}: {e}"))
    }

    #[test]
    fn digests_pay_only_for_a_few_large_files_far_away() {
        let peer = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let hello = |more: &[&str]| {
            let mut hello = Hello::ours(None);
            let with = [&[capability::BAO_RANGES], more].concat();
            hello.capabilities = with.iter().map(ToString::to_string).collect();
            hello
        };
        let plain = Negotiated::new(peer, hello(&[]), hello(&[]));
        let zstd = hello(&[capability::X_COMPRESS_ZSTD]);
        let packs = Negotiated::new(peer, zstd.clone(), zstd);
        let mut bare = hello(&[]);
        bare.capabilities.clear();
        let whole = Negotiated::new(peer, hello(&[]), bare);
        let file = |size| Outgoing {
            item: crate::wire::Item {
                size: Some(size),
                ..Default::default()
            },
            source: None,
        };
        let far = Duration::from_millis(100);
        let pay = |rtt, with: &Negotiated, sizes: &[u64]| {
            let items: Vec<_> = sizes.iter().map(|size| file(*size)).collect();
            digests_pay(rtt, with, &items)
        };

        // 200 MiB takes 100 round trips of one window, so 10 s.
        let large = 200 << 20;
        assert_eq!(
            pay(far, &plain, &[large]),
            Some(Duration::from_millis(2500))
        );
        // The other peer does not wait longer for its offer.
        assert_eq!(pay(far, &plain, &[1 << 40]), Some(DIGESTS));
        let huge = [file(20 << 30)];
        let worth = digests_worth(far, &plain, &huge);
        assert_eq!(
            worth,
            Some(Duration::from_secs(256)),
            "20 GiB, nobody waits"
        );
        assert_eq!(pay(FAR / 2, &plain, &[large]), None, "near");
        assert_eq!(pay(far, &plain, &[LARGE - 1]), None, "small");
        assert_eq!(pay(far, &plain, &[large; 8]), None, "a stream for each");
        assert_eq!(pay(far, &packs, &[large]), None, "compressed");
        assert_eq!(pay(far, &whole, &[large]), None, "no ranges");
        let mut known = file(large);
        known.item.blake3 = Some(String::new());
        assert_eq!(digests_pay(far, &plain, &[known]), None, "has one");
    }

    #[test]
    fn more_streams_only_far_away_and_never_more_than_allowed() {
        let far = Duration::from_millis(100);
        assert_eq!([lanes(far, 8), lanes(FAR / 2, 8)], [8, 4]);
        assert_eq!([lanes(far, 1), lanes(FAR / 2, 1)], [1, 1]);
    }

    #[test]
    fn transport_scales_send_window_and_keeps_stream_window_bounded() {
        let cfg = transport();
        let debug = format!("{cfg:?}");
        let stream_receive = debug_field(&debug, "stream_receive_window");
        let receive = debug_field(&debug, "receive_window");
        let send = debug_field(&debug, "send_window");

        assert!(
            stream_receive <= 2 << 20,
            "stream_receive_window {stream_receive} exceeds 2 MiB noq#891 guard"
        );
        assert_eq!(stream_receive, u64::from(WINDOW));
        assert_eq!(receive, u64::from(STREAMS * WINDOW));
        assert!(
            send >= u64::from(STREAMS * WINDOW),
            "send_window {send} is smaller than STREAMS * WINDOW ({})",
            u64::from(STREAMS * WINDOW)
        );
        assert_eq!(send, SEND_WINDOW);
    }
}
