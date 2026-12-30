//! Sending to whoever types a new code.

use std::time::Duration;

use data_encoding::HEXLOWER;
use peerdrop::wire::{FailReason, ItemKind};
use peerdrop::{ActivePath, Cancel, Event, Events, Outgoing, SendEnd, Source};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, timeout, timeout_at};

use crate::mailbox::{self, Mailbox};
use crate::transit::{self, Hints, Pipe, Role};
use crate::{
    Code, Error, Options, PROGRESS_EVERY, RECORD, distinct, gave_up, transit_key, words, zip,
};

/// How long a code waits for someone to type it, so that a forgotten send does
/// not hold its connection for good.
const CODE_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 24 * 60 * 60 });
/// How long a send waits for the receiver to take or turn down its offer: a
/// receiver that says nothing would otherwise hold it for good.
const ANSWER_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 10 * 60 });
/// How long the receiver may take to save what arrived and say so.
const ACK_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 10 * 60 });

/// How one item of a send ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sent {
    pub id: String,
    pub path: Option<String>,
    /// Never [`SendEnd::Saved`]: Wormhole proves no more than that the bytes
    /// arrived.
    pub end: SendEnd,
}

/// How a send ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendReport {
    pub items: Vec<Sent>,
    /// The receiver said no to the offer.
    pub declined: bool,
    /// Someone stopped it, here or there.
    pub cancelled: bool,
    pub error: Option<Error>,
    /// The way the bytes took.
    pub path: Option<ActivePath>,
}

impl SendReport {
    /// Whether the receiver said it has every item.
    #[must_use]
    pub fn arrived(&self) -> bool {
        self.items.iter().all(|i| i.end == SendEnd::Received)
    }
}

/// One file that will be sent.
struct File {
    id: String,
    path: String,
    size: u64,
    blake3: Option<String>,
    source: Source,
}

impl File {
    fn of(item: Outgoing) -> Result<Self, Error> {
        let Outgoing { item, source } = item;
        if item.kind != ItemKind::File {
            return Err(Error::Unsupported("sending a folder, text or link item"));
        }
        let path = item.path.ok_or(Error::Invalid("a file has no name"))?;
        peerdrop::path::check(&path).map_err(|_| Error::Invalid("a file name is not allowed"))?;
        Ok(Self {
            id: item.id,
            path,
            size: item
                .size
                .ok_or(Error::Unsupported("sending a file of unknown size"))?,
            blake3: item.blake3,
            source: source.ok_or(Error::Invalid("a file has no source"))?,
        })
    }
}

/// A code nobody has typed yet. Dropping it gives the code back.
#[must_use = "nothing is sent before `send`"]
pub struct Pending {
    pub code: Code,
    nameplate: mailbox::Pending,
    files: Vec<File>,
    /// Set when the files travel as one folder.
    folder: Option<Folder>,
    options: Options,
    cancel: Cancel,
}

/// Wormhole's directory mode: the files as one zip.
struct Folder {
    name: String,
    plan: zip::Plan,
}

impl Folder {
    /// `None` for one file, which travels as itself. Several go as a folder:
    /// the one they share, or else `bundle`.
    fn of(files: &[File], bundle: &str) -> Result<Option<Self>, Error> {
        if let [file] = files
            && !file.path.contains('/')
        {
            return Ok(None);
        }
        let Some(first) = files.first() else {
            return Err(Error::Invalid("there is nothing to send"));
        };
        if !distinct(files.iter().map(|f| f.path.as_str())) {
            return Err(Error::Invalid("two items have one path"));
        }
        let top = first.path.split('/').next().unwrap_or_default();
        let shared = files.iter().all(|f| {
            f.path
                .strip_prefix(top)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        let (name, strip) = if shared {
            (top, top.len() + 1)
        } else {
            (bundle, 0)
        };
        if name.contains('/') || peerdrop::path::check(name).is_err() {
            return Err(Error::Invalid("the folder's name is not allowed"));
        }
        let entries = files.iter().map(|f| (f.path[strip..].to_owned(), f.size));
        Ok(Some(Self {
            name: name.to_owned(),
            plan: zip::Plan::new(entries.collect())?,
        }))
    }
}

/// Checks `files`, then asks the mailbox server for a new code.
///
/// One file goes as a file, several as one folder, which is under 4 GB and
/// 65 535 files. Refused before anything is contacted: an item that is not a
/// file of known size with a source and a name of its own.
pub async fn allocate(
    files: Vec<Outgoing>,
    options: Options,
    cancel: Cancel,
) -> Result<Pending, Error> {
    options.check()?;
    let files = files
        .into_iter()
        .map(File::of)
        .collect::<Result<Vec<_>, _>>()?;
    let folder = Folder::of(&files, &options.bundle_name)?;
    let words = words::pick();
    let nameplate = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        nameplate = mailbox::allocate(&options.mailbox, &words) => nameplate?,
    };
    let code = Code {
        code: nameplate.code().to_owned(),
        rendezvous: None,
    };
    Ok(Pending {
        code,
        nameplate,
        files,
        folder,
        options,
        cancel,
    })
}

/// How far a send got, for its report.
#[derive(Default)]
struct Progress {
    declined: bool,
    /// Every byte went out.
    all_sent: bool,
    /// The file whose source was wrong.
    bad: Option<(usize, FailReason)>,
    path: Option<ActivePath>,
}

impl Pending {
    /// Waits for someone to type the code, for a day at most, then sends to
    /// them.
    pub async fn send(self, events: Events) -> SendReport {
        let Self {
            nameplate,
            mut files,
            mut folder,
            options,
            cancel,
            ..
        } = self;
        let mut progress = Progress::default();
        let exchanged = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Error::Cancelled),
            mailbox = timeout(CODE_WAIT, nameplate.exchange()) => {
                mailbox.unwrap_or(Err(Error::TimedOut("the receiver")))
            }
        };
        let result = match exchanged {
            Ok(mut mailbox) => {
                let result = run(
                    &mut mailbox,
                    &mut files,
                    folder.as_mut(),
                    &options,
                    &cancel,
                    &events,
                    &mut progress,
                )
                .await;
                if let Err(error) = &result
                    && !progress.declined
                    && *error != Error::GaveUp
                {
                    mailbox.give_up("the sender gave up").await;
                }
                mailbox
                    .close(if result.is_ok() { "happy" } else { "errory" })
                    .await;
                result
            }
            Err(error) => Err(error),
        };
        report(files, progress, result.err())
    }
}

fn report(files: Vec<File>, progress: Progress, error: Option<Error>) -> SendReport {
    let cancelled = matches!(error, Some(Error::Cancelled))
        || (matches!(error, Some(Error::GaveUp)) && !progress.declined);
    let items = files
        .into_iter()
        .enumerate()
        .map(|(i, file)| {
            let end = match (&error, progress.bad) {
                (None, _) => SendEnd::Received,
                (_, Some((bad, reason))) if bad == i => SendEnd::Failed(reason),
                // The receiver answered, and not with a yes.
                (Some(Error::NotSaved(reason)), _) => SendEnd::Failed(*reason),
                _ if progress.all_sent => SendEnd::Unconfirmed,
                _ if cancelled => SendEnd::Cancelled,
                _ => SendEnd::NotDelivered,
            };
            Sent {
                id: file.id,
                path: Some(file.path),
                end,
            }
        })
        .collect();
    SendReport {
        items,
        declined: progress.declined,
        cancelled,
        error,
        path: progress.path,
    }
}

async fn run(
    mailbox: &mut Mailbox,
    files: &mut [File],
    folder: Option<&mut Folder>,
    options: &Options,
    cancel: &Cancel,
    events: &Events,
    progress: &mut Progress,
) -> Result<(), Error> {
    let listener = transit::listen(&options.transit, &options.interfaces).await?;
    let hints = listener.hints.to_json(&options.transit);
    let offer = match &folder {
        None => json!({ "file": { "filename": files[0].path, "filesize": files[0].size } }),
        Some(folder) => json!({ "directory": {
            "mode": "zipfile/deflated",
            "dirname": folder.name,
            "zipsize": folder.plan.size(),
            "numbytes": files.iter().map(|f| f.size).sum::<u64>(),
            "numfiles": files.len(),
        }}),
    };
    // The last bytes of an empty file are its offer: check it first.
    if folder.is_none() && files[0].size == 0 {
        let empty = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            empty = is_empty(&files[0]) => empty,
        };
        if !empty {
            progress.bad = Some((0, FailReason::HashMismatch));
            return Err(Error::Source);
        }
    }
    let mut theirs = Hints::default();
    let answer = async {
        mailbox.send(&json!({ "transit": hints })).await?;
        mailbox.send(&json!({ "offer": offer })).await?;
        events.emit(Event::Offered);
        let answered = Instant::now() + ANSWER_WAIT;
        loop {
            let message = timeout_at(answered, mailbox.read())
                .await
                .map_err(|_| Error::TimedOut("the receiver"))??;
            if message.get("error").is_some() {
                return Ok(false);
            }
            if let Some(transit) = message.get("transit") {
                theirs = Hints::from_json(transit);
            }
            if let Some(answer) = message.get("answer") {
                return Ok(answer["file_ack"] == "ok");
            }
        }
    };
    let accepted: Result<bool, Error> = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        accepted = answer => accepted,
    };
    if !accepted? {
        progress.declined = true;
        return Err(Error::GaveUp);
    }
    events.emit(Event::Accepted);
    let key = transit_key(&mailbox.key);
    let work = async {
        let (pipe, path) =
            transit::connect(key, Role::Sender, listener, &theirs, &options.transit).await?;
        progress.path = Some(path.clone());
        events.emit(Event::Path(path));
        stream(pipe, files, folder, events, progress).await
    };
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = work => result,
        () = gave_up(mailbox) => Err(Error::GaveUp),
    };
    // A hang-up often arrives before the word that says why.
    if matches!(result, Err(Error::Connection(_)))
        && timeout(Duration::from_secs(1), gave_up(mailbox))
            .await
            .is_ok()
    {
        return Err(Error::GaveUp);
    }
    result
}

/// Whether the source of an empty file is what its item says.
async fn is_empty(file: &File) -> bool {
    let Ok(mut reader) = file.source.open().await else {
        return false;
    };
    let nothing = blake3::hash(&[]).to_hex();
    matches!(reader.read(&mut [0]).await, Ok(0))
        && file
            .blake3
            .as_ref()
            .is_none_or(|want| want.eq_ignore_ascii_case(nothing.as_str()))
}

/// Sends the bytes and waits for the receiver's word on them.
async fn stream(
    pipe: Pipe,
    files: &[File],
    mut folder: Option<&mut Folder>,
    events: &Events,
    progress: &mut Progress,
) -> Result<(), Error> {
    let total = files.iter().map(|f| f.size).sum();
    let mut out = Out {
        pipe,
        buf: Vec::with_capacity(RECORD),
        hash: Sha256::new(),
        done: 0,
        total,
        shown: Instant::now(),
        events,
    };
    for (i, file) in files.iter().enumerate() {
        if let Some(folder) = &folder {
            out.write(&folder.plan.local_header(i)).await?;
        }
        let crc = match out.copy(file).await {
            Ok(crc) => crc,
            Err((error, reason)) => {
                progress.bad = reason.map(|reason| (i, reason));
                return Err(error);
            }
        };
        if let Some(folder) = &mut folder {
            out.write(&folder.plan.descriptor(i, crc)).await?;
        }
    }
    if let Some(folder) = &folder {
        out.write(&folder.plan.directory()).await?;
    }
    // Every source checked out: only now does the last record go.
    out.flush().await?;
    progress.all_sent = true;
    events.emit(Event::Progress {
        done: total,
        total: Some(total),
    });
    events.emit(Event::AllSent);
    let sent = HEXLOWER.encode(&out.hash.finalize());
    let ack = out.pipe.read_within(ACK_WAIT).await?;
    out.pipe.shutdown().await;
    let ack: Value =
        serde_json::from_slice(&ack).map_err(|_| Error::Protocol("a malformed acknowledgement"))?;
    if ack["ack"] != "ok" {
        return Err(Error::NotSaved(FailReason::NotSaved));
    }
    if ack["sha256"] != sent.as_str() {
        return Err(Error::NotSaved(FailReason::HashMismatch));
    }
    Ok(())
}

/// Bytes on their way into transit records, hashed for the receiver's ack.
struct Out<'a> {
    pipe: Pipe,
    /// The record being filled. A full one goes out only when more follows, so
    /// the last one waits for [`Out::flush`].
    buf: Vec<u8>,
    hash: Sha256,
    /// Bytes of the files read so far, of `total`.
    done: u64,
    total: u64,
    shown: Instant,
    events: &'a Events,
}

impl Out<'_> {
    async fn write(&mut self, mut data: &[u8]) -> Result<(), Error> {
        while !data.is_empty() {
            if self.buf.len() == RECORD {
                self.flush().await?;
            }
            let n = (RECORD - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        if self.buf.is_empty() {
            return Ok(());
        }
        self.hash.update(&self.buf);
        self.pipe.send(&self.buf).await?;
        self.buf.clear();
        if self.shown.elapsed() >= PROGRESS_EVERY {
            self.shown = Instant::now();
            self.events.emit(Event::Progress {
                done: self.done,
                total: Some(self.total),
            });
        }
        Ok(())
    }

    /// Writes one file, as long as its item says it is, and returns its
    /// CRC-32. The error says what was wrong with the file, if it was the file.
    async fn copy(&mut self, file: &File) -> Result<u32, (Error, Option<FailReason>)> {
        let unread = (Error::Source, Some(FailReason::NotReceived));
        let mut reader = file.source.open().await.map_err(|_| unread.clone())?;
        let mut chunk = vec![0; 64 * 1024];
        let mut hasher = file.blake3.as_ref().map(|_| blake3::Hasher::new());
        let mut left = file.size;
        let mut crc = crc32fast::Hasher::new();
        loop {
            let n = reader.read(&mut chunk).await.map_err(|_| unread.clone())?;
            if n == 0 {
                break;
            }
            left = left.checked_sub(n as u64).ok_or(unread.clone())?;
            if let Some(hasher) = &mut hasher {
                hasher.update(&chunk[..n]);
            }
            crc.update(&chunk[..n]);
            self.done += n as u64;
            self.write(&chunk[..n]).await.map_err(|e| (e, None))?;
        }
        if left > 0 {
            return Err(unread);
        }
        if let (Some(hasher), Some(want)) = (hasher, &file.blake3)
            && !want.eq_ignore_ascii_case(hasher.finalize().to_hex().as_str())
        {
            return Err((Error::Source, Some(FailReason::HashMismatch)));
        }
        Ok(crc.finalize())
    }
}
