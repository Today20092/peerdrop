//! Files to a paired device. Only that device gets the payload, if any.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerdrop::wire::{FailReason, Item, ItemKind};
use peerdrop::{ActivePath, Cancel, Event, Events, Outgoing, SendEnd, Source, SourceReader, path};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::link::SETUP;
use crate::receive::unpaired;
use crate::run::{PER_IP, make_room};
use crate::{Error, Host, KdeConnect, Link, MAX_FILES, PROGRESS_EVERY, net, tls, wire};

const CHUNK: usize = 64 * 1024;
/// How long the device may take once the connection that carried the offer is
/// gone. It can have heard the offer, and be on its way.
const AFTER: Duration = Duration::from_secs(10);

/// How one file of a send ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: String,
    pub path: Option<String>,
    /// At best [`SendEnd::Unconfirmed`]: KDE Connect has no receipt.
    pub end: SendEnd,
}

/// How a send ended, file by file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendReport {
    pub items: Vec<Sent>,
    /// Someone here stopped it. What went over by then stays there.
    pub cancelled: bool,
    /// The first thing that went wrong.
    pub error: Option<Error>,
}

impl SendReport {
    pub(crate) fn new(items: &[Outgoing]) -> Self {
        let items = items.iter().map(|outgoing| Sent {
            id: outgoing.item.id.clone(),
            path: outgoing.item.path.clone(),
            end: SendEnd::NotDelivered,
        });
        Self {
            items: items.collect(),
            cancelled: false,
            error: None,
        }
    }
}

/// One file to send.
pub(crate) struct File {
    item: Item,
    name: String,
    source: Source,
    size: u64,
}

/// What KDE Connect can carry, or why not, before anybody is contacted.
pub(crate) fn files(items: &[Outgoing]) -> Result<Vec<File>, Error> {
    if items.is_empty() || items.len() > MAX_FILES {
        return Err(Error::Unsupported("no files, or too many"));
    }
    let mut names = HashSet::new();
    let mut total = 0u64;
    let files = items.iter().map(|outgoing| {
        let item = &outgoing.item;
        let (ItemKind::File, Some(source)) = (item.kind, &outgoing.source) else {
            return Err(Error::Unsupported("folders, links and texts"));
        };
        let size = item.size;
        let size = size.ok_or(Error::Unsupported("a file of unknown size"))?;
        let sum = total.checked_add(size);
        total = sum.ok_or(Error::Unsupported("sizes that do not add up"))?;
        let name = item.path.clone().unwrap_or_default();
        if name.contains('/') {
            return Err(Error::Unsupported("a file in a folder"));
        }
        if path::check(&name).is_err() || !names.insert(name.clone()) {
            let why = "a file name that is unsafe or twice there";
            return Err(Error::Unsupported(why));
        }
        Ok(File {
            item: item.clone(),
            name,
            source: source.clone(),
            size,
        })
    });
    files.collect()
}

/// What to send to whom.
pub(crate) struct Job {
    pub id: String,
    pub files: Vec<File>,
    pub report: SendReport,
    pub cancel: Cancel,
    pub events: Events,
    pub reply: oneshot::Sender<SendReport>,
}

/// Sends until all is over, someone here stops it, or nobody waits for it.
pub(crate) async fn run(
    local: KdeConnect,
    host: Arc<dyn Host>,
    link: Link,
    stop: Cancel,
    job: Job,
) {
    let Job {
        id,
        files,
        mut report,
        cancel,
        events,
        mut reply,
    } = job;
    let device = link.seen.clone();
    let mut sending = Sending {
        local,
        id,
        total: files.iter().map(|file| file.size).sum(),
        count: files.len(),
        events,
        accepted: false,
        done: 0,
        told: None,
    };
    let over = tokio::select! {
        biased;
        () = stop.cancelled() => true,
        () = cancel.cancelled() => true,
        () = reply.closed() => true,
        () = unpaired(&host, &device) => true,
        () = sending.run(link, &files, &mut report) => false,
    };
    if over {
        report.cancelled = true;
        for sent in &mut report.items {
            if sent.end == SendEnd::NotDelivered {
                sent.end = SendEnd::Cancelled;
            }
        }
    }
    let _ = reply.send(report);
}

struct Sending {
    local: KdeConnect,
    id: String,
    total: u64,
    count: usize,
    events: Events,
    /// The device came for a file, so nobody there has to answer any more.
    accepted: bool,
    done: u64,
    told: Option<Instant>,
}

impl Sending {
    async fn run(&mut self, link: Link, files: &[File], report: &mut SendReport) {
        self.events.emit(Event::Offered);
        let mut link = Some(link);
        for (n, file) in files.iter().enumerate() {
            // The device can have connected anew since the last file.
            let on = match link.take() {
                Some(link) => Ok(link),
                None => self.local.link(&self.id).await,
            };
            let end = &mut report.items[n].end;
            let done = match on {
                Ok(link) => self.file(link, file, end).await,
                Err(error) => Err(error),
            };
            if let Err(error) = done {
                // It may have no room for this one and take the next. After the
                // others, nothing would change for the next one.
                let on = error == Error::Network;
                report.error.get_or_insert(error);
                if !on {
                    return;
                }
            }
        }
        if report.error.is_none() {
            self.events.emit(Event::AllSent);
        }
    }

    async fn file(&mut self, link: Link, file: &File, end: &mut SendEnd) -> Result<(), Error> {
        let Ok(mut reader) = file.source.open().await else {
            *end = SendEnd::Failed(FailReason::NotReceived);
            return Err(Error::Source);
        };
        let (listener, port) = if file.size == 0 {
            // KDE Connect makes an empty file from its offer. A port here
            // could already belong to the next file when the person answers.
            self.give(&mut reader, file, &mut tokio::io::sink(), end)
                .await?;
            (None, None)
        } else {
            let listener = net::payload(&self.local, link.at).await;
            let listener = listener.map_err(|error| Error::Listen(error.kind()))?;
            let port = listener.local_addr().map_err(|_| Error::Network)?.port();
            (Some(listener), Some(port))
        };
        let offer = wire::share(&file.name, file.size, port, self.count, self.total);
        link.out.send(offer).await.map_err(|_| Error::Network)?;
        let Some(listener) = listener else {
            *end = SendEnd::Unconfirmed;
            return Ok(());
        };
        let mut stream = self.taken(listener, &link).await?;
        if !self.accepted {
            self.accepted = true;
            let to = link.seen.addr;
            self.events.emit(Event::Path(ActivePath::Direct(to)));
            self.events.emit(Event::Accepted);
        }
        self.give(&mut reader, file, &mut stream, end).await?;
        // Every byte is out. Whatever comes now, the device may have it all.
        *end = SendEnd::Unconfirmed;
        // It closes once it has read everything. Closing first could cut it off.
        let idle = self.local.net.idle;
        let _ = timeout(idle, stream.shutdown()).await;
        let rest = async { while stream.read(&mut [0; 256]).await.is_ok_and(|n| n > 0) {} };
        let _ = timeout(idle, rest).await;
        Ok(())
    }

    /// Waits for the device at the file's port. Nobody else gets the file, nor
    /// ends the wait.
    async fn taken(
        &self,
        listener: TcpListener,
        link: &Link,
    ) -> Result<TlsStream<TcpStream>, Error> {
        let config = self.local.shared.identity.server_config()?;
        let net = &self.local.net;
        // The person there may have to answer first.
        let wait = if self.accepted {
            net.idle
        } else {
            net.ask + AFTER
        };
        let coming = async {
            let mut pending = VecDeque::new();
            let mut setups = JoinSet::<Option<TlsStream<TcpStream>>>::new();
            loop {
                let accepted = tokio::select! {
                    Some(done) = setups.join_next() => {
                        if let Ok(Some(stream)) = done
                            && tls::is_from(stream.get_ref().1.peer_certificates(), &link.seen)
                        {
                            return stream;
                        }
                        continue;
                    }
                    accepted = listener.accept() => accepted,
                };
                let Ok((tcp, addr)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if addr.ip().to_canonical() != link.seen.addr.ip().to_canonical() {
                    continue;
                }
                let accept = TlsAcceptor::from(config.clone()).accept(tcp);
                make_room(&mut pending, PER_IP);
                pending.push_back(
                    setups.spawn(async move { timeout(SETUP, accept).await.ok()?.ok() }),
                );
            }
        };
        let too_late = async {
            tokio::select! {
                () = tokio::time::sleep(wait) => Error::Timeout,
                () = async {
                    link.gone.cancelled().await;
                    tokio::time::sleep(AFTER).await;
                } => Error::Network,
            }
        };
        tokio::select! {
            stream = coming => Ok(stream),
            error = too_late => Err(error),
        }
    }

    /// Writes the file. Its last bytes wait until it proved to be what it said,
    /// so a wrong one never arrives whole.
    async fn give(
        &mut self,
        reader: &mut SourceReader,
        file: &File,
        stream: &mut (impl AsyncWrite + Unpin),
        end: &mut SendEnd,
    ) -> Result<(), Error> {
        let mut left = file.size;
        let mut hasher = blake3::Hasher::new();
        loop {
            let most = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
            let mut chunk = vec![0; most];
            let read = async {
                let n = reader.read(&mut chunk).await?;
                let longer = n as u64 == left && reader.read(&mut [0]).await? > 0;
                std::io::Result::Ok((n, longer || n == 0 && left > 0))
            };
            let Ok((n, false)) = read.await else {
                *end = SendEnd::Failed(FailReason::NotReceived);
                return Err(Error::Source);
            };
            chunk.truncate(n);
            hasher.update(&chunk);
            left -= n as u64;
            if left == 0
                && let Some(wanted) = &file.item.blake3
                && *wanted != hasher.finalize().to_hex().as_str()
            {
                *end = SendEnd::Failed(FailReason::HashMismatch);
                return Err(Error::Source);
            }
            let write = async {
                stream.write_all(&chunk).await?;
                stream.flush().await
            };
            let written = timeout(self.local.net.idle, write).await;
            written
                .map_err(|_| Error::Timeout)?
                .map_err(|_| Error::Network)?;
            self.progress(n as u64);
            if left == 0 {
                return Ok(());
            }
        }
    }

    fn progress(&mut self, bytes: u64) {
        self.done += bytes;
        if self.done == self.total || self.told.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) {
            self.told = Some(Instant::now());
            self.events.emit(Event::Progress {
                done: self.done,
                total: Some(self.total),
            });
        }
    }
}
