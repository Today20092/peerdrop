use super::{Callback, Peer};
use acto::{AcTokioRuntime, ActoCell, ActoInput, ActoRef};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use tokio::time::sleep;

/// Added by PeerDrop: the most peers that are remembered. Anybody on the network
/// can make names up. Both the time one stays and the wait before this device
/// speaks grow with their number.
pub(super) const MOST_PEERS: usize = 256;

pub enum Input {
    Peers(BTreeMap<String, Peer>),
    GC,
    SizeSubscription(ActoRef<usize>),
}

fn gc(me: ActoRef<Input>, interval: Duration) {
    tokio::spawn(schedule_gc(me, interval));
}

async fn schedule_gc(me: ActoRef<Input>, interval: Duration) {
    sleep(interval).await;
    while !me.send(Input::GC) && !me.is_gone() {
        sleep(Duration::from_millis(10)).await;
    }
}

fn oldest(peers: &BTreeMap<String, Peer>) -> Option<String> {
    let oldest = peers.iter().min_by_key(|(_, peer)| peer.last_seen);
    oldest.map(|(id, _)| id.clone())
}

fn expired(peer: &Peer) -> Peer {
    Peer {
        last_seen: peer.last_seen,
        addrs: vec![],
        txt: Default::default(),
    }
}

pub async fn updater(
    mut ctx: ActoCell<Input, AcTokioRuntime>,
    tau: Duration,
    phi: f32,
    mut callback: Callback,
) {
    let gc_interval = tau * 12345 / 9999;
    gc(ctx.me(), gc_interval);

    let mut peers = BTreeMap::new();
    #[allow(clippy::mutable_key_type)]
    let mut subscribers = BTreeSet::<ActoRef<usize>>::new();
    while let ActoInput::Message(msg) = ctx.recv().await {
        match msg {
            Input::Peers(msg) => {
                for (id, peer) in msg {
                    // Added by PeerDrop: the one heard longest ago makes room.
                    // If it is still there, its next answer brings it back.
                    if peers.len() >= MOST_PEERS
                        && !peers.contains_key(&id)
                        && let Some(oldest) = oldest(&peers)
                        && let Some(gone) = peers.remove(&oldest)
                    {
                        callback(&oldest, &expired(&gone));
                    }
                    callback(&id, &peer);
                    if peers.insert(id, peer).is_none() {
                        for sub in &subscribers {
                            sub.send(peers.len());
                        }
                    }
                }
            }
            Input::GC => {
                gc(ctx.me(), gc_interval);
                if peers.is_empty() {
                    continue;
                }
                let now = Instant::now();
                // we send min(swarmsize, ceil(tau * phi)) per cadence
                let expected_frequency =
                    (tau.as_secs_f32() * phi).ceil().min(peers.len() as f32) / tau.as_secs_f32();
                let frequency_per_peer = expected_frequency / peers.len() as f32;
                // take per-peer cadence times three to account for jitter
                let per_peer_grace_period = Duration::from_secs_f32(3.0 / frequency_per_peer);
                peers.retain(|peer_id, peer| {
                    let age = now
                        .checked_duration_since(peer.last_seen)
                        .unwrap_or_default();
                    let keep = age < per_peer_grace_period;
                    if !keep {
                        callback(peer_id, &expired(peer));
                    }
                    keep
                });
                for sub in &subscribers {
                    sub.send(peers.len());
                }
            }
            Input::SizeSubscription(sub) => {
                subscribers.insert(sub);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Input, MOST_PEERS, schedule_gc, updater};
    use crate::mdns::swarm::Peer;
    use acto::{AcTokio, AcTokioRuntime, ActoCell, ActoHandle, ActoInput, ActoRuntime};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{Duration, Instant};
    use tokio::{sync::mpsc, time::timeout};

    #[tokio::test]
    async fn invented_peers_never_fill_more_than_the_table() {
        let runtime = AcTokio::from_handle("flood-test", tokio::runtime::Handle::current());
        let (seen, mut events) = mpsc::unbounded_channel();
        let callback = Box::new(move |id: &str, peer: &Peer| {
            let _ = seen.send((id.to_owned(), peer.is_expiry()));
        });
        let tau = Duration::from_secs(60);
        let actor = runtime.spawn_actor("updater", move |ctx| updater(ctx, tau, 2.5, callback));
        let peers = |ids: std::ops::Range<usize>| -> BTreeMap<String, Peer> {
            let peer = || Peer {
                last_seen: Instant::now(),
                addrs: vec![([10, 0, 0, 9].into(), 4433)],
                txt: Default::default(),
            };
            ids.map(|n| (format!("{n:05}"), peer())).collect()
        };
        for at in 0..8 {
            actor.me.send(Input::Peers(peers(at * 100..(at + 1) * 100)));
        }
        // A real one that comes after the flood is known at once.
        actor.me.send(Input::Peers(peers(90_000..90_001)));
        let mut known = BTreeSet::new();
        loop {
            let event = timeout(Duration::from_secs(5), events.recv()).await;
            let (id, gone) = event.expect("no event").expect("the updater ended");
            let last = id == "90000";
            if gone {
                known.remove(&id);
            } else {
                known.insert(id);
            }
            assert!(known.len() <= MOST_PEERS);
            if last {
                break;
            }
        }
        assert_eq!(known.len(), MOST_PEERS);
    }

    #[tokio::test]
    async fn gc_stops_after_the_receiver_is_gone() {
        let runtime = AcTokio::from_handle("gc-test", tokio::runtime::Handle::current());
        let (gc_tx, mut gc_rx) = mpsc::unbounded_channel();
        let actor = runtime.spawn_actor(
            "updater",
            move |mut ctx: ActoCell<Input, AcTokioRuntime>| async move {
                if let ActoInput::Message(Input::GC) = ctx.recv().await {
                    gc_tx.send(()).unwrap();
                }
            },
        );

        schedule_gc(actor.me.clone(), Duration::from_millis(1)).await;
        timeout(Duration::from_secs(1), gc_rx.recv())
            .await
            .expect("GC was not received")
            .expect("GC observer was dropped");
        timeout(Duration::from_secs(1), actor.handle.join())
            .await
            .expect("actor did not terminate")
            .expect("actor panicked");

        timeout(
            Duration::from_millis(100),
            schedule_gc(actor.me, Duration::from_millis(1)),
        )
        .await
        .expect("GC kept retrying after actor termination");
    }
}
