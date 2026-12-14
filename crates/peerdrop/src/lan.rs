//! Which networks this device is attached to (v2 §9.1).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use iroh::TransportAddr;
use netdev::Interface;
use netdev::interface::types::InterfaceType;
use netdev::ipnet::IpNet;

/// The local networks at one moment.
///
/// shortcut: a VPN that looks like a network card to the system, such as a TAP
/// device or ZeroTier, counts as local; let its owner name it if that matters.
#[derive(Debug)]
pub(crate) struct Lan(Vec<IpNet>);

impl Lan {
    pub(crate) fn now() -> Self {
        let interfaces = netdev::get_interfaces();
        let attached = interfaces.iter().filter(|i| i.is_up() && !is_tunnel(i));
        let networks = attached.flat_map(Interface::ip_addrs_with_prefix);
        Self(networks.filter(is_local_network).collect())
    }

    /// This device's own address on each of them, with its prefix.
    pub(crate) fn networks(&self) -> impl Iterator<Item = IpNet> {
        self.0.iter().copied()
    }

    pub(crate) fn holds(&self, addr: &SocketAddr) -> bool {
        let ip = addr.ip().to_canonical();
        is_private(ip) && (ip.is_loopback() || self.0.iter().any(|net| net.contains(&ip)))
    }

    /// Whether a path to `addr` stays on them. A relay never does.
    pub(crate) fn reaches(&self, addr: &TransportAddr) -> bool {
        matches!(addr, TransportAddr::Ip(addr) if self.holds(addr))
    }
}

/// Whether `ip` is a private, link-local or loopback one. Those of Tailscale
/// are not, also where they look like any other private IPv6 address.
pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => {
            let tailscale = matches!(ip.segments(), [0xfd7a, 0x115c, 0xa1e0, ..]);
            let local =
                ip.is_loopback() || ip.is_unique_local() || Ipv6Addr::is_unicast_link_local(&ip);
            local && !tailscale
        }
    }
}

/// A network with a public address in it would let one out.
fn is_local_network(net: &IpNet) -> bool {
    is_private(net.network()) && is_private(net.broadcast())
}

/// Windows calls what WireGuard and Tailscale make a "proprietary virtual" one.
fn is_tunnel(interface: &Interface) -> bool {
    use InterfaceType::{Ppp, ProprietaryVirtual, Slip, Tunnel};
    let kind = interface.if_type;
    interface.is_point_to_point() || matches!(kind, Ppp | ProprietaryVirtual | Slip | Tunnel)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn local_is_private_and_on_a_network_of_this_device() {
        let lan = Lan(vec![
            "192.168.8.2/24".parse().unwrap(),
            "fd00:1::2/64".parse().unwrap(),
        ]);
        let holds = |addr: &str| lan.holds(&addr.parse().unwrap());
        assert!(holds("192.168.8.9:1"));
        assert!(holds("[::ffff:192.168.8.9]:1"));
        assert!(holds("[fd00:1::9]:1"));
        assert!(holds("127.0.0.1:1"));
        assert!(!holds("192.168.9.9:1"), "behind a router or a VPN");
        assert!(!holds("[fd00:2::9]:1"));
        assert!(!holds("192.0.2.7:1"));
        assert!(!holds("100.64.0.1:1"));
    }

    #[test]
    fn a_vpn_is_not_local() {
        let private = |ip: &str| is_private(ip.parse().unwrap());
        assert!(!private("100.71.29.14"));
        assert!(!private("fd7a:115c:a1e0::f101:1d88"));
        assert!(private("fd7a:115c:a1e1::1"));
        let mut tunnel = Interface::dummy();
        assert!(!is_tunnel(&tunnel));
        tunnel.if_type = InterfaceType::ProprietaryVirtual;
        assert!(is_tunnel(&tunnel));
    }

    #[test]
    fn a_network_that_reaches_past_the_private_ones_is_not_local() {
        let local = |net: &str| is_local_network(&net.parse().unwrap());
        assert!(local("10.1.2.3/8"));
        assert!(!local("10.1.2.3/7"));
        assert!(!local("192.168.8.2/0"));
    }
}
