//! The side that was connected to (spec §2.3, §3.2, §3.4, §3.7): greets,
//! checks proofs, and runs whichever transfer the other peer starts.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::HEXLOWER;
use iroh::endpoint::{ConnectionError, PathEvent};

use crate::connection::Connection;
use iroh::{EndpointId, TransportAddr};
use n0_future::boxed::BoxFuture;
use n0_future::time::Instant;
use tokio::sync::{Semaphore, SemaphorePermit, oneshot, watch};

use crate::control::{Cancel, Canceller, Control, Error, Events, REPLY_TIMEOUT, follow};
use crate::counted::Counted;
use crate::delivery::{Key, Record, Reservation, Side};
use crate::receive::{self, Destination, ReceiveReport};
use crate::send::{self, Outgoing, SendReport};
use crate::state::{State, lock};
use crate::token::{Operation, Token, new_id, random};
use crate::v2;
use crate::wire::{
    Auth, DeclineReason, Hello, Item, ItemKind, ItemResult, MAX_CONTROL_MESSAGE, MAX_LIST_MESSAGE,
    Message, Offer, PROTOCOL, Profile, Status, capability,
};

/// How long an attempt waits for an earlier one at the same delivery. It looks
/// for a dead connection meanwhile, but where it can't ask, iroh takes 30 s to
/// notice one.
pub(crate) const TURN: Duration = Duration::from_secs(40);
/// How long a peer without a token has to show that it is on this network.
/// Most need milliseconds; a path iroh's first round misses comes 5 s later.
pub(crate) const LOCAL_PATH: Duration = Duration::from_secs(6);

/// How long it has in all when iroh lists no path of its connection by then. A
/// sender waits at least 30 s for each answer that this delays.
const NO_PATH: Duration = Duration::from_secs(15);
/// The most messages on one control stream outside a transfer.
const MESSAGES: usize = 64;
/// A person's time to answer, unless [`Host::answer_within`] says another.
const PROMPT: Duration = Duration::from_secs(10 * 60);
/// How long the other side waits for that answer: longer, so that it hears
/// `no_answer` before its own time is over (v2 §3.4).
pub(crate) const ANSWER: Duration = Duration::from_secs(11 * 60);

/// An offer that arrived, checked and with its token proved.
#[derive(Debug, Clone)]
pub struct Incoming {
    /// The sender's id, as the transport proved it.
    pub peer: String,
    /// What the sender calls itself: display only, and cleaned.
    pub sender: Profile,
    pub delivery_id: String,
    /// The items that can be taken. Names are untrusted.
    pub items: Vec<Item>,
    /// How many items an earlier attempt already saved.
    pub already_here: usize,
    /// The token it came with. `None`: an unknown peer, whom a host refuses
    /// over the internet (§3.5).
    pub token: Option<Token>,
    /// The number that both people can compare, if the sender proved that it
    /// knows a code this peer opened (v2 §11.2). It may then come from any
    /// network. Always `None` unless [`Host::short_code`] turned that on.
    pub met_by_code: Option<String>,
    /// What this peer keeps of the sender, if the two are paired (v2 §11.3). It
    /// may then come from any network, and gives no access: ask the person.
    /// Always `None` over v1.
    pub paired: Option<v2::PairedPeer>,
    /// A paired peer that has the sender's name with another key. Warn the
    /// person. Always `None` over v1.
    pub key_changed: Option<v2::PairedPeer>,
    /// The connection, for where the peer is.
    pub conn: Connection,
    /// Of a fetch with [`FetchOptions::previews`](crate::FetchOptions), the
    /// previews by item id, in the order asked (v2 §11.5). Their bytes passed
    /// the header rules; hand them only to a decoder of their format.
    pub previews: Vec<(String, v2::preview::Shown)>,
    /// The sender has or had a receive grant, and why it does not cover this
    /// offer. Tell the person, who decides as always. `None`: no grant was
    /// looked at.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    pub not_covered: Option<v2::grants::WhyAsked>,
    pub(crate) nearby: bool,
}

impl Incoming {
    /// Whether the sender is on this network: one of its paths is or was a
    /// direct one to an address on a network that this device is attached to,
    /// or one of an earlier connection was some seconds ago. A relay or a VPN
    /// never counts. An app whose person trusts a VPN goes by `conn` and `peer`
    /// instead.
    ///
    /// Over v2 only a stranger's offer waits until such a path is found. For one
    /// that is paired, met by code or holds a token, `false` may only mean "not
    /// yet".
    #[must_use]
    pub fn is_nearby(&self) -> bool {
        self.nearby
    }
}

/// Waits until `conn` has a local path. `false`: it ended without one. It has to
/// run from the start: iroh may keep another path, such as a VPN's, and close
/// the local one within a millisecond.
async fn had_local_path(conn: &Connection) -> bool {
    use n0_future::StreamExt;
    use v2::route::is_local;
    let mut events = conn.path_events();
    let open = || conn.paths().iter().any(|path| is_local(&path.remote));
    let mut found = open();
    while !found {
        found = match events.next().await {
            Some(
                PathEvent::Opened { remote_addr, .. }
                | PathEvent::Closed { remote_addr, .. }
                | PathEvent::Selected { remote_addr, .. },
            ) => is_local(&remote_addr),
            Some(_) => open(), // some events were missed
            None => break,
        };
    }
    found
}

/// Whether the peer is on this network. Waits a moment for a local path: a
/// connection opens on the first path that answers, such as a VPN's, and finds
/// the others after. A browser never has one.
pub(crate) async fn find_local_path(nearby: &mut watch::Receiver<bool>) -> bool {
    if cfg!(target_family = "wasm") {
        return false;
    }
    let found = n0_future::time::timeout(LOCAL_PATH, nearby.wait_for(|found| *found));
    matches!(found.await, Ok(Ok(_)))
}

/// As [`find_local_path`], for v2 (§9.1). Where no path at all is `listed` by
/// then, nothing is known of the peer yet: so it waits on, unless `gone`.
pub(crate) async fn find_late_path(
    nearby: &mut watch::Receiver<bool>,
    listed: impl Fn() -> bool,
    gone: impl Future,
) -> bool {
    let deadline = Instant::now() + NO_PATH;
    if find_local_path(nearby).await {
        return true;
    }
    if cfg!(target_family = "wasm") || listed() {
        return false;
    }
    tokio::select! {
        biased;
        _ = gone => false,
        _ = n0_future::time::sleep_until(deadline) => false,
        found = nearby.wait_for(|found| *found) => found.is_ok(),
    }
}

/// A share that another peer fetches from now on.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Sharing {
    /// The peer that fetches, as the transport proved it.
    pub peer: String,
    pub delivery_id: String,
    /// The items it takes.
    pub items: Vec<Item>,
    /// The connection, for where the peer is and what it speaks.
    pub conn: Connection,
    /// Stops this transfer, or some of its items, and no other fetch of the
    /// same share.
    pub canceller: Canceller,
}

/// A host's yes to an offer.
#[non_exhaustive]
pub struct Accepted {
    /// The ids to take; `None` takes every item.
    pub items: Option<Vec<String>>,
    pub destination: Box<dyn Destination>,
    /// Cancels the transfer from this side.
    pub cancel: Cancel,
    pub events: Events,
}

impl Accepted {
    /// Leaves in `take` only the items that the host accepted, in the offer's
    /// order whatever the host's was. Paged offers may have hundreds of
    /// thousands of ids.
    pub fn select(&self, take: &mut Vec<Item>) {
        if let Some(wanted) = &self.items {
            let selected: HashSet<_> = wanted.iter().collect();
            take.retain(|item| selected.contains(&item.id));
        }
    }

    /// Takes every item into `destination`, with no events. Set `items` or
    /// `events` after, as needed.
    pub fn new(destination: Box<dyn Destination>, cancel: Cancel) -> Self {
        Self {
            items: None,
            destination,
            cancel,
            events: Events::default(),
        }
    }
}

/// What an app decides. Everything else is the protocol's, and done here.
pub trait Host: Send + Sync + 'static {
    /// The tokens issued and the deliveries remembered.
    fn state(&self) -> &Arc<State>;

    /// How this peer shows itself to `peer`; `None` hides it (§3.2). `nearby`
    /// is as in [`Incoming::is_nearby`]. A host that hides from strangers still
    /// shows itself to a peer of [`State::paired`] (v2 §10.2).
    fn profile(&self, peer: &str, nearby: bool) -> Option<Profile>;

    /// Whether to read a new stranger's paged offer before asking for consent.
    /// Hosts with a more restrictive inbox policy should apply it here too.
    fn allow_paged_stranger(&self, nearby: bool) -> bool {
        nearby
    }

    /// Answers an offer. Dropped when the sender gives up meanwhile. A token
    /// whose policy is `Ask` still needs a person's yes.
    ///
    /// Return [`DeclineReason::UserDeclined`] only for a person's no, or for a
    /// rule that they set. With `unstable-hold`, while this peer remembers a
    /// refusal of a single file, it declines matching held copies without asking.
    /// Accepting a later direct offer of that file clears the refusal.
    /// For a dismissed or closed prompt, return [`DeclineReason::NoAnswer`]
    /// or [`DeclineReason::Busy`].
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>>;

    /// Whether a paired peer with a receive grant ([`State::grant_receiving`])
    /// may leave files without a question. An experiment that nobody has
    /// reviewed, so only a person turns it on. Without it no offer looks at a
    /// grant. What a grant accepted before this turned false runs on: pause or
    /// revoke to stop it.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    fn receive_grants(&self) -> bool {
        false
    }

    /// A receive grant covers this offer: it is accepted, and
    /// [`incoming`](Self::incoming) is not asked. Tell the person, who did not
    /// see a question. The answer can stop the transfer and hears its events;
    /// [`received`](Self::received) says how it ended.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    fn granted(&self, offer: v2::grants::GrantedOffer) -> (Cancel, Events) {
        let _ = offer;
        (Cancel::never(), Events::default())
    }

    /// How long a person has to answer [`incoming`](Self::incoming),
    /// [`share`](Self::share) or [`pair`](Self::pair), 10 minutes by default.
    /// After that the question is dropped, and the other peer hears
    /// [`DeclineReason::NoAnswer`]. It may give up sooner by its own clock.
    fn answer_within(&self) -> Duration {
        PROMPT
    }

    /// The experiments of v2 §11.4 that this peer applies to what it receives:
    /// [`v2::capability::X_EXEC_MODE`], [`v2::capability::X_SYMLINK`], and
    /// [`v2::capability::X_TEXT_INTENT`] of §11.10, if the app has buttons for
    /// [`wire::Item::text_action`](crate::wire::Item::text_action). Only a
    /// person turns one on, and only where every destination can apply it:
    /// [`Folder::metadata`](crate::Folder::metadata) says what a
    /// [`FolderDelivery`](crate::FolderDelivery) can. An offer with a token
    /// applies only those that its [`Token::experiments`] names.
    fn metadata(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Whether what an attempt left of a file is still here for the next one,
    /// also after this peer was started again. Say `false` where files are only
    /// handed on, such as to a browser's downloads: then the peer does not say
    /// that it can pause or go on (v2 §4.3), and takes whole files.
    fn keeps_parts(&self) -> bool {
        true
    }

    /// Whether a peer that fetches from this one may see previews of the
    /// pictures it is offered (v2 §11.5). An experiment, so only a person
    /// turns it on.
    fn previews(&self) -> bool {
        false
    }

    /// A v2 peer connected, with which both sides may start any number of
    /// transfers over this one connection (v2 §4.2). Keep `session` to start
    /// some from here: that peer said no more than its
    /// [`Negotiated::peer`](v2::Negotiated::peer) proves, and may be a stranger.
    fn connected(&self, session: v2::Persistent) {
        let _ = session;
    }

    /// Whether to keep a v2 session with `peer` open while nothing runs over
    /// it, as for a peer whose offer this one took. Without it, a session
    /// whose peer started nothing ends after 30 s (v2 §4.2), so say `true` for
    /// peers that this app keeps in touch with. Asked once, as it starts.
    fn keeps(&self, peer: &str) -> bool {
        let _ = peer;
        false
    }

    /// This app's own experiments (v2 §11.7), which this peer lists in its
    /// `hello`: `x-` codes that §11 does not take. Others are left out, but with
    /// the feature `unstable-hold` not `x-peerdrop-hold` (v2 §11.11), whose
    /// messages the library answers itself: list it only where a person turned
    /// it on. Where
    /// the other peer lists one too, either side can send the other its
    /// messages with [`v2::Persistent::extension`].
    fn experiments(&self) -> Vec<String> {
        Vec::new()
    }

    /// A message of one of [`experiments`](Self::experiments) from `peer`, on a
    /// control stream of its own: `kind` is its `type`, and `body` its other
    /// fields, which nobody checked yet. `Some` answers with a message of the
    /// same type, `None` ends the stream without one. Dropped after 30 s.
    fn extension(
        &self,
        peer: &str,
        kind: &str,
        body: serde_json::Map<String, serde_json::Value>,
    ) -> BoxFuture<Option<serde_json::Map<String, serde_json::Value>>> {
        let _ = (peer, kind, body);
        Box::pin(async { None })
    }

    /// A sender asks whether this peer will hold a sealed file for a recipient
    /// (v2 §11.11). Asked only while [`State::open_hold_room`] is on, with every
    /// check that the library can make done. The library counts again after a
    /// yes, so this can only be stricter. Dropped after 10 s, and then nothing is
    /// reserved.
    #[cfg(feature = "unstable-hold")]
    fn hold(&self, request: v2::hold::HoldRequest) -> BoxFuture<v2::hold::HoldAnswer> {
        let _ = request;
        Box::pin(async { v2::hold::HoldAnswer::Denied })
    }

    /// How many bytes are free now where this peer would hold files, as
    /// `State::hold_free` measures it. `None`, as by default, counts as no room.
    #[cfg(feature = "unstable-hold")]
    fn hold_free(&self) -> Option<u64> {
        None
    }

    /// A holder brings a file that a paired sender sealed for this peer (v2
    /// §11.11), under a permission of [`State::choose_holders`]. Say yes with the
    /// folder's delivery of that *sender*, as if the file came straight from
    /// there. [`DeclineReason::UserDeclined`] is a person's no, or that of a rule
    /// they set: this peer signs it for the sender, and it is final. Anything
    /// else, as by default, means not now, and the holder tries again.
    /// [`Accepted::items`] is not looked at, as there is one file.
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    fn held(&self, offer: v2::hold::HeldOffer) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let _ = offer;
        Box::pin(async { Err(DeclineReason::Busy) })
    }

    /// The key of this peer's endpoint, to sign for a sender how its held file
    /// ended (v2 §11.11). Without it, as by default, this peer takes no file
    /// from a holder.
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    fn hold_key(&self) -> Option<iroh::SecretKey> {
        None
    }

    /// Whether peers may prove with a spoken code that they were invited:
    /// [`State::open_code`] for `x-short-code` makes one. An experiment whose
    /// cryptography has had no outside review, so only a person turns it on.
    fn short_code(&self) -> bool {
        false
    }

    /// Whether peers may pair with this one now, and how (v2 §11.3). Only a
    /// person turns it on, for a few minutes: the cryptography of the codes has
    /// had no outside review.
    fn pairing(&self) -> Option<v2::PairBy> {
        None
    }

    /// [`pairing`](Self::pairing), for `peer` alone: what this peer lists in
    /// its `hello` to it, and how it may pair. Say `None` for peers that should
    /// not pair, such as those that this app did not see nearby. Asked for
    /// each connection, before anything of it is known but its id.
    fn pairing_for(&self, peer: &str) -> Option<v2::PairBy> {
        let _ = peer;
        self.pairing()
    }

    /// `peer` knows the code, and its person sees this `number`. Show it here
    /// too. [`pair`](Self::pair) asks once that person said yes.
    fn pairing_number(&self, peer: &str, number: &str) {
        let _ = (peer, number);
    }

    /// Asks the person whether to pair. The answer holds how this peer shows
    /// itself to the other one. Dropped when the other peer gives up meanwhile.
    fn pair(
        &self,
        request: v2::PairRequest,
    ) -> BoxFuture<Result<(Profile, v2::PairAs), DeclineReason>> {
        let _ = request;
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }

    /// The peer is paired now.
    fn paired(&self, peer: v2::PairedPeer) {
        let _ = peer;
    }

    /// What the host took could not start: the destination of an offer had no
    /// room, or a pairing could not be stored (`Internal`).
    fn refused(&self, reason: DeclineReason) {
        let _ = reason;
    }

    /// A receive ended. Called before the sender has heard the results.
    fn received(&self, report: ReceiveReport);

    /// The items behind a pull token, or without one behind an open share. A
    /// token whose policy is `Ask` needs a person's yes here too.
    fn share(
        &self,
        peer: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        let _ = (peer, token);
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }

    /// [`share`](Self::share) for a peer that fetches over v2, where names go
    /// as they are (§6.3) and an offer holds more items. Collect the items with
    /// [`v2::from_paths`]. By default they are those of `share`.
    fn share_v2(
        &self,
        peer: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        self.share(peer, token)
    }

    /// Optionally add digests before a first v2 share offer when both peers
    /// support ranges. This can delay the offer but lets a receiver that
    /// opted into reuse request changed parts of a previous copy (§9.6).
    /// By default the files go straight to the offer.
    fn digest_first_offer(&self, items: Vec<Outgoing>) -> BoxFuture<Vec<Outgoing>> {
        Box::pin(async { items })
    }

    /// The peer is far away: give the large files of a first share offer their
    /// `blake3`, with [`v2::Outboards::digest_large`], and they arrive over
    /// several streams, and so faster. Reading them may take up to `within`. By
    /// default they go straight to the offer.
    fn digest_far_offer(&self, items: Vec<Outgoing>, within: Duration) -> BoxFuture<Vec<Outgoing>> {
        let _ = within;
        Box::pin(async { items })
    }

    /// Gives the files of a share their `blake3` on a retry. The receiver
    /// can then ask only for what it lacks (§7.4). Implement
    /// [`digest_again`](Self::digest_again) instead, which says how long that
    /// may take.
    fn digest(&self, items: Vec<Outgoing>) -> BoxFuture<Vec<Outgoing>> {
        Box::pin(async { items })
    }

    /// Gives these files of a share their `blake3` on a retry, with
    /// [`v2::Outboards::digest_until`], and the receiver can ask only for what it
    /// lacks (§7.4). Reading them may take up to `within`, and is dropped if the
    /// other peer leaves. By default this calls [`digest`](Self::digest).
    ///
    /// It is called first for the files that had a digest before and are not
    /// known to have arrived: without one they start again, so they get nearly all the time that
    /// the other peer waits. The rest gets up to a minute, in a second call.
    fn digest_again(&self, items: Vec<Outgoing>, within: Duration) -> BoxFuture<Vec<Outgoing>> {
        let _ = within;
        self.digest(items)
    }

    /// A peer accepted these items, before the first file byte leaves. A v1
    /// offer already carried any text. Keep the [`Canceller`] to let the person
    /// pause or cancel the transfer. [`shared`](Self::shared) says how it ended.
    /// One that only looked, or took nothing, comes there alone.
    fn sharing(&self, sharing: Sharing) {
        let _ = sharing;
    }

    /// A share was fetched, or not.
    fn shared(&self, peer: String, report: SendReport) {
        let _ = (peer, report);
    }
}

/// Connections served at once, in all and for one peer.
const CONNECTIONS: usize = 64;
const PER_PEER: usize = 8;
/// The questions of strangers that are open at once. One can wait for minutes.
const QUESTIONS: usize = 8;

/// Serves the connections an endpoint accepts on [`ALPN`](crate::ALPN) or
/// [`v2::ALPN`], held to the caps of §3.5. Clones share them.
#[derive(Clone)]
pub struct Server {
    served: Arc<Mutex<Vec<Served>>>,
    questions: Questions,
    /// When each peer was last found on this network. iroh looks for the paths
    /// to a peer only every 5 s, so the next connection may not show it in time.
    nearby: Arc<Mutex<HashMap<EndpointId, Instant>>>,
    route: v2::route::Ours,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            served: Arc::default(),
            questions: Questions(Arc::new(Semaphore::new(QUESTIONS))),
            nearby: Arc::default(),
            route: v2::route::Ours::default(),
        }
    }
}

/// Bounds what strangers ask of a person, all together.
#[derive(Clone)]
pub(crate) struct Questions(Arc<Semaphore>);

impl Questions {
    /// Holds a place while the person is asked. One who holds a token, or whose
    /// offer was taken before, always has one.
    pub(crate) fn ask(&self, stranger: bool) -> Result<Option<SemaphorePermit<'_>>, DeclineReason> {
        let place = stranger.then(|| self.0.try_acquire());
        place.transpose().map_err(|_| DeclineReason::Busy)
    }
}

/// Where a connection or an attempt at one comes from, or `None` for a relay.
/// One device can have every address of an IPv6 network.
pub(crate) fn came_from(ip: Option<IpAddr>) -> Option<IpAddr> {
    Some(match ip?.to_canonical() {
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
        ip => ip,
    })
}

/// Where a connection comes from: the address, or for a relayed one the key.
pub(crate) type Origin = (Option<IpAddr>, Option<EndpointId>);

/// The origin of a handshake. A relay says whose key sent it. That key proves
/// nothing yet, but one that tries again and again pushes out its own.
pub(crate) fn origin(from: &iroh::endpoint::IncomingAddr) -> Origin {
    match from {
        iroh::endpoint::IncomingAddr::Ip(addr) => (came_from(Some(addr.ip())), None),
        iroh::endpoint::IncomingAddr::Relay { endpoint_id, .. } => (None, Some(*endpoint_id)),
        _ => (None, None),
    }
}

/// How many connections may be in their handshake at once.
pub(crate) const HANDSHAKES: usize = 64;

/// The handshakes that run, oldest first, by where they come from. Nobody has
/// proved a key yet, so no peer is known here: when there are too many, one
/// of the busiest source makes room. An honest one ends within a few round
/// trips, and nobody is turned away.
#[derive(Default)]
pub(crate) struct Handshakes(Mutex<Vec<(Origin, oneshot::Sender<()>)>>);

impl Handshakes {
    /// The handshake has to drop the receiver when it is over, and to end when
    /// that resolves.
    pub(crate) fn begin(&self, from: Origin) -> oneshot::Receiver<()> {
        let mut running = lock(&self.0);
        running.retain(|(_, push_out)| !push_out.is_closed());
        if running.len() >= HANDSHAKES {
            let all: Vec<_> = running.iter().map(|(from, _)| *from).collect();
            if let Some(at) = surplus(&all) {
                running.remove(at);
            }
        }
        let (push_out, pushed_out) = oneshot::channel();
        running.push((from, push_out));
        pushed_out
    }
}

/// Who leaves when there are too many, of `all` in the order they came: the
/// first of those who share an address with the most others. So a flood from
/// one device pushes out its own. All relayed ones share the address `None`, so
/// they never push out a direct one, and of them the busiest key goes first.
pub(crate) fn surplus(all: &[Origin]) -> Option<usize> {
    let alike = |from: &Origin| {
        let there = all.iter().filter(|other| other.0 == from.0);
        (
            there.count(),
            all.iter().filter(|other| *other == from).count(),
        )
    };
    let most = all.iter().map(alike).max()?;
    all.iter().position(|from| alike(from) == most)
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Server")
    }
}

struct Served {
    conn: Connection,
    from: Origin,
    /// Whether the host let it do something. The others are strangers.
    known: Arc<AtomicBool>,
}

impl Server {
    /// Answers peers on `endpoint` until it closes, as [`Node::serve`] does,
    /// for a peer that has no [`Node`], such as a web page. It finds out first
    /// what an attempt that a crash broke off did save (v2 §9.3).
    ///
    /// [`Node`]: crate::Node
    /// [`Node::serve`]: crate::Node::serve
    pub async fn accept(&self, endpoint: &iroh::Endpoint, host: Arc<dyn Host>) {
        host.state().clone().recover().await;
        let me = endpoint.id().to_string();
        let handshakes = Handshakes::default();
        while let Some(incoming) = endpoint.accept().await {
            let pushed_out = handshakes.begin(origin(&incoming.remote_addr()));
            let (server, me, host) = (self.clone(), me.clone(), host.clone());
            n0_future::task::spawn(async move {
                let conn = tokio::select! {
                    conn = n0_future::time::timeout(Duration::from_secs(20), incoming) => conn,
                    _ = pushed_out => return,
                };
                if let Ok(Ok(conn)) = conn {
                    // A peer that breaks the rules only loses its connection.
                    let _ = server.serve(conn, &me, &*host).await;
                }
            });
        }
    }

    /// For an endpoint that keeps to `route`.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn on(route: v2::route::Ours) -> Self {
        Self {
            route,
            ..Self::default()
        }
    }

    /// Serves one connection to its end. `me` is this endpoint's own id.
    pub async fn serve(
        &self,
        conn: impl Into<Connection>,
        me: &str,
        host: &dyn Host,
    ) -> Result<(), Error> {
        let conn = conn.into();
        let Some(slot) = self.take(&conn) else {
            turn_away(&conn);
            return Ok(());
        };
        let peer = conn.remote_id();
        let (found, nearby) = watch::channel(self.was_nearby(&peer));
        let was_here = AtomicBool::new(false);
        let watching = async {
            if had_local_path(&conn).await {
                lock(&self.nearby).insert(peer, Instant::now());
                found.send_replace(true);
                was_here.store(true, Ordering::Relaxed);
                // One that ended without a goodbye may have left before. Noted at
                // once: a session that closes it too replaces the reason.
                let goodbye = matches!(conn.closed().await, ConnectionError::ApplicationClosed(_));
                was_here.store(goodbye, Ordering::Relaxed);
            }
            std::future::pending::<()>().await;
        };
        let serving = async {
            if conn.alpn() == v2::ALPN {
                return v2::serve::serve(conn.clone(), me, host, &slot, nearby, &self.route).await;
            }
            serve_known(conn.clone(), me, host, &slot, nearby).await
        };
        let served = tokio::select! {
            biased;
            () = watching => unreachable!("it never ends"),
            served = serving => served,
        };
        // The moment counts from here, however long this took, also where iroh
        // closed the local path for a VPN's.
        if served.is_ok() && was_here.into_inner() {
            lock(&self.nearby).insert(peer, Instant::now());
        }
        served
    }

    /// The connections of peers that the host took something from.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn known(&self) -> Vec<Connection> {
        let served = lock(&self.served);
        let known = served.iter().filter(|s| s.known.load(Ordering::Relaxed));
        known.map(|s| s.conn.clone()).collect()
    }

    /// Whether `peer` was on this network a moment ago, and forgets who was there
    /// before that.
    fn was_nearby(&self, peer: &EndpointId) -> bool {
        let mut nearby = lock(&self.nearby);
        nearby.retain(|_, found| found.elapsed() < LOCAL_PATH);
        nearby.contains_key(peer)
    }

    /// A place for `conn`, or `None`. When every place is taken, a stranger
    /// leaves: idle ones must not lock others out.
    fn take(&self, conn: &Connection) -> Option<Slot> {
        let mut served = lock(&self.served);
        let peer = conn.remote_id();
        if served.iter().filter(|s| s.conn.remote_id() == peer).count() >= PER_PEER {
            return None;
        }
        if served.len() >= CONNECTIONS {
            let stranger = |s: &&Served| !s.known.load(Ordering::Relaxed);
            let strangers: Vec<_> = served.iter().filter(stranger).collect();
            let from: Vec<_> = strangers.iter().map(|s| s.from).collect();
            let leaves = strangers[surplus(&from)?];
            let id = leaves.conn.stable_id();
            turn_away(&leaves.conn);
            served.retain(|s| s.conn.stable_id() != id);
        }
        // The first one, before iroh finds better ones.
        let first = conn.paths().iter().find_map(|path| match &path.remote {
            TransportAddr::Ip(addr) => Some(addr.ip()),
            _ => None,
        });
        let known = Arc::new(AtomicBool::new(false));
        served.push(Served {
            conn: conn.clone(),
            from: (came_from(first), first.is_none().then_some(peer)),
            known: known.clone(),
        });
        Some(Slot {
            server: self.clone(),
            id: conn.stable_id(),
            known,
            previews: v2::preview::Budget::default(),
        })
    }
}

/// In v2 code 1 would say that the peer broke the protocol (v2 §3.5).
fn turn_away(conn: &Connection) {
    let code = u32::from(conn.alpn() != v2::ALPN);
    conn.close(code.into(), b"busy");
}

pub(crate) struct Slot {
    server: Server,
    id: usize,
    known: Arc<AtomicBool>,
    /// What the connection may still ask of previews (v2 §11.5).
    pub(crate) previews: v2::preview::Budget,
}

impl Slot {
    /// For a connection of this peer's own, which takes nobody's place.
    pub(crate) fn alone() -> Self {
        Self {
            server: Server::default(),
            id: 0,
            known: Arc::default(),
            previews: v2::preview::Budget::default(),
        }
    }

    /// For whoever may outlive the connection. The place itself goes with
    /// `self`.
    pub(crate) fn share(&self) -> Self {
        let mut shared = Self::alone();
        shared.server.questions = self.server.questions.clone();
        shared.known = self.known.clone();
        shared
    }

    /// This peer is no stranger: none of them can push it out from here on.
    pub(crate) fn keep(&self) {
        self.known.store(true, Ordering::Relaxed);
    }

    pub(crate) fn kept(&self) -> bool {
        self.known.load(Ordering::Relaxed)
    }

    pub(crate) fn questions(&self) -> &Questions {
        &self.server.questions
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.server.served).retain(|s| s.conn.stable_id() != self.id);
    }
}

/// Serves `conn`, and keeps its slot once the host took an offer or a share
/// from this peer, now or before. Until then it is a stranger, who may have to make room.
async fn serve_known(
    conn: Connection,
    me: &str,
    host: &dyn Host,
    slot: &Slot,
    nearby: watch::Receiver<bool>,
) -> Result<(), Error> {
    let peer = conn.remote_id().to_string();
    let opened = n0_future::time::timeout(REPLY_TIMEOUT, Control::accept(&conn));
    let mut serving = Serving {
        conn: &conn,
        control: opened.await.map_err(|_| Error::Timeout)??,
        me,
        peer,
        host,
        theirs: None,
        challenge: None,
        slot,
        nearby,
    };
    let served = serving.run().await;
    if let Err(Error::Unexpected | Error::Protocol(_)) = &served {
        conn.close(2u32.into(), b"protocol error");
    } else {
        serving.control.finish();
        // The last message must arrive before the connection goes.
        let _ = n0_future::time::timeout(Duration::from_secs(5), conn.closed()).await;
        conn.close(0u32.into(), b"");
    }
    served
}

struct Serving<'a> {
    conn: &'a Connection,
    control: Control,
    me: &'a str,
    peer: String,
    host: &'a dyn Host,
    /// What the other peer can do, once it greeted.
    theirs: Option<Vec<String>>,
    /// Good for one proof (§3.4).
    challenge: Option<[u8; 32]>,
    slot: &'a Slot,
    /// Whether a local path was found yet.
    nearby: watch::Receiver<bool>,
}

/// What became of an offer or a fetch: run to its end, or declined.
type Handled = Result<Result<(), DeclineReason>, Error>;

impl Serving<'_> {
    async fn run(&mut self) -> Result<(), Error> {
        // Nobody needs more, and each one can cost a disk write or a question.
        for _ in 0..MESSAGES {
            let message = match self.control.reply(MAX_LIST_MESSAGE).await {
                Ok(message) => message,
                // It said all it had to, or fell silent.
                Err(Error::Connection(_) | Error::Timeout) => return Ok(()),
                Err(error) => return Err(error),
            };
            match message {
                Message::Probe => return self.probe().await,
                Message::Hello(hello) if hello.protocol == PROTOCOL => self.greet(hello).await?,
                Message::Offer(offer) if offer.protocol == PROTOCOL => {
                    offer.check()?;
                    match self.offer(&offer).await? {
                        Ok(()) => return Ok(()),
                        Err(reason) => self.decline(Some(offer.transfer_id), reason).await?,
                    }
                }
                Message::Fetch {
                    protocol: PROTOCOL,
                    auth,
                    delivery_id,
                } if self.theirs.is_some() => match self.fetch(auth, delivery_id).await? {
                    Ok(()) => return Ok(()),
                    Err(reason) => self.decline(None, reason).await?,
                },
                Message::DeliveryCheck { delivery_id } if self.theirs.is_some() => {
                    let state = self.host.state().clone();
                    let key = Key::new(Side::Receiver, &self.peer, &delivery_id);
                    state.recover_one(&key).await;
                    let (state, items) = state.status(&self.peer, &delivery_id)?;
                    let status = Message::DeliveryStatus {
                        delivery_id,
                        state,
                        items,
                    };
                    self.control.say(&status).await?;
                }
                Message::Hello(Hello { protocol, .. }) | Message::Fetch { protocol, .. }
                    if protocol != PROTOCOL =>
                {
                    return self.decline(None, DeclineReason::Unsupported).await;
                }
                Message::Offer(offer) => {
                    let id = Some(offer.transfer_id);
                    return self.decline(id, DeclineReason::Unsupported).await;
                }
                // Late word on an offer that was declined.
                Message::Cancel { .. } => {}
                _ => return Err(Error::Unexpected),
            }
        }
        Ok(())
    }

    fn can(&self, capability: &str) -> bool {
        let theirs = self.theirs.as_ref();
        theirs.is_some_and(|all| all.iter().any(|c| c == capability))
    }

    async fn decline(&mut self, id: Option<String>, reason: DeclineReason) -> Result<(), Error> {
        let decline = Message::Decline {
            transfer_id: id,
            reason: reason.over_v1(),
        };
        self.control.say(&decline).await
    }

    async fn probe(&mut self) -> Result<(), Error> {
        let nearby = find_local_path(&mut self.nearby).await;
        let shown = match self.unpaired()? {
            true => None,
            false => self.host.profile(&self.peer, nearby),
        };
        let answer = match shown {
            Some(profile) => Message::Profile {
                protocol: PROTOCOL,
                profile,
                capabilities: capability::ALL.map(str::to_owned).to_vec(),
            },
            None => Message::Refused {
                reason: "not_discoverable".into(),
            },
        };
        self.control.say(&answer).await
    }

    /// Whether the person ended the trust in this peer over v2 (v2 §11.3).
    fn unpaired(&self) -> Result<bool, Error> {
        let known = self.host.state().peer(&self.peer)?;
        Ok(known.is_some_and(|p| p.trust == v2::Trust::Revoked))
    }

    fn profile(&self) -> Option<Profile> {
        if self.unpaired().unwrap_or(true) {
            return None;
        }
        self.host.profile(&self.peer, *self.nearby.borrow())
    }

    async fn greet(&mut self, hello: Hello) -> Result<(), Error> {
        self.theirs = Some(hello.capabilities);
        let challenge = random::<32>();
        self.challenge = Some(challenge);
        let profile = self.profile();
        let challenge = Some(HEXLOWER.encode(&challenge));
        let hello = Hello::new(profile, &capability::ALL, challenge);
        self.control.say(&Message::Hello(hello)).await
    }

    /// Checks the proof in a message. The challenge is spent either way.
    fn prove(
        &mut self,
        auth: Option<&Auth>,
        operation: Operation,
    ) -> Result<Option<Token>, DeclineReason> {
        let Some(auth) = auth else {
            return Ok(None);
        };
        let challenge = self.challenge.take();
        let state = self.host.state();
        let token = state.check_proof(auth, challenge, self.me, &self.peer, operation)?;
        // Strangers can't push out one who waits for a person's answer.
        self.slot.keep();
        Ok(Some(token))
    }

    /// Whether the token went while the attempt waited for its turn.
    fn revoked(&self, token: Option<&Token>) -> Result<bool, Error> {
        match token {
            Some(token) => Ok(self.host.state().token(&token.id())?.is_none()),
            None => Ok(false),
        }
    }

    /// How far this device trusts the peer over v2. `Err`: its person unpaired
    /// it, and no token lets it in.
    fn trust(
        &self,
        token: Option<&Token>,
    ) -> Result<Result<Option<v2::PairedPeer>, DeclineReason>, Error> {
        let known = self.host.state().peer(&self.peer)?;
        let revoked = |p: &v2::PairedPeer| p.trust == v2::Trust::Revoked;
        if token.is_none() && known.as_ref().is_some_and(revoked) {
            return Ok(Err(DeclineReason::Unauthorized));
        }
        Ok(Ok(known.filter(|p| !revoked(p))))
    }

    /// Receives what `offer` holds.
    async fn offer(&mut self, offer: &Offer) -> Handled {
        let token = match self.prove(offer.auth.as_ref(), Operation::Offer) {
            Ok(token) => token,
            Err(reason) => return Ok(Err(reason)),
        };
        let paired = match self.trust(token.as_ref())? {
            Ok(paired) => paired,
            Err(reason) => return Ok(Err(reason)),
        };
        let ways = v2::serve::Ways {
            token: token.as_ref(),
            paired: paired.as_ref(),
        };
        let state = self.host.state().clone();
        let delivery = offer.delivery();
        let key = Key::new(Side::Receiver, &self.peer, delivery);
        let Some(_turn) = state.attempt(&key, TURN, Some(self.conn)).await else {
            return Ok(Err(DeclineReason::Busy));
        };
        if self.revoked(token.as_ref())? {
            return Ok(Err(DeclineReason::TokenInvalid));
        }
        let mut take = offer.items.clone();
        take.retain(receive::acceptable);
        let reserved = token.as_ref().map(|t| state.reserve(t, &key, &take));
        let mut reserved = match reserved.transpose() {
            Ok(reserved) => reserved,
            Err(reason) => return Ok(Err(reason)),
        };
        let known = state.record(&key)?;
        // A delivery stays with its target: "saved" must never speak of
        // another token's folder (§3.7). A newer token for the same one is fine.
        let scope = token.as_ref().map(|t| t.grant.digest());
        let other = |k: &Record| k.scope != scope || !k.matches(&offer.items);
        if known.as_ref().is_some_and(other) {
            return Ok(Err(DeclineReason::DeliveryConflict));
        }
        if known.is_some() {
            // Its offer was taken before, so no stranger pushes it out, also
            // while the person is asked about the rest.
            self.slot.keep();
        }
        let here = |item: &Item| {
            let result = known.as_ref().and_then(|k| k.result(&item.id));
            result.filter(|r| r.arrived()).cloned()
        };
        let arrived: Vec<_> = offer.items.iter().filter_map(here).collect();
        take.retain(|item| here(item).is_none());
        if take.is_empty() {
            if arrived.is_empty() {
                return Ok(Err(DeclineReason::Unsupported));
            }
            // Nothing is left to take: the sender learns how each item ended.
            let left_out = |item: &Item| ItemResult::new(&item.id, Status::Skipped);
            let results = offer.items.iter();
            let results = results.map(|i| here(i).unwrap_or_else(|| left_out(i)));
            let results = results.collect();
            receive::tell(self.conn, &mut self.control, offer, results, None).await?;
            return Ok(Ok(()));
        }
        let nearby = match token {
            None => find_local_path(&mut self.nearby).await,
            Some(_) => *self.nearby.borrow(),
        };
        let incoming = Incoming {
            peer: self.peer.clone(),
            sender: offer.sender.clone().unwrap_or_default().cleaned(),
            delivery_id: delivery.to_owned(),
            items: take.clone(),
            already_here: arrived.len(),
            token: token.clone(),
            met_by_code: None,
            paired: None,
            key_changed: None,
            conn: self.conn.clone(),
            previews: Vec::new(),
            #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
            not_covered: None,
            nearby,
        };
        let questions = self.slot.questions();
        let question = match questions.ask(token.is_none() && known.is_none()) {
            Ok(question) => question,
            Err(reason) => return Ok(Err(reason)),
        };
        let accepted = match self.ask(self.host.incoming(incoming), ways).await {
            Asked::Yes(accepted) => accepted,
            Asked::No(reason) => return Ok(Err(reason)),
            Asked::Withdrawn => return Ok(Ok(())),
        };
        drop(question);
        accepted.select(&mut take);
        if take.is_empty() {
            return Ok(Err(DeclineReason::UserDeclined));
        }
        if let Err(reason) = accepted.destination.prepare(&take).await {
            self.host.refused(reason);
            return Ok(Err(reason));
        }
        // All on disk before `accept` leaves, so a crash keeps the use spent
        // and the retry matching (§3.4, §3.7).
        let mut journal = state.journal(&key, &self.peer, delivery, &offer.items, scope)?;
        if let Some(reserved) = &mut reserved {
            reserved.spend(&take)?;
        }
        let counted = Counted {
            inner: &*accepted.destination,
            allowance: reserved.as_ref().and_then(Reservation::allowance),
        };
        self.slot.keep();
        let canceller = Canceller::default();
        let resume = self.can(capability::RESUME);
        let events = accepted.events.clone();
        let (outcome, path) = {
            let running = receive::Run {
                conn: self.conn,
                control: &mut self.control,
                offer,
                take: &take,
                destination: &counted,
                journal: &mut journal,
                resume,
                cancel: canceller.token(),
                events: accepted.events,
            }
            .go();
            let running = follow(self.conn, &events, running);
            tokio::pin!(running);
            tokio::select! {
                outcome = &mut running => outcome,
                () = stopped(&state, ways, &accepted.cancel) => {
                    canceller.cancel();
                    running.await
                }
            }
        };
        // Saved, remembered, then told (§3.7). On an error, files may still be
        // on their way.
        match &outcome {
            Ok(_) => journal.finish()?,
            Err(_) => journal.write()?,
        }
        let results = receive::results(offer, &journal, &take);
        let mut report = ReceiveReport::new(&self.peer, offer, &results);
        report.path = path;
        match outcome {
            Ok(outcome) => (report.cancelled, report.error) = (outcome.cancelled, outcome.lost),
            Err(error) => report.error = Some(error),
        }
        let lost = report.error.is_some();
        self.host.received(report);
        if !lost {
            let destination = Some(&*accepted.destination);
            receive::tell(self.conn, &mut self.control, offer, results, destination).await?;
        }
        Ok(Ok(()))
    }

    /// Waits for the host's answer, unless the peer gives up first or a way in
    /// is closed.
    async fn ask<T>(
        &mut self,
        asking: BoxFuture<Result<T, DeclineReason>>,
        ways: v2::serve::Ways<'_>,
    ) -> Asked<T> {
        let state = self.host.state().clone();
        let patience = self.host.answer_within();
        tokio::select! {
            biased;
            reason = ways.over(&state) => Asked::No(reason),
            answer = asking => match (answer, ways.withdrawn(&state)) {
                (Err(reason), _) | (_, Ok(Some(reason))) => Asked::No(reason),
                (Ok(yes), Ok(None)) => Asked::Yes(yes),
                (_, Err(_)) => Asked::No(DeclineReason::Internal),
            },
            // A cancel, or anything else that does not belong here.
            _ = self.control.hear(MAX_CONTROL_MESSAGE) => Asked::Withdrawn,
            _ = self.conn.closed() => Asked::Withdrawn,
            () = n0_future::time::sleep(patience) => Asked::No(DeclineReason::NoAnswer),
        }
    }

    /// Sends the share a `fetch` asks for.
    async fn fetch(&mut self, auth: Option<Auth>, wanted: Option<String>) -> Handled {
        let token = match self.prove(auth.as_ref(), Operation::Fetch) {
            Ok(token) => token,
            Err(reason) => return Ok(Err(reason)),
        };
        let paired = match self.trust(token.as_ref())? {
            Ok(paired) => paired,
            Err(reason) => return Ok(Err(reason)),
        };
        let ways = v2::serve::Ways {
            token: token.as_ref(),
            paired: paired.as_ref(),
        };
        let state = self.host.state().clone();
        let question = match self.slot.questions().ask(token.is_none()) {
            Ok(question) => question,
            Err(reason) => return Ok(Err(reason)),
        };
        let sharing = self.host.share(self.peer.clone(), token.clone());
        let outgoing = match self.ask(sharing, ways).await {
            Asked::Yes(outgoing) => outgoing,
            Asked::No(reason) => return Ok(Err(reason)),
            Asked::Withdrawn => return Ok(Ok(())),
        };
        drop(question);
        self.slot.keep();
        let items: Vec<Item> = outgoing.iter().map(|o| o.item.clone()).collect();
        let token_id = token.as_ref().map(Token::id);
        let has_text = items.iter().any(|i| i.kind == ItemKind::Text);
        // Carry on the delivery asked for, if it is this peer's, on this
        // token, and unchanged; or the one it may have missed the offer of.
        let known = match (&wanted, &token_id) {
            (Some(id), _) => state.record(&Key::new(Side::Sender, &self.peer, id))?,
            (None, Some(token)) if has_text => state.unanswered(token, &self.peer)?,
            _ => None,
        };
        let known = known.filter(|k| k.scope == token_id && k.matches(&items));
        let retry = known.is_some();
        let delivery = known.map_or_else(new_id, |k| k.delivery);
        let key = Key::new(Side::Sender, &self.peer, &delivery);
        let Some(_turn) = state.attempt(&key, TURN, Some(self.conn)).await else {
            return Ok(Err(DeclineReason::Busy));
        };
        if let Some(reason) = ways.withdrawn(&state)? {
            return Ok(Err(reason));
        }
        let reserved = token.as_ref().map(|t| state.reserve(t, &key, &items));
        let mut reserved = match reserved.transpose() {
            Ok(reserved) => reserved,
            Err(reason) => return Ok(Err(reason)),
        };
        let canceller = Canceller::default();
        let mut journal = None;
        let mut begin = |accepted: Option<HashSet<&str>>| -> Result<(), Error> {
            if ways.withdrawn(&state)?.is_some() {
                canceller.cancel();
                return Ok(());
            }
            if journal.is_none() {
                let token = token_id.clone();
                journal = Some(state.journal(&key, &self.peer, &delivery, &items, token)?);
                if let Some(reserved) = &mut reserved {
                    // shortcut: all of the share, also if the receiver leaves
                    // items out; count its `accept` once that choice matters.
                    reserved.spend(&items)?;
                }
            }
            if let Some(accepted) = accepted {
                let taken = items
                    .iter()
                    .filter(|item| accepted.contains(item.id.as_str()));
                self.host.sharing(Sharing {
                    peer: self.peer.clone(),
                    delivery_id: delivery.clone(),
                    items: taken.cloned().collect(),
                    conn: self.conn.clone(),
                    canceller: canceller.clone(),
                });
            }
            Ok(())
        };
        let offer = Offer {
            protocol: PROTOCOL,
            transfer_id: new_id(),
            delivery_id: Some(delivery.clone()),
            sender: self.profile(),
            auth: None,
            items: items.clone(),
        };
        if send::fits(&offer).is_err() {
            return Ok(Err(DeclineReason::TooLarge));
        }
        if has_text {
            // The offer itself gives the text away (§3.4).
            begin(None)?;
        }
        let never = Cancel::never();
        let resume = self.can(capability::RESUME);
        let events = Events::default();
        let (report, path) = {
            let running = send::Run {
                conn: self.conn,
                control: &mut self.control,
                offer,
                sources: send::sources(outgoing),
                resume,
                retry,
                answer_within: ANSWER,
                max_rate: None,
                cancel: canceller.token(),
                events: events.clone(),
            }
            .go(|accepted| begin(Some(accepted)));
            let running = follow(self.conn, &events, running);
            tokio::pin!(running);
            tokio::select! {
                report = &mut running => report,
                () = stopped(&state, ways, &never) => {
                    canceller.cancel();
                    running.await
                }
            }
        };
        let report = SendReport { path, ..report? };
        let noted = if let Some(journal) = &mut journal {
            journal.record.answered |= report.error.is_none();
            journal.write()
        } else {
            Ok(())
        };
        self.host.shared(self.peer.clone(), report);
        noted?;
        // The sender ends the connection once it has the results (§3.2).
        self.conn.close(0u32.into(), b"");
        Ok(Ok(()))
    }
}

enum Asked<T> {
    Yes(T),
    No(DeclineReason),
    /// The peer cancelled or left: say nothing (§3.2, cancel rule 6).
    Withdrawn,
}

/// Resolves when this side cancels, or when a way in is closed, which also
/// stops what it let in (§3.4, v2 §11.3).
async fn stopped(state: &State, ways: v2::serve::Ways<'_>, cancel: &Cancel) {
    tokio::select! {
        _ = ways.over(state) => {}
        () = cancel.cancelled() => {}
    }
}

/// Resolves once the token is revoked; never without one.
pub(crate) async fn revoked(state: &State, token: Option<&str>) {
    let Some(token) = token else {
        return std::future::pending().await;
    };
    // shortcut: asks the store once a second, as another process may have
    // revoked it; watch the store if that ever costs too much.
    while !matches!(state.token(token), Ok(None)) {
        n0_future::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    /// The answer about a peer whose local path comes `after` that many seconds,
    /// where iroh lists some path all the time or not, and how long it took.
    async fn waited(after: Option<u64>, listed: bool, gone: Option<u64>) -> (bool, u64) {
        let start = tokio::time::Instant::now();
        let (found, mut nearby) = watch::channel(false);
        let comes = async {
            if let Some(after) = after {
                tokio::time::sleep(Duration::from_secs(after)).await;
                found.send_replace(true);
            }
            std::future::pending::<()>().await;
        };
        let leaves = async {
            match gone {
                Some(gone) => tokio::time::sleep_until(start + Duration::from_secs(gone)).await,
                None => std::future::pending().await,
            }
        };
        let near = tokio::select! {
            near = find_late_path(&mut nearby, || listed, leaves) => near,
            () = comes => unreachable!("it never ends"),
        };
        (near, start.elapsed().as_secs())
    }

    /// Nothing listed says nothing of where a peer is, so it gets longer (v2 §9.1, #590).
    #[tokio::test(start_paused = true)]
    async fn a_peer_with_no_listed_path_gets_longer_to_show_a_local_one() {
        assert_eq!(waited(Some(3), true, None).await, (true, 3));
        assert_eq!(waited(Some(8), true, None).await, (false, 6));
        assert_eq!(waited(Some(8), false, None).await, (true, 8));
        assert_eq!(waited(None, false, None).await, (false, 15));
        // One that left holds its place no longer.
        assert_eq!(waited(None, false, Some(9)).await, (false, 9));
        // The first timer may only be polled again at 10 s on a busy receiver.
        let (answer, ()) = tokio::join!(
            biased;
            waited(Some(17), false, None),
            tokio::time::advance(Duration::from_secs(10)),
        );
        assert_eq!(answer, (false, 15));
    }
}
