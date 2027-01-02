//! The side that was connected to: greets, and receives what is offered.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use crate::connection::Connection;
use n0_future::boxed::BoxFuture;
use tokio::sync::watch;

use super::client::protocol_error;
use super::frame::data_deadline;
use super::manifest::{Intake, Invalid, Manifest, Pages};
use super::persistent::{Answers, Hub, Persistent};
use super::receive::{self, Run};
use super::route::{CONTROL_PATH, Ours, reached};
use super::session::{Control, alone, broken};
use super::streams::{Reader, Streams};
use super::{
    Auth, Close, Decline, DeliveryCheck, Direction, Hello, ItemKind, ManifestAck, Message,
    Negotiated, Offer, PairBy, PairedPeer, PreviewRequest, Proof, Refused, RefusedReason,
    TextIntent, Trust, capability, grants, meet, pair, preview,
};
use crate::control::{Cancel, Canceller, Error, Events, REPLY_TIMEOUT, follow, unless};
use crate::counted::Counted;
use crate::delivery::{Key, Record, Reservation, Side};
use crate::receive::{Destination, ReceiveReport, Received};
use crate::serve::{Accepted, Host, Incoming, Slot, TURN, find_late_path, revoked};
use crate::state::State;
use crate::token::{Operation, Token};
use crate::wire::{self, DeclineReason, ItemResult, Status};

/// The most offers and checks of one connection that come to nothing. Nobody
/// needs more, and each one can cost a question or a look at the disk.
pub(super) const OFFERS: usize = 64;

pub(super) const FETCHED: &str = "fetched";

/// Serves `conn`, and keeps its slot once the host took an offer from this peer.
pub(crate) async fn serve(
    conn: Connection,
    me: &str,
    host: &dyn Host,
    slot: &Slot,
    nearby: watch::Receiver<bool>,
    route: &Ours,
) -> Result<(), Error> {
    let opened = n0_future::time::timeout(REPLY_TIMEOUT, Control::accept(&conn));
    let mut control = opened.await.map_err(|_| Error::Timeout)??;
    let mut serving = Serving {
        conn: &conn,
        control: &mut control,
        streams: Streams::Alone(Reader::new(&conn)),
        me,
        host,
        slot,
        number: None,
        nearby,
        route,
        fetching: false,
        initiator: false,
        wanted: None,
    };
    let served = match serving.begin().await {
        Ok(Some((negotiated, first))) => {
            let (number, nearby) = (serving.number.take(), serving.nearby.clone());
            let mut hub = Hub::new(conn, me.into(), negotiated, route.clone(), false);
            (hub.number, hub.slot) = (number, slot.share());
            hub.applies = host.metadata();
            if host.keeps(&hub.negotiated.peer().to_string()) {
                hub.slot.keep();
            }
            hub.trusting(host.state())
                .map_err(|error| super::client::close(&hub.conn, error))?;
            let hub = Arc::new(hub);
            host.connected(Persistent::of(&hub));
            let side = Answers {
                host: Some(host),
                nearby,
            };
            return hub.run(control, side, first).await;
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    if served.as_ref().is_err_and(broken) {
        protocol_error(&conn);
    } else {
        control.finish();
        // The last message must arrive before the connection goes.
        let _ = n0_future::time::timeout(Duration::from_secs(5), conn.closed()).await;
        conn.close(Close::Done.into(), b"");
    }
    served
}

pub(super) struct Serving<'a> {
    pub(super) conn: &'a Connection,
    pub(super) control: &'a mut Control,
    pub(super) streams: Streams,
    /// This endpoint's own id, which token proofs bind.
    pub(super) me: &'a str,
    pub(super) host: &'a dyn Host,
    pub(super) slot: &'a Slot,
    /// What the people may compare, once this peer proved that it knows the
    /// host's code (§11.2).
    pub(super) number: Option<String>,
    /// Whether a local path was found yet.
    pub(super) nearby: watch::Receiver<bool>,
    pub(super) route: &'a Ours,
    /// This side asked for what is offered (§6.9): its own person started it,
    /// and hears how it ended also when nothing was left to take.
    pub(super) fetching: bool,
    /// Whether this side connected, which a proof covers (§8.3).
    pub(super) initiator: bool,
    /// Of a fetch, the items to see previews of before the host is asked
    /// (§11.5).
    pub(super) wanted: Option<&'a preview::Wanted>,
}

/// What comes after the `hello`s.
enum First {
    /// Nothing that was looked at yet.
    Open,
    /// A message on control stream 0.
    Message(Box<Message>),
    /// A control stream of its own.
    Stream(Box<Control>),
    /// The session is over.
    Over,
}

/// The id of the operation that `message` starts.
pub(super) fn opens(message: &Message) -> Result<&str, Error> {
    match message {
        // Of one in pages the first page starts it (§6.5).
        Message::Offer(offer) if offer.page_index.unwrap_or(0) == 0 => Ok(&offer.transfer_id),
        Message::Fetch(fetch) => Ok(&fetch.transfer_id),
        _ => Err(Error::Unexpected),
    }
}

/// Tells the sender of a delivery what became of it (§9.5). Any peer may ask,
/// and hears only of what it sent itself.
pub(super) async fn status(
    control: &mut Control,
    state: &Arc<State>,
    check: &DeliveryCheck,
    negotiated: &Negotiated,
) -> Result<(), Error> {
    let peer = negotiated.peer().to_string();
    let key = Key::new(Side::Receiver, &peer, &check.delivery_id);
    state.recover_one(&key).await;
    for page in state.delivery_status(&peer, &check.delivery_id, negotiated.limits())? {
        control.say(&page).await?;
    }
    Ok(())
}

/// What became of an offer, or of a `fetch`.
pub(super) enum Handled {
    Declined(DeclineReason),
    /// The other peer took nothing of a share.
    Refused,
    /// Run to its end, or withdrawn: the session is over.
    Over,
    /// The sender is gone, before it had an answer.
    Lost,
}

/// What became of an offer that comes in pages.
enum Listed {
    Whole(Box<Offer>),
    Ended(Handled),
}

pub(super) enum Asked<T> {
    Yes(T),
    No(DeclineReason),
    Withdrawn,
    Lost,
}

/// Announce acceptance and keep the use only once the delivery is on disk.
pub(super) type ConfirmGrant =
    Box<dyn FnOnce(&dyn Host) -> (Arc<grants::Covered>, Accepted) + Send>;

/// What of an offer an earlier attempt brought.
#[derive(Default)]
pub(super) struct Here {
    /// Known to be the same as what is offered, with their results.
    settled: HashMap<String, ItemResult>,
    /// Saved, with the digest. Size and time don't show that the sender's
    /// file is still the same (§9.4).
    prove: Vec<(wire::Item, String)>,
    proved_ids: HashSet<String>,
}

impl Here {
    /// `None` when the sender has no way to show that an item is the same.
    fn of(known: &Record, offer: &Offer) -> Option<Self> {
        let mut here = Self::default();
        for item in &offer.items {
            let result = known.result(&item.id).filter(|r| r.arrived());
            let Some(result) = result else {
                if known.dropped(&item.id) {
                    let result = ItemResult::new(&item.id, Status::Cancelled);
                    here.settled.insert(item.id.clone(), result);
                }
                continue;
            };
            let digest = known.digest(&item.id);
            let content = item.kind == ItemKind::File && item.size != Some(0);
            // One that differs is no match (`Record::matches`).
            let same = digest.is_some() && item.kind == ItemKind::File && item.blake3.is_some();
            if !content || same {
                here.settled.insert(item.id.clone(), result.clone());
            } else {
                let digest = digest.filter(|_| item.seekable())?;
                here.proved_ids.insert(item.id.clone());
                here.prove.push((wire::Item::from(item), digest.to_owned()));
            }
        }
        Some(here)
    }

    fn has(&self, id: &str) -> bool {
        self.settled.contains_key(id) || self.proved_ids.contains(id)
    }

    /// Every offered item's result: this attempt's, an earlier one's, or
    /// "skipped" for one left out on purpose.
    fn results(&self, offer: &Offer, mut now: HashMap<String, ItemResult>) -> Vec<ItemResult> {
        let of = |item: &super::Item| {
            let known = now.remove(&item.id);
            let known = known.or_else(|| self.settled.get(&item.id).cloned());
            known.unwrap_or_else(|| ItemResult::new(&item.id, Status::Skipped))
        };
        offer.items.iter().map(of).collect()
    }
}

/// What let an offer or a `fetch` in. A token and a pairing are granted, and taken back, each
/// by itself (§11.3).
#[derive(Clone, Copy)]
pub(crate) struct Ways<'a> {
    pub(crate) token: Option<&'a Token>,
    pub(crate) paired: Option<&'a PairedPeer>,
}

impl Ways<'_> {
    /// Resolves once the token is revoked or the peer unpaired. Either one stops
    /// what runs, also if the other still stands: that lets in the next offer,
    /// and not this one.
    pub(crate) async fn over(self, state: &State) -> DeclineReason {
        let token = self.token.map(Token::id);
        tokio::select! {
            () = revoked(state, token.as_deref()) => DeclineReason::TokenInvalid,
            () = state.unpaired(self.paired) => DeclineReason::Unauthorized,
        }
    }

    /// What [`over`](Self::over) would say now. That one looks once a second, and
    /// a yes may come in between.
    pub(crate) fn withdrawn(self, state: &State) -> Result<Option<DeclineReason>, Error> {
        if let Some(token) = self.token
            && state.token(&token.id())?.is_none()
        {
            return Ok(Some(DeclineReason::TokenInvalid));
        }
        let paired = self.paired.map(|paired| state.still_paired(paired));
        let unpaired = paired.transpose()? == Some(false);
        Ok(unpaired.then_some(DeclineReason::Unauthorized))
    }
}

/// The item fields of experiments that this offer may use (§11.4, §11.10).
#[derive(Clone, Copy)]
pub(super) struct Applies {
    pub(super) exec: bool,
    pub(super) text_intent: bool,
}

/// Converts the selected items of `offer` into the shared wire form once.
pub(super) fn wire_items(
    items: &[super::Item],
    indices: &[usize],
    applies: Applies,
) -> Vec<wire::Item> {
    let mut out = Vec::with_capacity(indices.len());
    for &idx in indices {
        let item = &items[idx];
        let mut taken = wire::Item::from(item);
        taken.exec = applies.exec && item.exec == Some(true);
        let known = item.text_intent.filter(|i| *i != TextIntent::Unknown);
        taken.text_intent = known.filter(|_| applies.text_intent);
        out.push(taken);
    }
    out
}

/// What the person says to one file counts for its copies at holders too (§11.11).
#[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
fn note_answer(state: &State, sender: &str, offer: &Offer, yes: bool) -> crate::state::Result<()> {
    let [item] = offer.items.as_slice() else {
        return Ok(());
    };
    if item.bytes().is_none() {
        return Ok(());
    }
    let (item, now) = (wire::Item::from(item), crate::now_ms());
    // Without the lock, as another process may have it for long and an ordinary
    // offer has nothing to write here.
    let writes = match yes {
        true => state.has_refused(sender, offer.delivery(), &item, now)?,
        false => state.holder_choice(sender)?.is_some(),
    };
    if !writes {
        return Ok(());
    }
    let _peers = state.alone()?;
    state.note_answer(sender, offer.delivery(), &item, yes, now)
}

/// How the items of `offer` ended, for the app.
fn report(peer: String, offer: &Offer, results: &[ItemResult]) -> ReceiveReport {
    let items = offer.items.iter().zip(results);
    let items = items.map(|(item, result)| Received {
        path: Some(item.path.clone()),
        result: result.clone(),
    });
    ReceiveReport {
        peer,
        transfer_id: offer.transfer_id.clone(),
        delivery_id: offer.delivery().to_owned(),
        items: items.collect(),
        cancelled: false,
        error: None,
        path: None,
        executables: 0,
        exec_dropped: 0,
    }
}

impl Serving<'_> {
    /// Greets, and runs a session that carries one transfer to its end. `Some`:
    /// a persistent one starts, and this may be its first control stream.
    async fn begin(&mut self) -> Result<Option<(Negotiated, Option<Control>)>, Error> {
        let Some(negotiated) = self.greet().await? else {
            return Ok(None);
        };
        if !negotiated.has(capability::MULTI_TRANSFER) {
            return alone(self.conn, self.single(&negotiated))
                .await
                .map(|()| None);
        }
        Ok(match self.first(&negotiated).await? {
            First::Open => Some((negotiated, None)),
            First::Stream(control) => Some((negotiated, Some(*control))),
            First::Over => None,
            // Stream 0 only says how long the session lasts (§4.2, rule 1).
            First::Message(_) => return Err(Error::Unexpected),
        })
    }

    async fn greet(&mut self) -> Result<Option<Negotiated>, Error> {
        let theirs = match self.control.reply().await? {
            Message::Probe => return self.probe().await.map(|()| None),
            Message::Hello(hello) => hello,
            _ => return Err(Error::Unexpected),
        };
        if !self.route.honours(&theirs) {
            let declined = self.decline(None, DeclineReason::RoutePolicy).await;
            return declined.map(|()| None);
        }
        // Without labels: who wants them sends a `probe` (§4.1).
        let mut ours = Hello::ours(None);
        if !self.host.keeps_parts() {
            ours = ours.without_storage();
        }
        if self.host.short_code() {
            ours.capabilities.push(capability::X_SHORT_CODE.into());
        }
        let peer = self.conn.remote_id().to_string();
        if self.host.pairing_for(&peer).is_some() {
            ours.capabilities.push(capability::X_PAKE_PAIR.into());
        }
        if self.host.previews() {
            ours.capabilities.push(capability::X_PREVIEW.into());
        }
        let apps = self.host.experiments().into_iter();
        ours.capabilities
            .extend(apps.filter(|name| capability::may_list(name)));
        let metadata = [
            capability::X_EXEC_MODE,
            capability::X_SYMLINK,
            capability::X_TEXT_INTENT,
        ];
        let turned_on = self.host.metadata().into_iter();
        let turned_on = turned_on.filter(|name| metadata.contains(name));
        ours.capabilities.extend(turned_on.map(str::to_owned));
        ours.route_policy = self.route.policy;
        if self.route.compress {
            ours.capabilities.push(capability::X_COMPRESS_ZSTD.into());
        }
        if self.route.small_batch {
            ours.capabilities.push(capability::X_SMALL_BATCH.into());
        }
        let negotiated = Negotiated::new(self.conn.remote_id(), ours.clone(), theirs);
        let routes = negotiated.routes();
        let control_on = |path| routes.control_on(path);
        if !reached(self.conn, self.route, CONTROL_PATH, control_on).await {
            let declined = self.decline(None, DeclineReason::RoutePolicy).await;
            return declined.map(|()| None);
        }
        self.control.say(&Message::Hello(ours)).await?;
        self.control.greeted(&negotiated);
        Ok(Some(negotiated))
    }

    /// Runs the experiments of §11. Only the first thing after the `hello`s may
    /// start one, and once.
    async fn first(&mut self, negotiated: &Negotiated) -> Result<First, Error> {
        let may_pair = negotiated.has(capability::X_PAKE_PAIR);
        if !may_pair && !negotiated.has(capability::X_SHORT_CODE) {
            return Ok(First::Open);
        }
        let several = negotiated.has(capability::MULTI_TRANSFER);
        let questions = self.slot.questions();
        // Only a session of one transfer may start with an `offer` here (§3.1).
        let hearing = async {
            match several {
                true => self.control.reply_short().await,
                false => self.control.reply().await,
            }
        };
        let heard = tokio::select! {
            biased;
            heard = hearing => heard,
            opened = self.conn.accept_bi(), if several => {
                let (send, recv) = opened.map_err(Error::connection)?;
                return Ok(First::Stream(Control::new(send, recv).into()));
            }
        };
        match heard {
            Ok(Message::PakeShare(share)) => {
                let state = self.host.state();
                let met = meet::answer(negotiated, self.me, self.control, state, &share);
                let Some((extension, number)) = met.await? else {
                    self.decline(None, DeclineReason::Unauthorized).await?;
                    return Ok(First::Over);
                };
                self.slot.keep();
                if extension == capability::X_PAKE_PAIR {
                    let (host, number) = (self.host, Some(number));
                    let route = self.route;
                    pair::answer(
                        self.conn,
                        self.control,
                        host,
                        questions,
                        route,
                        number,
                        None,
                    )
                    .await?;
                    return Ok(First::Over);
                }
                self.number = Some(number);
                Ok(First::Open)
            }
            Ok(Message::Pair(theirs)) if may_pair => {
                // Where a code is asked for, nobody gets around it.
                let peer = self.conn.remote_id().to_string();
                if self.host.pairing_for(&peer) == Some(PairBy::Qr) {
                    let challenge = negotiated.ours().challenge.as_deref().unwrap_or("");
                    let (host, theirs) = (self.host, Some((theirs, challenge, self.me)));
                    let route = self.route;
                    pair::answer(
                        self.conn,
                        self.control,
                        host,
                        questions,
                        route,
                        None,
                        theirs,
                    )
                    .await?;
                } else {
                    self.decline(None, DeclineReason::Unauthorized).await?;
                }
                Ok(First::Over)
            }
            Ok(message) => Ok(First::Message(message.into())),
            // It said all it had to, or fell silent.
            Err(Error::Connection(_) | Error::Timeout) => Ok(First::Over),
            Err(error) => Err(error),
        }
    }

    /// A session that carries one transfer, on control stream 0 (§4.2).
    async fn single(&mut self, negotiated: &Negotiated) -> Result<(), Error> {
        let mut first = match self.first(negotiated).await? {
            First::Message(message) => Some(*message),
            First::Open => None,
            First::Over | First::Stream(_) => return Ok(()),
        };
        let mut seen = HashSet::new();
        let mut last = None;
        let mut last_paged = None;
        let mut checks = 0;
        while seen.len() + checks < OFFERS {
            let heard = match first.take() {
                Some(message) => Ok(message),
                None => self.control.reply().await,
            };
            let message = match heard {
                Ok(Message::DeliveryCheck(check)) => {
                    checks += 1;
                    status(self.control, self.host.state(), &check, negotiated).await?;
                    continue;
                }
                Ok(Message::Cancel(c)) if Some(&c.transfer_id) == last.as_ref() => continue,
                // Late word on what was just declined (§6.2).
                Ok(Message::Progress(p)) if Some(&p.transfer_id) == last.as_ref() => continue,
                // Pipelined pages that crossed a decline (§6.5).
                Ok(Message::Offer(o))
                    if o.page_index.unwrap_or(0) > 0
                        && Some(&o.transfer_id) == last_paged.as_ref() =>
                {
                    continue;
                }
                Ok(message) => message,
                // It said all it had to, or fell silent.
                Err(Error::Connection(_) | Error::Timeout) => return Ok(()),
                Err(error) => return Err(error),
            };
            let is_paged = matches!(&message, Message::Offer(o) if o.manifest.is_some());
            let id = opens(&message)?.to_owned();
            if !seen.insert(id.clone()) {
                return Err(Error::Unexpected);
            }
            let invited = matches!(message, Message::Offer(_));
            let handled = self.handle(message, negotiated).await?;
            if invited {
                // A spoken code lets in one offer, also one that is declined (§11.2).
                self.number = None;
            }
            match handled {
                Handled::Over | Handled::Lost => return Ok(()),
                Handled::Declined(reason) => {
                    self.decline(Some(id.clone()), reason).await?;
                    last = Some(id.clone());
                    last_paged = is_paged.then_some(id);
                }
                Handled::Refused => {
                    last = Some(id);
                    last_paged = None;
                }
            }
        }
        Ok(())
    }

    /// Runs the operation that `message` starts, whose id is new.
    pub(super) async fn handle(
        &mut self,
        message: Message,
        negotiated: &Negotiated,
    ) -> Result<Handled, Error> {
        match message {
            Message::Fetch(fetch) => {
                // A spoken code invites an offer, and no `fetch` (§11.2).
                let number = self.number.take();
                let handled = Box::pin(self.fetch(&fetch, negotiated)).await;
                self.number = number;
                handled
            }
            Message::Offer(offer) => {
                // Of one in pages the proof comes with the first (§6.5).
                let (auth, id) = (offer.auth.as_ref(), &offer.transfer_id);
                match self.prove(auth, Operation::Offer, id, negotiated) {
                    Err(reason) => Ok(Handled::Declined(reason)),
                    Ok(token) => {
                        // Before its items are looked at (§6.4). Once more later, as it may
                        // be unpaired meanwhile.
                        let peer = negotiated.peer().to_string();
                        if let Err(reason) = self.trust(&peer, token.as_ref())? {
                            return Ok(Handled::Declined(reason));
                        }
                        self.offered(offer, negotiated, token).await
                    }
                }
            }
            _ => Err(Error::Unexpected),
        }
    }

    /// Whether a stranger is on this network (§9.1).
    async fn is_near(&mut self) -> bool {
        let conn = self.conn;
        find_late_path(&mut self.nearby, || !conn.paths().is_empty(), conn.closed()).await
    }

    async fn probe(&mut self) -> Result<(), Error> {
        let peer = self.conn.remote_id().to_string();
        // One that was unpaired is kept out, also where a stranger is not.
        let trusted = self.host.state().peer(&peer)?;
        // A paired one is shown the host from anywhere (§9.1).
        let nearby = match trusted.as_ref().is_some_and(|p| p.trust == Trust::Paired) {
            true => *self.nearby.borrow(),
            false => self.is_near().await,
        };
        let shown = match trusted.is_some_and(|p| p.trust == Trust::Revoked) {
            true => None,
            false => self.host.profile(&peer, nearby),
        };
        let answer = match shown {
            Some(profile) => Message::Profile(Hello::ours(Some(&profile)).into()),
            None => Message::Refused(Refused {
                reason: RefusedReason::NotDiscoverable,
            }),
        };
        self.control.say(&answer).await
    }

    pub(super) async fn decline(
        &mut self,
        id: Option<String>,
        reason: DeclineReason,
    ) -> Result<(), Error> {
        let decline = Decline {
            transfer_id: id,
            reason,
        };
        self.control.say(&Message::Decline(decline)).await
    }

    /// Receives what an `offer` holds that proved `token`, or a `fetch` did.
    pub(super) async fn offered(
        &mut self,
        offer: Offer,
        negotiated: &Negotiated,
        token: Option<Token>,
    ) -> Result<Handled, Error> {
        if offer.hold_id.is_some() {
            // Only the persistent session that took the reservation can route it.
            return Ok(Handled::Declined(DeclineReason::Unauthorized));
        }
        if offer.manifest.is_some() {
            return self.pages(offer, negotiated, token).await;
        }
        self.offer(&offer, negotiated, token).await
    }

    /// How far this device trusts `peer`. `Err`: its person unpaired it, and
    /// nothing else lets it in (§11.3).
    pub(super) fn trust(
        &self,
        peer: &str,
        token: Option<&Token>,
    ) -> Result<Result<Option<PairedPeer>, DeclineReason>, Error> {
        let known = self.host.state().peer(peer)?;
        let revoked = |p: &PairedPeer| p.trust == Trust::Revoked;
        // No unpairing takes a token back: that is revoked by itself.
        let unpaired = known.as_ref().is_some_and(revoked);
        if unpaired && token.is_none() && self.number.is_none() && !self.fetching {
            return Ok(Err(DeclineReason::Unauthorized));
        }
        Ok(Ok(known.filter(|p| !revoked(p))))
    }

    /// Whether nothing lets the peer in but a person's answer. What this side
    /// asked for itself is no stranger's either.
    pub(super) fn stranger(&self, ways: Ways<'_>) -> bool {
        !self.fetching && self.number.is_none() && ways.token.is_none() && ways.paired.is_none()
    }

    /// Why `token` is no good any more: it may have gone, or run out, while
    /// something was waited for.
    pub(super) fn gone(
        &self,
        token: Option<&Token>,
        peer: &str,
        operation: Operation,
    ) -> Result<Option<DeclineReason>, Error> {
        let Some(token) = token else {
            return Ok(None);
        };
        let state = self.host.state();
        if state.token(&token.id())?.is_none() {
            return Ok(Some(DeclineReason::TokenInvalid));
        }
        Ok(state.admit_holder(token.clone(), peer, operation).err())
    }

    /// Takes an offer in pages (§6.5), which starts with `first` and proved
    /// `token`.
    async fn pages(
        &mut self,
        first: Offer,
        negotiated: &Negotiated,
        token: Option<Token>,
    ) -> Result<Handled, Error> {
        let Some(manifest) = first.manifest.clone() else {
            return Err(Error::Unexpected);
        };
        if manifest.over_a_cap(negotiated.limits()) {
            return Ok(Handled::Declined(DeclineReason::TooLarge));
        }
        let state = self.host.state().clone();
        // It could not be taken in the end, so nothing of it is kept.
        let peer = negotiated.peer().to_string();
        let paired = match self.trust(&peer, token.as_ref())? {
            Ok(paired) => paired,
            Err(reason) => return Ok(Handled::Declined(reason)),
        };
        // As for the questions: one whose offer was taken before is no stranger.
        let before = state.record(&Key::new(Side::Receiver, &peer, first.delivery()))?;
        let ways = Ways {
            token: token.as_ref(),
            paired: paired.as_ref(),
        };
        let stranger = before.is_none() && self.stranger(ways);
        if !stranger {
            // Strangers can't push it out between two pages.
            self.slot.keep();
        }
        if stranger && !self.host.allow_paged_stranger(self.is_near().await) {
            return Ok(Handled::Declined(DeclineReason::Unauthorized));
        }
        let place = stranger.then(|| state.manifests_of_strangers.try_acquire());
        let Ok(_place) = place.transpose() else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let Ok(_room) = state.manifests.clone().try_acquire_owned() else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        // An attempt that broke off, and did not notice, may still write.
        let name = Pages::name(&peer, &first, &manifest);
        let Some(_turn) = state
            .attempt(&Key::pages(&name), TURN, Some(self.conn))
            .await
        else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let (mut pages, mut intake) = Pages::open(&state, &name, &manifest)?;
        if stranger && let Err(reason) = pages.of_a_stranger() {
            pages.forget();
            return Ok(Handled::Declined(reason));
        }
        let handled = match self.list(first, &manifest, &mut pages, &mut intake).await {
            Ok(Listed::Whole(offer)) => self.offer(&offer, negotiated, token).await,
            Ok(Listed::Ended(handled)) => Ok(handled),
            Err(error) => Err(error),
        };
        // Once it has an answer, nobody comes back for it.
        if stranger || !matches!(handled, Ok(Handled::Lost)) {
            pages.forget();
        }
        handled
    }

    /// Checks and keeps page after page, until every rule of the whole offer
    /// was checked too.
    async fn list(
        &mut self,
        first: Offer,
        manifest: &Manifest,
        pages: &mut Pages,
        intake: &mut Intake,
    ) -> Result<Listed, Error> {
        let declined = |reason| Ok(Listed::Ended(Handled::Declined(reason)));
        let mut offer = Offer::new(first.transfer_id.clone(), first.delivery_id.clone(), vec![]);
        offer.manifest = Some(manifest.clone());
        let mut page = first;
        loop {
            let held = intake.held;
            let Ok(new) = intake.page(&page) else {
                return declined(DeclineReason::ManifestInvalid);
            };
            if let Err(reason) = pages.add(held, new) {
                return declined(reason);
            }
            let whole = intake.whole();
            let page_index = page.page_index.unwrap_or(0);
            if whole {
                if intake.finish() == Err(Invalid) {
                    return declined(DeclineReason::ManifestInvalid);
                }
                page.items = Vec::new();
                offer.items = pages.items(manifest.total_items)?;
                if offer.contradicts_itself() {
                    return declined(DeclineReason::ManifestInvalid);
                }
            }
            let ack = ManifestAck {
                transfer_id: offer.transfer_id.clone(),
                page_index,
                next_item: intake.held,
            };
            if self.control.say(&Message::ManifestAck(ack)).await.is_err() {
                return Ok(Listed::Ended(Handled::Lost));
            }
            if whole {
                return Ok(Listed::Whole(Box::new(offer)));
            }
            page = loop {
                let heard = n0_future::time::timeout(data_deadline(), self.control.hear());
                match heard.await.unwrap_or(Err(Error::Timeout)) {
                    Ok(Message::Offer(next))
                        if next.transfer_id == offer.transfer_id && next.manifest.is_none() =>
                    {
                        break next;
                    }
                    Ok(Message::Cancel(c))
                        if c.transfer_id == offer.transfer_id && c.item_ids.is_none() =>
                    {
                        return Ok(Listed::Ended(Handled::Over));
                    }
                    Ok(Message::Progress(p)) if p.transfer_id == offer.transfer_id => {}
                    Ok(_) => return Err(Error::Unexpected),
                    Err(error) if broken(&error) => return Err(error),
                    Err(_) => return Ok(Listed::Ended(Handled::Lost)),
                }
            };
        }
    }

    /// Receives what `offer` holds, which proved `token`.
    async fn offer(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        token: Option<Token>,
    ) -> Result<Handled, Error> {
        let limits = negotiated.limits();
        // Of one in pages this is known already.
        if offer.manifest.is_none() && offer.contradicts_itself() {
            return Ok(Handled::Declined(DeclineReason::ManifestInvalid));
        }
        if offer.over_a_cap(limits) {
            return Ok(Handled::Declined(DeclineReason::TooLarge));
        }
        // Negotiated, so the person turned it on; listed by the host, which a
        // kept session's opener may not have; and the token allows it (§11.4).
        let listed = self.host.metadata();
        let may = |name: &str| {
            let granted = |t: &Token| t.experiments.iter().any(|e| e == name);
            negotiated.has(name) && listed.contains(&name) && token.as_ref().is_none_or(granted)
        };
        let links = may(capability::X_SYMLINK);
        let applies = Applies {
            exec: may(capability::X_EXEC_MODE),
            text_intent: may(capability::X_TEXT_INTENT),
        };
        let mut take_idx: Vec<usize> = offer
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.acceptable(limits))
            .filter(|(_, item)| links || item.kind != ItemKind::Symlink)
            .map(|(idx, _)| idx)
            .collect();
        if take_idx.is_empty() {
            return Ok(Handled::Declined(DeclineReason::Unsupported));
        }
        // Nobody is asked about files that have no way to come (§5.2).
        let routes = negotiated.routes();
        let payload_on = |path| routes.payload_on(path);
        if !reached(self.conn, self.route, CONTROL_PATH, payload_on).await {
            return Ok(Handled::Declined(DeclineReason::RoutePolicy));
        }
        let peer = negotiated.peer().to_string();
        // One attempt at a delivery runs at a time (§9.4).
        let state = self.host.state().clone();
        let paired = match self.trust(&peer, token.as_ref())? {
            Ok(paired) => paired,
            Err(reason) => return Ok(Handled::Declined(reason)),
        };
        let ways = Ways {
            token: token.as_ref(),
            paired: paired.as_ref(),
        };
        if paired.is_some() {
            // Strangers can't push it out.
            self.slot.keep();
        }
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let Some(_turn) = state.attempt(&key, TURN, Some(self.conn)).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        if let Some(reason) = self.gone(token.as_ref(), &peer, Operation::Offer)? {
            return Ok(Handled::Declined(reason));
        }
        let reserved = token.as_ref().map(|t| {
            if t.max_uses.is_none() && t.max_total_bytes.is_none() {
                state.reserve(t, &key, &[])
            } else {
                let wire = wire_items(&offer.items, &take_idx, applies);
                state.reserve(t, &key, &wire)
            }
        });
        let mut reserved = match reserved.transpose() {
            Ok(reserved) => reserved,
            Err(reason) => return Ok(Handled::Declined(reason)),
        };
        // What was fetched is elsewhere than what the other peer sent by itself.
        let fetched = self.fetching.then(|| FETCHED.to_owned());
        let scope = token.as_ref().map(|t| t.grant.digest()).or(fetched);
        let known = state.record(&key)?;
        let other = |k: &Record| {
            if k.scope != scope || !k.is_of(offer.snapshot(), offer.items.len()) {
                return true;
            }
            !offer.items.iter().all(|item| {
                let plain = wire::Item::from(item);
                k.matches(std::iter::once(&plain))
            })
        };
        if known.as_ref().is_some_and(other) {
            return Ok(Handled::Declined(DeclineReason::DeliveryConflict));
        }
        let here = match &known {
            Some(known) => Here::of(known, offer),
            None => Some(Here::default()),
        };
        let Some(here) = here else {
            return Ok(Handled::Declined(DeclineReason::DeliveryConflict));
        };
        if known.is_some() {
            // Its offer was taken before, so no stranger pushes it out, also
            // while the person is asked about the rest.
            self.slot.keep();
        }
        take_idx.retain(|&idx| !here.has(&offer.items[idx].id));
        if take_idx.is_empty() && here.prove.is_empty() {
            let results = here.results(offer, HashMap::new());
            if self.fetching {
                self.host.received(report(peer, offer, &results));
            }
            receive::tell(self.conn, self.control, offer, limits, &results).await?;
            return Ok(Handled::Over);
        }
        // Nobody is asked about a proof: it brings nothing (§9.4).
        let (accepted, confirm, take) = if take_idx.is_empty() {
            (None, None, Vec::new())
        } else {
            // Only a stranger may be refused for being elsewhere (§9.1). One holds
            // no place while that is looked up.
            let nearby = match self.stranger(ways) {
                true => self.is_near().await,
                false => *self.nearby.borrow(),
            };
            // One whose offer was taken before is no stranger.
            let stranger = known.is_none() && self.stranger(ways);
            let question = match self.slot.questions().ask(stranger) {
                Ok(question) => question,
                Err(reason) => return Ok(Handled::Declined(reason)),
            };
            // Boxed, as `unless` says: most offers have no grant.
            let granted = {
                let known = known.as_ref();
                let looking =
                    self.granted(offer, negotiated, ways, known, &take_idx, applies, &here);
                match Box::pin(looking).await? {
                    Asked::Yes(granted) => granted,
                    Asked::No(reason) => return Ok(Handled::Declined(reason)),
                    Asked::Withdrawn => return Ok(Handled::Over),
                    Asked::Lost => return Ok(Handled::Lost),
                }
            };
            let answer = match granted {
                grants::Granted::Cover(yes, take) => (None, Some(yes), take),
                grants::Granted::Ask(why) => {
                    let taking = self.take(
                        offer,
                        negotiated,
                        ways,
                        nearby,
                        &mut take_idx,
                        applies,
                        &here,
                        why,
                    );
                    match taking.await? {
                        Asked::Yes((accepted, take)) => (Some(accepted), None, take),
                        Asked::No(reason) => {
                            // Without the note, a copy at a holder is a question again.
                            #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
                            if reason == DeclineReason::UserDeclined && !self.fetching {
                                let _ = note_answer(&state, &peer, offer, false);
                            }
                            return Ok(Handled::Declined(reason));
                        }
                        Asked::Withdrawn => return Ok(Handled::Over),
                        Asked::Lost => return Ok(Handled::Lost),
                    }
                }
            };
            drop(question);
            answer
        };
        drop(take_idx);
        #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
        if !self.fetching && !take.is_empty() {
            note_answer(&state, &peer, offer, true)?;
        }
        // On disk before `accept` leaves, so that after a crash a retry matches
        // and the use stays spent (§8.4, §9.3).
        let snapshot = offer.snapshot().map(str::to_owned);
        // Who said yes stays with the delivery: a person's yes ends the grant's.
        let by_grant = (!take.is_empty()).then_some(confirm.is_some());
        let about = (scope, snapshot);
        let mut journal = if take.len() == offer.items.len() {
            state.journal_of(&key, &peer, offer.delivery(), &take, about, by_grant)?
        } else {
            let offered: Vec<wire::Item> = offer.items.iter().map(wire::Item::from).collect();
            state.journal_of(&key, &peer, offer.delivery(), &offered, about, by_grant)?
        };
        if let Some(reserved) = &mut reserved {
            reserved.spend(&take)?;
        }
        let (covered, accepted) = match confirm {
            Some(confirm) => {
                let (by, yes) = confirm(self.host);
                (Some(by), Some(yes))
            }
            None => (None, accepted),
        };
        let counted = accepted.as_ref().map(|accepted| Counted {
            inner: &*accepted.destination,
            allowance: reserved.as_ref().and_then(Reservation::allowance),
        });
        self.slot.keep();
        let (cancel, events) = match &accepted {
            Some(accepted) => (accepted.cancel.clone(), accepted.events.clone()),
            None => (Cancel::never(), Events::default()),
        };
        let canceller = Canceller::default();
        let told = events.clone();
        let running = Run {
            conn: self.conn,
            negotiated,
            ours: self.route,
            control: self.control,
            streams: &mut self.streams,
            offer,
            limits: *limits,
            take: &take,
            prove: &here.prove,
            destination: counted.as_ref().map(|c| c as &dyn Destination),
            journal: &mut journal,
            resume: known.is_some(),
            local: covered.as_deref().is_some_and(grants::Covered::local_only),
            cancel: canceller.token(),
            events,
        }
        .go();
        let running = Box::pin(follow(self.conn, &told, running));
        let over = async {
            tokio::select! {
                _ = ways.over(&state) => {}
                () = grants::over(&state, covered.as_ref()) => {}
            }
        };
        let (outcome, path) = unless(&cancel, over, &canceller, running).await;
        drop(take);
        let marked = offer.items.iter().filter(|item| {
            // One that is only proved came in an earlier attempt.
            item.exec == Some(true)
                && !here.proved_ids.contains(&item.id)
                && outcome
                    .results
                    .get(&item.id)
                    .is_some_and(ItemResult::arrived)
        });
        let marked = marked.count();
        let (executables, exec_dropped) = match applies.exec {
            true => (marked, 0),
            false => (0, marked),
        };
        // Saved, remembered, then told (§9.3).
        let results = here.results(offer, outcome.results);
        let written = journal.close(&results);
        // It runs no more, though the sender may take its time to hang up.
        drop(covered);
        let lost = outcome.lost.or(written.err().map(Error::from));
        if accepted.is_some() || self.fetching {
            self.host.received(ReceiveReport {
                cancelled: outcome.cancelled,
                error: lost.clone(),
                path,
                executables,
                exec_dropped,
                ..report(peer, offer, &results)
            });
        }
        if let Some(error) = lost {
            return Err(error);
        }
        receive::tell(self.conn, self.control, offer, limits, &results).await?;
        Ok(Handled::Over)
    }

    /// The previews that the app wants of `take`, before it is asked, where
    /// both peers have `x-preview` (§11.5). `Err`: the sender took its offer
    /// back meanwhile, or the connection went.
    async fn previews(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        take: &[wire::Item],
    ) -> Result<Result<Vec<(String, preview::Shown)>, Asked<Accepted>>, Error> {
        let mut seen = Vec::new();
        let wanted = self
            .wanted
            .filter(|_| negotiated.has(capability::X_PREVIEW));
        let Some(wanted) = wanted else {
            return Ok(Ok(seen));
        };
        let mut ids = (wanted.0)(take);
        let mut once = HashSet::new();
        ids.retain(|id| wire::valid_id(id) && once.insert(id.clone()));
        let tid = &offer.transfer_id;
        for ids in ids.chunks(preview::MAX_ITEMS) {
            let request = PreviewRequest {
                transfer_id: tid.clone(),
                items: ids.to_vec(),
            };
            self.control.say(&Message::PreviewRequest(request)).await?;
            for id in ids {
                let answer = loop {
                    let heard = n0_future::time::timeout(data_deadline(), self.control.hear());
                    match heard.await.unwrap_or(Err(Error::Timeout)) {
                        Ok(Message::PreviewData(d))
                            if d.transfer_id == *tid && d.item_id == *id =>
                        {
                            break d;
                        }
                        Ok(Message::Progress(p)) if p.transfer_id == *tid => {}
                        Ok(Message::Cancel(c)) if c.transfer_id == *tid && c.item_ids.is_none() => {
                            return Ok(Err(Asked::Withdrawn));
                        }
                        Ok(_) => return Err(Error::Unexpected),
                        Err(error) if broken(&error) => return Err(error),
                        Err(_) => return Ok(Err(Asked::Lost)),
                    }
                };
                seen.push((id.clone(), answer.shown()));
            }
        }
        Ok(Ok(seen))
    }

    /// What the app hears of `offer`.
    pub(super) fn incoming(
        &self,
        offer: &Offer,
        negotiated: &Negotiated,
        ways: Ways<'_>,
        items: Vec<wire::Item>,
        here: &Here,
    ) -> Result<Incoming, Error> {
        let peer = negotiated.peer().to_string();
        let name = negotiated.labels().device_name.unwrap_or_default();
        Ok(Incoming {
            key_changed: self.host.state().key_changed(&name, &peer)?,
            paired: ways.paired.cloned(),
            peer,
            sender: negotiated.labels().into(),
            delivery_id: offer.delivery().to_owned(),
            items,
            already_here: here.settled.values().filter(|r| r.arrived()).count() + here.prove.len(),
            token: ways.token.cloned(),
            met_by_code: self.number.clone(),
            conn: self.conn.clone(),
            previews: Vec::new(),
            #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
            not_covered: None,
            nearby: false,
        })
    }

    /// Asks the host about the items in `take_idx`, keeps those it wants, and
    /// has room made for them.
    #[allow(clippy::too_many_arguments)]
    async fn take(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        ways: Ways<'_>,
        nearby: bool,
        take_idx: &mut Vec<usize>,
        applies: Applies,
        here: &Here,
        not_covered: Option<grants::WhyAsked>,
    ) -> Result<Asked<(Accepted, Vec<wire::Item>)>, Error> {
        let items = wire_items(&offer.items, take_idx, applies);
        let previews = match self.previews(offer, negotiated, &items).await? {
            Ok(previews) => previews,
            Err(Asked::No(reason)) => return Ok(Asked::No(reason)),
            Err(Asked::Withdrawn) => return Ok(Asked::Withdrawn),
            Err(Asked::Lost) => return Ok(Asked::Lost),
            Err(Asked::Yes(_)) => return Err(Error::Unexpected),
        };
        let mut incoming = self.incoming(offer, negotiated, ways, items, here)?;
        incoming.previews = previews;
        incoming.nearby = nearby;
        #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
        {
            incoming.not_covered = not_covered;
        }
        #[cfg(not(all(feature = "unstable-receive-grants", not(target_family = "wasm"))))]
        let None = not_covered;
        let asking = self.host.incoming(incoming);
        let accepted = match self.ask(&offer.transfer_id, asking, ways).await? {
            Asked::Yes(accepted) => accepted,
            Asked::No(reason) => return Ok(Asked::No(reason)),
            Asked::Withdrawn => return Ok(Asked::Withdrawn),
            Asked::Lost => return Ok(Asked::Lost),
        };
        if let Some(wanted) = &accepted.items {
            let selected: HashSet<&str> = wanted.iter().map(String::as_str).collect();
            take_idx.retain(|&idx| selected.contains(offer.items[idx].id.as_str()));
        }
        if take_idx.is_empty() {
            return Ok(Asked::No(DeclineReason::UserDeclined));
        }
        let take = wire_items(&offer.items, take_idx, applies);
        if let Err(reason) = accepted.destination.prepare(&take).await {
            self.host.refused(reason);
            return Ok(Asked::No(reason));
        }
        Ok(Asked::Yes((accepted, take)))
    }

    /// The token that `auth` proves for this one operation (§8.3), if there is
    /// one.
    pub(super) fn prove(
        &self,
        auth: Option<&Auth>,
        operation: Operation,
        transfer_id: &str,
        negotiated: &Negotiated,
    ) -> Result<Option<Token>, DeclineReason> {
        let Some(auth) = auth else {
            return Ok(None);
        };
        if !negotiated.has(capability::TOKEN) {
            // Never read as a request without it (§4.3).
            return Err(DeclineReason::TokenInvalid);
        }
        let proof = Proof {
            challenge: negotiated.ours().challenge.as_deref().unwrap_or(""),
            issuer: self.me,
            holder: &negotiated.peer().to_string(),
            direction: match self.initiator {
                true => Direction::AcceptorToInitiator,
                false => Direction::InitiatorToAcceptor,
            },
            operation,
            stream: self.control.number(),
            transfer_id,
        };
        let token = proof.check(auth, self.host.state())?;
        // Strangers can't push out one who waits for a person's answer.
        self.slot.keep();
        Ok(Some(token))
    }

    /// Waits for the host's answer, unless the peer gives up first or a way in
    /// is closed.
    pub(super) async fn ask<T>(
        &mut self,
        transfer_id: &str,
        asking: BoxFuture<Result<T, DeclineReason>>,
        ways: Ways<'_>,
    ) -> Result<Asked<T>, Error> {
        let patience = self.host.answer_within();
        self.wait(transfer_id, asking, ways, patience).await
    }

    /// Waits up to `patience` for what the host does, while the other peer waits
    /// for this side. Dropped once that one leaves, or may not have it any more.
    pub(super) async fn wait<T>(
        &mut self,
        transfer_id: &str,
        mut asking: BoxFuture<Result<T, DeclineReason>>,
        ways: Ways<'_>,
        patience: Duration,
    ) -> Result<Asked<T>, Error> {
        let state = self.host.state().clone();
        let over = ways.over(&state);
        tokio::pin!(over);
        let patience = n0_future::time::sleep(patience);
        tokio::pin!(patience);
        loop {
            tokio::select! {
                biased;
                heard = self.control.hear_short() => match heard {
                    // It is dropped, and nothing is answered (§6.7,
                    // rule 4).
                    Ok(Message::Cancel(c))
                        if c.transfer_id == transfer_id && c.item_ids.is_none() =>
                    {
                        return Ok(Asked::Withdrawn);
                    }
                    Ok(Message::Progress(p)) if p.transfer_id == transfer_id => {}
                    Ok(_) => return Err(Error::Unexpected),
                    Err(error) if broken(&error) => return Err(error),
                    Err(_) => return Ok(Asked::Lost),
                },
                // Nothing was accepted yet, so it fits nothing (§7.1).
                arrived = self.streams.next() => match arrived {
                    Ok(arrived) => arrived.refuse(),
                    Err(error) if broken(&error) => return Err(error),
                    Err(_) => return Ok(Asked::Lost),
                },
                reason = &mut over => return Ok(Asked::No(reason)),
                answer = &mut asking => return Ok(match (answer, ways.withdrawn(&state)?) {
                    (Err(reason), _) | (_, Some(reason)) => Asked::No(reason),
                    (Ok(yes), None) => Asked::Yes(yes),
                }),
                () = &mut patience => return Ok(Asked::No(DeclineReason::NoAnswer)),
            }
        }
    }
}
