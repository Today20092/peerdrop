//! The one reader of a connection's data streams (§7.1). It reads each header
//! and leaves the rest of the stream to the transfer it is for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bytes::{Bytes, BytesMut};
use iroh::endpoint::{Connection, RecvStream};
use n0_future::boxed::BoxFuture;
use n0_future::{FuturesUnordered, StreamExt};
use tokio::sync::mpsc;

use super::data::MAX_HEADER;
use super::{Close, DataHeader};
use crate::control::Error;
use crate::state::lock;
use crate::wire::WireError;

/// The most streams that may wait with an unfinished header.
pub(crate) const UNFINISHED: usize = 8;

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
}

impl Reader {
    pub(crate) fn new(conn: &Connection) -> Self {
        Self {
            conn: conn.clone(),
            headers: FuturesUnordered::new(),
        }
    }

    /// The next stream with a good header. A bad one is a protocol error for
    /// the whole connection. Safe to drop and call again.
    pub(crate) async fn next(&mut self) -> Result<Arrived, Error> {
        loop {
            tokio::select! {
                stream = self.conn.accept_uni(), if self.headers.len() < UNFINISHED => {
                    let stream = stream.map_err(Error::connection)?;
                    let read = n0_future::time::timeout(crate::control::REPLY_TIMEOUT, read_header(stream));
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
