//! Leaves a connection whose relay died, so that the next attempt can take
//! another relay.
//!
//! A connection stays on the relay it began on, and QUIC waits 30 s for that
//! one. iroh also sends each new connection to the same peer there as long as
//! one is open. So a silent connection has to end first. It ends only when
//! another relay works: a slow relay, or a device whose own network is away for
//! a while, is silent too, and there the connection goes on afterwards.

use std::time::Duration;

use iroh::{EndpointAddr, RelayUrl, TransportAddr, Watcher};
use n0_future::task::AbortOnDropHandle;
use n0_future::time::sleep;

use crate::connection::{Connection, WeakConnection};
use crate::node::Node;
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
    conn: WeakConnection,
    heard: u64,
    moved: u64,
    quiet: Duration,
    idle: Duration,
}

impl Watched {
    /// Waits for the next look. Gives the relay that is asked, and how long a
    /// silence there makes it suspect. `None` once the connection is over.
    async fn look(&mut self) -> Option<Option<(RelayUrl, Duration)>> {
        sleep(LOOK).await;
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
        let asked = relayed.filter(|_| conn.probe().is_some());
        if asked.is_none() {
            self.quiet = Duration::ZERO;
        }
        Some(asked.map(|(relay, far)| (relay, SILENT.max(far * ROUND_TRIPS))))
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

/// Ends `conn` once its relay is dead and another one works. `dialled` is where
/// this side dialled the peer; `None` if the peer dialled.
///
/// The side that dialled asks whether the peer answers over the other relays.
/// The other side asks whether it can reach itself over its home relay. If not,
/// it has the relays measured, and iroh finds it another home.
pub(crate) fn watch(node: &Node, conn: &Connection, dialled: Option<EndpointAddr>) {
    let (me, dialer) = (node.endpoint().id(), node.dialer.clone());
    let mut homes = node.endpoint().home_relay_status();
    let doubt = node.doubt.clone();
    let mut watched = Watched {
        conn: conn.weak_handle(),
        heard: 0,
        moved: 0,
        quiet: Duration::ZERO,
        idle: Duration::ZERO,
    };
    tokio::spawn(async move {
        let mut home = None;
        let mut asked: Option<AbortOnDropHandle<()>> = None;
        while let Some(look) = watched.look().await {
            let homes = homes.get();
            if watched.quiet.is_zero() {
                home = homes.first().map(|status| status.url().clone());
            }
            // It asks early, so that the answer is there in time.
            let Some((relay, limit)) = look.filter(|(_, limit)| watched.quiet >= *limit / 2) else {
                asked = None;
                continue;
            };
            let to = match &dialled {
                Some(addr) => {
                    let others = addr.relay_urls().filter(|url| **url != relay).cloned();
                    EndpointAddr::from_parts(addr.id, others.map(TransportAddr::Relay))
                }
                None if home.as_ref() == Some(&relay) => {
                    EndpointAddr::new(me).with_relay_url(relay.clone())
                }
                // iroh does not measure to replace a relay that is not its home.
                None => continue,
            };
            let ask = || {
                let dialer = dialer.clone();
                AbortOnDropHandle::new(tokio::spawn(async move { dialer.answers(to).await }))
            };
            let answered = asked.get_or_insert_with(ask).is_finished();
            if watched.quiet < limit {
                continue;
            }
            let works = if dialled.is_some() {
                answered
            } else if answered {
                false
            } else {
                doubt.notify_one();
                homes.iter().any(|s| s.is_connected() && *s.url() != relay)
            };
            if works && let Some(conn) = watched.conn.upgrade() {
                conn.close(Close::Done.into(), b"");
            }
        }
    });
}
