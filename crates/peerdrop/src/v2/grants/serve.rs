//! An offer meets a grant: before the person would be asked, and while it runs.

use std::sync::Arc;
use std::time::Duration;

use n0_future::time::timeout;

use super::super::limits::Limits;
use super::super::negotiated::Negotiated;
use super::super::offer::{Item, Offer};
use super::super::route::{PathKind, reached, runs_on};
use super::super::serve::{Applies, Asked, ConfirmGrant, Here, Serving, Ways, wire_items};
use super::{Covered, Decision, Offered, WhyAsked, grant_key};
use crate::control::Error;
use crate::delivery::Record;
use crate::folder::{Folder, FolderDelivery, still_to_write};
use crate::receive::Destination;
use crate::serve::{Accepted, Incoming, LOCAL_PATH};
use crate::state::State;
use crate::v2::PairedPeer;
use crate::wire::{self, DeclineReason, ItemKind};

/// How long a look at the store may take. Another program can hold its lock for
/// as long as it likes, such as one that is suspended.
const PATIENCE: Duration = Duration::from_secs(10);

/// An offer that a grant covers. It is accepted already.
#[non_exhaustive]
pub struct GrantedOffer {
    pub offer: Incoming,
    /// Where it is saved. [`FolderDelivery::saved`] names the files once
    /// [`Host::received`](crate::Host::received) was called.
    pub delivery: FolderDelivery,
}

/// What became of the question.
pub(in crate::v2) enum Granted {
    /// The person is asked. `Some`: there is a grant, and it does not cover this.
    Ask(Option<WhyAsked>),
    Cover(ConfirmGrant, Vec<wire::Item>),
}

/// What the decision needs, for a thread that may wait for a lock and the disk.
struct Asking {
    paired: PairedPeer,
    delivery: String,
    items: Vec<wire::Item>,
    record: Option<Record>,
}

/// What a grant covers, until the yes is certain. Dropped before that, because
/// the sender left, the pairing ended or the grant is gone, it gives its use
/// back: no `accept` was sent (G4).
struct Unsent {
    state: Arc<State>,
    covered: Option<Arc<Covered>>,
    runtime: tokio::runtime::Handle,
}

impl Drop for Unsent {
    fn drop(&mut self) {
        if let Some(covered) = self.covered.take() {
            let state = self.state.clone();
            // One that cannot be given back stays counted.
            let back = move || drop(state.give_back(&covered));
            self.runtime.spawn_blocking(back);
        }
    }
}

/// Runs `look` on a thread that may wait for a lock and the disk. `None` if that
/// takes too long. Then it still runs to its end, and keeps all others from
/// taking a thread as well.
async fn look<T: Send + 'static>(
    state: &Arc<State>,
    look: impl FnOnce(Arc<State>) -> T + Send + 'static,
) -> Option<T> {
    let state = state.clone();
    let looking = async {
        let turn = state.grant_looks.clone().acquire_owned().await.ok()?;
        let looking = move || {
            let seen = look(state);
            drop(turn);
            seen
        };
        tokio::task::spawn_blocking(looking).await.ok()
    };
    timeout(PATIENCE, looking).await.ok().flatten()
}

/// Every item, also what the person would not see: a grant takes all of them or
/// nothing. One that this peer cannot take is of no kind that a grant covers.
pub(super) fn whole(offered: &[Item], limits: &Limits, applies: Applies) -> Vec<wire::Item> {
    let all: Vec<usize> = (0..offered.len()).collect();
    let mut items = wire_items(offered, &all, applies);
    for (item, offered) in items.iter_mut().zip(offered) {
        if !offered.acceptable(limits) {
            item.kind = ItemKind::Unknown;
        }
    }
    items
}

/// `Err`: the person is asked, and hears why if there is a grant.
async fn decide(
    state: &Arc<State>,
    asking: &Arc<Asking>,
    local: bool,
) -> Result<Unsent, Option<WhyAsked>> {
    let asking = asking.clone();
    let runtime = tokio::runtime::Handle::current();
    let deciding = look(state, move |state| {
        let decision = state.charge_grant(&Offered {
            by_pairing: true,
            paired: Some(&asking.paired),
            delivery: &asking.delivery,
            items: &asking.items,
            record: asking.record.as_ref(),
            still_to_write: &still_to_write,
            local,
        });
        match decision {
            Decision::Without => Err(None),
            Decision::Ask(why) => Err(Some(why)),
            Decision::Cover(covered) => Ok(Unsent {
                state,
                covered: Some(Arc::new(*covered)),
                runtime,
            }),
        }
    });
    // One that comes too late gives its use back, as nobody takes it.
    deciding.await.unwrap_or(Err(Some(WhyAsked::Unreadable)))
}

/// Why the grant behind `covered` does not stand any more.
async fn gone(state: &Arc<State>, covered: &Arc<Covered>) -> Option<WhyAsked> {
    let covered = covered.clone();
    let looking = look(state, move |state| state.grant_gone(&covered));
    looking.await.unwrap_or(Some(WhyAsked::Unreadable))
}

/// Resolves once the grant that a running transfer stands on is gone (G6);
/// never without one.
pub(in crate::v2) async fn over(state: &Arc<State>, covered: Option<&Arc<Covered>>) {
    let Some(covered) = covered else {
        return std::future::pending().await;
    };
    // shortcut: asks the store once a second, as another process may have done
    // it; watch the store if that ever costs too much.
    while gone(state, covered).await.is_none() {
        n0_future::time::sleep(Duration::from_secs(1)).await;
    }
}

impl Serving<'_> {
    /// Whether a grant takes the place of the person's answer to `offer`, of
    /// which `take_idx` is still to come. `Asked::No` and the others are as for
    /// the question itself: the sender may leave, or be unpaired, meanwhile.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::v2) async fn granted(
        &mut self,
        offer: &Offer,
        negotiated: &Negotiated,
        ways: Ways<'_>,
        known: Option<&Record>,
        take_idx: &[usize],
        applies: Applies,
        here: &Here,
    ) -> Result<Asked<Granted>, Error> {
        let as_today = Ok(Asked::Yes(Granted::Ask(None)));
        // What a holder brings does not come this way (G2).
        let by_pairing = ways.token.is_none() && self.number.is_none() && !self.fetching;
        let Some(paired) = ways.paired.filter(|_| by_pairing) else {
            return as_today;
        };
        if !self.host.receive_grants() {
            return as_today;
        }
        let state = self.host.state().clone();
        // Most peers have none: they cost no copy of the offer and no thread.
        if let Ok(None) = state.storage().load(&grant_key(&paired.peer)) {
            return as_today;
        }

        let asking = Arc::new(Asking {
            paired: paired.clone(),
            delivery: offer.delivery().to_owned(),
            items: whole(&offer.items, negotiated.limits(), applies),
            record: known.cloned(),
        });
        let (conn, route, store) = (self.conn.clone(), self.route.clone(), state.clone());
        let deciding = Box::pin(async move {
            let near = |path| path == PathKind::LanDirect;
            let local = runs_on(&conn, &route, near);
            let decision = decide(&store, &asking, local).await;
            // The last row: nothing else speaks against it, so it is worth a
            // wait for the path (G8).
            if matches!(decision, Err(Some(WhyAsked::NotLocal)))
                && reached(&conn, &route, LOCAL_PATH, near).await
            {
                return Ok(decide(&store, &asking, true).await);
            }
            Ok(decision)
        });
        // Not `ask`: its time is the person's, who has not been asked yet.
        let decided = self.wait(&offer.transfer_id, deciding, ways, Duration::MAX);
        let mut unsent = match decided.await? {
            Asked::Yes(Ok(unsent)) => unsent,
            Asked::Yes(Err(why)) => return Ok(Asked::Yes(Granted::Ask(why))),
            Asked::No(reason) => return Ok(Asked::No(reason)),
            Asked::Withdrawn => return Ok(Asked::Withdrawn),
            Asked::Lost => return Ok(Asked::Lost),
        };
        let Some(covered) = unsent.covered.as_ref() else {
            return as_today;
        };

        let take = wire_items(&offer.items, take_idx, applies);
        let folder = Folder::of_grant(covered.folder.clone(), covered.path.clone());
        let delivery = folder.delivery(&paired.peer, offer.delivery());
        // The last look before `accept` (G6).
        let room = match delivery.prepare(&take).await {
            Ok(()) => None,
            Err(DeclineReason::StorageFull) => Some(WhyAsked::FreeSpace),
            Err(_) => Some(WhyAsked::Folder),
        };
        let (conn, route) = (self.conn.clone(), self.route.clone());
        let again = covered.clone();
        let again = look(&state, move |state| {
            let local = || runs_on(&conn, &route, |path| path == PathKind::LanDirect);
            state.grant_again(&again, &still_to_write, local)
        });
        let why = again.await.unwrap_or(Some(WhyAsked::Unreadable)).or(room);
        if let Some(why) = why {
            return Ok(match ways.withdrawn(&state)? {
                Some(reason) => Asked::No(reason),
                None => Asked::Yes(Granted::Ask(Some(why))),
            });
        }
        let mut told = self.incoming(offer, negotiated, ways, take.clone(), here)?;
        told.nearby = covered.local_only()
            || runs_on(self.conn, self.route, |path| path == PathKind::LanDirect);
        let confirm: ConfirmGrant = Box::new(move |host| {
            let (cancel, events) = host.granted(GrantedOffer {
                offer: told,
                delivery: delivery.clone(),
            });
            let mut accepted = Accepted::new(Box::new(delivery), cancel);
            accepted.events = events;
            let covered = unsent.covered.take().expect("a grant was reserved");
            (covered, accepted)
        });
        Ok(Asked::Yes(Granted::Cover(confirm, take)))
    }
}
