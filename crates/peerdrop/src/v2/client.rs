//! The side that connects.

use std::time::Duration;

use iroh::endpoint::Connection;

use super::route::{CONTROL_PATH, Ours, PAYLOAD_PATH, reached};
use super::send::{self, Run};
use super::session::{Control, alone, broken};
use super::{Close, Hello, Item, Message, Negotiated, Offer, PathKind, capability};
#[cfg(not(target_family = "wasm"))]
use crate::client::Probed;
use crate::client::SendOptions;
use crate::control::Error;
use crate::send::{Outgoing, SendReport, sources};
use crate::token::{Secret, new_id};
use crate::wire::Profile;

/// One connection this side opened with [`v2::ALPN`](super::ALPN), after both
/// `hello`s. It carries one transfer.
pub struct Session {
    conn: Connection,
    control: Control,
    negotiated: Negotiated,
}

impl Session {
    /// Greets the other peer. `profile` is how this one shows itself. `None`
    /// names neither it nor its device, as a meeting by code needs (§4.1).
    ///
    /// The route policy of this side is `auto`. Another one has to hold before
    /// the endpoint exists, so it takes a [`Node`](crate::Node).
    pub async fn open(conn: Connection, profile: Option<&Profile>) -> Result<Self, Error> {
        Self::open_on(conn, profile, Ours::default()).await
    }

    /// [`open`](Self::open) on an endpoint that keeps to `route`.
    pub(crate) async fn open_on(
        conn: Connection,
        profile: Option<&Profile>,
        route: Ours,
    ) -> Result<Self, Error> {
        match alone(&conn, greet(&conn, profile, route)).await {
            Ok((control, negotiated)) => Ok(Self {
                conn,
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
    /// With a `token` it always fails, before anything is offered: this peer
    /// does not have the `token` capability yet, and an offer without its
    /// proof would be another request (§4.4).
    pub async fn send(
        mut self,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
    ) -> Result<SendReport, Error> {
        let ready = self.ready(token).await;
        let offer = ready.and_then(|()| self.offer(&items, options.delivery_id.clone()));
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
            routes: self.negotiated.routes(),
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

    fn offer(&self, items: &[Outgoing], delivery_id: Option<String>) -> Result<Offer, Error> {
        let invalid = || Error::Invalid("these items can't be offered as they are".into());
        let items = items.iter().map(|outgoing| Item::try_from(&outgoing.item));
        let items = items.collect::<Result<Vec<_>, ()>>();
        let offer = Offer::new(new_id(), delivery_id, items.map_err(|()| invalid())?);
        if !offer.valid() || offer.contradicts_itself() {
            return Err(invalid());
        }
        send::fits(&offer, self.negotiated.limits())?;
        Ok(offer)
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

async fn greet(
    conn: &Connection,
    profile: Option<&Profile>,
    route_policy: Ours,
) -> Result<(Control, Negotiated), Error> {
    let mut control = Control::open(conn).await?;
    let mut ours = Hello::ours(profile);
    ours.route_policy = route_policy.policy;
    control.say(&Message::Hello(ours.clone())).await?;
    let theirs = match control.reply().await? {
        Message::Hello(theirs) => theirs,
        Message::Decline(decline) if decline.transfer_id.is_none() => {
            return Err(Error::Declined(decline.reason));
        }
        _ => return Err(Error::Unexpected),
    };
    if !route_policy.honours(&theirs) {
        return Err(NO_ROUTE);
    }
    let negotiated = Negotiated::new(conn.remote_id(), ours, theirs);
    let routes = negotiated.routes();
    route(conn, CONTROL_PATH, |path| routes.control_on(path)).await?;
    control.greeted(&negotiated);
    Ok((control, negotiated))
}

const NO_ROUTE: Error = Error::NoRoute("their route policies have none in common here");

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
