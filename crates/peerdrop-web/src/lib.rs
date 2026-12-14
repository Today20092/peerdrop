//! A PeerDrop v2 peer for a web page. It runs in a worker, because only there
//! a page can write files of its own in place. `interop/web/peer` has the
//! JavaScript around it: `store.js` says how a store looks from this side.
#![cfg(target_family = "wasm")]

mod host;
mod source;
mod store;

use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use js_sys::{Function, JsString};
use n0_future::time::timeout;
use peerdrop::link::{Link, Mode};
use peerdrop::state::State;
use peerdrop::v2::{self, PauseReason};
use peerdrop::wire::DeclineReason;
use peerdrop::{Canceller, SendEnd, SendOptions, Server};
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;

use host::{WebHost, progress};
use store::Store;

/// How long a peer may take to answer a call.
const DIAL: Duration = Duration::from_secs(30);
/// As in [`peerdrop::Node`]: a burst of loss must not end the connection.
const WINDOW: u32 = 2 << 20;

/// Tells the page what happens, as JSON.
#[derive(Clone)]
pub(crate) struct Tell(Arc<send_wrapper::SendWrapper<Function>>);

impl Tell {
    pub(crate) fn say(&self, event: &str, mut more: Value) {
        more["event"] = event.into();
        let _ = self
            .0
            .call1(&JsValue::NULL, &JsString::from(more.to_string()));
    }
}

#[wasm_bindgen]
pub struct Peer {
    endpoint: Endpoint,
    host: Arc<WebHost>,
    tell: Tell,
}

fn wrong(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

#[wasm_bindgen]
impl Peer {
    /// Starts to listen. `key` is this peer's identity, 32 random bytes. Without
    /// a `relay` it uses n0's public ones. Anyone with its link may offer files,
    /// if `open`, and `tell` hears of it. `max_bytes` is the most it takes at
    /// once.
    pub async fn start(
        key: Vec<u8>,
        relay: Option<String>,
        store: Store,
        name: String,
        open: bool,
        max_bytes: Option<f64>,
        tell: Function,
    ) -> Result<Peer, JsError> {
        let key = <[u8; 32]>::try_from(&key[..]).map_err(wrong)?;
        let transport = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(4u32.into())
            .stream_receive_window(WINDOW.into())
            .receive_window((4 * WINDOW).into())
            .send_window(WINDOW.into())
            .keep_alive_interval(Duration::from_secs(10))
            .build();
        let builder = match relay {
            Some(relay) => {
                let relay: RelayUrl = relay.parse().map_err(wrong)?;
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::custom([relay]))
            }
            None => Endpoint::builder(presets::N0),
        };
        let endpoint = builder
            .secret_key(SecretKey::from_bytes(&key))
            .alpns(vec![v2::ALPN.to_vec()])
            .transport_config(transport)
            .bind()
            .await
            .map_err(wrong)?;
        let tell = Tell(Arc::new(send_wrapper::SendWrapper::new(tell)));
        let store = store::Shared::new(store);
        let state = Arc::new(State::new(store.clone()));
        let max_bytes = max_bytes.map(|most| most as u64);
        let host = WebHost::new(state, store, name, open, max_bytes, tell.clone());
        let host = Arc::new(host);
        n0_future::task::spawn(serve(endpoint.clone(), host.clone()));
        Ok(Self {
            endpoint,
            host,
            tell,
        })
    }

    /// The link to send to this peer, once its relay answered.
    pub async fn link(&self) -> Result<String, JsError> {
        timeout(DIAL, self.endpoint.online())
            .await
            .map_err(|_| JsError::new("the relay does not answer"))?;
        let addr = self.endpoint.addr();
        Ok(v2::link::expose(&Link {
            peer: self.endpoint.id().to_string(),
            mode: Mode::Push,
            relays: addr.relay_urls().map(ToString::to_string).collect(),
            addrs: Vec::new(),
            hosts: Vec::new(),
            token: None,
        }))
    }

    /// The person's answer to an `asked` event. `ids` are the items they want.
    pub fn answer(&self, question: u32, accept: bool, ids: Option<Vec<String>>) {
        self.host.answer(question, accept.then_some(ids));
    }

    /// Sends `files`, which are `{path, file}` with a `File`, to the peer behind
    /// `link`. An `ended` event says what became of them. `delivery` is the same
    /// for every attempt at the same files.
    pub fn send(
        &self,
        link: &str,
        files: Vec<JsValue>,
        delivery: String,
        named: bool,
    ) -> Result<(), JsError> {
        let link = v2::link::parse(link).map_err(wrong)?;
        let peer: EndpointId = link.peer.parse().map_err(wrong)?;
        let mut addr = EndpointAddr::new(peer);
        for relay in &link.relays {
            addr = addr.with_relay_url(relay.parse().map_err(wrong)?);
        }
        if link.relays.is_empty() {
            // A page has no other way there than a relay. Both may use the same.
            for relay in self.endpoint.addr().relay_urls() {
                addr = addr.with_relay_url(relay.clone());
            }
        }
        let items = files.into_iter().map(source::outgoing);
        let items = items.collect::<Result<Vec<_>, _>>()?;
        let paths: Vec<_> = items.iter().filter_map(|o| o.item.path.clone()).collect();
        let canceller = Canceller::default();
        self.host.running(&delivery, canceller.clone());
        let (endpoint, host, tell) = (self.endpoint.clone(), self.host.clone(), self.tell.clone());
        n0_future::task::spawn(async move {
            let sending = async {
                let conn = timeout(DIAL, endpoint.connect(addr, v2::ALPN)).await;
                let conn = conn.map_err(|_| ("timeout".to_owned(), None))?;
                let conn = conn.map_err(|e| (e.to_string(), None))?;
                let profile = named.then(|| host.shown());
                let (me, profile) = (endpoint.id().to_string(), profile.as_ref());
                let session = match host.store.durable() {
                    true => v2::Session::open(conn, me, profile).await,
                    false => v2::Session::open_without_storage(conn, me, profile).await,
                };
                let options = SendOptions {
                    delivery_id: Some(delivery.clone()),
                    cancel: canceller.token(),
                    events: progress(&tell, &delivery),
                    ..SendOptions::default()
                };
                let session = session.map_err(refusal)?;
                let sent = session.send(items, link.token.as_ref(), options).await;
                sent.map_err(refusal)
            };
            let mut said = match sending.await {
                Ok(report) => {
                    let items = report.items.iter().filter_map(|sent| {
                        let path = sent.path.clone()?;
                        Some(json!({ "path": path, "end": end(sent.end) }))
                    });
                    json!({
                        "items": items.collect::<Vec<_>>(),
                        "declined": report.declined,
                        "cancelled": report.cancelled,
                        "error": report.error.map(|e| e.to_string()),
                    })
                }
                // Not even an offer was made.
                Err((error, declined)) => {
                    let items = paths
                        .iter()
                        .map(|path| json!({ "path": path, "end": end(SendEnd::NotDelivered) }));
                    json!({
                        "items": items.collect::<Vec<_>>(),
                        "declined": declined,
                        "error": error,
                    })
                }
            };
            host.over(&delivery);
            said["delivery"] = delivery.into();
            tell.say("ended", said);
        });
        Ok(())
    }

    /// The person stops a transfer, or only the items `ids`.
    pub fn cancel(&self, delivery: &str, ids: Option<Vec<String>>) {
        if let Some(canceller) = self.host.canceller(delivery) {
            match ids {
                Some(ids) => canceller.cancel_items(ids),
                None => canceller.cancel(),
            }
        }
    }

    /// The same, but what arrived is kept for the next attempt.
    pub fn pause(&self, delivery: &str, ids: Option<Vec<String>>) {
        if let Some(canceller) = self.host.canceller(delivery) {
            match ids {
                Some(ids) => canceller.pause_items(ids, PauseReason::UserPaused),
                None => canceller.pause(PauseReason::UserPaused),
            }
        }
    }
}

async fn serve(endpoint: Endpoint, host: Arc<WebHost>) {
    let (server, me) = (Server::default(), endpoint.id().to_string());
    while let Some(incoming) = endpoint.accept().await {
        let (server, me, host) = (server.clone(), me.clone(), host.clone());
        n0_future::task::spawn(async move {
            if let Ok(Ok(conn)) = timeout(Duration::from_secs(20), incoming).await {
                // A peer that breaks the rules only loses its connection.
                let _ = server.serve(conn, &me, &*host).await;
            }
        });
    }
}

/// What went wrong, and the reason if the other peer declined.
fn refusal(error: peerdrop::Error) -> (String, Option<DeclineReason>) {
    let declined = match error {
        peerdrop::Error::Declined(reason) => Some(reason),
        _ => None,
    };
    (error.to_string(), declined)
}

/// How an item ended, in the words of v2 §6.8.
fn end(end: SendEnd) -> String {
    match end {
        SendEnd::Saved => "saved",
        SendEnd::Received => "received",
        SendEnd::Skipped => "skipped",
        SendEnd::Cancelled => "cancelled",
        SendEnd::Paused => "paused",
        SendEnd::Unconfirmed => "unconfirmed",
        SendEnd::NotDelivered => "not_delivered",
        SendEnd::Failed(reason) => {
            let reason = serde_json::to_value(reason).unwrap_or_default();
            return format!("failed:{}", reason.as_str().unwrap_or("not_saved"));
        }
    }
    .to_owned()
}
