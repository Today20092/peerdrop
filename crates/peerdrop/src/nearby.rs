//! Finding peers on the local network (spec §4.2). What is advertised names
//! nobody: a name comes only from a `probe` the peer chooses to answer.

use std::sync::Arc;

use iroh::address_lookup::{AddressLookup, EndpointData, UserData};
use iroh::{Endpoint, EndpointAddr, RelayUrl};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;

use crate::control::Error;
use crate::link::{Link, Mode};
use crate::private::Listed;
use crate::serve::is_private;
use crate::token::random;
use crate::wire::PROTOCOL;

/// `_peerdrop._udp.local.`
pub const SERVICE: &str = "peerdrop";

/// mDNS on an endpoint, while it lives.
#[derive(Debug)]
pub struct Nearby {
    mdns: MdnsAddressLookup,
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
        let services = endpoint.address_lookup().map_err(Error::connection)?;
        match relays {
            // Anyone on the network can name a relay.
            Some(relays) => services.add(Listed {
                lookup: mdns.clone(),
                relays,
            }),
            None => services.add(mdns.clone()),
        }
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
        Box::pin(events.filter_map(|event| match event {
            DiscoveryEvent::Discovered { endpoint_info, .. } => {
                let addr = on_this_network(endpoint_info.into_endpoint_addr());
                Some(Sighting::Seen(Link {
                    peer: addr.id.to_string(),
                    mode: Mode::Push,
                    relays: addr.relay_urls().map(ToString::to_string).collect(),
                    addrs: addr.ip_addrs().copied().collect(),
                    hosts: Vec::new(),
                    token: None,
                }))
            }
            DiscoveryEvent::Expired { endpoint_id } => {
                Some(Sighting::Gone(endpoint_id.to_string()))
            }
            _ => None,
        }))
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

/// The TXT text of §4.2: the protocol version, and a word that changes with
/// this peer's name or features.
fn details() -> String {
    let rev = data_encoding::HEXLOWER.encode(&random::<4>());
    format!("v={PROTOCOL} rev={rev}")
}

#[cfg(test)]
mod tests {
    use super::*;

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
