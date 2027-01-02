//! The side that connects (spec §2.3, §2.4): sends, fetches, asks after a
//! delivery, or looks who is there.

use std::sync::Arc;
use std::time::Duration;

use crate::connection::Connection;

use crate::control::{ActivePath, Cancel, Control, Error, Events, follow};
use crate::delivery::{Key, Side};
use crate::receive::{self, Destination, ReceiveReport};
use crate::send::{self, Outgoing, SendReport};
use crate::serve::{ANSWER, TURN};
use crate::state::State;
use crate::token::{Operation, Secret, new_id};
use crate::wire::{
    Auth, DeclineReason, DeliveryState, Hello, Item, ItemResult, MAX_CONTROL_MESSAGE,
    MAX_LIST_MESSAGE, Message, Offer, PROTOCOL, Profile, WireError, capability, valid_id,
};

/// One connection this side opened. It carries one transfer; a retry opens
/// the next one.
pub struct Session {
    conn: Connection,
    control: Control,
    /// This endpoint's own id, which token proofs bind.
    me: String,
    profile: Option<Profile>,
    theirs: Vec<String>,
    challenge: Option<[u8; 32]>,
}

/// How to send.
#[derive(Debug, Clone)]
pub struct SendOptions {
    /// The same id for every attempt at these items; a new one when any of
    /// them changed (§3.7). `None` makes one.
    pub delivery_id: Option<String>,
    /// How long to wait for the receiver's person to answer, 11 minutes by
    /// default. Say more than the receiver gives them
    /// ([`Host::answer_within`](crate::Host::answer_within)), to hear
    /// [`DeclineReason::NoAnswer`] and not end with [`Error::Timeout`].
    pub answer_within: Duration,
    /// The most bytes per second this transfer sends, over all its streams;
    /// `None` sends as fast as the connection takes them.
    pub max_rate: Option<std::num::NonZeroU64>,
    pub cancel: Cancel,
    pub events: Events,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            delivery_id: None,
            answer_within: ANSWER,
            max_rate: None,
            cancel: Cancel::never(),
            events: Events::default(),
        }
    }
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Events")
    }
}

/// How to fetch.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The delivery an earlier fetch was offered, to carry it on (§3.7).
    pub delivery_id: Option<String>,
    /// Takes whatever the share holds now when that delivery is gone. It may
    /// make second copies, so a person decides.
    pub accept_new_delivery: bool,
    /// Carries on the last fetch with this token that did not finish, as
    /// `state` remembers it, for an app that keeps no `delivery_id` itself.
    /// When that delivery is gone, the next fetch starts over.
    pub carry_on: bool,
    pub cancel: Cancel,
    pub events: Events,
    /// Which items to see previews of before `choose` is asked, where both
    /// peers turned `x-preview` on (v2 §11.5). They are in
    /// [`Incoming::previews`](crate::Incoming::previews).
    pub previews: Option<crate::v2::preview::Wanted>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            delivery_id: None,
            accept_new_delivery: false,
            carry_on: false,
            cancel: Cancel::never(),
            events: Events::default(),
            previews: None,
        }
    }
}

/// What a receiver says about a delivery (§3.7).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Answer {
    Ended(Vec<ItemResult>),
    /// Still running: ask again later.
    Active,
    /// No record, which does not mean it never arrived.
    Unknown,
}

/// Who answered a probe.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Probed {
    pub profile: Profile,
    pub capabilities: Vec<String>,
}

impl Session {
    /// Starts on a connection this side opened with [`ALPN`](crate::ALPN).
    /// `me` is this endpoint's own id.
    pub async fn open(conn: impl Into<Connection>, me: impl Into<String>) -> Result<Self, Error> {
        let conn = conn.into();
        Ok(Self {
            control: Control::open(&conn).await?,
            conn,
            me: me.into(),
            profile: None,
            theirs: Vec::new(),
            challenge: None,
        })
    }

    /// The selected path now, if known. It can change before the first offer.
    #[must_use]
    pub fn active_path(&self) -> Option<ActivePath> {
        ActivePath::of(&self.conn)
    }

    /// Asks who is there, without starting anything. `None`: it hides.
    pub async fn probe(mut self) -> Result<Option<Probed>, Error> {
        self.control.say(&Message::Probe).await?;
        let answer = self.control.reply(MAX_CONTROL_MESSAGE).await?;
        self.conn.close(0u32.into(), b"");
        match answer {
            Message::Profile {
                profile,
                capabilities,
                ..
            } => Ok(Some(Probed {
                profile: profile.cleaned(),
                capabilities,
            })),
            Message::Refused { .. } => Ok(None),
            _ => Err(Error::Unexpected),
        }
    }

    /// Greets, which every optional feature and token needs (§2.3).
    pub async fn greet(&mut self, profile: &Profile) -> Result<(), Error> {
        let hello = Hello::new(Some(profile.clone()), &capability::ALL, None);
        self.control.say(&Message::Hello(hello)).await?;
        self.profile = Some(profile.clone());
        match self.control.reply(MAX_CONTROL_MESSAGE).await? {
            Message::Hello(hello) if hello.protocol == PROTOCOL => {
                self.theirs = hello.capabilities;
                self.challenge = hello
                    .challenge
                    .map(|c| digest(&c).ok_or(WireError::Malformed))
                    .transpose()?;
                Ok(())
            }
            Message::Hello(_) => Err(Error::Unsupported("this version of PeerDrop")),
            Message::Decline { reason, .. } => Err(Error::Declined(reason)),
            _ => Err(Error::Unexpected),
        }
    }

    fn can(&self, capability: &str) -> bool {
        self.theirs.iter().any(|c| c == capability)
    }

    fn proof(&mut self, secret: Option<&Secret>, operation: Operation) -> Option<Auth> {
        // The other peer does not check tokens: its policy for strangers
        // applies (§2.2).
        if !self.can(capability::TOKEN) {
            return None;
        }
        let secret = secret?;
        let challenge = self.challenge.take()?;
        let issuer = self.conn.remote_id().to_string();
        Some(secret.prove(&challenge, &issuer, &self.me, operation))
    }

    /// Offers `items` and sends what the receiver takes.
    ///
    /// An `Err` here means nothing was offered. Once it was, the report says
    /// what is known of each item, also when the connection broke.
    pub async fn send(
        mut self,
        items: Vec<Outgoing>,
        token: Option<&Secret>,
        options: SendOptions,
    ) -> Result<SendReport, Error> {
        let transfer_id = new_id();
        let offer = Offer {
            protocol: PROTOCOL,
            delivery_id: options.delivery_id.clone(),
            sender: self.profile.clone(),
            auth: self.proof(token, Operation::Offer),
            items: items.iter().map(|o| o.item.clone()).collect(),
            transfer_id,
        };
        send::fits(&offer)?;
        offer
            .check()
            .map_err(|_| Error::Invalid("these items can't be offered as they are".into()))?;
        let events = options.events.clone();
        let running = send::Run {
            conn: &self.conn,
            resume: self.can(capability::RESUME),
            retry: options.delivery_id.is_some(),
            control: &mut self.control,
            offer,
            sources: send::sources(items),
            answer_within: options.answer_within,
            max_rate: options.max_rate,
            cancel: options.cancel,
            events: options.events,
        }
        .go(|_| Ok(()));
        let (report, path) = follow(&self.conn, &events, running).await;
        self.conn.close(0u32.into(), b"");
        report.map(|report| SendReport { path, ..report })
    }

    /// Asks how a delivery this peer sent ended. Reads only.
    pub async fn check(&mut self, delivery_id: &str) -> Result<Answer, Error> {
        if !self.can(capability::DELIVERY) {
            return Err(Error::Unsupported("asking about a delivery"));
        }
        let ask = Message::DeliveryCheck {
            delivery_id: delivery_id.to_owned(),
        };
        self.control.say(&ask).await?;
        match self.control.reply(MAX_LIST_MESSAGE).await? {
            Message::DeliveryStatus {
                delivery_id: about,
                state,
                items,
            } if about == delivery_id => Ok(match state {
                DeliveryState::Ended => Answer::Ended(items.unwrap_or_default()),
                DeliveryState::Active => Answer::Active,
                DeliveryState::Unknown => Answer::Unknown,
            }),
            _ => Err(Error::Unexpected),
        }
    }

    /// Fetches a share. `choose` sees the offer, picks the items and says
    /// where they go.
    pub async fn fetch(
        mut self,
        state: &Arc<State>,
        token: Option<&Secret>,
        options: FetchOptions,
        choose: impl AsyncFnOnce(
            &Offer,
            Vec<Item>,
        ) -> Result<(Vec<Item>, Box<dyn Destination>), DeclineReason>,
    ) -> Result<ReceiveReport, Error> {
        if !self.can(capability::FETCH) {
            return Err(Error::Unsupported("fetching"));
        }
        let fetched = self.fetch_open(state, token, options, choose).await;
        // Unless the sender ended it first, as it does once it has the results.
        self.conn.close(0u32.into(), b"");
        fetched
    }

    async fn fetch_open(
        &mut self,
        state: &Arc<State>,
        token: Option<&Secret>,
        options: FetchOptions,
        choose: impl AsyncFnOnce(
            &Offer,
            Vec<Item>,
        ) -> Result<(Vec<Item>, Box<dyn Destination>), DeclineReason>,
    ) -> Result<ReceiveReport, Error> {
        let peer = self.conn.remote_id().to_string();
        let unfinished = options.carry_on.then(|| {
            let token = token.map(Secret::id).unwrap_or_default();
            format!("fetching-{token}-{peer}")
        });
        let mut wanted = options.delivery_id.clone();
        if let Some(key) = &unfinished
            && wanted.is_none()
            && self.can(capability::DELIVERY)
        {
            wanted = state.get(key)?;
        }
        let finished = || match &unfinished {
            Some(key) => state.storage().remove(key),
            None => Ok(()),
        };
        let fetch = Message::Fetch {
            protocol: PROTOCOL,
            auth: self.proof(token, Operation::Fetch),
            delivery_id: wanted.clone(),
        };
        self.control.say(&fetch).await?;
        // A person may have to allow it.
        let offer = tokio::select! {
            heard = self.control.hear(MAX_LIST_MESSAGE) => match heard? {
                Message::Offer(offer) => offer,
                Message::Decline { reason, .. } => return Err(Error::Declined(reason)),
                _ => return Err(Error::Unexpected),
            },
            () = options.cancel.cancelled() => return Err(Error::Cancelled),
            () = n0_future::time::sleep(ANSWER) => return Err(Error::Timeout),
        };
        offer.check()?;
        let delivery = offer.delivery().to_owned();
        let asked = wanted.as_deref();
        if asked.is_some_and(|id| id != delivery) && !options.accept_new_delivery {
            finished()?;
            self.decline(&offer, DeclineReason::UserDeclined).await?;
            return Err(Error::DeliveryGone);
        }
        let key = Key::new(Side::Receiver, &peer, &delivery);
        let Some(_turn) = state.attempt(&key, TURN, Some(&self.conn)).await else {
            self.decline(&offer, DeclineReason::Busy).await?;
            return Err(Error::Timeout);
        };
        let known = state.record(&key)?;
        if known.as_ref().is_some_and(|k| !k.matches(&offer.items)) {
            let conflict = DeclineReason::DeliveryConflict;
            finished()?;
            self.decline(&offer, conflict).await?;
            return Err(Error::Declined(conflict));
        }
        let here = |item: &Item| {
            let result = known.as_ref().and_then(|k| k.result(&item.id));
            result.filter(|r| r.arrived()).cloned()
        };
        let arrived: Vec<_> = offer.items.iter().filter_map(here).collect();
        if arrived.len() == offer.items.len() {
            let report = ReceiveReport::new(&peer, &offer, &arrived);
            receive::tell(&self.conn, &mut self.control, &offer, arrived, None).await?;
            finished()?;
            return Ok(report);
        }
        let open: Vec<Item> = offer
            .items
            .iter()
            .filter(|i| receive::acceptable(i) && here(i).is_none())
            .cloned()
            .collect();
        let chosen = if open.is_empty() {
            Err(DeclineReason::Unsupported)
        } else {
            match choose(&offer, open).await {
                Ok((items, _)) if items.is_empty() => Err(DeclineReason::UserDeclined),
                Ok((items, to)) => to.prepare(&items).await.map(|()| (items, to)),
                Err(reason) => Err(reason),
            }
        };
        let (take, destination) = match chosen {
            Ok(chosen) => chosen,
            Err(reason) => {
                self.decline(&offer, reason).await?;
                return Err(Error::Declined(reason));
            }
        };
        // Kept before the first byte, so a crash loses nothing.
        if let Some(key) = &unfinished {
            state.put(key, &delivery)?;
        }
        let mut journal = state.journal(&key, &peer, &delivery, &offer.items, None)?;
        let events = options.events.clone();
        let running = receive::Run {
            conn: &self.conn,
            resume: self.can(capability::RESUME),
            control: &mut self.control,
            offer: &offer,
            take: &take,
            destination: &*destination,
            journal: &mut journal,
            cancel: options.cancel,
            events: options.events,
        }
        .go();
        let (outcome, path) = follow(&self.conn, &events, running).await;
        // On an error, files may still be on their way.
        match &outcome {
            Ok(_) => journal.finish()?,
            Err(_) => journal.write()?,
        }
        let results = receive::results(&offer, &journal, &take);
        let mut report = ReceiveReport::new(&peer, &offer, &results);
        report.path = path;
        match outcome {
            Ok(outcome) => (report.cancelled, report.error) = (outcome.cancelled, outcome.lost),
            Err(error) => report.error = Some(error),
        }
        if report.error.is_none() {
            let destination = Some(&*destination);
            let told = receive::tell(&self.conn, &mut self.control, &offer, results, destination);
            report.error = told.await.err();
        }
        if report.arrived() {
            finished()?;
        }
        Ok(report)
    }

    async fn decline(&mut self, offer: &Offer, reason: DeclineReason) -> Result<(), Error> {
        let decline = Message::Decline {
            transfer_id: Some(offer.transfer_id.clone()),
            reason: reason.over_v1(),
        };
        self.control.say(&decline).await?;
        self.control.finish();
        // Gone before the sender read it, it would only see a lost connection.
        let _ = n0_future::time::timeout(Duration::from_secs(5), self.conn.closed()).await;
        Ok(())
    }

    /// Ends the session.
    pub fn close(self) {
        self.conn.close(0u32.into(), b"");
    }
}

/// Checks an id a person typed before it goes on the wire.
pub fn check_id(id: &str) -> Result<(), Error> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(Error::Invalid("that is not a delivery id".into()))
    }
}

fn digest(hex: &str) -> Option<[u8; 32]> {
    let bytes = data_encoding::HEXLOWER.decode(hex.as_bytes()).ok()?;
    bytes.try_into().ok()
}
