//! The side that connects.

use std::time::Duration;

use iroh::endpoint::Connection;

use super::route::{CONTROL_PATH, PAYLOAD_PATH, reached};
use super::send::{self, Run};
use super::session::{Control, alone, broken};
use super::{
    Auth, Close, Direction, Hello, Item, Message, Negotiated, Offer, PathKind, Proof, capability,
};
use crate::client::SendOptions;
use crate::control::Error;
use crate::send::{Outgoing, SendReport, sources};
use crate::token::{Operation, Secret, new_id};
use crate::wire::Profile;

/// One connection this side opened with [`v2::ALPN`](super::ALPN), after both
/// `hello`s. It carries one transfer.
pub struct Session {
    conn: Connection,
    /// This endpoint's own id, which token proofs bind.
    me: String,
    control: Control,
    negotiated: Negotiated,
}

impl Session {
    /// Greets the other peer. `profile` is how this one shows itself. `None`
    /// names neither it nor its device, as a meeting by code needs (§4.1).
    /// `me` is this endpoint's own id.
    pub async fn open(
        conn: Connection,
        me: impl Into<String>,
        profile: Option<&Profile>,
    ) -> Result<Self, Error> {
        match alone(&conn, greet(&conn, profile)).await {
            Ok((control, negotiated)) => Ok(Self {
                conn,
                me: me.into(),
                control,
                negotiated,
            }),
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// Who the other peer is, and what both can do, take and allow.
    #[must_use]
    pub fn negotiated(&self) -> &Negotiated {
        &self.negotiated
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
        let offer = match offer {
            Ok(offer) => offer,
            Err(error) => return Err(close(&self.conn, error)),
        };
        let running = Run {
            conn: &self.conn,
            control: &mut self.control,
            offer,
            sources: sources(items),
            limits: *self.negotiated.limits(),
            retry: options.delivery_id.is_some(),
            answer_within: options.answer_within,
            cancel: options.cancel,
            events: options.events,
        }
        .go();
        let report = alone(&self.conn, running).await;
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
    async fn ready(&self, token: Option<&Secret>) -> Result<(), Error> {
        if token.is_some() {
            self.negotiated.require(capability::TOKEN)?;
        }
        let routes = self.negotiated.routes();
        route(&self.conn, PAYLOAD_PATH, |path| routes.payload_on(path)).await
    }

    fn offer(
        &self,
        items: &[Outgoing],
        token: Option<&Secret>,
        delivery_id: Option<String>,
    ) -> Result<Offer, Error> {
        let invalid = || Error::Invalid("these items can't be offered as they are".into());
        let items = items.iter().map(|outgoing| Item::try_from(&outgoing.item));
        let items = items.collect::<Result<Vec<_>, ()>>();
        let mut offer = Offer::new(new_id(), delivery_id, items.map_err(|()| invalid())?);
        if let Some(token) = token {
            offer.auth = Some(self.proof(token, &offer.transfer_id)?);
        }
        if !offer.valid() || offer.contradicts_itself() {
            return Err(invalid());
        }
        send::fits(&offer, self.negotiated.limits())?;
        Ok(offer)
    }

    fn proof(&self, token: &Secret, transfer_id: &str) -> Result<Auth, Error> {
        let proof = Proof {
            challenge: self.negotiated.theirs().challenge.as_deref().unwrap_or(""),
            issuer: &self.negotiated.peer().to_string(),
            holder: &self.me,
            direction: Direction::InitiatorToAcceptor,
            operation: Operation::Offer,
            // The first control stream, and the only one of a session so far.
            stream: 0,
            transfer_id,
        };
        // Never an offer without it.
        let none = Error::Unsupported(capability::TOKEN);
        proof.auth(token).ok_or(none)
    }
}

async fn greet(
    conn: &Connection,
    profile: Option<&Profile>,
) -> Result<(Control, Negotiated), Error> {
    let mut control = Control::open(conn).await?;
    let ours = Hello::ours(profile);
    control.say(&Message::Hello(ours.clone())).await?;
    let theirs = match control.reply().await? {
        Message::Hello(theirs) => theirs,
        Message::Decline(decline) if decline.transfer_id.is_none() => {
            return Err(Error::Declined(decline.reason));
        }
        _ => return Err(Error::Unexpected),
    };
    if !theirs.route_policy.honoured() {
        return Err(NO_ROUTE);
    }
    let negotiated = Negotiated::new(conn.remote_id(), ours, theirs);
    let routes = negotiated.routes();
    route(conn, CONTROL_PATH, |path| routes.control_on(path)).await?;
    control.greeted(&negotiated);
    Ok((control, negotiated))
}

const NO_ROUTE: Error = Error::Unsupported("a route that both devices allow");

async fn route(
    conn: &Connection,
    within: Duration,
    allowed: impl Fn(PathKind) -> bool,
) -> Result<(), Error> {
    if reached(conn, within, allowed).await {
        return Ok(());
    }
    // It may be that there is no connection at all any more.
    Err(conn.close_reason().map_or(NO_ROUTE, Error::connection))
}

/// Ends the connection for `error`, and returns it.
fn close(conn: &Connection, error: Error) -> Error {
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
