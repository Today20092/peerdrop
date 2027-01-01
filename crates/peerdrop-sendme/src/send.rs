//! Sending to whoever has a new ticket.
//!
//! The requests are answered here and not by the provider of iroh-blobs, which
//! needs every file in memory or in a store of its own on disk. This reads the
//! app's sources, and nothing but the list and its files exists.

use std::collections::HashSet;
use std::io::{self, Cursor};
use std::sync::atomic::{AtomicU64, Ordering};

use bao_tree::io::EncodeError;
use bao_tree::io::fsm::{encode_ranges_validated, outboard_post_order};
use bao_tree::io::outboard::PostOrderMemOutboard;
use bao_tree::{BaoTree, BlockSize, ChunkNum};
use iroh::endpoint::{Builder, Incoming as Arriving, RelayMode, SendStream, WriteError};
use iroh::{RelayMap, SecretKey};
use iroh_blobs::format::collection::Collection;
use iroh_blobs::protocol::{ERR_INTERNAL, ERR_PERMISSION, Request};
use iroh_io::{AsyncSliceReader, AsyncStreamWriter};
use noq_proto::StreamAffinity;
use peerdrop::link::may_share;
use peerdrop::{Outgoing, SendEnd, Source, SourceReader};
use tokio::io::AsyncReadExt;
use tokio::task::JoinSet;
use tokio::time::timeout_at;

use super::*;

/// How long a ticket waits for someone, so that a forgotten send does not go on
/// for good.
const WAIT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 24 * 60 * 60 });
/// The most requests that one connection may make. sendme makes two.
const REQUESTS: usize = 64;
/// The most connections that may be about to say what they want.
const ARRIVING: usize = 8;
/// A send ends when it read or sent this many times the size of its files and
/// their names, and [`SPARE`], so that nobody who has the ticket can use the line without end.
const TIMES: u64 = 4;
const SPARE: u64 = 16 << 20;
/// The most that QUIC may still hold when the last byte was written, and the
/// slowest line, in bytes a second, that gets the time to take it.
const UNSENT: u64 = 16 << 20;
const SLOWEST: u64 = 64 << 10;
/// What sendme proves at once: 16 KiB.
const BLOCK: BlockSize = BlockSize::from_chunk_log(4);
const CHUNK: u64 = 1024;
/// The last block of a file from this size on stays in memory: a receiver asks
/// for it first, to learn the size, and a source is read from its start.
const LONG: u64 = 8 << 20;

/// How one item of a send ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sent {
    pub id: String,
    pub path: Option<String>,
    /// At best [`SendEnd::Unconfirmed`]: sendme never says that it has a file.
    pub end: SendEnd,
}

/// How a send ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendReport {
    pub items: Vec<Sent>,
    pub error: Option<Error>,
    /// The way the bytes took.
    pub path: Option<ActivePath>,
}

impl SendReport {
    /// Whether every byte of the files reached the other side: QUIC there acknowledged them.
    /// **This is no word that anything was saved.** Bytes count over all
    /// connections, as sendme has a new identity each time it starts.
    #[must_use]
    pub fn sent(&self) -> bool {
        self.error.is_none()
    }
}

/// Files that whoever has the ticket can fetch, once [`Offer::send`] runs.
/// Dropping it ends the ticket.
#[must_use = "nothing is sent before `send`"]
pub struct Offer {
    ticket: Ticket,
    endpoint: Endpoint,
    shared: Shared,
    cancel: Cancel,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Offer({} files)", self.shared.names.len())
    }
}

/// Reads every file once for its hash, and makes a new ticket for exactly these.
///
/// `endpoint` says how to bind. Its key, protocols, address lookups and relays
/// are replaced: the key is new and only in memory, so the ticket ends with the
/// offer, nothing is published, and only a relay in `relays` is used. An empty
/// list means direct connections. The ticket holds the addresses of this device.
/// It leaves out a relay that [`peerdrop::link::may_share`] refuses.
///
/// Refused before anything is contacted: an item that is not a file of known
/// size with a source and a name of its own.
pub async fn offer(
    files: Vec<Outgoing>,
    endpoint: Builder,
    relays: &[RelayUrl],
    cancel: Cancel,
) -> Result<Offer, Error> {
    let work = async {
        let (root, shared) = Shared::of(files, relays).await?;
        let way = match relays {
            [] => RelayMode::Disabled,
            relays => RelayMode::Custom(RelayMap::from_iter(relays.iter().cloned())),
        };
        let endpoint = endpoint
            .secret_key(SecretKey::generate())
            .alpns(vec![iroh_blobs::ALPN.to_vec()])
            .clear_address_lookup()
            .relay_mode(way);
        let endpoint = endpoint.bind().await.map_err(|_| Error::NoNetwork)?;
        if !relays.is_empty() && timeout(SILENCE, endpoint.online()).await.is_err() {
            return Err(Error::RelayUnreachable);
        }
        let addr = on_ticket(endpoint.addr());
        if addr.is_empty() {
            return Err(Error::NoNetwork);
        }
        Ok((
            Ticket(BlobTicket::new(addr, root, BlobFormat::HashSeq)),
            endpoint,
            shared,
        ))
    };
    let (ticket, endpoint, shared) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        made = work => made?,
    };
    Ok(Offer {
        ticket,
        endpoint,
        shared,
        cancel,
    })
}

/// What everyone with the ticket may read of `addr`.
pub(crate) fn on_ticket(mut addr: EndpointAddr) -> EndpointAddr {
    addr.addrs.retain(|way| match way {
        TransportAddr::Relay(url) => may_share(url),
        _ => true,
    });
    addr
}

impl Offer {
    /// For the receiver, and nobody else.
    #[must_use]
    pub fn ticket(&self) -> &Ticket {
        &self.ticket
    }

    /// Serves one device at a time, until every byte arrived and that connection
    /// ended. A receiver whose connection broke can go on with the same ticket.
    /// That send ends with [`Error::Unproven`], as nothing shows how much of the
    /// broken one arrived.
    ///
    /// Another device is refused meanwhile. One that is silent, or takes nothing,
    /// loses its place after 30 seconds, and a connection that asks for anything
    /// but these files ends. It also ends after a day without anybody, by the
    /// `cancel` of [`offer`], when a source changed, or when it moved about four
    /// times the size of the files.
    pub async fn send(self, events: Events) -> SendReport {
        let Self {
            ticket,
            endpoint,
            mut shared,
            cancel,
        } = self;
        let ended = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Error::Cancelled),
            ended = shared.run(&endpoint, ticket.0.hash(), &events) => ended,
        };
        endpoint.close().await;
        shared.report(ended.err())
    }
}

/// A connection, and what it asked for first.
struct Visitor {
    conn: Connection,
    asked: Asked,
}

type Asked = (SendStream, GetRequest);

/// The next request on `conn`. One for anything but `root` ends the connection.
async fn asked(conn: &Connection, root: Hash) -> Option<Asked> {
    let (send, mut recv) = conn.accept_bi().await.ok()?;
    match Request::read_async(&mut recv).await {
        Ok((Request::Get(request), _)) if request.hash == root => Some((send, request)),
        _ => {
            conn.close(ERR_PERMISSION, b"");
            None
        }
    }
}

async fn arrive(arriving: Arriving, root: Hash) -> Option<Visitor> {
    let conn = arriving.accept().ok()?.await.ok()?;
    let asked = asked(&conn, root).await?;
    Some(Visitor { conn, asked })
}

/// The first connection that asks for `root`. One that only connects takes no
/// place, as that needs no ticket. `None` when the endpoint closed.
async fn visitor(endpoint: &Endpoint, root: Hash, early: Vec<Arriving>) -> Option<Visitor> {
    let mut arrivals = JoinSet::new();
    for arriving in early {
        arrivals.spawn(timeout(SILENCE, arrive(arriving, root)));
    }
    loop {
        tokio::select! {
            arriving = endpoint.accept() => {
                let arriving = arriving?;
                if arrivals.len() < ARRIVING {
                    arrivals.spawn(timeout(SILENCE, arrive(arriving, root)));
                } else {
                    arriving.refuse();
                }
            }
            Some(arrived) = arrivals.join_next() => {
                if let Ok(Ok(Some(visitor))) = arrived {
                    return Some(visitor);
                }
            }
        }
    }
}

/// Everything there is to fetch: the list, the names, then the files.
struct Shared {
    blobs: Vec<Blob>,
    /// The id and the path of each file.
    names: Vec<(String, String)>,
    relays: Vec<RelayUrl>,
    /// How many bytes may still be read or sent.
    left: AtomicU64,
    /// How many bytes of the files went out, each counted once.
    out: u64,
    total: u64,
    /// The blob whose source was wrong, and how.
    bad: Option<(usize, FailReason)>,
    path: Option<ActivePath>,
    /// The last answer with bytes of a file was acknowledged, and none was cut
    /// since. sendme cuts the one before it short, once it has the sizes.
    clean: bool,
}

/// The list and the names come before the files.
const FIRST_FILE: usize = 2;

impl Shared {
    async fn of(files: Vec<Outgoing>, relays: &[RelayUrl]) -> Result<(Hash, Self), Error> {
        if files.is_empty() {
            return Err(Error::Invalid("there is nothing to send"));
        }
        if files.len() > MAX_FILES {
            return Err(Error::Unsupported("sending this many files"));
        }
        let mut seen = HashSet::new();
        let mut checked = Vec::with_capacity(files.len());
        let mut total = 0u64;
        for Outgoing { item, source } in files {
            if item.kind != ItemKind::File {
                return Err(Error::Unsupported("sending a folder, text or link item"));
            }
            let path = item.path.ok_or(Error::Invalid("a file has no name"))?;
            if peerdrop::path::check(&path).is_err() {
                return Err(Error::Invalid("a file name is not allowed"));
            }
            if !seen.insert(path.clone()) {
                return Err(Error::Invalid("two items have one path"));
            }
            let unknown = Error::Unsupported("sending a file of unknown size");
            let size = countable(item.size.ok_or(unknown)?)?;
            total = (total.checked_add(size)).ok_or(Error::Invalid("impossible sizes"))?;
            let source = source.ok_or(Error::Invalid("a file has no source"))?;
            checked.push((item.id, path, size, item.blake3, source));
        }
        let (mut blobs, mut names) = (Vec::new(), Vec::new());
        let mut collection = Collection::default();
        for (id, path, size, blake3, source) in checked {
            let blob = Blob::file(source, size).await.map_err(|_| Error::Source)?;
            let hash = blob.tree.root;
            if blake3.is_some_and(|said| !said.eq_ignore_ascii_case(&hash.to_hex())) {
                return Err(Error::Source);
            }
            collection.extend([(path.clone(), Hash::from(hash))]);
            names.push((id, path));
            blobs.push(blob);
        }
        let mut lists = collection.to_blobs();
        let (Some(meta), Some(list)) = (lists.next(), lists.next()) else {
            unreachable!("a collection is its names and its list");
        };
        if meta.len() as u64 > MAX_NAMES {
            return Err(Error::Unsupported("names this long"));
        }
        let all = total.saturating_add((list.len() + meta.len()) as u64);
        let list = Blob::memory(list);
        let root = Hash::from(list.tree.root);
        blobs.splice(0..0, [list, Blob::memory(meta)]);
        let shared = Self {
            blobs,
            names,
            relays: relays.to_vec(),
            left: AtomicU64::new(all.saturating_mul(TIMES).saturating_add(SPARE)),
            out: 0,
            total,
            bad: None,
            path: None,
            clean: false,
        };
        Ok((root, shared))
    }

    async fn run(&mut self, endpoint: &Endpoint, root: Hash, events: &Events) -> Result<(), Error> {
        // Who came when the last connection had closed, but its answer had not ended.
        let mut early = Vec::new();
        loop {
            let until = Instant::now() + WAIT;
            let visitor = visitor(endpoint, root, std::mem::take(&mut early));
            let visitor = timeout_at(until, visitor).await;
            let visitor = visitor.map_err(|_| Error::NobodyCame)?;
            let Visitor { conn, asked } = visitor.ok_or(Error::NoNetwork)?;
            events.emit(Event::Accepted);
            let others = async {
                while let Some(arriving) = endpoint.accept().await {
                    if conn.close_reason().is_some() && early.len() < ARRIVING {
                        early.push(arriving);
                    } else {
                        arriving.refuse();
                    }
                }
            };
            let served = tokio::select! {
                served = self.serve(&conn, root, asked, events) => served,
                () = others => Err(Error::NoNetwork),
            };
            conn.close(0u32.into(), b"");
            // First, as a source can fail after all of it arrived once.
            served?;
            // A receiver may cut the answer with the list and the names short
            // once it read them, so for those it is enough that they went out.
            let (lists, files) = self.blobs.split_at(FIRST_FILE);
            if files.iter().all(|blob| blob.whole(&blob.acknowledged))
                && lists.iter().all(|blob| blob.whole(&blob.written))
            {
                events.emit(Event::AllSent);
                return Ok(());
            }
            // The receiver went on after a broken connection and asked for the
            // rest, so it is done. What the broken one brought has no proof.
            if self.clean && self.blobs.iter().all(|blob| blob.whole(&blob.written)) {
                events.emit(Event::AllSent);
                return Err(Error::Unproven);
            }
        }
    }

    /// Answers one request after the other. An error ends the whole send, and
    /// not only this connection.
    async fn serve(
        &mut self,
        conn: &Connection,
        root: Hash,
        first: Asked,
        events: &Events,
    ) -> Result<(), Error> {
        let mut next = Some(first);
        for _ in 0..REQUESTS {
            let Some((mut stream, request)) = next else {
                break;
            };
            let answer = self.answer(conn, &mut stream, &request, events).await;
            self.clean = answer.as_ref().is_ok_and(|brought| *brought || self.clean);
            match answer {
                Ok(_) => {}
                // The receiver may have ended only this stream.
                Err(Error::ConnectionLost) => _ = stream.reset(ERR_INTERNAL),
                Err(Error::TimedOut | Error::RelayNotAllowed) => break,
                Err(error) => {
                    _ = stream.reset(ERR_INTERNAL);
                    return Err(error);
                }
            }
            // The receiver closes when it is done. Until then it may still have
            // to read what arrived, so this does not close first.
            next = timeout(SILENCE, asked(conn, root)).await.ok().flatten();
        }
        Ok(())
    }

    /// Whether it held more of a file than what proves the size.
    async fn answer(
        &mut self,
        conn: &Connection,
        stream: &mut SendStream,
        request: &GetRequest,
        events: &Events,
    ) -> Result<bool, Error> {
        let mut progress = Progress {
            events,
            conn,
            path: &mut self.path,
            done: self.out,
            total: self.total,
            shown: Instant::now(),
        };
        progress.say();
        let mut answered = Vec::new();
        let mut unsent = 0;
        let mut last = Bytes::new();
        let mut brought = false;
        // The request can name a child 2^60, so its children set no pace here.
        for (at, blob) in self.blobs.iter_mut().enumerate() {
            let ranges = &request.ranges[at as u64];
            if ranges.is_empty() {
                continue;
            }
            // Many small answers fit the buffer, and `cancel` needs a turn.
            tokio::task::yield_now().await;
            let mut writer = Writer {
                stream: &mut *stream,
                relays: &self.relays,
                left: &self.left,
                conn,
                last: &mut last,
                written: 0,
                error: None,
            };
            let shown = (at >= FIRST_FILE).then_some(&mut progress);
            let (sent, new) = blob.write(ranges, &self.left, shown, &mut writer).await;
            let (error, written) = (writer.error, writer.written);
            if at >= FIRST_FILE {
                self.out += bytes(&(&new - &blob.written), blob.size());
                progress.done = self.out;
            }
            blob.written |= new.clone();
            if let Err(wrong) = sent {
                let spent = self.left.load(Ordering::Relaxed) == 0;
                return Err(match error {
                    Some(error) => error,
                    None if spent => Error::TooMuch,
                    None if receiver_left(conn, &wrong) => Error::ConnectionLost,
                    None => {
                        debug_assert!(at >= FIRST_FILE, "{wrong}");
                        let reason = match wrong {
                            EncodeError::LeafHashMismatch(_) => FailReason::HashMismatch,
                            _ => FailReason::NotReceived,
                        };
                        self.bad = Some((at, reason));
                        Error::Source
                    }
                });
            }
            unsent += written;
            brought |= at >= FIRST_FILE && *ranges != ChunkRanges::last_chunk();
            answered.push((at, new));
        }
        progress.say();
        // The end goes in the packet of the last byte. sendme leaves once it has
        // that byte, and an end that comes later is never acknowledged.
        // One that leaves in between also stops the stream, which then has no end
        // to acknowledge, so the last byte is held back until its end is there.
        let end = async {
            let (most, byte) = last.split_at(last.len().saturating_sub(1));
            stream.write_all(most).await?;
            // Waits for room for one byte, as what makes room is held back too.
            stream.write(&[]).await?;
            _ = stream.set_affinity(StreamAffinity::Block);
            stream.write_all(byte).await?;
            if cfg!(test) {
                // Time to leave in between.
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            _ = stream.finish();
            _ = stream.set_affinity(StreamAffinity::Any);
            Ok::<_, WriteError>(())
        };
        match timeout(SILENCE, end).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(Error::ConnectionLost),
            Err(_) => return Err(Error::TimedOut),
        }
        let time = SILENCE + Duration::from_secs(unsent.min(UNSENT) / SLOWEST);
        // sendme does not read the end either, so it stops the stream once it has
        // the last byte. Its acknowledgement can come a little after that, but not
        // after the connection closed: what the stream says then is final.
        let mut tries = 25;
        let ended = async {
            loop {
                let closed = conn.close_reason().is_some();
                match stream.stopped().await {
                    Ok(Some(_)) if tries > 0 && !closed => {
                        _ = timeout(Duration::from_millis(20), conn.closed()).await;
                    }
                    ended => break ended,
                }
                tries -= 1;
            }
        };
        match timeout(time, ended).await {
            Ok(Ok(None)) => {
                for (at, ranges) in answered {
                    self.blobs[at].acknowledged |= ranges;
                }
                Ok(brought)
            }
            Ok(_) => Err(Error::ConnectionLost),
            Err(_) => Err(Error::TimedOut),
        }
    }

    fn report(self, error: Option<Error>) -> SendReport {
        let files = self.blobs.iter().enumerate().skip(FIRST_FILE);
        let items = (self.names.into_iter().zip(files))
            .map(|((id, path), (at, blob))| Sent {
                id,
                path: Some(path),
                end: if let Some((_, reason)) = self.bad.filter(|(bad, _)| *bad == at) {
                    SendEnd::Failed(reason)
                } else if blob.whole(&blob.written) {
                    SendEnd::Unconfirmed
                } else if error == Some(Error::Cancelled) {
                    SendEnd::Cancelled
                } else {
                    SendEnd::NotDelivered
                },
            })
            .collect();
        SendReport {
            items,
            error,
            path: self.path,
        }
    }
}

/// Whether a read ended because `conn` closed, and not because of the source.
fn receiver_left(conn: &Connection, wrong: &EncodeError) -> bool {
    matches!(wrong, EncodeError::Io(error) if error.kind() == io::ErrorKind::ConnectionAborted)
        && conn.close_reason().is_some()
}

/// Takes `bytes` from what may still be moved.
fn spend(left: &AtomicU64, bytes: u64) -> io::Result<()> {
    let now = left.load(Ordering::Relaxed);
    left.store(now.saturating_sub(bytes), Ordering::Relaxed);
    if bytes < now {
        Ok(())
    } else {
        Err(io::ErrorKind::QuotaExceeded.into())
    }
}

/// How many bytes are in `ranges` of something with `size` bytes. They are
/// clipped.
fn bytes(ranges: &ChunkRanges, size: u64) -> u64 {
    let ends = ranges.boundaries().chunks(2);
    let at = |chunk: &ChunkNum| (chunk.0 * CHUNK).min(size);
    ends.map(|pair| pair.last().map_or(0, at) - at(&pair[0]))
        .sum()
}

/// Something with a hash, and which of its chunks went where.
struct Blob {
    /// Its hash, its size and the hashes in between, 64 bytes for each 16 KiB.
    tree: PostOrderMemOutboard,
    /// The end of it, or all of it when it has no source.
    held: Bytes,
    source: Option<Source>,
    written: ChunkRanges,
    acknowledged: ChunkRanges,
}

impl Blob {
    fn new(tree: PostOrderMemOutboard, held: Bytes, source: Option<Source>) -> Self {
        Self {
            tree,
            held,
            source,
            written: ChunkRanges::empty(),
            acknowledged: ChunkRanges::empty(),
        }
    }

    fn memory(bytes: Bytes) -> Self {
        Self::new(PostOrderMemOutboard::create(&bytes, BLOCK), bytes, None)
    }

    /// An error when `source` cannot be read or does not have `size` bytes.
    async fn file(source: Source, size: u64) -> io::Result<Self> {
        let no_limit = AtomicU64::new(u64::MAX);
        let mut reader = Reader {
            size,
            held: Bytes::new(),
            source: Some(&source),
            open: Some((0, source.open().await?)),
            last: (0, Bytes::new()),
            left: &no_limit,
            progress: None,
        };
        let tree = BaoTree::new(size, BLOCK);
        // It grows as the file is read, so a false size costs no memory.
        let mut data = Vec::new();
        let root = outboard_post_order(Cursor::new(&mut reader), tree, &mut data).await?;
        let held = if size >= LONG {
            Bytes::copy_from_slice(&reader.last.1)
        } else {
            Bytes::new()
        };
        let tree = PostOrderMemOutboard { root, tree, data };
        Ok(Self::new(tree, held, Some(source)))
    }

    fn size(&self) -> u64 {
        self.tree.tree.size()
    }

    /// How many chunks it has. An empty one has one too, without a byte.
    fn chunks(&self) -> u64 {
        self.size().div_ceil(CHUNK).max(1)
    }

    /// The chunks that an answer to `ranges` holds. What is past the end means
    /// the last one.
    fn clip(&self, ranges: &ChunkRanges) -> ChunkRanges {
        let (last, end) = (ChunkNum(self.chunks() - 1), ChunkNum(self.chunks()));
        let past = !(ranges & &ChunkRanges::from(last..)).is_empty();
        let mut clipped = ranges & &ChunkRanges::from(..end);
        if past {
            clipped |= ChunkRanges::from(last..end);
        }
        clipped
    }

    fn whole(&self, ranges: &ChunkRanges) -> bool {
        *ranges == ChunkRanges::from(..ChunkNum(self.chunks()))
    }

    /// Its size, then `ranges` of it with their proof. Each block is checked
    /// before it goes out, so a source that changed sends nothing false. Also
    /// gives the chunks that went out.
    async fn write(
        &mut self,
        ranges: &ChunkRanges,
        left: &AtomicU64,
        progress: Option<&mut Progress<'_>>,
        writer: &mut Writer<'_>,
    ) -> (Result<(), EncodeError>, ChunkRanges) {
        let mut went = self.clip(ranges);
        let mut reader = Reader {
            size: self.size(),
            held: self.held.clone(),
            source: self.source.as_ref(),
            open: None,
            last: (0, Bytes::new()),
            left,
            progress: progress.map(|progress| {
                let before = progress.done;
                (progress, &went - &self.written, before)
            }),
        };
        let size = self.size().to_le_bytes();
        let sent = async {
            writer.write(&size).await?;
            encode_ranges_validated(&mut reader, &mut self.tree, ranges, writer).await
        };
        let sent = sent.await;
        if sent.is_err() {
            // The block that was read last did not go out, those before it did.
            went &= ChunkRanges::from(..ChunkNum(reader.last.0 / CHUNK));
        }
        (sent, went)
    }
}

/// Reads a source in order.
struct Reader<'a, 'b> {
    size: u64,
    held: Bytes,
    source: Option<&'a Source>,
    /// The source, and how far it was read.
    open: Option<(u64, SourceReader)>,
    /// Where the last read began, and what it gave.
    last: (u64, Bytes),
    left: &'a AtomicU64,
    /// The chunks that go out for the first time, and what was done before them.
    progress: Option<(&'a mut Progress<'b>, ChunkRanges, u64)>,
}

impl Reader<'_, '_> {
    /// An error too when the source goes on after its last byte.
    async fn read(&mut self, offset: u64, len: usize) -> io::Result<Bytes> {
        if let Some((progress, new, before)) = &mut self.progress
            && progress.shown.elapsed() >= PROGRESS_EVERY
        {
            // What comes before this block went out.
            let out = &*new & &ChunkRanges::from(..ChunkNum(offset / CHUNK));
            progress.to(*before + bytes(&out, self.size));
        }
        let from = self.size - self.held.len() as u64;
        // A source that is there already gives its end itself, and an empty one
        // is always opened, so that one that grew is seen.
        let there = self.open.as_ref().is_some_and(|open| open.0 == offset);
        let read = self.source.is_some() && (there || self.held.is_empty());
        if !read && let Some(start) = offset.checked_sub(from) {
            let start = (start as usize).min(self.held.len());
            let end = start.saturating_add(len).min(self.held.len());
            self.last = (offset, self.held.slice(start..end));
            return Ok(self.last.1.clone());
        }
        let source = self.source.ok_or(io::ErrorKind::UnexpectedEof)?;
        let (at, reader) = match &mut self.open {
            Some(open) if open.0 <= offset => open,
            open => open.insert((0, source.open().await?)),
        };
        // shortcut: reads up to where it starts, seek when `Source` can.
        while *at < offset {
            let step = (offset - *at).min(PIECE as u64);
            spend(self.left, step)?;
            let mut part = (&mut *reader).take(step);
            if tokio::io::copy(&mut part, &mut tokio::io::sink()).await? < step {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            *at += step;
        }
        let mut bytes = Vec::with_capacity(len);
        let mut part = (&mut *reader).take(len as u64);
        part.read_to_end(&mut bytes).await?;
        *at += bytes.len() as u64;
        if *at == self.size && reader.read(&mut [0]).await? != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.last = (offset, bytes.into());
        Ok(self.last.1.clone())
    }
}

impl AsyncSliceReader for Reader<'_, '_> {
    /// Ends when the receiver leaves, as a source can take any time.
    async fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Bytes> {
        let Some(conn) = self.progress.as_ref().map(|(progress, ..)| progress.conn) else {
            return self.read(offset, len).await;
        };
        tokio::select! {
            biased;
            read = self.read(offset, len) => return read,
            _ = conn.closed() => {}
        }
        // What comes before this block went out.
        self.last = (offset, Bytes::new());
        Err(io::ErrorKind::ConnectionAborted.into())
    }

    async fn size(&mut self) -> io::Result<u64> {
        Ok(self.size)
    }
}

/// Writes an answer, and says why it could not.
struct Writer<'a> {
    stream: &'a mut SendStream,
    conn: &'a Connection,
    relays: &'a [RelayUrl],
    left: &'a AtomicU64,
    /// What was written last, which waits for what follows.
    last: &'a mut Bytes,
    written: u64,
    error: Option<Error>,
}

impl AsyncStreamWriter for Writer<'_> {
    async fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.write_bytes(Bytes::copy_from_slice(data)).await
    }

    async fn write_bytes(&mut self, data: Bytes) -> io::Result<()> {
        let bytes = data.len() as u64;
        // An empty file has an empty piece, which must not push out the last one.
        if bytes == 0 {
            return Ok(());
        }
        let done = if spend(self.left, bytes).is_err() {
            Err(Error::TooMuch)
        } else if let Err(error) = on_allowed_way(self.conn, self.relays) {
            Err(error)
        } else {
            let before = std::mem::replace(self.last, data);
            match timeout(SILENCE, self.stream.write_all(&before)).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(Error::ConnectionLost),
                Err(_) => Err(Error::TimedOut),
            }
        };
        if let Err(error) = done {
            self.error = Some(error);
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.written += bytes;
        Ok(())
    }

    async fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}
