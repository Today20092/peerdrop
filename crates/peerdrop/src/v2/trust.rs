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
use crate::state::{Result, State};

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
    /// Where it was when the two paired, and where it said that it listens for
    /// TCP, as a link without a token.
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

/// `peer` as every record and connection spells it. An app may have it in
/// base32, which iroh reads too.
pub(super) fn usual(peer: &str) -> std::result::Result<String, Error> {
    let id: iroh::EndpointId = peer.parse().map_err(|_| Error::Unexpected)?;
    Ok(id.to_string())
}

pub(super) fn grant_key(peer: &str) -> String {
    format!("grant-{peer}")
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
    /// With experimental holding, also drops this sender's reservations,
    /// partial uploads and held files on this device.
    /// A receive grant of the peer is revoked too, also in a build without that
    /// experiment.
    ///
    /// A token that the peer holds still opens its folder after that: revoke it
    /// too, if the peer should get nothing any more.
    pub fn unpair(&self, peer: &str) -> Result<bool> {
        let _peers = self.alone()?;
        if let Ok(id) = usual(peer)
            && id != peer
        {
            // Older versions stored the spelling the app supplied.
            let current = self.revoke_peer(&id)?;
            let old = self.revoke_peer(peer)?;
            return Ok(current || old);
        }
        self.revoke_peer(peer)
    }

    fn revoke_peer(&self, peer: &str) -> Result<bool> {
        // First, so that a crash leaves no permission of a peer that is out.
        // One that fails does not keep the peer paired: its error comes after.
        #[cfg(feature = "unstable-hold")]
        let held = self.end_holding(peer);
        #[cfg(not(feature = "unstable-hold"))]
        let held: Result<()> = Ok(());
        let granted = self.revoke_grant(peer);
        let paired = self.paired(peer)?;
        let was_paired = paired.is_some();
        if let Some(mut record) = paired {
            record.trust = Trust::Revoked;
            record.revoked_ms = Some(now_ms());
            self.put(&key(peer), &record)?;
            #[cfg(feature = "unstable-hold")]
            self.trim_ended()?;
        }
        held.and(granted).map(|_| was_paired)
    }

    /// Marks the receive grant of `peer` as revoked (extensions/receive-grants.md,
    /// G1). False if none stood. In every build: one without the experiment
    /// must not leave a grant for a later one to find. It changes the text as
    /// it is, as a newer program may have written more than this one knows.
    pub(super) fn revoke_grant(&self, peer: &str) -> Result<bool> {
        let key = grant_key(peer);
        let Some(text) = self.storage().load(&key)? else {
            return Ok(false);
        };
        // Anything else is a grant for no program.
        let Ok(serde_json::Value::Object(mut grant)) = serde_json::from_str(&text) else {
            return Ok(false);
        };
        if grant.insert("revoked".into(), true.into()) == Some(true.into()) {
            return Ok(false);
        }
        self.put(&key, &grant)?;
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
        let _peers = self.alone()?;
        self.pin_at(link, claims, how, now_ms())
    }

    /// Trusts the peer behind `link` as paired since `paired_ms`, under
    /// `label`, as when an app moves the contacts it paired before into this
    /// store. A peer that is paired already keeps its record. Only for peers
    /// whose people paired them in that app: this asks nobody.
    ///
    /// [`Error::KeyChanged`] if another paired peer has `label`: nothing is
    /// stored then. An empty `label` takes the peer's fingerprint.
    pub fn import_paired(
        &self,
        link: Link,
        label: &str,
        paired_ms: u64,
    ) -> std::result::Result<PairedPeer, Error> {
        let _peers = self.alone()?;
        if let Some(known) = self.paired(&usual(&link.peer)?)? {
            return Ok(known);
        }
        let how = PairAs {
            label: Some(label.to_owned()),
            replace: None,
        };
        self.pin_at(link, "", &how, paired_ms)
    }

    /// [`pin`](Self::pin), with the lock on `peers` held.
    fn pin_at(
        &self,
        link: Link,
        claims: &str,
        how: &PairAs,
        paired_ms: u64,
    ) -> std::result::Result<PairedPeer, Error> {
        let peer = usual(&link.peer)?;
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
            paired_ms,
            revoked_ms: None,
            link: link::expose(&Link {
                peer: peer.clone(),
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
        // shortcut: asks the store once a second, as another process may have
        // done it; watch the store if that ever costs too much.
        while !matches!(self.still_paired(paired), Ok(false)) {
            n0_future::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Whether `paired` is neither unpaired nor paired anew.
    pub(crate) fn still_paired(&self, paired: &PairedPeer) -> Result<bool> {
        let now = self.paired(&paired.peer)?;
        Ok(now.is_some_and(|now| now.paired_ms == paired.paired_ms))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::link::Mode;
    use crate::state::Memory;

    fn id() -> String {
        iroh::SecretKey::generate().public().to_string()
    }

    /// The other process tries the same name after the check, just before the write.
    #[cfg(not(target_family = "wasm"))]
    struct Contended {
        files: crate::state::Files,
        other: std::sync::Arc<State>,
        rival: Link,
    }

    #[cfg(not(target_family = "wasm"))]
    impl crate::state::Storage for Contended {
        fn exclusive(&self) -> Result<Box<dyn std::any::Any>> {
            self.files.exclusive()
        }

        fn load(&self, key: &str) -> Result<Option<String>> {
            self.files.load(key)
        }

        fn save(&self, key: &str, value: &str) -> Result<()> {
            let attempt = self
                .other
                .pin(self.rival.clone(), "Phone", &PairAs::default());
            assert!(matches!(attempt, Err(Error::State(e)) if e.is_locked()));
            self.files.save(key, value)
        }

        fn remove(&self, key: &str) -> Result<()> {
            self.files.remove(key)
        }

        fn list(&self, prefix: &str) -> Result<Vec<String>> {
            self.files.list(prefix)
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn two_processes_that_pair_at_once_give_a_name_to_one_device() {
        let dir = tempfile::tempdir().unwrap();
        let open = || crate::state::Files::open(dir.path()).unwrap();
        let other = std::sync::Arc::new(State::new(open().wait_at_most(Duration::ZERO)));
        let rival = Link::new(id(), Mode::Push);
        let one = State::new(Contended {
            files: open(),
            other: other.clone(),
            rival: rival.clone(),
        });
        let link = Link::new(id(), Mode::Push);
        let paired = one.pin(link, "Phone", &PairAs::default()).unwrap();
        let retry = other.pin(rival, "Phone", &PairAs::default());
        assert!(matches!(retry, Err(Error::KeyChanged(name)) if name == "Phone"));
        assert_eq!(other.peers().unwrap(), [paired]);
    }

    /// In every build, as the next one may have the experiment on.
    #[test]
    fn unpairing_revokes_a_grant_and_keeps_what_else_it_says() {
        let state = State::new(Memory::default());
        let peer = id();
        let link = Link::new(peer.clone(), Mode::Push);
        state.import_paired(link.clone(), "Phone", 1_000).unwrap();
        let key = grant_key(&peer);
        let grant = r#"{"v":9,"revoked":false,"new":[1]}"#;
        state.storage().save(&key, grant).unwrap();
        assert!(state.unpair(&peer).unwrap());
        // Back with the pairing time that the grant names.
        state.import_paired(link, "Phone", 1_000).unwrap();
        let kept = state.get::<serde_json::Value>(&key).unwrap();
        let revoked = serde_json::json!({"v": 9, "revoked": true, "new": [1]});
        assert_eq!(kept, Some(revoked));
    }

    #[test]
    fn an_app_brings_its_paired_contacts_along() {
        let state = State::new(Memory::default());
        let (laptop, phone) = (id(), id());
        let mut link = Link::new(laptop.clone(), Mode::Push);
        link.addrs.push("192.168.8.2:4000".parse().unwrap());
        let paired = state.import_paired(link.clone(), "Laptop", 1_000).unwrap();
        assert_eq!((paired.label.as_str(), paired.paired_ms), ("Laptop", 1_000));
        assert_eq!(state.paired(&laptop).unwrap(), Some(paired.clone()));
        assert_eq!(paired.link().unwrap().addrs, link.addrs);

        // Again, as when the app moves its contacts twice: nothing changes.
        let again = state.import_paired(link, "Other", 2_000).unwrap();
        assert_eq!(again, paired);

        // Nor if the app has the id in base32.
        let base32 = |id: &str| {
            let id: iroh::EndpointId = id.parse().unwrap();
            data_encoding::BASE32_NOPAD.encode(id.as_bytes())
        };
        let spelled = Link::new(base32(&laptop), Mode::Push);
        let again = state.import_paired(spelled, "Other", 2_000).unwrap();
        assert_eq!(again, paired);
        let tablet = id();
        let spelled = Link::new(base32(&tablet), Mode::Push);
        let stored = state.import_paired(spelled, "Tablet", 1_000).unwrap();
        assert_eq!(stored.peer, tablet);
        assert_eq!(stored.link().unwrap().peer, tablet);
        assert_eq!(state.paired(&tablet).unwrap(), Some(stored.clone()));
        let original = base32(&tablet);
        assert!(state.unpair(&original).unwrap());
        assert!(state.paired(&tablet).unwrap().is_none());

        // An older import kept the original spelling.
        let old = PairedPeer {
            peer: original.clone(),
            ..stored
        };
        state.put(&key(&original), &old).unwrap();
        assert!(state.unpair(&original).unwrap());
        assert!(state.paired(&original).unwrap().is_none());

        // A name is still one peer's.
        let phone_link = Link::new(phone.clone(), Mode::Push);
        let taken = state.import_paired(phone_link.clone(), "laptop", 3_000);
        assert!(matches!(taken, Err(Error::KeyChanged(label)) if label == "Laptop"));
        assert_eq!(state.peer(&phone).unwrap(), None);
        let shown = state.import_paired(phone_link, "", 3_000).unwrap();
        assert_eq!(shown.label, fingerprint(&phone.parse().unwrap()));

        let bad = state.import_paired(Link::new("x".into(), Mode::Push), "x", 0);
        assert!(bad.is_err());
    }
}
