//! What two `hello`s make: the one place that says what a session may do.

use iroh::EndpointId;

use super::route::Permissions;
use super::{Hello, Labels, Limits, fingerprint};
use crate::control::Error;

/// The result of both `hello`s. It keeps them whole, so that what a capability
/// puts there, such as a `challenge`, is at hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    peer: EndpointId,
    ours: Hello,
    theirs: Hello,
    limits: Limits,
    routes: Permissions,
}

impl Negotiated {
    /// `peer` is who the transport proved the other side to be.
    #[must_use]
    pub fn new(peer: EndpointId, ours: Hello, theirs: Hello) -> Self {
        Self {
            peer,
            limits: ours.limits.effective(&theirs.limits),
            routes: ours
                .route_policy
                .permissions()
                .and(theirs.route_policy.permissions()),
            ours,
            theirs,
        }
    }

    /// Who the other peer is: the only part of this that is proved.
    #[must_use]
    pub fn peer(&self) -> EndpointId {
        self.peer
    }

    /// The other peer's key, for people to compare (§8.1).
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.peer)
    }

    /// What the other peer says about itself.
    #[must_use]
    pub fn labels(&self) -> Labels {
        self.theirs.labels()
    }

    #[must_use]
    pub fn ours(&self) -> &Hello {
        &self.ours
    }

    #[must_use]
    pub fn theirs(&self) -> &Hello {
        &self.theirs
    }

    /// What binds both peers, in both directions (§4.5).
    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// What both policies allow (§5.2).
    #[must_use]
    pub fn routes(&self) -> Permissions {
        self.routes
    }

    /// Whether both peers have `capability` (§4.3).
    #[must_use]
    pub fn has(&self, capability: &str) -> bool {
        [&self.ours, &self.theirs]
            .iter()
            .all(|hello| hello.capabilities.iter().any(|c| c == capability))
    }

    /// Stops an operation that needs `capability`. Ask before its `offer` or
    /// `fetch`: it is never sent without what it needs (§4.4).
    pub fn require(&self, capability: &'static str) -> Result<(), Error> {
        if self.has(capability) {
            Ok(())
        } else {
            Err(Error::Unsupported(capability))
        }
    }
}
