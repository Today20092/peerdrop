//! The side that connects.

use std::sync::Arc;
use std::time::Duration;

use crate::connection::Connection;

use super::persistent::{Hub, Persistent, digests_pay, round_trip};
use super::route::{CONTROL_PATH, Ours, PAYLOAD_PATH, reached};
use super::send::{self, Run};
use super::session::{Control, alone, broken};
use super::{
    Auth, Close, Code, Direction, Hello, Item, Message, Negotiated, Offer, PathKind, Proof,
    capability, meet, status,
};
#[cfg(not(target_family = "wasm"))]
use crate::client::Probed;
use crate::client::{Answer, SendOptions};
use crate::control::{ActivePath, Canceller, Error, follow, unless};
use crate::send::{Outgoing, SendReport, sources};
use crate::serve::Host;
use crate::state::State;
use crate::token::{Operation, Secret, new_id};
use crate::wire::Profile;

/// One connection this side opened with [`v2::ALPN`](super::ALPN), after both
/// `hello`s. It carries one transfer, or as many as both sides like with
/// [`keep`](Self::keep).
pub struct Session {
    pub(super) hub: Hub,
    /// Control stream 0.
    pub(super) control: Control,
}

impl Session {
    /// Greets the other peer. `profile` is how this one shows itself. `None`
    /// names neither it nor its device, as a meeting by code needs (§4.1).
    /// `me` is this endpoint's own id.
    ///
    /// The route policy of this side is `auto`. Another one has to hold before
    /// the endpoint exists, so it takes a [`Node`](crate::Node).
    pub async fn open(
        conn: impl Into<Connection>,
        me: impl Into<String>,
        profile: Option<&Profile>,
    ) -> Result<Self, Error> {
        Self::open_on(conn.into(), me, profile, Ours::default(), &[]).await
    }

    /// [`open`](Self::open) for a peer whose
    /// [`Host::keeps_parts`](crate::Host::keeps_parts) is `false`.
    pub async fn open_without_storage(
        conn: impl Into<Connection>,
        me: impl Into<String>,
        profile: Option<&Profile>,
    ) -> Result<Self, Error> {
        let hello = Hello::ours(profile).without_storage();
        Self::greeted(conn.into(), me.into(), hello, Ours::default()).await
    }

    /// [`open`](Self::open), listing this app's own `experiments` (§11.7), as
    /// [`Host::experiments`](crate::Host::experiments) does on the other side.
    /// A name that is not an `x-` code, or that §11 takes, is left out. With the
    /// feature `unstable-hold`, `x-peerdrop-hold` is not.
    pub async fn open_with(
        conn: impl Into<Connection>,
        me: impl Into<String>,
        profile: Option<&Profile>,
        experiments: &[&str],
    ) -> Result<Self, Error> {
        let apps = experiments.iter().filter(|name| capability::may_list(name));
        let apps: Vec<_> = apps.copied().collect();
        Self::open_on(conn.into(), me, profile, Ours::default(), &apps).await
    }

    /// [`open`](Self::open) on an endpoint that keeps to `route`.
    pub(crate) async fn open_on(
        conn: Connection,
        me: impl Into<String>,
        profile: Option<&Profile>,
        route: Ours,
        experiments: &[&str],
    ) -> Result<Self, Error> {
        let mut hello = Hello::ours(profile);
        // Only those of §11.4, §11.5, §11.7 and §11.10: the others have conversations
        // of their own.
        let listed = [
            capability::X_EXEC_MODE,
            capability::X_SYMLINK,
            capability::X_PREVIEW,
            capability::X_TEXT_INTENT,
        ];
        let turned_on = experiments
            .iter()
            .filter(|name| listed.contains(name) || capability::may_list(name));
        hello
            .capabilities
            .extend(turned_on.map(|name| (*name).to_owned()));
        Self::greeted(conn, me.into(), hello, route).await
    }

    async fn greeted(
        conn: Connection,
        me: String,
        hello: Hello,
        route: Ours,
    ) -> Result<Self, Error> {
        match greet(&conn, hello, &route).await {
            Ok((control, negotiated)) => {
                let hub = Hub::new(conn, me, negotiated, route, true);
                Ok(Self { hub, control })
            }
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// Greets without a name, and proves to the other peer that both know
    /// `code` (§11.2). `me` is this endpoint's own id. `state` counts how often
    /// this peer tried the code, so keep it over restarts.
    ///
    /// The route policy of this side is `auto`, as for [`open`](Self::open).
    ///
    /// Experimental: the cryptography has had no outside review. Use it only
    /// where a person turned it on.
    pub async fn open_by_code(
        conn: impl Into<Connection>,
        me: &str,
        state: &State,
        code: &Code,
    ) -> Result<Self, Error> {
        Self::open_by_code_on(conn.into(), me, state, code, Ours::default()).await
    }

    /// [`open_by_code`](Self::open_by_code) on an endpoint that keeps to `route`.
    pub(crate) async fn open_by_code_on(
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
        match meeting.await {
            Ok((control, negotiated, number)) => {
                let mut hub = Hub::new(conn, me.into(), negotiated, route, true);
                hub.number = Some(number);
                Ok(Self { hub, control })
            }
            Err(error) => Err(close(&conn, error)),
        }
    }

    /// Ends with the trust in `peer`, as `state` has it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn with_trust(mut self, state: &Arc<State>, peer: super::PairedPeer) -> Self {
        self.hub.trust = Some((state.clone(), Some(peer)));
        self
    }

    /// If the other peer is paired in `state`, what is sent to it stops when it
    /// is unpaired (§11.3). Needed where a link led to it: `connect_paired`
    /// does this, and [`keep`](Self::keep) with the state of its host.
    pub fn trusting(mut self, state: &Arc<State>) -> Result<Self, Error> {
        let trusted = self.hub.trusting(state);
        trusted.map_err(|error| close(&self.hub.conn, error))?;
        Ok(self)
    }

    /// Applies these experiments to what this side [fetches](Self::fetch), as
    /// [`Host::metadata`](crate::Host::metadata) does for what others send:
    /// [`X_EXEC_MODE`](capability::X_EXEC_MODE),
    /// [`X_SYMLINK`](capability::X_SYMLINK) and
    /// [`X_TEXT_INTENT`](capability::X_TEXT_INTENT). Only those that both peers
    /// listed have an effect, so name them also to
    /// [`Node::connect_v2_with`](crate::Node::connect_v2_with). The token of a
    /// share has no say: who fetches decides.
    #[must_use]
    pub fn applying(mut self, experiments: Vec<&'static str>) -> Self {
        self.hub.applies = experiments;
        self
    }

    /// The number, such as `064-096`, that both devices show after they met by
    /// code. It is the same on both, and new for every session.
    #[must_use]
    pub fn number(&self) -> Option<&str> {
        self.hub.number.as_deref()
    }

    /// The selected path now, if known. It can change before the first offer.
    #[must_use]
    pub fn active_path(&self) -> Option<ActivePath> {
        ActivePath::of(&self.hub.conn)
    }

    /// Who the other peer is, and what both can do, take and allow.
    #[must_use]
    pub fn negotiated(&self) -> &Negotiated {
        &self.hub.negotiated
    }

    /// How long to read the large files of a first offer for their digests, with
    /// [`Outboards::digest_large`](super::Outboards::digest_large): on a long way
    /// they then arrive over several streams, and so faster. `None` where that
    /// gains nothing.
    #[must_use]
    pub fn digests_pay(&self, items: &[Outgoing]) -> Option<Duration> {
        let rtt = round_trip(&self.hub.conn);
        digests_pay(rtt, &self.hub.negotiated, items)
    }

    /// The same, if the other peer did not wait for the offer meanwhile.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn digests_worth(&self, items: &[Outgoing]) -> Option<Duration> {
        super::persistent::digests_worth(round_trip(&self.hub.conn), &self.hub.negotiated, items)
    }

    /// Keeps the connection for any number of transfers, from both sides.
    /// `host` answers what the other peer starts. The session ends with the last
    /// clone, or with [`Persistent::end`].
    ///
    /// It needs [`MULTI_TRANSFER`](capability::MULTI_TRANSFER), so ask
    /// [`negotiated`](Self::negotiated) first: without it, this ends the
    /// connection, which could still carry one transfer.
    pub fn keep(mut self, host: Arc<dyn Host>) -> Result<Persistent, Error> {
        let able = self.hub.negotiated.require(capability::MULTI_TRANSFER);
        let able = able.and_then(|()| self.hub.trusting(host.state()));
        able.map_err(|error| close(&self.hub.conn, error))?;
        Ok(Persistent::start(self.hub, self.control, Some(host)))
    }

    /// Keeps one authenticated connection for sends, fetches and delivery
    /// checks initiated here. The other peer cannot start a transfer here.
    ///
    /// Use this for a client or agent with no inbox. Check
    /// [`MULTI_TRANSFER`](capability::MULTI_TRANSFER) on [`Self::negotiated`]
    /// first. Without it, use [`Self::send`] or [`Self::fetch`] once instead.
    /// A failed attempt to keep the connection closes it.
    ///
    /// Return the connection to the caller for the next job to the same
    /// authenticated peer. Keep the report even if a file failed.
    ///
    /// ```no_run
    /// use peerdrop::{Error, Outgoing, SendOptions, SendReport, token::Secret};
    /// use peerdrop::v2::{Persistent, Session, capability::MULTI_TRANSFER};
    ///
    /// async fn first_job(
    ///     session: Session, items: Vec<Outgoing>, token: Option<&Secret>, options: SendOptions,
    /// ) -> Result<(SendReport, Option<Persistent>), Error> {
    ///     if session.negotiated().has(MULTI_TRANSFER) {
    ///         let client = session.keep_outbound()?;
    ///         let report = client.send(items, token, options).await?;
    ///         Ok((report, Some(client)))
    ///     } else {
    ///         Ok((session.send(items, token, options).await?, None))
    ///     }
    /// }
    /// ```
    pub fn keep_outbound(self) -> Result<Persistent, Error> {
        self.hub
            .negotiated
            .require(capability::MULTI_TRANSFER)
            .map_err(|error| close(&self.hub.conn, error))?;
        Ok(Persistent::start(self.hub, self.control, None))
    }

    /// Asks what became of a delivery (§9.5). It changes nothing, costs nobody a
    /// question, and leaves the session free for a [`send`](Self::send).
    ///
    /// An item that the answer leaves out is one that the receiver can't prove:
    /// it stays unconfirmed, and a person decides about a second copy.
    pub async fn check(&mut self, delivery_id: &str) -> Result<Answer, Error> {
        if self.hub.persistent() {
            return self.hub.check(delivery_id).await;
        }
        let (hub, control) = (&self.hub, &mut self.control);
        hub.negotiated.require(capability::DELIVERY)?;
        let asking = status::ask(control, delivery_id, hub.negotiated.limits());
        let answer = alone(&hub.conn, asking).await;
        answer.map_err(|error| close(&hub.conn, error))
    }

    /// Ends a session that has nothing to send.
    pub fn close(mut self) {
        self.control.finish();
        self.hub.conn.close(Close::Done.into(), b"");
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
        if self.hub.persistent() {
            let session = self.keep_outbound()?;
            let report = session.send(items, token, options).await;
            session.end().await;
            return report;
        }
        let (hub, control) = (&self.hub, &mut self.control);
        let sending = async {
            hub.ready(token).await?;
            hub.send(control, items, token, options, None).await
        };
        let sent = alone(&hub.conn, sending).await;
        let report = sent.map_err(|error| close(&hub.conn, error))?;
        match &report.error {
            Some(error) if broken(error) => protocol_error(&hub.conn),
            _ => {
                self.control.finish();
                self.hub.conn.close(Close::Done.into(), b"");
            }
        }
        Ok(report)
    }
}

/// What this side starts, on the control stream it is given.
impl Hub {
    /// Offers `items` and sends what the receiver takes. The caller ends the
    /// operation.
    pub(super) async fn send(
        &self,
        control: &mut Control,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
        hold_id: Option<String>,
    ) -> Result<SendReport, Error> {
        let stream = control.number();
        let paired = self.paired()?;
        let (offer, pages) =
            self.offer(&items, token, options.delivery_id.clone(), stream, hold_id)?;
        self.claim(&offer.transfer_id);
        let canceller = Canceller::default();
        // `unpaired` below looks once a second, and a yes may come in between.
        let accepted = |_: &[super::AcceptItem]| {
            if let (Some((state, _)), Some(paired)) = (&self.trust, &paired)
                && !state.still_paired(paired)?
            {
                canceller.cancel();
            }
            Ok(())
        };
        let events = options.events.clone();
        let running = Run {
            conn: &self.conn,
            control,
            offer,
            pages,
            sources: sources(items),
            limits: *self.negotiated.limits(),
            routes: self.negotiated.routes(),
            ours: &self.ours,
            retry: options.delivery_id.is_some(),
            answer_within: options.answer_within,
            max_rate: options.max_rate,
            cancel: canceller.token(),
            events: options.events,
            heard: send::Heard::default(),
            accepted: Some(Box::new(accepted)),
            previews: None,
        }
        .go();
        let running = Box::pin(follow(&self.conn, &events, running));
        let unpaired = async {
            match &self.trust {
                Some((state, _)) => state.unpaired(paired.as_ref()).await,
                None => std::future::pending().await,
            }
        };
        let running = unless(&options.cancel, unpaired, &canceller, running);
        let (mut report, path) = running.await;
        report.path = path;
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
        stream: u64,
        hold_id: Option<String>,
    ) -> Result<(Offer, send::Pages), Error> {
        let invalid = || Error::Invalid("these items can't be offered as they are".into());
        let items = items.iter().map(|outgoing| Item::try_from(&outgoing.item));
        let items = items.collect::<Result<Vec<_>, ()>>();
        let mut offer = Offer::new(new_id(), delivery_id, items.map_err(|()| invalid())?);
        offer.hold_id = hold_id;
        offer.leave_out(&self.negotiated);
        if let Some(token) = token {
            offer.auth = Some(self.proof(token, Operation::Offer, stream, &offer.transfer_id)?);
        }
        if !offer.valid() || offer.contradicts_itself() {
            return Err(invalid());
        }
        // Never sent to a peer that would read it as malformed (§4.4).
        for name in offer.items.iter().flat_map(Item::needs) {
            self.negotiated.require(name)?;
        }
        let pages = send::pages(&mut offer, &self.negotiated)?;
        Ok((offer, pages))
    }

    pub(super) fn proof(
        &self,
        token: &Secret,
        operation: Operation,
        stream: u64,
        transfer_id: &str,
    ) -> Result<Auth, Error> {
        let proof = Proof {
            challenge: self.negotiated.theirs().challenge.as_deref().unwrap_or(""),
            issuer: &self.negotiated.peer().to_string(),
            holder: &self.me,
            direction: match self.initiator {
                true => Direction::InitiatorToAcceptor,
                false => Direction::AcceptorToInitiator,
            },
            operation,
            stream,
            transfer_id,
        };
        // Never a request without it.
        let none = Error::Unsupported(capability::TOKEN);
        proof.auth(token).ok_or(none)
    }
}

/// Asks who is there, without starting anything (§10.2), over `conn`, a
/// connection on [`ALPN`](super::ALPN) that this side opened and that carries
/// nothing else: the answer ends it. `None`: it hides.
#[cfg(not(target_family = "wasm"))]
pub async fn probe(conn: impl Into<Connection>) -> Result<Option<Probed>, Error> {
    let conn = &conn.into();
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
    let why = |error| super::route::why_closed(conn, ours, error);
    let mut control = Control::open(conn).await.map_err(why)?;
    hello.route_policy = ours.policy;
    if ours.compress {
        hello.capabilities.push(capability::X_COMPRESS_ZSTD.into());
    }
    if ours.small_batch {
        hello.capabilities.push(capability::X_SMALL_BATCH.into());
    }
    control
        .say(&Message::Hello(hello.clone()))
        .await
        .map_err(why)?;
    let theirs = match control.reply().await.map_err(why)? {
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
    let error = conn.close_reason().map_or(NO_ROUTE, Error::connection);
    Err(super::route::why_closed(conn, ours, error))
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
