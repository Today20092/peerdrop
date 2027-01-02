//! The WebRTC trial (interop/webrtc-trial/README.md): the page reaches the other
//! device over a data channel, and the usual QUIC connection runs inside it.

mod pipe;
mod signal;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, TransportAddr};
use js_sys::Uint8Array;
use n0_future::time::timeout;
use peerdrop::v2::{self, RoutePolicy};
use peerdrop::{Error, Host, Server};
use wasm_bindgen::prelude::*;

use crate::Peer;
use crate::host::WebHost;
use signal::{Details, Refusal};

/// For each of: agreeing, the data channel, and the connection inside it.
const PATIENCE: Duration = Duration::from_secs(20);

#[wasm_bindgen]
extern "C" {
    /// `trial-worker.js`. Every `id` is one data channel.
    pub type Bridge;
    /// This device's details: an offer, or the answer to `offer`.
    #[wasm_bindgen(method, catch)]
    async fn make(this: &Bridge, id: u32, offer: Option<String>) -> Result<JsValue, JsValue>;
    /// Ends once the channel is open. `answer` only for the side that offered.
    #[wasm_bindgen(method, catch)]
    async fn open(
        this: &Bridge,
        id: u32,
        answer: Option<String>,
        packet: &Closure<dyn FnMut(Uint8Array)>,
        gone: &Closure<dyn FnMut()>,
    ) -> Result<JsValue, JsValue>;
    /// Whether there is room for more now.
    #[wasm_bindgen(method, catch)]
    fn send(this: &Bridge, id: u32, packet: &[u8]) -> Result<bool, JsValue>;
    #[wasm_bindgen(method)]
    async fn room(this: &Bridge, id: u32);
    #[wasm_bindgen(method)]
    fn close(this: &Bridge, id: u32);
}

pub struct Trial {
    bridge: Bridge,
    on: Cell<bool>,
    route: Cell<RoutePolicy>,
    busy: Cell<bool>,
    next: Cell<u32>,
}

thread_local! {
    /// A worker runs one peer.
    static TRIAL: RefCell<Option<Rc<Trial>>> = const { RefCell::new(None) };
}

fn trial() -> Option<Rc<Trial>> {
    TRIAL.with_borrow(Clone::clone)
}

pub fn switched_on() -> Option<Rc<Trial>> {
    trial().filter(|trial| trial.on.get())
}

#[wasm_bindgen]
impl Peer {
    /// Before `start`. Also tells `worker.js` that this is the trial's engine.
    pub fn trial(bridge: Bridge) {
        let trial = Trial {
            bridge,
            on: false.into(),
            route: RoutePolicy::Auto.into(),
            busy: false.into(),
            next: 0.into(),
        };
        TRIAL.set(Some(Rc::new(trial)));
    }

    /// The person's switch. Refused under a route policy that this cannot keep.
    pub fn trial_switch(on: bool, route: &str) -> Result<(), JsError> {
        let trial = trial().ok_or_else(|| JsError::new("no trial"))?;
        trial.on.set(false);
        let route = serde_json::from_value(route.into())?;
        trial.route.set(route);
        if on {
            signal::allowed(route)?;
        }
        trial.on.set(on);
        Ok(())
    }
}

fn text(error: &JsValue) -> String {
    js_sys::Error::from(error.clone()).message().into()
}

fn failed(error: impl std::fmt::Display) -> Error {
    Error::Connection(error.to_string())
}

/// One way at a time may be in the making, as each costs the browser sockets.
struct Turn(Rc<Trial>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.busy.set(false);
    }
}

impl Trial {
    fn turn(self: &Rc<Self>) -> Result<Turn, Refusal> {
        if self.busy.replace(true) {
            return Err(Refusal::Busy);
        }
        Ok(Turn(self.clone()))
    }

    async fn details(&self, id: u32, offer: Option<&Details>) -> Result<Details, String> {
        let offer = offer.map(|d| serde_json::to_string(d).unwrap_or_default());
        let made = self.bridge.make(id, offer).await.map_err(|e| text(&e))?;
        let made = made.as_string().ok_or("no details")?;
        serde_json::from_str(&made).map_err(|e| e.to_string())
    }

    fn id(&self) -> u32 {
        self.next.replace(self.next.get() + 1)
    }

    /// An endpoint whose only way out is the data channel `id`. It has no relay.
    async fn direct(
        self: &Rc<Self>,
        endpoint: &Endpoint,
        peer: EndpointId,
        id: u32,
        answer: Option<&Details>,
    ) -> Result<Endpoint, Error> {
        let link = pipe::Link::default();
        let (inbox, lost) = (link.inbox.clone(), link.clone());
        let packet = Closure::new(move |packet: Uint8Array| inbox.push(packet.to_vec().into()));
        let gone = Closure::new(move || lost.close());
        let answer = answer.map(|d| serde_json::to_string(d).unwrap_or_default());
        let opening = timeout(PATIENCE, self.bridge.open(id, answer, &packet, &gone)).await;
        if !matches!(opening, Ok(Ok(_))) {
            self.bridge.close(id);
            return Err(Error::NoRoute("no direct way was found"));
        }
        let transport = pipe::Pipe {
            me: endpoint.id(),
            peer,
            link: link.clone(),
        };
        let builder = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .add_custom_transport(Arc::new(transport));
        let bound = crate::identified(builder, endpoint.secret_key().clone()).bind();
        let direct = bound.await.map_err(failed)?;
        let (trial, ending) = (self.clone(), direct.clone());
        wasm_bindgen_futures::spawn_local(async move {
            while let Some(bytes) = std::future::poll_fn(|cx| link.out.poll_pop(cx)).await {
                match trial.bridge.send(id, &bytes) {
                    Ok(true) => {}
                    Ok(false) => trial.bridge.room(id).await,
                    Err(_) => break, // closed
                }
            }
            link.close();
            trial.bridge.close(id);
            ending.close().await;
            drop((packet, gone)); // the channel called them until now
        });
        Ok(direct)
    }

    /// Ends the channel once the connection inside it is over.
    fn end_with(conn: &Connection, direct: Endpoint, link: impl FnOnce() + 'static) {
        let conn = conn.clone();
        wasm_bindgen_futures::spawn_local(async move {
            conn.closed().await;
            direct.close().await; // tells the other side first
            link();
        });
    }

    /// Never goes back to the relay: a failure is the result of the trial.
    pub async fn dial(
        self: &Rc<Self>,
        endpoint: &Endpoint,
        there: EndpointAddr,
    ) -> Result<Connection, Error> {
        let route = self.route.get();
        signal::allowed(route).map_err(failed)?;
        let (turn, id, peer) = (self.turn().map_err(failed)?, self.id(), there.id);
        let agreeing = timeout(PATIENCE, async {
            let conn = endpoint
                .connect(there, signal::ALPN)
                .await
                .map_err(failed)?;
            let (mut to, mut from) = conn.open_bi().await.map_err(failed)?;
            let mine = async || self.details(id, None).await;
            let theirs = signal::ask(&mut to, &mut from, route, mine).await;
            conn.close(0u32.into(), b"");
            theirs.map_err(failed)
        });
        let theirs = match agreeing.await.map_err(|_| Error::Timeout).flatten() {
            Ok(theirs) => theirs,
            Err(error) => {
                self.bridge.close(id);
                return Err(error);
            }
        };
        let direct = self.direct(endpoint, peer, id, Some(&theirs)).await?;
        drop(turn);
        let there = EndpointAddr::from_parts(peer, [TransportAddr::Custom(pipe::addr(peer))]);
        let conn = timeout(PATIENCE, direct.connect(there, v2::ALPN)).await;
        let trial = self.clone();
        match conn {
            Ok(Ok(conn)) => {
                Self::end_with(&conn, direct, move || trial.bridge.close(id));
                Ok(conn)
            }
            _ => {
                direct.close().await;
                self.bridge.close(id);
                Err(Error::NoRoute("the direct way carried no connection"))
            }
        }
    }

    /// The other side asked for a direct way on `conn`.
    async fn answer(
        self: Rc<Self>,
        endpoint: &Endpoint,
        conn: Connection,
        server: Server,
        host: Arc<WebHost>,
    ) -> Result<(), Error> {
        let (peer, id) = (conn.remote_id(), self.id());
        let turn = self.turn();
        let ready = match &turn {
            Ok(_) if self.on.get() => Ok(()),
            Ok(_) => Err(Refusal::Off),
            Err(why) => Err(*why),
        };
        let agreed = timeout(PATIENCE, async {
            let (mut to, mut from) = conn.accept_bi().await.map_err(failed)?;
            let mine = async |theirs: &Details| self.details(id, Some(theirs)).await;
            let result = signal::answer(&mut to, &mut from, self.route.get(), ready, mine).await;
            let _ = to.finish();
            conn.closed().await; // once the other side has the last message
            result.map_err(failed)
        });
        if let Err(error) = agreed.await.map_err(|_| Error::Timeout).flatten() {
            self.bridge.close(id);
            return Err(error);
        }
        let direct = self.direct(endpoint, peer, id, None).await?;
        drop(turn);
        let conn = timeout(PATIENCE, async { direct.accept().await?.await.ok() }).await;
        let Some(conn) = conn.ok().flatten().filter(|conn| conn.remote_id() == peer) else {
            direct.close().await;
            self.bridge.close(id);
            return Err(Error::NoRoute("the direct way carried no connection"));
        };
        let trial = self.clone();
        Self::end_with(&conn, direct, move || trial.bridge.close(id));
        server.serve(conn, &endpoint.id().to_string(), &*host).await
    }
}

/// As [`Server::accept`], and answers the calls of the trial.
// shortcut: no cap on handshakes, and nothing is recovered after a crash. Enough
// for a trial; a real version belongs in `Server::accept`.
pub async fn accept(endpoint: Endpoint, host: Arc<WebHost>) {
    endpoint.set_alpns(vec![v2::ALPN.to_vec(), signal::ALPN.to_vec()]);
    let server = Server::default();
    let me = endpoint.id().to_string();
    while let Some(incoming) = endpoint.accept().await {
        let (server, host, me, endpoint) =
            (server.clone(), host.clone(), me.clone(), endpoint.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let Ok(Ok(conn)) = timeout(PATIENCE, incoming).await else {
                return;
            };
            let _ = match trial() {
                Some(trial) if conn.alpn() == signal::ALPN => {
                    trial.answer(&endpoint, conn, server, host).await
                }
                _ => server.serve(conn, &me, &*host as &dyn Host).await,
            };
        });
    }
}
