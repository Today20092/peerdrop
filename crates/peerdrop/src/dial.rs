//! Connects to a peer of which not every address works.

use iroh::endpoint::{ConnectError, ConnectOptions, Connection};
use iroh::{Endpoint, EndpointAddr};

#[cfg(all(feature = "lan-tcp", not(target_family = "wasm")))]
pub(crate) use alone::either;
#[cfg(not(target_family = "wasm"))]
pub(crate) use alone::{Refused, incompatible, unanswered};

/// Dials from an endpoint of your own, as a [`Node`](crate::Node) does from its own.
///
/// iroh sends the first packet of a connection to every address of the peer at
/// once. The peer answers only where it came in first, and ignores the rest.
/// That answer can get lost, such as when a VPN there also has a route to this
/// network, and then no other address helps. So if nobody answered within 2
/// seconds, this also tries each address alone, from an endpoint with the same
/// key that has nothing else. The first connection wins.
///
/// Those tries have new sockets on all networks, so they are left out where the
/// endpoint has none, such as one that only uses relays or is bound to one
/// network. They skip what else you set on your endpoint, such as its hooks. If
/// those keep peers out, dial with the endpoint. They have the [transport
/// settings](crate::v2::transport) of PeerDrop, unless the options have others.
/// All dials of one `Dialer` and its clones share 64 places for them. A try that
/// gets none within 10 seconds is left out.
///
/// Keep one for as long as the endpoint, and [`close`](Self::close) it with it.
/// In a browser, which only has relays, it dials like the endpoint.
#[derive(Clone)]
pub struct Dialer {
    endpoint: Endpoint,
    #[cfg(not(target_family = "wasm"))]
    alone: alone::Alone,
}

impl std::fmt::Debug for Dialer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialer").finish_non_exhaustive()
    }
}

impl Dialer {
    #[must_use]
    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            #[cfg(not(target_family = "wasm"))]
            alone: alone::Alone::default(),
        }
    }

    /// Like [`Endpoint::connect_with_opts`], and waits for the connection.
    ///
    /// `addr` can be an identity only: what the lookup services of the endpoint
    /// find is tried too. It does not try a relay alone. A relay sends what is
    /// for an identity to its newest connection only, which would cut off what
    /// the endpoint does there.
    ///
    /// A connection made to one address stays on that address, so it ends when
    /// that stops working.
    ///
    /// It has no limit of its own beyond that of iroh, about 30 seconds. Once
    /// something at one address answers without the key of the peer, the rest has
    /// 10 more seconds. An answer that refuses every protocol offered shortens
    /// that to 4 seconds after that answer, unless a try had to wait for a
    /// place. A peer that is slower than that at its other addresses is missed.
    /// Drop the future to stop earlier.
    ///
    /// # Errors
    ///
    /// Those of the endpoint, or the first such answer, if no address alone
    /// connects either.
    pub async fn connect(
        &self,
        addr: impl Into<EndpointAddr>,
        alpn: &[u8],
        options: ConnectOptions,
    ) -> Result<Connection, ConnectError> {
        let addr = addr.into();
        #[cfg(not(target_family = "wasm"))]
        return self.dial(addr, alpn, options, &Refused::default()).await;
        #[cfg(target_family = "wasm")]
        Ok(self
            .endpoint
            .connect_with_opts(addr, alpn, options)
            .await?
            .await?)
    }

    /// Like [`connect`](Self::connect), and leaves in `refused` what
    /// [`tried_all`](Self::tried_all) needs.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn dial(
        &self,
        addr: EndpointAddr,
        alpn: &[u8],
        options: ConnectOptions,
        refused: &Refused,
    ) -> Result<Connection, ConnectError> {
        let alone = &self.alone;
        alone
            .connect(&self.endpoint, addr, alpn, options, refused)
            .await
    }

    /// Whether [`dial`](Self::dial) tried each way to the peer by itself,
    /// or there is only one, so that no other one can be better. `together`: the
    /// endpoint dialled them all at once instead.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn tried_all(
        &self,
        addr: &EndpointAddr,
        together: bool,
        refused: &Refused,
    ) -> bool {
        !refused.waited() && self.alone.tried_all(&self.endpoint, addr, together).await
    }

    /// Lets the last messages out, then ends the connections that were made to
    /// one address. It leaves the endpoint open. If the endpoint closes first,
    /// they end too, but only this waits for it.
    pub async fn close(&self) {
        #[cfg(not(target_family = "wasm"))]
        self.alone.close().await;
    }

    /// Also tries each relay of the address alone, while nothing uses one.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn with_relays(
        endpoint: Endpoint,
        private: crate::private::Private,
        proxy: Option<iroh::RelayUrl>,
        resolver: Option<iroh::dns::DnsResolver>,
    ) -> Self {
        Self {
            endpoint,
            alone: alone::Alone::with_relays(private, proxy, resolver),
        }
    }

    /// Waits until the peer answers over a relay in `to`. It dials with a key of
    /// its own, so the connections of this endpoint go on.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn answers(&self, to: EndpointAddr) {
        if self.alone.answers(to).await.is_none() {
            std::future::pending::<()>().await;
        }
    }

    /// The endpoint answers others from now on.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn serves(&self) {
        self.alone.serves();
    }
}

#[cfg(not(target_family = "wasm"))]
mod alone {
    use std::collections::BTreeSet;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use iroh::endpoint::{
        ConnectError, ConnectOptions, ConnectingError, Connection, ConnectionError,
        PortmapperConfig, QuicTransportConfig, TransportErrorCode, presets,
    };
    use iroh::{Endpoint, EndpointAddr, RelayMode, TransportAddr};
    use n0_future::{FuturesUnordered, StreamExt, join_all};
    use tokio::sync::{OwnedSemaphorePermit, Semaphore, SetOnce};
    use tokio::time::Instant;

    use crate::connection::WeakConnection;
    use crate::private::Private;
    use crate::state::lock;
    use crate::v2;

    /// How long the usual way has for itself. On a local network it takes a
    /// fraction of this.
    pub(super) const ALONE: Duration = Duration::from_secs(2);
    /// How many addresses and relays of a peer are tried alone, so that no link
    /// causes a flood.
    const MOST_WAYS: usize = 16;
    /// How many of those tries all dials together have open. A few peers that are
    /// away, with many addresses each, must not take every place.
    pub(super) const MOST_TRIES: usize = 4 * MOST_WAYS;
    /// How long addresses that a lookup finds later are still tried, and how
    /// often to look for them.
    const LEARN: Duration = Duration::from_secs(10);
    const LOOK: Duration = Duration::from_secs(1);
    /// How long the rest has once an answer was [`incompatible`]. After two lost
    /// packets, QUIC sends the third at about 3 s.
    pub(super) const REFUSED: Duration = Duration::from_secs(4);

    type BoxFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

    /// An endpoint for one connection, and the task that closes it after that.
    type Extra = (Endpoint, tokio::task::JoinHandle<()>);

    #[derive(Clone)]
    pub(super) struct Alone {
        /// Those that carry a connection now.
        extra: Arc<Mutex<Vec<Extra>>>,
        /// `None`: no relay is ever tried alone.
        relays: Option<Arc<Relays>>,
        /// One for each open try. A connection that was made needs none.
        places: Arc<Semaphore>,
    }

    impl Default for Alone {
        fn default() -> Self {
            Self {
                extra: Arc::default(),
                relays: None,
                places: Arc::new(Semaphore::new(MOST_TRIES)),
            }
        }
    }

    /// What tells whether a relay is in use.
    struct Relays {
        private: Private,
        proxy: Option<iroh::RelayUrl>,
        /// In place of the usual one, for a node that keeps to checked addresses.
        resolver: Option<iroh::dns::DnsResolver>,
        dialled: Mutex<Vec<WeakConnection>>,
        serves: AtomicBool,
    }

    impl Relays {
        /// An endpoint with these relays keeps the original proxy decision.
        fn only(&self, relays: &[iroh::RelayUrl]) -> Option<iroh::endpoint::Builder> {
            let minimal = Endpoint::builder(presets::Minimal);
            let mut builder = self.private.apply(minimal, relays).ok()?;
            if let Some(resolver) = &self.resolver {
                builder = builder.dns_resolver(resolver.clone());
            }
            Some(match &self.proxy {
                Some(proxy) => builder.proxy_url(proxy.clone().into()),
                None => builder,
            })
        }

        /// A relay sends what is for an identity to its newest connection only.
        /// So a try with a relay alone would cut off what the endpoint does over
        /// that relay, for as long as an offline peer does not answer.
        fn free(&self) -> bool {
            let mut dialled = lock(&self.dialled);
            dialled.retain(WeakConnection::is_open);
            dialled.is_empty() && !self.serves.load(Ordering::Relaxed)
        }

        fn used_by(&self, conn: &Connection) {
            let mut dialled = lock(&self.dialled);
            dialled.retain(WeakConnection::is_open);
            dialled.push(crate::Connection::from(conn).weak_handle());
        }
    }

    /// Whether somebody answered one dial without the key of the peer.
    #[derive(Default)]
    pub(crate) struct Refused {
        /// The first such answer, to the usual way or to a try.
        why: SetOnce<ConnectionError>,
        /// The usual way ended with one, so it finds no more addresses.
        usual: AtomicBool,
        /// One of the answers was [`incompatible`].
        version: SetOnce<()>,
        /// A try had to wait for a place. That stays, as one that got its place
        /// late may have had no time to connect.
        waited: AtomicBool,
    }

    impl Refused {
        /// Whether a way was tried late or not at all, as other dials had all
        /// places.
        pub(super) fn waited(&self) -> bool {
            self.waited.load(Ordering::Relaxed)
        }

        /// Notes `error` if the peer did not prove its key, and not because
        /// nobody answered or the endpoint closed.
        fn note(&self, error: &ConnectError) -> bool {
            match cause(error) {
                None | Some(ConnectionError::TimedOut | ConnectionError::LocallyClosed) => false,
                Some(why) => {
                    let _ = self.why.set(why.clone());
                    if incompatible(error) {
                        let _ = self.version.set(());
                    }
                    true
                }
            }
        }
    }

    impl Alone {
        pub(super) fn with_relays(
            private: Private,
            proxy: Option<iroh::RelayUrl>,
            resolver: Option<iroh::dns::DnsResolver>,
        ) -> Self {
            let relays = Relays {
                private,
                proxy,
                resolver,
                dialled: Mutex::default(),
                serves: AtomicBool::default(),
            };
            Self {
                relays: Some(Arc::new(relays)),
                ..Self::default()
            }
        }

        pub(super) fn serves(&self) {
            if let Some(relays) = &self.relays {
                relays.serves.store(true, Ordering::Relaxed);
            }
        }

        pub(super) async fn connect(
            &self,
            endpoint: &Endpoint,
            addr: EndpointAddr,
            alpn: &[u8],
            options: ConnectOptions,
            refused: &Refused,
        ) -> Result<Connection, ConnectError> {
            let usual = async {
                match connect(endpoint, addr.clone(), alpn, options.clone()).await {
                    Err(error) if unanswered(&error) => Err(error),
                    // Nobody proved the key of the peer. Another program may have
                    // an old address of it now, and be the first to answer.
                    Err(error) if refused.note(&error) => {
                        refused.usual.store(true, Ordering::Relaxed);
                        Err(error)
                    }
                    answer => Ok(answer),
                }
            };
            // Boxed, as an app that nests this deep in its own futures reaches the
            // recursion limit of the compiler, and it is rarely needed.
            let other: BoxFuture<'_, _> = Box::pin(async {
                let tries = self.one_by_one(endpoint, &addr, alpn, &options, refused);
                tries.await.map(Ok)
            });
            // After a refusal, also one that only a try heard, this does not wait
            // for ever for a better answer.
            let limit = async {
                let why = refused.why.wait().await;
                // Most likely that was the peer. Another program at an old address
                // of it says the same, so the other addresses have some time left.
                let short = async {
                    refused.version.wait().await;
                    tokio::time::sleep(REFUSED).await;
                    if refused.waited() {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    () = short => {}
                    () = tokio::time::sleep(LEARN) => {}
                }
                why.clone()
            };
            let conn = tokio::select! {
                made = either(usual, other) => made.and_then(|answer| answer)?,
                why = limit => return Err(why.into()),
            };
            if let Some(relays) = &self.relays {
                relays.used_by(&conn);
            }
            Ok(conn)
        }

        /// Tries each address of the peer with nothing beside it, and gives the
        /// first connection. An endpoint keeps what it knows of a peer, so each
        /// try needs its own. Once the usual way was refused, it looks for no more
        /// addresses.
        pub(super) async fn one_by_one(
            &self,
            endpoint: &Endpoint,
            addr: &EndpointAddr,
            alpn: &[u8],
            options: &ConnectOptions,
            refused: &Refused,
        ) -> Option<Connection> {
            let mut tried = BTreeSet::new();
            let mut tries = FuturesUnordered::new();
            let learn = Instant::now() + LEARN;
            loop {
                let relays = self.relays.as_deref().filter(|relays| relays.free());
                let found = endpoint.remote_info(addr.id).await;
                let found = found.into_iter().flat_map(|info| info.into_addrs());
                let found: BTreeSet<TransportAddr> = found.map(Into::into).collect();
                // The only address there is was not lost among others.
                if addr.addrs.union(&found).nth(1).is_some() {
                    let given = addr.addrs.iter().filter(|way| match way {
                        TransportAddr::Relay(_) => relays.is_some(),
                        way => way.is_ip(),
                    });
                    for way in given.chain(found.iter().filter(|way| way.is_ip())) {
                        if tried.len() < MOST_WAYS && tried.insert(way.clone()) {
                            let to = EndpointAddr::from_parts(addr.id, [way.clone()]);
                            let place = self.place(learn, refused);
                            let options = options.clone();
                            tries.push(alone(endpoint, to, relays, alpn, options, refused, place));
                        }
                    }
                }
                let learns = !refused.usual.load(Ordering::Relaxed) && Instant::now() < learn;
                tokio::select! {
                    Some(made) = tries.next(), if !tries.is_empty() => {
                        if let Some((conn, own)) = made {
                            self.keep(endpoint, &conn, own);
                            return Some(conn);
                        }
                    }
                    () = tokio::time::sleep(LOOK), if learns => {}
                    else => return None,
                }
            }
        }

        /// Waits for a place for one try. `None` if there is none before `until`.
        async fn place(&self, until: Instant, refused: &Refused) -> Option<OwnedSemaphorePermit> {
            if let Ok(place) = self.places.clone().try_acquire_owned()
                && Instant::now() < until
            {
                return Some(place);
            }
            refused.waited.store(true, Ordering::Relaxed);
            let free = self.places.clone().acquire_owned();
            let place = tokio::time::timeout_at(until, free).await.ok()?.ok()?;
            // When both are ready, timeout_at gives the place first.
            (Instant::now() < until).then_some(place)
        }

        /// `None` if it cannot ask.
        pub(super) async fn answers(&self, to: EndpointAddr) -> Option<()> {
            let relays: Vec<_> = to.relay_urls().cloned().collect();
            let own = self.relays.as_ref()?.only(&relays)?;
            // The relay drops what comes before the peer is there too. So it repeats
            // the first packet after 0.3 s, and not after 1 s.
            let quick = QuicTransportConfig::builder().initial_rtt(ALONE / 20);
            let own = own
                .clear_ip_transports()
                .portmapper_config(PortmapperConfig::Disabled)
                .transport_config(quick.build());
            let own = Own(own.bind().await.ok()?, None);
            loop {
                let asked = connect(&own.0, to.clone(), v2::ALPN, ConnectOptions::new());
                if let Ok(Ok(_)) = tokio::time::timeout(ALONE, asked).await {
                    return Some(());
                }
                tokio::time::sleep(ALONE / 4).await;
            }
        }

        pub(super) async fn tried_all(
            &self,
            endpoint: &Endpoint,
            addr: &EndpointAddr,
            together: bool,
        ) -> bool {
            let free = self.relays.as_deref().is_some_and(Relays::free);
            let found = endpoint.remote_info(addr.id).await;
            let found = found.into_iter().flat_map(|info| info.into_addrs());
            let mut ways: BTreeSet<TransportAddr> = found.map(Into::into).collect();
            ways.extend(addr.addrs.iter().cloned());
            let alone = |way: &TransportAddr| way.is_ip() || (free && addr.addrs.contains(way));
            ways.len() <= 1 || (!together && ways.len() <= MOST_WAYS && ways.iter().all(alone))
        }

        /// The endpoint of `conn` has to last as long as `conn` does.
        fn keep(&self, endpoint: &Endpoint, conn: &Connection, own: Own) {
            let mut events = crate::Connection::from(conn).path_events();
            let closed = endpoint.closed();
            let extra = own.0.clone();
            let closes = tokio::spawn(async move {
                tokio::select! {
                    () = async { while events.next().await.is_some() {} } => {}
                    () = closed => {}
                }
                own.0.close().await;
            });
            let mut all = lock(&self.extra);
            all.retain(|(_, closes)| !closes.is_finished());
            all.push((extra, closes));
        }

        pub(super) async fn close(&self) {
            let extra = std::mem::take(&mut *lock(&self.extra));
            join_all(extra.into_iter().map(|(endpoint, closes)| async move {
                endpoint.close().await;
                // That returns at once if the task was first.
                let _ = closes.await;
            }))
            .await;
        }

        #[cfg(test)]
        pub(super) fn hold_places(&self) -> tokio::sync::SemaphorePermit<'_> {
            self.places.try_acquire_many(MOST_TRIES as u32).unwrap()
        }

        #[cfg(test)]
        pub(super) fn relay_is_free(&self) -> bool {
            self.relays.as_ref().is_some_and(|relays| relays.free())
        }

        #[cfg(test)]
        pub(super) fn extra(&self) -> Vec<Endpoint> {
            lock(&self.extra)
                .iter()
                .map(|(own, _)| own.clone())
                .collect()
        }
    }

    /// Dials the one way in `to`.
    async fn alone(
        endpoint: &Endpoint,
        to: EndpointAddr,
        relays: Option<&Relays>,
        alpn: &[u8],
        options: ConnectOptions,
        refused: &Refused,
        place: impl Future<Output = Option<OwnedSemaphorePermit>>,
    ) -> Option<(Connection, Own)> {
        let relay = to.relay_urls().next();
        let builder = match relay {
            Some(relay) => {
                let builder = relays?.only(std::slice::from_ref(relay))?;
                // The retry must also keep off LAN interfaces during loopback tests.
                if crate::lan::loopback_only() {
                    builder.clear_ip_transports()
                } else {
                    builder
                }
            }
            None => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .dns_resolver(iroh::dns::DnsResolver::builder().disable_fallback().build())
                .clear_ip_transports()
                .bind_addr(everywhere(endpoint, &to)?)
                .ok()?,
        };
        let builder = builder
            .portmapper_config(PortmapperConfig::Disabled)
            .secret_key(endpoint.secret_key().clone())
            .transport_config(v2::transport());
        let place = place.await?;
        // The endpoint may have started serving or connected while we waited.
        if relay.is_some() && !relays?.free() {
            return None;
        }
        let mut own = Own(builder.bind().await.ok()?, Some(place));
        let conn = connect(&own.0, to, alpn, options).await;
        let conn = conn.inspect_err(|error| _ = refused.note(error)).ok()?;
        own.1 = None;
        Some((conn, own))
    }

    /// Where to bind a socket for the address in `to`. `None` if `endpoint` has
    /// none on all networks for that: an app that keeps off a network, such as
    /// one that shows its peers only a relay, does so on purpose.
    fn everywhere(endpoint: &Endpoint, to: &EndpointAddr) -> Option<SocketAddr> {
        let all: IpAddr = match to.ip_addrs().next()? {
            SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let all = crate::lan::held((all, 0).into()).ok()?;
        let mut bound = endpoint.bound_sockets().into_iter();
        bound.any(|own| own.ip() == all.ip()).then_some(all)
    }

    /// An endpoint for one connection. Dropped, it closes in order, and then
    /// gives its place back.
    struct Own(Endpoint, Option<OwnedSemaphorePermit>);

    impl Drop for Own {
        fn drop(&mut self) {
            let (endpoint, place) = (self.0.clone(), self.1.take());
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    endpoint.close().await;
                    drop(place);
                });
            }
        }
    }

    async fn connect(
        endpoint: &Endpoint,
        addr: EndpointAddr,
        alpn: &[u8],
        options: ConnectOptions,
    ) -> Result<Connection, ConnectError> {
        let connecting = endpoint.connect_with_opts(addr, alpn, options);
        Ok(connecting.await?.await?)
    }

    /// The connection of `usual`, or of `other` if that fails or takes long. The
    /// one that comes second ends before it said anything.
    pub(crate) async fn either<T, E>(
        usual: impl Future<Output = Result<T, E>>,
        other: impl Future<Output = Option<T>>,
    ) -> Result<T, E> {
        tokio::pin!(usual, other);
        match tokio::time::timeout(ALONE, &mut usual).await {
            Ok(Ok(made)) => return Ok(made),
            Ok(Err(error)) => return other.await.ok_or(error),
            Err(_) => {}
        }
        tokio::select! {
            made = &mut usual => match made {
                Ok(made) => Ok(made),
                Err(error) => other.await.ok_or(error),
            },
            made = &mut other => match made {
                Some(made) => Ok(made),
                None => usual.await,
            },
        }
    }

    /// Whether QUIC gave up on a silent peer, which it does after 30 s: there was
    /// no connection that could be lost.
    pub(crate) fn unanswered(error: &ConnectError) -> bool {
        matches!(cause(error), Some(ConnectionError::TimedOut))
    }

    /// Whether something answered that takes none of the protocols offered: TLS
    /// alert 120, `no_application_protocol` (RFC 7301 §3.2).
    pub(crate) fn incompatible(error: &ConnectError) -> bool {
        matches!(cause(error), Some(ConnectionError::ConnectionClosed(close))
            if close.error_code == TransportErrorCode::crypto(120))
    }

    fn cause(error: &ConnectError) -> Option<&ConnectionError> {
        match error {
            ConnectError::Connection { source, .. }
            | ConnectError::Connecting {
                source: ConnectingError::ConnectionError { source, .. },
                ..
            } => Some(source),
            _ => None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_place_must_be_available_before_the_deadline() {
        let alone = Alone::default();
        let refused = Refused::default();
        let until = Instant::now() + LEARN;
        assert!(alone.place(until, &refused).await.is_some());
        tokio::time::advance(LEARN).await;
        assert!(alone.place(until, &refused).await.is_none());
        assert!(refused.waited());
    }
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
pub(crate) mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::endpoint::{IncomingAddr, presets};
    use iroh::{RelayMode, TransportAddr};

    use super::alone::{ALONE, MOST_TRIES, REFUSED};
    use super::*;
    use crate::private::Private;
    use crate::v2;

    /// Accepts every connection to `there` until it closes.
    pub(crate) fn accept(there: &Endpoint) -> tokio::task::JoinHandle<()> {
        let there = there.clone();
        tokio::spawn(async move {
            while let Some(incoming) = there.accept().await {
                tokio::spawn(async move { Some(incoming.await.ok()?.closed().await) });
            }
        })
    }

    /// A second address of `to`, for any number of dialers. What comes in goes
    /// on after `delay`. The answers go back only if `answers`.
    pub(crate) async fn way_to(to: &Endpoint, delay: Duration, answers: bool) -> SocketAddr {
        use std::collections::HashMap;
        use tokio::net::UdpSocket;

        let to = v4(to);
        let any = "127.0.0.1:0";
        let here = Arc::new(UdpSocket::bind(any).await.unwrap());
        let at = here.local_addr().unwrap();
        tokio::spawn(async move {
            let mut dialers = HashMap::new();
            let mut packet = [0; 2048];
            loop {
                // Windows reports a dialer that closed as an error here.
                let Ok((n, from)) = here.recv_from(&mut packet).await else {
                    continue;
                };
                if let std::collections::hash_map::Entry::Vacant(new) = dialers.entry(from) {
                    let there = Arc::new(UdpSocket::bind(any).await.unwrap());
                    let (back, here) = (there.clone(), here.clone());
                    tokio::spawn(async move {
                        let mut packet = [0; 2048];
                        loop {
                            if let Ok(n) = back.recv(&mut packet).await
                                && answers
                            {
                                let _ = here.send_to(&packet[..n], from).await;
                            }
                        }
                    });
                    there.connect(to).await.unwrap();
                    new.insert(there);
                }
                let (there, packet) = (dialers[&from].clone(), packet[..n].to_vec());
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = there.send(&packet).await;
                });
            }
        });
        at
    }

    fn v4(of: &Endpoint) -> SocketAddr {
        let sockets = of.bound_sockets();
        let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }

    async fn endpoint(lookup: MemoryLookup) -> Endpoint {
        let builder = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .address_lookup(lookup)
            .alpns(vec![v2::ALPN.to_vec()]);
        let builder = crate::lan::hold(builder, 0).unwrap();
        builder.bind().await.unwrap()
    }

    /// The first address to arrive wins the handshake at the other peer, so one
    /// whose answers get lost must not take the others with it (#358).
    #[tokio::test]
    async fn an_address_without_a_way_back_does_not_block_the_others() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let dead = way_to(&there, Duration::ZERO, false).await;
        let slow = way_to(&there, Duration::from_millis(50), true).await;
        let addr = EndpointAddr::from_parts(there.id(), [dead, slow].map(TransportAddr::Ip));

        let looked_up = MemoryLookup::new();
        looked_up.add_endpoint_info(addr.clone());
        for (lookup, to) in [
            (MemoryLookup::new(), addr.clone()),
            (looked_up, there.id().into()),
        ] {
            let here = endpoint(lookup).await;
            let dialer = Dialer::new(here.clone());
            let options = ConnectOptions::new();
            let conn = dialer.connect(to, v2::ALPN, options).await.unwrap();
            assert_eq!(conn.remote_id(), there.id());
            assert_eq!(dialer.alone.extra().len(), 1);
            // It lasts after the tries that lost are gone.
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(conn.close_reason().is_none());

            // It starts to close by itself, and `close` waits for the end of that.
            let own = dialer.alone.extra()[0].clone();
            conn.close(0u32.into(), b"");
            own.closed().await;
            dialer.close().await;
            assert!(own.is_closed());
            assert!(!here.is_closed());
            here.close().await;
        }
        there.close().await;
        accepted.await.unwrap();
    }

    /// Another program has an old address of the peer now, and answers first: one
    /// that speaks something else, or PeerDrop with a key of its own.
    #[tokio::test]
    async fn a_stranger_at_an_old_address_does_not_keep_the_peer_away() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let good = way_to(&there, Duration::from_millis(50), true).await;
        for speaks in [&b"another app"[..], v2::ALPN] {
            let stranger = endpoint(MemoryLookup::new()).await;
            stranger.set_alpns(vec![speaks.to_vec()]);
            let answers = accept(&stranger);
            let old = way_to(&stranger, Duration::ZERO, true).await;
            let here = endpoint(MemoryLookup::new()).await;
            let dialer = Dialer::new(here.clone());
            let dial = async |ways: &[SocketAddr]| {
                let ways = ways.iter().copied().map(TransportAddr::Ip);
                let addr = EndpointAddr::from_parts(there.id(), ways);
                let (options, refused) = (ConnectOptions::new(), Refused::default());
                let made = dialer.dial(addr.clone(), v2::ALPN, options, &refused);
                (made.await, dialer.tried_all(&addr, false, &refused).await)
            };
            // Alone, it ends the attempt at once.
            let (refused, all) = tokio::time::timeout(ALONE, dial(&[old])).await.unwrap();
            assert_eq!(incompatible(&refused.unwrap_err()), speaks != v2::ALPN);
            assert!(all);
            let (conn, _) = dial(&[old, good]).await;
            assert_eq!(conn.unwrap().remote_id(), there.id());
            dialer.close().await;
            here.close().await;
            stranger.close().await;
            answers.await.unwrap();
        }
        there.close().await;
        accepted.await.unwrap();
    }

    /// The tries began before the refusal, which still limits them.
    #[tokio::test]
    async fn a_late_refusal_does_not_wait_for_a_silent_address() {
        let stranger = endpoint(MemoryLookup::new()).await;
        stranger.set_alpns(vec![b"another app".to_vec()]);
        let answers = accept(&stranger);
        let late = way_to(&stranger, ALONE + Duration::from_secs(1), true).await;
        let silent = way_to(&stranger, Duration::ZERO, false).await;
        let here = endpoint(MemoryLookup::new()).await;
        let dialer = Dialer::new(here.clone());
        let addr = EndpointAddr::from_parts(stranger.id(), [late, silent].map(TransportAddr::Ip));
        let refused = dialer.connect(addr, v2::ALPN, ConnectOptions::new());
        // It comes after 5 seconds, and the other address then has 4 more (#636).
        let refused = tokio::time::timeout(Duration::from_secs(12), refused).await;
        assert!(incompatible(&refused.unwrap().unwrap_err()));
        dialer.close().await;
        here.close().await;
        stranger.close().await;
        answers.await.unwrap();
    }

    /// The refusal of the usual way can get lost for long, and that of a try is
    /// the same answer.
    #[tokio::test]
    async fn a_refusal_that_only_a_try_hears_limits_the_dial_too() {
        let stranger = endpoint(MemoryLookup::new()).await;
        stranger.set_alpns(vec![b"another app".to_vec()]);
        let here = endpoint(MemoryLookup::new()).await;
        let usual = v4(&here).port();
        let there = stranger.clone();
        let answers = tokio::spawn(async move {
            let mut unheard = Vec::new();
            while let Some(incoming) = there.accept().await {
                match incoming.remote_addr() {
                    IncomingAddr::Ip(from) if from.port() == usual => unheard.push(incoming),
                    _ => drop(incoming.await),
                }
            }
        });
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ways = [v4(&stranger), silent.local_addr().unwrap()];
        let addr = EndpointAddr::from_parts(stranger.id(), ways.map(TransportAddr::Ip));
        let dialer = Dialer::new(here.clone());
        let refused = dialer.connect(addr, v2::ALPN, ConnectOptions::new());
        // It comes after 2 seconds, and the other address then has 4 more (#636).
        let refused = tokio::time::timeout(Duration::from_secs(9), refused).await;
        assert!(incompatible(&refused.unwrap().unwrap_err()));
        dialer.close().await;
        here.close().await;
        stranger.close().await;
        answers.await.unwrap();
    }

    /// Several peers that are away have many addresses each (#636).
    #[tokio::test]
    async fn all_dials_share_the_places_for_tries_and_give_them_back() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let dead = way_to(&there, Duration::ZERO, false).await;
        let slow = way_to(&there, Duration::from_millis(50), true).await;
        let here = endpoint(MemoryLookup::new()).await;
        let usual = v4(&here).port();
        let dialer = Dialer::new(here.clone());

        let mut silent = Vec::new();
        for _ in 0..16 {
            silent.push(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        }
        let ways = silent.iter().map(|at| at.local_addr().unwrap());
        let ways: Vec<_> = ways.map(TransportAddr::Ip).collect();
        let away = n0_future::join_all((0..6).map(|_| {
            let id = iroh::SecretKey::generate().public();
            let addr = EndpointAddr::from_parts(id, ways.clone());
            dialer.connect(addr, v2::ALPN, ConnectOptions::new())
        }));
        let away = tokio::time::timeout(ALONE * 3, away);
        let waits = async {
            // After the others, so that they have all places.
            tokio::time::sleep(ALONE / 2).await;
            let addr = EndpointAddr::from_parts(there.id(), [dead, slow].map(TransportAddr::Ip));
            let conn = dialer.connect(addr, v2::ALPN, ConnectOptions::new());
            tokio::pin!(conn);
            let early = tokio::time::timeout(ALONE * 2, &mut conn).await;
            assert!(early.is_err(), "it did not wait for a place");
            tokio::time::timeout(ALONE * 4, conn).await.unwrap()
        };
        let (away, conn) = tokio::join!(away, waits);
        assert!(away.is_err(), "nobody answers there");
        assert_eq!(conn.unwrap().remote_id(), there.id());

        let mut sockets = std::collections::BTreeSet::new();
        for at in silent {
            while let Ok((_, from)) = at.try_recv_from(&mut [0; 2048]) {
                sockets.insert(from.port());
            }
        }
        sockets.remove(&usual);
        assert_eq!(sockets.len(), MOST_TRIES);
        dialer.close().await;
        here.close().await;
        there.close().await;
        accepted.await.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_with_no_places_left_is_retryable() {
        use crate::link::{Link, Mode};
        use crate::{Error, Node, NodeOptions};

        let stranger = endpoint(MemoryLookup::new()).await;
        stranger.set_alpns(vec![b"another app".to_vec()]);
        let answers = accept(&stranger);
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut link = Link::new(stranger.id().to_string(), Mode::Push);
        link.addrs = vec![v4(&stranger), silent.local_addr().unwrap()];
        let here = Node::start(NodeOptions::default()).await.unwrap();
        let _held = here.dialer.alone.hold_places();
        let start = tokio::time::Instant::now();
        let error = here
            .version(&link, Duration::from_secs(20))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Connection(_)), "{error}");
        assert!(start.elapsed() >= Duration::from_secs(10));
        here.close().await;
        stranger.close().await;
        answers.await.unwrap();
    }

    /// A program at an old address refuses at once. The peer takes 3 seconds to
    /// answer, or gets its place just before the short wait ends (#655).
    #[tokio::test]
    async fn a_refusal_leaves_time_for_a_slow_or_late_try() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let stranger = endpoint(MemoryLookup::new()).await;
        stranger.set_alpns(vec![b"another app".to_vec()]);
        let answers = accept(&stranger);
        for (delay, waits) in [(3000, false), (500, true)] {
            let slow = way_to(&there, Duration::from_millis(delay), true).await;
            let ways = [v4(&stranger), slow].map(TransportAddr::Ip);
            let addr = EndpointAddr::from_parts(there.id(), ways);
            let here = endpoint(MemoryLookup::new()).await;
            let dialer = Dialer::new(here.clone());
            let held = waits.then(|| dialer.alone.hold_places());
            let (options, refused) = (ConnectOptions::new(), Refused::default());
            let conn = dialer.dial(addr.clone(), v2::ALPN, options, &refused);
            let frees = async {
                tokio::time::sleep(REFUSED - Duration::from_millis(100)).await;
                drop(held);
            };
            let (conn, ()) = tokio::join!(conn, frees);
            assert_eq!(conn.unwrap().remote_id(), there.id(), "waits: {waits}");
            // A refusal is not final after a try that waited.
            assert_eq!(dialer.tried_all(&addr, false, &refused).await, !waits);
            dialer.close().await;
            here.close().await;
        }
        stranger.close().await;
        there.close().await;
        answers.await.unwrap();
        accepted.await.unwrap();
    }

    /// A stranger refuses a try before the lookup finds the peer.
    #[tokio::test]
    async fn a_refused_try_does_not_end_the_search_for_addresses() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let stranger = endpoint(MemoryLookup::new()).await;
        let answers = accept(&stranger);
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ways = [v4(&stranger), silent.local_addr().unwrap()];
        let addr = EndpointAddr::from_parts(there.id(), ways.map(TransportAddr::Ip));
        let here = endpoint(MemoryLookup::new()).await;
        let dialer = Dialer::new(here.clone());
        let (options, refused) = (ConnectOptions::new(), Default::default());
        let tries = dialer
            .alone
            .one_by_one(&here, &addr, v2::ALPN, &options, &refused);
        let found = async {
            tokio::time::sleep(ALONE).await;
            let found = EndpointAddr::new(there.id()).with_ip_addr(v4(&there));
            here.connect(found, v2::ALPN).await.unwrap()
        };
        let both = async { tokio::join!(tries, found) };
        let (made, _) = tokio::time::timeout(ALONE * 4, both).await.unwrap();
        assert_eq!(made.unwrap().remote_id(), there.id());
        dialer.close().await;
        here.close().await;
        stranger.close().await;
        there.close().await;
        answers.await.unwrap();
        accepted.await.unwrap();
    }

    #[tokio::test]
    async fn a_connection_to_one_address_ends_with_the_endpoint() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let dead = way_to(&there, Duration::ZERO, false).await;
        let slow = way_to(&there, Duration::from_millis(50), true).await;
        let addr = EndpointAddr::from_parts(there.id(), [dead, slow].map(TransportAddr::Ip));
        for endpoint_first in [true, false] {
            let here = endpoint(MemoryLookup::new()).await;
            let dialer = Dialer::new(here.clone());
            let options = ConnectOptions::new();
            let conn = dialer.connect(addr.clone(), v2::ALPN, options);
            let conn = conn.await.unwrap();
            if endpoint_first {
                here.close().await;
            }
            dialer.close().await;
            assert!(conn.close_reason().is_some());
            here.close().await;
        }
        there.close().await;
        accepted.await.unwrap();
    }

    /// An endpoint can keep off a network on purpose. The tries keep off it too.
    #[tokio::test]
    async fn nothing_is_tried_from_a_network_that_the_endpoint_is_not_on() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let dead = way_to(&there, Duration::ZERO, false).await;
        let slow = way_to(&there, Duration::from_millis(50), true).await;
        let addr = EndpointAddr::from_parts(there.id(), [dead, slow].map(TransportAddr::Ip));

        let relay: iroh::RelayUrl = "https://relay.invalid".parse().unwrap();
        let relay_only = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::custom([relay]))
            .clear_ip_transports();
        // Under the switch, 127.0.0.1 stands for all networks.
        let one = if crate::lan::loopback_only() {
            "127.0.0.2:0"
        } else {
            "127.0.0.1:0"
        };
        let one_network = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr(one)
            .unwrap();
        for builder in [relay_only, one_network] {
            let here = builder.bind().await.unwrap();
            let dialer = Dialer::new(here.clone());
            let options = ConnectOptions::new();
            let conn = dialer.connect(addr.clone(), v2::ALPN, options);
            let conn = tokio::time::timeout(Duration::from_secs(5), conn).await;
            assert!(!matches!(conn, Ok(Ok(_))), "{:?}", here.bound_sockets());
            assert!(dialer.alone.extra().is_empty());
            here.close().await;
        }
        there.close().await;
        accepted.await.unwrap();
    }

    #[tokio::test]
    async fn a_relay_is_free_until_a_connection_is_open_or_the_endpoint_serves() {
        let there = endpoint(MemoryLookup::new()).await;
        let accepted = accept(&there);
        let way = way_to(&there, Duration::ZERO, true).await;
        let addr = EndpointAddr::from_parts(there.id(), [TransportAddr::Ip(way)]);
        let here = endpoint(MemoryLookup::new()).await;
        let dialer = Dialer::with_relays(here.clone(), Private::default(), None, None);
        assert!(dialer.alone.relay_is_free());
        for _ in 0..3 {
            let options = ConnectOptions::new();
            let conn = dialer.connect(addr.clone(), v2::ALPN, options);
            let conn = conn.await.unwrap();
            assert!(!dialer.alone.relay_is_free(), "a connection is open");
            conn.close(0u32.into(), b"");
            // One that ended is not kept.
            assert!(dialer.alone.relay_is_free());
        }
        dialer.serves();
        assert!(!dialer.alone.relay_is_free());
        assert!(!Dialer::new(here.clone()).alone.relay_is_free());
        here.close().await;
        there.close().await;
        accepted.await.unwrap();
    }

    #[tokio::test]
    async fn a_single_relay_retry_uses_the_chosen_proxy() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::net::TcpListener;

        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", proxy.local_addr().unwrap());
        let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = relay.local_addr().unwrap();
        let here = crate::Node::start(crate::NodeOptions::default())
            .await
            .unwrap();
        let dialer = Dialer::with_relays(
            here.endpoint().clone(),
            Private::default(),
            Some(url.parse().unwrap()),
            None,
        );
        let addr = EndpointAddr::new(iroh::SecretKey::generate().public())
            .with_ip_addr(target)
            .with_relay_url(format!("https://{target}").parse().unwrap());
        let (options, refused) = (ConnectOptions::new(), Default::default());
        let tries = dialer
            .alone
            .one_by_one(here.endpoint(), &addr, v2::ALPN, &options, &refused);
        let request = async {
            let (stream, _) = proxy.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("CONNECT {target} HTTP/1.1\r\n"));
        };
        tokio::select! {
            () = request => {}
            _ = relay.accept() => panic!("retry went direct"),
            _ = tries => panic!("retry ended before contacting the proxy"),
            () = tokio::time::sleep(Duration::from_secs(5)) => panic!("no proxy request"),
        }
        here.close().await;
    }

    /// A lookup can find a second address long after the first look.
    #[tokio::test]
    async fn a_relay_that_came_into_use_meanwhile_is_not_tried() {
        let there = endpoint(MemoryLookup::new()).await;
        let dead = way_to(&there, Duration::ZERO, false).await;
        for (used, queued) in [(false, false), (true, false), (true, true)] {
            let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", relay.local_addr().unwrap());
            let url: iroh::RelayUrl = url.parse().unwrap();
            let here = endpoint(MemoryLookup::new()).await;
            let dialer = Dialer::with_relays(here.clone(), Private::default(), None, None);
            let mut addr = EndpointAddr::new(there.id()).with_relay_url(url);
            if queued {
                addr = addr.with_ip_addr(dead);
            }
            let (options, refused) = (ConnectOptions::new(), Default::default());
            let alone = &dialer.alone;
            let held = queued.then(|| alone.hold_places());
            let tries = alone.one_by_one(&here, &addr, v2::ALPN, &options, &refused);
            let found = async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if queued {
                    assert!(refused.waited());
                }
                if used {
                    dialer.serves();
                }
                drop(held);
                let found = EndpointAddr::new(there.id()).with_ip_addr(dead);
                let _ = here.connect(found, v2::ALPN).await;
            };
            let tried = tokio::select! {
                _ = async { tokio::join!(tries, found) } => unreachable!("nobody answers"),
                came = relay.accept() => came.is_ok(),
                () = tokio::time::sleep(Duration::from_secs(4)) => false,
            };
            assert_eq!(tried, !used);
            here.close().await;
        }
        there.close().await;
    }
}
