//! The sending side: `/register` and `/info` for discovery, and the upload API.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use n0_future::task::AbortOnDropHandle;
use n0_future::{BufferedStreamExt, StreamExt};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind};
use peerdrop::{ActivePath, Cancel, Event, Events, Outgoing, SendEnd, Source, SourceReader, path};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::tls::fingerprint_of;
use crate::wire::{API, Info, encode};
use crate::{Error, LocalSend, MAX_FILES, PROGRESS_EVERY, Peer, Profile, Seen, lock};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the person on the other device may take to choose. A receiver built
/// from this crate gives them 3 minutes; another program may give more.
const CHOOSE_WAIT: Duration = Duration::from_secs(11 * 60);
/// How long a cancel may take to reach the device.
const CANCEL_WAIT: Duration = Duration::from_secs(5);
/// Files uploading at once, each on its own connection.
const UPLOADS_AT_ONCE: usize = 4;
const MAX_ANSWER: usize = 4 << 20;
const CHUNK: usize = 256 * 1024;
/// The longest session id or token that a receiver may hand out: they go into
/// the path of every upload.
const MAX_SECRET: usize = 256;

/// How one file of a send ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: String,
    pub path: Option<String>,
    /// Never [`SendEnd::Saved`]: LocalSend's 200 proves receipt only.
    pub end: SendEnd,
}

/// How a send ended, file by file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendReport {
    pub items: Vec<Sent>,
    /// The person on the other device said no.
    pub declined: Option<DeclineReason>,
    /// Someone stopped it, here or there. What arrived by then stays.
    pub cancelled: bool,
    pub error: Option<Error>,
}

type Body = UnsyncBoxBody<Bytes, std::io::Error>;
type Sender = hyper::client::conn::http1::SendRequest<Body>;

fn full(bytes: Vec<u8>) -> Body {
    Full::new(Bytes::from(bytes))
        .map_err(|never| match never {})
        .boxed_unsync()
}

/// Requests to one device over connections it keeps open between them. Dropping
/// it closes them all.
struct Client {
    peer: Peer,
    tls: tokio_rustls::TlsConnector,
    idle: Mutex<Vec<Sender>>,
    connections: Mutex<JoinSet<()>>,
    /// Of the certificate that the last connection showed.
    shown: Mutex<String>,
}

/// A request that failed, and whether the device may have got it.
struct Lost {
    sent: bool,
    error: Error,
}

impl Client {
    /// `pinned: false` takes any certificate, for a first contact.
    fn new(local: &LocalSend, peer: &Peer, pinned: bool) -> Result<Arc<Self>, Error> {
        let pin = pinned.then_some(peer.fingerprint.as_str());
        Ok(Arc::new(Self {
            peer: peer.clone(),
            tls: local.shared.identity.client_config(pin)?.into(),
            idle: Mutex::default(),
            connections: Mutex::default(),
            shown: Mutex::default(),
        }))
    }

    async fn dial(&self) -> Result<Sender, Error> {
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(self.peer.addr))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Network)?;
        let _ = tcp.set_nodelay(true);
        let name = rustls::pki_types::ServerName::IpAddress(self.peer.addr.ip().into());
        let tls = timeout(CONNECT_TIMEOUT, self.tls.connect(name, tcp))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| {
                let cause = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>());
                match cause {
                    // What answered is not TLS: LocalSend with encryption off.
                    Some(rustls::Error::InvalidMessage(_)) => Error::NotEncrypted,
                    Some(rustls::Error::InvalidCertificate(
                        rustls::CertificateError::ApplicationVerificationFailure,
                    )) => Error::WrongDevice,
                    _ => Error::Network,
                }
            })?;
        if let Some(cert) = tls.get_ref().1.peer_certificates().and_then(<[_]>::first) {
            *lock(&self.shown) = fingerprint_of(cert);
        }
        let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(|_| Error::Network)?;
        lock(&self.connections).spawn(async move {
            let _ = connection.await;
        });
        Ok(sender)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Body,
        length: u64,
    ) -> Result<Response<Incoming>, Lost> {
        let unsent = |error| Lost { sent: false, error };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, self.peer.addr.to_string())
            .header(hyper::header::CONTENT_LENGTH, length)
            .body(body)
            .map_err(|_| unsent(Error::Network))?;
        loop {
            let (mut sender, reused) = match self.take_idle().await {
                Some(sender) => (sender, true),
                None => (self.dial().await.map_err(unsent)?, false),
            };
            match sender.try_send_request(request).await {
                Ok(response) => {
                    // Free for the next request once this answer is read. After
                    // a refusal it may still be writing, so it is not kept.
                    if response.status().is_success() {
                        lock(&self.idle).push(sender);
                    }
                    return Ok(response);
                }
                Err(mut failed) => match failed.take_message() {
                    // A kept connection that the device closed meanwhile: the
                    // request never went out, so it goes on a new one.
                    Some(back) if reused => request = back,
                    back => {
                        return Err(Lost {
                            sent: back.is_none(),
                            error: Error::Network,
                        });
                    }
                },
            }
        }
    }

    /// A kept connection, once its last answer is read.
    async fn take_idle(&self) -> Option<Sender> {
        loop {
            let mut sender = lock(&self.idle).pop()?;
            if sender.ready().await.is_ok() {
                return Some(sender);
            }
        }
    }

    /// An exchange of JSON, or of nothing, within `wait`.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        json: Vec<u8>,
        wait: Duration,
    ) -> Result<(StatusCode, Bytes), Error> {
        let exchange = async {
            let length = json.len() as u64;
            let response = self
                .send(method, path, full(json), length)
                .await
                .map_err(|lost| lost.error)?;
            let status = response.status();
            let body = Limited::new(response.into_body(), MAX_ANSWER)
                .collect()
                .await
                .map_err(|_| Error::Unreadable)?;
            Ok((status, body.to_bytes()))
        };
        timeout(wait, exchange).await.map_err(|_| Error::Timeout)?
    }

    /// Without a `session`: while the person is still asked.
    async fn cancel(&self, session: Option<&str>, wait: Duration) {
        let mut path = format!("{API}/cancel");
        if let Some(session) = session {
            path = format!("{path}?sessionId={}", encode(session));
        }
        let _ = self.ask(Method::POST, &path, Vec::new(), wait).await;
    }
}

/// What the receiver said to `/prepare-upload`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accept {
    session_id: String,
    #[serde(default)]
    files: HashMap<String, String>,
}

enum Answer {
    Accepted(Accept),
    /// "No file transfer needed".
    Nothing,
    Declined,
}

async fn prepare(
    client: Arc<Client>,
    offer: Vec<u8>,
    pin: Option<String>,
) -> Result<Answer, Error> {
    let mut path = format!("{API}/prepare-upload");
    if let Some(pin) = &pin {
        path = format!("{path}?pin={}", encode(pin));
    }
    let (status, body) = client.ask(Method::POST, &path, offer, CHOOSE_WAIT).await?;
    match status {
        StatusCode::OK => serde_json::from_slice::<Accept>(&body)
            .ok()
            .filter(|accept| {
                let tokens = accept.files.values().map(String::len);
                tokens.chain([accept.session_id.len()]).max() <= Some(MAX_SECRET)
            })
            .map(Answer::Accepted)
            .ok_or(Error::Unreadable),
        StatusCode::NO_CONTENT => Ok(Answer::Nothing),
        StatusCode::FORBIDDEN => Ok(Answer::Declined),
        StatusCode::UNAUTHORIZED if pin.is_some() => Err(Error::PinWrong),
        StatusCode::UNAUTHORIZED => Err(Error::PinRequired),
        StatusCode::CONFLICT => Err(Error::Busy),
        StatusCode::TOO_MANY_REQUESTS => Err(Error::RateLimited),
        other => Err(Error::Status(other.as_u16())),
    }
}

/// One file to upload.
#[derive(Clone)]
struct File {
    item: Item,
    source: Source,
    size: u64,
}

/// What LocalSend can carry, or why not, before anybody is contacted.
fn files(items: &[Outgoing]) -> Result<Vec<File>, Error> {
    if items.is_empty() || items.len() > MAX_FILES {
        return Err(Error::Unsupported("no files, or too many"));
    }
    let mut names = HashSet::new();
    let mut total = 0u64;
    items
        .iter()
        .map(|outgoing| {
            let item = &outgoing.item;
            let (ItemKind::File, Some(source)) = (item.kind, &outgoing.source) else {
                return Err(Error::Unsupported("folders, links and texts"));
            };
            let size = item
                .size
                .ok_or(Error::Unsupported("a file of unknown size"))?;
            total = total
                .checked_add(size)
                .ok_or(Error::Unsupported("sizes that do not add up"))?;
            let name = item.path.as_deref().filter(|p| path::check(p).is_ok());
            if !name.is_some_and(|name| names.insert(name)) {
                return Err(Error::Unsupported(
                    "a file name that is unsafe or twice there",
                ));
            }
            Ok(File {
                item: item.clone(),
                source: source.clone(),
                size,
            })
        })
        .collect()
}

/// The bytes of one file, as they go out.
struct Meter {
    sent: AtomicU64,
    /// Whether the request may have reached the device.
    out: AtomicBool,
    /// Whether the file was not what it said.
    wrong: Mutex<Option<FailReason>>,
    /// Whether every offered byte was read, and the source proved to be that.
    whole: AtomicBool,
}

struct Reading {
    reader: SourceReader,
    left: u64,
    hasher: blake3::Hasher,
    blake3: Option<String>,
    meter: Arc<Meter>,
}

impl Reading {
    /// The next bytes. The last ones are held back until the file proved to be
    /// what it said, so a wrong one never arrives whole.
    async fn next(&mut self) -> std::io::Result<Bytes> {
        let mut chunk = vec![0; usize::try_from(self.left).map_or(CHUNK, |n| n.min(CHUNK))];
        let n = self.reader.read(&mut chunk).await?;
        chunk.truncate(n);
        self.hasher.update(&chunk);
        self.left -= n as u64;
        let short = n == 0 && self.left > 0;
        let long = self.left == 0 && self.reader.read(&mut [0]).await? > 0;
        let differs = self.left == 0
            && self
                .blake3
                .as_deref()
                .is_some_and(|want| want != self.hasher.finalize().to_hex().as_str());
        if short || long || differs {
            let reason = if differs {
                FailReason::HashMismatch
            } else {
                FailReason::NotReceived
            };
            *lock(&self.meter.wrong) = Some(reason);
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        if self.left == 0 {
            self.meter.whole.store(true, Ordering::SeqCst);
        }
        Ok(chunk.into())
    }
}

/// Uploads one file. The second value is what ends the other files too.
async fn upload(
    client: Arc<Client>,
    path: String,
    file: File,
    meter: Arc<Meter>,
) -> (SendEnd, Option<Error>) {
    let unread = (
        SendEnd::Failed(FailReason::NotReceived),
        Some(Error::Source),
    );
    let Ok(reader) = file.source.open().await else {
        return unread;
    };
    let mut reading = Reading {
        reader,
        left: file.size,
        hasher: blake3::Hasher::new(),
        blake3: file.item.blake3.clone(),
        meter: meter.clone(),
    };
    let body = if file.size == 0 {
        // Nothing would ask an empty body for its bytes: checked here.
        if reading.next().await.is_err() {
            return unread;
        }
        full(Vec::new())
    } else {
        let chunks = n0_future::stream::unfold(Some(reading), |reading| async {
            let mut reading = reading?;
            if reading.left == 0 {
                return None;
            }
            match reading.next().await {
                Ok(bytes) => {
                    reading
                        .meter
                        .sent
                        .fetch_add(bytes.len() as u64, Ordering::SeqCst);
                    Some((Ok(Frame::data(bytes)), Some(reading)))
                }
                Err(error) => Some((Err(error), None)),
            }
        });
        StreamBody::new(chunks).boxed_unsync()
    };
    meter.out.store(true, Ordering::SeqCst);
    let response = client.send(Method::POST, &path, body, file.size).await;
    let wrong = *lock(&meter.wrong);
    if let Some(reason) = wrong {
        return (SendEnd::Failed(reason), Some(Error::Source));
    }
    match response {
        Ok(response) => match response.status() {
            // An OK before the last byte proves nothing.
            StatusCode::OK if meter.whole.load(Ordering::SeqCst) => (SendEnd::Received, None),
            StatusCode::UNPROCESSABLE_ENTITY => (SendEnd::Failed(FailReason::HashMismatch), None),
            StatusCode::FORBIDDEN | StatusCode::CONFLICT => (SendEnd::Cancelled, None),
            StatusCode::INTERNAL_SERVER_ERROR => (SendEnd::Failed(FailReason::NotSaved), None),
            _ => (SendEnd::Failed(FailReason::NotReceived), None),
        },
        Err(lost) => {
            meter.out.store(lost.sent, Ordering::SeqCst);
            (
                unanswered(&meter, file.size, SendEnd::NotDelivered),
                Some(lost.error),
            )
        }
    }
}

/// How a file ended that got no answer: with every byte out it may be there.
fn unanswered(meter: &Meter, size: u64, otherwise: SendEnd) -> SendEnd {
    let all = meter.out.load(Ordering::SeqCst) && meter.sent.load(Ordering::SeqCst) == size;
    if all { SendEnd::Unconfirmed } else { otherwise }
}

impl LocalSend {
    /// Introduces this device to `peer`, as the answer to its announcement.
    pub async fn register(&self, me: &Profile, peer: &Peer) -> Result<Seen, Error> {
        let client = Client::new(self, peer, true)?;
        let info = Info::of(me, self.shared.identity.fingerprint(), self.port());
        let json = serde_json::to_vec(&info).map_err(|_| Error::Unreadable)?;
        let path = format!("{API}/register");
        let answer = client.ask(Method::POST, &path, json, self.idle).await?;
        seen(&client, answer)
    }

    /// Asks a known device how it shows itself.
    pub async fn info(&self, peer: &Peer) -> Result<Seen, Error> {
        let client = Client::new(self, peer, true)?;
        let path = format!("{API}/info");
        let answer = client
            .ask(Method::GET, &path, Vec::new(), self.idle)
            .await?;
        seen(&client, answer)
    }

    /// Asks whoever listens at `addr`, such as an address that a person typed.
    /// The fingerprint is that of the certificate it showed: it proves that
    /// whoever answered holds it, not that this is the device that was meant.
    pub async fn probe(&self, addr: std::net::SocketAddr) -> Result<Seen, Error> {
        let anybody = Peer {
            addr,
            fingerprint: String::new(),
        };
        let client = Client::new(self, &anybody, false)?;
        let path = format!("{API}/info");
        let answer = client
            .ask(Method::GET, &path, Vec::new(), self.idle)
            .await?;
        seen(&client, answer)
    }

    /// Sends `items` to `peer`, showing itself as `me`, with the `pin` that
    /// `peer` asks for. Events: `Offered`, then `Path`, `Accepted`, `Progress`
    /// and `AllSent`.
    pub async fn send(
        &self,
        me: &Profile,
        peer: &Peer,
        pin: Option<&str>,
        items: Vec<Outgoing>,
        cancel: Cancel,
        events: Events,
    ) -> SendReport {
        let mut report = SendReport {
            items: items
                .iter()
                .map(|o| Sent {
                    id: o.item.id.clone(),
                    path: o.item.path.clone(),
                    end: SendEnd::NotDelivered,
                })
                .collect(),
            declined: None,
            cancelled: false,
            error: None,
        };
        if let Err(error) = self
            .try_send(me, peer, pin, &items, cancel, events, &mut report)
            .await
        {
            report.error = Some(error);
        }
        report
    }

    #[expect(clippy::too_many_arguments, reason = "those of `send`, and its report")]
    async fn try_send(
        &self,
        me: &Profile,
        peer: &Peer,
        pin: Option<&str>,
        items: &[Outgoing],
        cancel: Cancel,
        events: Events,
        report: &mut SendReport,
    ) -> Result<(), Error> {
        let files = files(items)?;
        let cancelled = |report: &mut SendReport| {
            report.cancelled = true;
            for sent in &mut report.items {
                sent.end = SendEnd::Cancelled;
            }
        };
        if cancel.is_cancelled() {
            cancelled(report);
            return Ok(());
        }
        let client = Client::new(self, peer, true)?;
        let listing: HashMap<String, serde_json::Value> = files
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let meta = serde_json::json!({
                    "id": i.to_string(),
                    "fileName": file.item.path,
                    "size": file.size,
                    "fileType": file.item.mime.as_deref().unwrap_or("application/octet-stream"),
                });
                (i.to_string(), meta)
            })
            .collect();
        let info = Info::of(me, self.shared.identity.fingerprint(), self.port());
        let offer = serde_json::to_vec(&serde_json::json!({ "info": info, "files": listing }))
            .map_err(|_| Error::Unreadable)?;
        events.emit(Event::Offered);
        let cancel_wait = self.idle.min(CANCEL_WAIT);
        // The question ends with this future, also when the app drops it.
        let asking = tokio::spawn(prepare(client.clone(), offer, pin.map(str::to_owned)));
        let mut asking = AbortOnDropHandle::new(asking);
        let answer = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                // On its own, so that a silent device does not hold the caller.
                tokio::spawn(async move {
                    // It ends its question on this, before any session has a name.
                    if !asking.is_finished() {
                        client.cancel(None, cancel_wait).await;
                    }
                    // A yes that crossed it is cancelled by name. Otherwise the
                    // connection closes with the client.
                    if asking.is_finished()
                        && let Ok(Ok(Answer::Accepted(accept))) = asking.await
                    {
                        client.cancel(Some(&accept.session_id), cancel_wait).await;
                    }
                });
                cancelled(report);
                return Ok(());
            }
            answer = &mut asking => answer.map_err(|_| Error::Network)??,
        };
        let accept = match answer {
            Answer::Accepted(accept) => accept,
            Answer::Nothing => {
                for sent in &mut report.items {
                    sent.end = SendEnd::Skipped;
                }
                return Ok(());
            }
            Answer::Declined => {
                report.declined = Some(DeclineReason::UserDeclined);
                return Ok(());
            }
        };
        events.emit(Event::Path(ActivePath::Direct(peer.addr)));
        events.emit(Event::Accepted);

        // The receiver may take only some files.
        let mut waiting = HashMap::new();
        let mut uploads = Vec::new();
        let session: Arc<str> = encode(&accept.session_id).into();
        for (i, file) in files.iter().enumerate() {
            let Some(token) = accept.files.get(&i.to_string()) else {
                report.items[i].end = SendEnd::Skipped;
                continue;
            };
            let meter = Arc::new(Meter {
                sent: AtomicU64::new(0),
                out: AtomicBool::new(false),
                wrong: Mutex::default(),
                whole: AtomicBool::new(false),
            });
            waiting.insert(i, (meter.clone(), file.size));
            let (client, file, session) = (client.clone(), file.clone(), session.clone());
            // The path is built when its turn comes, so only a few exist.
            uploads.push(async move {
                let path = format!(
                    "{API}/upload?sessionId={session}&fileId={i}&token={}",
                    encode(token)
                );
                (i, upload(client, path, file, meter).await)
            });
        }
        let meters: Vec<_> = waiting.values().map(|(meter, _)| meter.clone()).collect();
        let total: u64 = waiting.values().map(|(_, size)| *size).sum();
        let sent = || {
            meters
                .iter()
                .map(|m| m.sent.load(Ordering::SeqCst))
                .sum::<u64>()
        };
        let mut told = 0;
        // Nothing is, if the device took no file.
        let mut all_sent = meters.is_empty();
        // Bytes do not tell when empty files are over: `over` does.
        let mut tell = |now: u64, over: bool| {
            if now != told {
                told = now;
                events.emit(Event::Progress {
                    done: now,
                    total: Some(total),
                });
            }
            if now == total && (total > 0 || over) && !all_sent {
                all_sent = true;
                events.emit(Event::AllSent);
            }
        };

        let mut uploads = n0_future::stream::iter(uploads).buffered_unordered(UPLOADS_AT_ONCE);
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        // A receiver that stops reading, or never answers, stalls here.
        let (mut seen, mut moved) = (0, tokio::time::Instant::now());
        // Whether the device still waits for files that will not come.
        let mut abandon = false;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    report.cancelled = true;
                    abandon = true;
                    break;
                }
                next = uploads.next() => {
                    let Some((i, (end, error))) = next else { break };
                    waiting.remove(&i);
                    report.items[i].end = end;
                    if error.is_none() {
                        // An answer is progress too: empty files move no bytes.
                        moved = tokio::time::Instant::now();
                    }
                    if end == SendEnd::Cancelled {
                        report.cancelled = true;
                        break;
                    }
                    if error == Some(Error::Source) {
                        report.error = error;
                        abandon = true;
                        break;
                    }
                    report.error = report.error.take().or(error);
                }
                _ = tick.tick() => {
                    let now = sent();
                    if now != seen {
                        (seen, moved) = (now, tokio::time::Instant::now());
                    } else if moved.elapsed() >= self.idle {
                        report.error = Some(Error::Timeout);
                        abandon = true;
                        break;
                    }
                    tell(now, false);
                }
            }
        }
        // Said before the connections close, so it hears of it first.
        if abandon {
            client.cancel(Some(&accept.session_id), cancel_wait).await;
        }
        for (i, (meter, size)) in &waiting {
            let otherwise = if report.cancelled {
                SendEnd::Cancelled
            } else {
                SendEnd::NotDelivered
            };
            report.items[*i].end = unanswered(meter, *size, otherwise);
        }
        tell(sent(), waiting.is_empty() && report.error.is_none());
        Ok(())
    }
}

fn seen(client: &Client, (status, body): (StatusCode, Bytes)) -> Result<Seen, Error> {
    if status != StatusCode::OK {
        return Err(Error::Status(status.as_u16()));
    }
    let mut info: Info = serde_json::from_slice(&body).map_err(|_| Error::Unreadable)?;
    // Its own port and protocol are what was just used.
    info.port = Some(client.peer.addr.port());
    let shown = lock(&client.shown).clone();
    info.seen(client.peer.addr.ip(), Some(shown))
        .ok_or(Error::Unreadable)
}
