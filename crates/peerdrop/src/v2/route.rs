//! Which paths a peer allows (§5), and whether a connection has one.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::connection::{Connection, WeakConnection};
use iroh::{RelayUrl, TransportAddr};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};

use super::{Close, Hello};
use crate::control::Error;

/// How long a session may look for a path it may stay on (§5.2, step 1).
pub(crate) const CONTROL_PATH: Duration = Duration::from_secs(10);
/// How long a sender may look for a path for file bytes (§5.2, step 2).
pub(crate) const PAYLOAD_PATH: Duration = Duration::from_secs(30);

/// How often to see whether this device still is on the networks of a transfer
/// that may not leave them. iroh takes 250 ms to act on a change.
pub(crate) const LOOK: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RoutePolicy {
    #[default]
    Auto,
    DirectOnly,
    LocalOnly,
    PrivateOnly,
}

/// What this end of a connection keeps to. The default is `auto` on an endpoint
/// that this crate did not make, which may have relays.
#[derive(Debug, Clone, Default)]
pub(crate) struct Ours {
    pub(crate) policy: RoutePolicy,
    /// The endpoint has no relay transport.
    pub(crate) relayless: bool,
    /// The relays on this peer's own list.
    pub(crate) relays: Arc<[RelayUrl]>,
    /// A DNS server is on that list.
    pub(crate) dns: bool,
    /// Lists `x-compress-zstd` (§11.6).
    pub(crate) compress: bool,
    /// Lists `x-small-batch` (§11.9).
    pub(crate) small_batch: bool,
    /// Where this peer listens for TCP, to tell a peer that pairs with it.
    #[cfg(feature = "lan-tcp")]
    pub(crate) lan_tcp: crate::lan_tcp::Listening,
    /// The connections that left the networks this end allows.
    pub(crate) strays: Strays,
}

/// Connections closed for leaving the permitted networks.
/// A session check or `Node::stay_local` may race [`lost`]: whichever closes, the
/// transfer still ends with [`Error::NoRoute`]. Each is forgotten with its
/// connection.
#[derive(Debug, Clone, Default)]
pub(crate) struct Strays(Arc<Mutex<Vec<(usize, WeakConnection)>>>);

impl Strays {
    /// Call before closing `conn`.
    pub(crate) fn mark(&self, conn: &Connection) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, weak)| weak.upgrade().is_some());
        all.push((conn.stable_id(), conn.weak_handle()));
    }

    /// Whether both are of one node.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn marked(&self, conn: &Connection) -> bool {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A gone connection's id may be another's now.
        all.iter()
            .any(|(id, weak)| *id == conn.stable_id() && weak.upgrade().is_some())
    }
}

/// `error`, or [`Error::NoRoute`] if it came of `conn` closing because it left
/// the networks this end allows. Other ends stay what they are.
pub(crate) fn why_closed(conn: &Connection, ours: &Ours, error: Error) -> Error {
    match error {
        Error::Connection(_) if ours.strays.marked(conn) => LEFT,
        error => error,
    }
}

const LEFT: Error = Error::NoRoute("the last one was lost");

impl Ours {
    /// Whether this peer can keep a session with `theirs`. `direct_only` and
    /// `local_only` are promises: that end has no relay, and a connection has
    /// two ends (§5.2). `private_only` is no such promise, so this end needs to
    /// be without relays that are not on its own list.
    pub(crate) fn honours(&self, theirs: &Hello) -> bool {
        self.relayless
            || self.policy == RoutePolicy::PrivateOnly
            || theirs.route_policy != RoutePolicy::PrivateOnly
    }

    /// Whether this peer may dial `relay`. iroh dials any that it is given,
    /// also one that its endpoint was not set up with.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn dials(&self, relay: &RelayUrl) -> bool {
        let listed = self.policy != RoutePolicy::PrivateOnly || self.relays.contains(relay);
        !self.relayless && listed
    }

    pub(crate) fn kind(&self, addr: &TransportAddr) -> PathKind {
        match addr {
            addr if is_local(addr) => PathKind::LanDirect,
            TransportAddr::Ip(_) => PathKind::OtherDirect,
            TransportAddr::Relay(url) if self.relays.contains(url) => PathKind::PrivateRelay,
            // What this peer does not know is trusted no more than a public relay.
            _ => PathKind::PublicRelay,
        }
    }
}

impl RoutePolicy {
    /// The four columns of §5.1.
    #[must_use]
    pub fn permissions(self) -> Permissions {
        let (lookup, signaling, direct, payload) = match self {
            Self::Auto => (Services::All, Services::All, Direct::Any, Services::All),
            Self::DirectOnly => (Services::All, Services::All, Direct::Any, Services::None),
            Self::LocalOnly => (Services::None, Services::None, Direct::Lan, Services::None),
            Self::PrivateOnly => (
                Services::Private,
                Services::Private,
                Direct::Any,
                Services::Private,
            ),
        };
        Permissions {
            public_lookup: lookup,
            signaling_relay: signaling,
            direct_paths: direct,
            payload_relay: payload,
        }
    }
}

/// Which relays or lookup services may be used. Each one allows more than the
/// one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Services {
    None,
    /// Only those on this peer's own list.
    Private,
    All,
}

/// Which direct paths may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direct {
    Lan,
    Any,
}

/// What a policy permits, or two of them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Permissions {
    pub public_lookup: Services,
    pub signaling_relay: Services,
    pub direct_paths: Direct,
    pub payload_relay: Services,
}

/// Where a path runs, as this peer judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathKind {
    LanDirect,
    OtherDirect,
    PrivateRelay,
    PublicRelay,
}

impl Permissions {
    /// What both allow, column by column (§5.2).
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        Self {
            public_lookup: self.public_lookup.min(other.public_lookup),
            signaling_relay: self.signaling_relay.min(other.signaling_relay),
            direct_paths: self.direct_paths.min(other.direct_paths),
            payload_relay: self.payload_relay.min(other.payload_relay),
        }
    }

    /// Whether the connection may stay on such a path.
    #[must_use]
    pub fn control_on(&self, path: PathKind) -> bool {
        self.on(path, self.signaling_relay)
    }

    /// Whether file bytes may use such a path.
    #[must_use]
    pub fn payload_on(&self, path: PathKind) -> bool {
        self.on(path, self.payload_relay)
    }

    fn on(&self, path: PathKind, relays: Services) -> bool {
        match path {
            PathKind::LanDirect => true,
            PathKind::OtherDirect => self.direct_paths == Direct::Any,
            PathKind::PrivateRelay => relays >= Services::Private,
            PathKind::PublicRelay => relays == Services::All,
        }
    }
}

/// Whether `addr` is on a network of this device (§9.1). A browser has only
/// relays.
#[cfg_attr(target_family = "wasm", expect(unused_variables))]
pub(crate) fn is_local(addr: &TransportAddr) -> bool {
    #[cfg(not(target_family = "wasm"))]
    return matches!(addr, TransportAddr::Ip(addr) if crate::lan::Lan::now().holds(addr));
    #[cfg(target_family = "wasm")]
    return false;
}

/// Whether `conn` has a path now that `allowed` takes.
pub(crate) fn runs_on(conn: &Connection, ours: &Ours, allowed: impl Fn(PathKind) -> bool) -> bool {
    kinds(conn, ours, needs_lan(&allowed))
        .into_iter()
        .any(allowed)
}

/// Only a decision that distinguishes the two direct paths needs a fresh
/// survey of the network interfaces. Never cache locality across decisions.
fn needs_lan(allowed: impl Fn(PathKind) -> bool) -> bool {
    allowed(PathKind::LanDirect) != allowed(PathKind::OtherDirect)
}

/// For permission checks only. Where both kinds of IP path have the same
/// permissions, use OtherDirect for both. This must never label a peer nearby.
fn kinds(conn: &Connection, ours: &Ours, distinguish: bool) -> Vec<PathKind> {
    let paths = conn.paths();
    #[cfg(debug_assertions)]
    if let Some(kind) = seen_as(conn.remote_id()) {
        return paths.iter().map(|_| kind).collect();
    }
    paths
        .iter()
        .map(|p| match &p.remote {
            TransportAddr::Ip(_) if !distinguish => PathKind::OtherDirect,
            addr => ours.kind(addr),
        })
        .collect()
}

/// Debug builds only: a test makes every path to `peer` look like `kind`, or
/// as it is again with `None`, as if it had moved. A test cannot move a path
/// of its own, nor run a relay.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn see_paths_as(peer: iroh::EndpointId, kind: Option<PathKind>) {
    let mut all = SEEN_AS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(id, _)| *id != peer);
    all.extend(kind.map(|kind| (peer, kind)));
}

#[cfg(debug_assertions)]
static SEEN_AS: std::sync::Mutex<Vec<(iroh::EndpointId, PathKind)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(debug_assertions)]
fn seen_as(peer: iroh::EndpointId) -> Option<PathKind> {
    let all = SEEN_AS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    all.iter()
        .find(|(id, _)| *id == peer)
        .map(|(_, kind)| *kind)
}

/// Whether a connection with the paths `now` lost the last one it may use. With
/// no path at all it has not: iroh lists none for some milliseconds while it
/// changes from one to another. Nothing can be sent then, and QUIC ends the
/// connection if no path follows.
fn strayed(now: Vec<PathKind>, allowed: impl Fn(PathKind) -> bool) -> bool {
    !now.is_empty() && !now.into_iter().any(allowed)
}

/// A kept session may have changed networks while idle or waiting for a slot.
pub(super) fn recheck_control(
    conn: &Connection,
    ours: &Ours,
    routes: Permissions,
) -> Result<(), Error> {
    if routes.direct_paths == Direct::Any && routes.signaling_relay == Services::All {
        return Ok(());
    }
    let allowed = |path| routes.control_on(path);
    if strayed(kinds(conn, ours, needs_lan(allowed)), allowed) && conn.close_reason().is_none() {
        ours.strays.mark(conn);
        conn.close(Close::Done.into(), b"");
        return Err(LEFT);
    }
    Ok(())
}

/// Request a negotiated pause while control is allowed. Otherwise close.
pub(crate) async fn lost(
    conn: &Connection,
    ours: &Ours,
    allowed: impl Fn(PathKind) -> bool,
    pause: Option<Permissions>,
) -> Error {
    let mut events = conn.path_events();
    // The same path may lead elsewhere once this device is on another network,
    // and iroh tells nothing of that.
    let distinguish =
        needs_lan(&allowed) || pause.is_some_and(|routes| routes.direct_paths == Direct::Lan);
    // Debug builds look anyway, as a test may change how paths look (`see_paths_as`).
    let look = distinguish || cfg!(debug_assertions);
    // A connection that ends says so itself.
    while conn.close_reason().is_none() {
        let now = kinds(conn, ours, distinguish);
        let control = pause.is_some_and(|routes| now.iter().any(|p| routes.control_on(*p)));
        if strayed(now, &allowed) && conn.close_reason().is_none() {
            if control {
                return Error::Paused;
            }
            ours.strays.mark(conn);
            conn.close(Close::Done.into(), b"");
            return LEFT;
        }
        tokio::select! {
            event = events.next() => if event.is_none() {
                break;
            },
            () = n0_future::time::sleep(LOOK), if look => {}
        }
    }
    if ours.strays.marked(conn) {
        return LEFT;
    }
    std::future::pending().await
}

/// Waits until `conn` has a path that `allowed` takes. `false` if none came in
/// time, or the connection ended.
///
/// Where every path is allowed there is nothing to wait for. On a busy device
/// iroh 1.6 may list no path of a new connection for more than 10 s, though the
/// connection works.
pub(crate) async fn reached(
    conn: &Connection,
    ours: &Ours,
    within: Duration,
    allowed: impl Fn(PathKind) -> bool,
) -> bool {
    let every = [
        PathKind::LanDirect,
        PathKind::OtherDirect,
        PathKind::PrivateRelay,
        PathKind::PublicRelay,
    ];
    if every.into_iter().all(&allowed) {
        return true;
    }
    let found = async {
        let mut events = conn.path_events();
        loop {
            if runs_on(conn, ours, &allowed) {
                return true;
            }
            if events.next().await.is_none() {
                return false;
            }
        }
    };
    n0_future::time::timeout(within, found)
        .await
        .unwrap_or(false)
}

#[cfg(all(test, not(target_family = "wasm")))]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::link::Mode;
    use crate::{Node, NodeOptions, v2};

    /// Both ends of one connection, and what keeps it alive.
    pub(crate) async fn pair() -> (Connection, Connection, [Node; 2]) {
        let one = Node::start(NodeOptions::default()).await.unwrap();
        let other = Node::start(NodeOptions::default()).await.unwrap();
        let mut to = iroh::EndpointAddr::new(one.endpoint().id());
        for addr in one.link(Mode::Push, None).await.addrs {
            to = to.with_ip_addr(addr);
        }
        let (dialled, accepted) = tokio::join!(other.endpoint().connect(to, v2::ALPN), async {
            one.endpoint().accept().await.unwrap().await
        });
        (
            dialled.unwrap().into(),
            accepted.unwrap().into(),
            [one, other],
        )
    }

    #[tokio::test]
    async fn a_session_waits_only_so_long_for_a_path_it_may_use() {
        let (dialled, _accepted, _nodes) = pair().await;
        let direct = |p| matches!(p, PathKind::LanDirect | PathKind::OtherDirect);
        assert!(reached(&dialled, &Ours::default(), CONTROL_PATH, direct).await);
        let relay = |p| p == PathKind::PrivateRelay;
        let short = Duration::from_millis(100);
        assert!(!reached(&dialled, &Ours::default(), short, relay).await);
    }

    #[test]
    fn a_relay_is_public_unless_listed_and_an_address_is_as_near_as_it_is() {
        let ours = Ours {
            relays: ["https://mine.example".parse().unwrap()].into(),
            ..Ours::default()
        };
        let of = |addr: TransportAddr| ours.kind(&addr);
        let ip = |text: &str| of(TransportAddr::Ip(text.parse().unwrap()));
        assert_eq!(ip("127.0.0.1:1"), PathKind::LanDirect);
        assert_eq!(ip("192.0.2.7:1"), PathKind::OtherDirect);
        assert_eq!(ip("100.64.0.1:1"), PathKind::OtherDirect);
        let relay = |url: &str| of(TransportAddr::Relay(url.parse().unwrap()));
        assert_eq!(relay("https://relay.example/"), PathKind::PublicRelay);
        assert_eq!(relay("https://mine.example/"), PathKind::PrivateRelay);
    }

    #[test]
    fn both_peers_decide_whether_a_path_needs_a_lan_check() {
        use RoutePolicy::*;
        let policies = [Auto, DirectOnly, PrivateOnly, LocalOnly];
        for a in policies {
            for b in policies {
                let routes = a.permissions().and(b.permissions());
                let local = a == LocalOnly || b == LocalOnly;
                assert_eq!(needs_lan(|p| routes.control_on(p)), local);
                assert_eq!(needs_lan(|p| routes.payload_on(p)), local);
            }
        }
        // The watcher in Node::stay_local looks for a path it must *reject*.
        assert!(needs_lan(|p| p != PathKind::LanDirect));
    }

    #[test]
    fn a_connection_that_changes_its_paths_lost_none() {
        let local = |path| path == PathKind::LanDirect;
        assert!(!strayed(vec![], local), "between two paths");
        assert!(!strayed(
            vec![PathKind::OtherDirect, PathKind::LanDirect],
            local
        ));
        assert!(strayed(vec![PathKind::OtherDirect], local));
    }

    #[test]
    fn only_a_policy_this_peer_can_keep_is_honoured() {
        let honours_as = |policy, relayless, theirs| {
            let mut hello = Hello::ours(None);
            hello.route_policy = theirs;
            let ours = Ours {
                policy,
                relayless,
                ..Ours::default()
            };
            ours.honours(&hello)
        };
        let honours = |relayless, theirs| honours_as(RoutePolicy::Auto, relayless, theirs);
        for policy in [
            RoutePolicy::Auto,
            RoutePolicy::DirectOnly,
            RoutePolicy::LocalOnly,
        ] {
            assert!(honours(false, policy) && honours(true, policy));
        }
        assert!(!honours(false, RoutePolicy::PrivateOnly));
        assert!(honours(true, RoutePolicy::PrivateOnly), "no relay at all");
        let private = RoutePolicy::PrivateOnly;
        assert!(honours_as(private, false, private), "only its own relays");
    }

    #[tokio::test]
    async fn a_control_path_can_carry_a_pause_after_payload_loss() {
        let (_dialled, accepted, _nodes) = pair().await;
        let ours = Ours::default();
        let routes = RoutePolicy::Auto.permissions();
        let result = lost(&accepted, &ours, |_| false, Some(routes)).await;
        assert!(matches!(result, Error::Paused));
        assert!(accepted.close_reason().is_none());
    }

    #[tokio::test]
    async fn a_connection_without_an_allowed_path_is_closed_at_once() {
        let (dialled, accepted, _nodes) = pair().await;
        let ours = Ours::default();
        let gone = lost(
            &accepted,
            &ours,
            |path| path == PathKind::PrivateRelay,
            None,
        );
        assert!(matches!(gone.await, Error::NoRoute(_)));
        assert!(accepted.open_uni().await.is_err());
        let next = v2::client::greet(&accepted, Hello::ours(None), &ours).await;
        assert!(matches!(next, Err(Error::NoRoute(_))), "the next one too");
        dialled.closed().await;
        let over = lost(&dialled, &ours, |_| false, None);
        let over = n0_future::time::timeout(Duration::from_millis(100), over).await;
        assert!(over.is_err(), "it ended for another reason");
    }

    #[tokio::test]
    async fn a_route_lost_while_waiting_for_hello_is_not_a_failed_dial() {
        let (dialled, accepted, _nodes) = pair().await;
        let ours = Ours::default();
        let greeting = v2::client::greet(&dialled, Hello::ours(None), &ours);
        let leave = async {
            let mut control = v2::session::Control::accept(&accepted).await.unwrap();
            assert!(matches!(
                control.reply().await.unwrap(),
                v2::Message::Hello(_)
            ));
            ours.strays.mark(&dialled);
            dialled.close(Close::Done.into(), b"");
        };
        let (result, ()) = tokio::join!(greeting, leave);
        assert!(matches!(result, Err(Error::NoRoute(_))));
    }

    /// `Node::stay_local` may close first, on the same path event: the
    /// transfer still ends for its route. Another close keeps its own reason.
    #[tokio::test]
    async fn a_close_for_leaving_the_network_still_tells_no_route() {
        let (dialled, accepted, _nodes) = pair().await;
        let ours = Ours::default();
        let read = Error::Connection("connection lost".into());
        ours.strays.mark(&accepted);
        accepted.close(Close::Done.into(), b"");
        let greeting = v2::client::greet(&accepted, Hello::ours(None), &ours).await;
        assert!(matches!(greeting, Err(Error::NoRoute(_))));
        assert!(matches!(
            lost(&accepted, &ours, |_| true, None).await,
            Error::NoRoute(_)
        ));
        assert!(matches!(
            why_closed(&accepted, &ours, read.clone()),
            Error::NoRoute(_)
        ));
        assert!(matches!(
            why_closed(&accepted, &ours, Error::Timeout),
            Error::Timeout
        ));
        dialled.closed().await;
        let other = v2::client::greet(&dialled, Hello::ours(None), &ours).await;
        assert!(matches!(other, Err(Error::Connection(_))));
        assert!(matches!(
            why_closed(&dialled, &ours, read.clone()),
            Error::Connection(_)
        ));

        let (dialled, accepted, _nodes) = pair().await;
        accepted.close(Close::Done.into(), b"");
        assert!(matches!(
            why_closed(&accepted, &ours, read),
            Error::Connection(_)
        ));
        let over = lost(&accepted, &ours, |_| true, None);
        let over = n0_future::time::timeout(Duration::from_millis(100), over).await;
        assert!(over.is_err(), "it was not marked");
        drop((dialled, accepted));
    }
}
