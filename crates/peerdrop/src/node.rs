//! A PeerDrop peer on its own iroh endpoint (spec §4): for programs that
//! don't have one already.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::connection::{Connection, WeakConnection};
use hyper_util::client::proxy::matcher::Matcher;
use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
use iroh::endpoint::{
    BindOpts, Builder, ConnectError, ConnectOptions, ConnectWithOptsError, ConnectingError,
    ConnectionError, IncomingAddr, PortmapperConfig, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, SecretKey, TransportAddr};
use n0_future::{FuturesUnordered, StreamExt, join_all};

use crate::ALPN;
use crate::client::{Probed, Session};
use crate::control::Error;
use crate::lan::Lan;
use crate::link::{Link, Mode};
use crate::nearby::Nearby;
use crate::private::Private;
use crate::serve::{Handshakes, Host, Server, origin};
use crate::state::{State, lock};
use crate::token::Secret;
use crate::v2::route::{self, Ours};
use crate::v2::{self, RoutePolicy};
use crate::wire::Profile;

#[derive(Clone, Default)]
pub struct NodeOptions {
    /// This peer's identity. Keep it to ask about or retry a delivery later.
    /// `None` makes a new one.
    pub key: Option<[u8; 32]>,
    /// Uses n0's public relays and lookup, so peers on other networks reach
    /// each other. Without it only the addresses in a link are tried. The
    /// route policy limits it: `direct_only` leaves the lookup of addresses,
    /// `local_only` leaves nothing, and `private_only` what is in `private`.
    /// With a proxy for HTTPS, `direct_only` uses only the system DNS servers
    /// for lookup, without HTTP or fallback servers. The proxy can come from the
    /// environment, and from the settings of Windows or macOS in an app that
    /// turns on `system-proxy` of `reqwest`.
    pub internet: bool,
    /// Which paths this peer allows, over v1 too. It holds before the endpoint
    /// exists, so another policy takes another node (v2 §5.1).
    ///
    /// `direct_only` has no relay, also none to find a way through two routers
    /// that hide their devices. `local_only` uses the networks that this device
    /// is on when the node starts: on others, start it again. [`Node::moved`]
    /// says when.
    pub route_policy: RoutePolicy,
    /// The relays and lookup services for `private_only`. Any other policy
    /// would use public ones beside them, so it refuses a list.
    pub private: Private,
    /// Relays of volunteers (v2 §11.8), such as `https://relay.example/`, in
    /// place of the public ones of n0. Only under `auto`: every other policy
    /// refuses them. The caller chose them from a list and reached each one.
    /// A link names the home relay and the first other candidate on this
    /// list, if any. A peer following it may contact both volunteers.
    /// They count as public relays, and lookup stays as it is. `private`
    /// may then hold `authorities` for them, and nothing else.
    pub volunteers: Vec<String>,
    /// The UDP port to listen on. `None` or zero takes any. IPv6 is optional.
    pub port: Option<u16>,
    /// Lists `x-compress-zstd` over v2 (§11.6): files that shrink go packed to
    /// a peer that lists it too, and packed files from it are taken. An
    /// experiment, off unless a person turns it on.
    pub compress: bool,
    /// Lists `x-small-batch` over v2 (§11.9): small whole files (up to 256 KiB)
    /// travel sequentially on `mode = 2` batch streams between peers that both
    /// list it. An experiment, off unless a person turns it on.
    pub small_batch: bool,
    /// Also listens for TCP on the local networks, on the same port number as
    /// `port`, and says so in its links. With no fixed port, the node tries
    /// another IPv4 UDP port if TCP cannot share it. If a peer does not
    /// answer soon and its link offers TCP, try it there as well. An
    /// experiment without an outside review, off unless a person turns it on.
    #[cfg(feature = "lan-tcp")]
    pub lan_tcp: bool,
}

/// Without the key, which is a secret.
impl std::fmt::Debug for NodeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeOptions")
            .field("internet", &self.internet)
            .field("route_policy", &self.route_policy)
            .field("private", &self.private)
            .field("volunteers", &self.volunteers.len())
            .field("port", &self.port)
            .field("compress", &self.compress)
            .field("small_batch", &self.small_batch)
            .finish_non_exhaustive()
    }
}

impl NodeOptions {
    /// Whether a node can start with these and keep to them. [`Node::start`]
    /// checks it too.
    pub fn check(&self) -> Result<(), Error> {
        let keeps = self.internet && self.route_policy == RoutePolicy::PrivateOnly;
        let auto = self.internet && self.route_policy == RoutePolicy::Auto;
        if !self.volunteers.is_empty() && !auto {
            return Err(Error::Invalid(
                "relays of volunteers take the route policy `auto`: any other one names its \
                 own relays or has none"
                    .into(),
            ));
        }
        self.volunteers()?;
        // Authorities alone may go with them: a group's own, or a test's.
        let for_volunteers = !self.volunteers.is_empty()
            && self.private.relays.is_empty()
            && self.private.lookup.is_empty();
        if !keeps && !for_volunteers && !self.private.is_empty() {
            return Err(Error::Invalid(
                "a list of relays and lookup services takes the route policy `private_only`, \
                 and can't go with only the addresses in a link"
                    .into(),
            ));
        }
        self.private.relays()?;
        self.private.check_lookup_proxies()?;
        self.private.certificates()?;
        Ok(())
    }

    fn volunteers(&self) -> Result<Vec<iroh::RelayUrl>, Error> {
        let parse = |text: &String| {
            let url = text.parse::<iroh::RelayUrl>().ok();
            let url = url.filter(|url| url.scheme() == "https" && url.host().is_some());
            url.ok_or_else(|| Error::Invalid(format!("{text} is not the https address of a relay")))
        };
        self.volunteers.iter().map(parse).collect()
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    endpoint: Endpoint,
    internet: bool,
    route: Ours,
    volunteers: Arc<[iroh::RelayUrl]>,
    /// For the endpoints of [`one_by_one`](Self::one_by_one).
    private: Private,
    /// Those that carry a connection now.
    extra: Arc<Mutex<Vec<Extra>>>,
    /// What this node dialled, and whether it answers others: see
    /// [`relay_is_free`](Self::relay_is_free).
    dialled: Arc<Mutex<Vec<WeakConnection>>>,
    serves: Arc<AtomicBool>,
    follow: Option<Arc<n0_future::task::AbortOnDropHandle<()>>>,
    /// Local networks and the requested port, even while IPv4 is absent.
    lan: Option<(Lan, Option<u16>)>,
    #[cfg(feature = "lan-tcp")]
    tcp: Option<crate::lan_tcp::LanTcp>,
    /// Ends with the last clone of this node.
    #[cfg(target_os = "linux")]
    pinned: Option<Arc<n0_future::task::AbortOnDropHandle<()>>>,
}

/// Whether HTTPS requests to public servers would go through a proxy.
fn https_proxy_is_set() -> bool {
    // An exception names some hosts, but the lookups ask several. Only `*` exempts this one.
    "https://any.invalid/"
        .parse()
        .is_ok_and(|any| Matcher::from_system().intercept(&any).is_some())
}

impl Node {
    pub async fn start(options: NodeOptions) -> Result<Self, Error> {
        let node = Self::start_udp(&options).await?;
        #[cfg(feature = "lan-tcp")]
        if options.lan_tcp {
            let fixed = options.port.filter(|port| *port != 0);
            let sockets = node.endpoint.bound_sockets();
            let udp = sockets.iter().find(|s| s.is_ipv4()).map(SocketAddr::port);
            let key = node.endpoint.secret_key().to_bytes();
            let listen = |port| {
                let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
                crate::lan_tcp::LanTcp::listen(&key, addr)
            };
            // Receivers save one port. Windows can exclude a whole range
            // from TCP alone, so let TCP choose the port on the second try.
            let (mut node, tcp) = match listen(fixed.or(udp).unwrap_or(0)) {
                Ok(tcp) => (node, tcp),
                Err(error) => {
                    node.close().await;
                    if fixed.is_some() {
                        return Err(error);
                    }
                    drop(node);
                    let mut options = options;
                    options.key = Some(key);
                    let mut pair = async |port| {
                        let tcp = listen(port)?;
                        options.port = Some(tcp.addr()?.port());
                        let node = Self::start_udp(&options).await?;
                        Ok::<_, Error>((node, tcp))
                    };
                    let mut bound = pair(0).await;
                    // Windows can give TCP consecutive ports from a range reserved for UDP.
                    #[cfg(windows)]
                    for _ in 0..8 {
                        use rand::RngExt as _;
                        if bound.is_ok() {
                            break;
                        }
                        let port = rand::rng().random_range(49_152..=u16::MAX);
                        bound = pair(port).await;
                    }
                    #[cfg(not(windows))]
                    if bound.is_err() {
                        bound = pair(0).await;
                    }
                    bound?
                }
            };
            node.tcp = Some(tcp);
            return Ok(node);
        }
        Ok(node)
    }

    async fn start_udp(options: &NodeOptions) -> Result<Self, Error> {
        let key = options.key.map(|key| SecretKey::from_bytes(&key));
        let policy = options.route_policy;
        options.check()?;
        let private = &options.private;
        let private_only = policy == RoutePolicy::PrivateOnly;
        let relays = private.relays()?;
        let relayless = !options.internet
            || match policy {
                RoutePolicy::Auto => false,
                RoutePolicy::PrivateOnly => relays.is_empty(),
                RoutePolicy::DirectOnly | RoutePolicy::LocalOnly => true,
            };
        let volunteers = options.volunteers()?;
        let mut backup = None;
        // Built up from nothing, so that what a policy forbids was never there.
        let mut builder = if relayless || private_only {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        } else {
            Endpoint::builder(presets::N0)
        };
        if !options.internet || policy == RoutePolicy::LocalOnly {
            // IP addresses only. Skip both gateway discovery and the default
            // resolver, which reads OS settings (via JNI on Android) and
            // installs public fallback servers. check() excludes private
            // services when internet is off.
            let offline = iroh::dns::DnsResolver::builder().disable_fallback().build();
            builder = builder
                .dns_resolver(offline)
                .portmapper_config(PortmapperConfig::Disabled);
        } else if private_only {
            builder = private.apply(builder, &relays)?;
        } else if !volunteers.is_empty() {
            let authorities = private.certificates()?;
            let map = RelayMap::from_iter(volunteers.iter().cloned());
            if map.len() > 1 {
                backup = Some(map.clone());
            }
            builder = builder.relay_mode(RelayMode::Custom(map));
            if !authorities.is_empty() {
                let trusted = iroh::tls::CaTlsConfig::embedded().with_extra_roots(authorities);
                builder = builder.ca_tls_config(trusted);
            }
        } else if policy == RoutePolicy::DirectOnly {
            // Both pkarr and fallback DNS can make HTTPS requests through
            // an ambient proxy. Keep the host's DNS without changing its env.
            if https_proxy_is_set() {
                let dns = iroh::dns::DnsResolver::builder()
                    .with_system_defaults()
                    .disable_fallback()
                    .build();
                builder = builder.dns_resolver(dns);
            } else {
                builder = builder.address_lookup(PkarrResolver::n0_dns());
            }
            builder = builder.address_lookup(DnsAddressLookup::n0_dns());
        }
        builder = builder
            .secret_key(key.unwrap_or_else(SecretKey::generate))
            .transport_config(v2::transport())
            .alpns(vec![v2::ALPN.to_vec(), ALPN.to_vec()]);
        let lan = (policy == RoutePolicy::LocalOnly).then(|| Lan::now().bindable());
        if let Some(lan) = &lan {
            builder = on_the_lan(builder, lan, options.port.unwrap_or(0))?;
        } else if let Some(port) = options.port {
            // Reusing a saved port must keep the default optional IPv6 socket.
            builder = builder
                .clear_ip_transports()
                .bind_addr((Ipv4Addr::UNSPECIFIED, port))
                .map_err(Error::connection)?
                .bind_addr_with_opts(
                    (Ipv6Addr::UNSPECIFIED, port),
                    BindOpts::default().set_is_required(false),
                )
                .map_err(Error::connection)?;
        }
        let endpoint = builder.bind().await.map_err(Error::connection)?;
        private.look_up(&endpoint, &relays)?;
        Ok(Self {
            #[cfg(target_os = "linux")]
            pinned: lan.is_some().then(|| keep_pinned(&endpoint)).transpose()?,
            lan: lan.map(|networks| (networks, options.port)),
            #[cfg(feature = "lan-tcp")]
            tcp: None,
            follow: backup.map(|map| follow_home(&endpoint, map)),
            endpoint,
            internet: options.internet,
            volunteers: volunteers.into(),
            private: options.private.clone(),
            extra: Arc::default(),
            dialled: Arc::default(),
            serves: Arc::default(),
            route: Ours {
                policy,
                relayless,
                relays,
                dns: private.has_dns(),
                compress: options.compress && cfg!(not(target_family = "wasm")),
                small_batch: options.small_batch,
                strays: route::Strays::default(),
            },
        })
    }

    #[must_use]
    pub fn id(&self) -> String {
        self.endpoint.id().to_string()
    }

    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Whether this device has other local networks than when this node
    /// started, so that only a new node can use them. Only under `local_only`:
    /// any other node follows by itself.
    #[must_use]
    pub fn has_moved(&self) -> bool {
        self.lan
            .as_ref()
            .is_some_and(|(lan, _)| Lan::now().bindable() != *lan)
    }

    /// Resolves once this node [has moved](Self::has_moved). Give a new one the
    /// same key and the same [`State`], and let what still runs on this one end
    /// first.
    pub async fn moved(&self) {
        while !self.has_moved() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Reopen the UDP endpoint after [a move](Self::moved), keeping this
    /// node's identity, port and working TCP listeners. Wait for transfers
    /// to finish and drop other clones first. This consumes the old endpoint
    /// even if the port is no longer available. Other policies follow the
    /// network themselves and return the same node.
    #[cfg(feature = "lan-tcp")]
    pub async fn rebind_local(mut self) -> Result<Self, Error> {
        let Some((_, requested)) = self.lan.as_ref() else {
            return Ok(self);
        };
        let tcp = self.tcp.take();
        let bound = self.endpoint.bound_sockets();
        let port = match &tcp {
            Some(tcp) => Some(tcp.addr()?.port()),
            None => bound
                .iter()
                .find(|s| s.is_ipv4())
                .map(SocketAddr::port)
                .or(*requested),
        };
        let options = NodeOptions {
            key: Some(self.endpoint.secret_key().to_bytes()),
            route_policy: RoutePolicy::LocalOnly,
            internet: self.internet,
            port: port.filter(|port| *port != 0),
            compress: self.route.compress,
            small_batch: self.route.small_batch,
            lan_tcp: tcp.is_some(),
            ..NodeOptions::default()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let _ = tokio::time::timeout_at(deadline, self.close()).await;
        drop(self);
        // With no IPv4 address at first startup there may be no port yet.
        if options.port.is_none() {
            if let Some(tcp) = tcp {
                tcp.close().await;
            }
            return Self::start(options).await;
        }
        // The last handle can close on a worker after the endpoint shuts down.
        // A busy optional bind would silently leave that address out.
        for addr in bound {
            while Some(addr.port()) == options.port
                && tokio::time::Instant::now() < deadline
                && std::net::UdpSocket::bind(addr)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        let next = Self::start_udp(&options).await;
        if let Some(tcp) = &tcp {
            if next.is_err() {
                // A handshake may still hold a clone when the caller retries.
                tcp.close().await;
            } else {
                tcp.refresh();
            }
        }
        let mut next = next?;
        next.tcp = tcp;
        Ok(next)
    }

    /// Addresses the experimental TCP listener currently accepts. While
    /// serving, compare these with [`Link::lan_tcp`] to refresh a published
    /// link without restarting the node. Empty when the binding is off.
    #[cfg(feature = "lan-tcp")]
    #[must_use]
    pub fn lan_tcp_addresses(&self) -> Vec<SocketAddr> {
        self.tcp
            .as_ref()
            .map(|tcp| tcp.reachable())
            .unwrap_or_default()
    }

    /// A link to this peer as it can be reached now (§4.3).
    pub async fn link(&self, mode: Mode, token: Option<Secret>) -> Link {
        if !self.route.relayless {
            // Offline it works with the addresses alone.
            let online = self.endpoint.online();
            let _ = tokio::time::timeout(Duration::from_secs(10), online).await;
        }
        let addr = self.endpoint.addr();
        #[cfg(feature = "lan-tcp")]
        if let Some(tcp) = &self.tcp {
            tcp.refresh();
        }
        // The first hint is the current home. A retry can use the original
        // invitation if the peer has since moved to the other volunteer.
        let mut relays: Vec<_> = addr.relay_urls().map(ToString::to_string).collect();
        if let [home] = relays.as_slice()
            && let Some(other) = self.volunteers.iter().find(|url| url.as_str() != home)
        {
            relays.push(other.to_string());
        }
        let mut addrs: Vec<SocketAddr> = addr.ip_addrs().copied().collect();
        // Only good on this device, so it goes if there is another.
        if addrs.iter().any(|addr| !addr.ip().is_loopback()) {
            addrs.retain(|addr| !addr.ip().is_loopback());
        }
        Link {
            peer: self.id(),
            mode,
            relays,
            addrs,
            hosts: Vec::new(),
            #[cfg(feature = "lan-tcp")]
            lan_tcp: self.lan_tcp_addresses(),
            #[cfg(not(feature = "lan-tcp"))]
            lan_tcp: Vec::new(),
            token,
        }
    }

    /// Connects to the peer behind `link`.
    pub async fn connect(&self, link: &Link, within: Duration) -> Result<Session, Error> {
        let conn = self.dial(link, within, &[ALPN]).await?;
        Session::open(conn, self.id()).await
    }

    /// [`connect`](Self::connect) over PeerDrop v2, and greets as `profile`,
    /// or without any label if that is `None`.
    /// A peer that speaks only v1 can't be reached this way.
    pub async fn connect_v2(
        &self,
        link: &Link,
        within: Duration,
        profile: Option<&Profile>,
    ) -> Result<v2::Session, Error> {
        self.connect_v2_with(link, within, profile, &[]).await
    }

    /// [`connect_v2`](Self::connect_v2), listing the experiments that this
    /// peer's person turned on: [`X_EXEC_MODE`](v2::capability::X_EXEC_MODE)
    /// and [`X_SYMLINK`](v2::capability::X_SYMLINK) of v2 §11.4, whose items,
    /// from [`v2::from_paths_keeping`], go only to a peer that lists them too,
    /// [`X_TEXT_INTENT`](v2::capability::X_TEXT_INTENT) of §11.10,
    /// and [`X_PREVIEW`](v2::capability::X_PREVIEW) of §11.5: see
    /// [`FetchOptions::previews`](crate::FetchOptions). An app's own `x-`
    /// experiments (v2 §11.7) go too.
    pub async fn connect_v2_with(
        &self,
        link: &Link,
        within: Duration,
        profile: Option<&Profile>,
        experiments: &[&str],
    ) -> Result<v2::Session, Error> {
        let conn = self.dial_v2(link, within).await?;
        v2::Session::open_on(conn, self.id(), profile, self.route.clone(), experiments).await
    }

    async fn dial_v2(&self, link: &Link, within: Duration) -> Result<Connection, Error> {
        let start = Instant::now();
        // Before any name is looked up. `dial` checks what the names gave.
        let names = v2::link::allowed_by(link, self.routes(), &self.route).hosts;
        let mut link = link.clone();
        link.addrs
            .extend(self.resolve(&names, LOOKUP.min(within / 2)).await);
        let left = within.saturating_sub(start.elapsed());
        let usual = self.dial(&link, left, &[v2::ALPN]);
        #[cfg(feature = "lan-tcp")]
        if let Some(tcp) = self.tcp.as_ref().filter(|_| !link.lan_tcp.is_empty()) {
            let other = tokio::time::timeout(left, tcp.reach(&link.peer, &link.lan_tcp));
            return either(usual, async { other.await.ok()?.ok() }).await;
        }
        usual.await
    }

    /// The newest PeerDrop version that the peer behind `link` speaks: this
    /// peer offers all of its own, and the other one chooses. Nothing starts.
    pub async fn version(&self, link: &Link, within: Duration) -> Result<u32, Error> {
        let conn = self.dial(link, within, &[v2::ALPN, ALPN]).await?;
        let version = match conn.alpn() == v2::ALPN {
            true => v2::PROTOCOL,
            false => crate::wire::PROTOCOL,
        };
        conn.close(0u32.into(), b"");
        Ok(version)
    }

    /// Connects to the peer that showed or said `code`, and proves to it that
    /// this one knows it (v2 §11.2). [`Nearby::find_slot`] finds its `link`.
    ///
    /// Experimental: the cryptography has had no outside review. Use it only
    /// where a person turned it on.
    pub async fn connect_by_code(
        &self,
        link: &Link,
        within: Duration,
        state: &State,
        code: &v2::Code,
    ) -> Result<v2::Session, Error> {
        let conn = self.dial_v2(link, within).await?;
        v2::Session::open_by_code_on(conn, &self.id(), state, code, self.route.clone()).await
    }

    /// Asks who is behind `link`, over PeerDrop v2, without starting anything
    /// (v2 §10.2). `None`: it hides. What it says of itself proves nothing.
    pub async fn probe_v2(&self, link: &Link, within: Duration) -> Result<Option<Probed>, Error> {
        let start = Instant::now();
        let conn = self.dial_v2(link, within).await?;
        let left = within.saturating_sub(start.elapsed());
        let probed = n0_future::time::timeout(left, v2::probe(&conn)).await;
        probed.map_err(|_| Error::Timeout)?
    }

    /// Starts to pair with the peer behind `link` (v2 §11.3): with the `code`
    /// that it shows, or without one if this person scanned `link` from its
    /// screen. A link that came in another way proves nobody.
    ///
    /// Experimental: the cryptography of the code has had no outside review.
    /// Use it only where a person turned it on.
    pub async fn pair(
        &self,
        link: &Link,
        within: Duration,
        state: &State,
        code: Option<&v2::Code>,
    ) -> Result<v2::Pairing, Error> {
        let conn = self.dial_v2(link, within).await?;
        v2::Pairing::open_on(conn, &self.id(), link, state, code, self.route.clone()).await
    }

    /// Asks a paired peer who it is now. It answers also when it hides from
    /// everyone else.
    pub async fn probe_paired(
        &self,
        state: &State,
        peer: &str,
        within: Duration,
    ) -> Result<Option<Probed>, Error> {
        self.probe_v2(&trusted(state, peer)?.1, within).await
    }

    /// Connects to a paired peer, by its id and where it was last. What is sent
    /// stops when the peer is unpaired.
    pub async fn connect_paired(
        &self,
        state: &Arc<State>,
        peer: &str,
        within: Duration,
        profile: &Profile,
    ) -> Result<v2::Session, Error> {
        self.connect_paired_with_profile(state, peer, within, Some(profile))
            .await
    }

    /// Like [`Self::connect_paired`], with the option to omit the app and
    /// device labels. Both peers still authenticate and the same trust and
    /// revocation checks apply.
    pub async fn connect_paired_with_profile(
        &self,
        state: &Arc<State>,
        peer: &str,
        within: Duration,
        profile: Option<&Profile>,
    ) -> Result<v2::Session, Error> {
        let (paired, link) = trusted(state, peer)?;
        let session = self.connect_v2(&link, within, profile).await?;
        Ok(session.with_trust(state, paired))
    }

    /// What this peer may use to reach another (§5.1 of v2).
    fn routes(&self) -> v2::Permissions {
        let mut routes = self.route.policy.permissions();
        if !self.internet {
            routes.public_lookup = v2::Services::None;
        }
        if self.route.relayless {
            routes.signaling_relay = v2::Services::None;
            routes.payload_relay = v2::Services::None;
        }
        routes
    }

    /// The addresses behind `hosts`. One that is not found is left out.
    async fn resolve(&self, hosts: &[String], within: Duration) -> Vec<SocketAddr> {
        let lookups = hosts.iter().take(MOST_NAMES).map(|host| async move {
            if self.route.policy == RoutePolicy::PrivateOnly {
                let (name, port) = host.rsplit_once(':')?;
                let port = port.parse().ok()?;
                let dns = self.endpoint.dns_resolver().ok()?;
                let found = dns.lookup_ipv4_ipv6(name, within).await.ok()?;
                return Some(found.map(|ip| SocketAddr::new(ip, port)).collect());
            }
            let found = tokio::time::timeout(within, tokio::net::lookup_host(host)).await;
            found.ok()?.ok().map(Vec::from_iter)
        });
        let found = join_all(lookups).await;
        found.into_iter().flatten().flatten().collect()
    }

    /// Offers `alpns`, of which the peer takes the one that it likes best.
    async fn dial(
        &self,
        link: &Link,
        within: Duration,
        alpns: &[&[u8]],
    ) -> Result<Connection, Error> {
        let damaged = |_| Error::Invalid("that link is damaged".into());
        let id: EndpointId = link.peer.parse().map_err(damaged)?;
        let mut addr = EndpointAddr::new(id);
        for relay in &link.relays {
            let relay = relay
                .parse()
                .map_err(|_| Error::Invalid("that link is damaged".into()))?;
            if self.route.dials(&relay) {
                addr = addr.with_relay_url(relay);
            }
        }
        let policy = self.route.policy;
        let local_only = policy == RoutePolicy::LocalOnly;
        // Only local filtering and unscoped link-local IPv6 hints need the
        // device's interfaces. Resolve both against one fresh snapshot.
        let lan = std::sync::LazyLock::new(Lan::now);
        for ip in &link.addrs {
            let scoped = matches!(ip, SocketAddr::V6(v6) if v6.ip().is_unicast_link_local() && v6.scope_id() == 0);
            if !local_only && !scoped {
                addr.addrs.insert(TransportAddr::Ip(*ip));
            } else if !local_only || lan.holds(ip) {
                let dialled = lan.dialled(*ip).into_iter();
                addr.addrs.extend(dialled.map(TransportAddr::Ip));
            }
        }
        if local_only && addr.is_empty() && !(link.addrs.is_empty() && link.relays.is_empty()) {
            return Err(Error::NoRoute(
                "`local_only` stays on this network, and the other device is not on it",
            ));
        }
        // Nothing of the link is left, so what fails is at most the lookup.
        let nowhere = policy == RoutePolicy::PrivateOnly && addr.is_empty();
        let no_direct_hint = policy == RoutePolicy::DirectOnly && addr.is_empty();
        let usual = async {
            match connect(&self.endpoint, addr.clone(), alpns).await {
                Err(error) if unanswered(&error) => Err(error),
                // An answer, also if it is a refusal.
                answer => Ok(answer),
            }
        };
        let other = async { self.one_by_one(&addr, alpns).await.map(Ok) };
        let connecting = async { either(usual, other).await.and_then(|answer| answer) };
        let conn = match tokio::time::timeout(within, connecting).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(ConnectError::Connect {
                source: ConnectWithOptsError::NoAddress { .. },
                ..
            })) if no_direct_hint => return Err(NO_DIRECT_HINT),
            Ok(Err(error)) if !nowhere && !unanswered(&error) => {
                return Err(Error::connection(error));
            }
            _ => {
                return Err(match policy {
                    RoutePolicy::DirectOnly if no_direct_hint => NO_DIRECT_HINT,
                    RoutePolicy::DirectOnly => Error::NoRoute(
                        "`direct_only` uses no relay, and the other device did not answer \
                         directly. Check that a supplied address and UDP port are reachable \
                         from this network",
                    ),
                    RoutePolicy::PrivateOnly => NOT_BY_THE_LIST,
                    _ => Error::Timeout,
                });
            }
        };
        self.stay_local(&conn);
        let mut dialled = lock(&self.dialled);
        dialled.retain(WeakConnection::is_open);
        dialled.push(conn.weak_handle());
        drop(dialled);
        Ok(conn)
    }

    /// Tries each address and relay of `addr` with nothing beside it, and gives
    /// the first connection.
    ///
    /// iroh sends the first packet to all of them at once. The other peer
    /// answers only where it came in first, and ignores the rest. That answer
    /// can get lost, such as when a VPN there also has a route to this network,
    /// and then no other address helps. An endpoint keeps what it knows of a
    /// peer, so each try needs its own.
    ///
    /// shortcut: not under `local_only`, whose sockets on both sides stay on
    /// their own network; add it if a device on two of them needs it.
    async fn one_by_one(&self, addr: &EndpointAddr, alpns: &[&[u8]]) -> Option<Connection> {
        if self.route.policy == RoutePolicy::LocalOnly || addr.addrs.len() < 2 {
            return None;
        }
        let relays = self.relay_is_free();
        let ways = addr.addrs.iter().filter(|way| relays || !way.is_relay());
        let ways = ways.take(MOST_WAYS);
        let mut tries: FuturesUnordered<_> =
            ways.map(|way| self.alone(addr.id, way, alpns)).collect();
        while let Some(made) = tries.next().await {
            let Some((conn, own)) = made else { continue };
            // Its endpoint has to last as long as the connection does.
            let mut events = conn.path_events();
            let endpoint = own.0.clone();
            let closes = tokio::spawn(async move {
                while events.next().await.is_some() {}
                own.0.close().await;
            });
            let mut extra = lock(&self.extra);
            extra.retain(|(_, closes)| !closes.is_finished());
            extra.push((endpoint, closes));
            return Some(conn);
        }
        None
    }

    /// A relay sends what is for an identity to its newest connection only. So
    /// a try with a relay alone would cut off what this node does over that
    /// relay, for as long as an offline peer does not answer.
    fn relay_is_free(&self) -> bool {
        let mut dialled = lock(&self.dialled);
        dialled.retain(WeakConnection::is_open);
        dialled.is_empty() && !self.serves.load(Ordering::Relaxed)
    }

    async fn alone(
        &self,
        peer: EndpointId,
        way: &TransportAddr,
        alpns: &[&[u8]],
    ) -> Option<(Connection, Own)> {
        let minimal = Endpoint::builder(presets::Minimal);
        let builder = match way {
            TransportAddr::Relay(relay) => self
                .private
                .apply(minimal, std::slice::from_ref(relay))
                .ok()?,
            _ => minimal
                .relay_mode(RelayMode::Disabled)
                .dns_resolver(iroh::dns::DnsResolver::builder().disable_fallback().build()),
        };
        let builder = builder
            .portmapper_config(PortmapperConfig::Disabled)
            .secret_key(self.endpoint.secret_key().clone())
            .transport_config(v2::transport());
        let own = Own(builder.bind().await.ok()?);
        let to = EndpointAddr::from_parts(peer, [way.clone()]);
        let conn = connect(&own.0, to, alpns).await.ok()?;
        Some((conn, own))
    }

    /// Under `local_only`, ends `conn` when the other peer brings it to a path
    /// that leaves the local network. This peer never opens one, but it would
    /// answer on one.
    fn stay_local(&self, conn: &Connection) {
        if self.route.policy != RoutePolicy::LocalOnly {
            return;
        }
        let mut events = conn.path_events();
        // It must not keep the connection open.
        let conn = conn.weak_handle();
        let ours = self.route.clone();
        tokio::spawn(async move {
            while let Some(conn) = conn.upgrade() {
                if route::runs_on(&conn, &ours, |path| path != v2::PathKind::LanDirect) {
                    ours.strays.mark(&conn);
                    return conn.close(v2::Close::Done.into(), b"");
                }
                drop(conn);
                if events.next().await.is_none() {
                    return;
                }
            }
        });
    }

    /// Finds peers on this network, and shows this one if `advertise`.
    pub fn nearby(&self, advertise: bool) -> Result<Nearby, Error> {
        let private_only = self.route.policy == RoutePolicy::PrivateOnly;
        let relays = private_only.then(|| self.route.relays.clone());
        Nearby::start(&self.endpoint, advertise, relays)
    }

    /// Answers peers until the endpoint closes.
    pub async fn serve(&self, host: Arc<dyn Host>) {
        self.serves.store(true, Ordering::Relaxed);
        tokio::spawn(host.state().clone().recover());
        let server = Server::on(self.route.clone());
        #[cfg(feature = "lan-tcp")]
        if let Some(tcp) = &self.tcp {
            return tokio::select! {
                () = self.answer(host.clone(), server.clone()) => {}
                () = tcp.answer(host, server) => {}
            };
        }
        self.answer(host, server).await;
    }

    async fn answer(&self, host: Arc<dyn Host>, server: Server) {
        let handshakes = Handshakes::default();
        while let Some(incoming) = self.endpoint.accept().await {
            // Not even a refusal leaves the local network.
            if self.route.policy == RoutePolicy::LocalOnly
                && !matches!(incoming.remote_addr(), IncomingAddr::Ip(addr) if Lan::now().holds(&addr))
            {
                incoming.ignore();
                continue;
            }
            let (host, server, me) = (host.clone(), server.clone(), self.id());
            let node = self.clone();
            let pushed_out = handshakes.begin(origin(&incoming.remote_addr()));
            tokio::spawn(async move {
                let conn = tokio::select! {
                    conn = tokio::time::timeout(Duration::from_secs(20), incoming) => conn,
                    _ = pushed_out => return,
                };
                let Ok(Ok(conn)) = conn else {
                    return;
                };
                node.stay_local(&(&conn).into());
                // A peer that breaks the rules only loses its connection.
                let _ = server.serve(conn, &me, &*host).await;
            });
        }
    }

    /// Lets the last messages out, then ends every connection.
    pub async fn close(&self) {
        if let Some(follow) = &self.follow {
            follow.abort();
        }
        // It holds the sockets, and the next node may want the same port.
        #[cfg(target_os = "linux")]
        if let Some(pinned) = &self.pinned {
            pinned.abort();
        }
        let extra = std::mem::take(&mut *lock(&self.extra));
        let extra = join_all(extra.into_iter().map(|(endpoint, closes)| async move {
            endpoint.close().await;
            // That returns at once if the task was first.
            let _ = closes.await;
        }));
        let endpoints = async { tokio::join!(extra, self.endpoint.close()) };
        #[cfg(feature = "lan-tcp")]
        if let Some(tcp) = &self.tcp {
            tokio::join!(tcp.close(), endpoints);
            return;
        }
        endpoints.await;
    }
}

/// An endpoint for one connection, and the task that closes it after that.
type Extra = (Endpoint, tokio::task::JoinHandle<()>);

/// An endpoint for one connection. Dropped, it closes in order.
struct Own(Endpoint);

impl Drop for Own {
    fn drop(&mut self) {
        let endpoint = self.0.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

async fn connect(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    alpns: &[&[u8]],
) -> Result<Connection, ConnectError> {
    let others = alpns[1..].iter().map(|alpn| alpn.to_vec()).collect();
    let options = ConnectOptions::new().with_additional_alpns(others);
    let connecting = endpoint.connect_with_opts(addr, alpns[0], options);
    Ok(connecting.await?.await?.into())
}

/// Ask for fresh measurements when a previously working volunteer goes away.
fn follow_home(endpoint: &Endpoint, map: RelayMap) -> Arc<n0_future::task::AbortOnDropHandle<()>> {
    use iroh::Watcher;

    let closed = endpoint.closed();
    let endpoint = endpoint.clone();
    let watch = async move {
        let mut homes = endpoint.home_relay_status();
        let mut current = homes.get();
        let mut live = None;
        let mut last = None;
        loop {
            if let Some(connected) = current.iter().find(|s| s.is_connected()) {
                live = Some(connected.url().clone());
            }
            let lost = current
                .iter()
                .any(|s| !s.is_connected() && Some(s.url()) == live.as_ref());
            tokio::select! {
                biased;
                changed = homes.updated() => match changed {
                    Ok(next) => current = next,
                    Err(_) => return,
                },
                () = probe_due(&mut last), if lost => {
                    if let Some(url) = live.take()
                        && let Some(config) = map.get(&url)
                    {
                        // shortcut: iroh 1.6 probes again when it replaces a relay. Recheck on upgrade.
                        endpoint.insert_relay(url, config).await;
                    }
                }
            }
        }
    };
    let task = n0_future::task::spawn(async move {
        closed.run_until(watch).await;
    });
    Arc::new(n0_future::task::AbortOnDropHandle::new(task))
}

/// Probe immediately on the first loss. A second loss within 15 seconds
/// waits out the interval unless the relay reconnects first.
async fn probe_due(last: &mut Option<n0_future::time::Instant>) {
    use n0_future::time::{Instant, sleep_until};

    if let Some(at) = *last {
        sleep_until(at + Duration::from_secs(15)).await;
    }
    *last = Some(Instant::now());
}

/// How long the usual way has for itself. On a local network it takes a
/// fraction of this.
const ALONE: Duration = Duration::from_secs(2);

/// The connection of `usual`, or of `other` if that fails or takes long. The
/// one that comes second ends before it said anything.
async fn either<T, E>(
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

/// The paired `peer`, and where to dial it. The call reaches this key or nobody.
fn trusted(state: &State, peer: &str) -> Result<(v2::PairedPeer, Link), Error> {
    let paired = state.paired(peer)?;
    let paired = paired.ok_or_else(|| Error::Invalid("that peer is not paired".into()))?;
    let link = paired.link()?;
    Ok((paired, link))
}

/// Whether QUIC gave up on a silent peer, which it does after 30 s: there was
/// no connection that could be lost.
fn unanswered(error: &ConnectError) -> bool {
    use ConnectionError::TimedOut;
    matches!(
        error,
        ConnectError::Connection {
            source: TimedOut,
            ..
        } | ConnectError::Connecting {
            source: ConnectingError::ConnectionError {
                source: TimedOut,
                ..
            },
            ..
        }
    )
}

const NO_DIRECT_HINT: Error = Error::NoRoute(
    "`direct_only` uses no relay. The link yielded no direct address to dial and the peer could not \
     be reached. Ask for a fresh link after the other device is ready to receive connections",
);

const NOT_BY_THE_LIST: Error = Error::NoRoute(
    "`private_only` uses only the relays and lookup services on this device's list, and the other \
     device did not answer directly or by those. Check that they run, and that the relay of the \
     link is one of them",
);

/// How long the names of a link may take, as its other hints wait for them.
const LOOKUP: Duration = Duration::from_secs(5);
/// How many names of a link are looked up, so that no link causes a flood.
const MOST_NAMES: usize = 8;
/// How many addresses and relays of a link are also tried alone, for the same reason.
const MOST_WAYS: usize = 16;

/// Sockets on the local networks only. Each takes what is for its own network,
/// and none is the default, so iroh drops what is for any other address. No
/// router is asked to open a port.
fn on_the_lan(builder: Builder, lan: &Lan, port: u16) -> Result<Builder, Error> {
    let mut builder = builder.clear_ip_transports();
    for net in lan.networks() {
        let opts = BindOpts::default()
            .set_prefix_len(net.prefix_len())
            .set_is_default_route(false)
            // Loopback is always there; another may go at any moment.
            .set_is_required(net.addr() == IpAddr::V4(Ipv4Addr::LOCALHOST));
        builder = builder
            .bind_addr_with_opts((net.addr(), port), opts)
            .map_err(Error::connection)?;
    }
    Ok(builder)
}

/// Keeps each socket of a `local_only` endpoint to the network it is on, and to
/// what it reaches there without a router. Linux would send by any other that
/// leads to the address, such as a VPN, once that one is gone. Windows does
/// not: it sends only by the interface that has the address of the socket.
///
/// shortcut: macOS may do as Linux does, and then a few packets leave before
/// [`route::lost`] sees the change; set `IP_BOUND_IF` there too once a real Mac
/// can show it.
#[cfg(target_os = "linux")]
fn keep_pinned(endpoint: &Endpoint) -> Result<Arc<n0_future::task::AbortOnDropHandle<()>>, Error> {
    pin(endpoint).map_err(Error::connection)?;
    let endpoint = endpoint.clone();
    // iroh opens new sockets when the networks change, and has no hook for it.
    let again = n0_future::task::spawn(async move {
        while !endpoint.is_closed() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // A socket whose network is gone has nothing to be kept to.
            let _ = pin(&endpoint);
        }
    });
    Ok(Arc::new(n0_future::task::AbortOnDropHandle::new(again)))
}

#[cfg(target_os = "linux")]
fn pin(endpoint: &Endpoint) -> std::io::Result<()> {
    use std::mem::size_of;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::FileTypeExt;

    let interfaces = netdev::get_interfaces();
    let mut bound = endpoint.bound_sockets();
    bound.retain(|at| !at.ip().is_loopback());
    for entry in std::fs::read_dir("/proc/self/fd")?.flatten() {
        if bound.is_empty() {
            break;
        }
        let name = entry.file_name();
        let Some(fd) = name.to_str().and_then(|fd| fd.parse::<i32>().ok()) else {
            continue;
        };
        if !entry
            .path()
            .metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            continue;
        }
        // Keep the same socket from the address check through setsockopt.
        // SAFETY: fcntl returns an error if the descriptor disappeared.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if copy < 0 {
            continue;
        }
        // SAFETY: the successful duplication gives us ownership of this copy.
        let socket = socket2::Socket::from(unsafe { OwnedFd::from_raw_fd(copy) });
        // A TCP listener can have exactly the same address and port.
        if socket.r#type().ok() != Some(socket2::Type::DGRAM) {
            continue;
        }
        let Some(at) = socket.local_addr().ok().and_then(|a| a.as_socket()) else {
            continue;
        };
        let Some(found) = bound.iter().position(|bound| *bound == at) else {
            continue;
        };
        let mut on = interfaces.iter();
        let Some(on) = on.find(|i| i.ip_addrs().contains(&at.ip())) else {
            continue;
        };
        let (level, option) = match at.ip() {
            IpAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_UNICAST_IF),
            IpAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_UNICAST_IF),
        };
        for (level, option, value) in [
            (level, option, on.index.to_be()),
            (libc::SOL_SOCKET, libc::SO_DONTROUTE, 1),
        ] {
            // SAFETY: `value` is the four bytes that each of these takes.
            let set = unsafe {
                let value = std::ptr::from_ref(&value).cast();
                let len = size_of::<u32>() as libc::socklen_t;
                libc::setsockopt(socket.as_raw_fd(), level, option, value, len)
            };
            if set != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        bound.swap_remove(found);
    }
    if bound.is_empty() {
        return Ok(());
    }
    Err(std::io::Error::other(
        "a socket can't be kept to its local network, as `local_only` needs",
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tokio::sync::oneshot::{self, error::TryRecvError};

    use crate::serve::HANDSHAKES;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_second_loss_keeps_the_original_probe_deadline() {
        let start = tokio::time::Instant::now();
        let mut last = None;
        probe_due(&mut last).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        // A status change after five seconds cancels the pending wait.
        let change = tokio::time::timeout(Duration::from_secs(5), probe_due(&mut last));
        assert!(change.await.is_err());
        probe_due(&mut last).await;
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }

    #[tokio::test]
    async fn following_a_home_requires_two_distinct_volunteers() {
        let a = "https://127.0.0.1:1/".to_owned();
        let b = "https://127.0.0.1:2/".to_owned();
        for (volunteers, follow) in [
            (vec![], false),
            (vec![a.clone()], false),
            (vec![a.clone(), a.clone()], false),
            (vec![a, b], true),
        ] {
            let node = Node::start(NodeOptions {
                internet: !volunteers.is_empty(),
                volunteers,
                ..NodeOptions::default()
            })
            .await
            .unwrap();
            assert_eq!(node.follow.is_some(), follow);
            node.close().await;
        }
    }

    #[test]
    fn options_do_not_show_the_key() {
        let options = NodeOptions {
            key: Some([0xab; 32]),
            ..NodeOptions::default()
        };
        let shown = format!("{options:?}");
        assert!(!shown.contains("key") && !shown.contains("171"), "{shown}");
    }

    #[test]
    fn handshakes_are_bounded_and_the_busiest_address_makes_room() {
        let handshakes = Handshakes::default();
        let from = |last| (Some(IpAddr::from([192, 168, 8, last])), None);
        let mut honest = handshakes.begin(from(1));
        let mut flood: Vec<_> = (0..200).map(|_| handshakes.begin(from(2))).collect();
        let waits = |r: &mut oneshot::Receiver<()>| r.try_recv() == Err(TryRecvError::Empty);
        assert!(
            waits(&mut honest),
            "the oldest, but the only one from there"
        );
        let left: Vec<_> = flood.iter_mut().map(waits).collect();
        assert_eq!(left.iter().filter(|waits| **waits).count(), HANDSHAKES - 1);
        assert!(left[200 - (HANDSHAKES - 1)..].iter().all(|waits| *waits));
        // One that is over takes no place.
        drop(flood);
        let nowhere = |_| handshakes.begin((None, None));
        let mut next: Vec<_> = (1..HANDSHAKES).map(nowhere).collect();
        assert!(waits(&mut honest) && next.iter_mut().all(waits));
    }

    #[test]
    fn a_relayed_flood_never_turns_an_honest_handshake_away_and_every_end_gives_its_place_back() {
        let key = |n: u8| (None, Some(SecretKey::from_bytes(&[n; 32]).public()));
        let waits = |r: &mut oneshot::Receiver<()>| r.try_recv() == Err(TryRecvError::Empty);
        let handshakes = Handshakes::default();
        let mut flood: Vec<_> = (0..HANDSHAKES).map(|_| handshakes.begin(key(1))).collect();
        let mut honest = handshakes.begin(key(2));
        assert!(
            waits(&mut honest),
            "all places were taken, and it still came in"
        );
        assert!(!waits(&mut flood[0]), "the oldest of the flood made room");
        assert!(flood[1..].iter_mut().all(waits));
        // A direct one stays, however many keys come through a relay.
        let mut direct = handshakes.begin((Some(IpAddr::from([192, 168, 8, 1])), None));
        // New keys each time: the oldest leaves, and the newest is in.
        let mut fresh: Vec<_> = (3..=200).map(|n| handshakes.begin(key(n))).collect();
        assert!(!waits(&mut honest) && fresh.last_mut().is_some_and(waits));
        assert!(waits(&mut direct));

        // Each way a handshake ends drops its receiver: done, failed, timed
        // out, or pushed out. Then all places are free again.
        drop((flood, honest, fresh, direct));
        let mut after: Vec<_> = (0..HANDSHAKES)
            .map(|n| handshakes.begin(key(n as u8)))
            .collect();
        assert!(after.iter_mut().all(waits), "none of them had to make room");
    }

    #[tokio::test]
    #[cfg(feature = "lan-tcp")]
    async fn an_unavailable_explicit_tcp_port_is_not_replaced() {
        for ip in [
            Ipv4Addr::LOCALHOST,
            #[cfg(any(windows, target_os = "macos"))]
            Ipv4Addr::UNSPECIFIED,
        ] {
            let busy = std::net::TcpListener::bind((ip, 0)).unwrap();
            let result = Node::start(NodeOptions {
                port: Some(busy.local_addr().unwrap().port()),
                route_policy: RoutePolicy::LocalOnly,
                lan_tcp: true,
                ..NodeOptions::default()
            })
            .await;
            assert!(result.is_err(), "TCP port already in use on {ip}");
        }
    }

    #[tokio::test]
    #[cfg(feature = "lan-tcp")]
    async fn rebinding_waits_for_the_last_udp_handle_without_losing_tcp() {
        for lan_tcp in [false, true] {
            let node = Node::start(NodeOptions {
                route_policy: RoutePolicy::LocalOnly,
                lan_tcp,
                ..NodeOptions::default()
            })
            .await
            .unwrap();
            let before = node.lan_tcp_addresses();
            assert_eq!(!before.is_empty(), lan_tcp);
            let port = node
                .endpoint()
                .bound_sockets()
                .iter()
                .find(|s| s.is_ipv4())
                .unwrap()
                .port();
            assert!(before.iter().all(|addr| addr.port() == port));
            // A background task can keep the old sockets alive past close().
            let old = node.endpoint().clone();
            let release = tokio::spawn(async move {
                old.closed().await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                drop(old);
            });
            let next = node.rebind_local().await.unwrap();
            release.await.unwrap();
            assert_eq!(next.lan_tcp_addresses(), before);
            let local = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            assert!(next.endpoint().bound_sockets().contains(&local));
            next.close().await;
        }
    }

    #[tokio::test]
    #[cfg(all(feature = "lan-tcp", target_os = "linux"))]
    async fn a_failed_move_releases_the_tcp_port_even_with_a_clone() {
        let node = Node::start(NodeOptions {
            route_policy: RoutePolicy::LocalOnly,
            lan_tcp: true,
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let pending = node.tcp.as_ref().unwrap().clone();
        let port = pending.addr().unwrap().port();
        let local = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        // Keep the required UDP port occupied past the reopening deadline.
        let old = node.endpoint().clone();
        let busy = (!old.bound_sockets().contains(&local))
            .then(|| std::net::UdpSocket::bind(local).unwrap());
        assert!(node.rebind_local().await.is_err());
        drop((busy, old));
        assert!(pending.reachable().is_empty());
        std::net::TcpListener::bind(local).unwrap();
    }

    #[tokio::test]
    async fn requesting_a_port_keeps_ipv6_when_available() {
        let node = Node::start(NodeOptions {
            // Let the OS choose so parallel tests cannot take the port between binds.
            port: Some(0),
            ..NodeOptions::default()
        })
        .await
        .unwrap();
        let sockets = node.endpoint.bound_sockets();
        assert!(sockets.iter().any(SocketAddr::is_ipv4));
        if std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).is_ok() {
            assert!(sockets.iter().any(SocketAddr::is_ipv6));
        }
        node.close().await;
    }

    /// `internet` is set by hand, so that this reaches no public server.
    #[tokio::test]
    async fn a_name_in_a_link_is_looked_up_only_if_lookup_is_allowed() {
        let host = Node::start(NodeOptions::default()).await.unwrap();
        let sockets = host.endpoint.bound_sockets();
        let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
        let mut link = host.link(Mode::Push, None).await;
        link.addrs.clear();
        link.hosts = vec!["not-there.invalid:1".into(), format!("localhost:{port}")];
        for (route_policy, internet, looks) in [
            (RoutePolicy::Auto, true, true),
            (RoutePolicy::DirectOnly, true, true),
            (RoutePolicy::LocalOnly, true, false),
            (RoutePolicy::PrivateOnly, true, false),
            (RoutePolicy::Auto, false, false),
            (RoutePolicy::DirectOnly, false, false),
        ] {
            let options = NodeOptions {
                route_policy,
                ..NodeOptions::default()
            };
            let mut node = Node::start(options).await.unwrap();
            node.internet = internet;
            // Only the name leads to the host, and every policy allows its
            // loopback address: a call means that the name was looked up.
            let within = Duration::from_secs(if looks { 20 } else { 2 });
            let accept = async {
                let conn = host.endpoint.accept().await.unwrap().await.unwrap();
                conn.alpn().to_vec()
            };
            let called = tokio::select! {
                // It goes no further, as nothing answers its `hello`.
                alpn = accept => {
                    assert_eq!(alpn, v2::ALPN);
                    true
                }
                done = node.connect_v2(&link, within, None) => {
                    assert!(done.is_err());
                    false
                }
            };
            assert_eq!(called, looks, "{route_policy:?}, internet: {internet}");
            node.close().await;
        }
    }

    #[tokio::test]
    async fn a_peer_is_asked_for_the_newest_version_it_speaks() {
        let asks = Node::start(NodeOptions::default()).await.unwrap();
        let within = Duration::from_secs(20);
        for (speaks, newest) in [
            (vec![v2::ALPN.to_vec(), ALPN.to_vec()], 2),
            (vec![ALPN.to_vec()], 1),
        ] {
            let host = Node::start(NodeOptions::default()).await.unwrap();
            host.endpoint.set_alpns(speaks);
            let link = host.link(Mode::Push, None).await;
            let accept = async { host.endpoint.accept().await.unwrap().await };
            let (version, _) = tokio::join!(asks.version(&link, within), accept);
            assert_eq!(version.unwrap(), newest);
            host.close().await;
        }
        asks.close().await;
    }

    /// QUIC gives up after 30 s by itself, which may be before `within` ends.
    #[tokio::test]
    async fn silence_has_one_reason_whichever_clock_ends_first() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = SecretKey::generate().public();
        let link = format!(
            "peerdrop://v1/{peer}?m=push&a={}",
            silent.local_addr().unwrap()
        );
        let link = Link::parse(&link).unwrap();
        for route_policy in [
            RoutePolicy::Auto,
            RoutePolicy::DirectOnly,
            RoutePolicy::PrivateOnly,
        ] {
            let options = NodeOptions {
                route_policy,
                ..NodeOptions::default()
            };
            let node = Node::start(options).await.unwrap();
            // Nothing will answer, so the waits need not be real.
            tokio::time::pause();
            for within in [1, 60] {
                let dialled = node.dial(&link, Duration::from_secs(within), &[v2::ALPN]);
                let error = dialled.await.unwrap_err();
                let told = match route_policy {
                    RoutePolicy::Auto => matches!(error, Error::Timeout),
                    _ => matches!(error, Error::NoRoute(_)),
                };
                assert!(told, "{route_policy:?}, {within} s: {error}");
            }
            tokio::time::resume();
            node.close().await;
        }
    }

    #[tokio::test]
    async fn a_connection_that_ended_is_not_kept() {
        let there = Node::start(NodeOptions::default()).await.unwrap();
        let here = Node::start(NodeOptions::default()).await.unwrap();
        let link = there.link(Mode::Push, None).await;
        let serving = there.clone();
        tokio::spawn(async move {
            while let Some(incoming) = serving.endpoint().accept().await {
                tokio::spawn(async move { Some(incoming.await.ok()?.closed().await) });
            }
        });
        for _ in 0..3 {
            let within = Duration::from_secs(20);
            let conn = here.dial(&link, within, &[v2::ALPN]).await.unwrap();
            conn.close(0u32.into(), b"");
        }
        assert_eq!(lock(&here.dialled).len(), 1);
        here.close().await;
        there.close().await;
    }

    /// A second address of `to`, for any number of dialers. What comes in goes
    /// on after `delay`. The answers go back only if `answers`.
    async fn way_to(to: SocketAddr, delay: Duration, answers: bool) -> SocketAddr {
        use std::collections::HashMap;
        use tokio::net::UdpSocket;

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

    /// The first address to arrive wins the handshake at the other peer, so one
    /// whose answers get lost must not take the others with it (#358).
    #[tokio::test]
    async fn an_address_without_a_way_back_does_not_block_the_others() {
        let there = Node::start(NodeOptions::default()).await.unwrap();
        let sockets = there.endpoint().bound_sockets();
        let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let serving = there.clone();
        let accepted = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Some(incoming) = serving.endpoint().accept().await {
                open.push(tokio::spawn(async move {
                    Some(incoming.await.ok()?.closed().await)
                }));
            }
        });

        let dead = way_to(to, Duration::ZERO, false).await;
        let slow = way_to(to, Duration::from_millis(50), true).await;
        let here = Node::start(NodeOptions::default()).await.unwrap();
        let mut link = Link::new(there.id(), Mode::Push);
        let within = Duration::from_secs(20);

        link.addrs = vec![dead];
        let short = Duration::from_secs(4);
        let error = here.dial(&link, short, &[v2::ALPN]).await.unwrap_err();
        assert!(matches!(error, Error::Timeout), "{error}");
        assert!(here.relay_is_free());

        link.addrs = vec![dead, slow];
        let conn = here.dial(&link, within, &[v2::ALPN]).await.unwrap();
        assert_eq!(conn.remote_id().to_string(), there.id());
        assert_eq!(lock(&here.extra).len(), 1);
        assert!(!here.relay_is_free(), "a connection is open");
        // It lasts after the tries that lost are gone.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(conn.close_reason().is_none());

        // Its endpoint starts to close by itself, and the node waits for the end of that.
        // A connection that is still open ends too.
        let addr = [dead, slow].map(TransportAddr::Ip);
        let addr = EndpointAddr::from_parts(there.endpoint().id(), addr);
        let open = here.one_by_one(&addr, &[v2::ALPN]).await.unwrap();
        let own = lock(&here.extra)[0].0.clone();
        here.endpoint().close().await;
        conn.close(0u32.into(), b"");
        own.closed().await;
        here.close().await;
        assert!(own.is_closed());
        assert!(open.close_reason().is_some());
        there.close().await;
        accepted.await.unwrap();
    }
}
