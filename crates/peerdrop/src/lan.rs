//! Which networks this device is attached to (v2 §9.1).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use iroh::endpoint::{Builder, PortmapperConfig};
use netdev::Interface;
use netdev::interface::types::InterfaceType;
use netdev::ipnet::IpNet;

use crate::control::Error;

/// How long an answer of the system stands in for a new one: no longer than
/// between two looks of a transfer that may not leave its networks (§5.1), or
/// it would learn late that one is gone.
const FRESH: std::time::Duration = crate::v2::route::LOOK;

#[cfg(debug_assertions)]
static LOOPBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep every test node in this process on loopback without changing the
/// environment while other threads may read it.
#[cfg(debug_assertions)]
pub fn force_loopback() {
    LOOPBACK.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether nothing of this process may listen where another device can reach it.
/// A test asks for that with `PEERDROP_TEST_LOOPBACK`, which only debug builds
/// know. Every new socket has to go by this, [`held`] or [`hold`].
pub(crate) fn loopback_only() -> bool {
    #[cfg(debug_assertions)]
    return LOOPBACK.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os("PEERDROP_TEST_LOOPBACK").is_some();
    #[cfg(not(debug_assertions))]
    false
}

/// Where to bind for `addr`. Under [`loopback_only`], "all addresses" become
/// loopback, and any other address is refused.
pub(crate) fn held(addr: SocketAddr) -> std::io::Result<SocketAddr> {
    let ip = addr.ip().to_canonical();
    if !loopback_only() || ip.is_loopback() {
        return Ok(addr);
    }
    if ip.is_unspecified() {
        return Ok((Ipv4Addr::LOCALHOST, addr.port()).into());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "PEERDROP_TEST_LOOPBACK is set, so nothing may listen on another address than loopback",
    ))
}

/// Keeps an endpoint to loopback under [`loopback_only`], also if `builder`
/// chose other addresses before. With the value `relays` it gets no IP socket
/// at all: a relay is the only way.
pub(crate) fn hold(builder: Builder, port: u16) -> Result<Builder, Error> {
    if !loopback_only() {
        return Ok(builder);
    }
    let builder = builder
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports();
    if std::env::var_os("PEERDROP_TEST_LOOPBACK").is_some_and(|how| how == "relays") {
        return Ok(builder);
    }
    builder
        .bind_addr((Ipv4Addr::LOCALHOST, port))
        .map_err(Error::connection)
}

/// The local networks at one moment, each with its interface index (the
/// scope id for a link-local IPv6 address), or 0 if unknown.
///
/// shortcut: a VPN that looks like a network card to the system, such as a TAP
/// device or ZeroTier, counts as local; let its owner name it if that matters.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Lan(Vec<(IpNet, u32)>);

impl Lan {
    pub(crate) fn now() -> Self {
        // Only debug builds listen: a file with one network on each line lets a
        // test change the networks of one process, and not those of the computer.
        #[cfg(debug_assertions)]
        if let Some(file) = std::env::var_os("PEERDROP_TEST_NETWORKS") {
            let text = std::fs::read_to_string(file).expect("PEERDROP_TEST_NETWORKS is a file");
            let networks = text.lines().map(|net| (net.parse().expect("a network"), 0));
            return Self(networks.collect());
        }
        // Asking the system reads a file or more for each network card, some
        // milliseconds in all, and each path of each transfer asks (§9.1).
        static LAST: std::sync::Mutex<Option<(std::time::Instant, Lan)>> =
            std::sync::Mutex::new(None);
        let mut last = LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, lan)) = &*last
            && at.elapsed() < FRESH
        {
            return lan.clone();
        }
        let lan = Self::asked();
        *last = Some((std::time::Instant::now(), lan.clone()));
        lan
    }

    fn asked() -> Self {
        let interfaces = netdev::get_interfaces();
        let attached = interfaces.iter().filter(|i| i.is_up() && !is_tunnel(i));
        let networks = attached.flat_map(|i| {
            let v4 = i.ipv4.iter().map(move |net| (IpNet::V4(*net), i.index));
            let scopes = i.ipv6_scope_ids.iter().copied();
            let v6 = i.ipv6.iter().zip(scopes).map(move |(net, scope)| {
                let index = if net.addr().is_unicast_link_local() {
                    scope
                } else {
                    i.index
                };
                (IpNet::V6(*net), index)
            });
            v4.chain(v6)
        });
        Self(networks.filter(|(net, _)| is_local_network(net)).collect())
    }

    /// This device's own address on each of them, with its prefix.
    pub(crate) fn networks(&self) -> impl Iterator<Item = IpNet> {
        self.0.iter().map(|(net, _)| *net)
    }

    #[cfg(feature = "lan-tcp")]
    pub(crate) fn interfaces(&self) -> impl Iterator<Item = (IpAddr, u32)> {
        self.0.iter().map(|(net, index)| (net.addr(), *index))
    }

    /// Those that a socket can be on, in an order that does not change.
    ///
    /// shortcut: IPv6 addresses that are only link-local are left out, as a
    /// link can't say on which network they are.
    pub(crate) fn bindable(mut self) -> Self {
        let link_local = |ip| matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local());
        self.0.retain(|(net, _)| !link_local(net.addr()));
        // UDP binds an address and prefix. Only the TCP listener follows
        // a card changing index while it keeps the same address.
        for (_, index) in &mut self.0 {
            *index = 0;
        }
        self.0.sort_unstable();
        self.0.dedup();
        self
    }

    /// This device's own address on the network that holds `addr`. Of two, the
    /// narrower one, and of two as narrow, such as cable and Wi-Fi at home, the
    /// one that the system would use.
    pub(crate) fn towards(&self, addr: &SocketAddr, usual: Option<IpAddr>) -> Option<IpAddr> {
        let own = self.0.iter().filter(|on| Self(vec![**on]).holds(addr));
        let own = own.max_by_key(|(net, _)| (net.prefix_len(), Some(net.addr()) == usual));
        own.map(|(net, _)| net.addr())
    }

    pub(crate) fn holds(&self, addr: &SocketAddr) -> bool {
        let ip = addr.ip().to_canonical();
        // Every network has the same link-local addresses, a VPN's too.
        let scope = match addr {
            SocketAddr::V6(addr) if addr.ip().is_unicast_link_local() => addr.scope_id(),
            _ => 0,
        };
        let on = |(net, here): &(IpNet, u32)| net.contains(&ip) && (scope == 0 || scope == *here);
        is_private(ip) && self.0.iter().any(on)
    }

    /// What to dial for `addr`. A link-local IPv6 address from a link or from
    /// mDNS does not say on which network it is, so it is tried on each.
    pub(crate) fn dialled(&self, addr: SocketAddr) -> Vec<SocketAddr> {
        match addr {
            SocketAddr::V6(v6) if v6.ip().is_unicast_link_local() && v6.scope_id() == 0 => {
                let on = self.0.iter().filter(|(net, _)| net.contains(&addr.ip()));
                on.map(|(_, scope)| SocketAddrV6::new(*v6.ip(), v6.port(), 0, *scope).into())
                    .collect()
            }
            _ => vec![addr],
        }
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
pub(crate) fn lan(networks: &[(&str, u32)]) -> Lan {
    let networks = networks.iter();
    Lan(networks
        .map(|(net, scope)| (net.parse().unwrap(), *scope))
        .collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn changing_card_indices_does_not_change_the_udp_bindings() {
        let net = "192.168.8.2/24";
        let previous = lan(&[(net, 2), ("fd00::2/64", 3)]);
        let now = lan(&[(net, 4), (net, 5), ("fd00::2/64", 6)]);
        assert_eq!(previous.bindable(), now.bindable());
    }

    #[test]
    fn local_is_private_and_on_a_network_of_this_device() {
        let lan = lan(&[
            ("127.0.0.1/8", 0),
            ("192.168.8.2/24", 0),
            ("fd00:1::2/64", 4),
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
    fn an_address_is_dialled_from_the_narrowest_network_that_holds_it() {
        let lan = lan(&[("10.0.0.2/8", 0), ("10.1.1.2/24", 0), ("fe80::2/64", 4)]);
        let from = |addr: &str| {
            let own = lan.towards(&addr.parse().unwrap(), None);
            own.map(|ip| ip.to_string())
        };
        assert_eq!(from("10.1.1.9:1").as_deref(), Some("10.1.1.2"));
        assert_eq!(from("10.1.2.9:1").as_deref(), Some("10.0.0.2"));
        assert_eq!(from("[fe80::9%4]:1").as_deref(), Some("fe80::2"));
        assert_eq!(from("[fe80::9%5]:1"), None);
        assert_eq!(from("192.168.8.9:1"), None);
    }

    #[test]
    fn of_two_ways_to_one_network_the_system_chooses() {
        let lan = lan(&[("192.168.1.2/24", 0), ("192.168.1.3/24", 0)]);
        let addr = "192.168.1.9:1".parse().unwrap();
        for own in ["192.168.1.2", "192.168.1.3"] {
            let own = own.parse().ok();
            assert_eq!(lan.towards(&addr, own), own);
        }
        // A VPN's address is not one of them.
        let vpn = lan.towards(&addr, "100.64.0.1".parse().ok());
        assert!(vpn.is_some_and(|ip| lan.networks().any(|net| net.addr() == ip)));
    }

    #[test]
    fn a_link_local_address_is_of_one_network() {
        let lan = lan(&[("fe80::2/64", 4), ("fe80::2/64", 7)]);
        let holds = |addr: &str| lan.holds(&addr.parse().unwrap());
        assert!(holds("[fe80::9%4]:1") && holds("[fe80::9%7]:1"));
        assert!(!holds("[fe80::9%5]:1"), "on a VPN");
        let dialled = |addr: &str| {
            let all = lan.dialled(addr.parse().unwrap()).into_iter();
            all.map(|addr| addr.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(dialled("[fe80::9]:1"), ["[fe80::9%4]:1", "[fe80::9%7]:1"]);
        assert_eq!(dialled("[fe80::9%5]:1"), ["[fe80::9%5]:1"]);
        assert_eq!(dialled("[fd00:2::9]:1"), ["[fd00:2::9]:1"]);
        assert_eq!(dialled("192.168.8.9:1"), ["192.168.8.9:1"]);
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
