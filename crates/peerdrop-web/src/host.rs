//! What the page decides about the peers that call.

use std::collections::HashMap;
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

pub struct WebHost {
    state: Arc<State>,
    pub store: Shared,
    name: String,
    /// The person opened this page to receive, so strangers may ask them.
    open: bool,
    max_bytes: Option<u64>,
    tell: Tell,
    questions: Mutex<HashMap<u32, oneshot::Sender<Answer>>>,
    next: AtomicU32,
    running: Arc<Mutex<HashMap<String, Canceller>>>,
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
            questions: Mutex::default(),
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

    pub fn running(&self, delivery: &str, canceller: Canceller) {
        lock(&self.running).insert(delivery.to_owned(), canceller);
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
    let (tell, delivery) = (tell.clone(), delivery.to_owned());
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
        said["delivery"] = delivery.clone().into();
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
        let question = self.next.fetch_add(1, Relaxed);
        let (answer, answered) = oneshot::channel();
        lock(&self.questions).insert(question, answer);
        let items = offer.items.iter();
        let shown = |i: &Item| i.path.as_deref().map(visible);
        let items = items.map(|i| json!({ "id": i.id, "path": shown(i), "size": i.size }));
        let delivery = offer.delivery_id.clone();
        self.tell.say(
            "asked",
            json!({
                "question": question,
                "delivery": delivery,
                "peer": offer.peer,
                "fingerprint": offer.peer.parse().ok().as_ref().map(peerdrop::v2::fingerprint),
                "sender": offer.sender,
                "items": items.collect::<Vec<_>>(),
            }),
        );
        let canceller = Canceller::default();
        let to = self.store.clone();
        let (cap, events) = (self.max_bytes, progress(&self.tell, &delivery));
        let (running, tell) = (self.running.clone(), self.tell.clone());
        Box::pin(async move {
            // Dropped with the offer, if the sender gives up.
            let mut gone = Gone(Some((tell, question)));
            let wanted = answered.await.ok().flatten();
            gone.0 = None;
            let items = wanted.ok_or(DeclineReason::UserDeclined)?;
            let cancel = canceller.token();
            lock(&running).insert(delivery.clone(), canceller);
            let mut accepted = Accepted::new(to.delivery(&offer.peer, &delivery, cap), cancel);
            accepted.items = items;
            accepted.events = events;
            Ok(accepted)
        })
    }

    fn refused(&self, reason: DeclineReason) {
        self.tell.say("refused", json!({ "reason": reason }));
    }

    fn received(&self, report: ReceiveReport) {
        self.over(&report.delivery_id);
        let items = report.items.iter().map(|item| {
            json!({ "path": item.path.as_deref().map(visible), "status": item.result.status, "reason": item.result.reason })
        });
        self.tell.say(
            "received",
            json!({
                "delivery": report.delivery_id,
                "items": items.collect::<Vec<_>>(),
                "cancelled": report.cancelled,
                "error": report.error.map(|e| e.to_string()),
            }),
        );
    }
}

/// Says that a question needs no answer any more.
struct Gone(Option<(Tell, u32)>);

impl Drop for Gone {
    fn drop(&mut self) {
        if let Some((tell, question)) = self.0.take() {
            tell.say("gone", json!({ "question": question }));
        }
    }
}
