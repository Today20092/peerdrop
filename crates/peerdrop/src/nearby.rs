//! Finding peers on the local network (v2 §10.2, spec §4.2). What is advertised names
//! nobody: a name comes only from a `probe` the peer chooses to answer.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::mdns::{DiscoveryEvent, MdnsAddressLookup};
use iroh::address_lookup::{
    AddressLookup, EndpointData, EndpointInfo, Error as LookupError, Item, UserData,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;
use netdev::ipnet::IpNet;
use socket2::{Domain, Socket, Type};
use tokio::net::TcpStream;

use crate::control::Error;
use crate::lan::Lan;
use crate::link::{Link, Mode};
use crate::private::{Listed, no_secrets};
use crate::state::lock;
use crate::token::random;
use crate::v2;

/// `_peerdrop._udp.local.`
pub const SERVICE: &str = "peerdrop";
/// How long to look for a second peer in the same slot.
const OTHERS: Duration = Duration::from_secs(2);

/// mDNS on an endpoint, while it lives.
///
/// Dropping it stops its sockets and tasks, and ends every stream of
/// [`watch`](Self::watch). iroh cannot remove a lookup, so an inert one stays
/// on the endpoint: after a network change, call [`refresh`](Self::refresh)
/// instead of attaching again. Peers are not told: they see this one leave as
/// after [`set_advertise(false)`](Self::set_advertise).
///
/// A VPN that takes over the local network keeps peers here from connecting to
/// this device, though they see it. Before you wait for one, such as for a
/// pairing, ask [`vpn_takes_over`].
#[must_use = "dropping it stops finding peers and showing this one"]
pub struct Nearby {
    shared: Arc<Shared>,
    endpoint: Endpoint,
}

impl std::fmt::Debug for Nearby {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nearby").finish_non_exhaustive()
    }
}

/// What [`Nearby`] owns, and the endpoint's lookup only borrows.
#[derive(Debug)]
struct Shared {
    service: String,
    /// The service is `peerdrop`, whose TXT text this library writes.
    ours: bool,
    /// The port where this peer listens for TCP, an experiment (`x-lan-tcp`).
    tcp: Option<u16>,
    now: Mutex<Now>,
}

/// All that changes, under one lock: of two changes at once the newer stays,
/// and a peer hidden during a refresh stays hidden.
#[derive(Debug)]
struct Now {
    mdns: MdnsAddressLookup,
    /// Counts the refreshes, each of which replaces `mdns`.
    round: u64,
    advertise: bool,
    /// The TXT text, for as long as the endpoint publishes.
    details: Option<UserData>,
}

impl Now {
    fn publish(&self, data: EndpointData) {
        self.mdns.publish(&announced(data, self.details.clone()));
    }
}

impl Shared {
    /// `data` is read under the lock too.
    fn publish(&self, data: impl FnOnce() -> EndpointData) {
        let now = lock(&self.now);
        now.publish(data());
    }

    /// The lookup as it is now, and its round. Not to be kept: it would live on
    /// after a refresh.
    fn mdns(&self) -> (MdnsAddressLookup, u64) {
        let now = lock(&self.now);
        (now.mdns.clone(), now.round)
    }
}

/// What everyone on the network hears.
fn announced(mut data: EndpointData, details: Option<UserData>) -> EndpointData {
    data.set_user_data(details);
    data.apply_filter(&no_secrets()).into_owned()
}

fn mdns(service: &str, advertise: bool, id: EndpointId) -> Result<MdnsAddressLookup, Error> {
    MdnsAddressLookup::builder()
        .service_name(service)
        .advertise(advertise)
        .build(id)
        .map_err(Error::connection)
}

/// mDNS as the endpoint sees it. The endpoint publishes again whenever its
/// addresses change, and knows nothing of the details. A peer whose link has no
/// address is dialled as one that was seen.
#[derive(Debug)]
struct OnThisNetwork(Weak<Shared>);

impl AddressLookup for OnThisNetwork {
    fn publish(&self, data: &EndpointData) {
        if let Some(shared) = self.0.upgrade() {
            shared.publish(|| data.clone());
        }
    }

    fn resolve(&self, id: EndpointId) -> Option<BoxStream<Result<Item, LookupError>>> {
        let found = self.0.upgrade()?.mdns().0.resolve(id)?;
        Some(Box::pin(found.map(|item| {
            item.map(|item| {
                let (from, at) = (item.provenance(), item.last_updated());
                let addr = on_this_network(item.into_endpoint_addr());
                Item::new(EndpointInfo::from(addr), from, at)
            })
        })))
    }
}

/// How [`Nearby::attach_with`] sets itself up. The default looks for PeerDrop
/// peers without showing this one. Make it with `..Default::default()`, as later
/// versions may add fields.
#[derive(Debug, Clone, Default)]
pub struct NearbyOptions {
    /// Show this peer to others.
    pub advertise: bool,
    /// An app's own service instead of [`SERVICE`], to find only its own
    /// peers: 1 to 15 letters, digits or `-`. `waft` is `_waft._udp.local.`.
    pub service: Option<String>,
    /// What an app's own service says of this peer, to everyone on the
    /// network: at most 245 bytes. [`SERVICE`] takes none.
    pub user_data: Option<String>,
}

/// A [`Sighting`] with what the peer's record says beside its addresses.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Detailed {
    pub sighting: Sighting,
    /// Changes when the peer's name or features do, and not with its addresses
    /// or slot: ask it again only for a new one. `None` if it has none, as a
    /// peer that left. PeerDrop 0.3.1 and older change it with the slot too.
    pub rev: Option<String>,
    /// The whole text, which is an app's own service's `user_data`.
    pub user_data: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Sighting {
    /// A peer is here, or its addresses or details changed. It stays one peer,
    /// `link.peer`, on however many networks it shows itself.
    Seen {
        link: Link,
        /// The newest version of PeerDrop that it speaks. On an app's own
        /// service it means nothing: the app's text rarely says.
        protocol: u32,
    },
    /// The id of a peer that left.
    Gone(String),
}

impl Nearby {
    /// mDNS on an endpoint that the app runs itself, as
    /// [`Node::nearby`](crate::Node::nearby) has it on its own: the endpoint
    /// finds peers here by their id from now on, and with `advertise` shows
    /// itself, and the slot of [`show_slot`](Self::show_slot), to them. Keep
    /// the result while it should; one per endpoint and service.
    pub fn attach(endpoint: &Endpoint, advertise: bool) -> Result<Self, Error> {
        Self::start(endpoint, advertise, None, None)
    }

    /// [`attach`](Self::attach), with a choice of service. An app's own service
    /// runs beside [`SERVICE`] on the same endpoint, and neither sees the
    /// other's peers. Not for the endpoint of a `private_only`
    /// [`Node`](crate::Node): a peer found this way may name a relay that is
    /// not on its list, and iroh would dial it.
    pub fn attach_with(endpoint: &Endpoint, options: NearbyOptions) -> Result<Self, Error> {
        Self::open(endpoint, options, None, None)
    }

    pub(crate) fn start(
        endpoint: &Endpoint,
        advertise: bool,
        relays: Option<Arc<[RelayUrl]>>,
        tcp: Option<u16>,
    ) -> Result<Self, Error> {
        let options = NearbyOptions {
            advertise,
            ..NearbyOptions::default()
        };
        Self::open(endpoint, options, relays, tcp)
    }

    fn open(
        endpoint: &Endpoint,
        options: NearbyOptions,
        relays: Option<Arc<[RelayUrl]>>,
        tcp: Option<u16>,
    ) -> Result<Self, Error> {
        let service = options.service.as_deref().unwrap_or(SERVICE);
        let letter = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if !(1..=15).contains(&service.len()) || !service.bytes().all(letter) {
            let why = "a service name is 1 to 15 letters, digits or '-'";
            return Err(Error::Invalid(why.into()));
        }
        let ours = service.eq_ignore_ascii_case(SERVICE);
        let text = match options.user_data {
            Some(_) if ours => return Err(not_ours()),
            Some(data) => Some(user_data(data)?),
            None if ours => user_data(details(&new_rev(), None, tcp)).ok(),
            None => None,
        };
        let shared = Arc::new(Shared {
            service: service.to_owned(),
            ours,
            tcp,
            now: Mutex::new(Now {
                mdns: mdns(service, options.advertise, endpoint.id())?,
                round: 0,
                advertise: options.advertise,
                details: text,
            }),
        });
        let lookup = OnThisNetwork(Arc::downgrade(&shared));
        let nearby = Self {
            shared,
            endpoint: endpoint.clone(),
        };
        let services = endpoint.address_lookup().map_err(Error::connection)?;
        match relays {
            // Anyone on the network can name a relay.
            Some(relays) => services.add(Listed { lookup, relays }),
            None => services.add(lookup),
        }
        nearby.publish();
        Ok(nearby)
    }

    fn publish(&self) {
        self.shared.publish(|| self.addresses());
    }

    fn addresses(&self) -> EndpointData {
        EndpointData::new(self.endpoint.addr().addrs.into_iter().collect())
    }

    /// Starts over on the networks that this device is on now, as after a
    /// network change. It stays shown or hidden, with the same slot, `rev` and
    /// `user_data`. Every stream of [`watch`](Self::watch) ends: who was here
    /// may be gone, so call it again. On an error all stays as it was.
    pub fn refresh(&self) -> Result<(), Error> {
        let mut now = lock(&self.shared.now);
        now.mdns = mdns(&self.shared.service, now.advertise, self.endpoint.id())?;
        now.round += 1;
        now.publish(self.addresses());
        Ok(())
    }

    /// Shows this peer from now on, or no longer, while it goes on finding
    /// others. No goodbye is sent: a peer reports [`Sighting::Gone`] once it
    /// has heard nothing for a while, about 3 s with one or two peers on the
    /// network and about a second more for each further one. Programs with
    /// another mDNS library may list this one for up to two minutes.
    // shortcut: expiry only; an mDNS goodbye (TTL 0) that the receiver honours
    // would end the wait on a crowded network.
    pub fn set_advertise(&self, advertise: bool) {
        let mut now = lock(&self.shared.now);
        now.advertise = advertise;
        now.mdns.set_advertise(advertise);
        if advertise {
            now.publish(self.addresses());
        }
    }

    /// Says that this peer's name or features changed, so that others, who
    /// compare [`Detailed::rev`], ask it again. Does nothing on an app's own
    /// service: see [`set_user_data`](Self::set_user_data).
    pub fn details_changed(&self) {
        if !self.shared.ours {
            return;
        }
        {
            let text = &mut lock(&self.shared.now).details;
            let slot = text.as_ref().and_then(|d| slot_in(d.as_ref()));
            *text = user_data(details(&new_rev(), slot, self.shared.tcp)).ok();
        }
        self.publish();
    }

    /// Replaces what an app's own service says of this peer. An error on
    /// [`SERVICE`], or for more than 245 bytes.
    pub fn set_user_data(&self, data: Option<String>) -> Result<(), Error> {
        if self.shared.ours {
            return Err(not_ours());
        }
        let data = data.map(user_data).transpose()?;
        lock(&self.shared.now).details = data;
        self.publish();
        Ok(())
    }

    /// Shows everyone here that this peer has a code in `slot`, or no longer
    /// has one (v2 §11.2). Does nothing on an app's own service.
    pub fn show_slot(&self, slot: Option<u16>) {
        if !self.shared.ours {
            return;
        }
        {
            let text = &mut lock(&self.shared.now).details;
            let rev = text.as_ref().and_then(|d| rev_in(d.as_ref()));
            let rev = rev.map_or_else(new_rev, str::to_owned);
            *text = user_data(details(&rev, slot, self.shared.tcp)).ok();
        }
        self.publish();
    }

    /// The slots that others here show, as far as `within` lets them be seen.
    pub async fn slots(&self, within: Duration) -> HashSet<u16> {
        let mut slots = BTreeMap::new();
        let _ = n0_future::time::timeout(within, self.watch_slots(&mut slots, None)).await;
        slots.into_values().map(|(slot, _)| slot).collect()
    }

    /// The one peer here that shows a code in `slot`. If two do, one of them
    /// may be after the code, so it is neither.
    pub async fn find_slot(&self, slot: u16, within: Duration) -> Result<Link, Error> {
        let started = n0_future::time::Instant::now();
        loop {
            let mut found = BTreeMap::new();
            let first = self.watch_slots(&mut found, Some(slot));
            n0_future::time::timeout(within.saturating_sub(started.elapsed()), first)
                .await
                .map_err(|_| Error::Timeout)?;
            if found.is_empty() {
                return Err(Error::Timeout); // The watch ended for good.
            }
            let others = self.watch_slots(&mut found, None);
            let _ = n0_future::time::timeout(OTHERS, others).await;
            found.retain(|_, (shown, _)| *shown == slot);
            match (found.pop_first(), found.is_empty()) {
                (Some((_, (_, link))), true) => return Ok(link),
                // It left, or a refresh just emptied the list. A zero timeout still polls.
                (None, _) if started.elapsed() < within => continue,
                (None, _) => return Err(Error::Timeout),
                _ => {
                    let two = "two devices show a code with this number; make a new code";
                    return Err(Error::Invalid(two.into()));
                }
            }
        }
    }

    /// Keeps `found` up to date, until a peer shows `wanted`.
    async fn watch_slots(
        &self,
        found: &mut BTreeMap<EndpointId, (u16, Link)>,
        wanted: Option<u16>,
    ) {
        // A new watch reports departures only for peers it has shown.
        found.clear();
        let (mdns, mut round) = self.shared.mdns();
        let mut events = mdns.subscribe().await;
        drop(mdns);
        loop {
            let Some(event) = events.next().await else {
                // A refresh ended it: go on with the new one.
                let (mdns, next) = self.shared.mdns();
                if next == round {
                    return;
                }
                round = next;
                found.clear();
                events = mdns.subscribe().await;
                continue;
            };
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => {
                    let details = endpoint_info.data.user_data().map(ToString::to_string);
                    let slot = details.as_deref().and_then(slot_in);
                    let id = endpoint_info.endpoint_id;
                    let Some(slot) = slot.filter(|_| id != self.endpoint.id()) else {
                        found.remove(&id);
                        continue;
                    };
                    found.insert(id, (slot, link(endpoint_info)));
                    if wanted == Some(slot) {
                        return;
                    }
                }
                DiscoveryEvent::Expired { endpoint_id } => {
                    found.remove(&endpoint_id);
                }
            }
        }
    }

    /// Who is here now, and who comes and goes, until the next
    /// [`refresh`](Self::refresh). Read it as slowly as you like: of what you
    /// have not read, only the newest for each peer is kept, and nothing for one
    /// that came and left.
    pub async fn watch(&self) -> BoxStream<Sighting> {
        let events = self.shared.mdns().0.subscribe().await;
        Box::pin(events.map(sighting))
    }

    /// [`watch`](Self::watch), with what else each peer says.
    pub async fn watch_detailed(&self) -> BoxStream<Detailed> {
        let events = self.shared.mdns().0.subscribe().await;
        Box::pin(events.map(detailed))
    }
}

fn detailed(event: DiscoveryEvent) -> Detailed {
    let text = match &event {
        DiscoveryEvent::Discovered { endpoint_info, .. } => {
            endpoint_info.data.user_data().map(ToString::to_string)
        }
        DiscoveryEvent::Expired { .. } => None,
    };
    Detailed {
        rev: text.as_deref().and_then(rev_in).map(str::to_owned),
        user_data: text,
        sighting: sighting(event),
    }
}

/// Connects to `addr` over the local network that it is on, and by no other
/// way. A VPN can bring a route to the same addresses, such as one of Tailscale
/// to the network behind a router, and the system may prefer that route. An
/// address on no local network of this device is an error, and so is a link-local
/// IPv6 address without the number of its interface.
///
/// Of two networks with the same addresses, such as two routers that both use
/// `192.168.1.0/24`, it tries only the one that the system prefers.
pub async fn dial(addr: SocketAddr) -> std::io::Result<TcpStream> {
    // An IPv4 address can come written as an IPv6 one.
    let addr = match addr.ip().to_canonical() {
        ip @ IpAddr::V4(_) => SocketAddr::new(ip, addr.port()),
        IpAddr::V6(_) => addr,
    };
    if matches!(addr, SocketAddr::V6(v6) if v6.ip().is_unicast_link_local() && v6.scope_id() == 0) {
        let which = "a link-local address has to say on which interface it is";
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, which));
    }
    let lan = Lan::now();
    if addr.ip().is_loopback() || lan.networks().any(|net| net.addr() == addr.ip()) {
        return TcpStream::connect(addr).await;
    }
    let Some(own) = lan.towards(&addr, usual(addr).ok()) else {
        let away = "the address is on no local network of this device";
        return Err(std::io::Error::new(
            std::io::ErrorKind::NetworkUnreachable,
            away,
        ));
    };
    let socket = tokio::net::TcpSocket::from_std_stream(kept(own, addr)?.into());
    socket.connect(addr).await
}

/// Whether a VPN takes what this device sends to the devices on its own local
/// network, as one of Tailscale with a route to that network can. Nothing is
/// sent to find out.
///
/// A peer that sees this device through [`Nearby`] may then get no answer.
/// Try opening the pairing on the other device. On Linux and Android,
/// `local_only` keeps the [`Node`](crate::Node)'s UDP replies on the local
/// interface. On macOS the VPN can still take them with that policy.
/// Don't change the policy for them, as `local_only` ends all ways from elsewhere.
///
/// Always false on Windows, which answers by the network that a call came from.
///
/// shortcut: IPv4 only, and a VPN that looks like a network card, such as
/// ZeroTier, is not noticed; look at the card in place of the address if that
/// matters.
#[must_use]
pub fn vpn_takes_over() -> bool {
    if cfg!(windows) {
        return false;
    }
    let (lan, cards) = (Lan::now(), netdev::get_interfaces());
    // Nobody is nearby on a card for mobile data, which has no multicast.
    let nearby = |net: &IpNet| {
        let mut cards = cards.iter().filter(|card| card.is_multicast());
        cards.any(|card| card.ip_addrs().contains(&net.addr()))
    };
    let mut networks = lan.networks().filter(nearby);
    networks.any(|net| taken_over(&lan, net, |to| usual(to).ok()))
}

/// Whether the system reaches another device on `net` from an address that is on
/// no local network. Of two cards on one network it may choose either.
fn taken_over(lan: &Lan, net: IpNet, usual: impl Fn(SocketAddr) -> Option<IpAddr>) -> bool {
    let IpNet::V4(net) = net else { return false };
    // The last address, as the first is often the router, which can have a route
    // of its own.
    let other = net.hosts().rfind(|ip| *ip != net.addr());
    let from = other.and_then(|ip| usual((ip, 9).into()));
    from.is_some_and(|from| !lan.networks().any(|net| net.addr() == from))
}

/// The address that the system would connect to `addr` from. Nothing is sent.
fn usual(addr: SocketAddr) -> std::io::Result<IpAddr> {
    let any: IpAddr = match addr {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = std::net::UdpSocket::bind(crate::lan::held((any, 0).into())?)?;
    socket.connect(addr)?;
    Ok(socket.local_addr()?.ip())
}

/// A socket that reaches `addr` only over the network where this device is `own`.
fn kept(own: IpAddr, addr: SocketAddr) -> std::io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    // The number in a link-local address says already where it goes, and two
    // interfaces can have the same address of that kind.
    if matches!(addr, SocketAddr::V6(v6) if v6.ip().is_unicast_link_local()) {
        return Ok(socket);
    }
    // Windows sends only by the interface that has the socket's address. The
    // others would still take any route that leads there.
    #[cfg(unix)]
    match keep_on(&socket, own, 0) {
        // Before Linux 5.7 only root may.
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            unkept(own, usual(addr).ok())?;
        }
        done => done?,
    }
    socket.bind(&SocketAddr::new(own, 0).into())?;
    Ok(socket)
}

/// Whether a socket that nothing keeps to its interface goes by the one of `own`
/// anyway, as the system's `usual` way is that one. Its address alone does not
/// choose the way on Linux.
#[cfg(any(unix, test))]
fn unkept(own: IpAddr, usual: Option<IpAddr>) -> std::io::Result<()> {
    if usual == Some(own) {
        return Ok(());
    }
    let other = "the system would leave the local network, and does not let this program choose";
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        other,
    ))
}

/// Keeps `socket` to the interface that has the address `own`. A listener
/// knows its index too, even if another interface has the same address.
///
/// shortcut: other systems than these get the address alone, which their routes
/// may ignore; add theirs when somebody runs PeerDrop there.
#[cfg(unix)]
pub(crate) fn keep_on(socket: &Socket, own: IpAddr, index: u32) -> std::io::Result<()> {
    let all = netdev::get_interfaces();
    let on = all.iter().find(|i| {
        (index == 0 || i.index == index)
            && ((own.is_loopback() && i.is_loopback()) || i.ip_addrs().contains(&own))
    });
    let on = on.ok_or(std::io::ErrorKind::NetworkUnreachable)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return socket.bind_device(Some(on.name.as_bytes()));
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let index = std::num::NonZeroU32::new(on.index);
        return match own {
            IpAddr::V4(_) => socket.bind_device_by_index_v4(index),
            IpAddr::V6(_) => socket.bind_device_by_index_v6(index),
        };
    }
    #[allow(unreachable_code)]
    {
        let _ = (socket, on);
        Ok(())
    }
}

/// This device's own address on each local network, with the length of its
/// prefix. A VPN is none (v2 §9.1).
#[must_use]
pub fn networks() -> Vec<(IpAddr, u8)> {
    let lan = Lan::now();
    lan.networks()
        .map(|net| (net.addr(), net.prefix_len()))
        .collect()
}

fn sighting(event: DiscoveryEvent) -> Sighting {
    match event {
        DiscoveryEvent::Discovered { endpoint_info, .. } => Sighting::Seen {
            protocol: protocol(endpoint_info.data.user_data()),
            link: link(endpoint_info),
        },
        DiscoveryEvent::Expired { endpoint_id } => Sighting::Gone(endpoint_id.to_string()),
    }
}

fn link(info: EndpointInfo) -> Link {
    let tcp = info.data.user_data().and_then(|d| tcp_in(d.as_ref()));
    let addr = on_this_network(info.into_endpoint_addr());
    let addrs: Vec<_> = addr.ip_addrs().copied().collect();
    let over_tcp = |port| addrs.iter().map(move |at| SocketAddr::new(at.ip(), port));
    Link {
        relays: addr.relay_urls().map(ToString::to_string).collect(),
        lan_tcp: tcp.into_iter().flat_map(over_tcp).collect(),
        addrs,
        ..Link::new(addr.id.to_string(), Mode::Push)
    }
}

/// `addr` as a peer found by mDNS should be dialled: at its local addresses
/// only, if it has any. A VPN's may answer first, and the peer then takes this
/// one for a stranger from the internet (§3.5).
#[must_use]
pub fn on_this_network(addr: EndpointAddr) -> EndpointAddr {
    at(addr, &Lan::now())
}

fn at(mut addr: EndpointAddr, lan: &Lan) -> EndpointAddr {
    let here: BTreeSet<_> = addr
        .ip_addrs()
        .filter(|ip| lan.holds(ip))
        .flat_map(|ip| lan.dialled(*ip))
        .map(TransportAddr::Ip)
        .collect();
    if !here.is_empty() {
        addr.addrs = here;
    }
    addr
}

/// The TXT text: the newest major version, a word that changes with this peer's
/// name or features, and where there is one, the slot of a code and the port for
/// TCP. Everyone on the network reads it, so it names nobody.
fn details(rev: &str, slot: Option<u16>, tcp: Option<u16>) -> String {
    let slot = slot.map_or_else(String::new, |slot| format!(" slot={slot}"));
    let tcp = tcp.map_or_else(String::new, |port| format!(" x-lan-tcp={port}"));
    format!("v={} rev={rev}{slot}{tcp}", v2::PROTOCOL)
}

fn new_rev() -> String {
    data_encoding::HEXLOWER.encode(&random::<4>())
}

fn user_data(text: String) -> Result<UserData, Error> {
    UserData::try_from(text).map_err(|_| Error::Invalid("user data is at most 245 bytes".into()))
}

fn not_ours() -> Error {
    Error::Invalid("the peerdrop service's user data is the library's".into())
}

/// Version 1 for a text that does not say: every later peer has to.
fn protocol(details: Option<&UserData>) -> u32 {
    let mut parts = details.map_or("", |d| d.as_ref()).split(' ');
    let version = parts.find_map(|part| part.strip_prefix("v="));
    version.and_then(|v| v.parse().ok()).unwrap_or(1)
}

fn rev_in(details: &str) -> Option<&str> {
    let mut parts = details.split(' ');
    parts.find_map(|part| part.strip_prefix("rev="))
}

fn slot_in(details: &str) -> Option<u16> {
    let mut parts = details.split(' ');
    parts.find_map(|part| part.strip_prefix("slot=")?.parse().ok())
}

fn tcp_in(details: &str) -> Option<u16> {
    let mut parts = details.split(' ');
    let port = parts.find_map(|part| part.strip_prefix("x-lan-tcp="))?;
    v2::link::port(port).then(|| port.parse().ok())?
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::lan::lan;

    fn addr(id: EndpointId, ips: &[&str]) -> EndpointAddr {
        let ips = ips.iter().map(|ip| TransportAddr::Ip(ip.parse().unwrap()));
        EndpointAddr::from_parts(id, ips)
    }

    #[test]
    fn the_network_hears_no_secret_in_the_address_of_a_relay() {
        let at = |url: &str| TransportAddr::Relay(url.parse().unwrap());
        let fine = at("https://relay.example/");
        let all = [at("https://me:made-up@relay.example/"), fine.clone()];
        let details = user_data("rev=1".into()).ok();
        let told = announced(EndpointData::new(all.into_iter().collect()), details);
        assert_eq!(told.addrs().collect::<Vec<_>>(), [&fine]);
        assert!(told.user_data().is_some());
    }

    #[tokio::test]
    async fn a_dial_stays_on_this_device_or_its_networks() {
        let here = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = here.local_addr().unwrap().port();
        dial(([127, 0, 0, 1], port).into()).await.unwrap();
        let mapped = format!("[::ffff:127.0.0.1]:{port}");
        dial(mapped.parse().unwrap()).await.unwrap();
        // RFC 5737 keeps this one for documents, so no network has it.
        let away = dial("192.0.2.1:9".parse().unwrap()).await.unwrap_err();
        assert_eq!(away.kind(), std::io::ErrorKind::NetworkUnreachable);
        let which = dial("[fe80::9]:9".parse().unwrap()).await.unwrap_err();
        assert_eq!(which.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_refused_interface_is_fine_only_if_the_system_goes_there_anyway() {
        let own = IpAddr::from([192, 168, 1, 2]);
        unkept(own, Some(own)).unwrap();
        for vpn in [Some(IpAddr::from([100, 64, 0, 1])), None] {
            let refused = unkept(own, vpn).unwrap_err();
            assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn a_socket_is_kept_on_the_network_it_dials_from() {
        let own = IpAddr::from([127, 0, 0, 1]);
        let socket = kept(own, ([127, 0, 0, 1], 9).into()).unwrap();
        let bound = socket.local_addr().unwrap().as_socket().unwrap();
        assert_eq!(bound.ip(), own);
        #[cfg(target_os = "linux")]
        assert_eq!(socket.device().unwrap().as_deref(), Some(&b"lo"[..]));
    }

    #[test]
    fn a_link_local_address_with_its_number_needs_no_interface_of_ours() {
        // No interface has this address, so looking for one would fail.
        let own = "fe80::dead:beef".parse().unwrap();
        kept(own, "[fe80::9%4]:9".parse().unwrap()).unwrap();
    }

    #[test]
    fn the_system_says_where_it_would_connect_from() {
        let own = IpAddr::from([127, 0, 0, 1]);
        assert_eq!(usual(([127, 0, 0, 1], 9).into()).unwrap(), own);
    }

    #[test]
    fn a_vpn_takes_over_only_if_the_way_to_this_network_starts_elsewhere() {
        let net = "192.168.1.2/24";
        let lan = crate::lan::lan(&[(net, 2), ("192.168.1.3/24", 3), ("10.0.0.2/32", 4)]);
        let taken = |net: &str, from: Option<&str>| {
            taken_over(&lan, net.parse().unwrap(), |to| {
                assert_eq!(to, ([192, 168, 1, 254], 9).into());
                from.map(|ip| ip.parse().unwrap())
            })
        };
        assert!(taken(net, Some("100.64.0.1")));
        assert!(!taken(net, Some("192.168.1.2")));
        assert!(!taken(net, Some("192.168.1.3")), "two cards, one network");
        assert!(!taken(net, None), "no way at all");
        assert!(
            !taken("10.0.0.2/32", Some("100.64.0.1")),
            "nobody else there"
        );
    }

    #[test]
    fn a_slot_is_shown_beside_the_other_details() {
        assert_eq!(slot_in(&details("ab", Some(417), None)), Some(417));
        assert_eq!(rev_in(&details("ab", Some(417), None)), Some("ab"));
        assert_eq!(slot_in(&details("ab", None, None)), None);
        assert_eq!(slot_in("slot=x"), None);
    }

    #[tokio::test]
    async fn a_new_slot_watch_forgets_a_peer_that_left_before_its_first_read() {
        let builder = Endpoint::builder(iroh::endpoint::presets::Minimal);
        let builder = builder.relay_mode(iroh::RelayMode::Disabled);
        let endpoint = crate::lan::hold(builder, 0).unwrap().bind().await.unwrap();
        let nearby = Nearby::attach(&endpoint, false).unwrap();
        let gone = iroh::SecretKey::generate().public();
        let mut found = BTreeMap::from([(gone, (417, Link::new(gone.to_string(), Mode::Push)))]);
        // The second watch in find_slot never saw this peer, so it sends no expiry.
        let others = nearby.watch_slots(&mut found, None);
        let _ = n0_future::time::timeout(Duration::from_millis(50), others).await;
        assert!(!found.contains_key(&gone));
        endpoint.close().await;
    }

    #[tokio::test]
    async fn a_refresh_late_in_a_slot_search_does_not_end_it() {
        let builder = Endpoint::builder(iroh::endpoint::presets::Minimal);
        let builder = builder.relay_mode(iroh::RelayMode::Disabled);
        let endpoint = crate::lan::hold(builder, 0).unwrap().bind().await.unwrap();
        let nearby = Nearby::attach(&endpoint, false).unwrap();
        let id = iroh::SecretKey::generate().public();
        let mut data = EndpointData::default();
        data.set_user_data(Some("v=2 slot=417".parse().unwrap()));
        let seen = Some(EndpointInfo::from_parts(id, data));
        tokio::time::pause();
        let show = |peers| lock(&nearby.shared.now).mdns = MdnsAddressLookup::showing(peers);
        show(vec![seen.clone(), seen.clone()]);
        let refresh = async {
            tokio::time::sleep(OTHERS * 3 / 4).await;
            // Nobody is seen yet in what is left of the check for others.
            show(vec![None, seen.clone(), seen.clone()]);
            lock(&nearby.shared.now).round += 1;
        };
        let search = nearby.find_slot(417, Duration::from_secs(30));
        let (found, ()) = tokio::join!(search, refresh);
        assert_eq!(found.unwrap().peer, id.to_string());

        // The peer leaves during the check for others and returns after the deadline.
        show(vec![seen.clone(), None, seen.clone(), seen]);
        let search = nearby.find_slot(417, OTHERS / 2);
        let late_poll = async {
            tokio::time::sleep(OTHERS / 2).await;
            // Resume between timer ticks, when a zero timeout can let a ready peer through.
            tokio::time::advance(OTHERS + Duration::from_micros(500)).await;
        };
        let (late, ()) = tokio::join!(search, late_poll);
        assert!(matches!(late, Err(Error::Timeout)));
        endpoint.close().await;
    }

    #[test]
    fn a_port_for_tcp_is_read_with_the_addresses_of_the_record() {
        let id = iroh::SecretKey::generate().public();
        let seen = |text: &str| {
            let mut data = EndpointData::from(addr(id, &["192.0.2.7:4000"]));
            data.set_user_data(Some(text.parse().unwrap()));
            link(EndpointInfo::from_parts(id, data)).lan_tcp
        };
        let text = details("ab", Some(417), Some(4001));
        assert_eq!(text, "v=2 rev=ab slot=417 x-lan-tcp=4001");
        assert_eq!(slot_in(&text), Some(417));
        assert_eq!(seen(&text), ["192.0.2.7:4001".parse().unwrap()]);
        let file = "../../docs/protocol/fixtures/bindings-draft.json";
        let all = std::fs::read_to_string(file).unwrap();
        let all: serde_json::Value = serde_json::from_str(&all).unwrap();
        for case in all["user_data"].as_array().unwrap() {
            let port = tcp_in(case["text"].as_str().unwrap());
            assert_eq!(port.map(u64::from), case["port"].as_u64(), "{case}");
        }
    }

    #[tokio::test]
    async fn the_newest_text_stays_when_the_endpoint_publishes_too() {
        let builder = Endpoint::builder(iroh::endpoint::presets::Minimal);
        let builder = builder.relay_mode(iroh::RelayMode::Disabled);
        let endpoint = crate::lan::hold(builder, 0).unwrap().bind().await.unwrap();
        let options = NearbyOptions {
            advertise: true,
            service: Some(format!("t-{}", &endpoint.id().to_string()[..8])),
            user_data: None,
        };
        let nearby = Nearby::attach_with(&endpoint, options).unwrap();
        std::thread::scope(|threads| {
            nearby.shared.publish(|| {
                threads.spawn(|| nearby.set_user_data(Some("new".into())).unwrap());
                // Time for the newer one to go first, if it could.
                std::thread::sleep(Duration::from_millis(200));
                EndpointData::default()
            });
        });
        let said = nearby.shared.mdns().0.local_addrs.get().unwrap();
        assert_eq!(said.user_data().unwrap().as_ref(), "new");
        endpoint.close().await;
    }

    #[test]
    fn a_peer_here_is_dialled_here_and_not_over_its_vpn() {
        let id = iroh::SecretKey::generate().public();
        let lan = lan(&[("192.168.8.3/24", 0), ("fe80::3/64", 4)]);
        let dialled = |ips: &[&str]| {
            let addr = at(addr(id, ips), &lan);
            addr.ip_addrs().map(ToString::to_string).collect::<Vec<_>>()
        };
        let (tailscale, wireguard) = ("100.71.29.14:1", "10.8.0.2:1");
        let ula = "[fd7a:115c:a1e0::1]:1";
        let all = [tailscale, wireguard, ula, "192.168.8.2:1", "[fe80::2]:1"];
        assert_eq!(dialled(&all), ["192.168.8.2:1", "[fe80::2%4]:1"]);
        assert_eq!(dialled(&[tailscale]), [tailscale], "all it has");
    }

    #[test]
    fn a_peer_on_several_networks_is_one_peer() {
        let id = iroh::SecretKey::generate().public();
        let seen = |ips: &[&str]| {
            let mut data = EndpointData::from(addr(id, ips));
            data.set_user_data(Some("later=1 v=2 rev=0a1b2c3d".parse().unwrap()));
            let event = DiscoveryEvent::Discovered {
                endpoint_info: EndpointInfo::from_parts(id, data),
                last_updated: None,
            };
            match sighting(event) {
                Sighting::Seen { link, protocol: 2 } => link.peer,
                other => panic!("{other:?}"),
            }
        };
        let peers: BTreeSet<_> = [
            seen(&["192.168.8.2:1"]),
            seen(&["192.168.8.2:1", "[fd00:1::2]:1", "[fe80::2]:1"]),
            seen(&["100.71.29.14:1"]),
        ]
        .into();
        assert_eq!(peers, [id.to_string()].into());
    }

    #[test]
    fn what_everyone_reads_has_a_version_and_names_nobody() {
        let text = details(&new_rev(), None, None);
        let rev = text.strip_prefix("v=2 rev=").unwrap();
        assert!(rev.len() == 8 && rev.bytes().all(|b| b.is_ascii_hexdigit()));
        let version = |text: &str| protocol(Some(&text.parse().unwrap()));
        assert_eq!(version(&text), 2);
        assert_eq!(version("v=1 rev=x"), 1);
        assert_eq!(version("v=3 rev=x"), 3); // still dialled with version 2 (§10.2)
        assert_eq!(protocol(None), 1);
    }
}
