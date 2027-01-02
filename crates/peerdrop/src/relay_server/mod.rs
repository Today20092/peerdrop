//! Host a native relay on a Tokio listener. Enable the `relay-server` feature.
//!
//! All admitted endpoints can exchange packets with one another. This check
//! grants use of the relay only. Keep file permissions and device trust in
//! the application. Removing a device cannot end a direct path or a session
//! through another relay.
//!
//! # Reach and access
//!
//! Bind only the interfaces you intend to serve. The example is local to one
//! machine. For other devices, arrange a reachable address and a certificate
//! they trust for the URL they dial. The caller handles DNS, forwarding and
//! certificate renewal. Use [`Tls::files`] with a PEM chain and key. The feature
//! `unstable-relay-certificate` adds the module `certificate`, which gets and
//! renews one for a bare IPv4 address. Keep
//! `Tls::None` for isolated tests. HTTP probes are public even with [`Access::Check`].
//!
//! A checked relay asks about the authenticated iroh endpoint ID on every
//! connection. Keep a small set of IDs ready and return false on lookup failure.
//! Iroh reports the same authentication denial when the policy refuses an ID
//! or there is no room for a new rate allowance. A full connection queue,
//! transport error or timeout can close the socket earlier. After removing an ID,
//! call [`Relay::disconnect`] to start closing all its registered connections.
//! Every second the relay checks admitted connections again, including ones
//! still registering during that call. Disconnect is asynchronous.
//!
//! # Limits
//!
//! [`Limits::default`] allows 1024 sockets, including pending TLS and HTTP
//! requests, with at most 64 per non-loopback IPv4 address or IPv6 /64.
//! HTTP setup and the upgraded handshake each have a 30 second deadline.
//! After admission, a device shares one incoming allowance (2 MiB/s) across
//! connections, with a tenth of a second of burst credit. Reconnecting does
//! not reset it. The relay remembers at most 1024 IDs beyond its connection
//! limit and refuses new IDs if all those allowances are still in use.
//!
//! The shared 4 MiB/s limit covers both directions and allows a one-second
//! burst. It counts probes, failed attempts and bytes already buffered before
//! admission. These bytes also count toward the 100 GiB monthly cap. Even a
//! stranger who cannot use the relay can exhaust that cap, stopping service
//! until the next UTC month. Restrict network access to a private relay.
//! For restart continuity, [save](Usage::save) the count periodically and on
//! shutdown, then [load](Usage::load) it before starting the next relay.
//!
//! # Address discovery
//!
//! With a UDP socket in [`Config::address_discovery`] the relay also tells
//! devices the address they are seen from (QUIC address discovery), which helps
//! them find a direct path. Devices ask on UDP port 7842 of the relay's name
//! and on no other. Every address that can reach the socket gets an answer,
//! even with [`Access::Check`]. An answer holds only the asker's own address.
//!
//! The datagrams count toward the total rate and the cap. They get at most
//! 16 KiB/s of the rate, after a burst of 256 KiB, and one twentieth of the
//! cap, divided by the days of its period. Once a day's share is used up,
//! discovery pauses until midnight UTC and the relay goes on. Its connections
//! have limits of their own, as many as the relay's. A sender proves its
//! address before the relay keeps anything about it or sends it more than it
//! sent.
//!
//! Run `cargo test -p peerdrop --features relay-server --test relay_server`
//! to exercise this interface with local clients.
//!
//! ```no_run
//! use std::{collections::HashSet, sync::Arc};
//! use peerdrop::relay_server::{Access, Config, EndpointId, Limits, Tls};
//! use tokio::net::TcpListener;
//!
//! async fn host(
//!     allowed: Arc<std::sync::RwLock<HashSet<EndpointId>>>,
//!     id: EndpointId,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let listener = TcpListener::bind("127.0.0.1:7443").await?;
//!     let tls = Tls::files("cert.pem".as_ref(), "key.pem".as_ref())?;
//!     let ids = allowed.clone();
//!     let access = Access::Check(Arc::new(move |id| {
//!         ids.read().is_ok_and(|set| set.contains(&id))
//!     }));
//!     let url = "https://localhost:7443/".parse()?;
//!     let relay = Config::new(url, tls, access, Limits::default()).start(listener)?;
//!     // When a device loses access, change the policy first.
//!     allowed.write().expect("device list").remove(&id);
//!     relay.disconnect(id);
//!     relay.stop().await;
//!     Ok(())
//! }
//! ```

#[cfg(feature = "unstable-relay-certificate")]
pub mod certificate;
mod discovery;
mod front;
mod limits;
mod rendezvous;
mod server;

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use iroh::{EndpointId, RelayUrl};
use iroh_relay::server::http_server::RelayService;
use iroh_relay::server::{
    Access as Decision, AccessControl, ClientRateLimit, ClientRequest, ConnectionId, Metrics,
    RelayUrls,
};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub use self::discovery::AddressDiscovery;
use self::discovery::{Discovery, Door};
use self::front::Front;
pub use self::limits::{Period, Usage};
pub use self::server::Tls;
use crate::v2::relays::{Entry, Message};

/// Explicit admission policy. A refusal sends iroh's generic authentication denial.
#[non_exhaustive]
pub enum Access {
    /// Admit anyone, as `peerdrop relay run` does.
    Open,
    /// Check the handshake-proven ID on admission and every second thereafter.
    /// Use a fast in-memory lookup. Avoid blocking, I/O or copying a contact list.
    /// Return false on lookup errors. A panic during rechecks ends the relay.
    Check(Arc<dyn Fn(EndpointId) -> bool + Send + Sync>),
}

struct Admissions {
    access: Access,
    rates: Option<Mutex<limits::DeviceRates>>,
    active: Mutex<HashMap<ConnectionId, EndpointId>>,
}

impl std::fmt::Debug for Admissions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Admissions")
    }
}

impl AccessControl for Admissions {
    async fn on_connect(&self, request: &ClientRequest) -> Decision {
        let id = request.endpoint_id();
        if let Access::Check(check) = &self.access
            && !check(id)
        {
            return Decision::Deny { reason: None };
        }
        if let Some(rates) = &self.rates
            && rates
                .lock()
                .expect("device rates")
                .admit(request.headers(), id)
                .is_none()
        {
            return Decision::Deny { reason: None };
        }
        if matches!(self.access, Access::Check(_)) {
            self.active
                .lock()
                .expect("admissions")
                .insert(request.connection_id(), id);
        }
        Decision::Allow
    }

    fn on_disconnect(&self, _: EndpointId, connection: ConnectionId) {
        self.active.lock().expect("admissions").remove(&connection);
    }
}

impl Admissions {
    async fn recheck(&self, service: &RelayService) {
        let Access::Check(check) = &self.access else {
            return std::future::pending().await;
        };
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Admission precedes registration. Retry until iroh drops the guard,
            // including when an earlier disconnect missed a pending handshake.
            let active = self.active.lock().expect("admissions").clone();
            for (connection, id) in active {
                if !check(id) {
                    service.clients().disconnect(id, Some(connection));
                }
            }
        }
    }
}

/// Traffic limits in bytes. `None` removes the corresponding rate or cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Incoming bytes/s read after admission, shared by all of an endpoint's
    /// connections. At least 10, clamped to u32::MAX. Defaults to 2 MiB/s.
    pub device_rate: Option<u64>,
    /// Combined bytes/s in both directions. Defaults to 4 MiB/s.
    pub total_rate: Option<u64>,
    /// Both directions together, 100 GiB per calendar month by default.
    pub cap: Option<u64>,
    /// When to reset the count, in UTC.
    pub period: Period,
    /// All open connections including handshakes. Defaults to 1024.
    pub connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            device_rate: Some(2 << 20),
            total_rate: Some(4 << 20),
            cap: Some(100 << 30),
            period: Period::Month,
            connections: front::CONNECTIONS,
        }
    }
}

impl Limits {
    /// Check these settings before saving them or replacing a running relay.
    pub fn validate(&self) -> std::io::Result<()> {
        let invalid = std::io::ErrorKind::InvalidInput;
        // Iroh refills the receive allowance in tenths of a second.
        if self.device_rate.is_some_and(|rate| rate < 10) {
            return Err(std::io::Error::new(
                invalid,
                "the device rate must be at least 10 bytes per second or none",
            ));
        }
        if self.connections == 0 || self.total_rate == Some(0) {
            return Err(std::io::Error::new(
                invalid,
                "the total rate and connection limit must be positive",
            ));
        }
        Ok(())
    }
}

/// Optional public HTTP routes for the experimental volunteer list (§11.8).
/// Leave unset for a private relay.
pub trait Directory: Send + Sync {
    /// Signed relay entry, if this relay has one.
    fn own(&self) -> Option<Entry>;
    /// Current public entries.
    fn list(&self) -> Vec<Entry>;
    /// Whether this relay accepts list exchanges.
    fn announces(&self) -> bool;
    /// Answer one size-limited list exchange, or reject invalid input.
    fn answer<'a>(
        &'a self,
        body: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Option<Message>> + Send + 'a>>;
}

/// Settings for one relay. Does not map ports, advertise or contact peers.
pub struct Config {
    url: RelayUrl,
    tls: Tls,
    access: Access,
    limits: Limits,
    usage: Arc<Usage>,
    /// Off by default. These routes are reachable before authentication.
    pub directory: Option<Arc<dyn Directory>>,
    /// Whether it holds hints for spoken codes of strangers (§11.12), in memory
    /// only. An experiment without an outside review. Off by default.
    pub rendezvous: bool,
    /// The hash of the access token of the group whose directory this is.
    group: Option<blake3::Hash>,
    /// Off by default. Answers address discovery on this socket. Needs TLS.
    /// If the system cannot serve the socket, the relay runs without it.
    pub address_discovery: Option<std::net::UdpSocket>,
}

impl Config {
    /// Use the URL clients dial, including any externally mapped port.
    pub fn new(url: RelayUrl, tls: Tls, access: Access, limits: Limits) -> Self {
        Self {
            url,
            tls,
            access,
            limits,
            usage: Arc::new(Usage::new(
                limits.cap,
                limits.period,
                limits::system_clock(),
            )),
            directory: None,
            rendezvous: false,
            group: None,
            address_discovery: None,
        }
    }

    /// Be the directory of one group (§11.12): hold the hints of whoever sends
    /// `access`, its token of 64 lowercase hex characters, in memory only.
    /// Anybody else is denied. Make the token from 32 random bytes, and serve
    /// it with TLS only. Not together with [`rendezvous`](Self::rendezvous) or
    /// the public [`directory`](Self::directory). An experiment without an
    /// outside review.
    pub fn serve_group(&mut self, access: &str) -> std::io::Result<()> {
        let hash = rendezvous::access(access).ok_or_else(|| {
            let text = "an access token has 64 characters, 0-9 and a-f";
            std::io::Error::new(std::io::ErrorKind::InvalidInput, text)
        })?;
        self.group = Some(hash);
        Ok(())
    }

    /// Restore a saved count here before starting. Otherwise counting starts at zero.
    pub fn usage(&self) -> &Arc<Usage> {
        &self.usage
    }

    /// Start serving on the supplied listener in the current Tokio runtime.
    pub fn start(self, listener: TcpListener) -> std::io::Result<Relay> {
        let limits = self.limits;
        limits.validate()?;
        if self.group.is_some()
            && (matches!(self.tls, Tls::None) || self.rendezvous || self.directory.is_some())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a group directory needs TLS and cannot serve volunteer hints or a relay list",
            ));
        }
        let urls = RelayUrls::new([self.url]).map_err(std::io::Error::other)?;
        let metrics = Arc::new(Metrics::default());
        let mut builder = RelayService::builder()
            .metrics(metrics.clone())
            .relay_urls(urls);
        let rates = if let Some(rate) = limits.device_rate {
            // Limit each socket before iroh knows its authenticated device.
            let rate = NonZeroU32::new(rate.min(u32::MAX.into()) as u32).expect("positive rate");
            builder = builder.client_rx_ratelimit(ClientRateLimit::new(rate));
            Some(Mutex::new(limits::DeviceRates::new(
                rate.get().into(),
                limits.connections,
            )))
        } else {
            None
        };
        let admissions = Arc::new(Admissions {
            access: self.access,
            rates,
            active: Mutex::default(),
        });
        let service = builder
            .access(admissions.clone())
            .build()
            .map_err(std::io::Error::other)?;
        let front = Arc::new(Front {
            loopback: front::loopback()?,
            usage: self.usage,
            bucket: limits::Bucket::new(limits.total_rate),
            connections: limits.connections,
            places: Arc::default(),
        });
        let rendezvous = (self.rendezvous || self.group.is_some())
            .then(|| Arc::new(rendezvous::Rendezvous::new(self.group)));
        let discovery = self
            .address_discovery
            .map(|socket| Discovery::start(socket, &self.tls, front.clone(), limits.total_rate))
            .transpose()?
            .flatten();
        let server = Arc::new(server::Server {
            relay: service.clone(),
            admissions: admissions.clone(),
            book: self.directory,
            rendezvous: rendezvous.clone(),
            tls: self.tls,
        });
        let (stop, mut stopped) = watch::channel(());
        let relay = Relay {
            service: service.clone(),
            front: front.clone(),
            discovery: discovery.as_ref().map(|it| it.door.clone()),
            metrics,
            rendezvous,
            stop,
        };
        tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            let discover = async {
                if let Some(discovery) = &discovery {
                    discovery.run().await;
                }
                // The relay goes on without it.
                std::future::pending::<()>().await;
            };
            tokio::select! {
                _ = stopped.changed() => {}
                _ = front.run(listener, &mut tasks, move |stream, from, incoming| server.clone().handle(stream, from, incoming)) => {}
                _ = admissions.recheck(&service) => {}
                _ = discover => {}
            }
            if let Some(discovery) = discovery {
                discovery.stop().await;
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), service.shutdown()).await;
            tasks.shutdown().await;
        });
        Ok(relay)
    }
}

/// A running relay. Dropping the handle requests shutdown.
#[must_use]
pub struct Relay {
    service: RelayService,
    front: Arc<Front>,
    discovery: Option<Arc<Door>>,
    metrics: Arc<Metrics>,
    rendezvous: Option<Arc<rendezvous::Rendezvous>>,
    stop: watch::Sender<()>,
}

impl Relay {
    /// Start disconnecting all registered connections of this endpoint.
    /// Returns whether any were found. Remove access first to prevent reconnects.
    pub fn disconnect(&self, id: EndpointId) -> bool {
        self.service.clients().disconnect(id, None)
    }

    /// Wait until the relay task ends, without requesting a stop.
    pub async fn closed(&self) {
        self.stop.closed().await;
    }

    /// End all connections and wait for the listener to close.
    pub async fn stop(&self) {
        self.stop.send_replace(());
        self.closed().await;
    }

    /// Traffic counters for status and saving the count across restarts.
    pub fn usage(&self) -> &Usage {
        &self.front.usage
    }

    /// How many hints for spoken codes it holds now. `None` without
    /// [`Config::rendezvous`] or [`Config::serve_group`].
    pub fn hints(&self) -> Option<usize> {
        self.rendezvous.as_ref().map(|held| held.count())
    }

    /// Open connections including handshakes.
    pub fn connections(&self) -> usize {
        self.front.places.count()
    }

    /// What address discovery does now. `None`: it is off, or the system could
    /// not serve its socket.
    pub fn address_discovery(&self) -> Option<AddressDiscovery> {
        self.discovery.as_ref().map(|door| door.state())
    }

    /// Total relay connections admitted since startup.
    pub fn accepts(&self) -> u64 {
        self.metrics.accepts.get()
    }

    /// Registered client connections, including duplicates.
    pub fn devices(&self) -> u64 {
        self.accepts()
            .saturating_sub(self.metrics.disconnects.get())
    }
}
