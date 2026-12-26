//! What the page decides about the peers that call.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use n0_future::boxed::BoxFuture;
use peerdrop::path::visible;
use peerdrop::state::State;
use peerdrop::wire::{DeclineReason, DeviceKind, Item, Profile};
use peerdrop::{Accepted, Canceller, Event, Events, Host, Incoming, ReceiveReport};
use serde_json::json;
use tokio::sync::oneshot;

use crate::Tell;
use crate::store::Shared;

/// Which items the person wants. `None`: they said no.
type Answer = Option<Option<Vec<String>>>;
type Questions = Arc<Mutex<HashMap<u32, oneshot::Sender<Answer>>>>;
type Running = Arc<Mutex<HashMap<String, Canceller>>>;

// Delivery ids are chosen by the sender. A colon is never legal in one, so
// even an incoming id equal to a local send id has a separate control.
fn receiving(peer: &str, delivery: &str) -> String {
    format!("in:{peer}:{delivery}")
}

pub struct WebHost {
    state: Arc<State>,
    pub store: Shared,
    name: String,
    /// The person opened this page to receive, so strangers may ask them.
    open: bool,
    max_bytes: Option<u64>,
    tell: Tell,
    questions: Questions,
    next: AtomicU32,
    running: Running,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WebHost {
    pub fn new(
        state: Arc<State>,
        store: Shared,
        name: String,
        open: bool,
        max_bytes: Option<u64>,
        tell: Tell,
    ) -> Self {
        Self {
            state,
            store,
            name,
            open,
            max_bytes,
            tell,
            questions: Arc::default(),
            next: AtomicU32::default(),
            running: Arc::default(),
        }
    }

    pub fn shown(&self) -> Profile {
        Profile {
            app: "PeerDrop web page".into(),
            device_name: self.name.clone(),
            device_kind: DeviceKind::Web,
        }
    }

    pub fn answer(&self, question: u32, answer: Answer) {
        if let Some(asked) = lock(&self.questions).remove(&question) {
            let _ = asked.send(answer);
        }
    }

    pub fn begin(&self, delivery: &str, canceller: Canceller) -> bool {
        let mut running = lock(&self.running);
        if !peerdrop::wire::valid_id(delivery) || running.contains_key(delivery) {
            return false;
        }
        running.insert(delivery.to_owned(), canceller);
        true
    }

    pub fn canceller(&self, delivery: &str) -> Option<Canceller> {
        lock(&self.running).get(delivery).cloned()
    }

    pub fn over(&self, delivery: &str) {
        lock(&self.running).remove(delivery);
    }
}

/// Tells the page how far a transfer is.
pub fn progress(tell: &Tell, delivery: &str) -> Events {
    reporting(tell, "delivery", delivery, None)
}

pub fn fetching(tell: &Tell, operation: &str) -> Events {
    reporting(tell, "operation", operation, None)
}

fn reporting(tell: &Tell, field: &'static str, id: &str, receiving: Option<Receiving>) -> Events {
    let (tell, id) = (tell.clone(), id.to_owned());
    Events::new(move |event| {
        let mut said = match event {
            Event::Offered => json!({ "state": "offered" }),
            Event::Accepted => json!({ "state": "accepted" }),
            Event::Resumed(bytes) => json!({ "resumed": bytes }),
            Event::Progress { done, total } => json!({ "done": done, "total": total }),
            Event::AllSent => json!({ "state": "all_sent" }),
            // The path, and an event of a later library, are not the page's.
            _ => return,
        };
        said[field] = id.clone().into();
        if let Some(active) = &receiving {
            said["operation"] = active.operation.clone().into();
        }
        tell.say("progress", said);
    })
}

impl Host for WebHost {
    fn allow_paged_stranger(&self, _: bool) -> bool {
        self.open
    }

    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn keeps_parts(&self) -> bool {
        self.store.durable()
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        if !self.open {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let delivery = offer.delivery_id.clone();
        let operation = receiving(&offer.peer, &delivery);
        let waiting = self.ask(&offer, &operation);
        let to = self.store.clone();
        let cap = self.max_bytes;
        let (running, tell) = (self.running.clone(), self.tell.clone());
        Box::pin(async move {
            let items = waiting.await?;
            let canceller = Canceller::default();
            let cancel = canceller.token();
            lock(&running).insert(operation.clone(), canceller);
            let active = Receiving {
                operation,
                running,
                tell: tell.clone(),
            };
            let mut accepted = Accepted::new(to.delivery(&offer.peer, &delivery, cap), cancel);
            accepted.items = items;
            accepted.events = reporting(&tell, "delivery", &delivery, Some(active));
            Ok(accepted)
        })
    }

    fn refused(&self, reason: DeclineReason) {
        self.tell.say("refused", json!({ "reason": reason }));
    }

    fn received(&self, report: ReceiveReport) {
        self.finish(&receiving(&report.peer, &report.delivery_id), report);
    }
}

impl WebHost {
    fn ask(
        &self,
        offer: &Incoming,
        operation: &str,
    ) -> BoxFuture<Result<Option<Vec<String>>, DeclineReason>> {
        let question = self.next.fetch_add(1, Relaxed);
        let (answer, answered) = oneshot::channel();
        lock(&self.questions).insert(question, answer);
        let items = offer.items.iter();
        let shown = |i: &Item| i.path.as_deref().map(visible);
        let items = items.map(|i| json!({ "id": i.id, "path": shown(i), "size": i.size }));
        // Install the guard before returning the future. A withdrawal can
        // win the very first poll of the control stream.
        let pending = Pending {
            questions: self.questions.clone(),
            question,
            tell: self.tell.clone(),
            operation: operation.to_owned(),
            waiting: true,
        };
        self.tell.say(
            "asked",
            json!({
                "question": question,
                "delivery": offer.delivery_id,
                "operation": operation,
                "peer": offer.peer,
                "fingerprint": offer.peer.parse().ok().as_ref().map(peerdrop::v2::fingerprint),
                "sender": offer.sender,
                "items": items.collect::<Vec<_>>(),
            }),
        );
        Box::pin(async move {
            let wanted = answered.await.ok().flatten();
            pending.answered();
            wanted.ok_or(DeclineReason::UserDeclined)
        })
    }

    pub fn choose(&self, mut offer: Incoming, operation: &str) -> BoxFuture<peerdrop::v2::Chosen> {
        let waiting = self.ask(&offer, operation);
        let (store, cap) = (self.store.clone(), self.max_bytes);
        Box::pin(async move {
            if let Some(ids) = waiting.await? {
                let selected: HashSet<_> = ids.into_iter().collect();
                offer.items.retain(|item| selected.contains(&item.id));
            }
            Ok((
                offer.items,
                store.delivery(&offer.peer, &offer.delivery_id, cap),
            ))
        })
    }

    pub fn finish(&self, operation: &str, report: ReceiveReport) {
        self.over(operation);
        let items = report.items.iter().map(|item| {
            json!({ "path": item.path.as_deref().map(visible), "status": item.result.status, "reason": item.result.reason })
        });
        self.tell.say(
            "received",
            json!({
                "delivery": report.delivery_id,
                "operation": operation,
                "items": items.collect::<Vec<_>>(),
                "cancelled": report.cancelled,
                "error": report.error.map(|e| e.to_string()),
            }),
        );
    }
}

struct Pending {
    questions: Questions,
    question: u32,
    tell: Tell,
    operation: String,
    waiting: bool,
}

impl Pending {
    fn answered(mut self) {
        self.waiting = false;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // A withdrawal can win even after a click sent the answer.
        if self.waiting {
            lock(&self.questions).remove(&self.question);
            self.tell.say(
                "gone",
                json!({ "question": self.question, "operation": self.operation }),
            );
        }
    }
}

/// Preparing storage or recording consent can fail before a receive starts.
/// In that case there will be no receive report to release this control.
struct Receiving {
    operation: String,
    running: Running,
    tell: Tell,
}

impl Drop for Receiving {
    fn drop(&mut self) {
        let left = lock(&self.running).remove(&self.operation);
        if left.is_some() {
            self.tell
                .say("interrupted", json!({ "operation": self.operation }));
        }
    }
}
