//! The peer that a `fetch` asks for files (§6.9), and what it counts (§8.4).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use n0_future::time::Instant;

use super::persistent::{digests_pay, round_trip};
use super::route::{CONTROL_PATH, reached};
use super::send::{self, Run};
use super::serve::{Asked, Handled, Serving, Ways};
use super::session::broken;
use super::{AcceptItem, Close, Fetch, Item, Negotiated, Offer, capability, from_text};
use crate::control::{Cancel, Canceller, Error, Events, follow, unless};
use crate::counted::counted_source;
use crate::delivery::{Key, Reservation, Side};
use crate::send::{Outgoing, SendEnd, sources};
use crate::serve::{ANSWER, Sharing, TURN};
use crate::token::{Operation, new_id};
use crate::wire::{self, DeclineReason, ItemResult, Status};

/// How long a retry may read files that can go on without a digest (§7.2).
const WHOLE: Duration = Duration::from_secs(60);

impl Serving<'_> {
    /// Offers what `fetch` asks for, and sends what the other peer takes.
    pub(super) async fn fetch(
        &mut self,
        fetch: &Fetch,
        negotiated: &Negotiated,
    ) -> Result<Handled, Error> {
        let asked = Instant::now();
        let declined = |reason| Ok(Handled::Declined(reason));
        let id = &fetch.transfer_id;
        let token = match self.prove(fetch.auth.as_ref(), Operation::Fetch, id, negotiated) {
            Ok(token) => token,
            Err(reason) => return declined(reason),
        };
        let token = token.as_ref();
        let peer = negotiated.peer().to_string();
        let paired = match self.trust(&peer, token)? {
            Ok(paired) => paired,
            Err(reason) => return declined(reason),
        };
        // Nobody is asked about files that have no way to go (§5.2).
        let routes = negotiated.routes();
        let payload_on = |path| routes.payload_on(path);
        if !reached(self.conn, self.route, CONTROL_PATH, payload_on).await {
            return declined(DeclineReason::RoutePolicy);
        }
        let ways = Ways {
            token,
            paired: paired.as_ref(),
        };
        let stranger = self.stranger(ways);
        let question = match self.slot.questions().ask(stranger) {
            Ok(question) => question,
            Err(reason) => return declined(reason),
        };
        let sharing = self.host.share_v2(peer.clone(), token.cloned());
        let mut outgoing = match self.ask(id, sharing, ways).await? {
            Asked::Yes(outgoing) => outgoing,
            Asked::No(reason) => return declined(reason),
            Asked::Withdrawn => return Ok(Handled::Over),
            Asked::Lost => return Ok(Handled::Lost),
        };
        drop(question);
        // Strangers can't push it out.
        self.slot.keep();
        texts_as_files(&mut outgoing);
        let state = self.host.state().clone();
        let scope = token.map(|t| t.grant.digest());
        // The delivery asked for goes on if it was this peer's, of this share,
        // and no file came, went or changed. If not, it may not hear of it.
        let known = match &fetch.delivery_id {
            Some(id) => state.record(&Key::new(Side::Sender, &peer, id))?,
            None => None,
        };
        let known = known.filter(|known| {
            known.scope == scope
                && known.ends().count() == outgoing.len()
                && known.matches(outgoing.iter().map(|o| &o.item))
        });
        if let Some(known) = &known {
            let ranges = negotiated.has(capability::BAO_RANGES);
            let digested = self.digest_again(
                id,
                outgoing,
                |id| ranges && known.in_ranges(id),
                ways,
                asked,
            );
            outgoing = match digested.await? {
                Asked::Yes(outgoing) => outgoing,
                Asked::No(reason) => return declined(reason),
                Asked::Withdrawn => return Ok(Handled::Over),
                Asked::Lost => return Ok(Handled::Lost),
            };
        } else if negotiated.has(capability::BAO_RANGES) {
            outgoing = self.host.digest_first_offer(outgoing).await;
            if let Some(within) = digests_pay(round_trip(self.conn), negotiated, &outgoing) {
                outgoing = self.host.digest_far_offer(outgoing, within).await;
            }
        }
        let items: Vec<wire::Item> = outgoing.iter().map(|o| o.item.clone()).collect();
        // The host may only just have learned these digests. An edit that
        // preserves size and time still needs a fresh delivery (§6.9, §9.4).
        let known = known
            .filter(|record| record.matches(items.iter().filter(|item| item.blake3.is_some())));
        let retry = known.is_some();
        let offered = items.iter().map(Item::try_from).collect::<Result<_, _>>();
        let mut offer = Offer::new(id.clone(), None, offered.unwrap_or_default());
        offer.leave_out(negotiated);
        if !offer.valid() || offer.contradicts_itself() {
            return declined(DeclineReason::Internal);
        }
        // Never sent to a peer that would read it as malformed (§4.4).
        if !offer
            .items
            .iter()
            .flat_map(Item::needs)
            .all(|name| negotiated.has(name))
        {
            return declined(DeclineReason::Unsupported);
        }
        let delivery = known.map_or_else(new_id, |known| known.delivery);
        offer.delivery_id = Some(delivery.clone());
        let Ok(pages) = send::pages(&mut offer, negotiated) else {
            return declined(DeclineReason::TooLarge);
        };
        // One attempt at a delivery runs at a time (§9.4).
        let key = Key::new(Side::Sender, &peer, &delivery);
        let Some(_turn) = state.attempt(&key, TURN, Some(self.conn)).await else {
            return declined(DeclineReason::Busy);
        };
        if let Some(reason) = ways.withdrawn(&state)? {
            return declined(reason);
        }
        if let Some(reason) = self.gone(token, &peer, Operation::Fetch)? {
            return declined(reason);
        }
        let reserved = token.map(|token| state.reserve(token, &key, &items));
        let mut reserved = match reserved.transpose() {
            Ok(reserved) => reserved,
            Err(reason) => return declined(reason),
        };
        // Already now, and not with the `accept`: that may get lost, and the
        // receiver then comes back for this delivery.
        let snapshot = offer.snapshot().map(str::to_owned);
        let mut journal =
            state.journal_of(&key, &peer, &delivery, &items, (scope, snapshot), None)?;
        if let Some(allowance) = reserved.as_ref().and_then(Reservation::allowance) {
            for one in outgoing.iter_mut().filter(|o| o.item.size.is_none()) {
                let source = one.source.take();
                one.source = source.map(|s| counted_source(s, &one.item.id, &allowance));
            }
        }
        let canceller = Canceller::default();
        // Spent, and on disk, before a byte leaves (§8.4).
        let spend = |accepted: &[AcceptItem]| {
            if ways.withdrawn(&state)?.is_some() {
                canceller.cancel();
                return Ok(());
            }
            let accepted: HashSet<_> = accepted.iter().map(|a| a.id.as_str()).collect();
            let mut taken = items;
            taken.retain(|item| accepted.contains(item.id.as_str()));
            if let Some(reserved) = &mut reserved {
                reserved.spend(&taken)?;
            }
            self.host.sharing(Sharing {
                peer: peer.clone(),
                delivery_id: delivery.clone(),
                items: taken,
                conn: self.conn.clone(),
                canceller: canceller.clone(),
            });
            Ok(())
        };
        let events = Events::default();
        // Both said so, and its own person turned it on (§11.5).
        let previews = negotiated.has(capability::X_PREVIEW) && self.host.previews();
        let running = Run {
            conn: self.conn,
            control: self.control,
            offer,
            pages,
            sources: sources(outgoing),
            limits: *negotiated.limits(),
            routes,
            ours: self.route,
            retry,
            answer_within: ANSWER,
            max_rate: None,
            cancel: canceller.token(),
            events: events.clone(),
            heard: send::Heard::default(),
            accepted: Some(Box::new(spend)),
            previews: previews.then_some(&self.slot.previews),
        }
        .go();
        let running = Box::pin(follow(self.conn, &events, running));
        let over = async {
            ways.over(&state).await;
        };
        let (mut report, path) = unless(&Cancel::never(), over, &canceller, running).await;
        report.path = path;
        let refused = report.declined.is_some();
        let wrong = report.error.clone().filter(broken);
        // A retry reads these last. Only the receiver's own results say so: after
        // a lost connection there are none.
        let arrived = report.items.iter().filter_map(|sent| {
            let status = match sent.end {
                SendEnd::Saved => Status::Saved,
                SendEnd::Received => Status::Received,
                _ => return None,
            };
            Some(ItemResult::new(&sent.id, status))
        });
        let noted = journal.close(&arrived.collect::<Vec<_>>());
        self.host.shared(peer, report);
        if let Some(error) = wrong {
            return Err(error);
        }
        noted?;
        if refused {
            return Ok(Handled::Refused);
        }
        // The file sender ends a session with one transfer (§4.2).
        if !negotiated.has(capability::MULTI_TRANSFER) {
            self.conn.close(Close::Done.into(), b"");
        }
        Ok(Handled::Over)
    }

    /// Lets the host read the files of a retry for their digests, so that the
    /// receiver may fetch only what it lacks (§7.4). First those that came
    /// `in_ranges`, which count for nothing without one. `asked` is when the
    /// receiver began to wait.
    async fn digest_again(
        &mut self,
        id: &str,
        outgoing: Vec<Outgoing>,
        in_ranges: impl Fn(&str) -> bool,
        ways: Ways<'_>,
        asked: Instant,
    ) -> Result<Asked<Vec<Outgoing>>, Error> {
        let ids = outgoing.iter().map(|o| o.item.id.clone());
        let order: HashMap<_, _> = ids.zip(0..).collect();
        let (ranged, whole): (Vec<_>, Vec<_>) =
            outgoing.into_iter().partition(|o| in_ranges(&o.item.id));
        let mut all = Vec::with_capacity(order.len());
        for (items, most) in [(ranged, ANSWER), (whole, WHOLE)] {
            if items.is_empty() {
                continue;
            }
            // The offer may still wait for the attempt before it, and has to
            // arrive.
            let left = ANSWER.saturating_sub(asked.elapsed());
            let within = left.saturating_sub(2 * TURN).min(most);
            let digesting = self.host.digest_again(items, within);
            let digesting = Box::pin(async { Ok(digesting.await) });
            match self.wait(id, digesting, ways, left).await? {
                Asked::Yes(items) => all.extend(items),
                other => return Ok(other),
            }
        }
        all.sort_by_key(|o| order.get(&o.item.id).copied());
        Ok(Asked::Yes(all))
    }
}

/// v2 has no text item, so a text goes as a small file.
fn texts_as_files(outgoing: &mut [Outgoing]) {
    let mut paths: HashSet<_> = outgoing
        .iter()
        .filter_map(|o| o.item.path.clone())
        .collect();
    for one in outgoing {
        let Some(text) = &one.item.text else {
            continue;
        };
        let mut file = from_text(text);
        file.item.id.clone_from(&one.item.id);
        let name = (1..).map(|n| match n {
            1 => "message.txt".to_owned(),
            n => format!("message-{n}.txt"),
        });
        file.item.path = name.into_iter().find(|name| paths.insert(name.clone()));
        *one = file;
    }
}
