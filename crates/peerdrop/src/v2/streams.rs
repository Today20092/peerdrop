//! The one reader of a connection's data streams (§7.1). It reads each header
//! and leaves the rest of the stream to the transfer it is for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::connection::RecvStream;
use bytes::{Bytes, BytesMut};

use crate::connection::Connection;
use n0_future::boxed::BoxFuture;
use n0_future::{FuturesUnordered, StreamExt};
use tokio::sync::mpsc;

use super::data::MAX_HEADER;
use super::{Close, DataHeader, Limits};
use crate::control::Error;
use crate::state::lock;
use crate::wire::WireError;

/// The most streams that may wait with an unfinished header: twice what one
/// transfer has at once.
pub(crate) const UNFINISHED: usize = 2 * Limits::OURS.max_concurrent_streams as usize;

/// A data stream behind its header.
pub(crate) struct Arrived {
    pub(crate) header: DataHeader,
    pub(crate) stream: RecvStream,
    /// What was read past the header.
    pub(crate) first: Bytes,
}

impl Arrived {
    /// It fits nothing that was asked for: its bytes are dropped, and nothing
    /// else changes.
    pub(crate) fn refuse(mut self) {
        let _ = self.stream.stop(Close::Done.into());
    }
}

/// Where one transfer hears of its data streams.
pub(crate) enum Streams {
    /// The only transfer of its connection.
    Alone(Reader),
    /// One of several: those that name it come from the session's reader.
    Shared(Inbox),
}

impl Streams {
    /// The next one. Safe to drop and call again.
    pub(crate) async fn next(&mut self) -> Result<Arrived, Error> {
        match self {
            Self::Alone(reader) => reader.next().await,
            Self::Shared(inbox) => {
                let gone = || Error::Connection("the session is over".into());
                inbox.arrived.recv().await.ok_or_else(gone)
            }
        }
    }
}

/// The streams of a running transfer. They wait in memory without their bytes,
/// and no more than the transport lets the other peer open.
pub(crate) struct Inbox {
    arrived: mpsc::UnboundedReceiver<Arrived>,
    transfer_id: String,
    all: Inboxes,
}

impl Drop for Inbox {
    fn drop(&mut self) {
        lock(&self.all.0).remove(&self.transfer_id);
    }
}

/// The transfers of a connection that data streams may belong to.
#[derive(Clone, Default)]
pub(crate) struct Inboxes(Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Arrived>>>>);

impl Inboxes {
    /// `transfer_id` is new in this session.
    pub(crate) fn open(&self, transfer_id: &str) -> Streams {
        let (tx, arrived) = mpsc::unbounded_channel();
        lock(&self.0).insert(transfer_id.to_owned(), tx);
        Streams::Shared(Inbox {
            arrived,
            transfer_id: transfer_id.to_owned(),
            all: self.clone(),
        })
    }

    /// Never waits: a transfer that is slow to look must not hold up the rest.
    pub(crate) fn pass_on(&self, arrived: Arrived) {
        let inbox = lock(&self.0).get(&arrived.header.transfer_id).cloned();
        match inbox {
            Some(inbox) => {
                if let Err(over) = inbox.send(arrived) {
                    over.0.refuse();
                }
            }
            None => arrived.refuse(),
        }
    }
}

pub(crate) struct Reader {
    conn: Connection,
    headers: FuturesUnordered<BoxFuture<Result<Option<Arrived>, WireError>>>,
    /// How long a stream may take to its header (§3.4).
    patience: std::time::Duration,
}

impl Reader {
    pub(crate) fn new(conn: &Connection) -> Self {
        Self {
            conn: conn.clone(),
            headers: FuturesUnordered::new(),
            patience: super::frame::data_deadline(),
        }
    }

    /// The next stream with a good header. A bad one is a protocol error for
    /// the whole connection. Safe to drop and call again.
    pub(crate) async fn next(&mut self) -> Result<Arrived, Error> {
        loop {
            tokio::select! {
                stream = self.conn.accept_uni(), if self.headers.len() < UNFINISHED => {
                    let stream = stream.map_err(Error::connection)?;
                    let read = n0_future::time::timeout(self.patience, read_header(stream));
                    self.headers.push(Box::pin(async move { read.await.unwrap_or(Ok(None)) }));
                }
                Some(read) = self.headers.next() => {
                    if let Some(arrived) = read? {
                        return Ok(arrived);
                    }
                }
            }
        }
    }
}

/// `None` for a stream that was reset before its header was over: it tells
/// nothing (§7.6).
async fn read_header(mut stream: RecvStream) -> Result<Option<Arrived>, WireError> {
    let mut seen = BytesMut::new();
    loop {
        if let Some((header, len)) = DataHeader::parse(&seen)? {
            let first = seen.split_off(len).freeze();
            return Ok(Some(Arrived {
                header,
                stream,
                first,
            }));
        }
        match stream.read_chunk(MAX_HEADER).await {
            Ok(Some(chunk)) => seen.extend_from_slice(&chunk),
            Ok(None) => return Err(WireError::BadHeader),
            Err(_) => return Ok(None),
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncReadExt;

    use super::*;
    use crate::v2::Mode;
    use crate::v2::route::tests::pair;

    /// #58: streams that never finish their header hold every place, which
    /// QUIC also allows no more streams than, until the data
    /// deadline stops them (§3.4). Then a data stream with a good header goes
    /// through.
    #[tokio::test]
    async fn places_held_by_unfinished_headers_come_back() {
        let (dialled, accepted, _nodes) = pair().await;
        // #644: after a cut of 20 s, a lost header took up to 37 s to come.
        assert_eq!(
            Reader::new(&accepted).patience,
            crate::v2::frame::data_deadline()
        );
        assert_eq!(UNFINISHED, 16);
        let patience = Duration::from_millis(500);
        let mut reader = Reader {
            patience,
            ..Reader::new(&accepted)
        };
        let header = DataHeader {
            mode: Mode::Whole,
            zstd: false,
            transfer_id: "t1".into(),
            item_id: "1".into(),
            offset: 0,
            body_len: Some(5),
        };
        let sent = header.clone();
        let sending = tokio::spawn(async move {
            let mut stuck = Vec::new();
            for _ in 0..UNFINISHED {
                let mut out = dialled.open_uni().await.unwrap();
                out.write_all(&[0x50]).await.unwrap();
                stuck.push(out);
            }
            // Each is stopped at its deadline, and goes, as a write to it fails.
            // QUIC lets no new stream in while the sender holds them.
            n0_future::time::sleep(patience * 2).await;
            for stream in &mut stuck {
                while stream.write_all(&[0]).await.is_ok() {
                    n0_future::time::sleep(patience / 50).await;
                }
            }
            drop(stuck);
            let mut good = dialled.open_uni().await.unwrap();
            good.write_all(&sent.encode()).await.unwrap();
            good.write_all(b"hello").await.unwrap();
            good.finish().unwrap();
            (good, dialled)
        });
        let early = n0_future::time::timeout(patience / 2, reader.next()).await;
        assert!(early.is_err(), "every place was taken");
        let arrived = n0_future::time::timeout(patience * 6, reader.next()).await;
        let mut arrived = arrived.expect("a place came back").unwrap();
        assert_eq!(arrived.header, header);
        let mut body = arrived.first.to_vec();
        let rest = arrived.stream.read_to_end(&mut body);
        let read = n0_future::time::timeout(patience, rest).await;
        read.unwrap().unwrap();
        assert_eq!(body, b"hello");
        drop(sending.await.unwrap());
    }
}
