//! The peers that a person paired with (§11.3), and those they unpaired.
//!
//! A record says who a peer is. It gives access to nothing: folders and shares
//! have their tokens, and an offer still asks the person.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{fingerprint, link};
use crate::control::Error;
use crate::link::Link;
use crate::now_ms;
use crate::path::clean_text;
use crate::state::{Result, State, lock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Trust {
    Paired,
    /// Unpaired. It is remembered, so that this peer stays out also where a
    /// stranger may ask.
    Revoked,
}

/// What this peer keeps of another one it paired with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPeer {
    /// Its whole id. No other key ever takes its place.
    pub peer: String,
    /// What the person calls it. No two paired peers share one.
    pub label: String,
    pub trust: Trust,
    pub paired_ms: u64,
    pub revoked_ms: Option<u64>,
    /// Where it was when the two paired, as a link without a token.
    ///
    /// shortcut: never brought up to date; a peer that moved is found by its id
    /// with mDNS or a lookup.
    link: String,
}

impl PairedPeer {
    /// Where to look for it first.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn link(&self) -> Result<Link> {
        link::parse(&self.link).map_err(crate::state::StateError::new)
    }
}

/// A person's yes to a pairing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairAs {
    /// What to call the peer. `None` takes the name it gives itself.
    pub label: Option<String>,
    /// The paired peer that the person was shown as the one with this name,
    /// and agreed that this key takes its place. It is unpaired; no other one
    /// ever is.
    pub replace: Option<String>,
}

fn key(peer: &str) -> String {
    format!("paired-{peer}")
}

fn same_name(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

impl State {
    /// Every peer that was paired once, also those unpaired since.
    pub fn peers(&self) -> Result<Vec<PairedPeer>> {
        let keys = self.storage().list("paired-")?;
        let all = keys.iter().map(|key| self.get(key));
        let all = all.collect::<Result<Vec<_>>>()?;
        Ok(all.into_iter().flatten().collect())
    }

    /// What is known of `peer`, if it was paired once.
    pub fn peer(&self, peer: &str) -> Result<Option<PairedPeer>> {
        self.get(&key(peer))
    }

    /// `peer`, if it is paired now.
    pub fn paired(&self, peer: &str) -> Result<Option<PairedPeer>> {
        Ok(self.peer(peer)?.filter(|p| p.trust == Trust::Paired))
    }

    /// The paired peer that has this name while `peer` is another key. Then
    /// either somebody pretends, or the device was set up anew: warn the
    /// person. It never becomes trusted on its own.
    pub fn key_changed(&self, name: &str, peer: &str) -> Result<Option<PairedPeer>> {
        let has_it = |p: &PairedPeer| {
            p.trust == Trust::Paired && p.peer != peer && same_name(&p.label, name)
        };
        Ok(self.peers()?.into_iter().find(has_it))
    }

    /// The paired peer whose label `peer` would take, which calls itself
    /// `claims`, with the `label` that the person gives it. A [`PairAs`] has to
    /// name it in `replace`, or nothing is paired.
    pub fn clash(
        &self,
        peer: &str,
        claims: &str,
        label: Option<&str>,
    ) -> Result<Option<PairedPeer>> {
        self.key_changed(&self.label_for(peer, claims, label)?, peer)
    }

    fn label_for(&self, peer: &str, claims: &str, label: Option<&str>) -> Result<String> {
        let known = self.paired(peer)?.map(|p| p.label);
        let names = [label.map(clean_text), known, Some(clean_text(claims))];
        let label = names.into_iter().flatten().find(|name| !name.is_empty());
        let id = peer.parse().map_err(crate::state::StateError::new)?;
        Ok(label.unwrap_or_else(|| fingerprint(&id)))
    }

    /// Ends the trust in `peer`: its probes and offers are refused from now on,
    /// and its transfers are cancelled within a second, also those of another
    /// process. Only this side forgets. False if it was not paired.
    ///
    /// A token that the peer holds still opens its folder after that: revoke it
    /// too, if the peer should get nothing any more.
    pub fn unpair(&self, peer: &str) -> Result<bool> {
        let _peers = lock(&self.peers);
        self.revoke_peer(peer)
    }

    fn revoke_peer(&self, peer: &str) -> Result<bool> {
        let Some(mut record) = self.paired(peer)? else {
            return Ok(false);
        };
        record.trust = Trust::Revoked;
        record.revoked_ms = Some(now_ms());
        self.put(&key(peer), &record)?;
        Ok(true)
    }

    /// Trusts the peer behind `link`, which calls itself `claims`. A name that
    /// another key has is only given to it if the person said so.
    pub(crate) fn pin(
        &self,
        link: Link,
        claims: &str,
        how: &PairAs,
    ) -> std::result::Result<PairedPeer, Error> {
        let _peers = lock(&self.peers);
        let peer = link.peer.clone();
        let _: iroh::EndpointId = peer.parse().map_err(|_| Error::Unexpected)?;
        let label = self.label_for(&peer, claims, how.label.as_deref())?;
        if let Some(other) = self.key_changed(&label, &peer)? {
            if how.replace.as_deref() != Some(other.peer.as_str()) {
                return Err(Error::KeyChanged(other.label));
            }
            // First, so that a crash leaves nobody trusted rather than both.
            self.revoke_peer(&other.peer)?;
        }
        let record = PairedPeer {
            label,
            trust: Trust::Paired,
            paired_ms: now_ms(),
            revoked_ms: None,
            link: link::expose(&Link {
                token: None,
                ..link
            }),
            peer,
        };
        self.put(&key(&record.peer), &record)?;
        Ok(record)
    }

    /// Resolves once `paired` is unpaired, or paired anew; never for `None`.
    pub async fn unpaired(&self, paired: Option<&PairedPeer>) {
        let Some(paired) = paired else {
            return std::future::pending().await;
        };
        let same = |now: &PairedPeer| now.paired_ms == paired.paired_ms;
        // shortcut: asks the store once a second, as another process may have
        // done it; watch the store if that ever costs too much.
        while !matches!(self.paired(&paired.peer), Ok(now) if !now.as_ref().is_some_and(same)) {
            n0_future::time::sleep(Duration::from_secs(1)).await;
        }
    }
}
