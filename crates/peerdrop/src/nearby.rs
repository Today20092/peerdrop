//! Finding peers on the local network (v2 §10.2, spec §4.2). What is advertised names
//! nobody: a name comes only from a `probe` the peer chooses to answer.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::mdns::{DiscoveryEvent, MdnsAddressLookup};
use iroh::address_lookup::{
    AddressLookup, EndpointData, EndpointInfo, Error as LookupError, Item, UserData,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;
use socket2::{Domain, Socket, Type};
use tokio::net::TcpStream;

use crate::control::Error;
use crate::lan::Lan;
use crate::link::{Link, Mode};
use crate::private::Listed;
use crate::state::lock;
use crate::token::random;
use crate::v2;

/// `_peerdrop._udp.local.`
pub const SERVICE: &str = "peerdrop";
/// How long to look for a second peer in the same slot.
const OTHERS: Duration = Duration::from_secs(2);

/// mDNS on an endpoint, while it lives.
#[derive(Debug)]
pub struct Nearby {
    mdns: MdnsAddressLookup,
    endpoint: Endpoint,
    /// The TXT text, for as long as the endpoint publishes.
    details: Arc<Mutex<String>>,
}

/// mDNS as the endpoint sees it. The endpoint publishes again whenever its
/// addresses change, and knows nothing of the details. A peer whose link has no
/// address is dialled as one that was seen.
#[derive(Debug)]
struct OnThisNetwork {
    mdns: MdnsAddressLookup,
    details: Arc<Mutex<String>>,
}

impl AddressLookup for OnThisNetwork {
    fn publish(&self, data: &EndpointData) {
        let mut data = data.clone();
        data.set_user_data(UserData::try_from(lock(&self.details).clone()).ok());
        self.mdns.publish(&data);
    }

    fn resolve(&self, id: EndpointId) -> Option<BoxStream<Result<Item, LookupError>>> {
        let found = self.mdns.resolve(id)?;
        Some(Box::pin(found.map(|item| {
            item.map(|item| {
                let (from, at) = (item.provenance(), item.last_updated());
                let addr = on_this_network(item.into_endpoint_addr());
                Item::new(EndpointInfo::from(addr), from, at)
            })
        })))
    }
}

#[derive(Debug, Clone)]
pub enum Sighting {
    /// A peer is here, or its addresses or details changed. It stays one peer,
    /// `link.peer`, on however many networks it shows itself.
    Seen {
        link: Link,
        /// The newest version of PeerDrop that it speaks.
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
    /// the result while it should; one per endpoint.
    pub fn attach(endpoint: &Endpoint, advertise: bool) -> Result<Self, Error> {
        Self::start(endpoint, advertise, None)
    }

    pub(crate) fn start(
        endpoint: &Endpoint,
        advertise: bool,
        relays: Option<Arc<[RelayUrl]>>,
    ) -> Result<Self, Error> {
        let mdns = MdnsAddressLookup::builder()
            .service_name(SERVICE)
            .advertise(advertise)
            .build(endpoint.id())
            .map_err(Error::connection)?;
        let details = Arc::new(Mutex::new(details(None)));
        let nearby = Self {
            mdns,
            endpoint: endpoint.clone(),
            details,
        };
        let services = endpoint.address_lookup().map_err(Error::connection)?;
        match relays {
            // Anyone on the network can name a relay.
            Some(relays) => services.add(Listed {
                lookup: nearby.published(),
                relays,
            }),
            None => services.add(nearby.published()),
        }
        nearby.publish();
        Ok(nearby)
    }

    fn published(&self) -> OnThisNetwork {
        OnThisNetwork {
            mdns: self.mdns.clone(),
            details: self.details.clone(),
        }
    }

    fn publish(&self) {
        let addrs = self.endpoint.addr().addrs;
        self.published()
            .publish(&EndpointData::new(addrs.into_iter().collect()));
    }

    /// Shows everyone here that this peer has a code in `slot`, or no longer
    /// has one (v2 §11.2).
    pub fn show_slot(&self, slot: Option<u16>) {
        *lock(&self.details) = details(slot);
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
        let mut found = BTreeMap::new();
        let first = self.watch_slots(&mut found, Some(slot));
        n0_future::time::timeout(within, first)
            .await
            .map_err(|_| Error::Timeout)?;
        let others = self.watch_slots(&mut found, None);
        let _ = n0_future::time::timeout(OTHERS, others).await;
        found.retain(|_, (shown, _)| *shown == slot);
        match (found.pop_first(), found.is_empty()) {
            (Some((_, (_, link))), true) => Ok(link),
            (None, _) => Err(Error::Timeout),
            _ => {
                let two = "two devices show a code with this number; make a new code";
                Err(Error::Invalid(two.into()))
            }
        }
    }

    /// Keeps `found` up to date, until a peer shows `wanted`.
    async fn watch_slots(
        &self,
        found: &mut BTreeMap<EndpointId, (u16, Link)>,
        wanted: Option<u16>,
    ) {
        let mut events = self.mdns.subscribe().await;
        while let Some(event) = events.next().await {
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => {
                    let details = endpoint_info.data.user_data().map(ToString::to_string);
                    let slot = details.as_deref().and_then(slot_in);
                    let id = endpoint_info.endpoint_id;
                    let Some(slot) = slot.filter(|_| id != self.endpoint.id()) else {
                        found.remove(&id);
                        continue;
                    };
                    found.insert(id, (slot, link(endpoint_info.into_endpoint_addr())));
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

    /// Who is here now, and who comes and goes.
    pub async fn watch(&self) -> BoxStream<Sighting> {
        let events = self.mdns.subscribe().await;
        Box::pin(events.map(sighting))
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

/// The address that the system would connect to `addr` from. Nothing is sent.
fn usual(addr: SocketAddr) -> std::io::Result<IpAddr> {
    let any: IpAddr = match addr {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = std::net::UdpSocket::bind((any, 0))?;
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

fn sighting(event: DiscoveryEvent) -> Sighting {
    match event {
        DiscoveryEvent::Discovered { endpoint_info, .. } => Sighting::Seen {
            protocol: protocol(endpoint_info.data.user_data()),
            link: link(endpoint_info.into_endpoint_addr()),
        },
        DiscoveryEvent::Expired { endpoint_id } => Sighting::Gone(endpoint_id.to_string()),
    }
}

fn link(addr: EndpointAddr) -> Link {
    let addr = on_this_network(addr);
    Link {
        relays: addr.relay_urls().map(ToString::to_string).collect(),
        addrs: addr.ip_addrs().copied().collect(),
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
/// name or features, and where there is one, the slot of a code. Everyone on
/// the network reads it, so it names nobody.
fn details(slot: Option<u16>) -> String {
    let rev = data_encoding::HEXLOWER.encode(&random::<4>());
    let slot = slot.map(|slot| format!(" slot={slot}"));
    format!("v={} rev={rev}{}", v2::PROTOCOL, slot.unwrap_or_default())
}

/// Version 1 for a text that does not say: every later peer has to.
fn protocol(details: Option<&UserData>) -> u32 {
    let mut parts = details.map_or("", |d| d.as_ref()).split(' ');
    let version = parts.find_map(|part| part.strip_prefix("v="));
    version.and_then(|v| v.parse().ok()).unwrap_or(1)
}

fn slot_in(details: &str) -> Option<u16> {
    let mut parts = details.split(' ');
    parts.find_map(|part| part.strip_prefix("slot=")?.parse().ok())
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
    fn a_slot_is_shown_beside_the_other_details() {
        assert_eq!(slot_in(&details(Some(417))), Some(417));
        assert_eq!(slot_in(&details(None)), None);
        assert_eq!(slot_in("slot=x"), None);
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
        let text = details(None);
        let rev = text.strip_prefix("v=2 rev=").unwrap();
        assert!(rev.len() == 8 && rev.bytes().all(|b| b.is_ascii_hexdigit()));
        let version = |text: &str| protocol(Some(&text.parse().unwrap()));
        assert_eq!(version(&text), 2);
        assert_eq!(version("v=1 rev=x"), 1);
        assert_eq!(protocol(None), 1);
    }
}
