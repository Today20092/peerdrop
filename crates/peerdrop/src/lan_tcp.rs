//! TLS 1.3 over TCP between two devices on one local network, without an iroh
//! endpoint (`docs/protocol/extensions/lan-bindings.md`). An experiment, for a
//! network that blocks UDP.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use std::task::Poll;
use std::time::Duration;

use iroh::{EndpointId, SecretKey};
use rustls::pki_types::{CertificateDer, ServerName};
use socket2::{Domain, Socket, Type};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::connection::Connection;
use crate::control::Error;
use crate::lan::Lan as Networks;
use crate::lan_quic::{HANDSHAKE, name_of, peer_id, race, route, tls};
use crate::mux::Mux;
use crate::serve::{Handshakes, Host, Server, came_from};
use crate::state::lock;
use crate::v2;
use crate::v2::route::Ours;
use crate::wire::Profile;

/// A peer that listens and dials on the local network over TCP, without iroh,
/// relays or lookup services. It keeps to `local_only`.
///
/// An experiment without an outside review. Only peers with this binding can
/// answer it. Where UDP works, prefer [`LanQuic`](crate::lan_quic::LanQuic): a
/// lost packet there holds back only its own stream.
#[derive(Debug, Clone)]
pub struct LanTcp {
    listeners: Arc<Mutex<Listeners>>,
    server: Arc<rustls::ServerConfig>,
    client: Arc<rustls::ClientConfig>,
    id: EndpointId,
    /// Whether it is over. Each connection holds a receiver until it is gone.
    closed: watch::Sender<bool>,
}

/// Where a [`LanTcp`] listens, without keeping its sockets open.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listening(Weak<Mutex<Listeners>>);

impl Listening {
    /// `None` if there is no listener.
    pub(crate) fn addrs(&self) -> Option<Vec<SocketAddr>> {
        let listeners = self.0.upgrade()?;
        Some(lock(&listeners).reachable())
    }
}

impl LanTcp {
    /// Listens on `addr`, an address of this device on the local network. Port
    /// 0 takes any. `key` is this peer's identity, as in
    /// [`NodeOptions::key`](crate::NodeOptions).
    pub fn bind(key: &[u8; 32], addr: SocketAddr) -> Result<Self, Error> {
        if !Networks::now().holds(&addr) {
            return Err(Error::NoRoute("this is no address of a local network"));
        }
        Self::listen(key, addr)
    }

    /// [`bind`](Self::bind), also on all networks of this device.
    pub(crate) fn listen(key: &[u8; 32], addr: SocketAddr) -> Result<Self, Error> {
        let addr = crate::lan::held(addr).map_err(Error::connection)?;
        // A per-card bind can succeed over a wildcard server. Check without listening.
        #[cfg(any(windows, target_os = "macos"))]
        if addr.ip().is_unspecified() && addr.port() != 0 {
            listener_socket(addr)
                .and_then(|socket| socket.bind(&addr.into()))
                .map_err(Error::connection)?;
            // Winsock permits an IPv4 bind over a dual-stack server that answers IPv4.
            #[cfg(windows)]
            if let Ok(dual) = Socket::new(Domain::IPV6, Type::STREAM, None)
                && dual.set_only_v6(false).is_ok()
                && let Err(error) = dual.bind(&SocketAddr::from(([0; 8], addr.port())).into())
                && error.kind() == std::io::ErrorKind::AddrInUse
            {
                return Err(Error::connection(error));
            }
        }
        let (server, client) = tls(key)?;
        let mut listeners = Listeners::new(addr);
        listeners
            .follow(&Networks::now())
            .map_err(Error::connection)?;
        Ok(Self {
            listeners: Arc::new(Mutex::new(listeners)),
            server: Arc::new(server),
            client: Arc::new(client),
            id: SecretKey::from_bytes(key).public(),
            closed: watch::channel(false).0,
        })
    }

    #[must_use]
    pub fn id(&self) -> String {
        self.id.to_string()
    }

    /// Where it listens.
    pub fn addr(&self) -> Result<SocketAddr, Error> {
        Ok(lock(&self.listeners).addr)
    }

    /// Where peers on the local networks of this device can reach a
    /// [`listen`](Self::listen) on all of them.
    ///
    /// shortcut: IPv4 only, until somebody has a local network without it.
    pub(crate) fn reachable(&self) -> Vec<SocketAddr> {
        lock(&self.listeners).reachable()
    }

    /// The address of each socket, as the system has it.
    #[cfg(test)]
    pub(crate) fn sockets(&self) -> Vec<SocketAddr> {
        let listeners = lock(&self.listeners);
        let sockets = listeners.sockets.iter();
        sockets.map(|l| l.socket.local_addr().unwrap()).collect()
    }

    pub(crate) fn listening(&self) -> Listening {
        Listening(Arc::downgrade(&self.listeners))
    }

    pub(crate) fn refresh(&self) {
        let mut listeners = lock(&self.listeners);
        if !*self.closed.borrow() {
            let _ = listeners.follow(&Networks::now());
        }
    }

    /// Connects to `peer` at the first of `addrs` that answers, and greets it.
    /// Addresses outside the local networks of this device are left out.
    pub async fn connect(
        &self,
        peer: &str,
        addrs: &[SocketAddr],
        profile: Option<&Profile>,
    ) -> Result<v2::Session, Error> {
        let conn = self.reach(peer, addrs).await?;
        v2::Session::open_on(conn, self.id(), profile, route(), &[]).await
    }

    pub(crate) async fn reach(
        &self,
        peer: &str,
        addrs: &[SocketAddr],
    ) -> Result<Connection, Error> {
        let wanted: EndpointId = peer.parse().map_err(Error::connection)?;
        let networks = Networks::now();
        let addrs: Vec<_> = addrs.iter().flat_map(|a| networks.dialled(*a)).collect();
        let conn = race(&addrs, |addr| self.dial(wanted, addr)).await?;
        Ok(conn.into())
    }

    async fn dial(&self, wanted: EndpointId, addr: SocketAddr) -> Result<Mux, Error> {
        let shake = async {
            let stream = crate::nearby::dial(addr).await?;
            stream.set_nodelay(true)?;
            let name = ServerName::try_from(name_of(&wanted)).map_err(std::io::Error::other)?;
            let connector = TlsConnector::from(self.client.clone());
            connector.connect(name, stream).await
        };
        let channel = tokio::time::timeout(HANDSHAKE, shake)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(Error::connection)?;
        match proved(channel.get_ref().1) {
            Some(peer) if peer == wanted => Ok(self.run(channel, true, peer, addr)),
            _ => Err(Error::Connection("another peer answers there".into())),
        }
    }

    /// Carries a connection until it or this peer is closed.
    fn run(
        &self,
        channel: impl AsyncRead + AsyncWrite + Send + 'static,
        initiator: bool,
        peer: EndpointId,
        remote: SocketAddr,
    ) -> Mux {
        let (conn, work) = Mux::new(channel, initiator, peer, remote);
        let (weak, mut closed) = (conn.weak(), self.closed.subscribe());
        tokio::spawn(async move {
            tokio::pin!(work);
            tokio::select! {
                () = &mut work => return,
                // Without this peer the connection still goes on.
                true = over(&mut closed) => {}
            }
            if let Some(conn) = weak.upgrade() {
                conn.close(0u32.into(), b"");
            }
            work.await;
        });
        conn
    }

    /// Answers peers until [`close`](Self::close).
    pub async fn serve(&self, host: Arc<dyn Host>) {
        host.state().clone().recover().await;
        let route = Ours {
            lan_tcp: self.listening(),
            ..route()
        };
        self.answer(host, Server::on(route)).await;
    }

    pub(crate) async fn answer(&self, host: Arc<dyn Host>, server: Server) {
        let handshakes = Handshakes::default();
        let mut closed = self.closed.subscribe();
        let mut check = tokio::time::interval(Duration::from_secs(1));
        loop {
            let (stream, from) = tokio::select! {
                _ = over(&mut closed) => return,
                _ = check.tick() => {
                    self.refresh();
                    continue;
                }
                came = self.accept() => match came {
                    Ok(came) => came,
                    // Too many open files, perhaps. That passes.
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            if !Networks::now().holds(&from) {
                continue;
            }
            let pushed_out = handshakes.begin((came_from(Some(from.ip())), None));
            let (host, server, here) = (host.clone(), server.clone(), self.clone());
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let acceptor = TlsAcceptor::from(here.server.clone());
                let channel = tokio::select! {
                    channel = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)) => channel,
                    _ = pushed_out => return,
                };
                if let Ok(Ok(channel)) = channel
                    && let Some(peer) = proved(channel.get_ref().1)
                {
                    let conn = here.run(channel, false, peer, from);
                    // A peer that breaks the rules only loses its connection.
                    let _ = server.serve(conn, &here.id(), &*host).await;
                }
            });
        }
    }

    async fn accept(&self) -> std::io::Result<(TcpStream, SocketAddr)> {
        std::future::poll_fn(|cx| {
            let mut listeners = lock(&self.listeners);
            for (i, listener) in listeners.sockets.iter().enumerate() {
                if let Poll::Ready(came) = listener.socket.poll_accept(cx) {
                    listeners.sockets.rotate_left(i + 1);
                    return Poll::Ready(came);
                }
            }
            Poll::Pending
        })
        .await
    }

    /// Ends every connection, and waits a moment so that the peers hear it.
    pub async fn close(&self) {
        self.closed.send_replace(true);
        // A pending handshake can still own a clone when the next node binds.
        lock(&self.listeners).sockets.clear();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.closed.closed()).await;
    }
}

type Interface = (IpAddr, u32);

#[derive(Debug)]
struct Listeners {
    /// An explicit binding, or an unspecified address for a node. All share a port.
    addr: SocketAddr,
    sockets: Vec<Listener>,
    has_lan: bool,
    /// A LAN address and the card that refused it (possibly loopback).
    denied: HashMap<(Interface, Interface), Instant>,
}

#[derive(Debug)]
struct Listener {
    own: Interface,
    socket: TcpListener,
}

impl Listeners {
    fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            sockets: Vec::new(),
            has_lan: false,
            denied: HashMap::new(),
        }
    }

    /// Retire only listeners whose interface went away. Failed binds never
    /// get into a link.
    fn follow(&mut self, networks: &Networks) -> std::io::Result<()> {
        self.follow_with(networks, listen)
    }

    fn follow_with(
        &mut self,
        networks: &Networks,
        mut bind: impl FnMut(SocketAddr, Interface) -> std::io::Result<TcpListener>,
    ) -> std::io::Result<()> {
        let addr = self.addr;
        let ip = addr.ip().to_canonical();
        let wanted = |&(own, index): &Interface| {
            if ip.is_unspecified() {
                return own.is_ipv4();
            }
            let other =
                matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0 && v6.scope_id() != index);
            own == ip && !other
        };
        let mut targets: Vec<_> = networks.interfaces().filter(wanted).collect();
        // Windows binds only the address. A second card can share it.
        #[cfg(not(unix))]
        for (_, index) in &mut targets {
            *index = 0;
        }
        // A loopback alias such as 127.0.0.2 need not be listed separately.
        if ip.is_loopback() && targets.is_empty() && networks.holds(&addr) {
            targets.push((ip, 0));
        }
        // A failed bind on a card does not make loopback usable by a peer.
        self.has_lan = targets.iter().any(|(ip, _)| !ip.is_loopback());
        self.sockets
            .retain(|listener| targets.contains(&listener.own));
        let now = Instant::now();
        self.denied.retain(|(target, via), until| {
            now < *until
                && targets.contains(target)
                && (target == via || networks.interfaces().any(|card| card == *via))
        });
        if targets.is_empty() && ip.is_unspecified() {
            return Ok(());
        }
        // A phone may forbid binding to a card for as long as the app runs.
        // Avoid enumerating every card again each second on a refusal.
        let mut open = |addr, target, via| {
            if self.denied.contains_key(&(target, via)) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            bind(addr, via).inspect_err(|error| {
                if cfg!(unix) && error.kind() == std::io::ErrorKind::PermissionDenied {
                    self.denied
                        .insert((target, via), now + Duration::from_secs(15));
                }
            })
        };
        let mut last = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
        for own in targets {
            let mut here = self.addr;
            if ip.is_unspecified() {
                here.set_ip(own.0);
            }
            let bound = self.sockets.iter().filter(|l| l.own == own).count();
            if bound == 0 {
                let socket = match open(here, own, own) {
                    Ok(socket) => socket,
                    Err(error) => {
                        if last.kind() != std::io::ErrorKind::AddrInUse {
                            last = error;
                        }
                        continue;
                    }
                };
                self.addr.set_port(socket.local_addr()?.port());
                self.sockets.push(Listener { own, socket });
            }
            // Linux delivers a connection to this device's own LAN address
            // over loopback. This second socket can fail independently. We
            // only open it after the first and retire both together.
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if bound < 2
                && !own.0.is_loopback()
                && let Some(local) = networks.interfaces().find(|(ip, _)| ip.is_loopback())
                && local.1 != own.1
            {
                here.set_port(self.addr.port());
                if let Ok(socket) = open(here, own, local) {
                    self.sockets.push(Listener { own, socket });
                }
            }
        }
        // A free loopback socket must not hide a busy LAN port at startup.
        // On refresh the caller keeps the sockets that still work.
        if self.sockets.is_empty() || last.kind() == std::io::ErrorKind::AddrInUse {
            return Err(last);
        }
        Ok(())
    }

    fn reachable(&self) -> Vec<SocketAddr> {
        let mut addrs: Vec<_> = self
            .sockets
            .iter()
            .map(|listener| SocketAddr::new(listener.own.0, self.addr.port()))
            .collect();
        addrs.sort_unstable();
        addrs.dedup();
        if self.has_lan {
            addrs.retain(|a| !a.ip().is_loopback());
        }
        addrs
    }
}

fn listener_socket(addr: SocketAddr) -> std::io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    Ok(socket)
}

/// The kernel answers the SYN before accept. Windows uses the bound address
/// to choose the card. On Unix keep the socket to it before it can answer.
fn listen(addr: SocketAddr, (own, index): (IpAddr, u32)) -> std::io::Result<TcpListener> {
    let socket = listener_socket(addr)?;
    socket.set_nonblocking(true)?;
    #[cfg(unix)]
    {
        // Older Linux may refuse the option. Only loopback has no other
        // route to consider before we know who is calling.
        if let Err(error) = crate::nearby::keep_on(&socket, own, index)
            && !(addr.ip().to_canonical().is_loopback()
                && error.kind() == std::io::ErrorKind::PermissionDenied)
        {
            return Err(error);
        }
    }
    #[cfg(not(unix))]
    let _ = (own, index);
    socket.bind(&addr.into())?;
    socket.listen(128)?;
    TcpListener::from_std(socket.into())
}

/// Waits for the end of a [`LanTcp`]. `false` if nobody can end it any more.
async fn over(closed: &mut watch::Receiver<bool>) -> bool {
    closed.wait_for(|closed| *closed).await.is_ok()
}

/// Who is on the other side of a handshake that is over, if it speaks this
/// protocol.
fn proved(tls: &rustls::CommonState) -> Option<EndpointId> {
    let shown: &CertificateDer<'_> = tls.peer_certificates()?.first()?;
    let known = tls.alpn_protocol() == Some(v2::ALPN);
    known.then(|| peer_id(shown)).flatten()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::lan::lan;

    #[tokio::test]
    #[cfg(windows)]
    async fn two_cards_with_one_address_share_a_windows_listener() {
        let mut listeners = Listeners::new("0.0.0.0:0".parse().unwrap());
        let both = lan(&[("127.0.0.1/8", 1), ("127.0.0.1/8", 2)]);
        listeners.follow(&both).unwrap();
        let [addr] = listeners.reachable()[..] else {
            panic!("expected one address")
        };
        let client = TcpStream::connect(addr).await.unwrap();
        listeners.follow(&lan(&[("127.0.0.1/8", 2)])).unwrap();
        assert_eq!(listeners.reachable(), [addr]);
        let (server, _) =
            tokio::time::timeout(Duration::from_secs(2), listeners.sockets[0].socket.accept())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(server.peer_addr().unwrap(), client.local_addr().unwrap());
    }

    #[tokio::test]
    async fn listeners_come_and_go_on_one_port() {
        let mut listeners = Listeners::new("0.0.0.0:0".parse().unwrap());
        let here = lan(&[("127.0.0.1/8", 0)]);
        let away = lan(&[("::1/128", 0)]);
        listeners.follow(&here).unwrap();
        let [addr] = listeners.reachable()[..] else {
            panic!("expected one listener")
        };
        assert_eq!(addr.ip(), IpAddr::from([127, 0, 0, 1]));
        assert_ne!(addr.port(), 0);
        assert_eq!(listeners.sockets[0].socket.local_addr().unwrap(), addr);
        // An unusable card must not send remote peers to their own loopback.
        let no_card = lan(&[("127.0.0.1/8", 0), ("192.0.2.1/24", u32::MAX)]);
        listeners.follow(&no_card).unwrap();
        assert!(listeners.reachable().iter().all(|a| !a.ip().is_loopback()));
        listeners.follow(&here).unwrap();
        assert_eq!(listeners.reachable(), [addr]);
        listeners.follow(&away).unwrap();
        assert!(listeners.reachable().is_empty());
        let taken = std::net::TcpListener::bind(addr).unwrap();
        assert!(listeners.follow(&here).is_err());
        assert!(listeners.reachable().is_empty());
        drop(taken);
        listeners.follow(&here).unwrap();
        assert_eq!(listeners.reachable(), [addr]);
        let client = TcpStream::connect(addr).await.unwrap();
        #[cfg(target_os = "linux")]
        {
            // Keep a pending connection through another address coming and going.
            let both = lan(&[("127.0.0.1/8", 0), ("127.0.0.2/8", 0)]);
            listeners.follow(&both).unwrap();
            assert_eq!(listeners.reachable().len(), 2);
            listeners.follow(&here).unwrap();
            assert_eq!(listeners.reachable(), [addr]);
        }
        let (_, peer) = tokio::time::timeout(HANDSHAKE, listeners.sockets[0].socket.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_permission_refusal_on_the_same_card_delays_retry() {
        use std::io::ErrorKind::{AddrInUse, PermissionDenied};

        let mut listeners = Listeners::new("0.0.0.0:0".parse().unwrap());
        let here = lan(&[("192.0.2.1/24", 2)]);
        let mut attempts = |networks: &Networks, reason: std::io::ErrorKind| {
            let mut seen = Vec::new();
            let result = listeners.follow_with(networks, |_, (_, index)| {
                seen.push(index);
                Err(reason.into())
            });
            if networks.interfaces().next().is_some() {
                assert_eq!(result.unwrap_err().kind(), reason);
            }
            assert!(listeners.reachable().is_empty());
            seen
        };
        assert_eq!(attempts(&here, AddrInUse).len(), 1);
        assert_eq!(attempts(&here, PermissionDenied).len(), 1);
        tokio::time::advance(Duration::from_secs(14)).await;
        if cfg!(unix) {
            assert!(attempts(&here, PermissionDenied).is_empty());
            let both = lan(&[("192.0.2.1/24", 2), ("192.0.2.1/24", 3)]);
            assert_eq!(attempts(&both, PermissionDenied), [3]);
        } else {
            assert_eq!(attempts(&here, PermissionDenied).len(), 1);
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(attempts(&here, PermissionDenied).len(), 1);
        assert!(attempts(&lan(&[]), PermissionDenied).is_empty());
        assert_eq!(attempts(&here, AddrInUse).len(), 1);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test(start_paused = true)]
    async fn a_refused_loopback_companion_leaves_the_lan_listener_up() {
        let mut listeners = Listeners::new("192.0.2.1:0".parse().unwrap());
        let here = lan(&[("192.0.2.1/24", 2), ("127.0.0.1/8", 1)]);
        let mut socket = Some(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let mut refresh = || {
            let mut attempts = Vec::new();
            listeners
                .follow_with(&here, |_, (_, via)| {
                    attempts.push(via);
                    if via == 2 {
                        return Ok(socket.take().unwrap());
                    }
                    Err(std::io::ErrorKind::PermissionDenied.into())
                })
                .unwrap();
            assert_eq!(listeners.reachable().len(), 1);
            attempts
        };
        assert_eq!(refresh(), [2, 1]);
        assert!(refresh().is_empty());
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(refresh(), [1]);
    }

    #[tokio::test]
    async fn closing_releases_the_port_even_with_a_clone() {
        let addr = "127.0.0.1:0".parse().unwrap();
        let first = LanTcp::bind(&[1; 32], addr).unwrap();
        let bound = first.addr().unwrap();
        let pending = first.clone();
        first.close().await;
        assert!(pending.reachable().is_empty());
        let next = LanTcp::bind(&[2; 32], bound).unwrap();
        assert_eq!(next.addr().unwrap(), bound);
    }

    #[tokio::test]
    async fn a_late_bind_appears_only_after_the_port_is_free() {
        let addr = "127.0.0.1:0".parse().unwrap();
        let here = LanTcp::bind(&[1; 32], addr).unwrap();
        let bound = here.addr().unwrap();
        let absent = lan(&[("::1/128", 0)]);
        lock(&here.listeners).follow(&absent).unwrap_err();
        let taken = std::net::TcpListener::bind(bound).unwrap();
        here.refresh();
        assert!(here.reachable().is_empty());
        assert_eq!(here.listening().addrs(), Some(vec![]), "on, but nowhere");
        assert_eq!(Listening::default().addrs(), None);
        drop(taken);
        here.refresh();
        assert_eq!(here.reachable(), [bound]);
    }

    #[tokio::test]
    async fn an_explicit_ipv6_listener_keeps_its_address() {
        let addr = "[::1]:0".parse().unwrap();
        if !Networks::now().holds(&addr) {
            return;
        }
        let here = LanTcp::bind(&[1; 32], addr).unwrap();
        let bound = here.addr().unwrap();
        assert_eq!(bound.ip(), addr.ip());
        let _client = TcpStream::connect(bound).await.unwrap();
        assert_eq!(here.accept().await.unwrap().0.local_addr().unwrap(), bound);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn retries_loopback_when_the_lan_listener_is_already_open() {
        let nets = Networks::now();
        let Some((_, lo)) = nets.interfaces().find(|(addr, _)| addr.is_loopback()) else {
            return;
        };
        let Some((ip, _)) = nets
            .interfaces()
            .find(|(ip, index)| ip.is_ipv4() && *index != lo)
        else {
            return;
        };
        let local = (IpAddr::from([127, 0, 0, 1]), 0);
        let taken = listen(SocketAddr::new(ip, 0), local).unwrap();
        let bound = taken.local_addr().unwrap();
        let here = LanTcp::bind(&[1; 32], bound).unwrap();
        assert_eq!(here.reachable(), [bound]);
        drop(taken);
        here.refresh();
        // The kernel can deliver a local connection to the first socket
        // too. Check that the port on loopback is actually occupied again.
        let error = listen(bound, local).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        let _client = TcpStream::connect(bound).await.unwrap();
        assert_eq!(here.accept().await.unwrap().0.local_addr().unwrap(), bound);
        assert_eq!(here.reachable(), [bound]);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_dual_stack_server_already_answers_ipv4() {
        let busy = Socket::new(Domain::IPV6, Type::STREAM, None).unwrap();
        busy.set_only_v6(false).unwrap();
        busy.bind(&SocketAddr::from(([0; 8], 0)).into()).unwrap();
        busy.listen(1).unwrap();
        let held = busy.local_addr().unwrap();
        let port = held.as_socket().unwrap().port();
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        assert!(matches!(
            LanTcp::listen(&[1; 32], addr),
            Err(Error::Connection(_))
        ));
        drop(busy);
        let v6 = Socket::new(Domain::IPV6, Type::STREAM, None).unwrap();
        v6.set_only_v6(true).unwrap();
        v6.bind(&held).unwrap();
        v6.listen(1).unwrap();
        LanTcp::listen(&[1; 32], addr).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_wildcard_server_owns_the_port_even_when_each_card_can_bind() {
        let busy = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let addr = busy.local_addr().unwrap();
        // The per-card binds alone would all succeed on this Mac.
        let mut cards = Listeners::new(addr);
        cards.follow(&Networks::now()).unwrap();
        assert!(!cards.sockets.is_empty());
        drop(cards);

        assert!(matches!(
            LanTcp::listen(&[1; 32], addr),
            Err(Error::Connection(_))
        ));
        drop(busy);
        LanTcp::listen(&[1; 32], addr).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn another_program_on_this_mac_can_use_the_advertised_address() {
        let Some((ip, _)) = Networks::now()
            .interfaces()
            .find(|(ip, _)| ip.is_ipv4() && !ip.is_loopback())
        else {
            return;
        };
        let here = LanTcp::bind(&[1; 32], SocketAddr::new(ip, 0)).unwrap();
        let addr = here.reachable()[0];
        let _client = tokio::time::timeout(HANDSHAKE, TcpStream::connect(addr))
            .await
            .unwrap()
            .unwrap();
        let (stream, _) = tokio::time::timeout(HANDSHAKE, here.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stream.local_addr().unwrap(), addr);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_card_is_chosen_before_accept_and_kept_after_it() {
        use socket2::SockRef;

        let here = LanTcp::bind(&[1; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
        let device = SockRef::from(&lock(&here.listeners).sockets[0].socket)
            .device()
            .unwrap();
        assert_eq!(device.as_deref(), Some(&b"lo"[..]));
        let _client = TcpStream::connect(here.addr().unwrap()).await.unwrap();
        let (stream, _) = here.accept().await.unwrap();
        assert_eq!(SockRef::from(&stream).device().unwrap(), device);
    }

    /// Such as where a forged record on the network, or a paired device, says
    /// that the wanted peer listens. A client sends its certificate, the proof
    /// and the end of the handshake together, so an acceptor whose handshake
    /// failed was not shown who dials.
    #[tokio::test]
    async fn another_peer_at_the_address_does_not_learn_who_dials() {
        let bind = |key| LanTcp::bind(&[key; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
        let (here, there, other) = (bind(1), bind(2), bind(3));
        for (wanted, gets_in) in [(&there, true), (&other, false)] {
            let answer = async {
                let (stream, _) = there.accept().await.unwrap();
                TlsAcceptor::from(there.server.clone()).accept(stream).await
            };
            let dial = here.dial(wanted.id, there.addr().unwrap());
            let (dialled, answered) = tokio::join!(dial, answer);
            assert_eq!(dialled.is_ok(), gets_in);
            let shown = answered.ok().and_then(|tls| proved(tls.get_ref().1));
            assert_eq!(shown, gets_in.then_some(here.id));
        }
    }

    /// TLS over TCP also takes a client that names no protocol at all.
    #[tokio::test]
    async fn only_this_protocol_gets_in() {
        for (alpn, gets_in) in [
            (vec![v2::ALPN.to_vec()], true),
            (vec![], false),
            (vec![crate::ALPN.to_vec()], false),
        ] {
            let there = LanTcp::bind(&[1; 32], "127.0.0.1:0".parse().unwrap()).unwrap();
            let mut client = tls(&[2; 32]).unwrap().1;
            client.alpn_protocols = alpn;
            let dial = async {
                let stream = tokio::net::TcpStream::connect(there.addr().unwrap())
                    .await
                    .unwrap();
                let name = ServerName::try_from(name_of(&there.id)).unwrap();
                let connector = TlsConnector::from(Arc::new(client));
                connector.connect(name, stream).await
            };
            let answer = async {
                let (stream, _) = there.accept().await.unwrap();
                TlsAcceptor::from(there.server.clone()).accept(stream).await
            };
            let (_dialled, answered) = tokio::join!(dial, answer);
            let peer = answered.ok().and_then(|tls| proved(tls.get_ref().1));
            assert_eq!(peer.is_some(), gets_in);
        }
    }
}
