//! A PeerDrop peer on its own iroh endpoint (spec §4): for programs that
//! don't have one already.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::connection::Connection;
use hyper_util::client::proxy::matcher::Matcher;
use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
use iroh::endpoint::{
    BindOpts, Builder, ConnectError, ConnectOptions, ConnectWithOptsError, IncomingAddr,
    PortmapperConfig, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, SecretKey, TransportAddr};
use n0_future::{StreamExt, join_all};

use crate::ALPN;
use crate::client::{Probed, Session};
use crate::control::Error;
use crate::dial::{Dialer, Refused, incompatible, unanswered};
use crate::failover;
use crate::lan::Lan;
use crate::link::{Link, Mode, may_share};
use crate::nearby::Nearby;
use crate::private::Private;
use crate::proxy::{self, Proxy};
use crate::serve::{Handshakes, Host, Server, origin};
use crate::state::State;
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
    ///
    /// Under `auto`, relays use HTTPS_PROXY (or ALL_PROXY) when no startup
    /// host matches NO_PROXY. Web lookup keeps its own proxy settings if
    /// relays go direct. NO_PROXY exceptions cannot be applied to
    /// relays learned later. Applications collecting iroh debug logs can
    /// see the proxy username.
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
    /// would use public ones beside them, so it refuses a list. A link names
    /// two of the relays: the home, and the one after it on the list.
    pub private: Private,
    /// Relays of volunteers (v2 §11.8), such as `https://relay.example/`, in
    /// place of the public ones of n0. Only under `auto`: every other policy
    /// refuses them. The caller chose them from a list and reached each one.
    /// A link names the home relay and the one after it on this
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
    /// For one meeting by a code across networks (v2 §11.12), and nothing else:
    /// [`Node::find_code`] and [`Node::show_code`] take no other node. It has a
    /// new key, so `key` stays empty, and no lookup service hears of it or is
    /// asked: it finds no peer by its key alone. It reaches the relay of a hint
    /// only at the addresses that were checked. Under `auto` and
    /// `direct_only`, and for the directory of a group also under
    /// `private_only`, with no lookup service but a DNS server without a
    /// domain. An experiment without an outside review, off unless a
    /// person turns it on.
    #[cfg(feature = "unstable-rendezvous")]
    pub meeting: bool,
}

/// Without the key, which is a secret.
impl std::fmt::Debug for NodeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut all = f.debug_struct("NodeOptions");
        #[cfg(feature = "unstable-rendezvous")]
        all.field("meeting", &self.meeting);
        all.field("internet", &self.internet)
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
        self.check_with_private_proxy(None)
    }

    /// Check the route and optional owner-supplied HTTP(S) proxy before starting.
    pub fn check_with_private_proxy(&self, proxy: Option<&str>) -> Result<(), Error> {
        self.validate(proxy).map(drop)
    }

    fn validate(&self, proxy: Option<&str>) -> Result<Proxy, Error> {
        let keeps = self.internet && self.route_policy == RoutePolicy::PrivateOnly;
        if proxy.is_some() && !keeps {
            return Err(Error::Invalid(
                "a private proxy requires private_only without --local".into(),
            ));
        }
        let auto = self.internet && self.route_policy == RoutePolicy::Auto;
        if !self.volunteers.is_empty() && !auto {
            return Err(Error::Invalid(
                "relays of volunteers take the route policy `auto`: any other one names its \
                 own relays or has none"
                    .into(),
            ));
        }
        #[cfg(feature = "unstable-rendezvous")]
        if self.meeting {
            let only_dns = || {
                let mut all = self.private.lookup.iter();
                all.all(|lookup| matches!(lookup, crate::Lookup::Dns { domain: None, .. }))
            };
            let asks = auto
                || self.internet && self.route_policy == RoutePolicy::DirectOnly
                || keeps && only_dns();
            if !asks || self.key.is_some() {
                return Err(Error::Invalid(
                    "a meeting by a code takes a new key, and the route policy `auto`, \
                     `direct_only`, or `private_only` with no lookup service but DNS servers \
                     without a domain"
                        .into(),
                ));
            }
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
        let relays = self.private.relays()?;
        self.private.certificates()?;
        if let Some(text) = proxy {
            return proxy::private(text, &relays, &self.private.lookup).map(Proxy::Use);
        }
        self.private.check_lookup_proxies()?;
        Ok(Proxy::Direct)
    }

    fn volunteers(&self) -> Result<Vec<iroh::RelayUrl>, Error> {
        let all = self.volunteers.iter();
        all.map(|text| crate::private::relay(text)).collect()
    }
}

#[derive(Clone)]
pub struct Node {
    endpoint: Endpoint,
    proxy_warning: Option<&'static str>,
    internet: bool,
    /// What a node for one meeting may look up. Its key is new.
    #[cfg(feature = "unstable-rendezvous")]
    meeting: Option<v2::rendezvous::Names>,
    route: Ours,
    /// The relays that were named for this node, in their order: its own, or
    /// those of volunteers. Not the public ones.
    named: Arc<[iroh::RelayUrl]>,
    pub(crate) dialer: Dialer,
    pub(crate) warm: Arc<v2::warm::Warm>,
    follow: Option<Arc<n0_future::task::AbortOnDropHandle<()>>>,
    /// Has the relays measured again, though the home relay seems connected.
    pub(crate) doubt: Arc<tokio::sync::Notify>,
    /// Local networks and the requested port, even while IPv4 is absent.
    lan: Option<(Lan, Option<u16>)>,
    #[cfg(feature = "lan-tcp")]
    tcp: Option<crate::lan_tcp::LanTcp>,
    /// Ends with the last clone of this node.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pinned: Option<Arc<n0_future::task::AbortOnDropHandle<()>>>,
}

// iroh's Endpoint debug output includes the proxy password.
impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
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
        Self::start_with_private_proxy(options, None).await
    }

    /// In `private_only`, send relay transfers and HTTP(S) lookups through the
    /// owner's proxy. UDP address discovery can still contact listed relays
    /// directly. A conflict with `NO_PROXY` stops startup. With `None`, behaves
    /// like [`Self::start`]. Never log the URL or the raw [`Self::endpoint`].
    pub async fn start_with_private_proxy(
        options: NodeOptions,
        proxy: Option<&str>,
    ) -> Result<Self, Error> {
        let node = Self::start_udp(&options, proxy, None).await?;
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
                    let mut pair = async |port| {
                        let tcp = listen(port)?;
                        options.port = Some(tcp.addr()?.port());
                        let node = Self::start_udp(&options, proxy, Some(key)).await?;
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
            node.route.lan_tcp = tcp.listening();
            node.tcp = Some(tcp);
            return Ok(node);
        }
        Ok(node)
    }

    async fn start_udp(
        options: &NodeOptions,
        private_proxy: Option<&str>,
        retry_key: Option<[u8; 32]>,
    ) -> Result<Self, Error> {
        // A key generated for the first port still belongs to this meeting.
        let key = options
            .key
            .or(retry_key)
            .map(|key| SecretKey::from_bytes(&key));
        let policy = options.route_policy;
        let proxy = options.validate(private_proxy)?;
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
        let proxy = if !relayless && policy == RoutePolicy::Auto {
            proxy::auto(&volunteers)
        } else {
            proxy
        };
        let named = match private_only {
            true => relays.clone(),
            false => volunteers.as_slice().into(),
        };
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
        // With no explicit endpoint proxy, pkarr keeps reqwest's per-host choice.
        let (relay_proxy, proxy_warning) = match proxy {
            Proxy::Use(url) => {
                builder = builder.proxy_url(url.clone().into());
                (Some(url), None)
            }
            Proxy::Mixed => (None, Some("mixed")),
            Proxy::Invalid => (None, Some("unusable")),
            Proxy::Direct => (None, None),
        };
        #[cfg(feature = "unstable-rendezvous")]
        let meeting = options.meeting.then(|| {
            let own = match (relayless, volunteers.is_empty()) {
                (true, _) => Vec::new(),
                (_, false) => volunteers.clone(),
                _ if private_only => relays.to_vec(),
                _ => iroh::endpoint::default_relay_mode().relay_map().urls(),
            };
            let names = v2::rendezvous::Names::new(&own, relay_proxy.as_ref());
            let names = if relayless {
                names.without_relays()
            } else {
                names
            };
            match private_only {
                true => names.private(&relays, private),
                false => names,
            }
        });
        #[cfg(feature = "unstable-rendezvous")]
        let resolver = meeting.as_ref().map(v2::rendezvous::Names::resolver);
        #[cfg(not(feature = "unstable-rendezvous"))]
        let resolver: Option<iroh::dns::DnsResolver> = None;
        if let Some(resolver) = &resolver {
            builder = builder
                .clear_address_lookup()
                .dns_resolver(resolver.clone());
        }
        builder = builder
            .secret_key(key.unwrap_or_else(SecretKey::generate))
            .addr_filter(crate::private::no_secrets())
            .transport_config(v2::transport())
            .alpns(vec![v2::ALPN.to_vec(), ALPN.to_vec()]);
        #[cfg(feature = "unstable-receive-grants")]
        {
            builder = builder.path_selector(Arc::new(crate::path_choice::PreferLocal));
        }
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
        let builder = crate::lan::hold(builder, options.port.unwrap_or(0))?;
        let endpoint = builder.bind().await.map_err(Error::connection)?;
        private.look_up(&endpoint, &relays)?;
        let doubt = Arc::<tokio::sync::Notify>::default();
        let map = RelayMap::from_iter(named.iter().cloned());
        Ok(Self {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            pinned: lan.is_some().then(|| keep_pinned(&endpoint)).transpose()?,
            lan: lan.map(|networks| (networks, options.port)),
            #[cfg(feature = "lan-tcp")]
            tcp: None,
            follow: (map.len() > 1).then(|| follow_home(&endpoint, map, doubt.clone())),
            doubt,
            dialer: Dialer::with_relays(
                endpoint.clone(),
                options.private.clone(),
                relay_proxy,
                resolver,
            ),
            warm: Arc::default(),
            endpoint,
            proxy_warning,
            internet: options.internet,
            #[cfg(feature = "unstable-rendezvous")]
            meeting,
            named,
            route: Ours {
                policy,
                relayless,
                relays,
                dns: private.has_dns(),
                compress: options.compress && cfg!(not(target_family = "wasm")),
                small_batch: options.small_batch,
                #[cfg(feature = "lan-tcp")]
                lan_tcp: crate::lan_tcp::Listening::default(),
                strays: route::Strays::default(),
            },
        })
    }

    #[must_use]
    pub fn id(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// Why automatic relays went direct despite a proxy setting: `mixed`
    /// for partial NO_PROXY coverage, `unusable` for an invalid or unsupported
    /// proxy address. Never includes the address or credentials.
    #[must_use]
    pub fn proxy_warning(&self) -> Option<&'static str> {
        self.proxy_warning
    }

    /// The underlying iroh endpoint. Do not format it with `Debug`:
    /// iroh 1.7 includes proxy credentials in that output.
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
    ///
    /// This method requires the `lan-tcp` feature, even for a UDP-only node.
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
        let next = Self::start_udp(&options, None, None).await;
        if let Some(tcp) = &tcp {
            if next.is_err() {
                // A handshake may still hold a clone when the caller retries.
                tcp.close().await;
            } else {
                tcp.refresh();
            }
        }
        let mut next = next?;
        if let Some(tcp) = &tcp {
            next.route.lan_tcp = tcp.listening();
        }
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
        // The first hint is the current home. A link made before still leads
        // here once this peer has moved to the next relay that it was given.
        let mut relays: Vec<_> = addr.relay_urls().collect();
        if let [home] = relays[..] {
            let after = self.named.iter().position(|url| url == home);
            let (before, after) = self.named.split_at(after.map_or(0, |at| at + 1));
            let mut next = after.iter().chain(before);
            relays.extend(next.find(|url| *url != home && may_share(url)));
        }
        relays.retain(|url| may_share(url));
        let relays = relays.into_iter().map(ToString::to_string).collect();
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
    /// and [`X_SYMLINK`](v2::capability::X_SYMLINK) of v2 §11.4, for items from
    /// [`v2::from_paths_keeping`]. A peer that does not list them too gets a file
    /// without its execute bit ([`SendReport::exec_not_sent`](crate::SendReport)
    /// counts those), and a link stops the send. Also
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
            return crate::dial::either(usual, async { other.await.ok()?.ok() }).await;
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

    /// Asks volunteers once where the peer is that shows `code` on another
    /// network (v2 §11.12), for [`connect_by_code`](Self::connect_by_code).
    /// That one has the words prove who answers there. If they do not, or if
    /// this gives an error, ask for a new code and try nothing else.
    ///
    /// A second call for the same code, such as after a lost answer, needs this
    /// node or a clone: to volunteers, a new node is a stranger. Close the node
    /// after the meeting, which forgets its key and where the other one was.
    ///
    /// Experimental, and without an outside review. Use it only where a person
    /// turned it on.
    #[cfg(feature = "unstable-rendezvous")]
    pub async fn find_code(
        &self,
        code: &v2::Code,
        volunteers: &v2::rendezvous::Volunteers,
    ) -> Result<Link, v2::rendezvous::MeetError> {
        let (own, names) = self.may_meet(volunteers)?;
        volunteers.find(code, &own, names).await
    }

    /// Makes a code that works for `lifetime`, at most an hour, and has
    /// volunteers hold where this node is, for
    /// [`find_code`](Self::find_code) on another network (v2 §11.12). They see
    /// the public addresses and the relays of this node.
    ///
    /// The node must [serve](Self::serve) a host with the same `state` and with
    /// [`Host::short_code`](crate::Host::short_code). Keep what this gives
    /// while the code is shown, and then [close](v2::rendezvous::Shown::close)
    /// it.
    ///
    /// Experimental, and without an outside review. Use it only where a person
    /// turned it on.
    #[cfg(feature = "unstable-rendezvous")]
    pub async fn show_code(
        &self,
        state: &State,
        volunteers: &v2::rendezvous::Volunteers,
        lifetime: Duration,
    ) -> Result<v2::rendezvous::Shown, v2::rendezvous::MeetError> {
        let (own, names) = self.may_meet(volunteers)?;
        let link = self.link(Mode::Push, None).await;
        volunteers.show(&link, state, &own, lifetime, names).await
    }

    /// The key of this node and its names, if it may ask there.
    #[cfg(feature = "unstable-rendezvous")]
    pub(crate) fn may_meet(
        &self,
        volunteers: &v2::rendezvous::Volunteers,
    ) -> Result<([u8; 32], &v2::rendezvous::Names), v2::rendezvous::MeetError> {
        use v2::rendezvous::MeetError;

        volunteers.allowed(self.routes().public_lookup, self.route.dns)?;
        // An app may have added one since. It could name a relay that nobody checked.
        let asks = self
            .endpoint
            .address_lookup()
            .is_ok_and(|all| !all.is_empty());
        let names = self.meeting.as_ref().filter(|_| !asks);
        let names = names.ok_or(MeetError::WrongNode)?;
        Ok((self.endpoint.secret_key().to_bytes(), names))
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
        self.reach_paired(state, peer, within, profile, &[]).await
    }

    /// Like [`Self::connect_paired_with_profile`], listing experiments as
    /// [`Self::connect_v2_with`] does. Without the feature `unstable-hold`
    /// that is [`X_EXEC_MODE`](v2::capability::X_EXEC_MODE) alone, and every
    /// other name is left out.
    pub async fn connect_paired_with(
        &self,
        state: &Arc<State>,
        peer: &str,
        within: Duration,
        profile: Option<&Profile>,
        experiments: &[&str],
    ) -> Result<v2::Session, Error> {
        self.reach_paired(state, peer, within, profile, &for_paired(experiments))
            .await
    }

    async fn reach_paired(
        &self,
        state: &Arc<State>,
        peer: &str,
        within: Duration,
        profile: Option<&Profile>,
        experiments: &[&str],
    ) -> Result<v2::Session, Error> {
        let (paired, link) = trusted(state, peer)?;
        let session = self.connect_v2_with(&link, within, profile, experiments);
        Ok(session.await?.with_trust(state, paired))
    }

    /// The session that [`keep_warm`](Self::keep_warm) left open to `peer`, for
    /// one more transfer without a new connection. `None`: connect.
    ///
    /// It is one that this node opened, so with its key and its
    /// [route policy](NodeOptions::route_policy), and it still has a path that
    /// file bytes may use. It is gone 60 seconds after its last use, as soon as
    /// the local networks of this device change or `state` has another
    /// pairing with the peer than when it was opened, and when the peer gives no
    /// sign of life.
    ///
    /// The peer can end it at any moment. If a send then returns an `Err`, it
    /// offered nothing: connect and send again.
    ///
    /// ```no_run
    /// use std::{sync::Arc, time::Duration};
    /// use peerdrop::{Error, Node, Outgoing, SendOptions, SendReport, link::Link, state::State};
    /// use peerdrop::v2::capability::MULTI_TRANSFER;
    ///
    /// async fn job(
    ///     node: &Node, state: &Arc<State>, link: &Link, items: Vec<Outgoing>,
    /// ) -> Result<SendReport, Error> {
    ///     let (token, options) = (link.token.as_ref(), SendOptions::default());
    ///     if let Some(open) = node.warm(state, &link.peer).await {
    ///         return open.send(items, token, options).await;
    ///     }
    ///     let session = node.connect_v2(link, Duration::from_secs(20), None).await?;
    ///     if !session.negotiated().has(MULTI_TRANSFER) {
    ///         return session.send(items, token, options).await;
    ///     }
    ///     node.keep_warm(session, state)?.send(items, token, options).await
    /// }
    /// ```
    pub async fn warm(&self, state: &State, peer: &str) -> Option<v2::Persistent> {
        self.warm.get(state, peer.parse().ok()?).await
    }

    /// [Keeps](v2::Session::keep_outbound) `session` for what this side starts,
    /// and leaves it open for the next [`warm`](Self::warm). A newer one takes
    /// the place of one to the same peer. What runs on that ends first.
    ///
    /// Ask `warm` before each job, also if you keep the client: a short job that
    /// did not ask may not count as use.
    ///
    /// It shows the peer the labels and the experiments of its greeting. After
    /// a change to those, [end](v2::Persistent::end) it.
    ///
    /// # Errors
    ///
    /// Those of [`keep_outbound`](v2::Session::keep_outbound), and
    /// [`Error::Invalid`] for a session of another node or one that a spoken
    /// code opened, which stands for one transfer. Each closes the session.
    pub fn keep_warm(
        &self,
        session: v2::Session,
        state: &Arc<State>,
    ) -> Result<v2::Persistent, Error> {
        self.warm.keep(session, &self.route, state)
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
        let others = alpns[1..].iter().map(|alpn| alpn.to_vec()).collect();
        let options = ConnectOptions::new().with_additional_alpns(others);
        let several = addr.relay_urls().nth(1).is_some();
        let dialled = several.then(|| addr.clone());
        let refused = Refused::default();
        let connecting = async {
            // Its sockets on both sides stay on their own network.
            // shortcut: no address is tried alone; add it if a device on two networks needs it.
            if local_only {
                let to = addr.clone();
                let connecting = self.endpoint.connect_with_opts(to, alpns[0], options);
                return Ok(connecting.await?.await?);
            }
            let to = addr.clone();
            self.dialer.dial(to, alpns[0], options, &refused).await
        };
        let conn = match tokio::time::timeout(within, connecting).await {
            Ok(Ok(conn)) => Connection::from(conn),
            Ok(Err(ConnectError::Connect {
                source: ConnectWithOptsError::NoAddress { .. },
                ..
            })) if no_direct_hint => return Err(NO_DIRECT_HINT),
            Ok(Err(error)) if incompatible(&error) => {
                // Another way may still lead to the peer, so a retry may help.
                return Err(
                    if self.dialer.tried_all(&addr, local_only, &refused).await {
                        Error::Incompatible
                    } else {
                        Error::connection(error)
                    },
                );
            }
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
        if let Some(addr) = dialled {
            failover::watch_dialled(self, &conn, addr);
        }
        Ok(conn)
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
        #[cfg(feature = "lan-tcp")]
        let tcp = self.tcp.as_ref().and_then(|tcp| tcp.addr().ok());
        #[cfg(not(feature = "lan-tcp"))]
        let tcp: Option<SocketAddr> = None;
        Nearby::start(&self.endpoint, advertise, relays, tcp.map(|at| at.port()))
    }

    /// Answers peers until the endpoint closes.
    pub async fn serve(&self, host: Arc<dyn Host>) {
        self.dialer.serves();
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
        let several = self.follow.is_some();
        let _watching = several.then(|| failover::watch_served(self, &server));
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
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(pinned) = &self.pinned {
            pinned.abort();
        }
        self.warm.clear();
        let endpoints = async { tokio::join!(self.dialer.close(), self.endpoint.close()) };
        #[cfg(feature = "lan-tcp")]
        if let Some(tcp) = &self.tcp {
            tokio::join!(tcp.close(), endpoints);
            return;
        }
        endpoints.await;
    }
}

/// Ask for fresh measurements while the home relay cannot be reached.
fn follow_home(
    endpoint: &Endpoint,
    map: RelayMap,
    doubt: Arc<tokio::sync::Notify>,
) -> Arc<n0_future::task::AbortOnDropHandle<()>> {
    use iroh::Watcher;

    let closed = endpoint.closed();
    let endpoint = endpoint.clone();
    let watch = async move {
        let mut homes = endpoint.home_relay_status();
        let mut current = homes.get();
        let mut tried = None;
        let mut last = None;
        // It says nothing for a while, though iroh has not seen it go.
        let mut doubted = false;
        loop {
            // Connected or failed: either may pass between two looks (#446). iroh dials a lost
            // relay again at once, which hides the error until the dial fails, up to 10 s later.
            let mut homes_now = current.iter();
            if let Some(home) = homes_now.find(|s| s.is_connected() || s.last_error().is_some()) {
                tried = Some(home.url().clone());
            }
            let lost = current
                .iter()
                .find(|s| doubted || !s.is_connected() && Some(s.url()) == tried.as_ref())
                .and_then(|s| Some((s.url().clone(), map.get(s.url())?)));
            tokio::select! {
                biased;
                changed = homes.updated() => match changed {
                    Ok(next) => (current, doubted) = (next, false),
                    Err(_) => return,
                },
                () = doubt.notified(), if !doubted => doubted = true,
                () = probe_due(&mut last), if lost.is_some() => {
                    doubted = false;
                    if let Some((url, config)) = lost {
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

/// Probe immediately on the first loss, then every 15 seconds until a relay
/// is connected. A second loss within 15 seconds waits out the interval.
async fn probe_due(last: &mut Option<n0_future::time::Instant>) {
    use n0_future::time::{Instant, sleep_until};

    if let Some(at) = *last {
        sleep_until(at + Duration::from_secs(15)).await;
    }
    *last = Some(Instant::now());
}

/// The paired `peer`, and where to dial it. The call reaches this key or nobody.
fn trusted(state: &State, peer: &str) -> Result<(v2::PairedPeer, Link), Error> {
    let paired = state.paired(peer)?;
    let paired = paired.ok_or_else(|| Error::Invalid("that peer is not paired".into()))?;
    let link = paired.link()?;
    Ok((paired, link))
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
/// leads to the address, such as a VPN, once that one is gone. Android does so
/// at once when its VPN has a route to that network (#358). Windows does not:
/// it sends only by the interface that has the address of the socket.
///
/// shortcut: macOS may do as Linux does, and then a few packets leave before
/// [`route::lost`] sees the change; set `IP_BOUND_IF` there too once a real Mac
/// can show it.
#[cfg(any(target_os = "linux", target_os = "android"))]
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

#[cfg(any(target_os = "linux", target_os = "android"))]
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

/// What [`Node::connect_paired_with`] may list.
fn for_paired<'a>(experiments: &[&'a str]) -> Vec<&'a str> {
    let all = cfg!(feature = "unstable-hold");
    let listed = experiments.iter().copied();
    listed
        .filter(|name| all || *name == v2::capability::X_EXEC_MODE)
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tokio::sync::oneshot::{self, error::TryRecvError};

    use crate::serve::HANDSHAKES;

    use super::*;

    /// Asks each socket where it is, with every option that opens one.
    #[cfg(feature = "lan-tcp")]
    #[tokio::test]
    async fn the_loopback_switch_holds_every_socket() {
        // Set the switch only in a child, never for other tests in this process.
        if !crate::lan::loopback_only() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("the_loopback_switch_holds_every_socket")
                .env("PEERDROP_TEST_LOOPBACK", "1")
                .output()
                .unwrap();
            let told = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && told.contains("1 passed"),
                "{told}"
            );
            return;
        }
        for route_policy in [RoutePolicy::Auto, RoutePolicy::LocalOnly] {
            for port in [None, Some(0)] {
                let options = NodeOptions {
                    lan_tcp: true,
                    route_policy,
                    port,
                    ..NodeOptions::default()
                };
                let node = Node::start(options).await.unwrap();
                let tcp = node.tcp.as_ref().unwrap();
                // As it does each second, when a network may have come.
                tcp.refresh();
                let (udp, tcp) = (node.endpoint.bound_sockets(), tcp.sockets());
                assert!(!udp.is_empty() && !tcp.is_empty());
                let mut all = udp.iter().chain(&tcp);
                assert!(all.all(|at| at.ip().is_loopback()), "{udp:?} {tcp:?}");
                node.close().await;
            }
        }
        // An address that somebody names is refused, and says why. Nobody has
        // this one, so nothing would listen without the switch either.
        let named = crate::lan::held("192.0.2.1:0".parse().unwrap());
        assert!(
            named
                .unwrap_err()
                .to_string()
                .contains("PEERDROP_TEST_LOOPBACK")
        );
    }

    #[tokio::test]
    async fn auto_proxy_and_private_proxy_stay_out_of_debug() {
        // Change the proxy only in a child, never for other tests in this process.
        let password = "generated-proxy-password";
        if std::env::var_os("PEERDROP_PROXY_DEBUG_TEST").is_none() {
            for (address, expected) in [
                ("http://127.0.0.1:9", "valid"),
                ("ftp://127.0.0.1", "invalid"),
                ("http://:9", "invalid"),
                ("http://127.0.0.1:bad", "invalid"),
            ] {
                let proxy = address.replace("://", &format!("://test-user:{password}@"));
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("auto_proxy_and_private_proxy_stay_out_of_debug")
                    .env("PEERDROP_PROXY_DEBUG_TEST", expected)
                    .env("PEERDROP_TEST_LOOPBACK", "1")
                    .env("HTTPS_PROXY", &proxy)
                    .env("https_proxy", &proxy)
                    .env("NO_PROXY", "")
                    .env("no_proxy", "")
                    .output()
                    .unwrap();
                assert!(output.status.success());
                for bytes in [&output.stdout, &output.stderr] {
                    assert!(!String::from_utf8_lossy(bytes).contains(password));
                }
            }
            return;
        }
        let options = NodeOptions {
            internet: true,
            ..NodeOptions::default()
        };
        let mut debug = format!("{options:?}");
        let node = Node::start(options).await.unwrap();
        let nearby = node.nearby(false).unwrap();
        debug.push_str(&format!("{node:?} {:?} {nearby:?}", node.dialer));
        assert!(!debug.contains(password) && !debug.contains("test-user"));
        node.close().await;

        let options = NodeOptions {
            internet: true,
            route_policy: RoutePolicy::PrivateOnly,
            private: Private {
                lookup: vec!["http://127.0.0.1:9/".parse().unwrap()],
                ..Private::default()
            },
            ..NodeOptions::default()
        };
        let proxy = std::env::var("HTTPS_PROXY").unwrap();
        let result = Node::start_with_private_proxy(options, Some(&proxy)).await;
        let debug = format!("{result:?}");
        assert!(!debug.contains(password) && !debug.contains("test-user"));
        assert_eq!(
            result.is_ok(),
            std::env::var("PEERDROP_PROXY_DEBUG_TEST").unwrap() == "valid"
        );
        if let Ok(node) = result {
            node.close().await;
        }
    }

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
    async fn following_a_home_requires_two_distinct_relays() {
        let a = "https://127.0.0.1:1/".to_owned();
        let b = "https://127.0.0.1:2/".to_owned();
        for (relays, follow) in [
            (vec![], false),
            (vec![a.clone()], false),
            (vec![a.clone(), a.clone()], false),
            (vec![a, b], true),
        ] {
            let volunteers = NodeOptions {
                internet: !relays.is_empty(),
                volunteers: relays.clone(),
                ..NodeOptions::default()
            };
            let own = NodeOptions {
                internet: true,
                route_policy: RoutePolicy::PrivateOnly,
                private: crate::Private {
                    relays,
                    ..crate::Private::default()
                },
                ..NodeOptions::default()
            };
            for options in [volunteers, own] {
                let node = Node::start(options).await.unwrap();
                assert_eq!(node.follow.is_some(), follow);
                node.close().await;
            }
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

    #[cfg(all(feature = "unstable-rendezvous", feature = "lan-tcp"))]
    #[tokio::test]
    async fn rendezvous_keeps_the_meeting_key_on_a_port_retry() {
        let options = NodeOptions {
            internet: true,
            route_policy: RoutePolicy::DirectOnly,
            lan_tcp: true,
            meeting: true,
            ..NodeOptions::default()
        };
        let first = Node::start_udp(&options, None, None).await.unwrap();
        let key = first.endpoint.secret_key().to_bytes();
        first.close().await;
        let retry = Node::start_udp(&options, None, Some(key)).await.unwrap();
        assert_eq!(first.id(), retry.id());
        let volunteers = v2::rendezvous::Volunteers::new(&[]);
        let code = v2::Code::parse_ring("1-2-3-able-able-able").unwrap();
        let error = retry.find_code(&code, &volunteers).await.unwrap_err();
        assert_eq!(error, v2::rendezvous::MeetError::NotFound);
        retry.close().await;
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

    /// Under `local_only` no address is tried alone, so another one, also if only
    /// a lookup found it, may still lead to the peer.
    #[tokio::test]
    async fn a_local_stranger_is_the_answer_only_without_another_address() {
        let local = || NodeOptions {
            route_policy: RoutePolicy::LocalOnly,
            ..NodeOptions::default()
        };
        let stranger = Node::start(local()).await.unwrap();
        stranger.endpoint.set_alpns(vec![b"another app".to_vec()]);
        let answers = crate::dial::tests::accept(&stranger.endpoint);
        let mut link = stranger.link(Mode::Push, None).await;
        // It has a socket for each network, each with a port of its own.
        link.addrs = stranger.endpoint.bound_sockets();
        link.addrs.retain(|own| own.ip() == Ipv4Addr::LOCALHOST);
        assert_eq!(link.addrs.len(), 1);
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        for found in [None, silent.local_addr().ok()] {
            let asks = Node::start(local()).await.unwrap();
            if let Some(found) = found {
                let lookup = iroh::address_lookup::memory::MemoryLookup::new();
                lookup.add_endpoint_info(
                    EndpointAddr::new(stranger.endpoint.id()).with_ip_addr(found),
                );
                asks.endpoint.address_lookup().unwrap().add(lookup);
            }
            let error = asks
                .version(&link, Duration::from_secs(20))
                .await
                .unwrap_err();
            let only = matches!(error, Error::Incompatible);
            assert_eq!(only, found.is_none(), "{error:?}");
            asks.close().await;
        }
        stranger.close().await;
        answers.await.unwrap();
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
            (vec![v2::ALPN.to_vec(), ALPN.to_vec()], Some(2)),
            (vec![ALPN.to_vec()], Some(1)),
            (vec![b"another app".to_vec()], None),
        ] {
            let host = Node::start(NodeOptions::default()).await.unwrap();
            host.endpoint.set_alpns(speaks);
            let link = host.link(Mode::Push, None).await;
            let accept = async { host.endpoint.accept().await.unwrap().await };
            let (version, _) = tokio::join!(asks.version(&link, within), accept);
            match newest {
                Some(newest) => assert_eq!(version.unwrap(), newest),
                // Not a lost connection, after which a retry might help.
                None => assert!(matches!(version, Err(Error::Incompatible)), "{version:?}"),
            }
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

    /// What it dials with is tested in `dial`: this node uses it, and closes it.
    #[tokio::test]
    async fn a_link_with_an_address_that_does_not_work_still_connects() {
        use crate::dial::tests::{accept, way_to};

        let there = Node::start(NodeOptions::default()).await.unwrap();
        let accepted = accept(there.endpoint());
        let dead = way_to(there.endpoint(), Duration::ZERO, false).await;
        let slow = way_to(there.endpoint(), Duration::from_millis(50), true).await;
        let here = Node::start(NodeOptions::default()).await.unwrap();
        let mut link = Link::new(there.id(), Mode::Push);

        link.addrs = vec![dead];
        let short = Duration::from_secs(4);
        let error = here.dial(&link, short, &[v2::ALPN]).await.unwrap_err();
        assert!(matches!(error, Error::Timeout), "{error}");

        link.addrs = vec![dead, slow];
        let within = Duration::from_secs(20);
        let conn = here.dial(&link, within, &[v2::ALPN]).await.unwrap();
        assert_eq!(conn.remote_id().to_string(), there.id());
        here.close().await;
        assert!(conn.close_reason().is_some());
        there.close().await;
        accepted.await.unwrap();
    }

    #[cfg(not(feature = "unstable-hold"))]
    #[test]
    fn a_paired_device_hears_only_of_execute_bits() {
        use crate::v2::capability::{X_EXEC_MODE, X_PEERDROP_HOLD, X_SYMLINK};
        let all = [X_SYMLINK, X_EXEC_MODE, X_PEERDROP_HOLD];
        assert_eq!(super::for_paired(&all), [X_EXEC_MODE]);
    }
}
