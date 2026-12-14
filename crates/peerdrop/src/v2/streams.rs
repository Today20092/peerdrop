//! The one reader of a connection's data streams (§7.1). It reads each header
//! and leaves the rest of the stream to the transfer it is for.

use bytes::{Bytes, BytesMut};
use iroh::endpoint::{Connection, RecvStream};
use n0_future::boxed::BoxFuture;
use n0_future::{FuturesUnordered, StreamExt};

use super::data::MAX_HEADER;
use super::{Close, DataHeader};
use crate::control::Error;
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

pub(crate) struct Streams {
    conn: Connection,
    headers: FuturesUnordered<BoxFuture<Result<Option<Arrived>, WireError>>>,
}

impl Streams {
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
                    self.headers.push(Box::pin(read_header(stream)));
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
