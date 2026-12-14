//! Which paths a peer allows (§5).

use serde::{Deserialize, Serialize};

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
    /// relays to judge by; allow it once route policies are enforced here.
    #[must_use]
    pub fn honoured(self) -> bool {
        self != Self::PrivateOnly
    }
}
