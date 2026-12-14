//! Finding peers on the local network (v2 §10.2, spec §4.2). What is advertised names
//! nobody: a name comes only from a `probe` the peer chooses to answer.

use std::collections::BTreeSet;

use iroh::address_lookup::{
    AddressLookup, EndpointData, EndpointInfo, Error as LookupError, Item, UserData,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, TransportAddr};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;

use crate::control::Error;
use crate::lan::Lan;
use crate::link::{Link, Mode};
use crate::token::random;
use crate::v2;

/// `_peerdrop._udp.local.`
pub const SERVICE: &str = "peerdrop";

/// mDNS on an endpoint, while it lives.
#[derive(Debug)]
pub struct Nearby {
    mdns: MdnsAddressLookup,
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
    pub(crate) fn start(endpoint: &Endpoint, advertise: bool) -> Result<Self, Error> {
        let mdns = MdnsAddressLookup::builder()
            .service_name(SERVICE)
            .advertise(advertise)
            .build(endpoint.id())
            .map_err(Error::connection)?;
        endpoint
            .address_lookup()
            .map_err(Error::connection)?
            .add(OnThisNetwork(mdns.clone()));
        if advertise {
            let mut data = EndpointData::new(endpoint.addr().addrs.into_iter().collect());
            data.set_user_data(UserData::try_from(details()).ok());
            mdns.publish(&data);
        }
        Ok(Self { mdns })
    }

    /// Who is here now, and who comes and goes.
    pub async fn watch(&self) -> BoxStream<Sighting> {
        let events = self.mdns.subscribe().await;
        Box::pin(events.filter_map(sighting))
    }
}

fn sighting(event: DiscoveryEvent) -> Option<Sighting> {
    match event {
        DiscoveryEvent::Discovered { endpoint_info, .. } => {
            let protocol = protocol(endpoint_info.data.user_data());
            let addr = on_this_network(endpoint_info.into_endpoint_addr());
            let link = Link {
                peer: addr.id.to_string(),
                mode: Mode::Push,
                relays: addr.relay_urls().map(ToString::to_string).collect(),
                addrs: addr.ip_addrs().copied().collect(),
                hosts: Vec::new(),
                token: None,
            };
            Some(Sighting::Seen { link, protocol })
        }
        DiscoveryEvent::Expired { endpoint_id } => Some(Sighting::Gone(endpoint_id.to_string())),
        _ => None,
    }
}

/// mDNS for a peer whose link has no address: it is dialled as one that was
/// seen.
#[derive(Debug)]
struct OnThisNetwork(MdnsAddressLookup);

impl AddressLookup for OnThisNetwork {
    fn publish(&self, data: &EndpointData) {
        self.0.publish(data);
    }

    fn resolve(&self, id: EndpointId) -> Option<BoxStream<Result<Item, LookupError>>> {
        let found = self.0.resolve(id)?;
        Some(Box::pin(found.map(|item| {
            item.map(|item| {
                let (from, at) = (item.provenance(), item.last_updated());
                let addr = on_this_network(item.into_endpoint_addr());
                Item::new(EndpointInfo::from(addr), from, at)
            })
        })))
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

/// The TXT text: the newest major version, and a word that changes with this
/// peer's name or features. Everyone on the network reads it, so it names
/// nobody.
fn details() -> String {
    let rev = data_encoding::HEXLOWER.encode(&random::<4>());
    format!("v={} rev={rev}", v2::PROTOCOL)
}

/// Version 1 for a text that does not say: every later peer has to.
fn protocol(details: Option<&UserData>) -> u32 {
    let mut parts = details.map_or("", |d| d.as_ref()).split(' ');
    let version = parts.find_map(|part| part.strip_prefix("v="));
    version.and_then(|v| v.parse().ok()).unwrap_or(1)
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
                Some(Sighting::Seen { link, protocol: 2 }) => link.peer,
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
        let text = details();
        let rev = text.strip_prefix("v=2 rev=").unwrap();
        assert!(rev.len() == 8 && rev.bytes().all(|b| b.is_ascii_hexdigit()));
        let version = |text: &str| protocol(Some(&text.parse().unwrap()));
        assert_eq!(version(&text), 2);
        assert_eq!(version("v=1 rev=x"), 1);
        assert_eq!(protocol(None), 1);
    }
}
