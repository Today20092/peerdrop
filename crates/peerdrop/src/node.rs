//! A PeerDrop peer on its own iroh endpoint (spec §4): for programs that
//! don't have one already.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
use iroh::endpoint::{
    BindOpts, Builder, Connection, IncomingAddr, PortmapperConfig, QuicTransportConfig, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use n0_future::{StreamExt, join_all};
use noq_proto::congestion::Bbr3Config;

use crate::ALPN;
use crate::client::{Probed, Session};
use crate::control::Error;
use crate::lan::Lan;
use crate::link::{Link, Mode};
use crate::nearby::Nearby;
use crate::serve::{Host, Server};
use crate::state::State;
use crate::token::Secret;
use crate::v2::route::{self, Ours};
use crate::v2::{self, RoutePolicy};
use crate::wire::Profile;

#[derive(Debug, Clone, Default)]
pub struct NodeOptions {
    /// This peer's identity. Keep it to ask about or retry a delivery later.
    /// `None` makes a new one.
    pub key: Option<[u8; 32]>,
    /// Uses n0's public relays and lookup, so peers on other networks reach
    /// each other. Without it only the addresses in a link are tried. The
    /// route policy limits it: `direct_only` leaves the lookup of addresses,
    /// and `local_only` and `private_only` leave nothing.
    pub internet: bool,
    /// Which paths this peer allows, over v1 too. It holds before the endpoint
    /// exists, so another policy takes another node (v2 §5.1).
    ///
    /// `direct_only` has no relay, also none to find a way through two routers
    /// that hide their devices. `local_only` uses the networks that this device
    /// is on when the node starts: on others, start it again.
    ///
    /// shortcut: `private_only` has no relay or lookup, as this peer has no
    /// list of private ones yet (#14).
    pub route_policy: RoutePolicy,
    /// The UDP port to listen on; `None` takes any.
    pub port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct Node {
    endpoint: Endpoint,
    internet: bool,
    route: Ours,
}

impl Node {
    pub async fn start(options: NodeOptions) -> Result<Self, Error> {
        let key = options.key.map(|key| SecretKey::from_bytes(&key));
        let policy = options.route_policy;
        let relayless = !options.internet || policy != RoutePolicy::Auto;
        // Built up from nothing, so that what a policy forbids was never there.
        let mut builder = if relayless {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        } else {
            Endpoint::builder(presets::N0)
        };
        if options.internet && policy == RoutePolicy::DirectOnly {
            // It asks, and does not publish its own IP addresses there: a link
            // has them.
            builder = builder
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns());
        }
        builder = builder
            .secret_key(key.unwrap_or_else(SecretKey::generate))
            .transport_config(transport())
            .alpns(vec![v2::ALPN.to_vec(), ALPN.to_vec()]);
        if policy == RoutePolicy::LocalOnly {
            builder = on_the_lan(builder, options.port.unwrap_or(0))?;
        } else if let Some(port) = options.port {
            let any = SocketAddr::from(([0, 0, 0, 0], port));
            builder = builder
                .clear_ip_transports()
                .bind_addr(any)
                .map_err(Error::connection)?;
        }
        Ok(Self {
            endpoint: builder.bind().await.map_err(Error::connection)?,
            internet: options.internet,
            route: Ours { policy, relayless },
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

    /// A link to this peer as it can be reached now (§4.3).
    pub async fn link(&self, mode: Mode, token: Option<Secret>) -> Link {
        if !self.route.relayless {
            // Offline it works with the addresses alone.
            let online = self.endpoint.online();
            let _ = tokio::time::timeout(Duration::from_secs(10), online).await;
        }
        let addr = self.endpoint.addr();
        let mut addrs: Vec<SocketAddr> = addr.ip_addrs().copied().collect();
        // Only good on this device, so it goes if there is another.
        if addrs.iter().any(|addr| !addr.ip().is_loopback()) {
            addrs.retain(|addr| !addr.ip().is_loopback());
        }
        Link {
            peer: self.id(),
            mode,
            relays: addr.relay_urls().map(ToString::to_string).collect(),
            addrs,
            hosts: Vec::new(),
            token,
        }
    }

    /// Connects to the peer behind `link`.
    pub async fn connect(&self, link: &Link, within: Duration) -> Result<Session, Error> {
        let conn = self.dial(link, within, ALPN).await?;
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
        let conn = self.dial_v2(link, within).await?;
        v2::Session::open_on(conn, profile, self.route).await
    }

    async fn dial_v2(&self, link: &Link, within: Duration) -> Result<Connection, Error> {
        let start = Instant::now();
        // Before any name is looked up. `dial` checks what the names gave.
        let names = v2::link::allowed(link, self.routes()).hosts;
        let mut link = link.clone();
        link.addrs
            .extend(resolve(&names, LOOKUP.min(within / 2)).await);
        let left = within.saturating_sub(start.elapsed());
        self.dial(&link, left, v2::ALPN).await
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
        v2::Session::open_by_code(conn, &self.id(), state, code, self.route).await
    }

    /// Asks who is behind `link`, over PeerDrop v2, without starting anything
    /// (v2 §10.2). `None`: it hides. What it says of itself proves nothing.
    pub async fn probe_v2(&self, link: &Link, within: Duration) -> Result<Option<Probed>, Error> {
        v2::probe(&self.dial(link, within, v2::ALPN).await?).await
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
        v2::Pairing::open(conn, &self.id(), link, state, code, self.route).await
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
        let (paired, link) = trusted(state, peer)?;
        let session = self.connect_v2(&link, within, Some(profile)).await?;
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

    async fn dial(&self, link: &Link, within: Duration, alpn: &[u8]) -> Result<Connection, Error> {
        let damaged = |_| Error::Invalid("that link is damaged".into());
        let id: EndpointId = link.peer.parse().map_err(damaged)?;
        let mut addr = EndpointAddr::new(id);
        for relay in &link.relays {
            let relay = relay
                .parse()
                .map_err(|_| Error::Invalid("that link is damaged".into()))?;
            if !self.route.relayless {
                addr = addr.with_relay_url(relay);
            }
        }
        let policy = self.route.policy;
        let lan = (policy == RoutePolicy::LocalOnly).then(Lan::now);
        for ip in &link.addrs {
            if lan.as_ref().is_none_or(|lan| lan.holds(ip)) {
                addr = addr.with_ip_addr(*ip);
            }
        }
        if lan.is_some() && addr.is_empty() && !(link.addrs.is_empty() && link.relays.is_empty()) {
            return Err(Error::NoRoute(
                "`local_only` stays on this network, and the other device is not on it",
            ));
        }
        let connecting = self.endpoint.connect(addr, alpn);
        let conn = tokio::time::timeout(within, connecting)
            .await
            .map_err(|_| match policy {
                RoutePolicy::DirectOnly => Error::NoRoute(
                    "`direct_only` uses no relay, and the other device did not answer directly. \
                     Two devices behind routers need the same network, IPv6 or a forwarded port",
                ),
                _ => Error::Timeout,
            })?
            .map_err(Error::connection)?;
        self.stay_local(&conn);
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
        tokio::spawn(async move {
            while let Some(conn) = conn.upgrade() {
                if route::runs_on(&conn, |path| path != v2::PathKind::LanDirect) {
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
        Nearby::start(&self.endpoint, advertise)
    }

    /// Answers peers until the endpoint closes.
    pub async fn serve(&self, host: Arc<dyn Host>) {
        let server = Server::on(self.route);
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
            tokio::spawn(async move {
                let Ok(Ok(conn)) = tokio::time::timeout(Duration::from_secs(20), incoming).await
                else {
                    return;
                };
                node.stay_local(&conn);
                // A peer that breaks the rules only loses its connection.
                let _ = server.serve(conn, &me, &*host).await;
            });
        }
    }

    /// Lets the last messages out, then ends every connection.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// The paired `peer`, and where to dial it. The call reaches this key or nobody.
fn trusted(state: &State, peer: &str) -> Result<(v2::PairedPeer, Link), Error> {
    let paired = state.paired(peer)?;
    let paired = paired.ok_or_else(|| Error::Invalid("that peer is not paired".into()))?;
    let link = paired.link()?;
    Ok((paired, link))
}

/// How long the names of a link may take, as its other hints wait for them.
const LOOKUP: Duration = Duration::from_secs(5);
/// How many names of a link are looked up, so that no link causes a flood.
const MOST_NAMES: usize = 8;

/// The addresses behind `hosts`. One that is not found is left out.
async fn resolve(hosts: &[String], within: Duration) -> Vec<SocketAddr> {
    let lookups = hosts.iter().take(MOST_NAMES).map(|host| async move {
        let found = tokio::time::timeout(within, tokio::net::lookup_host(host)).await;
        found.ok()?.ok().map(Vec::from_iter)
    });
    let found = join_all(lookups).await;
    found.into_iter().flatten().flatten().collect()
}

/// Sockets on the local networks only. Each takes what is for its own network,
/// and none is the default, so iroh drops what is for any other address. No
/// router is asked to open a port.
///
/// shortcut: IPv6 addresses that are only link-local are left out, as a link
/// can't say on which network they are.
fn on_the_lan(builder: Builder, port: u16) -> Result<Builder, Error> {
    let mut builder = builder
        .clear_ip_transports()
        .portmapper_config(PortmapperConfig::Disabled);
    for net in Lan::now().networks() {
        if matches!(net.addr(), IpAddr::V6(ip) if ip.is_unicast_link_local()) {
            continue;
        }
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

/// The most that may be on its way in one stream. noq ends the connection once
/// a stream holds more than 1024 parts with holes between them, and a burst of
/// loss makes a hole per two packets of 1200 bytes, so more than about 2.3 MB
/// is not safe (n0-computer/noq#891). It allows 20 MiB/s at 100 ms.
const WINDOW: u32 = 2 << 20;

/// BBR, not CUBIC, which reads every lost packet as congestion: on a busy PC,
/// 10 MB over loopback went from 8-40 s to 2-3 s.
fn transport() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(4u32.into())
        .stream_receive_window(WINDOW.into())
        .receive_window((4 * WINDOW).into())
        // Keeps peers with larger windows safe too.
        .send_window(WINDOW.into())
        .keep_alive_interval(Duration::from_secs(10))
        .congestion_controller_factory(Arc::new(Bbr3Config::default()))
        .build()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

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
}
