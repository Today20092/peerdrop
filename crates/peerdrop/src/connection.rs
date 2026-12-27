//! What a session asks of its transport (v2 §2.1), whichever binding made it.

use std::time::Duration;

use iroh::endpoint::{
    AcceptBi, AcceptUni, ConnectionError, OpenBi, OpenUni, PathEvent, VarInt,
    WeakConnectionHandle as IrohWeak,
};
use iroh::{EndpointId, TransportAddr};
use n0_future::{Stream, StreamExt};

/// A connection to another peer, with its identity proved. Make one of an iroh
/// connection with `into`.
#[derive(Debug, Clone)]
pub struct Connection(Binding);

#[derive(Debug, Clone)]
enum Binding {
    Iroh(iroh::endpoint::Connection),
    #[cfg(feature = "lan-quic")]
    Lan(crate::lan_quic::Lan),
}

/// Calls the same method of either binding.
macro_rules! either {
    ($self:ident, $conn:ident => $call:expr) => {
        match &$self.0 {
            Binding::Iroh($conn) => $call,
            #[cfg(feature = "lan-quic")]
            Binding::Lan(crate::lan_quic::Lan { conn: $conn, .. }) => $call,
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
        }
    }

    /// Who the other peer proved to be.
    #[must_use]
    pub fn remote_id(&self) -> EndpointId {
        match &self.0 {
            Binding::Iroh(conn) => conn.remote_id(),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => lan.peer,
        }
    }

    #[must_use]
    pub fn alpn(&self) -> &[u8] {
        match &self.0 {
            Binding::Iroh(conn) => conn.alpn(),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(_) => crate::v2::ALPN,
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

    pub(crate) fn open_bi(&self) -> OpenBi<'_> {
        either!(self, conn => conn.open_bi())
    }

    pub(crate) fn open_uni(&self) -> OpenUni<'_> {
        either!(self, conn => conn.open_uni())
    }

    pub(crate) fn accept_bi(&self) -> AcceptBi<'_> {
        either!(self, conn => conn.accept_bi())
    }

    pub(crate) fn accept_uni(&self) -> AcceptUni<'_> {
        either!(self, conn => conn.accept_uni())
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
        };
        events
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "a browser has no other path to watch")
    )]
    pub(crate) fn weak_handle(&self) -> WeakConnection {
        WeakConnection(match &self.0 {
            Binding::Iroh(conn) => WeakBinding::Iroh(conn.weak_handle()),
            #[cfg(feature = "lan-quic")]
            Binding::Lan(lan) => WeakBinding::Lan(lan.weak()),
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
}

impl WeakConnection {
    pub(crate) fn upgrade(&self) -> Option<Connection> {
        match &self.0 {
            WeakBinding::Iroh(weak) => weak.upgrade().map(Into::into),
            #[cfg(feature = "lan-quic")]
            WeakBinding::Lan(weak) => weak.upgrade().map(Into::into),
        }
    }
}
