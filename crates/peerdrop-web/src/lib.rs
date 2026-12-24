//! A PeerDrop v2 peer for a web page. It runs in a worker, because only there
//! a page can write files of its own in place. `interop/web/peer` has the
//! JavaScript around it: `opfs.js` and `downloads.js` are the two stores, as
//! `store.rs` sees them.
#![cfg(target_family = "wasm")]

mod host;
mod source;
mod store;

use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::presets;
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

// Share the CLI's test adapter, compiled against this peer's wasm library.
#[cfg(feature = "kit-vectors")]
#[path = "../../peerdrop-cli/examples/kit_vectors.rs"]
mod kit_vectors;

/// Test builds only. Takes public fixture data, never a user's link.
#[cfg(feature = "kit-vectors")]
#[wasm_bindgen]
pub fn kit_vector(kind: &str, input: &str) -> Result<String, JsError> {
    let value = serde_json::from_str(input)?;
    let answer = kit_vectors::answer(kind, &value).unwrap_or_else(|| json!({"invalid":true}));
    Ok(answer.to_string())
}

/// How long a peer may take to answer a call.
const DIAL: Duration = Duration::from_secs(30);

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
        let builder = match relay {
            Some(relay) => {
                let relay: RelayUrl = relay.parse().map_err(wrong)?;
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::custom([relay]))
            }
            None => Endpoint::builder(presets::N0),
        };
        let mut provider = Arc::unwrap_or_clone(iroh::tls::default_provider());
        // WebAssembly has no AES hardware instructions, so software AES-GCM is the main CPU
        // bottleneck. Prefer ChaCha20-Poly1305 first (picked whenever this browser is the TLS
        // client, e.g. browser sends or browser-to-browser) and drop TLS13_AES_256_GCM_SHA384
        // (14 rounds) while keeping TLS13_AES_128_GCM_SHA256 (10 rounds, required by QUIC
        // Initial packets per RFC 9001; iroh 1.6 leaves ServerConfig::ignore_client_order false).
        const TLS13_AES_128_GCM_SHA256: u16 = 0x1301;
        const TLS13_AES_256_GCM_SHA384: u16 = 0x1302;
        const TLS13_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
        provider
            .cipher_suites
            .retain(|cs| u16::from(cs.suite()) != TLS13_AES_256_GCM_SHA384);
        provider
            .cipher_suites
            .sort_by_key(|cs| match u16::from(cs.suite()) {
                TLS13_CHACHA20_POLY1305_SHA256 => 0u8,
                TLS13_AES_128_GCM_SHA256 => 1u8,
                _ => 2u8,
            });
        let endpoint = builder
            .crypto_provider(Arc::new(provider))
            .secret_key(SecretKey::from_bytes(&key))
            .alpns(vec![v2::ALPN.to_vec()])
            .transport_config(v2::transport())
            .bind()
            .await
            .map_err(wrong)?;
        let tell = Tell(Arc::new(send_wrapper::SendWrapper::new(tell)));
        let store = store::Shared::new(store);
        let state = Arc::new(State::new(store.clone()));
        let max_bytes = max_bytes.map(|most| most as u64);
        let host = WebHost::new(state, store, name, open, max_bytes, tell.clone());
        let host = Arc::new(host);
        let (answering, serving) = (endpoint.clone(), host.clone());
        n0_future::task::spawn(async move { Server::default().accept(&answering, serving).await });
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
        let mut link = Link::new(self.endpoint.id().to_string(), Mode::Push);
        link.relays = addr.relay_urls().map(ToString::to_string).collect();
        Ok(v2::link::expose(&link))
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
        if !self.host.sending(&delivery, canceller.clone()) {
            return Err(JsError::new("invalid or active delivery id"));
        }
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

    /// Stop a transfer or only the items `ids`. Pass the `operation` of an
    /// incoming offer, or the delivery id of an outgoing transfer.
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
        // An end of a later library: the page knows no better word for it.
        _ => "unknown",
    }
    .to_owned()
}
