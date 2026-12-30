//! TLS 1.3 over TCP between two devices on one local network, without an iroh
//! endpoint (`docs/protocol/extensions/lan-bindings.md`). An experiment, for a
//! network that blocks UDP.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use iroh::{EndpointId, SecretKey};
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::connection::Connection;
use crate::control::Error;
use crate::lan::Lan as Networks;
use crate::lan_quic::{HANDSHAKE, peer_id, race, route, tls};
use crate::mux::Mux;
use crate::serve::{Handshakes, Host, Server, came_from};
use crate::v2;
use crate::wire::Profile;

/// A peer that listens and dials on the local network over TCP, without iroh,
/// relays or lookup services. It keeps to `local_only`.
///
/// An experiment without an outside review. Only peers with this binding can
/// answer it. Where UDP works, prefer [`LanQuic`](crate::lan_quic::LanQuic): a
/// lost packet there holds back only its own stream.
#[derive(Debug, Clone)]
pub struct LanTcp {
    listener: Arc<TcpListener>,
    server: Arc<rustls::ServerConfig>,
    client: Arc<rustls::ClientConfig>,
    id: EndpointId,
    /// Whether it is over. Each connection holds a receiver until it is gone.
    closed: watch::Sender<bool>,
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
        let (server, client) = tls(key)?;
        let listen = || {
            let listener = std::net::TcpListener::bind(addr)?;
            listener.set_nonblocking(true)?;
            TcpListener::from_std(listener)
        };
        Ok(Self {
            listener: Arc::new(listen().map_err(Error::connection)?),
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
        self.listener.local_addr().map_err(Error::connection)
    }

    /// Where peers on the local networks of this device can reach a
    /// [`listen`](Self::listen) on all of them.
    ///
    /// shortcut: IPv4 only, until somebody has a local network without it.
    pub(crate) fn reachable(&self) -> Vec<SocketAddr> {
        let Ok(here) = self.addr() else {
            return Vec::new();
        };
        let networks = Networks::now();
        let ips = networks.networks().map(|net| net.addr());
        let mut ips: Vec<_> = ips.filter(IpAddr::is_ipv4).collect();
        // Only good on this device, so it goes if there is another.
        if ips.iter().any(|ip| !ip.is_loopback()) {
            ips.retain(|ip| !ip.is_loopback());
        }
        ips.into_iter()
            .map(|ip| SocketAddr::new(ip, here.port()))
            .collect()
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
            // The name is not sent: nobody on the network needs to see it.
            let name = ServerName::try_from("peerdrop.invalid").map_err(std::io::Error::other)?;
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
        self.answer(host, Server::on(route())).await;
    }

    pub(crate) async fn answer(&self, host: Arc<dyn Host>, server: Server) {
        let handshakes = Handshakes::default();
        let mut closed = self.closed.subscribe();
        loop {
            let (stream, from) = tokio::select! {
                _ = over(&mut closed) => return,
                came = self.listener.accept() => match came {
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

    /// Ends every connection, and waits a moment so that the peers hear it.
    pub async fn close(&self) {
        self.closed.send_replace(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.closed.closed()).await;
    }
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
                let name = ServerName::try_from("x").unwrap();
                let connector = TlsConnector::from(Arc::new(client));
                connector.connect(name, stream).await
            };
            let answer = async {
                let (stream, _) = there.listener.accept().await.unwrap();
                TlsAcceptor::from(there.server.clone()).accept(stream).await
            };
            let (_dialled, answered) = tokio::join!(dial, answer);
            let peer = answered.ok().and_then(|tls| proved(tls.get_ref().1));
            assert_eq!(peer.is_some(), gets_in);
        }
    }
}
