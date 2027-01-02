//! Pairing (§11.3): two people let their devices know each other from now on.
//! The devices first prove who they are, by spoken code (`meet`) or by a link
//! that one person scanned from the other's screen. Then each person says yes.
//!
//! Experimental, like the cryptography behind the code.

use std::time::Duration;

use crate::connection::Connection;
use serde::{Deserialize, Serialize};

use super::client::{close, greet};
use super::hello::described;
#[cfg(feature = "lan-tcp")]
use super::link::address;
use super::meet;
use super::route::Ours;
use super::session::{Control, alone};
use super::trust::{PairAs, PairedPeer};
use super::{
    Auth, Close, Code, Decline, Direction, Hello, Labels, Message, Proof, capability, fingerprint,
};
use crate::control::Error;
use crate::link::{Link, Mode};
use crate::serve::{ANSWER, Host, Questions};
use crate::state::State;
use crate::token::{Operation, Secret};
use crate::wire::{DeclineReason, Profile};

/// How many addresses `x-pair` may name.
#[cfg(feature = "lan-tcp")]
const MOST_ADDRS: usize = 16;

/// `x-pair`: this side's person said yes. Only now it says its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Pair {
    /// The four labels are for people, and prove nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    /// Proves that the initiator knows the secret of the link that it
    /// scanned, if that link had one. Only by QR code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// Where this device listens for TCP on its local networks, if its person
    /// turned that on. A build without the binding ignores it, as any peer that
    /// does not know it.
    #[cfg(feature = "lan-tcp")]
    #[serde(rename = "x-lan-tcp", default, skip_serializing_if = "Option::is_none")]
    pub lan_tcp: Option<Vec<String>>,
}

impl Pair {
    fn ours(profile: &Profile, auth: Option<Auth>, route: &Ours) -> Message {
        let hello = Hello::ours(Some(profile));
        #[cfg(not(feature = "lan-tcp"))]
        let _ = route;
        Message::Pair(Self {
            app: hello.app,
            app_version: hello.app_version,
            device_name: hello.device_name,
            device_kind: hello.device_kind,
            auth,
            #[cfg(feature = "lan-tcp")]
            lan_tcp: listens(route),
        })
    }

    /// `link`, with where the other device says that it listens. That is newer
    /// than what a link said, also if it is nowhere.
    #[cfg_attr(not(feature = "lan-tcp"), expect(unused_mut, clippy::unused_self))]
    fn placed(&self, mut link: Link) -> Link {
        #[cfg(feature = "lan-tcp")]
        if let Some(named) = &self.lan_tcp {
            link.lan_tcp = named.iter().filter_map(|text| address(text)).collect();
        }
        link
    }

    fn labels(&self) -> Labels {
        let names = [&self.app, &self.app_version, &self.device_name];
        Labels::shown(names, self.device_kind.as_deref())
    }

    pub(crate) fn valid(&self) -> bool {
        let names = [&self.app, &self.app_version, &self.device_name];
        #[cfg(feature = "lan-tcp")]
        let placed = self.lan_tcp.as_ref().is_none_or(|addrs| {
            addrs.len() <= MOST_ADDRS && addrs.iter().all(|addr| address(addr).is_some())
        });
        #[cfg(not(feature = "lan-tcp"))]
        let placed = true;
        placed && described(names, self.device_kind.as_ref(), &[])
    }
}

/// Where this device listens for TCP, or `None` if that is off. It can be on and
/// listen nowhere, such as without a network.
#[cfg(feature = "lan-tcp")]
fn listens(route: &Ours) -> Option<Vec<String>> {
    let addrs = route.lan_tcp.addrs()?;
    let named = addrs.iter().map(ToString::to_string);
    Some(named.take(MOST_ADDRS).collect())
}

/// How a host lets others pair with it at the moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PairBy {
    /// Only with a code of [`State::open_code`] for `x-pake-pair`.
    Code,
    /// With the link that it shows as a QR code ([`link::qr`](super::link::qr)).
    /// Its person has to compare the other device's fingerprint.
    Qr,
}

/// Another peer's wish to pair, whose person said yes already.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct PairRequest {
    /// Its id, as the transport proved it.
    pub peer: String,
    /// Without a `number`, the person has to compare this with what the other
    /// device shows as its own.
    pub fingerprint: String,
    /// What it calls itself. Not proven.
    pub claims: Labels,
    /// The number that both devices show, if they met by code. The person has
    /// to compare it.
    pub number: Option<String>,
    /// A paired peer that has this name with another key. Warn the person:
    /// [`PairAs`] needs another `label`, or this one's id in `replace`, or
    /// nothing is paired.
    pub key_changed: Option<PairedPeer>,
    /// What the other peer proved of the secret in the link that it scanned,
    /// if it sent a proof. Only by QR code. A host that hands out links with a
    /// secret, such as one without a person, declines a request that proves
    /// none of its secrets.
    pub link_proof: Option<LinkProof>,
}

/// A proof that the other peer knows the secret of a link this one made
/// (v2 §11.3), as §8.3 makes one for `x-pair`. It holds for this connection
/// alone, so a proof that somebody saw proves nothing elsewhere.
#[derive(Debug, Clone)]
pub struct LinkProof {
    auth: Auth,
    challenge: String,
    issuer: String,
    holder: String,
}

impl LinkProof {
    /// What the app may look up the secret by: [`token_id`](super::token_id)
    /// of it. Proves nothing.
    #[must_use]
    pub fn token_id(&self) -> &str {
        &self.auth.token_id
    }

    /// Whether the other peer knows `secret`. Compares in constant time. A
    /// secret for one pairing is the app's to use up: do that in one step with
    /// this check, before the yes, or two connections at once both pair.
    #[must_use]
    pub fn proves(&self, secret: &Secret) -> bool {
        proof(&self.challenge, &self.issuer, &self.holder).proved_by(&self.auth, secret)
    }
}

/// What a link's secret proves for `x-pair` (§8.3): the operation is the
/// message, on control stream 0, with no transfer.
fn proof<'a>(challenge: &'a str, issuer: &'a str, holder: &'a str) -> Proof<'a> {
    Proof {
        challenge,
        issuer,
        holder,
        direction: Direction::InitiatorToAcceptor,
        operation: Operation::Pair,
        stream: 0,
        transfer_id: "",
    }
}

/// A pairing this side started. The other peer is the one that the code or the
/// link said, and nobody is trusted yet.
pub struct Pairing {
    conn: Connection,
    control: Control,
    link: Link,
    number: Option<String>,
    /// For the secret of `link`, if it had one.
    auth: Option<Auth>,
    route: Ours,
}

impl Pairing {
    /// Starts to pair over `conn`, which this side opened with
    /// [`ALPN`](super::ALPN) to the peer behind `link`. Without a `code`,
    /// `link` has to come from the screen of that peer; if it holds a secret,
    /// the other side learns that this one knows it ([`LinkProof`]). `me` is
    /// this endpoint's own id. `state` counts how often this peer tried the
    /// code, so keep it over restarts.
    ///
    /// [`Error::Invalid`] if `conn` leads to another peer than `link`, and
    /// [`Error::Unsupported`] if that peer gives nothing to prove the secret of
    /// `link` with.
    ///
    /// The route policy of this side is `auto`, as for
    /// [`Session::open`](super::Session::open).
    ///
    /// Experimental: the cryptography of the code has had no outside review.
    /// Use it only where a person turned it on.
    pub async fn open(
        conn: impl Into<Connection>,
        me: &str,
        link: &Link,
        state: &State,
        code: Option<&Code>,
    ) -> Result<Self, Error> {
        Self::open_on(conn.into(), me, link, state, code, Ours::default()).await
    }

    /// [`open`](Self::open) on an endpoint that keeps to `route`.
    pub(crate) async fn open_on(
        conn: Connection,
        me: &str,
        link: &Link,
        state: &State,
        code: Option<&Code>,
        route: Ours,
    ) -> Result<Self, Error> {
        // What is stored in the end is the link's peer, so it has to be the one
        // that proves itself here.
        if link.peer.parse().ok() != Some(conn.remote_id()) {
            let other = "the connection leads to another peer than the link";
            return Err(close(&conn, Error::Invalid(other.into())));
        }
        let mut ours = Hello::ours(None);
        ours.capabilities.push(capability::X_PAKE_PAIR.into());
        let meeting = async {
            let (mut control, negotiated) = greet(&conn, ours, &route).await?;
            negotiated.require(capability::X_PAKE_PAIR)?;
            let Some(code) = code else {
                let challenge = negotiated.theirs().challenge.as_deref().unwrap_or("");
                let issuer = conn.remote_id().to_string();
                let proof = proof(challenge, &issuer, me);
                // Never without the proof: that would be another request (§4.4).
                let prove = |secret| {
                    let none = Error::Unsupported("links with a secret");
                    proof.auth(secret).ok_or(none)
                };
                let auth = link.token.as_ref().map(prove).transpose()?;
                return Ok((control, None, auth));
            };
            let password = code.password(capability::X_PAKE_PAIR);
            let slot = code.slot();
            let number = meet::join(&conn, me, &mut control, state, slot, password).await?;
            Ok((control, Some(number), None))
        };
        match alone(&conn, meeting).await {
            Ok((control, number, auth)) => Ok(Self {
                control,
                link: link.clone(),
                number,
                auth,
                route,
                conn,
            }),
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// The number that both devices show after they met by code. The person has
    /// to see the same one there before [`confirm`](Self::confirm).
    #[must_use]
    pub fn number(&self) -> Option<&str> {
        self.number.as_deref()
    }

    /// The other peer's fingerprint.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.conn.remote_id())
    }

    /// This side's person said yes. Waits for the other's, and then trusts the
    /// peer. `profile` is how this one shows itself there.
    ///
    /// [`Error::KeyChanged`] if another key has the peer's name: nothing is
    /// paired here then. Ask the person, and pair again.
    pub async fn confirm(
        mut self,
        state: &State,
        profile: &Profile,
        how: PairAs,
    ) -> Result<PairedPeer, Error> {
        let (control, link, auth) = (&mut self.control, &self.link, self.auth.take());
        let agreeing = async {
            control.say(&Pair::ours(profile, auth, &self.route)).await?;
            match hear(control).await? {
                Ok(theirs) => {
                    let name = theirs.labels().device_name.unwrap_or_default();
                    state.pin(theirs.placed(link.clone()), &name, &how)
                }
                Err(reason) => Err(Error::Declined(reason)),
            }
        };
        let paired = alone(&self.conn, agreeing).await;
        let paired = paired.map_err(|error| close(&self.conn, error))?;
        gone(&self.conn);
        Ok(paired)
    }

    /// This side's person said no, such as when the numbers differ.
    pub async fn decline(mut self) {
        let no = decline(DeclineReason::UserDeclined);
        if self.control.say(&no).await.is_ok() {
            self.control.finish();
            // Gone before the other side read it, it would learn nothing.
            let wait = Duration::from_secs(5);
            let _ = n0_future::time::timeout(wait, self.conn.closed()).await;
        }
        gone(&self.conn);
    }
}

fn decline(reason: DeclineReason) -> Message {
    Message::Decline(Decline {
        transfer_id: None,
        reason,
    })
}

/// The other side's `x-pair`, once its person decided, or why there is none.
async fn hear(control: &mut Control) -> Result<Result<Pair, DeclineReason>, Error> {
    let heard = n0_future::time::timeout(ANSWER, control.hear_short());
    match heard.await.map_err(|_| Error::Timeout)?? {
        Message::Pair(theirs) => Ok(Ok(theirs)),
        Message::Decline(d) if d.transfer_id.is_none() => Ok(Err(d.reason)),
        _ => Err(Error::Unexpected),
    }
}

/// The acceptor's side, once the other peer proved what it has to. `first` is
/// its `x-pair`, if that came already, and with it the `challenge` of this
/// side's `hello` and its own id `me`, for a [`LinkProof`].
pub(super) async fn answer(
    conn: &Connection,
    control: &mut Control,
    host: &dyn Host,
    questions: &Questions,
    route: &Ours,
    number: Option<String>,
    first: Option<(Pair, &str, &str)>,
) -> Result<(), Error> {
    let peer = conn.remote_id().to_string();
    if let Some(number) = &number {
        host.pairing_number(&peer, number);
    }
    let mut link_proof = None;
    let theirs = match first {
        Some((mut theirs, challenge, me)) => {
            link_proof = theirs.auth.take().map(|auth| LinkProof {
                auth,
                challenge: challenge.to_owned(),
                issuer: me.to_owned(),
                holder: peer.clone(),
            });
            Ok(theirs)
        }
        // The other person compares the number meanwhile.
        None => hear(control).await?,
    };
    let Ok(theirs) = theirs else {
        // It waits for this side to hang up.
        gone(conn);
        return Ok(());
    };
    // Who knows the code was invited. A bare `x-pair` can come from anyone.
    let _question = match questions.ask(number.is_none()) {
        Ok(question) => question,
        Err(reason) => return control.say(&decline(reason)).await,
    };
    let state = host.state();
    let claims = theirs.labels();
    let name = claims.device_name.clone().unwrap_or_default();
    let asking = host.pair(PairRequest {
        fingerprint: fingerprint(&conn.remote_id()),
        key_changed: state.key_changed(&name, &peer)?,
        peer: peer.clone(),
        claims,
        number,
        link_proof,
    });
    let said = tokio::select! {
        biased;
        // Nothing but a no may come now.
        heard = hear(control) => match heard? {
            Err(_) => {
                gone(conn);
                return Ok(());
            }
            Ok(_) => return Err(Error::Unexpected),
        },
        said = asking => said,
        () = n0_future::time::sleep(host.answer_within()) => Err(DeclineReason::NoAnswer),
    };
    let (profile, how) = match said {
        Ok(yes) => yes,
        Err(reason) => return control.say(&decline(reason)).await,
    };
    let paired = match state.pin(theirs.placed(here(conn, peer)), &name, &how) {
        Ok(paired) => paired,
        Err(Error::KeyChanged(_)) => {
            return control.say(&decline(DeclineReason::Unauthorized)).await;
        }
        Err(error) => {
            host.refused(DeclineReason::Internal);
            return Err(error);
        }
    };
    host.paired(paired);
    control.say(&Pair::ours(&profile, None, route)).await
}

fn gone(conn: &Connection) {
    conn.close(Close::Done.into(), b"");
}

/// Where the other peer is now.
fn here(conn: &Connection, peer: String) -> Link {
    let mut link = Link::new(peer, Mode::Push);
    // A link has addresses of an iroh endpoint. Another binding's are no use.
    if conn.iroh().is_none() {
        return link;
    }
    for path in conn.paths().iter() {
        match &path.remote {
            iroh::TransportAddr::Ip(addr) => link.addrs.push(*addr),
            iroh::TransportAddr::Relay(url) => link.relays.push(url.to_string()),
            _ => {}
        }
    }
    link
}

#[cfg(all(test, feature = "lan-tcp"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::link::Mode;

    #[test]
    fn what_the_other_device_says_replaces_the_addresses_of_a_link() {
        let at = |addrs: &[&str]| -> Vec<SocketAddr> {
            addrs.iter().map(|addr| addr.parse().unwrap()).collect()
        };
        let mut link = Link::new("a".into(), Mode::Push);
        link.lan_tcp = at(&["192.0.2.7:4000"]);
        for (said, kept) in [
            (serde_json::json!({}), at(&["192.0.2.7:4000"])),
            (serde_json::json!({"x-lan-tcp": []}), at(&[])),
            (
                serde_json::json!({"x-lan-tcp": ["192.0.2.8:4001"]}),
                at(&["192.0.2.8:4001"]),
            ),
        ] {
            let pair: Pair = serde_json::from_value(said).unwrap();
            assert_eq!(pair.placed(link.clone()).lan_tcp, kept);
        }
    }
}
