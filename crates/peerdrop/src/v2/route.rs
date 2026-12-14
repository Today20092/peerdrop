//! Which paths a peer allows (§5), and whether a connection has one.

use std::time::Duration;

use iroh::TransportAddr;
use iroh::endpoint::Connection;
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};

use crate::serve::is_local;

/// How long a session may look for a path it may stay on (§5.2, step 1).
pub(crate) const CONTROL_PATH: Duration = Duration::from_secs(10);
/// How long a sender may look for a path for file bytes (§5.2, step 2).
pub(crate) const PAYLOAD_PATH: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutePolicy {
    #[default]
    Auto,
    DirectOnly,
    LocalOnly,
    PrivateOnly,
}

impl RoutePolicy {
    /// Whether this peer, which runs `auto`, can keep a session with a peer of
    /// this policy. `direct_only` and `local_only` are promises: that end has
    /// no relay, and a connection has two ends (§5.2).
    ///
    /// shortcut: `private_only` is refused, as this peer has no list of private
    /// relays to judge by; allow it once there is one (#14).
    #[must_use]
    pub fn honoured(self) -> bool {
        self != Self::PrivateOnly
    }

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
pub struct Permissions {
    pub public_lookup: Services,
    pub signaling_relay: Services,
    pub direct_paths: Direct,
    pub payload_relay: Services,
}

/// Where a path runs, as this peer judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

impl PathKind {
    pub(super) fn of(addr: &TransportAddr) -> Self {
        match addr {
            addr if is_local(addr) => Self::LanDirect,
            TransportAddr::Ip(_) => Self::OtherDirect,
            // Without a list of private ones every relay is public, and what
            // this peer does not know is trusted no more than that.
            _ => Self::PublicRelay,
        }
    }
}

/// Waits until `conn` has a path that `allowed` takes. `false` if none came in
/// time, or the connection ended.
pub(crate) async fn reached(
    conn: &Connection,
    within: Duration,
    allowed: impl Fn(PathKind) -> bool,
) -> bool {
    let found = async {
        let mut events = conn.path_events();
        loop {
            let paths = conn.paths();
            if paths.iter().any(|p| allowed(PathKind::of(p.remote_addr()))) {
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
mod tests {
    use super::*;
    use crate::link::Mode;
    use crate::{Node, NodeOptions, v2};

    #[tokio::test]
    async fn a_session_waits_only_so_long_for_a_path_it_may_use() {
        let one = Node::start(NodeOptions::default()).await.unwrap();
        let other = Node::start(NodeOptions::default()).await.unwrap();
        let mut to = iroh::EndpointAddr::new(one.endpoint().id());
        for addr in one.link(Mode::Push, None).await.addrs {
            to = to.with_ip_addr(addr);
        }
        let (dialled, accepted) = tokio::join!(other.endpoint().connect(to, v2::ALPN), async {
            one.endpoint().accept().await.unwrap().await
        });
        let (dialled, _accepted) = (dialled.unwrap(), accepted.unwrap());
        let direct = |p| matches!(p, PathKind::LanDirect | PathKind::OtherDirect);
        assert!(reached(&dialled, CONTROL_PATH, direct).await);
        let relay = |p| p == PathKind::PrivateRelay;
        assert!(!reached(&dialled, Duration::from_millis(100), relay).await);
    }

    #[test]
    fn a_relay_is_public_and_an_address_is_as_near_as_it_is() {
        let ip = |text: &str| PathKind::of(&TransportAddr::Ip(text.parse().unwrap()));
        assert_eq!(ip("192.168.1.2:1"), PathKind::LanDirect);
        assert_eq!(ip("[fe80::1]:1"), PathKind::LanDirect);
        assert_eq!(ip("192.0.2.7:1"), PathKind::OtherDirect);
        assert_eq!(ip("100.64.0.1:1"), PathKind::OtherDirect);
        let relay = TransportAddr::Relay("https://relay.example/".parse().unwrap());
        assert_eq!(PathKind::of(&relay), PathKind::PublicRelay);
    }
}
