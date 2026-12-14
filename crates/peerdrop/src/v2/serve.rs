//! The side that was connected to: greets, and receives what is offered.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::watch;

use super::client::protocol_error;
use super::receive::{self, Run};
use super::route::{CONTROL_PATH, Ours, reached};
use super::session::{Control, alone, broken};
use super::streams::Streams;
use super::{
    Close, Decline, Direction, Hello, ItemKind, Message, Negotiated, Offer, Proof, Refused,
    RefusedReason, capability, meet,
};
use crate::control::{Cancel, Canceller, Error, Events, REPLY_TIMEOUT, follow};
use crate::counted::Counted;
use crate::delivery::{Key, Record, Reservation, Side};
use crate::receive::{Destination, ReceiveReport, Received};
use crate::serve::{Accepted, Host, Incoming, PROMPT, TURN, find_local_path, revoked};
use crate::token::{Operation, Token};
use crate::wire::{self, DeclineReason, ItemResult, Status};

/// The most offers of one connection. Nobody needs more, and each one can cost
/// a question.
const OFFERS: usize = 64;

/// Serves `conn`, and sets `known` once the host took an offer from this peer.
pub(crate) async fn serve(
    conn: Connection,
    me: &str,
    host: &dyn Host,
    known: &AtomicBool,
    nearby: watch::Receiver<bool>,
    route: &Ours,
) -> Result<(), Error> {
    let opened = n0_future::time::timeout(REPLY_TIMEOUT, Control::accept(&conn));
    let mut control = opened.await.map_err(|_| Error::Timeout)??;
    let serving = Serving {
        conn: &conn,
        control: &mut control,
        streams: Streams::new(&conn),
        me,
        host,
        known,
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
    control: &'a mut Control,
    streams: Streams,
    /// This endpoint's own id, which token proofs bind.
    me: &'a str,
    host: &'a dyn Host,
    known: &'a AtomicBool,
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
}

enum Asked {
    Yes(Accepted),
    No(DeclineReason),
    Withdrawn,
}

/// What of an offer an earlier attempt brought.
#[derive(Default)]
struct Here {
    /// Known to be the same as what is offered, with their results.
    settled: HashMap<String, ItemResult>,
    /// Saved, with the digest. Size and time don't show that the sender's
    /// file is still the same (§9.4).
    prove: Vec<(wire::Item, String)>,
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
                here.prove.push((plain.clone(), digest.to_owned()));
            }
        }
        Some(here)
    }

    fn has(&self, id: &str) -> bool {
        self.settled.contains_key(id) || self.prove.iter().any(|(item, _)| item.id == id)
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
            // shortcut: shows itself to nobody over v2; answer with a profile
            // once v2 peers find each other on the local network.
            Message::Probe => {
                let reason = RefusedReason::NotDiscoverable;
                return self
                    .control
                    .say(&Message::Refused(Refused { reason }))
                    .await;
            }
            Message::Hello(hello) => hello,
            _ => return Err(Error::Unexpected),
        };
        if !self.route.honours(&theirs) {
            return self.decline(None, DeclineReason::RoutePolicy).await;
        }
        // Without labels, as a `probe` gets none either (§4.1).
        let mut ours = Hello::ours(None);
        if self.host.short_code() {
            ours.capabilities.push(capability::X_SHORT_CODE.into());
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
        let mut may_meet = negotiated.has(capability::X_SHORT_CODE);
        while seen.len() < OFFERS {
            let first = std::mem::take(&mut may_meet);
            let offer = match self.control.reply().await {
                Ok(Message::PakeShare(share)) if first => {
                    let state = self.host.state();
                    let met = meet::answer(&negotiated, self.me, self.control, state, &share);
                    self.number = met.await?;
                    if self.number.is_none() {
                        return self.decline(None, DeclineReason::Unauthorized).await;
                    }
                    self.known.store(true, Ordering::Relaxed);
                    continue;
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
            let too_many = offer.items.len() as u64 > negotiated.limits().max_items_per_page;
            if too_many || !seen.insert(offer.transfer_id.clone()) {
                return Err(Error::Unexpected);
            }
            match self.offer(&offer, &negotiated).await? {
                Handled::Over => return Ok(()),
                Handled::Declined(reason) => {
                    let id = offer.transfer_id;
                    self.decline(Some(id.clone()), reason).await?;
                    last = Some(id);
                }
            }
        }
        Ok(())
    }

    async fn decline(&mut self, id: Option<String>, reason: DeclineReason) -> Result<(), Error> {
        let decline = Decline {
            transfer_id: id,
            reason,
        };
        self.control.say(&Message::Decline(decline)).await
    }

    /// Receives what `offer` holds.
    async fn offer(&mut self, offer: &Offer, negotiated: &Negotiated) -> Result<Handled, Error> {
        let limits = negotiated.limits();
        let token = match self.prove(offer, negotiated) {
            Ok(token) => token,
            Err(reason) => return Ok(Handled::Declined(reason)),
        };
        if offer.contradicts_itself() {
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
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let Some(_turn) = state.attempt(&key, TURN).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let offered: Vec<wire::Item> = offer.items.iter().map(wire::Item::from).collect();
        // It may have gone while the attempt waited for its turn.
        let token_id = token.as_ref().map(Token::id);
        if let Some(id) = &token_id
            && state.token(id)?.is_none()
        {
            return Ok(Handled::Declined(DeclineReason::TokenInvalid));
        }
        let reserved = token.as_ref().map(|t| state.reserve(t, &key, &take));
        let mut reserved = match reserved.transpose() {
            Ok(reserved) => reserved,
            Err(reason) => return Ok(Handled::Declined(reason)),
        };
        let scope = token.as_ref().map(|t| t.grant.digest());
        let known = state.record(&key)?;
        let other = |k: &Record| k.scope != scope || !k.matches(&offered);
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
            receive::tell(self.conn, self.control, offer, results).await?;
            return Ok(Handled::Over);
        }
        // Nobody is asked about a proof: it brings nothing (§9.4).
        let accepted = if take.is_empty() {
            None
        } else {
            match self
                .take(offer, negotiated, token.as_ref(), &mut take, &here)
                .await?
            {
                Asked::Yes(accepted) => Some(accepted),
                Asked::No(reason) => return Ok(Handled::Declined(reason)),
                Asked::Withdrawn => return Ok(Handled::Over),
            }
        };
        // On disk before `accept` leaves, so that after a crash a retry matches
        // and the use stays spent (§8.4, §9.3).
        let mut journal = state.journal(&key, &peer, offer.delivery(), &offered, scope)?;
        if let Some(reserved) = &mut reserved {
            reserved.spend(&take)?;
        }
        let counted = accepted.as_ref().map(|accepted| Counted {
            inner: &*accepted.destination,
            allowance: reserved.as_ref().and_then(Reservation::allowance),
        });
        self.known.store(true, Ordering::Relaxed);
        let (cancel, events) = match &accepted {
            Some(accepted) => (accepted.cancel.clone(), accepted.events.clone()),
            None => (Cancel::never(), Events::default()),
        };
        // What the host stops, and the end of the token.
        let canceller = Canceller::default();
        let told = events.clone();
        let running = Run {
            conn: self.conn,
            routes,
            ours: self.route,
            control: self.control,
            streams: &mut self.streams,
            offer,
            take: &take,
            prove: &here.prove,
            destination: counted.as_ref().map(|c| c as &dyn Destination),
            journal: &mut journal,
            resume: known.is_some(),
            cancel: canceller.token(),
            events,
        }
        .go();
        let until_stopped = async {
            let revoked = revoked(&state, token_id.as_deref());
            tokio::pin!(running, revoked);
            let (mut seen, mut over) = (0, false);
            loop {
                tokio::select! {
                    biased;
                    stop = cancel.next(&mut seen) => canceller.stop((*stop).clone()),
                    () = &mut revoked, if !over => {
                        over = true;
                        canceller.cancel();
                    }
                    outcome = &mut running => break outcome,
                }
            }
        };
        let (outcome, path) = follow(self.conn, &told, until_stopped).await;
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
        receive::tell(self.conn, self.control, offer, results).await?;
        Ok(Handled::Over)
    }

    /// Asks the host about the items in `take`, keeps those it wants, and has
    /// room made for them.
    async fn take(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        token: Option<&Token>,
        take: &mut Vec<wire::Item>,
        here: &Here,
    ) -> Result<Asked, Error> {
        let nearby = match token {
            None => find_local_path(&mut self.nearby).await,
            Some(_) => *self.nearby.borrow(),
        };
        let incoming = Incoming {
            peer: negotiated.peer().to_string(),
            sender: negotiated.labels().into(),
            delivery_id: offer.delivery().to_owned(),
            items: take.clone(),
            already_here: here.settled.values().filter(|r| r.arrived()).count() + here.prove.len(),
            token: token.cloned(),
            met_by_code: self.number.clone(),
            conn: self.conn.clone(),
            nearby,
        };
        let accepted = match self.ask(offer, incoming, token).await? {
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

    /// The token that `offer` proves, if it names one (§8.3).
    fn prove(
        &self,
        offer: &Offer,
        negotiated: &Negotiated,
    ) -> Result<Option<Token>, DeclineReason> {
        let Some(auth) = &offer.auth else {
            return Ok(None);
        };
        if !negotiated.has(capability::TOKEN) {
            // Never read as an offer without it (§4.3).
            return Err(DeclineReason::TokenInvalid);
        }
        let proof = Proof {
            challenge: negotiated.ours().challenge.as_deref().unwrap_or(""),
            issuer: self.me,
            holder: &negotiated.peer().to_string(),
            direction: Direction::InitiatorToAcceptor,
            operation: Operation::Offer,
            // Every other control stream is refused.
            stream: 0,
            transfer_id: &offer.transfer_id,
        };
        let token = proof.check(auth, self.host.state())?;
        // Strangers can't push out one who waits for a person's answer.
        self.known.store(true, Ordering::Relaxed);
        Ok(Some(token))
    }

    /// Waits for the host's answer, unless the peer gives up first or the
    /// token is revoked.
    async fn ask(
        &mut self,
        offer: &Offer,
        incoming: Incoming,
        token: Option<&Token>,
    ) -> Result<Asked, Error> {
        let state = self.host.state().clone();
        let token = token.map(Token::id);
        let revoked = revoked(&state, token.as_deref());
        tokio::pin!(revoked);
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
                    Err(_) => return Ok(Asked::Withdrawn),
                },
                // Nothing was accepted yet, so it fits nothing (§7.1).
                arrived = self.streams.next() => match arrived {
                    Ok(arrived) => arrived.refuse(),
                    Err(error) if broken(&error) => return Err(error),
                    Err(_) => return Ok(Asked::Withdrawn),
                },
                () = &mut revoked => return Ok(Asked::No(DeclineReason::TokenInvalid)),
                answer = &mut asking => return Ok(match answer {
                    Ok(accepted) => Asked::Yes(accepted),
                    Err(reason) => Asked::No(reason),
                }),
                () = &mut patience => return Ok(Asked::No(DeclineReason::UserDeclined)),
            }
        }
    }
}
