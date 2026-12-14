//! The side that was connected to: greets, and receives what is offered.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::watch;

use super::client::protocol_error;
use super::frame::data_deadline;
use super::manifest::{Intake, Invalid, Manifest, Pages};
use super::receive::{self, Run};
use super::route::{CONTROL_PATH, Ours, reached};
use super::session::{Control, alone, broken};
use super::streams::Streams;
use super::{
    Close, Decline, Hello, ItemKind, ManifestAck, Message, Negotiated, Offer, PairBy, PairedPeer,
    Refused, RefusedReason, Trust, capability, meet, pair,
};
use crate::control::{Cancel, Canceller, Error, Events, REPLY_TIMEOUT, follow, unless};
use crate::delivery::{Key, Record, Side};
use crate::receive::{ReceiveReport, Received};
use crate::serve::{Accepted, Host, Incoming, PROMPT, Slot, TURN, find_local_path};
use crate::wire::{self, DeclineReason, ItemResult, Status};

/// The most offers of one connection. Nobody needs more, and each one can cost
/// a question.
const OFFERS: usize = 64;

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
    let serving = Serving {
        conn: &conn,
        me,
        control: &mut control,
        streams: Streams::new(&conn),
        host,
        slot,
        number: None,
        nearby,
        route,
    };
    let served = alone(&conn, serving.run()).await;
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

struct Serving<'a> {
    conn: &'a Connection,
    me: &'a str,
    control: &'a mut Control,
    streams: Streams,
    host: &'a dyn Host,
    slot: &'a Slot,
    /// What the people may compare, once this peer proved that it knows the
    /// host's code (§11.2).
    number: Option<String>,
    /// Whether a local path was found yet.
    nearby: watch::Receiver<bool>,
    route: &'a Ours,
}

/// What became of an offer.
enum Handled {
    Declined(DeclineReason),
    /// Run to its end, or withdrawn: the session is over.
    Over,
    /// The sender is gone, before it had an answer.
    Lost,
}

/// What became of an offer that comes in pages.
enum Listed {
    Whole(Offer),
    Ended(Handled),
}

enum Asked {
    Yes(Accepted),
    No(DeclineReason),
    Withdrawn,
    Lost,
}

/// What of an offer an earlier attempt brought.
#[derive(Default)]
struct Here {
    /// Known to be the same as what is offered, with their results.
    settled: HashMap<String, ItemResult>,
    /// Saved, with the digest. Size and time don't show that the sender's
    /// file is still the same (§9.4).
    prove: Vec<(wire::Item, String)>,
    proved_ids: HashSet<String>,
}

impl Here {
    /// `None` when the sender has no way to show that an item is the same.
    fn of(known: &Record, offer: &Offer, offered: &[wire::Item]) -> Option<Self> {
        let mut here = Self::default();
        for (item, plain) in offer.items.iter().zip(offered) {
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
            let same = digest.is_some() && plain.blake3.is_some();
            if !content || same {
                here.settled.insert(item.id.clone(), result.clone());
            } else {
                let digest = digest.filter(|_| item.seekable())?;
                here.proved_ids.insert(item.id.clone());
                here.prove.push((plain.clone(), digest.to_owned()));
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

impl Serving<'_> {
    async fn run(mut self) -> Result<(), Error> {
        let theirs = match self.control.reply().await? {
            Message::Probe => return self.probe().await,
            Message::Hello(hello) => hello,
            _ => return Err(Error::Unexpected),
        };
        if !self.route.honours(&theirs) {
            return self.decline(None, DeclineReason::RoutePolicy).await;
        }
        // Without labels: who wants them sends a `probe` (§4.1).
        let mut ours = Hello::ours(None);
        if self.host.short_code() {
            ours.capabilities.push(capability::X_SHORT_CODE.into());
        }
        let pairing = self.host.pairing();
        if pairing.is_some() {
            ours.capabilities.push(capability::X_PAKE_PAIR.into());
        }
        ours.route_policy = self.route.policy;
        let negotiated = Negotiated::new(self.conn.remote_id(), ours.clone(), theirs);
        let routes = negotiated.routes();
        let control_on = |path| routes.control_on(path);
        if !reached(self.conn, self.route, CONTROL_PATH, control_on).await {
            return self.decline(None, DeclineReason::RoutePolicy).await;
        }
        self.control.say(&Message::Hello(ours)).await?;
        self.control.greeted(&negotiated);
        let mut seen = HashSet::new();
        let mut last = None;
        // Only the first thing after the `hello`s, and once.
        let may_pair = negotiated.has(capability::X_PAKE_PAIR);
        let mut may_meet = may_pair || negotiated.has(capability::X_SHORT_CODE);
        let questions = self.slot.questions();
        while seen.len() < OFFERS {
            let first = std::mem::take(&mut may_meet);
            let offer = match self.control.reply().await {
                Ok(Message::PakeShare(share)) if first => {
                    let state = self.host.state();
                    let met = meet::answer(&negotiated, self.me, self.control, state, &share);
                    let Some((extension, number)) = met.await? else {
                        return self.decline(None, DeclineReason::Unauthorized).await;
                    };
                    self.slot.keep();
                    if extension == capability::X_PAKE_PAIR {
                        let number = Some(number);
                        return pair::answer(
                            self.conn,
                            self.control,
                            self.host,
                            questions,
                            number,
                            None,
                        )
                        .await;
                    }
                    self.number = Some(number);
                    continue;
                }
                Ok(Message::Pair(theirs)) if first && may_pair => {
                    // Where a code is asked for, nobody gets around it.
                    if pairing != Some(PairBy::Qr) {
                        return self.decline(None, DeclineReason::Unauthorized).await;
                    }
                    let theirs = Some(theirs);
                    return pair::answer(
                        self.conn,
                        self.control,
                        self.host,
                        questions,
                        None,
                        theirs,
                    )
                    .await;
                }
                Ok(Message::Offer(offer)) => offer,
                // Late word on the offer that was just declined (§6.2).
                Ok(Message::Cancel(c)) if Some(&c.transfer_id) == last.as_ref() => continue,
                Ok(Message::Progress(p)) if Some(&p.transfer_id) == last.as_ref() => continue,
                Ok(_) => return Err(Error::Unexpected),
                // It said all it had to, or fell silent.
                Err(Error::Connection(_) | Error::Timeout) => return Ok(()),
                Err(error) => return Err(error),
            };
            let page = offer.page_index.unwrap_or(0);
            if page > 0 || !seen.insert(offer.transfer_id.clone()) {
                return Err(Error::Unexpected);
            }
            let id = offer.transfer_id.clone();
            let handled = match offer.manifest {
                Some(_) => self.pages(offer, &negotiated).await?,
                None => self.offer(&offer, &negotiated).await?,
            };
            match handled {
                Handled::Over | Handled::Lost => return Ok(()),
                Handled::Declined(reason) => {
                    self.decline(Some(id.clone()), reason).await?;
                    last = Some(id);
                }
            }
        }
        Ok(())
    }

    async fn probe(&mut self) -> Result<(), Error> {
        let nearby = find_local_path(&mut self.nearby).await;
        let peer = self.conn.remote_id().to_string();
        // One that was unpaired is kept out, also where a stranger is not.
        let trusted = self.host.state().peer(&peer)?;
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

    async fn decline(&mut self, id: Option<String>, reason: DeclineReason) -> Result<(), Error> {
        let decline = Decline {
            transfer_id: id,
            reason,
        };
        self.control.say(&Message::Decline(decline)).await
    }

    /// Takes an offer in pages (§6.5), which starts with `first`.
    async fn pages(&mut self, first: Offer, negotiated: &Negotiated) -> Result<Handled, Error> {
        let Some(manifest) = first.manifest.clone() else {
            return Err(Error::Unexpected);
        };
        if first.auth.is_some() {
            return Ok(Handled::Declined(DeclineReason::TokenInvalid));
        }
        if manifest.over_a_cap(negotiated.limits()) {
            return Ok(Handled::Declined(DeclineReason::TooLarge));
        }
        let state = self.host.state().clone();
        // It could not be taken in the end, so nothing of it is kept.
        let peer = negotiated.peer().to_string();
        let trust = state.peer(&peer)?.map(|p| p.trust);
        if self.number.is_none() && trust == Some(Trust::Revoked) {
            return Ok(Handled::Declined(DeclineReason::Unauthorized));
        }
        // As for the questions: who is known here, in any way, is no stranger.
        let before = state.record(&Key::new(Side::Receiver, &peer, first.delivery()))?;
        let stranger = self.number.is_none() && trust.is_none() && before.is_none();
        let place = stranger.then(|| state.manifests_of_strangers.try_acquire());
        let Ok(_place) = place.transpose() else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let Ok(_room) = state.manifests.clone().try_acquire_owned() else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        // An attempt that broke off, and did not notice, may still write.
        let name = Pages::name(&peer, &first, &manifest);
        let Some(_turn) = state.attempt(&Key::pages(&name), TURN).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let (mut pages, mut intake) = Pages::open(&state, &name, &manifest)?;
        let handled = match self.list(first, &manifest, &mut pages, &mut intake).await {
            Ok(Listed::Whole(offer)) => self.offer(&offer, negotiated).await,
            Ok(Listed::Ended(handled)) => Ok(handled),
            Err(error) => Err(error),
        };
        // Once it has an answer, nobody comes back for it.
        if !matches!(handled, Ok(Handled::Lost)) {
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
            if whole {
                if intake.finish() == Err(Invalid) {
                    return declined(DeclineReason::ManifestInvalid);
                }
                offer.items = pages.items(manifest.total_items)?;
                if offer.contradicts_itself() {
                    return declined(DeclineReason::ManifestInvalid);
                }
            }
            let ack = ManifestAck {
                transfer_id: offer.transfer_id.clone(),
                page_index: page.page_index.unwrap_or(0),
                next_item: intake.held,
            };
            if self.control.say(&Message::ManifestAck(ack)).await.is_err() {
                return Ok(Listed::Ended(Handled::Lost));
            }
            if whole {
                return Ok(Listed::Whole(offer));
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

    /// Receives what `offer` holds.
    async fn offer(&mut self, offer: &Offer, negotiated: &Negotiated) -> Result<Handled, Error> {
        let limits = negotiated.limits();
        if offer.auth.is_some() {
            // Not negotiated, and never read as an offer without it (§4.3).
            return Ok(Handled::Declined(DeclineReason::TokenInvalid));
        }
        // Of one in pages this is known already.
        if offer.manifest.is_none() && offer.contradicts_itself() {
            return Ok(Handled::Declined(DeclineReason::ManifestInvalid));
        }
        if offer.over_a_cap(limits) {
            return Ok(Handled::Declined(DeclineReason::TooLarge));
        }
        let mut take: Vec<wire::Item> = offer
            .items
            .iter()
            .filter(|item| item.acceptable(limits))
            .map(wire::Item::from)
            .collect();
        if take.is_empty() {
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
        let trusted = state.peer(&peer)?;
        let revoked = |p: &PairedPeer| p.trust == Trust::Revoked;
        if trusted.as_ref().is_some_and(revoked) && self.number.is_none() {
            return Ok(Handled::Declined(DeclineReason::Unauthorized));
        }
        let paired = trusted.filter(|p| !revoked(p));
        if paired.is_some() {
            // Strangers can't push it out.
            self.slot.keep();
        }
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let Some(_turn) = state.attempt(&key, TURN).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let offered: Vec<wire::Item> = offer.items.iter().map(wire::Item::from).collect();
        let known = state.record(&key)?;
        // v2 takes no token yet, so a delivery that came with one, over v1, is
        // at another target.
        let other = |k: &Record| {
            let same = k.matches(&offered) && k.is_of(offer.snapshot(), offered.len());
            k.scope.is_some() || !same
        };
        if known.as_ref().is_some_and(other) {
            return Ok(Handled::Declined(DeclineReason::DeliveryConflict));
        }
        let here = match &known {
            Some(known) => Here::of(known, offer, &offered),
            None => Some(Here::default()),
        };
        let Some(here) = here else {
            return Ok(Handled::Declined(DeclineReason::DeliveryConflict));
        };
        take.retain(|item| !here.has(&item.id));
        if take.is_empty() && here.prove.is_empty() {
            let results = here.results(offer, HashMap::new());
            receive::tell(self.conn, self.control, offer, limits, &results).await?;
            return Ok(Handled::Over);
        }
        // Nobody is asked about a proof: it brings nothing (§9.4).
        let accepted = if take.is_empty() {
            None
        } else {
            // One who is known here, in any way, is no stranger.
            let stranger = known.is_none() && self.number.is_none() && paired.is_none();
            let question = match self.slot.questions().ask(stranger) {
                Ok(question) => question,
                Err(reason) => return Ok(Handled::Declined(reason)),
            };
            let taking = self.take(offer, negotiated, &mut take, &here, paired.as_ref());
            let asked = taking.await?;
            drop(question);
            match asked {
                Asked::Yes(accepted) => Some(accepted),
                Asked::No(reason) => return Ok(Handled::Declined(reason)),
                Asked::Withdrawn => return Ok(Handled::Over),
                Asked::Lost => return Ok(Handled::Lost),
            }
        };
        // On disk before `accept` leaves, so a retry matches after a crash.
        let snapshot = offer.snapshot().map(str::to_owned);
        let mut journal =
            state.journal_of(&key, &peer, offer.delivery(), &offered, None, snapshot)?;
        drop(offered);
        self.slot.keep();
        let (cancel, events) = match &accepted {
            Some(accepted) => (accepted.cancel.clone(), accepted.events.clone()),
            None => (Cancel::never(), Events::default()),
        };
        let canceller = Canceller::default();
        let told = events.clone();
        let running = Run {
            conn: self.conn,
            routes,
            ours: self.route,
            control: self.control,
            streams: &mut self.streams,
            offer,
            limits: *limits,
            take: &take,
            prove: &here.prove,
            destination: accepted.as_ref().map(|a| &*a.destination),
            journal: &mut journal,
            resume: known.is_some(),
            cancel: canceller.token(),
            events,
        }
        .go();
        let running = Box::pin(follow(self.conn, &told, running));
        let unpaired = state.unpaired(paired.as_ref());
        let (outcome, path) = unless(&cancel, unpaired, &canceller, running).await;
        // Saved, remembered, then told (§9.3).
        let written = journal.write();
        let results = here.results(offer, outcome.results);
        let lost = outcome.lost.or(written.err().map(Error::from));
        if accepted.is_some() {
            let items = offer.items.iter().zip(&results);
            let items = items.map(|(item, result)| Received {
                path: Some(item.path.clone()),
                result: result.clone(),
            });
            self.host.received(ReceiveReport {
                peer,
                transfer_id: offer.transfer_id.clone(),
                delivery_id: offer.delivery().to_owned(),
                items: items.collect(),
                cancelled: outcome.cancelled,
                error: lost.clone(),
                path,
            });
        }
        if let Some(error) = lost {
            return Err(error);
        }
        receive::tell(self.conn, self.control, offer, limits, &results).await?;
        Ok(Handled::Over)
    }

    /// Asks the host about the items in `take`, keeps those it wants, and has
    /// room made for them.
    async fn take(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        take: &mut Vec<wire::Item>,
        here: &Here,
        paired: Option<&PairedPeer>,
    ) -> Result<Asked, Error> {
        let peer = negotiated.peer().to_string();
        let name = negotiated.labels().device_name.unwrap_or_default();
        let nearby = find_local_path(&mut self.nearby).await;
        let incoming = Incoming {
            key_changed: self.host.state().key_changed(&name, &peer)?,
            paired: paired.cloned(),
            peer,
            sender: negotiated.labels().into(),
            delivery_id: offer.delivery().to_owned(),
            items: take.clone(),
            already_here: here.settled.values().filter(|r| r.arrived()).count() + here.prove.len(),
            token: None,
            met_by_code: self.number.clone(),
            conn: self.conn.clone(),
            nearby,
        };
        let accepted = match self.ask(offer, incoming, paired).await? {
            Asked::Yes(accepted) => accepted,
            no => return Ok(no),
        };
        if let Some(wanted) = &accepted.items {
            take.retain(|item| wanted.contains(&item.id));
        }
        if take.is_empty() {
            return Ok(Asked::No(DeclineReason::UserDeclined));
        }
        if let Err(reason) = accepted.destination.prepare(take).await {
            self.host.refused(reason);
            return Ok(Asked::No(reason));
        }
        Ok(Asked::Yes(accepted))
    }

    /// Waits for the host's answer, unless the peer gives up first or is
    /// unpaired.
    async fn ask(
        &mut self,
        offer: &Offer,
        incoming: Incoming,
        paired: Option<&PairedPeer>,
    ) -> Result<Asked, Error> {
        let state = self.host.state().clone();
        let unpaired = state.unpaired(paired);
        tokio::pin!(unpaired);
        let mut asking = self.host.incoming(incoming);
        let patience = n0_future::time::sleep(PROMPT);
        tokio::pin!(patience);
        loop {
            tokio::select! {
                biased;
                heard = self.control.hear_short() => match heard {
                    // The offer is dropped, and nothing is answered (§6.7,
                    // rule 4).
                    Ok(Message::Cancel(c))
                        if c.transfer_id == offer.transfer_id && c.item_ids.is_none() =>
                    {
                        return Ok(Asked::Withdrawn);
                    }
                    Ok(Message::Progress(p)) if p.transfer_id == offer.transfer_id => {}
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
                () = &mut unpaired => return Ok(Asked::No(DeclineReason::Unauthorized)),
                answer = &mut asking => return Ok(match answer {
                    Ok(accepted) => Asked::Yes(accepted),
                    Err(reason) => Asked::No(reason),
                }),
                () = &mut patience => return Ok(Asked::No(DeclineReason::UserDeclined)),
            }
        }
    }
}
