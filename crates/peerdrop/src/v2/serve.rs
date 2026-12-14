//! The side that was connected to: greets, and receives what is offered.

use std::collections::HashSet;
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
    Close, Decline, Hello, Message, Negotiated, Offer, Refused, RefusedReason, capability, meet,
};
use crate::control::{Error, REPLY_TIMEOUT};
use crate::delivery::{Key, Side};
use crate::receive::{ReceiveReport, Received};
use crate::serve::{Accepted, Host, Incoming, PROMPT, TURN, find_local_path};
use crate::wire::{self, DeclineReason};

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
        me,
        control: &mut control,
        streams: Streams::new(&conn),
        host,
        known,
        number: None,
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
    me: &'a str,
    control: &'a mut Control,
    streams: Streams,
    host: &'a dyn Host,
    known: &'a AtomicBool,
    /// What the people may compare, once this peer proved that it knows the
    /// host's code (§11.2).
    number: Option<String>,
    /// Whether a local path was found yet.
    nearby: watch::Receiver<bool>,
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
        let mut ours = Hello::ours(None);
        if self.host.short_code() {
            ours.capabilities.push(capability::X_SHORT_CODE.into());
        }
        let negotiated = Negotiated::new(self.conn.remote_id(), ours.clone(), theirs);
        let routes = negotiated.routes();
        if !reached(self.conn, CONTROL_PATH, |path| routes.control_on(path)).await {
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
        if offer.auth.is_some() {
            // Not negotiated, and never read as an offer without it (§4.3).
            return Ok(Handled::Declined(DeclineReason::TokenInvalid));
        }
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
        // shortcut: nothing else is kept of a delivery, so a retry saves a
        // second copy; remember the results once v2 has receipts.
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let Some(_turn) = self.host.state().attempt(&key, TURN).await else {
            return Ok(Handled::Declined(DeclineReason::Busy));
        };
        let nearby = find_local_path(&mut self.nearby).await;
        let incoming = Incoming {
            peer: peer.clone(),
            sender: negotiated.labels().into(),
            delivery_id: offer.delivery().to_owned(),
            items: take.clone(),
            already_here: 0,
            token: None,
            met_by_code: self.number.clone(),
            conn: self.conn.clone(),
            nearby,
        };
        let accepted = match self.ask(offer, incoming).await? {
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
        self.known.store(true, Ordering::Relaxed);
        let outcome = Run {
            control: self.control,
            streams: &mut self.streams,
            offer,
            take: &take,
            destination: &*accepted.destination,
            cancel: accepted.cancel,
            events: accepted.events,
        }
        .go()
        .await;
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

    /// Waits for the host's answer, unless the peer gives up first.
    async fn ask(&mut self, offer: &Offer, incoming: Incoming) -> Result<Asked, Error> {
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
                answer = &mut asking => return Ok(match answer {
                    Ok(accepted) => Asked::Yes(accepted),
                    Err(reason) => Asked::No(reason),
                }),
                () = &mut patience => return Ok(Asked::No(DeclineReason::UserDeclined)),
            }
        }
    }
}
