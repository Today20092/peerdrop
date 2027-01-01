//! Exchange files with [sendme](https://github.com/n0-computer/sendme), with the
//! sources and destinations of [`peerdrop`].
//!
//! [`receive`] asks the sender of a [`Ticket`] what it has, and
//! [`Incoming::accept`] saves it. This is an adapter crate: it keeps the rules
//! of `docs/bindings/adapter-crates.md` and never opens a PeerDrop session,
//! although both programs use iroh.
//!
//! Each piece is checked against the ticket's BLAKE3 hash and then goes straight
//! to the destination. No second copy is made.
//!
//! Tested with sendme 0.37.3 between two Windows computers that connected
//! directly. **Not yet tested** with files that go over a relay, or on other
//! systems.
//!
//! [`offer`] makes a ticket for some files, and [`Offer::send`] serves them to
//! whoever has it. **A send proves no save**: see [`SendReport::sent`].
//!
//! What it does not do: go on with a receive that broke, receive a ticket for a
//! single blob that is no collection (sendme makes none), and browsers. sendme
//! tells the sender nothing about what was saved.

use std::str::FromStr;
use std::time::Duration;

use bao_tree::io::BaoContentItem;
use bytes::{Bytes, BytesMut};
use iroh::endpoint::Connection;
use iroh::{Endpoint, EndpointAddr, RelayUrl, TransportAddr};
use iroh_blobs::format::collection::CollectionMeta;
use iroh_blobs::get::fsm::{
    self, AtBlobContent, AtBlobHeader, AtBlobHeaderNextError, AtEndBlob, BlobContentNext,
    ConnectedNext, DecodeError, EndBlobNext,
};
use iroh_blobs::hashseq::HashSeq;
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt, ChunkRangesSeq, GetRequest};
use iroh_blobs::ticket::BlobTicket;
use iroh_blobs::{BlobFormat, Hash};
use peerdrop::link::without_secret;
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{Accepted, ActivePath, Cancel, Event, Events, Intent};
use tokio::time::{Instant, timeout};

/// The most files in one receive.
pub const MAX_FILES: usize = 100_000;
/// The most bytes that all their names take.
const MAX_NAMES: u64 = 16 << 20;
/// How long the sender may be silent.
const SILENCE: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 30 });
/// How long the whole list may take, as nobody sees progress before it is here.
const LISTING: Duration = Duration::from_secs(300);
/// How much goes to the destination at once.
const PIECE: usize = 256 * 1024;
/// How often a receive reports progress, at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// Why something could not be done. No variant holds a ticket, a file name or an
/// address.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// What the app gave cannot be sent.
    #[error("{0}")]
    Invalid(&'static str),
    #[error("this is not a sendme ticket")]
    NotATicket,
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    /// The sender is reached only over a relay that the app did not allow.
    #[error("the sender can be reached only over a relay that was not allowed")]
    RelayNotAllowed,
    #[error("the sender could not be reached")]
    Unreachable,
    #[error("the sender was silent for too long")]
    TimedOut,
    #[error("the connection to the sender was lost")]
    ConnectionLost,
    /// It stopped sharing them, or never had them.
    #[error("the sender does not have the files")]
    NotFound,
    #[error("what the sender sent does not match the ticket")]
    Damaged,
    #[error("the sender broke the protocol: {0}")]
    Protocol(&'static str),
    #[error("cancelled")]
    Cancelled,
    /// The destination refused the files before anything moved.
    #[error("declined: {0:?}")]
    Declined(DeclineReason),
    /// The destination could not save.
    #[error("the destination could not save: {0:?}")]
    NotSaved(FailReason),
    /// Of a send: this device could not listen, or no longer can.
    #[error("this device has no network to listen on")]
    NoNetwork,
    #[error("the relay could not be reached")]
    RelayUnreachable,
    #[error("nobody fetched the files in time")]
    NobodyCame,
    /// A source could not be read, or is not what its item says.
    #[error("a source could not be read, or changed")]
    Source,
    /// All of it went out, but some over a connection that broke.
    #[error("nothing shows that all of it arrived, as a connection broke")]
    Unproven,
    /// Whoever has the ticket asked for the same bytes too often.
    #[error("the files were asked for too often")]
    TooMuch,
}

impl From<AtBlobHeaderNextError> for Error {
    fn from(error: AtBlobHeaderNextError) -> Self {
        match error {
            AtBlobHeaderNextError::NotFound { .. } => Self::NotFound,
            _ => Self::ConnectionLost,
        }
    }
}

impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Self {
        match error {
            DecodeError::ParentHashMismatch { .. } | DecodeError::LeafHashMismatch { .. } => {
                Self::Damaged
            }
            DecodeError::ChunkNotFound { .. }
            | DecodeError::ParentNotFound { .. }
            | DecodeError::LeafNotFound { .. } => Self::NotFound,
            _ => Self::ConnectionLost,
        }
    }
}

/// What `sendme send` prints. Whoever has it can fetch the files, so it is a
/// secret while the sender runs.
#[derive(Clone)]
pub struct Ticket(BlobTicket);

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(…)")
    }
}

impl FromStr for Ticket {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let ticket: BlobTicket = text.trim().parse().map_err(|_| Error::NotATicket)?;
        match ticket.format() {
            BlobFormat::HashSeq => Ok(Self(ticket)),
            BlobFormat::Raw => Err(Error::Unsupported("a ticket for a single blob")),
        }
    }
}

impl Ticket {
    /// The secret text, for the receiver. sendme takes it on its command line,
    /// where other programs of that device can read it.
    #[must_use]
    pub fn expose(&self) -> String {
        self.0.to_string()
    }

    /// The relays that the ticket names. [`receive`] uses only those that the
    /// app allows.
    #[must_use]
    pub fn relays(&self) -> Vec<RelayUrl> {
        self.0.addr().relay_urls().cloned().collect()
    }
}

/// Asks the sender of `ticket` for the names and the sizes of its files.
///
/// Of the relays that the ticket names only those in `relays` are used, so an
/// empty list means direct connections. The endpoint is the app's, and one with
/// an address lookup may also ask that where the sender is. A connection that
/// then takes another relay ends with [`Error::RelayNotAllowed`] as soon as that
/// is seen, so a little may have crossed that relay by then, still encrypted.
pub async fn receive(
    endpoint: &Endpoint,
    ticket: &Ticket,
    relays: &[RelayUrl],
    cancel: Cancel,
) -> Result<Incoming, Error> {
    let named = ticket.0.addr();
    let allowed = named.addrs.iter().filter(|addr| permitted(addr, relays));
    let addr = EndpointAddr::from_parts(named.id, allowed.cloned());
    if addr.is_empty() && !named.is_empty() {
        return Err(Error::RelayNotAllowed);
    }
    let dial = endpoint.connect(addr, iroh_blobs::ALPN);
    let conn = match answered(&cancel, dial).await {
        Ok(Ok(conn)) => conn,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        // Nobody answered, so there is no sender yet that could be silent.
        _ => return Err(Error::Unreachable),
    };
    on_allowed_way(&conn, relays)?;
    let listed = timeout(LISTING, listing(&conn, ticket.0.hash(), relays, &cancel)).await;
    let (hashes, files) = listed.map_err(|_| Error::TimedOut)??;
    on_allowed_way(&conn, relays)?;
    Ok(Incoming {
        id: peerdrop::token::new_id(),
        files,
        conn,
        root: ticket.0.hash(),
        hashes,
        cancel,
        relays: relays.to_vec(),
        _endpoint: endpoint.clone(),
    })
}

fn permitted(way: &TransportAddr, relays: &[RelayUrl]) -> bool {
    !matches!(way, TransportAddr::Relay(url) if !relays.contains(url))
}

/// An error when `conn` uses a relay that the app did not allow, which an
/// address lookup or the endpoint's own settings can bring.
fn on_allowed_way(conn: &Connection, relays: &[RelayUrl]) -> Result<(), Error> {
    let paths = conn.paths();
    let ways = paths
        .iter()
        .map(|path| (path.is_selected(), permitted(path.remote_addr(), relays)));
    if only_permitted(&ways.collect::<Vec<_>>()) {
        Ok(())
    } else {
        Err(Error::RelayNotAllowed)
    }
}

/// Whether the open `ways`, each `(selected, permitted)`, keep to what the app
/// allowed. While none is selected, the bytes can be on any of them.
fn only_permitted(ways: &[(bool, bool)]) -> bool {
    let chosen = ways.iter().any(|(selected, _)| *selected);
    ways.iter()
        .all(|(selected, permitted)| *permitted || (chosen && !selected))
}

/// The names in `meta`, which has to hold `count` of them. The number comes
/// first, so that a false one costs no memory.
fn names(meta: &[u8], count: usize) -> Result<CollectionMeta, Error> {
    let malformed = |_| Error::Protocol("malformed names");
    let ((_, said), _) = postcard::take_from_bytes::<([u8; 13], u64)>(meta).map_err(malformed)?;
    if said != count as u64 {
        return Err(Error::Protocol("another number of names than files"));
    }
    let meta: CollectionMeta = postcard::from_bytes(meta).map_err(malformed)?;
    if meta.check_header() {
        Ok(meta)
    } else {
        Err(Error::Protocol("malformed names"))
    }
}

/// `size` as a sender claims it. bao-tree cannot count further than a `usize`
/// before it proves one.
fn countable(size: u64) -> Result<u64, Error> {
    match usize::try_from(size) {
        Ok(_) => Ok(size),
        Err(_) => Err(Error::Unsupported("a file this large on this system")),
    }
}

/// What `work` with the sender gives, unless the app stops it or the sender is
/// silent.
async fn answered<T>(cancel: &Cancel, work: impl Future<Output = T>) -> Result<T, Error> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        done = timeout(SILENCE, work) => done.map_err(|_| Error::TimedOut),
    }
}

/// The hashes of the files, and each as an item. One request brings the list,
/// the names, and the last chunk of every file, which proves its size.
async fn listing(
    conn: &Connection,
    root: Hash,
    relays: &[RelayUrl],
    cancel: &Cancel,
) -> Result<(Vec<Hash>, Vec<Item>), Error> {
    let (all, last) = (ChunkRanges::all, ChunkRanges::last_chunk);
    let wanted = ChunkRangesSeq::from_ranges_infinite([all(), all(), last()]);
    let connected = start(conn, GetRequest::new(root, wanted), cancel).await?;
    let ConnectedNext::StartRoot(at) = connected else {
        return Err(Error::Protocol("no list"));
    };
    // One hash of 32 bytes for the names, then one for each file.
    let most = 32 * (MAX_FILES as u64 + 1);
    let (end, list) = whole(at.next(), most, conn, relays, cancel).await?;
    let list = HashSeq::new(list).ok_or(Error::Protocol("a malformed list"))?;
    let mut hashes = list.iter();
    let of_names = hashes.next().ok_or(Error::Protocol("an empty list"))?;
    let hashes: Vec<Hash> = hashes.collect();
    let EndBlobNext::MoreChildren(at) = end.next() else {
        return Err(Error::Protocol("no names"));
    };
    let (mut end, meta) = whole(at.next(of_names), MAX_NAMES, conn, relays, cancel).await?;
    let meta = names(&meta, hashes.len())?;

    let mut files = Vec::with_capacity(hashes.len());
    let mut total = 0u64;
    for (i, (hash, path)) in hashes.iter().zip(meta.names()).enumerate() {
        if peerdrop::path::check(path).is_err() {
            return Err(Error::Protocol("a file name that is not allowed"));
        }
        let EndBlobNext::MoreChildren(at) = end.next() else {
            return Err(Error::Protocol("a file is missing"));
        };
        let (mut at, size) = answered(cancel, at.next(*hash).next()).await??;
        let size = countable(size)?;
        end = loop {
            match answered(cancel, at.next()).await? {
                BlobContentNext::More((next, piece)) => {
                    piece?;
                    on_allowed_way(conn, relays)?;
                    at = next;
                }
                BlobContentNext::Done(end) => break end,
            }
        };
        total = total
            .checked_add(size)
            .ok_or(Error::Protocol("impossible sizes"))?;
        files.push(Item {
            id: i.to_string(),
            kind: ItemKind::File,
            path: Some(path.clone()),
            size: Some(size),
            blake3: Some(hash.to_hex().to_string()),
            ..Item::default()
        });
    }
    Ok((hashes, files))
}

async fn start(
    conn: &Connection,
    request: GetRequest,
    cancel: &Cancel,
) -> Result<ConnectedNext, Error> {
    let at = fsm::start(conn.clone(), request, Default::default());
    let at = answered(cancel, at.next()).await?;
    let at = at.map_err(|_| Error::ConnectionLost)?;
    let connected = answered(cancel, at.next()).await?;
    connected.map_err(|_| Error::ConnectionLost)
}

/// A blob of at most `most` bytes, in memory.
async fn whole(
    at: AtBlobHeader,
    most: u64,
    conn: &Connection,
    relays: &[RelayUrl],
    cancel: &Cancel,
) -> Result<(AtEndBlob, Bytes), Error> {
    let (mut at, size) = answered(cancel, at.next()).await??;
    if size > most {
        return Err(Error::Protocol("a list that is too long"));
    }
    let mut bytes = BytesMut::new();
    loop {
        match answered(cancel, at.next()).await? {
            BlobContentNext::More((next, piece)) => {
                if let BaoContentItem::Leaf(leaf) = piece? {
                    bytes.extend_from_slice(&leaf.data);
                }
                on_allowed_way(conn, relays)?;
                at = next;
            }
            BlobContentNext::Done(end) => return Ok((end, bytes.freeze())),
        }
    }
}

/// One item of a receive.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Received {
    /// The item's path as the sender named it. Untrusted.
    pub path: Option<String>,
    pub result: ItemResult,
}

/// How a receive ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReceiveReport {
    pub items: Vec<Received>,
    pub error: Option<Error>,
    /// The way the bytes took.
    pub path: Option<ActivePath>,
}

impl ReceiveReport {
    /// Whether every item is here.
    #[must_use]
    pub fn arrived(&self) -> bool {
        self.error.is_none() && self.items.iter().all(|i| i.result.arrived())
    }
}

/// The files of a sender, before any of them was fetched. Dropping it ends the
/// connection.
pub struct Incoming {
    /// A new id for this receive, as for destinations that name one.
    pub id: String,
    /// Each item's id is its place here, so an app must not change the list.
    files: Vec<Item>,
    conn: Connection,
    root: Hash,
    hashes: Vec<Hash>,
    cancel: Cancel,
    relays: Vec<RelayUrl>,
    /// The connection ends with the last handle to its endpoint.
    _endpoint: Endpoint,
}

impl std::fmt::Debug for Incoming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Incoming({} files)", self.files.len())
    }
}

impl Incoming {
    /// What the sender has. The names are its word; the sizes and hashes are
    /// proven. To take only some, name their ids in `Accepted::items`.
    #[must_use]
    pub fn files(&self) -> &[Item] {
        &self.files
    }

    /// Fetches the files that `accepted` takes into its destination.
    ///
    /// The `cancel` of `accepted`, and the one given to [`receive`], stop it.
    /// Pausing, or cancelling single items, has no effect.
    /// Dropping this future instead closes the connection, but leaves the
    /// destination's unfinished files.
    pub async fn accept(self, accepted: Accepted) -> ReceiveReport {
        let destination = accepted.destination.as_ref();
        let mut take = self.files.clone();
        accepted.select(&mut take);
        let mut items: Vec<Received> = self
            .files
            .iter()
            .map(|item| Received {
                path: item.path.clone(),
                result: ItemResult::new(&item.id, Status::Skipped),
            })
            .collect();
        for item in &take {
            items[index(item)].result = ItemResult::failed(&item.id, FailReason::NotReceived);
        }

        let mut path = None;
        let mut error = if take.is_empty() {
            None
        } else {
            match destination.prepare(&take).await {
                Ok(()) => {
                    let work = self.fetch(&accepted, &take, &mut items, &mut path);
                    work.await.err()
                }
                Err(reason) => Some(Error::Declined(reason)),
            }
        };
        self.conn.close(0u32.into(), b"");

        // Nothing unfinished is left, and the destination hears the end once.
        destination.discard_partials().await;
        if error == Some(Error::Cancelled) {
            for item in &take {
                let result = &mut items[index(item)].result;
                // One that could not be saved keeps its own reason.
                if result.reason == Some(FailReason::NotReceived) {
                    *result = ItemResult::new(&item.id, Status::Cancelled);
                }
            }
        }
        let whole = error.is_none() && take.iter().all(|i| items[index(i)].result.arrived());
        if let Err(reason) = destination.finish(whole).await {
            for item in items.iter_mut().filter(|i| i.result.arrived()) {
                item.result = ItemResult::failed(&item.result.id, reason);
            }
            error = Some(Error::NotSaved(reason));
        }
        ReceiveReport { items, error, path }
    }

    async fn fetch(
        &self,
        accepted: &Accepted,
        take: &[Item],
        items: &mut [Received],
        path: &mut Option<ActivePath>,
    ) -> Result<(), Error> {
        let mut wanted = GetRequest::builder();
        for item in take {
            // The names are child 0.
            wanted = wanted.child(index(item) as u64 + 1, ChunkRanges::all());
        }
        let total = take.iter().filter_map(|i| i.size).sum();
        let mut progress = Progress {
            events: &accepted.events,
            conn: &self.conn,
            path,
            done: 0,
            total,
            shown: Instant::now(),
        };
        accepted.events.emit(Event::Accepted);
        progress.say();
        let started = start(&self.conn, wanted.build(self.root), &self.cancel);
        let ConnectedNext::StartChild(mut at) = self.unless(accepted, started).await? else {
            return Err(Error::Protocol("no files"));
        };
        let mut left = take.iter();
        while let Some(item) = left.next() {
            let i = index(item);
            // The list itself is 0, and the names are 1.
            if at.offset() != i as u64 + 2 {
                return Err(Error::Protocol("files out of order"));
            }
            let header = answered(&self.cancel, at.next(self.hashes[i]).next());
            let (content, size) = self.unless(accepted, header).await??;
            if Some(size) != item.size {
                return Err(Error::Damaged);
            }
            let end = self.save(accepted, item, content, &mut progress).await;
            let (end, result) = match end {
                Ok(saved) => saved,
                Err(error) => {
                    if let Error::NotSaved(reason) = error {
                        items[i].result = ItemResult::failed(&item.id, reason);
                    }
                    return Err(error);
                }
            };
            items[i].result = result;
            match end.next() {
                EndBlobNext::MoreChildren(next) => at = next,
                EndBlobNext::Closing(_) if left.len() == 0 => break,
                EndBlobNext::Closing(_) => return Err(Error::Protocol("a file is missing")),
            }
        }
        Ok(())
    }

    /// `work`, which this receive's own cancel already stops, unless the app
    /// uses the one of its answer.
    async fn unless<T>(
        &self,
        accepted: &Accepted,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        tokio::select! {
            biased;
            () = accepted.cancel.cancelled() => Err(Error::Cancelled),
            done = work => done,
        }
    }

    /// Writes one file, and names it only once all of it was checked.
    async fn save(
        &self,
        accepted: &Accepted,
        item: &Item,
        mut at: AtBlobContent,
        progress: &mut Progress<'_>,
    ) -> Result<(AtEndBlob, ItemResult), Error> {
        let opened = accepted.destination.open(item, 0).await;
        let mut writer = opened.map_err(Error::NotSaved)?;
        let mut piece = BytesMut::with_capacity(PIECE);
        let written = loop {
            // A cancel ends only the wait for the sender, never a write.
            let next = answered(&self.cancel, at.next());
            let (next, got) = match self.unless(accepted, next).await {
                Ok(BlobContentNext::More((next, Ok(got)))) => {
                    if let Err(error) = on_allowed_way(&self.conn, &self.relays) {
                        break Err(error);
                    }
                    (next, got)
                }
                Ok(BlobContentNext::More((_, Err(error)))) => break Err(error.into()),
                Ok(BlobContentNext::Done(end)) => break Ok(end),
                Err(error) => break Err(error),
            };
            at = next;
            if let BaoContentItem::Leaf(leaf) = got {
                progress.to(progress.done + leaf.data.len() as u64);
                piece.extend_from_slice(&leaf.data);
                if piece.len() >= PIECE
                    && let Err(reason) = writer.write(piece.split().freeze()).await
                {
                    break Err(Error::NotSaved(reason));
                }
            }
        };
        let written = match written {
            Ok(end) if piece.is_empty() => Ok(end),
            Ok(end) => match writer.write(piece.freeze()).await {
                Ok(()) => Ok(end),
                Err(reason) => Err(Error::NotSaved(reason)),
            },
            Err(error) => Err(error),
        };
        match written {
            Ok(end) => Ok((end, writer.commit(Intent::default()).await)),
            Err(error) => {
                writer.discard().await;
                Err(error)
            }
        }
    }
}

/// An id is its item's place.
fn index(item: &Item) -> usize {
    item.id.parse().expect("this crate numbered the items")
}

struct Progress<'a> {
    events: &'a Events,
    conn: &'a Connection,
    path: &'a mut Option<ActivePath>,
    done: u64,
    total: u64,
    shown: Instant,
}

impl Progress<'_> {
    /// Forward only, as bytes that go again would lead back.
    fn to(&mut self, done: u64) {
        self.done = done.clamp(self.done, self.total);
        if self.done == self.total || self.shown.elapsed() >= PROGRESS_EVERY {
            self.say();
        }
    }

    fn say(&mut self) {
        self.shown = Instant::now();
        let paths = self.conn.paths();
        let now = paths.iter().find(|path| path.is_selected());
        let now = now.and_then(|path| match path.remote_addr() {
            TransportAddr::Ip(addr) => Some(ActivePath::Direct(*addr)),
            TransportAddr::Relay(url) => Some(ActivePath::Relay(without_secret(url))),
            _ => None,
        });
        if let Some(way) = &now
            && now != *self.path
        {
            self.events.emit(Event::Path(way.clone()));
            *self.path = now;
        }
        self.events.emit(Event::Progress {
            done: self.done,
            total: Some(self.total),
        });
    }
}

mod send;

pub use send::{Offer, SendReport, Sent, offer};

#[cfg(test)]
mod send_tests;
#[cfg(test)]
mod tests;
