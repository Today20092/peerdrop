//! Ports, and announcements by UDP broadcast.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use tokio::net::{TcpListener, UdpSocket};

use crate::{KdeConnect, PORTS};

/// Whether `ip` is on a network of this device's kind.
pub(crate) fn is_local(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

pub(crate) async fn listen(local: &KdeConnect) -> std::io::Result<TcpListener> {
    if let Some(addr) = local.net.listen {
        return TcpListener::bind(addr).await;
    }
    let mut last = std::io::ErrorKind::AddrInUse.into();
    for port in PORTS {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// A port for one file, at the address of this device that the other one knows.
pub(crate) async fn payload(local: &KdeConnect, at: IpAddr) -> std::io::Result<TcpListener> {
    let mut last = std::io::ErrorKind::AddrInUse.into();
    for port in local.net.payload.clone() {
        match TcpListener::bind((at, port)).await {
            Ok(listener) => return Ok(listener),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Shares the port with a KDE Connect app on the same computer.
pub(crate) fn hear(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    socket.bind(&addr.into())?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// The address that all of a network hear.
fn broadcast((ip, prefix): (Ipv4Addr, u8)) -> Option<Ipv4Addr> {
    let hosts = u32::MAX.checked_shr(prefix.into()).unwrap_or(0);
    (is_local(ip) && hosts > 1).then(|| Ipv4Addr::from(u32::from(ip) | hosts))
}

/// Sends to each network from the address there, and to each called device. What
/// fails is left out: the next announcement tries again.
pub(crate) async fn announce(
    networks: Vec<(Ipv4Addr, u8)>,
    called: Vec<Ipv4Addr>,
    port: u16,
    message: String,
) {
    let all = networks.into_iter();
    let all = all.filter_map(|network| Some((network.0, broadcast(network)?)));
    let alone = called.into_iter().map(|ip| (Ipv4Addr::UNSPECIFIED, ip));
    for (from, to) in all.chain(alone) {
        if let Ok(socket) = UdpSocket::bind((from, 0)).await
            && socket.set_broadcast(true).is_ok()
        {
            let _ = socket.send_to(message.as_bytes(), (to, port)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_private_network_hears_a_broadcast() {
        let of = |ip: [u8; 4], prefix| broadcast((ip.into(), prefix)).map(|ip| ip.octets());
        assert_eq!(of([192, 168, 1, 20], 24), Some([192, 168, 1, 255]));
        assert_eq!(of([10, 1, 2, 3], 8), Some([10, 255, 255, 255]));
        assert_eq!(of([192, 168, 1, 20], 31), None);
        assert_eq!(of([192, 168, 1, 20], 32), None);
        assert_eq!(of([100, 64, 0, 1], 10), None, "a VPN");
        assert_eq!(of([8, 8, 8, 8], 24), None);
    }
}
