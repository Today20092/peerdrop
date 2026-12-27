//! The door of the relay: every connection comes in here and is copied to the
//! relay server on a loopback port, so that all traffic passes one rate and
//! one count. The relay server needs a real TCP stream, so the limits cannot
//! sit inside it.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::limits::{Bucket, Usage};

/// The bytes that are copied in one step.
const STEP: usize = 16 * 1024;

/// The most connections at once, in all and from one place. A device keeps one
/// open. Many devices can share a place, behind one router.
const CONNECTIONS: usize = 1024;
const FROM_ONE_PLACE: usize = 64;

/// How long the other side may still send once the relay server has ended a
/// connection. Closed at once, its last answer could get lost.
const LINGER: Duration = Duration::from_secs(5);

/// The open connections by where they come from.
#[derive(Default)]
pub struct Places(Mutex<HashMap<IpAddr, usize>>);

impl Places {
    /// A place for one more. `None`: there are too many.
    fn take(self: &Arc<Self>, from: IpAddr) -> Option<Place> {
        let from = match from.to_canonical() {
            // One device can have every address of its network.
            IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
            ip => ip,
        };
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let here = open.get(&from).copied().unwrap_or(0);
        // A proxy or a tunnel on this computer brings everybody from here.
        let crowded = here >= FROM_ONE_PLACE && !from.is_loopback();
        if crowded || open.values().sum::<usize>() >= CONNECTIONS {
            return None;
        }
        open.insert(from, here + 1);
        Some(Place(self.clone(), from))
    }
}

struct Place(Arc<Places>, IpAddr);

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(here) = open.get_mut(&self.1) {
            *here -= 1;
            if *here == 0 {
                open.remove(&self.1);
            }
        }
    }
}

pub struct Front {
    pub usage: Arc<Usage>,
    pub bucket: Bucket,
    /// Where the relay server listens.
    pub inner: SocketAddr,
    /// The connections that are open now.
    pub open: AtomicU64,
    pub places: Arc<Places>,
}

impl Front {
    /// Takes connections until `stop` says so. While the cap of the period is
    /// reached, or too many are open, each one is closed at once.
    pub async fn run(self: Arc<Self>, listener: TcpListener, mut stop: watch::Receiver<bool>) {
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = stop.changed() => return,
            };
            let Ok((outside, from)) = accepted else {
                // Out of file descriptors, most likely: wait for some to close.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            };
            if !self.usage.open() {
                continue;
            }
            let Some(place) = self.places.take(from.ip()) else {
                continue;
            };
            let front = self.clone();
            tokio::spawn(async move {
                front.open.fetch_add(1, Ordering::Relaxed);
                let _ = front.carry(outside).await;
                front.open.fetch_sub(1, Ordering::Relaxed);
                drop(place);
            });
        }
    }

    async fn carry(&self, outside: TcpStream) -> std::io::Result<()> {
        let inside = TcpStream::connect(self.inner).await?;
        let _ = (outside.set_nodelay(true), inside.set_nodelay(true));
        let (from_outside, to_outside) = outside.into_split();
        let (from_inside, to_inside) = inside.into_split();
        let mut full = self.usage.full();
        let both = async {
            let up = self.copy(from_outside, to_inside);
            tokio::pin!(up);
            let down = self.copy(from_inside, to_outside);
            tokio::pin!(down);
            // The relay server ends a silent connection. The other side may
            // never end its own.
            tokio::select! {
                () = &mut up => down.await,
                () = &mut down => {
                    let _ = tokio::time::timeout(LINGER, up).await;
                }
            }
        };
        tokio::select! {
            () = both => {}
            // Dropping both halves closes both connections.
            _ = full.changed() => {}
        }
        Ok(())
    }

    /// Copies one direction until it ends, then ends the other side's reading.
    async fn copy(&self, mut from: OwnedReadHalf, mut to: OwnedWriteHalf) {
        let mut buffer = vec![0; STEP];
        loop {
            let read = match from.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            self.bucket.take(read).await;
            if !self.usage.add(read) || to.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use super::super::limits::{Clock, Period};
    use super::*;

    /// A server that sends back what it gets.
    async fn echo() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = stream.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        at
    }

    async fn front(rate: Option<u64>, cap: Option<u64>, clock: Clock) -> (SocketAddr, Arc<Front>) {
        let front = Arc::new(Front {
            usage: Arc::new(Usage::new(cap, Period::Day, clock)),
            bucket: Bucket::new(rate),
            inner: echo().await,
            open: AtomicU64::new(0),
            places: Arc::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let (_keep, stop) = watch::channel(false);
        tokio::spawn(front.clone().run(listener, stop));
        // The sender lives as long as the test's runtime.
        std::mem::forget(_keep);
        (at, front)
    }

    /// Sends `bytes` and reads them back. `Err` if the connection ended first.
    async fn there_and_back(at: SocketAddr, bytes: usize) -> std::io::Result<()> {
        let mut stream = TcpStream::connect(at).await?;
        let (mut read, mut write) = stream.split();
        let sent = vec![7; bytes];
        let send = async {
            write.write_all(&sent).await?;
            write.shutdown().await
        };
        let mut got = Vec::new();
        let (sent_all, read_all) = tokio::join!(send, read.read_to_end(&mut got));
        sent_all?;
        read_all?;
        if got.len() == bytes {
            Ok(())
        } else {
            Err(std::io::ErrorKind::UnexpectedEof.into())
        }
    }

    #[tokio::test]
    async fn all_traffic_together_keeps_the_total_rate() {
        // Each byte counts on its way in and on its way back: 4 connections of
        // 64 KiB are 512 KiB, at 128 KiB a second, less the first second's.
        let clock: Clock = Arc::new(|| 0);
        let (at, front) = front(Some(128 * 1024), None, clock).await;
        let start = Instant::now();
        let all = (0..4).map(|_| tokio::spawn(there_and_back(at, 64 * 1024)));
        for one in all.collect::<Vec<_>>() {
            one.await.unwrap().unwrap();
        }
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(2800), "{took:?}");
        assert!(took < Duration::from_secs(8), "{took:?}");
        assert_eq!(front.usage.state().0, 512 * 1024);
    }

    #[tokio::test]
    async fn a_silent_connection_goes_when_the_relay_server_ends_it() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let clock: Clock = Arc::new(|| 0);
        let front = Front {
            usage: Arc::new(Usage::new(None, Period::Day, clock)),
            bucket: Bucket::new(None),
            inner: listener.local_addr().unwrap(),
            open: AtomicU64::new(0),
            places: Arc::default(),
        };
        let ends = tokio::spawn(async move { drop(listener.accept().await) });
        let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // It says nothing and never closes.
        let _silent = TcpStream::connect(door.local_addr().unwrap())
            .await
            .unwrap();
        let (outside, _) = door.accept().await.unwrap();
        let within = LINGER + Duration::from_secs(5);
        let carried = tokio::time::timeout(within, front.carry(outside)).await;
        carried.expect("it stays open").unwrap();
        ends.await.unwrap();
    }

    #[test]
    fn one_place_and_all_places_have_a_limit() {
        let places = Arc::new(Places::default());
        let one = |n: u8| IpAddr::from([203, 0, 113, n]);
        let mut held: Vec<_> = (0..FROM_ONE_PLACE)
            .map(|_| places.take(one(1)).unwrap())
            .collect();
        assert!(places.take(one(1)).is_none());
        assert!(places.take(one(2)).is_some(), "others still come in");
        held.pop();
        assert!(places.take(one(1)).is_some(), "an end gives its place back");
        drop(held);

        // One IPv6 network is one place. This computer has only the limit of all.
        let six = |n: u16| IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, n]);
        let same: Vec<_> = (0..100).filter_map(|n| places.take(six(n))).collect();
        assert_eq!(same.len(), FROM_ONE_PLACE);
        drop(same);
        let here = IpAddr::from([127, 0, 0, 1]);
        let all: Vec<_> = (0..2000).filter_map(|_| places.take(here)).collect();
        assert_eq!(all.len(), CONNECTIONS);
        assert!(places.take(one(3)).is_none());
    }

    #[tokio::test]
    async fn a_reached_cap_ends_connections_until_the_period_is_over() {
        let now = Arc::new(AtomicU64::new(1000));
        let clock: Clock = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        let (at, front) = front(None, Some(100 * 1024), clock).await;
        there_and_back(at, 16 * 1024).await.unwrap();
        assert!(
            there_and_back(at, 256 * 1024).await.is_err(),
            "over the cap"
        );
        assert!(!front.usage.open());
        assert!(
            there_and_back(at, 1024).await.is_err(),
            "still the same day"
        );
        now.store(1000 + 86_400, Ordering::Relaxed);
        there_and_back(at, 16 * 1024).await.unwrap();
        assert_eq!(front.usage.state().0, 32 * 1024);
    }
}
