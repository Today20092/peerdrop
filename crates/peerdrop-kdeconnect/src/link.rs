//! One connection: who speaks first, TLS, and who it turns out to be.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

use crate::gate::Slot;
use crate::wire::{self, Claim, Lines, Packet};
use crate::{Error, Host, KdeConnect, Seen, tls};

/// From the connection to knowing who it is.
pub(crate) const SETUP: Duration = Duration::from_secs(10);
/// How long the other side has to take a line.
const WRITE: Duration = Duration::from_secs(10);
/// The most bytes of a line before TLS, and after.
pub(crate) const OPEN_LINE: usize = 8 * 1024;
const LINE: usize = 64 * 1024;

/// A device that is connected, and its connection.
pub(crate) struct Linked {
    pub seen: Seen,
    /// Its public key, for the code.
    pub key: Vec<u8>,
    /// This device's own address on it.
    pub at: IpAddr,
    pub slot: Slot,
    pub wire: Wire,
}

pub(crate) struct Wire {
    stream: Box<TlsStream<TcpStream>>,
    lines: Lines,
}

fn lost(_: std::io::Error) -> Error {
    Error::Network
}

/// A connection that came in: the other side heard this device.
pub(crate) async fn answer(
    local: &KdeConnect,
    host: &Arc<dyn Host>,
    mut tcp: TcpStream,
    addr: SocketAddr,
    slot: Slot,
) -> Result<Linked, Error> {
    alive(&tcp);
    let mut lines = Lines::default();
    let line = lines.next(&mut tcp, OPEN_LINE).await?;
    let claim = Claim::read(&line.ok_or(Error::Network)?).ok_or(Error::Unreadable)?;
    // It has to wait for TLS now, so more bytes are not its.
    if !lines.is_empty() || !claim.is_for(local.shared.identity.device_id()) {
        return Err(Error::Unreadable);
    }
    let config = local.shared.identity.client_config()?;
    let name = ServerName::IpAddress(addr.ip().into());
    let stream = TlsConnector::from(config).connect(name, tcp).await;
    let stream = TlsStream::from(stream.map_err(lost)?);
    meet(local, host, stream, addr, claim, slot).await
}

/// Calls a device that announced itself.
pub(crate) async fn call(
    local: &KdeConnect,
    host: &Arc<dyn Host>,
    addr: SocketAddr,
    claim: Claim,
    slot: Slot,
) -> Result<Linked, Error> {
    let mut tcp = TcpStream::connect(addr).await.map_err(lost)?;
    alive(&tcp);
    let id = local.shared.identity.device_id();
    let me = wire::identity(id, &host.profile(), None, Some(&claim.id));
    tcp.write_all(me.as_bytes()).await.map_err(lost)?;
    let config = local.shared.identity.server_config()?;
    let stream = TlsAcceptor::from(config).accept(tcp).await.map_err(lost)?;
    meet(local, host, stream.into(), addr, claim, slot).await
}

/// A device that left without a word is noticed within about half a minute.
fn alive(tcp: &TcpStream) {
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5));
    let _ = socket2::SockRef::from(tcp).set_tcp_keepalive(&probes);
}

/// Checks the certificate, then lets both sides say inside TLS who they are.
async fn meet(
    local: &KdeConnect,
    host: &Arc<dyn Host>,
    mut stream: TlsStream<TcpStream>,
    addr: SocketAddr,
    claim: Claim,
    slot: Slot,
) -> Result<Linked, Error> {
    let cert = stream.get_ref().1.peer_certificates();
    let cert = cert.and_then(|certs| certs.first());
    let cert = cert.ok_or(Error::Unreadable)?;
    let (fingerprint, key) = (tls::fingerprint_of(cert), tls::public_key_of(cert)?);
    let at = stream.get_ref().0.local_addr().map_err(lost)?.ip();
    let id = local.shared.identity.device_id();
    let saved = host.paired(&claim.id);
    if claim.id == id || saved.as_ref().is_some_and(|saved| *saved != fingerprint) {
        return Err(Error::Unreadable);
    }
    let me = wire::identity(id, &host.profile(), None, None);
    stream.write_all(me.as_bytes()).await.map_err(lost)?;
    stream.flush().await.map_err(lost)?;
    let mut lines = Lines::default();
    let line = lines.next(&mut stream, LINE).await?;
    let inside = Claim::read(&line.ok_or(Error::Network)?).ok_or(Error::Unreadable)?;
    // What was said in the open anyone could have changed.
    if inside.id != claim.id || inside.version != claim.version {
        return Err(Error::Unreadable);
    }
    Ok(Linked {
        seen: Seen {
            id: inside.id,
            fingerprint,
            info: inside.profile,
            addr,
            paired: saved.is_some(),
        },
        key,
        at,
        slot,
        wire: Wire {
            stream: Box::new(stream),
            lines,
        },
    })
}

impl Wire {
    /// Passes on what is about pairing and files, and drops the rest, until the other side
    /// is gone, breaks a rule, or `out` is closed and empty.
    pub(crate) async fn run(
        mut self,
        mut out: mpsc::Receiver<String>,
        heard: mpsc::Sender<(String, u64, Packet)>,
        id: &str,
        number: u64,
    ) {
        let stream = &mut self.stream;
        loop {
            tokio::select! {
                line = self.lines.next(stream, LINE) => {
                    let Ok(Some(line)) = line else { return };
                    let Ok(packet) = Packet::read(&line) else { return };
                    if [wire::PAIR, wire::SHARE].contains(&&*packet.kind) {
                        let _ = heard.send((id.to_owned(), number, packet)).await;
                    }
                }
                line = out.recv() => {
                    let write = async {
                        let Some(line) = line else {
                            stream.shutdown().await?;
                            return Ok(false);
                        };
                        stream.write_all(line.as_bytes()).await?;
                        stream.flush().await?;
                        std::io::Result::Ok(true)
                    };
                    match tokio::time::timeout(WRITE, write).await {
                        Ok(Ok(true)) => {}
                        Ok(Ok(false)) => break,
                        _ => return,
                    }
                }
            }
        }
        // Closing with unread bytes would reset the connection, and the last
        // line could be lost.
        let read = async { while stream.read(&mut [0; 1024]).await.is_ok_and(|n| n > 0) {} };
        let _ = tokio::time::timeout(Duration::from_millis(500), read).await;
    }
}
