//! `fetch` (§6.9): the message, and the peer that asks for files.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::client::{close, protocol_error};
use super::frame::optional_object;
use super::persistent::Hub;
use super::route::{is_local, lost};
use super::serve::{Handled, Serving};
use super::session::{Control, alone, broken};
use super::{Auth, Close, Message, Offer, Session, capability};
use crate::client::FetchOptions;
use crate::control::{Cancel, Error, Events};
use crate::receive::{Destination, ReceiveReport};
use crate::serve::{ANSWER, Accepted, Host, Incoming};
use crate::state::{State, lock};
use crate::token::{Operation, Secret, new_id};
use crate::wire::{DeclineReason, Item, Profile, valid_id};

/// Asks for the share behind a token, or for what is shared openly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Fetch {
    /// Also that of the `offer` that answers it.
    pub transfer_id: String,
    /// An earlier delivery to go on with (§9.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// Covers the answer too, which has none. Never read as a request without
    /// a proof (§4.3).
    #[serde(
        default,
        deserialize_with = "optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth: Option<Auth>,
}

impl Fetch {
    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.transfer_id) && self.delivery_id.as_deref().is_none_or(valid_id)
    }
}

/// What the app takes of a share, and where to.
pub type Chosen = Result<(Vec<Item>, Box<dyn Destination>), DeclineReason>;

pub(super) type Choose = Box<dyn FnOnce(Incoming) -> BoxFuture<Chosen> + Send>;

impl Session {
    /// Asks the other peer for the share behind `token`, or for what it shares
    /// openly, and takes what `choose` picks.
    ///
    /// `state` remembers what came, so that a second attempt brings only the
    /// rest. If the answer is another delivery than the one asked for, it stops
    /// with [`Error::DeliveryGone`]: the person may have these files already, and
    /// says whether to go on with [`FetchOptions::accept_new_delivery`].
    ///
    /// If the other peer can't share, or can't check the token, it fails before
    /// anything is asked for (§4.4).
    pub async fn fetch(
        mut self,
        state: &Arc<State>,
        token: Option<&Secret>,
        options: FetchOptions,
        choose: impl FnOnce(Incoming) -> BoxFuture<Chosen> + Send + 'static,
    ) -> Result<ReceiveReport, Error> {
        if self.hub.persistent() {
            let session = self.keep_outbound()?;
            let report = session.fetch(state, token, options, choose).await;
            session.end().await;
            return report;
        }
        let (hub, control) = (&self.hub, &mut self.control);
        let fetching = async {
            hub.can_fetch(token).await?;
            hub.fetch(control, state, token, options, Box::new(choose))
                .await
        };
        let fetched = alone(&hub.conn, Box::pin(fetching)).await;
        let report = fetched.map_err(|error| close(&hub.conn, error))?;
        // Unless the file sender ended it first, as it should.
        match &report.error {
            Some(error) if broken(error) => protocol_error(&hub.conn),
            _ => hub.conn.close(Close::Done.into(), b""),
        }
        Ok(report)
    }
}

impl Hub {
    /// Whether the session can do all that a `fetch` needs (§4.4).
    pub(super) async fn can_fetch(&self, token: Option<&Secret>) -> Result<(), Error> {
        let cannot = |_| Error::Unsupported("sharing files this way, so this can't be fetched");
        let needed = self.negotiated.require(capability::FETCH);
        needed.map_err(cannot)?;
        self.ready(token).await
    }

    /// Asks for a share on `control`, and takes what `choose` picks. The caller
    /// ends the operation.
    pub(super) async fn fetch(
        &self,
        control: &mut Control,
        state: &Arc<State>,
        token: Option<&Secret>,
        options: FetchOptions,
        choose: Choose,
    ) -> Result<ReceiveReport, Error> {
        let peer = self.negotiated.peer().to_string();
        // Not that of v1, whose deliveries are others.
        let unfinished = options.carry_on.then(|| {
            let token = token.map(Secret::id).unwrap_or_default();
            format!("fetching-v2-{token}-{peer}")
        });
        let mut wanted = options.delivery_id.clone();
        if let (Some(key), None) = (&unfinished, &wanted) {
            wanted = state.get(key)?;
        }
        let transfer_id = new_id();
        self.claim(&transfer_id);
        let stream = control.number();
        let proof = |token| self.proof(token, Operation::Fetch, stream, &transfer_id);
        let auth = token.map(proof);
        let fetch = Fetch {
            auth: auth.transpose()?,
            delivery_id: wanted.clone(),
            transfer_id,
        };
        if !fetch.valid() {
            return Err(Error::Invalid("this is no delivery id".into()));
        }
        // A person may take time to allow it. The device can leave the LAN
        // meanwhile without the connection reporting a new path.
        let routes = self.negotiated.routes();
        let offer = tokio::select! {
            biased;
            offer = answer(control, &fetch) => offer?,
            () = options.cancel.cancelled() => return Err(Error::Cancelled),
            error = lost(&self.conn, &self.ours, |path| routes.control_on(path), None) => return Err(error),
            () = n0_future::time::sleep(ANSWER) => return Err(Error::Timeout),
        };
        let other = wanted.is_some_and(|id| id != offer.delivery());
        let previews = options.previews.clone();
        let host = Choosing {
            state: state.clone(),
            choose: Mutex::new(Some(choose)),
            unfinished,
            cancel: options.cancel.clone(),
            events: options.events,
            asked: AtomicBool::new(false),
            report: Mutex::default(),
            applies: self.applies.clone(),
        };
        let paths = self.conn.paths();
        let nearby = paths.iter().any(|path| is_local(&path.remote));
        let mut serving = Serving {
            conn: &self.conn,
            control,
            streams: self.streams(&fetch.transfer_id),
            me: &self.me,
            host: &host,
            slot: &self.slot,
            // This side asked for it, so no code invited it.
            number: None,
            nearby: watch::channel(nearby).1,
            route: &self.ours,
            fetching: true,
            initiator: self.initiator,
            wanted: previews.as_ref(),
        };
        let (reason, error) = if other && !options.accept_new_delivery {
            host.forget()?;
            (DeclineReason::UserDeclined, Error::DeliveryGone)
        } else {
            let handled = {
                let running = serving.offered(offer, &self.negotiated, None);
                tokio::pin!(running);
                tokio::select! {
                    biased;
                    handled = &mut running => handled,
                    () = options.cancel.cancelled() => {
                        // From then on the transfer itself hears of it.
                        if !host.asked.load(Ordering::Relaxed) {
                            return Err(Error::Cancelled);
                        }
                        running.await
                    }
                }
            };
            if let Some(mut report) = lock(&host.report).take() {
                report.error = report.error.or(handled.err());
                if report.arrived() {
                    host.forget()?;
                }
                return Ok(report);
            }
            match handled? {
                Handled::Declined(_) if host.cancel.is_cancelled() => {
                    (DeclineReason::UserDeclined, Error::Cancelled)
                }
                Handled::Declined(reason) => {
                    if reason == DeclineReason::DeliveryConflict {
                        host.forget()?;
                    }
                    (reason, Error::Declined(reason))
                }
                // The file sender took its offer back.
                Handled::Over => return Err(Error::Cancelled),
                Handled::Lost | Handled::Refused => {
                    let why = self.conn.close_reason();
                    let gone = || Error::Connection("the other peer hung up".into());
                    return Err(why.map_or_else(gone, Error::connection));
                }
            }
        };
        serving.decline(Some(fetch.transfer_id), reason).await?;
        if !self.persistent() {
            // It must arrive before the connection goes.
            control.finish();
            let _ = n0_future::time::timeout(Duration::from_secs(5), control.drained()).await;
        }
        Err(error)
    }
}

/// The `offer`, or its first page, that answers `fetch`.
async fn answer(control: &mut Control, fetch: &Fetch) -> Result<Offer, Error> {
    control.say(&Message::Fetch(fetch.clone())).await?;
    let id = &fetch.transfer_id;
    loop {
        match control.hear().await? {
            Message::Offer(offer)
                if offer.transfer_id == *id
                    && offer.auth.is_none()
                    && offer.page_index.unwrap_or(0) == 0 =>
            {
                return Ok(offer);
            }
            Message::Decline(d) if d.transfer_id.as_ref() == Some(id) => {
                return Err(Error::Declined(d.reason));
            }
            // Its person is being asked.
            Message::Progress(p) if p.transfer_id == *id => {}
            _ => return Err(Error::Unexpected),
        }
    }
}

/// The app of a peer that fetches, as the receiver of any offer sees it.
struct Choosing {
    state: Arc<State>,
    choose: Mutex<Option<Choose>>,
    /// Where the delivery is remembered until it is whole.
    unfinished: Option<String>,
    cancel: Cancel,
    events: Events,
    /// Whether the app was asked, or heard the end. Before that nothing has to
    /// be put in order.
    asked: AtomicBool,
    report: Mutex<Option<ReceiveReport>>,
    applies: Vec<&'static str>,
}

impl Choosing {
    fn forget(&self) -> Result<(), Error> {
        if let Some(key) = &self.unfinished {
            self.state.storage().remove(key)?;
        }
        Ok(())
    }
}

impl Host for Choosing {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn metadata(&self) -> Vec<&'static str> {
        self.applies.clone()
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        self.asked.store(true, Ordering::Relaxed);
        let choose = lock(&self.choose).take();
        let (state, unfinished) = (self.state.clone(), self.unfinished.clone());
        let (cancel, events) = (self.cancel.clone(), self.events.clone());
        Box::pin(async move {
            let choose = choose.ok_or(DeclineReason::Internal)?;
            let delivery = offer.delivery_id.clone();
            let (items, destination) = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DeclineReason::UserDeclined),
                chosen = choose(offer) => chosen?,
            };
            // Kept before the first byte, so a crash loses nothing.
            if let Some(key) = &unfinished {
                let put = state.put(key, &delivery);
                put.map_err(|_| DeclineReason::Internal)?;
            }
            Ok(Accepted {
                items: Some(items.into_iter().map(|item| item.id).collect()),
                destination,
                cancel,
                events,
            })
        })
    }

    fn received(&self, report: ReceiveReport) {
        self.asked.store(true, Ordering::Relaxed);
        *lock(&self.report) = Some(report);
    }
}
