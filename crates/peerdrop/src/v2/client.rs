//! The side that connects.

use iroh::endpoint::Connection;

use super::send::{self, Run};
use super::session::{Control, alone, broken};
use super::{Close, Hello, Item, Limits, Message, Offer};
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
    theirs: Hello,
    /// What binds both peers (§4.5).
    limits: Limits,
}

impl Session {
    /// Greets the other peer. `profile` is how this one shows itself.
    pub async fn open(conn: Connection, profile: Option<&Profile>) -> Result<Self, Error> {
        match alone(&conn, greet(&conn, profile)).await {
            Ok((control, theirs)) => Ok(Self {
                conn,
                control,
                limits: Limits::OURS.effective(&theirs.limits),
                theirs,
            }),
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// What the other peer said about itself and what it can do.
    #[must_use]
    pub fn theirs(&self) -> &Hello {
        &self.theirs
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
        if token.is_some() {
            return Err(close(&self.conn, Error::Unsupported("access by token")));
        }
        let offer = self.offer(&items, options.delivery_id.clone());
        let offer = match offer {
            Ok(offer) => offer,
            Err(error) => return Err(close(&self.conn, error)),
        };
        let running = Run {
            conn: &self.conn,
            control: &mut self.control,
            offer,
            sources: sources(items),
            limits: self.limits,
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

    fn offer(&self, items: &[Outgoing], delivery_id: Option<String>) -> Result<Offer, Error> {
        let invalid = || Error::Invalid("these items can't be offered as they are".into());
        let items = items.iter().map(|outgoing| Item::try_from(&outgoing.item));
        let items = items.collect::<Result<Vec<_>, ()>>();
        let offer = Offer::new(new_id(), delivery_id, items.map_err(|()| invalid())?);
        if !offer.valid() || offer.contradicts_itself() {
            return Err(invalid());
        }
        send::fits(&offer, &self.limits)?;
        Ok(offer)
    }
}

async fn greet(conn: &Connection, profile: Option<&Profile>) -> Result<(Control, Hello), Error> {
    let mut control = Control::open(conn).await?;
    let hello = Message::Hello(Hello::ours(profile));
    control.say(&hello).await?;
    let theirs = match control.reply().await? {
        Message::Hello(theirs) => theirs,
        Message::Decline(decline) if decline.transfer_id.is_none() => {
            return Err(Error::Declined(decline.reason));
        }
        _ => return Err(Error::Unexpected),
    };
    if !theirs.route_policy.honoured() {
        return Err(Error::Unsupported("a route that both devices allow"));
    }
    control.greeted(&Limits::OURS.effective(&theirs.limits));
    Ok((control, theirs))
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
