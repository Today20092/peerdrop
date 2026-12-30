//! What a session asks of its transport (v2 §2.1), whichever binding made it.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{
    self, ConnectionError, PathEvent, ReadError, VarInt, WeakConnectionHandle as IrohWeak,
    WriteError,
};
use iroh::{EndpointId, TransportAddr};
use n0_future::{Stream, StreamExt};
use tokio::io::{AsyncRead, ReadBuf};

/// A connection to another peer, with its identity proved. Make one of an iroh
/// connection with `into`.
#[derive(Debug, Clone)]
pub struct Connection(Binding);

#[derive(Debug, Clone)]
enum Binding {
    Iroh(iroh::endpoint::Connection),
    #[cfg(feature = "lan-quic")]
    Lan(crate::lan_quic::Lan),
    #[cfg(feature = "lan-tcp")]
    Tcp(crate::mux::Mux),
}

/// Calls the same method of each binding.
macro_rules! either {
    ($self:ident, $conn:ident => $call:expr) => {
        match &$self.0 {
            Binding::Iroh($conn) => $call,
            #[cfg(feature = "lan-quic")]
            Binding::Lan(crate::lan_quic::Lan { conn: $conn, .. }) => $call,
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp($conn) => $call,
        }
    };
}

impl From<iroh::endpoint::Connection> for Connection {
    fn from(conn: iroh::endpoint::Connection) -> Self {
        Self(Binding::Iroh(conn))
    }
}

impl From<&iroh::endpoint::Connection> for Connection {
    fn from(conn: &iroh::endpoint::Connection) -> Self {
        conn.clone().into()
    }
}

impl From<&Connection> for Connection {
    fn from(conn: &Connection) -> Self {
        conn.clone()
    }
}

#[cfg(feature = "lan-quic")]
impl From<crate::lan_quic::Lan> for Connection {
    fn from(conn: crate::lan_quic::Lan) -> Self {
        Self(Binding::Lan(conn))
    }
}

#[cfg(feature = "lan-tcp")]
impl From<crate::mux::Mux> for Connection {
    fn from(conn: crate::mux::Mux) -> Self {
        Self(Binding::Tcp(conn))
    }
}

/// One way that packets take.
pub(crate) struct Path {
    pub(crate) remote: TransportAddr,
    pub(crate) selected: bool,
    pub(crate) rtt: Duration,
}

impl Connection {
    /// The connection of iroh, or `None` over another binding.
    #[must_use]
    pub fn iroh(&self) -> Option<&iroh::endpoint::Connection> {
        match &self.0 {
            Binding::Iroh(conn) => Some(conn),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(_) => None,
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(_) => None,
        }
    }

    /// Who the other peer proved to be.
    #[must_use]
    pub fn remote_id(&self) -> EndpointId {
        match &self.0 {
            Binding::Iroh(conn) => conn.remote_id(),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => lan.peer,
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(conn) => conn.peer(),
        }
    }

    #[must_use]
    pub fn alpn(&self) -> &[u8] {
        match &self.0 {
            Binding::Iroh(conn) => conn.alpn(),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(_) => crate::v2::ALPN,
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(_) => crate::v2::ALPN,
        }
    }

    /// The same for each clone, and for no other connection that is open now.
    #[must_use]
    pub fn stable_id(&self) -> usize {
        either!(self, conn => conn.stable_id())
    }

    /// Waits until the connection ends, and says why.
    pub async fn closed(&self) -> ConnectionError {
        either!(self, conn => conn.closed().await)
    }

    #[must_use]
    pub fn close_reason(&self) -> Option<ConnectionError> {
        either!(self, conn => conn.close_reason())
    }

    pub fn close(&self, code: VarInt, reason: &[u8]) {
        either!(self, conn => conn.close(code, reason));
    }

    pub(crate) async fn open_bi(&self) -> Result<(SendStream, RecvStream), ConnectionError> {
        either!(self, conn => conn.open_bi().await.map(|(send, recv)| (send.into(), recv.into())))
    }

    pub(crate) async fn open_uni(&self) -> Result<SendStream, ConnectionError> {
        either!(self, conn => conn.open_uni().await.map(Into::into))
    }

    pub(crate) async fn accept_bi(&self) -> Result<(SendStream, RecvStream), ConnectionError> {
        either!(self, conn => conn.accept_bi().await.map(|(send, recv)| (send.into(), recv.into())))
    }

    pub(crate) async fn accept_uni(&self) -> Result<RecvStream, ConnectionError> {
        either!(self, conn => conn.accept_uni().await.map(Into::into))
    }

    pub(crate) fn set_receive_window(&self, window: VarInt) {
        either!(self, conn => conn.set_receive_window(window));
    }

    pub(crate) fn set_max_concurrent_uni_streams(&self, most: VarInt) {
        either!(self, conn => conn.set_max_concurrent_uni_streams(most));
    }

    /// The paths that are open now.
    pub(crate) fn paths(&self) -> Vec<Path> {
        match &self.0 {
            Binding::Iroh(conn) => conn
                .paths()
                .iter()
                .map(|path| Path {
                    remote: path.remote_addr().clone(),
                    selected: path.is_selected(),
                    rtt: path.rtt(),
                })
                .collect(),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => lan.path().into_iter().collect(),
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(conn) => vec![Path {
                remote: TransportAddr::Ip(conn.remote()),
                selected: true,
                // Not measured. On a local network it is short.
                rtt: Duration::ZERO,
            }],
        }
    }

    /// Changes in the paths, until the connection ends. It does not keep the
    /// connection open.
    pub(crate) fn path_events(&self) -> impl Stream<Item = PathEvent> + Send + Unpin + 'static {
        let events: std::pin::Pin<Box<dyn Stream<Item = PathEvent> + Send>> = match &self.0 {
            Binding::Iroh(conn) => conn.path_events().boxed(),
            // Its only path stays for as long as the connection does.
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => {
                let closed = lan.conn.on_closed();
                n0_future::stream::once_future(async move {
                    closed.await;
                })
                .filter_map(|()| None)
                .boxed()
            }
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(conn) => n0_future::stream::once_future(conn.closed())
                .filter_map(|_| None)
                .boxed(),
        };
        events
    }

    /// Asks the peer's transport for a sign of life, and returns how many it
    /// gave so far. It answers without its program, which may be busy or wait
    /// for a person. `None` if this connection has no way to ask.
    pub(crate) fn probe(&self) -> Option<u64> {
        let frames = match &self.0 {
            // iroh has no ping. An empty datagram asks for an acknowledgement
            // too, and no session reads it.
            Binding::Iroh(conn) => {
                conn.send_datagram(Bytes::new()).ok()?;
                conn.stats().frame_rx
            }
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => {
                lan.conn.path(endpoint::PathId::ZERO)?.ping().ok()?;
                lan.conn.stats().frame_rx
            }
            // The system ends the connection of a process that dies.
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(_) => return None,
        };
        Some(frames.acks + frames.path_acks)
    }

    pub(crate) fn weak_handle(&self) -> WeakConnection {
        WeakConnection(match &self.0 {
            Binding::Iroh(conn) => WeakBinding::Iroh(conn.weak_handle()),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => WeakBinding::Lan(lan.weak()),
            #[cfg(feature = "lan-tcp")]
            Binding::Tcp(conn) => WeakBinding::Tcp(conn.weak()),
        })
    }
}

/// Does not keep the connection open.
#[derive(Debug, Clone)]
pub(crate) struct WeakConnection(WeakBinding);

#[derive(Debug, Clone)]
enum WeakBinding {
    Iroh(IrohWeak),
    #[cfg(feature = "lan-quic")]
    Lan(crate::lan_quic::WeakLan),
    #[cfg(feature = "lan-tcp")]
    Tcp(crate::mux::WeakMux),
}

impl WeakConnection {
    // Only `node` uses it.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn is_open(&self) -> bool {
        let conn = self.upgrade();
        conn.is_some_and(|conn| conn.close_reason().is_none())
    }

    pub(crate) fn upgrade(&self) -> Option<Connection> {
        match &self.0 {
            WeakBinding::Iroh(weak) => weak.upgrade().map(Into::into),
            #[cfg(feature = "lan-quic")]
            WeakBinding::Lan(weak) => weak.upgrade().map(Into::into),
            #[cfg(feature = "lan-tcp")]
            WeakBinding::Tcp(weak) => weak.upgrade().map(Into::into),
        }
    }
}

/// What this side sends on a stream. Dropped, it ends the stream in order.
#[derive(Debug)]
pub(crate) enum SendStream {
    Quic(endpoint::SendStream),
    #[cfg(feature = "lan-tcp")]
    Mux(crate::mux::SendHalf),
}

impl From<endpoint::SendStream> for SendStream {
    fn from(stream: endpoint::SendStream) -> Self {
        Self::Quic(stream)
    }
}

#[cfg(feature = "lan-tcp")]
impl From<crate::mux::SendHalf> for SendStream {
    fn from(stream: crate::mux::SendHalf) -> Self {
        Self::Mux(stream)
    }
}

impl SendStream {
    /// The number that QUIC gives it.
    pub(crate) fn id(&self) -> u64 {
        match self {
            Self::Quic(stream) => stream.id().into(),
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.id(),
        }
    }

    /// How many of `bytes` it took.
    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<usize, WriteError> {
        match self {
            Self::Quic(stream) => stream.write(bytes).await,
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => {
                let taken = Bytes::copy_from_slice(bytes);
                stream.write_chunk(taken).await.map(|()| bytes.len())
            }
        }
    }

    pub(crate) async fn write_all(&mut self, bytes: &[u8]) -> Result<(), WriteError> {
        match self {
            Self::Quic(stream) => stream.write_all(bytes).await,
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.write_chunk(Bytes::copy_from_slice(bytes)).await,
        }
    }

    pub(crate) async fn write_chunk(&mut self, bytes: Bytes) -> Result<(), WriteError> {
        match self {
            Self::Quic(stream) => stream.write_chunk(bytes).await,
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.write_chunk(bytes).await,
        }
    }

    pub(crate) fn finish(&mut self) -> Result<(), endpoint::ClosedStream> {
        match self {
            Self::Quic(stream) => stream.finish(),
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.finish(),
        }
    }

    pub(crate) fn reset(&mut self, code: VarInt) -> Result<(), endpoint::ClosedStream> {
        match self {
            Self::Quic(stream) => stream.reset(code),
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.reset(code),
        }
    }
}

/// What the other side sends on a stream. Dropped before the end, it stops the
/// stream.
#[derive(Debug)]
pub(crate) enum RecvStream {
    Quic(endpoint::RecvStream),
    #[cfg(feature = "lan-tcp")]
    Mux(crate::mux::RecvHalf),
}

impl From<endpoint::RecvStream> for RecvStream {
    fn from(stream: endpoint::RecvStream) -> Self {
        Self::Quic(stream)
    }
}

#[cfg(feature = "lan-tcp")]
impl From<crate::mux::RecvHalf> for RecvStream {
    fn from(stream: crate::mux::RecvHalf) -> Self {
        Self::Mux(stream)
    }
}

impl RecvStream {
    pub(crate) async fn read_chunk(&mut self, most: usize) -> Result<Option<Bytes>, ReadError> {
        match self {
            Self::Quic(stream) => stream.read_chunk(most).await,
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.read_chunk(most).await,
        }
    }

    pub(crate) fn stop(&mut self, code: VarInt) -> Result<(), endpoint::ClosedStream> {
        match self {
            Self::Quic(stream) => stream.stop(code),
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.stop(code),
        }
    }
}

impl AsyncRead for RecvStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Quic(stream) => AsyncRead::poll_read(Pin::new(stream), cx, buf),
            #[cfg(feature = "lan-tcp")]
            Self::Mux(stream) => stream.poll_chunk(cx, buf.remaining()).map(|read| {
                if let Some(bytes) = read? {
                    buf.put_slice(&bytes);
                }
                Ok(())
            }),
        }
    }
}
