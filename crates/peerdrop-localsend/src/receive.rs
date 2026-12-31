//! The receiving side. One task per session asks the app, waits for the files
//! and cleans up, so a `/cancel`, a stop and a sender that vanishes all end it
//! the same way.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use data_encoding::HEXLOWER;
use http_body_util::BodyExt;
use hyper::StatusCode;
use hyper::body::Incoming;
use peerdrop::token::new_id;
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{Accepted, ActivePath, Cancel, Canceller, Destination, Event, Events, Intent, path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, watch};

use crate::wire::Info;
use crate::{Error, Host, LocalSend, MAX_FILES, Offer, PROGRESS_EVERY, Seen, lock};

const MAX_ID: usize = 128;
/// How long a question stays open, unless the app says another time.
pub(crate) const PROMPT: Duration = Duration::from_secs(3 * 60);
/// The longest an app can say. A sender built from this crate waits a little longer.
const LONGEST_PROMPT: Duration = Duration::from_secs(10 * 60);
/// What a sender must move in each idle period, but for the rest of a file.
const LEAST: u64 = 16 * 1024;
/// The most of a refused upload that is still read.
const DRAIN: usize = 16 << 20;

/// How one file of a receive ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// The id it had in the [`Offer`].
    pub id: String,
    /// The path as offered. Untrusted.
    pub path: Option<String>,
    pub result: ItemResult,
}

/// How a receive ended, file by file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReceiveReport {
    pub sender: Seen,
    pub items: Vec<Received>,
    /// Someone stopped it, here or there. What was saved by then stays, which can
    /// be every file: a cancel may come just too late. So this does not say how the
    /// receive ended. `items` do.
    pub cancelled: bool,
    pub error: Option<Error>,
}

#[derive(Deserialize)]
pub(crate) struct Prepare {
    info: Info,
    files: BTreeMap<String, FileMeta>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileMeta {
    id: String,
    file_name: String,
    size: u64,
    #[serde(default)]
    file_type: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Answer {
    session_id: String,
    files: HashMap<String, String>,
}

/// The one incoming session.
pub(crate) struct Session {
    id: String,
    pub(crate) ip: IpAddr,
    /// A `/cancel` or a stop.
    pub(crate) stop: Canceller,
    /// The app said yes.
    pub(crate) accepted: AtomicBool,
    /// Hiding this device ended the question.
    pub(crate) hidden: AtomicBool,
    /// Once its destination is ready.
    live: Mutex<Option<Arc<Live>>>,
}

struct Live {
    destination: Box<dyn Destination>,
    files: Mutex<HashMap<String, Expected>>,
    results: Mutex<HashMap<String, ItemResult>>,
    /// Uploads that run now.
    running: watch::Sender<usize>,
    /// Ends them.
    halt: Canceller,
    progress: Progress,
}

struct Expected {
    token: String,
    item: Item,
    sha256: Option<String>,
    started: bool,
}

struct Progress {
    events: Events,
    total: u64,
    /// Bytes, when they were last told, and how many that was.
    done: Mutex<(u64, Option<Instant>, u64)>,
}

impl Progress {
    fn add(&self, bytes: u64) {
        let mut done = lock(&self.done);
        done.0 += bytes;
        if done.0 >= self.total || done.1.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) {
            self.tell(&mut done);
        }
    }

    /// Tells what was not told yet, so a stall shows its true count.
    fn flush(&self) {
        let mut done = lock(&self.done);
        if done.0 > done.2 && done.1.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) {
            self.tell(&mut done);
        }
    }

    fn tell(&self, done: &mut (u64, Option<Instant>, u64)) {
        done.1 = Some(Instant::now());
        done.2 = done.0;
        self.events.emit(Event::Progress {
            done: done.0,
            total: Some(self.total),
        });
    }
}

/// For each item's id: the sender's id of the file, and its checksum.
type Theirs = HashMap<String, (String, Option<String>)>;

/// The offer's files as items, with ids of our own: the sender's need not be
/// valid ones. `None` breaks a rule.
fn items(files: BTreeMap<String, FileMeta>) -> Option<(Vec<Item>, Theirs)> {
    if files.is_empty() || files.len() > MAX_FILES {
        return None;
    }
    let mut names = HashSet::new();
    let mut theirs = HashMap::new();
    let mut items = Vec::new();
    let mut total = 0u64;
    for (key, file) in files {
        let fine = key == file.id
            && !key.is_empty()
            && key.len() <= MAX_ID
            && path::check(&file.file_name).is_ok()
            && names.insert(file.file_name.clone());
        if !fine {
            return None;
        }
        // The sizes are the sender's word: their sum must fit.
        total = total.checked_add(file.size)?;
        let id = items.len().to_string();
        theirs.insert(id.clone(), (key, file.sha256.filter(|s| !s.is_empty())));
        items.push(Item {
            id,
            kind: ItemKind::File,
            path: Some(file.file_name),
            size: Some(file.size),
            mime: file
                .file_type
                .filter(|t| t.len() <= 127 && t.bytes().all(|b| b.is_ascii_graphic())),
            ..Item::default()
        });
    }
    Some((items, theirs))
}

/// `/prepare-upload`: reserves the session, then asks the app. Dropped when the
/// sender hangs up, which the session's task hears.
pub(crate) async fn prepare(
    local: LocalSend,
    host: Arc<dyn Host>,
    ip: IpAddr,
    client: Option<String>,
    prepare: Prepare,
) -> Result<Answer, StatusCode> {
    let sender = prepare
        .info
        .seen(ip, client)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let (items, theirs) = items(prepare.files).ok_or(StatusCode::BAD_REQUEST)?;
    let session = Arc::new(Session {
        id: new_id(),
        ip,
        stop: Canceller::default(),
        accepted: AtomicBool::new(false),
        hidden: AtomicBool::new(false),
        live: Mutex::new(None),
    });
    let mut busy = None;
    local.shared.session.send_if_modified(|slot| {
        if local.refuses() {
            busy = Some(StatusCode::FORBIDDEN);
        } else if slot.is_some() {
            busy = Some(StatusCode::CONFLICT);
        } else if lock(&local.shared.noes).locked(ip, Instant::now()) {
            busy = Some(StatusCode::TOO_MANY_REQUESTS);
        } else {
            *slot = Some(session.clone());
        }
        busy.is_none()
    });
    if let Some(busy) = busy {
        return Err(busy);
    }
    let offer = Offer {
        id: session.id.clone(),
        sender,
        items,
    };
    let (reply, answer) = oneshot::channel();
    tokio::spawn(run(local, host, session, offer, theirs, reply));
    answer
        .await
        .unwrap_or(Err(StatusCode::INTERNAL_SERVER_ERROR))
}

type Replying = oneshot::Sender<Result<Answer, StatusCode>>;

/// Frees the session however its task ends, also by a panic in the app's code.
struct Reserved(LocalSend);

impl Drop for Reserved {
    fn drop(&mut self) {
        self.0.shared.session.send_replace(None);
    }
}

async fn run(
    local: LocalSend,
    host: Arc<dyn Host>,
    session: Arc<Session>,
    offer: Offer,
    theirs: Theirs,
    mut reply: Replying,
) {
    let reserved = Reserved(local.clone());
    let stopped = session.stop.token();
    let gone = Canceller::default();
    let within = host.answer_within().min(LONGEST_PROMPT);
    let answer = tokio::select! {
        biased;
        () = stopped.cancelled() => Err(None),
        () = reply.closed() => Err(None),
        answer = tokio::time::timeout(within, host.incoming(offer.clone(), gone.token())) => {
            answer.unwrap_or(Err(DeclineReason::NoAnswer)).map_err(Some)
        }
    };
    let accepted = match answer {
        Ok(accepted) => accepted,
        Err(declined) => {
            if matches!(declined, None | Some(DeclineReason::NoAnswer)) {
                gone.cancel();
            }
            // A no, or nobody waited for the yes: it counts, unless the
            // reason is ours.
            let ours = declined == Some(DeclineReason::Busy)
                || local.refuses()
                || session.hidden.load(Ordering::SeqCst);
            if !ours {
                lock(&local.shared.noes).add(session.ip, Instant::now());
            }
            drop(reserved);
            let _ = reply.send(Err(match declined {
                Some(DeclineReason::Busy) => StatusCode::CONFLICT,
                _ => StatusCode::FORBIDDEN,
            }));
            return;
        }
    };
    session.accepted.store(true, Ordering::SeqCst);
    // A yes: what ended without one before it counts no more.
    lock(&local.shared.noes).forget(session.ip);
    let (report, late) = receive(&local, &session, &offer, theirs, accepted, reply).await;
    // Before the session is free, so a stop returns only after it.
    host.finished(offer.id, report);
    drop(reserved);
    if let Some((reply, answer)) = late {
        let _ = reply.send(answer);
    }
}

/// The answer that is still owed, sent once the session is free.
type Late = Option<(Replying, Result<Answer, StatusCode>)>;

/// What happens after the yes, up to the report.
async fn receive(
    local: &LocalSend,
    session: &Arc<Session>,
    offer: &Offer,
    mut theirs: Theirs,
    accepted: Accepted,
    reply: Replying,
) -> (ReceiveReport, Late) {
    let mut take = offer.items.clone();
    accepted.select(&mut take);
    let Accepted {
        destination,
        cancel,
        events,
        ..
    } = accepted;
    let report = |results: &HashMap<String, ItemResult>, cancelled, error| ReceiveReport {
        sender: offer.sender.clone(),
        items: offer
            .items
            .iter()
            .map(|item| Received {
                id: item.id.clone(),
                path: item.path.clone(),
                result: results
                    .get(&item.id)
                    .cloned()
                    .unwrap_or_else(|| ItemResult::new(&item.id, Status::Skipped)),
            })
            .collect(),
        cancelled,
        error,
    };
    let every = |result: fn(&str) -> ItemResult| {
        take.iter()
            .map(|item| (item.id.clone(), result(&item.id)))
            .collect::<HashMap<_, _>>()
    };
    if cancel.is_cancelled() || session.stop.token().is_cancelled() {
        let results = every(|id| ItemResult::new(id, Status::Cancelled));
        let late = Some((reply, Err(StatusCode::FORBIDDEN)));
        return (report(&results, true, None), late);
    }
    if take.is_empty() {
        // "No file transfer needed".
        let late = Some((reply, Err(StatusCode::NO_CONTENT)));
        return (report(&HashMap::new(), false, None), late);
    }
    if let Err(reason) = destination.prepare(&take).await {
        let results = every(match reason {
            DeclineReason::StorageFull => |id| ItemResult::failed(id, FailReason::StorageFull),
            DeclineReason::TooLarge => |id| ItemResult::failed(id, FailReason::TooLarge),
            _ => |id| ItemResult::failed(id, FailReason::NotSaved),
        });
        let late = Some((reply, Err(StatusCode::FORBIDDEN)));
        return (report(&results, false, Some(Error::Refused(reason))), late);
    }

    // By the sender's ids, as its uploads name them.
    let files: HashMap<String, Expected> = take
        .iter()
        .filter_map(|item| {
            let (id, sha256) = theirs.remove(&item.id)?;
            let expected = Expected {
                token: new_id(),
                item: item.clone(),
                sha256,
                started: false,
            };
            Some((id, expected))
        })
        .collect();
    let tokens = files
        .iter()
        .map(|(id, file)| (id.clone(), file.token.clone()))
        .collect();
    let live = Arc::new(Live {
        destination,
        files: Mutex::new(files),
        results: Mutex::default(),
        running: watch::Sender::new(0),
        halt: Canceller::default(),
        progress: Progress {
            events: events.clone(),
            total: take.iter().filter_map(|item| item.size).sum(),
            done: Mutex::default(),
        },
    });
    *lock(&session.live) = Some(live.clone());
    events.emit(Event::Path(ActivePath::Direct(offer.sender.peer.addr)));
    events.emit(Event::Accepted);
    let answer = Answer {
        session_id: session.id.clone(),
        files: tokens,
    };
    // Nobody to tell: the sender hung up while the destination made room.
    let mut cancelled = reply.send(Ok(answer)).is_err();
    let mut running = live.running.subscribe();
    let stopped = session.stop.token();
    while !cancelled {
        let busy = *running.borrow_and_update();
        if busy == 0 && lock(&live.results).len() == take.len() {
            break;
        }
        tokio::select! {
            () = stopped.cancelled() => cancelled = true,
            () = cancel.cancelled() => cancelled = true,
            _ = running.changed() => {}
            () = tokio::time::sleep(local.idle), if busy == 0 => break,
            () = tokio::time::sleep(PROGRESS_EVERY), if busy > 0 => live.progress.flush(),
        }
    }
    // Writes and commits that began are over before anything is cleaned up.
    live.halt.cancel();
    let _ = running.wait_for(|busy| *busy == 0).await;
    let mut results = lock(&live.results).clone();
    // A `/cancel` can be heard in the same turn as the upload that it cut off.
    let incomplete = results.len() < take.len() || !results.values().all(ItemResult::arrived);
    cancelled |= incomplete && (stopped.is_cancelled() || cancel.is_cancelled());
    for item in &take {
        let missing = || ItemResult::failed(&item.id, FailReason::NotReceived);
        let result = results.entry(item.id.clone()).or_insert_with(missing);
        if cancelled && result.reason == Some(FailReason::NotReceived) {
            *result = ItemResult::new(&item.id, Status::Cancelled);
        }
    }
    let whole = results.values().all(ItemResult::arrived);
    live.destination.discard_partials().await;
    if let Err(reason) = live.destination.finish(whole).await {
        for result in results.values_mut().filter(|r| r.arrived()) {
            *result = ItemResult::failed(&result.id, reason);
        }
    }
    (report(&results, cancelled, None), None)
}

/// `/cancel`, from the sender of the session only. Until the yes it has no
/// session id to name, and LocalSend sends none.
pub(crate) fn cancel(local: &LocalSend, ip: IpAddr, id: Option<&str>) {
    if let Some(session) = local.shared.session.borrow().as_ref()
        && session.ip == ip
        && id.map_or_else(|| lock(&session.live).is_none(), |id| id == session.id)
    {
        session.stop.cancel();
    }
}

/// `/upload`: one file of the accepted session.
pub(crate) async fn upload(
    local: &LocalSend,
    ip: IpAddr,
    ids: (&str, &str, &str),
    body: Incoming,
) -> StatusCode {
    let idle = local.idle;
    let (running, item, sha256) = match admit(local, ip, ids) {
        Ok(admitted) => admitted,
        Err(code) => {
            tokio::spawn(drain(body, idle));
            return code;
        }
    };
    let (reply, answer) = oneshot::channel();
    // Its own task: a connection that closes drops this request, not the write.
    tokio::spawn(async move {
        let live = &running.0;
        let halt = live.halt.token();
        let mut body = body;
        let (code, result) = take(live, &item, sha256.as_deref(), &mut body, &halt, idle).await;
        if let Some(result) = result {
            lock(&live.results).insert(item.id.clone(), result);
        }
        drop(running);
        let _ = reply.send(code);
        if code != StatusCode::OK {
            drain(body, idle).await;
        }
    });
    answer.await.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Reads on after a refusal, so that a sender which is still writing gets the
/// status and not a reset connection. Bounded in bytes and in time.
pub(crate) async fn drain(mut body: Incoming, within: Duration) {
    let reading = async {
        let mut left = DRAIN;
        while let Some(Ok(frame)) = body.frame().await {
            let Some(rest) = left.checked_sub(frame.data_ref().map_or(0, |data| data.len())) else {
                break;
            };
            left = rest;
        }
    };
    let _ = tokio::time::timeout(within, reading).await;
}

/// Whether this upload may run, and if so, counts it. A file is taken once: one
/// that failed is not taken again, so a second try never counts.
fn admit(
    local: &LocalSend,
    ip: IpAddr,
    (session, file, token): (&str, &str, &str),
) -> Result<(Upload, Item, Option<String>), StatusCode> {
    let Some(current) = local.shared.session.borrow().clone() else {
        return Err(StatusCode::CONFLICT);
    };
    if current.id != session || current.ip != ip {
        return Err(StatusCode::FORBIDDEN);
    }
    let Some(live) = lock(&current.live).clone() else {
        return Err(StatusCode::CONFLICT);
    };
    let (item, sha256) = {
        let mut files = lock(&live.files);
        let Some(expected) = files
            .get_mut(file)
            .filter(|f| f.token == token && !f.started)
        else {
            return Err(StatusCode::FORBIDDEN);
        };
        expected.started = true;
        (expected.item.clone(), expected.sha256.clone())
    };
    live.running.send_modify(|n| *n += 1);
    let running = Upload(live);
    // Looked at after counting: the session's end either sees this upload or
    // this upload sees the end.
    if running.0.halt.token().is_cancelled() {
        return Err(StatusCode::CONFLICT);
    }
    Ok((running, item, sha256))
}

/// Counts one running upload.
struct Upload(Arc<Live>);

impl Drop for Upload {
    fn drop(&mut self) {
        self.0.running.send_modify(|n| *n -= 1);
    }
}

/// Writes one body, then commits or discards it. `None`: the session ended, and
/// says itself why this file is missing.
async fn take(
    live: &Live,
    item: &Item,
    sha256: Option<&str>,
    body: &mut Incoming,
    halt: &Cancel,
    idle: Duration,
) -> (StatusCode, Option<ItemResult>) {
    let size = item.size.unwrap_or_default();
    let failed = |code, reason| (code, Some(ItemResult::failed(&item.id, reason)));
    let mut writer = match live.destination.open(item, 0).await {
        Ok(writer) => writer,
        Err(reason) => return failed(StatusCode::INTERNAL_SERVER_ERROR, reason),
    };
    let mut hasher = sha256.map(|_| Sha256::new());
    let mut got = 0u64;
    let mut owed = LEAST.min(size);
    let mut until = tokio::time::Instant::now() + idle;
    let wrong = loop {
        let frame = tokio::select! {
            biased;
            () = halt.cancelled() => {
                writer.discard().await;
                return (StatusCode::CONFLICT, None);
            }
            frame = tokio::time::timeout_at(until, body.frame()) => frame,
        };
        let frame = match frame {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) if got == size => break None,
            Ok(_) => break Some((StatusCode::BAD_REQUEST, FailReason::NotReceived)),
            Err(_) => break Some((StatusCode::REQUEST_TIMEOUT, FailReason::NotReceived)),
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        let len = data.len() as u64;
        got = got.saturating_add(len);
        if got > size {
            break Some((StatusCode::BAD_REQUEST, FailReason::NotReceived));
        }
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(&data);
        }
        let writing = tokio::time::Instant::now();
        if let Err(reason) = writer.write(data).await {
            break Some((StatusCode::INTERNAL_SERVER_ERROR, reason));
        }
        live.progress.add(len);
        // Time that the destination took is not the sender's.
        until += writing.elapsed();
        owed = owed.saturating_sub(len);
        if owed == 0 {
            owed = LEAST.min(size - got);
            until = tokio::time::Instant::now() + idle;
        }
    };
    let differs = || match (sha256, hasher) {
        (Some(want), Some(hasher)) => {
            !want.eq_ignore_ascii_case(&HEXLOWER.encode(&hasher.finalize()))
        }
        _ => false,
    };
    let wrong = wrong.or_else(|| {
        differs().then_some((StatusCode::UNPROCESSABLE_ENTITY, FailReason::HashMismatch))
    });
    if let Some((code, reason)) = wrong {
        writer.discard().await;
        return failed(code, reason);
    }
    let mut result = writer.commit(Intent::default()).await;
    result.id.clone_from(&item.id);
    let code = if result.arrived() {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    (code, Some(result))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use n0_future::future::poll_once;

    use super::*;
    use crate::Identity;

    /// As when the app calls `set_open(true)` in `Host::finished`. More than one
    /// round, since `select!` picks among what is ready at random.
    #[tokio::test]
    async fn shown_again_before_the_session_is_free_it_stays() {
        let local = LocalSend::new(Identity::generate().unwrap());
        for _ in 0..32 {
            local.shared.session.send_replace(Some(Arc::new(Session {
                id: new_id(),
                ip: IpAddr::from([127, 0, 0, 1]),
                stop: Canceller::default(),
                accepted: AtomicBool::new(true),
                hidden: AtomicBool::new(false),
                live: Mutex::new(None),
            })));
            local.set_open(false);
            let mut hidden = std::pin::pin!(local.hidden());
            assert!(poll_once(hidden.as_mut()).await.is_none());
            local.set_open(true);
            local.shared.session.send_replace(None);
            assert!(poll_once(hidden.as_mut()).await.is_none());
            local.set_open(false);
            assert!(poll_once(hidden.as_mut()).await.is_some());
        }
    }
}
