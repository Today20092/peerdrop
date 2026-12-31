//! Leaves a connection whose relay died, so that the next attempt can take
//! another relay.
//!
//! A connection stays on the relay it began on, and QUIC waits 30 s for that
//! one. iroh also sends each new connection to the same peer there as long as
//! one is open. So a silent connection has to end first. It ends only when
//! another relay works: a slow relay, or a device whose own network is away for
//! a while, is silent too, and there the connection goes on afterwards.

use std::collections::BTreeMap;
use std::time::Duration;

use iroh::endpoint::RelayStatus;
use iroh::{EndpointAddr, RelayUrl, TransportAddr, Watcher};
use n0_future::task::AbortOnDropHandle;
use n0_future::time::sleep;

use crate::connection::{Connection, WeakConnection};
use crate::dial::Dialer;
use crate::node::Node;
use crate::serve::Server;
use crate::v2::Close;

/// How often to ask the peer for a sign of life.
const LOOK: Duration = Duration::from_millis(250);
/// Without one for this long, or this many round trips, the relay may be dead.
const SILENT: Duration = Duration::from_secs(2);
const ROUND_TRIPS: u32 = 4;
/// A session on which no file moved for this long is not asked.
const IDLE: Duration = Duration::from_secs(30);

/// What a connection did since the last look.
struct Watched {
    id: usize,
    conn: WeakConnection,
    heard: u64,
    moved: u64,
    quiet: Duration,
    idle: Duration,
}

/// A relay that a connection hears nothing from, for long enough to ask.
struct Suspect {
    relay: RelayUrl,
    /// It has been silent for so long that it may be dead.
    dead: bool,
    /// How long an answer over it may take.
    patience: Duration,
}

impl Watched {
    /// It asks nothing until something moves on `conn` from here on.
    fn new(conn: &Connection) -> Option<Self> {
        let mut watched = Self {
            id: conn.stable_id(),
            conn: conn.weak_handle(),
            heard: 0,
            moved: 0,
            quiet: Duration::ZERO,
            idle: Duration::ZERO,
        };
        watched.look()?;
        watched.idle = IDLE;
        Some(watched)
    }

    /// `None` once the connection is over.
    fn look(&mut self) -> Option<Option<Suspect>> {
        let conn = self.conn.upgrade()?;
        if conn.close_reason().is_some() {
            return None;
        }
        let stats = conn.iroh()?.stats();
        let moved = stats.frame_rx.stream + stats.frame_tx.stream;
        self.idle = since(self.idle, moved != self.moved);
        self.quiet = since(self.quiet, stats.udp_rx.datagrams != self.heard);
        (self.moved, self.heard) = (moved, stats.udp_rx.datagrams);
        let relayed = only_relay(&conn).filter(|_| self.idle < IDLE);
        // One that cannot be asked may well be silent.
        let Some((relay, far)) = relayed.filter(|_| conn.probe().is_some()) else {
            self.quiet = Duration::ZERO;
            return Some(None);
        };
        let limit = SILENT.max(far * ROUND_TRIPS);
        // It is asked early, so that the answer is there in time.
        Some((self.quiet >= limit / 2).then(|| Suspect {
            relay,
            dead: self.quiet >= limit,
            patience: (SILENT / 2).max(far * ROUND_TRIPS),
        }))
    }

    /// The peer takes this for a lost connection, as it does the timeout.
    fn leave(&self) {
        if let Some(conn) = self.conn.upgrade() {
            conn.close(Close::Done.into(), b"");
        }
    }
}

/// Counted in looks, so that the time a device sleeps is not in it.
fn since(before: Duration, now: bool) -> Duration {
    if now { Duration::ZERO } else { before + LOOK }
}

/// The relay that carries `conn` and its round trip, if there is no direct way.
fn only_relay(conn: &Connection) -> Option<(RelayUrl, Duration)> {
    let mut only = None;
    for path in conn.paths() {
        let TransportAddr::Relay(url) = path.remote else {
            return None;
        };
        if path.selected || only.is_none() {
            only = Some((url, path.rtt));
        }
    }
    only
}

/// Asks until the peer answers over a relay in `to`.
struct Question {
    answered: AbortOnDropHandle<()>,
    age: Duration,
}

impl Question {
    fn ask(dialer: &Dialer, to: EndpointAddr) -> Self {
        let dialer = dialer.clone();
        let answers = async move { dialer.answers(to).await };
        Self {
            answered: AbortOnDropHandle::new(tokio::spawn(answers)),
            age: Duration::ZERO,
        }
    }
}

/// Ends `conn`, which this side dialled at `addr`, once its relay is silent and
/// the peer answers over another one of `addr`.
pub(crate) fn watch_dialled(node: &Node, conn: &Connection, addr: EndpointAddr) {
    let dialer = node.dialer.clone();
    let Some(mut watched) = Watched::new(conn) else {
        return;
    };
    tokio::spawn(async move {
        let mut asked: Option<Question> = None;
        loop {
            sleep(LOOK).await;
            let Some(look) = watched.look() else {
                return;
            };
            let Some(Suspect { relay, dead, .. }) = look else {
                asked = None;
                continue;
            };
            let question = asked.get_or_insert_with(|| {
                let others = addr.relay_urls().filter(|url| **url != relay).cloned();
                let to = EndpointAddr::from_parts(addr.id, others.map(TransportAddr::Relay));
                Question::ask(&dialer, to)
            });
            if dead && question.answered.is_finished() {
                watched.leave();
            }
        }
    });
}

/// Watches the connections that `server` serves, until dropped. A stranger's is
/// not among them before the host took something from it.
///
/// Of a silent home relay it asks one question for all of them: can this side
/// reach itself there? If not, it has the relays measured, and iroh finds it
/// another home. Then the connections over the old one end.
pub(crate) fn watch_served(node: &Node, server: &Server) -> AbortOnDropHandle<()> {
    let (me, dialer) = (node.endpoint().id(), node.dialer.clone());
    let mut homes = node.endpoint().home_relay_status();
    let (server, doubt) = (server.clone(), node.doubt.clone());
    AbortOnDropHandle::new(tokio::spawn(async move {
        // Each with the home relay when the peer was last heard.
        let mut all: Vec<(Watched, Option<RelayUrl>)> = Vec::new();
        let mut asked = BTreeMap::<RelayUrl, Question>::new();
        loop {
            sleep(LOOK).await;
            let homes = homes.get();
            for conn in server.known() {
                if all.iter().all(|(old, _)| old.id != conn.stable_id())
                    && let Some(new) = Watched::new(&conn)
                {
                    all.push((new, None));
                }
            }
            let mut suspects = Vec::new();
            for question in asked.values_mut() {
                question.age += LOOK;
            }
            all.retain_mut(|(watched, home)| {
                let Some(look) = watched.look() else {
                    return false;
                };
                if watched.quiet.is_zero() {
                    *home = homes.first().map(|status| status.url().clone());
                }
                // iroh does not measure to replace a relay that is not its home.
                let Some(suspect) = look.filter(|at| home.as_ref() == Some(&at.relay)) else {
                    return true;
                };
                // An answer from before this silence says nothing.
                let old = |q: &Question| q.answered.is_finished() && q.age > watched.quiet;
                if asked.get(&suspect.relay).is_none_or(old) {
                    let to = EndpointAddr::new(me).with_relay_url(suspect.relay.clone());
                    asked.insert(suspect.relay.clone(), Question::ask(&dialer, to));
                }
                let question = &asked[&suspect.relay];
                // Another peer's silence may have asked it only just now.
                let unanswered =
                    !question.answered.is_finished() && question.age >= suspect.patience;
                if suspect.dead && unanswered {
                    let another = |s: &RelayStatus| *s.url() != suspect.relay;
                    if homes.iter().any(|s| s.is_connected() && another(s)) {
                        watched.leave();
                    } else {
                        // Not kept for later, when another relay may be the home.
                        doubt.notify_waiters();
                    }
                }
                suspects.push(suspect.relay);
                true
            });
            asked.retain(|relay, _| suspects.contains(relay));
        }
    }))
}
