//! The side that was connected to: greets, and receives what is offered.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::watch;

use super::client::protocol_error;
use super::receive::{self, Run};
use super::route::{CONTROL_PATH, reached};
use super::session::{Control, alone, broken};
use super::streams::Streams;
use super::{
    Close, Decline, Direction, Hello, Message, Negotiated, Offer, Proof, Refused, RefusedReason,
    capability,
};
use crate::control::{Cancel, Canceller, Error, REPLY_TIMEOUT};
use crate::counted::Counted;
use crate::delivery::{Journal, Key, Record, Reservation, Side};
use crate::receive::{ReceiveReport, Received};
use crate::serve::{Accepted, Host, Incoming, PROMPT, TURN, find_local_path, stopped};
use crate::state::State;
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
        nearby,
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
    /// Whether a local path was found yet.
    nearby: watch::Receiver<bool>,
}

/// What became of an offer.
enum Handled {
    Declined(DeclineReason),
    /// Run to its end, or withdrawn: the session is over.
    Over,
}

/// An offer that a token pays for. What is known of its delivery is what keeps
/// a use from paying for other files (§8.4, §9.4).
struct Paid {
    reserved: Reservation,
    key: Key,
    scope: String,
    known: Option<Record>,
}

impl Paid {
    fn new(
        state: &Arc<State>,
        token: &Token,
        key: Key,
        offered: &[wire::Item],
        take: &[wire::Item],
    ) -> Result<Result<Self, DeclineReason>, Error> {
        // It may have gone while the attempt waited for its turn.
        if state.token(&token.id())?.is_none() {
            return Ok(Err(DeclineReason::TokenInvalid));
        }
        let reserved = match state.reserve(token, &key, take) {
            Ok(reserved) => reserved,
            Err(reason) => return Ok(Err(reason)),
        };
        let (scope, known) = (token.grant.digest(), state.record(&key)?);
        let other = |k: &Record| k.scope.as_ref() != Some(&scope) || !k.matches(offered);
        if known.as_ref().is_some_and(other) {
            return Ok(Err(DeclineReason::DeliveryConflict));
        }
        Ok(Ok(Self {
            reserved,
            key,
            scope,
            known,
        }))
    }

    /// How the item ended, if an earlier attempt saved it.
    fn saved(&self, id: &str) -> Option<ItemResult> {
        let result = self.known.as_ref()?.result(id)?;
        result.arrived().then(|| result.clone())
    }

    fn count(&self) -> usize {
        self.known.as_ref().map_or(0, Record::arrived)
    }

    fn spend(
        &mut self,
        state: &Arc<State>,
        peer: &str,
        delivery: &str,
        offered: &[wire::Item],
        take: &[wire::Item],
    ) -> Result<Journal, Error> {
        let scope = Some(self.scope.clone());
        let journal = state.journal(&self.key, peer, delivery, offered, scope)?;
        self.reserved.spend(take)?;
        Ok(journal)
    }
}

enum Asked {
    Yes(Accepted),
    No(DeclineReason),
    Withdrawn,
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
        if !theirs.route_policy.honoured() {
            return self.decline(None, DeclineReason::RoutePolicy).await;
        }
        // Without labels, as a `probe` gets none either (§4.1).
        let ours = Hello::ours(None);
        let negotiated = Negotiated::new(self.conn.remote_id(), ours.clone(), theirs);
        let routes = negotiated.routes();
        if !reached(self.conn, CONTROL_PATH, |path| routes.control_on(path)).await {
            return self.decline(None, DeclineReason::RoutePolicy).await;
        }
        self.control.say(&Message::Hello(ours)).await?;
        self.control.greeted(&negotiated);
        let mut seen = HashSet::new();
        let mut last = None;
        while seen.len() < OFFERS {
            let offer = match self.control.reply().await {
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
        if !reached(self.conn, CONTROL_PATH, |path| routes.payload_on(path)).await {
            return Ok(Handled::Declined(DeclineReason::RoutePolicy));
        }
        let peer = negotiated.peer().to_string();
        // One attempt at a delivery runs at a time (§9.4).
        //
        // shortcut: without a token nothing else is kept of a delivery, so a
        // retry saves a second copy; remember the results once v2 has receipts.
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let state = self.host.state().clone();
        let Some(_turn) = state.attempt(&key, TURN).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let offered: Vec<_> = offer.items.iter().map(wire::Item::from).collect();
        let mut paid = match &token {
            Some(token) => match Paid::new(&state, token, key, &offered, &take)? {
                Ok(paid) => Some(paid),
                Err(reason) => return Ok(Handled::Declined(reason)),
            },
            None => None,
        };
        if let Some(paid) = &paid {
            take.retain(|item| paid.saved(&item.id).is_none());
            if take.is_empty() {
                // Nothing is left to take, and nobody is asked (§9.4).
                let left_out = |item: &wire::Item| ItemResult::new(&item.id, Status::Skipped);
                let results = offered.iter();
                let results = results.map(|i| paid.saved(&i.id).unwrap_or_else(|| left_out(i)));
                receive::tell(self.conn, self.control, offer, results.collect()).await?;
                return Ok(Handled::Over);
            }
        }
        let nearby = match token {
            None => find_local_path(&mut self.nearby).await,
            Some(_) => *self.nearby.borrow(),
        };
        let incoming = Incoming {
            peer: peer.clone(),
            sender: negotiated.labels().into(),
            delivery_id: offer.delivery().to_owned(),
            items: take.clone(),
            already_here: paid.as_ref().map_or(0, Paid::count),
            token: token.clone(),
            conn: self.conn.clone(),
            nearby,
        };
        let accepted = match self.ask(offer, incoming, token.as_ref()).await? {
            Asked::Yes(accepted) => accepted,
            Asked::No(reason) => return Ok(Handled::Declined(reason)),
            Asked::Withdrawn => return Ok(Handled::Over),
        };
        if let Some(wanted) = &accepted.items {
            take.retain(|item| wanted.contains(&item.id));
        }
        if take.is_empty() {
            return Ok(Handled::Declined(DeclineReason::UserDeclined));
        }
        if let Err(reason) = accepted.destination.prepare(&take).await {
            self.host.refused(reason);
            return Ok(Handled::Declined(reason));
        }
        // All on disk before `accept` leaves, so that a crash keeps the use
        // spent and the retry matching (§8.4, §9.3).
        let mut journal = match &mut paid {
            Some(paid) => Some(paid.spend(&state, &peer, offer.delivery(), &offered, &take)?),
            None => None,
        };
        let destination = Counted {
            inner: &*accepted.destination,
            allowance: paid.as_ref().and_then(|paid| paid.reserved.allowance()),
        };
        self.known.store(true, Ordering::Relaxed);
        let canceller = Canceller::default();
        let mut outcome = {
            let running = Run {
                control: self.control,
                streams: &mut self.streams,
                offer,
                take: &take,
                destination: &destination,
                cancel: canceller.token(),
                events: accepted.events,
            }
            .go();
            tokio::pin!(running);
            let token = token.as_ref().map(Token::id);
            tokio::select! {
                outcome = &mut running => outcome,
                () = stopped(&state, token.as_deref(), &accepted.cancel) => {
                    canceller.cancel();
                    running.await
                }
            }
        };
        if let (Some(journal), Some(paid)) = (&mut journal, &paid) {
            for result in &mut outcome.results {
                if let Some(saved) = paid.saved(&result.id) {
                    *result = saved;
                } else if take.iter().any(|item| item.id == result.id) {
                    journal.note(result)?;
                }
            }
            journal.write()?;
        }
        let items = offer.items.iter().zip(&outcome.results);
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
            error: outcome.lost.clone(),
        });
        if let Some(error) = outcome.lost {
            return Err(error);
        }
        receive::tell(self.conn, self.control, offer, outcome.results).await?;
        Ok(Handled::Over)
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
        let never = Cancel::never();
        let revoked = stopped(&state, token.as_deref(), &never);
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
                    Ok(Message::Cancel(c)) if c.transfer_id == offer.transfer_id => {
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
