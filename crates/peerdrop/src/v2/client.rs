//! The side that connects.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::Connection;

use super::route::{CONTROL_PATH, Ours, PAYLOAD_PATH, reached};
use super::send::{self, Run};
use super::session::{Control, alone, broken};
use super::{
    Auth, Close, Code, Direction, Hello, Item, Message, Negotiated, Offer, PairedPeer, PathKind,
    Proof, capability, meet, status,
};
#[cfg(not(target_family = "wasm"))]
use crate::client::Probed;
use crate::client::{Answer, SendOptions};
use crate::control::{Canceller, Error, follow, unless};
use crate::send::{Outgoing, SendReport, sources};
use crate::state::State;
use crate::token::{Operation, Secret, new_id};
use crate::wire::Profile;

/// One connection this side opened with [`v2::ALPN`](super::ALPN), after both
/// `hello`s. It carries one transfer.
pub struct Session {
    pub(super) conn: Connection,
    /// This endpoint's own id, which token proofs bind.
    pub(super) me: String,
    pub(super) control: Control,
    pub(super) negotiated: Negotiated,
    pub(super) ours: Ours,
    pub(super) number: Option<String>,
    /// Unpairing this peer stops the transfer.
    paired: Option<(Arc<State>, PairedPeer)>,
}

impl Session {
    /// Greets the other peer. `profile` is how this one shows itself. `None`
    /// names neither it nor its device, as a meeting by code needs (§4.1).
    /// `me` is this endpoint's own id.
    ///
    /// The route policy of this side is `auto`. Another one has to hold before
    /// the endpoint exists, so it takes a [`Node`](crate::Node).
    pub async fn open(
        conn: Connection,
        me: impl Into<String>,
        profile: Option<&Profile>,
    ) -> Result<Self, Error> {
        Self::open_on(conn, me, profile, Ours::default()).await
    }

    /// [`open`](Self::open) for a peer whose
    /// [`Host::keeps_parts`](crate::Host::keeps_parts) is `false`.
    pub async fn open_without_storage(
        conn: Connection,
        me: impl Into<String>,
        profile: Option<&Profile>,
    ) -> Result<Self, Error> {
        let hello = Hello::ours(profile).without_storage();
        Self::greeted(conn, me.into(), hello, Ours::default()).await
    }

    /// [`open`](Self::open) on an endpoint that keeps to `route`.
    pub(crate) async fn open_on(
        conn: Connection,
        me: impl Into<String>,
        profile: Option<&Profile>,
        route: Ours,
    ) -> Result<Self, Error> {
        Self::greeted(conn, me.into(), Hello::ours(profile), route).await
    }

    async fn greeted(
        conn: Connection,
        me: String,
        hello: Hello,
        route: Ours,
    ) -> Result<Self, Error> {
        match alone(&conn, greet(&conn, hello, &route)).await {
            Ok((control, negotiated)) => Ok(Self {
                conn,
                me,
                control,
                negotiated,
                ours: route,
                number: None,
                paired: None,
            }),
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// Greets without a name, and proves to the other peer that both know
    /// `code` (§11.2). `me` is this endpoint's own id. `state` counts how often
    /// this peer tried the code, so keep it over restarts.
    ///
    /// Experimental: the cryptography has had no outside review. Use it only
    /// where a person turned it on.
    #[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
    pub(crate) async fn open_by_code(
        conn: Connection,
        me: &str,
        state: &State,
        code: &Code,
        route: Ours,
    ) -> Result<Self, Error> {
        let password = code.password(capability::X_SHORT_CODE);
        let mut ours = Hello::ours(None);
        ours.capabilities.push(capability::X_SHORT_CODE.into());
        let meeting = async {
            let (mut control, negotiated) = greet(&conn, ours, &route).await?;
            negotiated.require(capability::X_SHORT_CODE)?;
            let slot = code.slot();
            let number = meet::join(&conn, me, &mut control, state, slot, password).await?;
            Ok((control, negotiated, number))
        };
        match alone(&conn, meeting).await {
            Ok((control, negotiated, number)) => Ok(Self {
                conn,
                me: me.into(),
                control,
                negotiated,
                ours: route,
                number: Some(number),
                paired: None,
            }),
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// Ends with the trust in `peer`, as `state` has it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn with_trust(mut self, state: &Arc<State>, peer: PairedPeer) -> Self {
        self.paired = Some((state.clone(), peer));
        self
    }

    /// The number, such as `064-096`, that both devices show after they met by
    /// code. It is the same on both, and new for every session.
    #[must_use]
    pub fn number(&self) -> Option<&str> {
        self.number.as_deref()
    }

    /// Who the other peer is, and what both can do, take and allow.
    #[must_use]
    pub fn negotiated(&self) -> &Negotiated {
        &self.negotiated
    }

    /// Asks what became of a delivery (§9.5). It changes nothing, costs nobody a
    /// question, and leaves the session free for a [`send`](Self::send).
    ///
    /// An item that the answer leaves out is one that the receiver can't prove:
    /// it stays unconfirmed, and a person decides about a second copy.
    pub async fn check(&mut self, delivery_id: &str) -> Result<Answer, Error> {
        self.negotiated.require(capability::DELIVERY)?;
        let limits = *self.negotiated.limits();
        let asking = status::ask(&mut self.control, delivery_id, &limits);
        let answer = alone(&self.conn, asking).await;
        answer.map_err(|error| close(&self.conn, error))
    }

    /// Ends a session that has nothing to send.
    pub fn close(mut self) {
        self.control.finish();
        self.conn.close(Close::Done.into(), b"");
    }

    /// Offers `items` and sends what the receiver takes.
    ///
    /// An `Err` here means nothing was offered. Once it was, the report says
    /// what is known of each item, also when the connection broke.
    ///
    /// With a `token` the offer carries its proof. If the other peer can't
    /// check one, it fails before anything is offered: an offer without its
    /// proof would be another request (§4.4).
    pub async fn send(
        mut self,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
    ) -> Result<SendReport, Error> {
        let ready = self.ready(token).await;
        let offer = ready.and_then(|()| self.offer(&items, token, options.delivery_id.clone()));
        let (offer, pages) = match offer {
            Ok(ready) => ready,
            Err(error) => return Err(close(&self.conn, error)),
        };
        let canceller = Canceller::default();
        let events = options.events.clone();
        let running = Run {
            conn: &self.conn,
            control: &mut self.control,
            offer,
            pages,
            sources: sources(items),
            limits: *self.negotiated.limits(),
            routes: self.negotiated.routes(),
            ours: &self.ours,
            retry: options.delivery_id.is_some(),
            answer_within: options.answer_within,
            cancel: canceller.token(),
            events: options.events,
            heard: send::Heard::default(),
            accepted: None,
        }
        .go();
        let running = Box::pin(follow(&self.conn, &events, running));
        let unpaired = async {
            match &self.paired {
                Some((state, peer)) => state.unpaired(Some(peer)).await,
                None => std::future::pending().await,
            }
        };
        let running = unless(&options.cancel, unpaired, &canceller, running);
        let (mut report, path) = alone(&self.conn, running).await;
        report.path = path;
        match &report.error {
            Some(error) if broken(error) => protocol_error(&self.conn),
            _ => {
                self.control.finish();
                self.conn.close(Close::Done.into(), b"");
            }
        }
        Ok(report)
    }

    /// Whether the session can do all that the operation needs (§4.4).
    pub(super) async fn ready(&self, token: Option<&Secret>) -> Result<(), Error> {
        if token.is_some() {
            self.negotiated.require(capability::TOKEN)?;
        }
        let routes = self.negotiated.routes();
        route(&self.conn, &self.ours, PAYLOAD_PATH, |path| {
            routes.payload_on(path)
        })
        .await
    }

    /// The offer, and where its pages are if it takes more than one frame.
    fn offer(
        &self,
        items: &[Outgoing],
        token: Option<&Secret>,
        delivery_id: Option<String>,
    ) -> Result<(Offer, Vec<Range<usize>>), Error> {
        let invalid = || Error::Invalid("these items can't be offered as they are".into());
        let items = items.iter().map(|outgoing| Item::try_from(&outgoing.item));
        let items = items.collect::<Result<Vec<_>, ()>>();
        let mut offer = Offer::new(new_id(), delivery_id, items.map_err(|()| invalid())?);
        if let Some(token) = token {
            offer.auth = Some(self.proof(token, Operation::Offer, &offer.transfer_id)?);
        }
        if !offer.valid() || offer.contradicts_itself() {
            return Err(invalid());
        }
        let pages = send::pages(&mut offer, &self.negotiated)?;
        Ok((offer, pages))
    }

    pub(super) fn proof(
        &self,
        token: &Secret,
        operation: Operation,
        transfer_id: &str,
    ) -> Result<Auth, Error> {
        let proof = Proof {
            challenge: self.negotiated.theirs().challenge.as_deref().unwrap_or(""),
            issuer: &self.negotiated.peer().to_string(),
            holder: &self.me,
            direction: Direction::InitiatorToAcceptor,
            operation,
            // The first control stream, and the only one of a session so far.
            stream: 0,
            transfer_id,
        };
        // Never a request without it.
        let none = Error::Unsupported(capability::TOKEN);
        proof.auth(token).ok_or(none)
    }
}

/// Asks who is there, without starting anything (§10.2). `None`: it hides.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn probe(conn: &Connection) -> Result<Option<Probed>, Error> {
    let asking = async {
        let mut control = Control::open(conn).await?;
        control.say(&Message::Probe).await?;
        match control.reply().await? {
            Message::Profile(profile) => Ok(Some(Probed {
                profile: profile.labels().into(),
                capabilities: profile.capabilities,
            })),
            Message::Refused(_) => Ok(None),
            _ => Err(Error::Unexpected),
        }
    };
    let answer = alone(conn, asking).await;
    let answer = answer.map_err(|error| close(conn, error))?;
    conn.close(Close::Done.into(), b"");
    Ok(answer)
}

pub(super) async fn greet(
    conn: &Connection,
    mut hello: Hello,
    ours: &Ours,
) -> Result<(Control, Negotiated), Error> {
    let mut control = Control::open(conn).await?;
    hello.route_policy = ours.policy;
    control.say(&Message::Hello(hello.clone())).await?;
    let theirs = match control.reply().await? {
        Message::Hello(theirs) => theirs,
        Message::Decline(decline) if decline.transfer_id.is_none() => {
            return Err(Error::Declined(decline.reason));
        }
        _ => return Err(Error::Unexpected),
    };
    if !ours.honours(&theirs) {
        return Err(NO_ROUTE);
    }
    let negotiated = Negotiated::new(conn.remote_id(), hello, theirs);
    let routes = negotiated.routes();
    route(conn, ours, CONTROL_PATH, |path| routes.control_on(path)).await?;
    control.greeted(&negotiated);
    Ok((control, negotiated))
}

const NO_ROUTE: Error = Error::NoRoute("their route policies have none in common here");

async fn route(
    conn: &Connection,
    ours: &Ours,
    within: Duration,
    allowed: impl Fn(PathKind) -> bool,
) -> Result<(), Error> {
    if reached(conn, ours, within, allowed).await {
        return Ok(());
    }
    // It may be that there is no connection at all any more.
    Err(conn.close_reason().map_or(NO_ROUTE, Error::connection))
}

/// Ends the connection for `error`, and returns it.
pub(super) fn close(conn: &Connection, error: Error) -> Error {
    if broken(&error) {
        protocol_error(conn);
    } else {
        conn.close(Close::Done.into(), b"");
    }
    error
}

pub(super) fn protocol_error(conn: &Connection) {
    conn.close(Close::ProtocolError.into(), b"protocol error");
}
