//! The door of the relay: every connection comes in here and is copied to the
//! relay server on a loopback port, so that all traffic passes one rate and
//! one count. The relay server needs a real TCP stream, so the limits cannot
//! sit inside it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::limits::{Bucket, Usage};

/// The bytes that are copied in one step.
const STEP: usize = 16 * 1024;

pub struct Front {
    pub usage: Arc<Usage>,
    pub bucket: Bucket,
    /// Where the relay server listens.
    pub inner: SocketAddr,
    /// The connections that are open now.
    pub open: AtomicU64,
}

impl Front {
    /// Takes connections until `stop` says so. While the cap of the period is
    /// reached, each one is closed at once.
    pub async fn run(self: Arc<Self>, listener: TcpListener, mut stop: watch::Receiver<bool>) {
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = stop.changed() => return,
            };
            let Ok((outside, _)) = accepted else {
                // Out of file descriptors, most likely: wait for some to close.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            };
            if !self.usage.open() {
                continue;
            }
            let front = self.clone();
            tokio::spawn(async move {
                front.open.fetch_add(1, Ordering::Relaxed);
                let _ = front.carry(outside).await;
                front.open.fetch_sub(1, Ordering::Relaxed);
            });
        }
    }

    async fn carry(&self, outside: TcpStream) -> std::io::Result<()> {
        let inside = TcpStream::connect(self.inner).await?;
        let _ = (outside.set_nodelay(true), inside.set_nodelay(true));
        let (from_outside, to_outside) = outside.into_split();
        let (from_inside, to_inside) = inside.into_split();
        let mut full = self.usage.full();
        tokio::select! {
            _ = async { tokio::join!(self.copy(from_outside, to_inside), self.copy(from_inside, to_outside)) } => {}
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
    use std::time::{Duration, Instant};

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
