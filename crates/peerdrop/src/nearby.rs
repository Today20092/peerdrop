//! Finding peers on the local network (spec §4.2). What is advertised names
//! nobody: a name comes only from a `probe` the peer chooses to answer.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::address_lookup::{self, AddressLookup, EndpointData, UserData};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;

use crate::control::Error;
use crate::link::{Link, Mode};
use crate::private::Listed;
use crate::serve::is_private;
use crate::state::lock;
use crate::token::random;
use crate::wire::PROTOCOL;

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
/// addresses change, and knows nothing of the details.
#[derive(Debug)]
struct WithDetails {
    mdns: MdnsAddressLookup,
    details: Arc<Mutex<String>>,
}

impl AddressLookup for WithDetails {
    fn publish(&self, data: &EndpointData) {
        let mut data = data.clone();
        data.set_user_data(UserData::try_from(lock(&self.details).clone()).ok());
        self.mdns.publish(&data);
    }

    fn resolve(
        &self,
        id: EndpointId,
    ) -> Option<BoxStream<Result<address_lookup::Item, address_lookup::Error>>> {
        self.mdns.resolve(id)
    }
}

#[derive(Debug, Clone)]
pub enum Sighting {
    /// A peer is here, or its addresses or details changed.
    Seen(Link),
    /// The id of a peer that left.
    Gone(String),
}

impl Nearby {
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

    fn published(&self) -> WithDetails {
        WithDetails {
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
                _ => {}
            }
        }
    }

    /// Who is here now, and who comes and goes.
    pub async fn watch(&self) -> BoxStream<Sighting> {
        let events = self.mdns.subscribe().await;
        Box::pin(events.filter_map(|event| match event {
            DiscoveryEvent::Discovered { endpoint_info, .. } => {
                Some(Sighting::Seen(link(endpoint_info.into_endpoint_addr())))
            }
            DiscoveryEvent::Expired { endpoint_id } => {
                Some(Sighting::Gone(endpoint_id.to_string()))
            }
            _ => None,
        }))
    }
}

fn link(addr: EndpointAddr) -> Link {
    let addr = on_this_network(addr);
    Link {
        peer: addr.id.to_string(),
        mode: Mode::Push,
        relays: addr.relay_urls().map(ToString::to_string).collect(),
        addrs: addr.ip_addrs().copied().collect(),
        hosts: Vec::new(),
        token: None,
    }
}

/// `addr` as a peer found by mDNS should be dialled: at its local addresses
/// only, if it has any. A VPN's may answer first, and the peer then takes this
/// one for a stranger from the internet (§3.5).
#[must_use]
pub fn on_this_network(mut addr: EndpointAddr) -> EndpointAddr {
    if addr.addrs.iter().any(is_private) {
        addr.addrs.retain(is_private);
    }
    addr
}

/// The TXT text of §4.2: the protocol version, a word that changes with this
/// peer's name or features, and where there is one, the slot of a code.
fn details(slot: Option<u16>) -> String {
    let rev = data_encoding::HEXLOWER.encode(&random::<4>());
    let slot = slot.map(|slot| format!(" slot={slot}"));
    format!("v={PROTOCOL} rev={rev}{}", slot.unwrap_or_default())
}

fn slot_in(details: &str) -> Option<u16> {
    let mut parts = details.split(' ');
    parts.find_map(|part| part.strip_prefix("slot=")?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_shown_beside_the_other_details() {
        assert_eq!(slot_in(&details(Some(417))), Some(417));
        assert_eq!(slot_in(&details(None)), None);
        assert_eq!(slot_in("slot=x"), None);
    }

    #[test]
    fn a_peer_here_is_dialled_here_and_not_over_its_vpn() {
        let id = iroh::SecretKey::generate().public();
        let dialled = |ips: &[&str]| {
            let mut addr = EndpointAddr::new(id);
            for ip in ips {
                addr = addr.with_ip_addr(ip.parse().unwrap());
            }
            let addr = on_this_network(addr);
            addr.ip_addrs().map(ToString::to_string).collect::<Vec<_>>()
        };
        let vpn = "100.71.29.14:1";
        assert_eq!(dialled(&[vpn, "192.168.8.2:1"]), ["192.168.8.2:1"]);
        assert_eq!(dialled(&[vpn]), [vpn], "all it has");
    }
}
