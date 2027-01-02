//! Files that a paired device sends. KDE Connect offers each file on its own,
//! with the number and size of all of them, so the person here is asked once,
//! about the first one. One task asks, fetches and cleans up.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerdrop::token::new_id;
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{Accepted, ActivePath, Cancel, Canceller, Destination, Event, Events, Intent};
use rustls::pki_types::ServerName;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::link::SETUP;
use crate::wire::Share;
use crate::{Error, Host, KdeConnect, Offer, PROGRESS_EVERY, Seen, tls};

const CHUNK: usize = 64 * 1024;
/// What a sender must move in each idle period, but for the rest of a file.
const LEAST: u64 = 16 * 1024;
/// How long to look whether a file goes on after its last byte.
const LONGER: Duration = Duration::from_millis(200);
/// How soon a transfer notices that the pairing is over.
const PAIRED_EVERY: Duration = Duration::from_millis(500);

/// How one file of a receive ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// The id it had in [`Host::arriving`].
    pub id: String,
    /// The name as offered. Untrusted.
    pub path: Option<String>,
    pub result: ItemResult,
}

/// How a receive ended, file by file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReceiveReport {
    pub device: Seen,
    /// The files that were named. With fewer than [`Offer::count`], the device
    /// never named the others.
    pub items: Vec<Received>,
    /// Files past the count that the yes was for. None of them was taken. There
    /// can have been more.
    pub refused: usize,
    /// Someone here stopped it. What was saved by then stays.
    pub cancelled: bool,
    /// The first thing that went wrong.
    pub error: Option<Error>,
}

/// What one question is about, and how the run reaches its task.
pub(crate) struct Batch {
    pub local: KdeConnect,
    pub host: Arc<dyn Host>,
    pub device: Seen,
    pub first: Share,
    /// The next files. Closed here once the last file is over the network: what
    /// comes after that is a new offer.
    pub more: mpsc::Receiver<Share>,
    /// The connection to the device closed.
    pub gone: Cancel,
    /// The run stops.
    pub stop: Cancel,
}

/// Returns once the device is not paired any more.
pub(crate) async fn unpaired(host: &Arc<dyn Host>, device: &Seen) {
    while host.paired(&device.id).as_ref() == Some(&device.fingerprint) {
        tokio::time::sleep(PAIRED_EVERY).await;
    }
}

/// Someone here ended it. Polled no more after it is over.
type Over<'a> = Pin<&'a mut (dyn Future<Output = ()> + Send)>;

/// Someone here ended it, in the middle of a file.
struct Stopped;

fn item(n: usize, share: &Share) -> Item {
    Item {
        id: n.to_string(),
        kind: ItemKind::File,
        path: Some(share.name.clone()),
        size: Some(share.size),
        ..Item::default()
    }
}

pub(crate) async fn run(mut batch: Batch) {
    let offer = Offer {
        id: new_id(),
        device: batch.device.clone(),
        first: item(0, &batch.first),
        count: batch.first.count,
        total: batch.first.total,
    };
    let gone = Canceller::default();
    let ask = batch.host.incoming(offer.clone(), gone.token());
    let answer = tokio::select! {
        biased;
        () = batch.stop.cancelled() => None,
        () = batch.gone.cancelled() => None,
        () = unpaired(&batch.host, &batch.device) => None,
        answer = tokio::time::timeout(batch.local.net.ask, ask) => Some(answer),
    };
    match answer {
        Some(Ok(Ok(accepted))) => {
            let report = receive(&mut batch, &offer, accepted).await;
            batch.host.finished(offer.id, report);
        }
        Some(_) => {
            batch.more.close();
            gone.cancel();
            let refusing = async {
                refuse(&batch.local, &batch.device, &batch.first).await;
                while let Some(share) = batch.more.recv().await {
                    refuse(&batch.local, &batch.device, &share).await;
                }
            };
            // All queued refusals share one setup deadline.
            tokio::select! {
                biased;
                () = batch.stop.cancelled() => {}
                () = batch.gone.cancelled() => {}
                () = unpaired(&batch.host, &batch.device) => {}
                () = tokio::time::sleep(SETUP.min(batch.local.net.idle)) => {}
                () = refusing => {}
            }
        }
        None => gone.cancel(),
    }
}

/// Comes for a file and leaves without it. The protocol has no other no, and
/// KDE Connect 25.12.3 offers nothing else while a file waits.
pub(crate) async fn refuse(local: &KdeConnect, device: &Seen, share: &Share) {
    let _ = connect(local, device, share).await;
}

/// What happens after the yes.
async fn receive(batch: &mut Batch, offer: &Offer, accepted: Accepted) -> ReceiveReport {
    let Accepted {
        items,
        destination,
        cancel,
        events,
        ..
    } = accepted;
    let selected = items.map(|ids| ids.into_iter().collect::<HashSet<_>>());
    let (stop, host, device) = (batch.stop.clone(), batch.host.clone(), &offer.device);
    let over = async {
        tokio::select! {
            () = stop.cancelled() => {}
            () = cancel.cancelled() => {}
            () = batch.gone.cancelled() => {}
            () = unpaired(&host, device) => {}
        }
    };
    tokio::pin!(over);
    let mut report = ReceiveReport {
        device: device.clone(),
        items: Vec::new(),
        refused: 0,
        cancelled: false,
        error: None,
    };
    events.emit(Event::Path(ActivePath::Direct(device.addr)));
    events.emit(Event::Accepted);
    let mut progress = Progress {
        events,
        total: offer.total,
        done: 0,
        told: None,
    };
    let mut left = offer.total;
    let mut next = Some(batch.first.clone());
    for n in 0..offer.count {
        let share = match next.take() {
            Some(first) => first,
            None => tokio::select! {
                biased;
                // The yes ends with the connection.
                () = batch.gone.cancelled() => {
                    report.error.get_or_insert(Error::Network);
                    break;
                }
                () = &mut over => {
                    report.cancelled = true;
                    break;
                }
                share = batch.more.recv() => match share {
                    Some(share) => share,
                    None => break,
                },
                () = tokio::time::sleep(batch.local.net.idle) => {
                    report.error.get_or_insert(Error::Timeout);
                    break;
                }
            },
        };
        let item = item(n, &share);
        host.arriving(&offer.id, &item);
        let mut push = |result| {
            report.items.push(Received {
                id: item.id.clone(),
                path: item.path.clone(),
                result,
            });
        };
        // The yes ends at the size that it was for.
        let Some(rest) = left.checked_sub(share.size) else {
            push(ItemResult::failed(&item.id, FailReason::TooLarge));
            report.error.get_or_insert(Error::TooMuch);
            break;
        };
        left = rest;
        let fetch = Fetch {
            local: &batch.local,
            device,
            item: &item,
            share: &share,
            destination: &*destination,
            skip: selected.as_ref().is_some_and(|ids| !ids.contains(&item.id)),
        };
        let last = (n + 1 == offer.count).then_some(&mut batch.more);
        match fetch.run(last, over.as_mut(), &mut progress).await {
            Ok((result, error)) => {
                push(result);
                report.error = report.error.take().or(error);
            }
            Err(Stopped) if batch.gone.is_cancelled() => {
                push(ItemResult::failed(&item.id, FailReason::NotReceived));
                report.error.get_or_insert(Error::Network);
                break;
            }
            Err(Stopped) => {
                push(ItemResult::new(&item.id, Status::Cancelled));
                report.cancelled = true;
                break;
            }
        }
    }
    batch.more.close();
    while batch.more.try_recv().is_ok() {
        report.refused += 1;
    }
    let arrived = report
        .items
        .iter()
        .all(|item| item.result.arrived() || item.result.status == Status::Skipped);
    destination.discard_partials().await;
    let whole = arrived && report.items.len() == offer.count;
    if let Err(reason) = destination.finish(whole).await {
        for item in report.items.iter_mut().filter(|i| i.result.arrived()) {
            item.result = ItemResult::failed(&item.id, reason);
        }
    }
    report
}

struct Progress {
    events: Events,
    total: u64,
    done: u64,
    told: Option<Instant>,
}

impl Progress {
    fn add(&mut self, bytes: u64) {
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

/// One file to fetch.
struct Fetch<'a> {
    local: &'a KdeConnect,
    device: &'a Seen,
    item: &'a Item,
    share: &'a Share,
    destination: &'a dyn Destination,
    skip: bool,
}

impl Fetch<'_> {
    /// Fetches and saves the file. `last` is closed once its bytes are here.
    async fn run(
        &self,
        last: Option<&mut mpsc::Receiver<Share>>,
        mut over: Over<'_>,
        progress: &mut Progress,
    ) -> Result<(ItemResult, Option<Error>), Stopped> {
        let id = &self.item.id;
        let failed = |reason, error| Ok((ItemResult::failed(id, reason), error));
        // Room first: the device hears of a yes by the connection.
        let refused = if self.skip {
            Some(ItemResult::new(id, Status::Skipped))
        } else {
            let prepared = self.destination.prepare(std::slice::from_ref(self.item));
            prepared.await.err().map(|reason| {
                let why = match reason {
                    DeclineReason::StorageFull => FailReason::StorageFull,
                    DeclineReason::TooLarge => FailReason::TooLarge,
                    _ => FailReason::NotSaved,
                };
                ItemResult::failed(id, why)
            })
        };
        if let Some(result) = refused {
            if let Some(last) = last {
                last.close();
            }
            // So that the next file comes.
            tokio::select! {
                biased;
                () = &mut over => return Err(Stopped),
                () = refuse(self.local, self.device, self.share) => {}
            }
            return Ok((result, None));
        }
        let connected = tokio::select! {
            biased;
            () = &mut over => return Err(Stopped),
            stream = connect(self.local, self.device, self.share) => stream,
        };
        let mut stream = match connected {
            Ok(stream) => stream,
            // Nothing would come from there, and the sender may not wait.
            Err(_) if self.share.size == 0 => None,
            Err(error) => return failed(FailReason::NotReceived, Some(error)),
        };
        let mut writer = match self.destination.open(self.item, 0).await {
            Ok(writer) => writer,
            Err(reason) => return failed(reason, None),
        };
        let (size, idle) = (self.share.size, self.local.net.idle);
        let mut left = size;
        let mut owed = LEAST.min(size);
        let mut until = tokio::time::Instant::now() + idle;
        let wrong = loop {
            // Never more than was offered.
            let most = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
            if most == 0 {
                break None;
            }
            let Some(stream) = stream.as_mut() else {
                break Some((FailReason::NotReceived, Some(Error::Network)));
            };
            let mut chunk = vec![0; most];
            let read = tokio::select! {
                biased;
                () = &mut over => {
                    writer.discard().await;
                    return Err(Stopped);
                }
                read = tokio::time::timeout_at(until, stream.read(&mut chunk)) => read,
            };
            let n = match read {
                Ok(Ok(n)) if n > 0 => n,
                Ok(_) => break Some((FailReason::NotReceived, Some(Error::Network))),
                Err(_) => break Some((FailReason::NotReceived, Some(Error::Timeout))),
            };
            chunk.truncate(n);
            let writing = tokio::time::Instant::now();
            if let Err(reason) = writer.write(chunk.into()).await {
                break Some((reason, None));
            }
            let n = n as u64;
            left -= n;
            progress.add(n);
            // Time that the destination took is not the sender's.
            until += writing.elapsed();
            owed = owed.saturating_sub(n);
            if owed == 0 {
                owed = LEAST.min(left);
                until = tokio::time::Instant::now() + idle;
            }
        };
        let wrong = match (wrong, stream.as_mut()) {
            (None, Some(stream)) => {
                let more = tokio::time::timeout(LONGER, stream.read(&mut [0])).await;
                let longer = matches!(more, Ok(Ok(n)) if n > 0);
                longer.then_some((FailReason::NotReceived, Some(Error::TooMuch)))
            }
            (wrong, _) => wrong,
        };
        // Before the sender hears that it can go on, and before the save, which
        // can take long: its next offer is a new one.
        if let Some(last) = last {
            last.close();
        }
        drop(stream);
        if let Some((reason, error)) = wrong {
            writer.discard().await;
            return failed(reason, error);
        }
        let mut result = writer.commit(Intent::default()).await;
        result.id.clone_from(id);
        Ok((result, None))
    }
}

/// Connects to where the device offers the file. `None`: an empty file
/// without such a place.
async fn connect(
    local: &KdeConnect,
    device: &Seen,
    share: &Share,
) -> Result<Option<TlsStream<TcpStream>>, Error> {
    let Some(port) = share.port else {
        return Ok(None);
    };
    let addr = SocketAddr::new(device.addr.ip(), port);
    let config = local.shared.identity.client_config()?;
    let connect = async {
        let tcp = TcpStream::connect(addr).await?;
        let name = ServerName::IpAddress(addr.ip().into());
        TlsConnector::from(config).connect(name, tcp).await
    };
    let stream = tokio::time::timeout(SETUP, connect).await;
    let stream = stream
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Network)?;
    // Another program can have the port by now.
    if !tls::is_from(stream.get_ref().1.peer_certificates(), device) {
        return Err(Error::WrongDevice);
    }
    Ok(Some(stream))
}
