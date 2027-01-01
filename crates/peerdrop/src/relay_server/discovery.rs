//! QUIC address discovery: tells a device the address it is seen from, so that
//! two devices behind routers can find a direct path and leave the relay.
//!
//! Anyone can write any sender into a UDP datagram. So nothing is kept about a
//! sender, and no answer is larger than its question, until a Retry has shown
//! that the address is real. iroh's own server has no place for such limits.

use std::io::IoSliceMut;
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use iroh_relay::quic::{ALPN_QUIC_ADDR_DISC, QUIC_ADDR_DISC_CLOSE_CODE};
use noq::crypto::rustls::QuicServerConfig;
use noq::udp::{RecvMeta, Transmit};
use noq::{AsyncUdpSocket, Endpoint, Runtime as _, UdpSender};
use tokio::task::JoinSet;

use super::front::{Front, Places};
use super::limits::Bucket;
use super::server::Tls;

/// The bytes per second for discovery, and what may come at once. A device
/// takes about 10 KB to ask, and then little.
const RATE: u64 = 16 << 10;
const BURST: u64 = 256 << 10;

/// First datagrams that wait for their Retry, and the bytes kept of them.
const WAITING: usize = 128;
const WAITING_BYTES: u64 = 1 << 20;

/// What address discovery does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AddressDiscovery {
    /// Open connections, all from addresses that were proven.
    pub connections: usize,
    /// Datagrams since the start that were over a limit or not for discovery.
    pub dropped: u64,
    /// The share of this day is used up, or the cap is reached.
    pub paused: bool,
}

/// Every datagram passes here, before any work for it.
pub struct Door {
    front: Arc<Front>,
    /// On top of the relay's rate, so that datagrams never slow transfers much.
    rate: Bucket,
    places: Arc<Places>,
    dropped: AtomicU64,
}

impl Door {
    fn count(&self, bytes: usize) {
        self.front.usage.add_discovery(bytes);
        self.rate.charge(bytes);
        self.front.bucket.charge(bytes);
    }

    /// Whether these datagrams, all from one sender, are read.
    fn admit(&self, datagrams: &[u8], size: usize) -> bool {
        let size = size.max(1);
        let read = datagrams.chunks(size).all(speaks_quic_1)
            && self.rate.ready()
            && self.front.usage.discovery_open();
        if read {
            self.count(datagrams.len());
        } else {
            let datagrams = datagrams.len().div_ceil(size) as u64;
            self.dropped.fetch_add(datagrams, Ordering::Relaxed);
        }
        read
    }

    pub fn state(&self) -> AddressDiscovery {
        AddressDiscovery {
            connections: self.places.count(),
            dropped: self.dropped.load(Ordering::Relaxed),
            paused: !self.front.usage.discovery_open(),
        }
    }
}

/// Another version would be answered with a list of versions, which can be
/// larger than the datagram that asked.
fn speaks_quic_1(datagram: &[u8]) -> bool {
    match datagram {
        [first, version @ ..] if first & 0x80 != 0 => version.starts_with(&[0, 0, 0, 1]),
        _ => true,
    }
}

struct Socket {
    inner: Box<dyn AsyncUdpSocket>,
    door: Arc<Door>,
}

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Socket")
    }
}

impl AsyncUdpSocket for Socket {
    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        Box::pin(Sender {
            inner: self.inner.create_sender(),
            door: self.door.clone(),
        })
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<std::io::Result<usize>> {
        let received = ready!(self.inner.poll_recv(cx, bufs, meta))?;
        for (meta, buf) in meta.iter_mut().zip(bufs).take(received) {
            if !self.door.admit(&buf[..meta.len], meta.stride) {
                // noq reads nothing of an empty one.
                meta.len = 0;
            }
        }
        Poll::Ready(Ok(received))
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_receive_segments(&self) -> std::num::NonZeroUsize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

struct Sender {
    inner: Pin<Box<dyn UdpSender>>,
    door: Arc<Door>,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sender")
    }
}

impl UdpSender for Sender {
    fn poll_send(
        mut self: Pin<&mut Self>,
        transmit: &Transmit<'_>,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        if !self.door.front.usage.discovery_open() {
            // As if it got lost: the connection ends by itself.
            return Poll::Ready(Ok(()));
        }
        ready!(self.inner.as_mut().poll_send(transmit, cx))?;
        // The rate stops what comes in, and so what is sent.
        self.door.count(transmit.contents.len());
        Poll::Ready(Ok(()))
    }

    fn max_transmit_segments(&self) -> std::num::NonZeroUsize {
        self.inner.max_transmit_segments()
    }
}

pub struct Discovery {
    endpoint: Endpoint,
    pub door: Arc<Door>,
}

impl Discovery {
    /// Listens on `socket` in the current Tokio runtime. `None`: the system
    /// does not let it, and the relay goes on without it.
    pub fn start(
        socket: UdpSocket,
        tls: &Tls,
        front: Arc<Front>,
        total_rate: Option<u64>,
    ) -> std::io::Result<Option<Self>> {
        let invalid = |error: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, error);
        let mut config = tls
            .config()
            .ok_or_else(|| invalid("address discovery needs TLS"))?;
        config.alpn_protocols = vec![ALPN_QUIC_ADDR_DISC.to_vec()];
        let config = QuicServerConfig::try_from(config).map_err(std::io::Error::other)?;
        let mut config = noq::ServerConfig::with_crypto(Arc::new(config));
        config
            // To follow a device to another address is to send to one that is
            // not proven. The device asks again instead.
            .migration(false)
            .max_incoming(WAITING)
            .incoming_buffer_size(WAITING_BYTES / WAITING as u64)
            .incoming_buffer_size_total(WAITING_BYTES);
        // Every connection proves its address. No token lets it skip that later.
        let mut tokens = noq::ValidationTokenConfig::default();
        tokens.sent(0).log(Arc::new(noq::NoneTokenLog));
        config.validation_token_config(tokens);
        let mut transport = noq::TransportConfig::default();
        transport
            .max_concurrent_uni_streams(0_u8.into())
            .max_concurrent_bidi_streams(0_u8.into())
            .datagram_receive_buffer_size(None)
            .mtu_discovery_config(None)
            .send_observed_address_reports(true);
        config.transport_config(Arc::new(transport));

        // A slow relay keeps most of its rate for transfers.
        let rate = total_rate.map_or(RATE, |total| RATE.min((total / 4).max(1)));
        let burst = total_rate.map_or(BURST, |total| BURST.min(total));
        let door = Arc::new(Door {
            front,
            rate: Bucket::with_burst(Some(rate), burst),
            places: Arc::default(),
            dropped: AtomicU64::new(0),
        });
        let runtime = Arc::new(noq::TokioRuntime);
        let Ok(inner) = runtime.wrap_udp_socket(socket) else {
            return Ok(None);
        };
        let socket = Box::new(Socket {
            inner,
            door: door.clone(),
        });
        let endpoint = Endpoint::new_with_abstract_socket(
            noq::EndpointConfig::default(),
            Some(config),
            socket,
            runtime,
        )?;
        Ok(Some(Self { endpoint, door }))
    }

    /// Answers devices until the endpoint closes.
    pub async fn run(&self) {
        let mut tasks = JoinSet::new();
        loop {
            let incoming = tokio::select! {
                incoming = self.endpoint.accept() => incoming,
                _ = tasks.join_next(), if !tasks.is_empty() => continue,
            };
            let Some(incoming) = incoming else {
                return;
            };
            if !incoming.remote_address_validated() {
                // It can always be asked to retry while it is not validated.
                let _ = incoming.retry();
                continue;
            }
            let from = incoming.remote_address().ip();
            let Some(place) = self.door.places.take(from, self.door.front.connections) else {
                incoming.refuse();
                continue;
            };
            tasks.spawn(async move {
                if let Ok(connection) = incoming.await {
                    connection.closed().await;
                }
                drop(place);
            });
        }
    }

    /// Ends all connections. noq closes the socket right after.
    pub async fn stop(self) {
        self.endpoint.close(QUIC_ADDR_DISC_CLOSE_CODE, b"");
        let _ = tokio::time::timeout(Duration::from_secs(1), self.endpoint.wait_idle()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::limits::{Period, Usage, system_clock};
    use super::*;

    fn door(total: u64, own: u64) -> Door {
        Door {
            front: Arc::new(Front {
                loopback: std::net::Ipv4Addr::LOCALHOST.into(),
                usage: Arc::new(Usage::new(None, Period::Day, system_clock())),
                bucket: Bucket::new(Some(total)),
                connections: 1,
                places: Arc::default(),
            }),
            rate: Bucket::new(Some(own)),
            places: Arc::default(),
            dropped: AtomicU64::new(0),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn datagrams_use_the_rate_of_all_traffic_and_never_wait_for_it() {
        let door = door(1000, 5000);
        assert!(door.admit(&[0x40; 1500], 1500));
        assert!(!door.front.bucket.ready(), "transfers wait for them");
        assert!(
            door.admit(&[0x40; 1500], 1500),
            "a busy relay still answers"
        );
        assert_eq!(door.front.usage.state().0, 3000);
        assert!(door.admit(&[0x40; 3000], 1500));
        assert!(!door.admit(&[0x40; 3000], 1500));
        assert_eq!(door.front.usage.state().0, 6000);
        assert_eq!(door.dropped.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn another_version_is_dropped_and_costs_no_share() {
        let door = door(1000, 1000);
        let mut two = [0x40; 200];
        two[100..105].copy_from_slice(&[0xc0, 0, 0, 0, 2]);
        assert!(!door.admit(&two, 100), "also as the second of two");
        assert!(!door.admit(&[0xc0], 1), "too short to tell");
        assert_eq!(door.front.usage.state().0, 0);
        two[104] = 1;
        assert!(door.admit(&two, 100));
    }
}
