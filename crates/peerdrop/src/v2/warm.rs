//! The sessions that a [`Node`](crate::Node) keeps open for the next transfer
//! to the same peer: one for each, and each only for the node that opened it.
//! So its key and its route policy are those of the next transfer too.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use iroh::EndpointId;
use tokio::time::{Instant, sleep, timeout};

use super::Session;
use super::client::close;
use super::persistent::{Hub, Persistent, round_trip};
use super::route::{Ours, reached};
use crate::connection::Connection;
use crate::control::Error;
use crate::lan::Lan;
use crate::state::{State, lock};

/// How long a session waits for its next transfer. An open one saves some round
/// trips, but holds one of the other peer's 64 places.
const IDLE: Duration = Duration::from_secs(60);
/// One whose peer answered this recently is not asked for a sign of life. Use
/// proves nothing: a send may hang on a peer that is gone.
const SURE: Duration = Duration::from_secs(5);
/// The least time that the other peer has for that sign. QUIC itself takes 30 s
/// to give up.
const ANSWER: Duration = Duration::from_secs(1);
/// How often to look whether a session still is good for another transfer.
const LOOK: Duration = Duration::from_secs(1);

/// shortcut: as many peers as were sent to within `IDLE`; add a limit if an app
/// sends to hundreds of them.
#[derive(Debug, Default)]
pub(crate) struct Warm(Mutex<HashMap<EndpointId, Kept>>);

#[derive(Debug)]
struct Kept {
    session: Persistent,
    /// The local networks of this device when it was opened.
    on: Lan,
    /// When it last carried something, or was given out for that.
    used: Instant,
    /// When the peer last gave a sign of life.
    heard: Instant,
}

impl Kept {
    fn is(&self, session: &Persistent) -> bool {
        Arc::ptr_eq(&self.session.hub, &session.hub)
    }

    fn good(&self) -> bool {
        self.session.hub.is_open() && self.used.elapsed() < IDLE && Lan::now().bindable() == self.on
    }
}

impl Warm {
    /// Keeps `session`, which the node with the route `ours` opened.
    pub(crate) fn keep(
        self: &Arc<Self>,
        session: Session,
        ours: &Ours,
        state: &Arc<State>,
    ) -> Result<Persistent, Error> {
        let hub = &session.hub;
        let refused = if !hub.ours.strays.same(&ours.strays) {
            Some("another node opened that session")
        } else if hub.number.is_some() {
            Some("a code lets a device send once")
        } else {
            None
        };
        if let Some(why) = refused {
            return Err(close(&hub.conn, Error::Invalid(why.into())));
        }
        let session = session.trusting(state)?.keep_outbound()?;
        let peer = session.negotiated().peer();
        let kept = Kept {
            session: session.clone(),
            on: Lan::now().bindable(),
            used: Instant::now(),
            heard: Instant::now(),
        };
        lock(&self.0).insert(peer, kept);
        tokio::spawn(watch(
            Arc::downgrade(self),
            peer,
            Arc::downgrade(&session.hub),
        ));
        Ok(session)
    }

    /// The session with `peer`, if the next transfer may use it.
    pub(crate) async fn get(&self, state: &State, peer: EndpointId) -> Option<Persistent> {
        let (session, silent) = {
            let all = lock(&self.0);
            let kept = all.get(&peer)?;
            (kept.session.clone(), kept.heard.elapsed())
        };
        let hub = &session.hub;
        let routes = hub.negotiated.routes();
        let allowed = |path| routes.control_on(path) && routes.payload_on(path);
        let usable = reached(&hub.conn, &hub.ours, Duration::ZERO, allowed).await
            && hub.same_trust(state)
            && (silent < SURE || answers(&hub.conn).await);
        let mut all = lock(&self.0);
        let kept = all.get_mut(&peer).filter(|kept| kept.is(&session))?;
        if usable && kept.good() {
            kept.used = Instant::now();
            if silent >= SURE {
                kept.heard = kept.used;
            }
            return Some(session);
        }
        all.remove(&peer);
        None
    }

    /// Ends what waits, once nothing runs on it.
    pub(crate) fn clear(&self) {
        lock(&self.0).clear();
    }
}

/// Lets go of a session that is no good for another transfer. What still runs
/// on it ends first.
async fn watch(all: Weak<Warm>, peer: EndpointId, hub: Weak<Hub>) {
    loop {
        sleep(LOOK).await;
        let Some(all) = all.upgrade() else {
            return;
        };
        let mut all = lock(&all.0);
        let this = |kept: &&mut Kept| Arc::as_ptr(&kept.session.hub) == hub.as_ptr();
        let Some(kept) = all.get_mut(&peer).filter(this) else {
            return;
        };
        if kept.session.hub.is_busy() {
            kept.used = Instant::now();
        }
        if !kept.good() {
            all.remove(&peer);
            return;
        }
    }
}

/// Whether the other peer is still there. A device that fell asleep or left the
/// network says no goodbye.
async fn answers(conn: &Connection) -> bool {
    // The system ends a TCP connection by itself, and has no such question.
    let Some(before) = conn.probe() else {
        return true;
    };
    let mut wait = Duration::from_millis(5);
    let asking = async {
        loop {
            sleep(wait).await;
            // QUIC may hold back the answer to one packet, and not that to two.
            if conn.probe() != Some(before) {
                return;
            }
            wait *= 2;
        }
    };
    let within = ANSWER.max(round_trip(conn) * 3);
    timeout(within, asking).await.is_ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc;

    use tokio::sync::watch;

    use super::super::persistent::Answers;
    use super::super::session::Control;
    use super::super::{Hello, Message, Negotiated, RoutePolicy};
    use super::*;
    use crate::link::{Link, Mode};
    use crate::state::Memory;
    use crate::{Node, NodeOptions};

    const SOON: Duration = Duration::from_secs(20);

    /// Takes every session, and declines what comes on it.
    async fn serve(node: Node) {
        while let Some(incoming) = node.endpoint().accept().await {
            let me = node.id();
            tokio::spawn(async move {
                let conn = Connection::from(incoming.await.unwrap());
                let mut control = Control::accept(&conn).await.unwrap();
                let Message::Hello(theirs) = control.reply().await.unwrap() else {
                    panic!("no hello");
                };
                let ours = Hello::ours(None);
                control.say(&Message::Hello(ours.clone())).await.unwrap();
                let negotiated = Negotiated::new(conn.remote_id(), ours, theirs);
                control.greeted(&negotiated);
                let hub = Hub::new(conn, me, negotiated, Ours::default(), false);
                hub.slot.keep();
                let nearby = watch::channel(false).1;
                let side = Answers { host: None, nearby };
                let _ = hub.run(control, side, None).await;
            });
        }
    }

    /// A peer on a thread of its own, which stands still from the word on until
    /// the sender of it is gone: as a device that falls asleep.
    fn peer() -> (Link, mpsc::Sender<()>) {
        let (tell, link) = mpsc::channel();
        let (sleep_now, asleep) = mpsc::channel();
        std::thread::spawn(move || {
            let mut runtime = tokio::runtime::Builder::new_current_thread();
            runtime.enable_all().build().unwrap().block_on(async {
                let node = Node::start(NodeOptions::default()).await.unwrap();
                tell.send(node.link(Mode::Push, None).await).unwrap();
                tokio::spawn(serve(node));
                while let Err(mpsc::TryRecvError::Empty) = asleep.try_recv() {
                    sleep(Duration::from_millis(5)).await;
                }
                let _ = asleep.recv();
            });
        });
        (link.recv().unwrap(), sleep_now)
    }

    async fn node(key: u8, route_policy: RoutePolicy) -> Node {
        let options = NodeOptions {
            key: Some([key; 32]),
            route_policy,
            ..NodeOptions::default()
        };
        Node::start(options).await.unwrap()
    }

    async fn keep(node: &Node, state: &Arc<State>, link: &Link) -> Persistent {
        let session = node.connect_v2(link, SOON, None).await.unwrap();
        node.keep_warm(session, state).unwrap()
    }

    fn unused_for(node: &Node, time: Duration) {
        for kept in lock(&node.warm.0).values_mut() {
            kept.used = Instant::now().checked_sub(time).unwrap();
            kept.heard = kept.used;
        }
    }

    /// Waits until nothing is kept and no task looks after it.
    async fn nothing_left(node: &Node) {
        let ended = async {
            while Arc::weak_count(&node.warm) > 0 {
                sleep(LOOK / 10).await;
            }
        };
        timeout(SOON, ended).await.unwrap();
        assert!(lock(&node.warm.0).is_empty());
    }

    #[tokio::test]
    async fn a_session_serves_only_the_node_and_the_pairing_that_it_was_opened_for() {
        let state = Arc::new(State::new(Memory::default()));
        let (link, _awake) = peer();
        let wide = node(1, RoutePolicy::Auto).await;
        let first = keep(&wide, &state, &link).await;
        let again = wide.warm(&state, &link.peer).await.unwrap();
        assert!(Arc::ptr_eq(&first.hub, &again.hub));

        // The same key under a narrower policy, and another key.
        for other in [
            node(1, RoutePolicy::LocalOnly).await,
            node(2, RoutePolicy::Auto).await,
        ] {
            assert!(other.warm(&state, &link.peer).await.is_none());
            let session = wide.connect_v2(&link, SOON, None).await.unwrap();
            let refused = other.keep_warm(session, &state);
            assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
            assert!(other.warm(&state, &link.peer).await.is_none());
            other.close().await;
        }
        let mut coded = wide.connect_v2(&link, SOON, None).await.unwrap();
        coded.hub.number = Some("064-096".into());
        assert!(wide.keep_warm(coded, &state).is_err());

        // Paired since, and unpaired since.
        state.import_paired(link.clone(), "Peer", 1).unwrap();
        assert!(wide.warm(&state, &link.peer).await.is_none());
        keep(&wide, &state, &link).await;
        assert!(wide.warm(&state, &link.peer).await.is_some());
        assert!(state.unpair(&link.peer).unwrap());
        assert!(wide.warm(&state, &link.peer).await.is_none());
        wide.close().await;
    }

    #[tokio::test]
    async fn an_unused_session_ends_by_itself_and_leaves_no_task() {
        let state = Arc::new(State::new(Memory::default()));
        let (link, _awake) = peer();
        let node = node(1, RoutePolicy::Auto).await;
        let session = keep(&node, &state, &link).await;
        let conn = session.hub.conn.clone();
        {
            let _running = session.hub.slots.acquire().await.unwrap();
            unused_for(&node, IDLE);
            sleep(LOOK * 2).await;
            assert!(node.warm(&state, &link.peer).await.is_some(), "in use");
        }
        // A second one takes its place.
        keep(&node, &state, &link).await;
        drop(session);
        timeout(SOON, conn.closed()).await.unwrap();
        let conn = node
            .warm(&state, &link.peer)
            .await
            .unwrap()
            .hub
            .conn
            .clone();
        unused_for(&node, IDLE);
        timeout(SOON, conn.closed()).await.unwrap();
        nothing_left(&node).await;

        let conn = keep(&node, &state, &link).await.hub.conn.clone();
        node.close().await;
        assert!(conn.close_reason().is_some());
        nothing_left(&node).await;
    }

    #[tokio::test]
    async fn a_peer_that_fell_asleep_is_not_waited_for() {
        let state = Arc::new(State::new(Memory::default()));
        let (link, sleep_now) = peer();
        let node = node(1, RoutePolicy::Auto).await;
        let session = keep(&node, &state, &link).await;
        unused_for(&node, SURE);
        assert!(node.warm(&state, &link.peer).await.is_some(), "awake");
        sleep_now.send(()).unwrap();
        sleep(Duration::from_millis(100)).await;
        unused_for(&node, SURE);
        // Also not while a send that it left hanging still runs.
        let _stuck = session.hub.slots.acquire().await.unwrap();
        sleep(LOOK * 2).await;
        let start = Instant::now();
        assert!(node.warm(&state, &link.peer).await.is_none());
        assert!(start.elapsed() < ANSWER * 3, "{:?}", start.elapsed());
        assert!(session.hub.conn.close_reason().is_none(), "QUIC waits on");
    }
}
