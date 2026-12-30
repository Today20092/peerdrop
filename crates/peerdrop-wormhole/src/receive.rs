//! Joining a sender with a code.

use std::path::PathBuf;
use std::time::Duration;

use data_encoding::HEXLOWER;
use peerdrop::wire::{FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{Accepted, ActivePath, Cancel, Destination, Event, Events, Intent, ItemWriter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, timeout};

use crate::mailbox::{self, Mailbox};
use crate::transit::{self, Hints, Pipe, Role};
use crate::{
    Code, Error, Options, PROGRESS_EVERY, distinct, gave_up, or_gave_up, transit_key, zip,
};

/// How long a receive waits for the sender's side of the key exchange and its
/// offer: a mistyped nameplate would otherwise wait for nobody.
const OFFER_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });

/// What a sender offers. The names and numbers are the sender's word.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Listing {
    File {
        name: String,
        size: u64,
    },
    /// Its files are named inside its zip, which comes after the yes.
    Folder {
        name: String,
        files: u64,
        /// What the files hold, and what crosses the network.
        bytes: u64,
        zip_bytes: u64,
    },
}

impl Listing {
    fn parse(offer: &Value) -> Result<Self, Error> {
        let malformed = || Error::Protocol("a malformed offer");
        // One name, no path: anything else could land outside the folder.
        let name = |v: &Value| -> Result<String, Error> {
            let name = v.as_str().ok_or_else(malformed)?;
            if name.contains('/') || peerdrop::path::check(name).is_err() {
                return Err(Error::Protocol("a file name that is not allowed"));
            }
            Ok(name.to_owned())
        };
        if let Some(file) = offer.get("file") {
            return Ok(Self::File {
                name: name(&file["filename"])?,
                size: file["filesize"].as_u64().ok_or_else(malformed)?,
            });
        }
        if let Some(folder) = offer.get("directory") {
            let mode = folder["mode"].as_str().unwrap_or_default();
            if !mode.starts_with("zipfile") {
                return Err(Error::Unsupported("this folder format"));
            }
            let number = |key: &str| folder[key].as_u64().ok_or_else(malformed);
            return Ok(Self::Folder {
                name: name(&folder["dirname"])?,
                files: number("numfiles")?,
                bytes: number("numbytes")?,
                zip_bytes: number("zipsize")?,
            });
        }
        if offer.get("message").is_some() {
            return Err(Error::Unsupported("a text message"));
        }
        Err(malformed())
    }
}

/// Where a folder is unpacked and checked before anything of it is saved.
#[derive(Debug, Clone)]
pub struct Staging {
    /// `None`: the destination.
    root: Option<PathBuf>,
    max_bytes: u64,
    max_entries: u64,
}

impl Staging {
    /// `root` is a folder of the app's own. A folder with more than
    /// `max_bytes` in its files, or more than `max_entries` files, is refused.
    ///
    /// Its filesystem needs room for the folder, and so does the destination:
    /// both copies are there for a moment. Nothing is left in it afterwards,
    /// unless the process is killed.
    pub fn new(root: impl Into<PathBuf>, max_bytes: u64, max_entries: u64) -> Self {
        Self {
            root: Some(root.into()),
            max_bytes,
            max_entries,
        }
    }

    /// For a destination that is private itself, such as an app's store: the
    /// files go straight into it, so the folder needs its room only once. The
    /// limits are those of [`Staging::new`].
    ///
    /// The destination gets each file before anything is checked, as an item
    /// with an id (`"0"`, `"1"` and so on, in the order of the zip) and neither
    /// path nor size. It hears the real names in `prepare`, once, after every
    /// file is committed and the whole zip is checked. It must show nothing
    /// before the [`ReceiveReport`], then keep only the files whose `result`
    /// there arrived and drop the others. When the app chose only some files,
    /// [`ReceiveReport::arrived`] is false though those are here.
    pub fn in_destination(max_bytes: u64, max_entries: u64) -> Self {
        Self {
            root: None,
            max_bytes,
            max_entries,
        }
    }
}

/// One receive's own place in the staging folder, removed when dropped.
struct Staged(PathBuf);

/// The file being unpacked.
enum Unpacking {
    Staged(tokio::fs::File),
    InDestination(Box<dyn ItemWriter>),
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn staging_failed(error: std::io::Error) -> Error {
    Error::Staging(error.kind())
}

/// One item of a receive.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Received {
    /// The item's path as offered. Untrusted.
    pub path: Option<String>,
    pub result: ItemResult,
}

/// How a receive ended.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReceiveReport {
    pub items: Vec<Received>,
    /// Someone stopped it, here or there. What was saved by then stays.
    pub cancelled: bool,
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

/// An offer waiting to be answered. Dropping it unanswered declines it, so
/// the sender does not wait for an answer that never comes.
#[must_use = "dropping it declines the offer"]
pub struct Incoming {
    /// A new id for this receive, as for [`Destination`]s that name one.
    pub id: String,
    pub listing: Listing,
    mailbox: Mailbox,
    theirs: Hints,
    options: Options,
    cancel: Cancel,
    answered: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.answered {
            // What the Python program sends when its user says no.
            self.mailbox
                .send_on_drop(&json!({ "error": "transfer rejected" }));
        }
    }
}

/// Joins the sender that has `code` and reads its offer.
///
/// Connects to the mailbox server of `options` only. A `code` that names
/// another one is refused with [`Error::ServerNotAllowed`], and so is a server
/// that a link named if any address of it is this device's or a local
/// network's.
pub async fn receive(code: Code, options: Options, cancel: Cancel) -> Result<Incoming, Error> {
    options.check()?;
    if code
        .rendezvous
        .as_ref()
        .is_some_and(|named| *named != options.mailbox)
    {
        return Err(Error::ServerNotAllowed);
    }
    let work = async {
        let linked = code.rendezvous.is_some();
        let mut mailbox = mailbox::join(&options.mailbox, &code.code, linked).await?;
        let mut theirs = Hints::default();
        loop {
            let message = mailbox.read().await?;
            if message.get("error").is_some() {
                return Err(Error::GaveUp);
            }
            if let Some(transit) = message.get("transit") {
                theirs = Hints::from_json(transit);
            }
            if let Some(offer) = message.get("offer") {
                return match Listing::parse(offer) {
                    Ok(listing) => Ok((mailbox, listing, theirs)),
                    Err(error) => {
                        mailbox.give_up(&error.to_string()).await;
                        mailbox.close("errory").await;
                        Err(error)
                    }
                };
            }
        }
    };
    let (mailbox, listing, theirs) = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        offered = timeout(OFFER_WAIT, work) => {
            offered.map_err(|_| Error::TimedOut("the sender"))??
        }
    };
    Ok(Incoming {
        id: peerdrop::token::new_id(),
        listing,
        mailbox,
        theirs,
        options,
        cancel,
        answered: false,
    })
}

impl Incoming {
    /// Says no.
    pub async fn decline(mut self) {
        self.answered = true;
        self.mailbox.give_up("transfer rejected").await;
        self.mailbox.close("happy").await;
    }

    /// Says yes and receives into the destination of `accepted`.
    ///
    /// A folder needs `staging`; a file does not use it. The destination hears
    /// the real names of a folder's files only once all of them are here and
    /// checked. The ids of the items are `"0"`, `"1"` and so on: the
    /// one file, or a folder's files in the order of its zip.
    ///
    /// Its `cancel`, and the one given to [`receive`], stop it. Dropping this
    /// future instead closes the connections and clears the staging folder,
    /// but leaves the destination's unfinished files.
    pub async fn accept(mut self, accepted: Accepted, staging: Option<Staging>) -> ReceiveReport {
        let cancels = [accepted.cancel.clone(), self.cancel.clone()];
        let mut receiving = Receiving {
            accepted: &accepted,
            destination: accepted.destination.as_ref(),
            cancels: &cancels,
            events: &accepted.events,
            items: Vec::new(),
            path: None,
            pipe: None,
            sha256: None,
        };
        let listing = self.listing.clone();
        let mut error = match listing {
            Listing::File { name, size } => receiving.file(&mut self, name, size).await,
            Listing::Folder { .. } => receiving.folder(&mut self, staging).await,
        }
        .err();

        // Nothing unfinished is left, and the destination hears the end once.
        let destination = receiving.destination;
        destination.discard_partials().await;
        let arrived = |i: &Received| i.result.arrived();
        let whole = error.is_none() && receiving.items.iter().all(arrived);
        if let Err(reason) = destination.finish(whole).await {
            for item in receiving.items.iter_mut().filter(|i| i.result.arrived()) {
                item.result = ItemResult::failed(&item.result.id, reason);
            }
            error = Some(Error::NotSaved(reason));
        }

        let cancelled = matches!(error, Some(Error::Cancelled | Error::GaveUp));
        if cancelled {
            for Received { result, .. } in &mut receiving.items {
                if result.reason == Some(FailReason::NotReceived) {
                    *result = ItemResult::new(&result.id, Status::Cancelled);
                }
            }
        }

        let Receiving {
            items,
            path,
            pipe,
            sha256,
            ..
        } = receiving;
        match (pipe, sha256) {
            // Every byte came: say whether it is saved.
            (Some(mut pipe), Some(sha256)) => {
                let saved = error.is_none() && items.iter().all(arrived);
                let ack = json!({ "ack": if saved { "ok" } else { "failed" }, "sha256": sha256 });
                // What is saved here stays saved when the sender never hears it.
                let _ = pipe.send(ack.to_string().as_bytes()).await;
                pipe.shutdown().await;
                self.mailbox.close("happy").await;
            }
            _ => {
                if error != Some(Error::GaveUp) {
                    self.mailbox.give_up("transfer rejected").await;
                }
                self.answered = true;
                self.mailbox.close("errory").await;
            }
        }
        ReceiveReport {
            items,
            cancelled,
            error,
            path,
        }
    }
}

struct Receiving<'a> {
    accepted: &'a Accepted,
    destination: &'a dyn Destination,
    cancels: &'a [Cancel; 2],
    events: &'a Events,
    /// How each item ended, once its name is known.
    items: Vec<Received>,
    path: Option<ActivePath>,
    /// The connection, open until the acknowledgement.
    pipe: Option<Pipe>,
    /// Of every byte that came, once all did.
    sha256: Option<String>,
}

async fn stopped([one, other]: &[Cancel; 2]) {
    tokio::select! {
        () = one.cancelled() => {}
        () = other.cancelled() => {}
    }
}

/// Progress, at most every [`PROGRESS_EVERY`] and once at the end.
struct Meter {
    total: u64,
    shown: Instant,
    ended: bool,
}

impl Meter {
    fn new(total: u64) -> Self {
        Self {
            total,
            shown: Instant::now(),
            ended: false,
        }
    }

    fn say(&mut self, events: &Events, done: u64) {
        let ends = done == self.total && !self.ended;
        if self.shown.elapsed() >= PROGRESS_EVERY || ends {
            self.shown = Instant::now();
            self.ended |= ends;
            events.emit(Event::Progress {
                done,
                total: Some(self.total),
            });
        }
    }
}

impl Receiving<'_> {
    /// Notes the items by their names, and returns those the app takes, after
    /// the destination made room for them.
    async fn prepare(&mut self, files: Vec<(String, u64)>) -> Result<Vec<(usize, Item)>, Error> {
        let items: Vec<Item> = files
            .into_iter()
            .enumerate()
            .map(|(i, (path, size))| Item {
                id: i.to_string(),
                kind: ItemKind::File,
                path: Some(path),
                size: Some(size),
                ..Item::default()
            })
            .collect();
        self.items = items
            .iter()
            .map(|item| Received {
                path: item.path.clone(),
                result: ItemResult::new(&item.id, Status::Skipped),
            })
            .collect();
        let mut take = items;
        self.accepted.select(&mut take);
        // Only what the app left out counts as skipped. An id is its item's place.
        for at in take.iter().filter_map(|item| item.id.parse().ok()) {
            self.failed(at, FailReason::NotReceived);
        }
        if !take.is_empty() {
            self.destination
                .prepare(&take)
                .await
                .map_err(Error::Declined)?;
        }
        // An id is its item's place.
        Ok(take
            .into_iter()
            .filter_map(|item| Some((item.id.parse().ok()?, item)))
            .collect())
    }

    fn failed(&mut self, at: usize, reason: FailReason) -> Error {
        self.items[at].result = ItemResult::failed(&at.to_string(), reason);
        Error::NotSaved(reason)
    }

    /// Answers yes and finds a way to the sender.
    async fn connect(&mut self, incoming: &mut Incoming) -> Result<(), Error> {
        let Incoming {
            mailbox,
            theirs,
            options,
            answered,
            ..
        } = incoming;
        let work = async {
            let listener = transit::listen(&options.transit, &options.interfaces).await?;
            let hints = listener.hints.to_json(&options.transit);
            mailbox.send(&json!({ "transit": hints })).await?;
            mailbox
                .send(&json!({ "answer": { "file_ack": "ok" } }))
                .await?;
            *answered = true;
            self.events.emit(Event::Accepted);
            let key = transit_key(&mailbox.key);
            let connecting =
                transit::connect(key, Role::Receiver, listener, theirs, &options.transit);
            tokio::select! {
                biased;
                connected = connecting => connected,
                () = gave_up(mailbox) => Err(Error::GaveUp),
            }
        };
        let (pipe, path) = tokio::select! {
            biased;
            () = stopped(self.cancels) => return Err(Error::Cancelled),
            connected = work => connected?,
        };
        self.path = Some(path.clone());
        self.events.emit(Event::Path(path));
        self.pipe = Some(pipe);
        Ok(())
    }

    /// The next record. A cancel, or the sender's word that it gave up, ends
    /// the wait.
    async fn record(&mut self, incoming: &mut Incoming) -> Result<bytes::Bytes, Error> {
        let pipe = self.pipe.as_mut().ok_or(Error::Connection("closed"))?;
        let mailbox = &mut incoming.mailbox;
        let record = tokio::select! {
            biased;
            () = stopped(self.cancels) => Err(Error::Cancelled),
            record = pipe.read() => record,
            () = gave_up(mailbox) => Err(Error::GaveUp),
        };
        let record = or_gave_up(record, mailbox).await;
        // No program sends one, and it would hold the transfer open for nothing.
        if record.as_ref().is_ok_and(|r| r.is_empty()) {
            return Err(Error::Protocol("an empty record"));
        }
        record
    }

    fn check_cancel(&self) -> Result<(), Error> {
        if self.cancels.iter().any(Cancel::is_cancelled) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    /// One file, straight into the destination.
    async fn file(
        &mut self,
        incoming: &mut Incoming,
        name: String,
        size: u64,
    ) -> Result<(), Error> {
        let Some((at, item)) = self.prepare(vec![(name, size)]).await?.pop() else {
            return Ok(());
        };
        self.connect(incoming).await?;
        let mut writer = self
            .destination
            .open(&item, 0)
            .await
            .map_err(|reason| self.failed(at, reason))?;
        match self.copy(incoming, at, writer.as_mut(), size).await {
            Ok(()) => {
                self.items[at].result = writer.commit(Intent::default()).await;
                Ok(())
            }
            Err(error) => {
                writer.discard().await;
                Err(error)
            }
        }
    }

    /// Writes exactly `size` bytes of records. A write that began is waited
    /// for.
    async fn copy(
        &mut self,
        incoming: &mut Incoming,
        at: usize,
        writer: &mut dyn ItemWriter,
        size: u64,
    ) -> Result<(), Error> {
        let mut hash = Sha256::new();
        let mut done = 0u64;
        let mut meter = Meter::new(size);
        while done < size {
            let record = self.record(incoming).await?;
            done += record.len() as u64;
            if done > size {
                return Err(Error::Protocol("more bytes than it offered"));
            }
            hash.update(&record);
            writer
                .write(record)
                .await
                .map_err(|reason| self.failed(at, reason))?;
            meter.say(self.events, done);
        }
        self.check_cancel()?;
        self.events.emit(Event::AllSent);
        self.sha256 = Some(HEXLOWER.encode(&hash.finalize()));
        Ok(())
    }

    /// A folder: unpacked into staging, checked whole, then saved.
    async fn folder(
        &mut self,
        incoming: &mut Incoming,
        staging: Option<Staging>,
    ) -> Result<(), Error> {
        let Listing::Folder {
            name,
            files,
            bytes,
            zip_bytes,
        } = incoming.listing.clone()
        else {
            return Err(Error::Protocol("not a folder"));
        };
        let staging = staging.ok_or(Error::Invalid("a folder needs a staging folder"))?;
        // A zip is little more than its files: headers, and what deflate adds.
        let most_zip = bytes
            .saturating_add(bytes / 100)
            .saturating_add(files.saturating_mul(zip::MAX_HEADERS))
            .saturating_add(1 << 20);
        if files > staging.max_entries || bytes > staging.max_bytes || zip_bytes > most_zip {
            return Err(Error::TooLarge);
        }
        let staged = match &staging.root {
            Some(root) => {
                let staged = Staged(root.join(peerdrop::token::new_id()));
                peerdrop::owner_only::create_dir(&staged.0).map_err(staging_failed)?;
                Some(staged)
            }
            None => None,
        };
        self.connect(incoming).await?;
        // Folder entries count too, so there is room for some.
        let entries = usize::try_from(staging.max_entries.saturating_mul(2)).unwrap_or(usize::MAX);
        let unpack = zip::Unpack::new(bytes, entries);
        let mut open = None;
        let unpacked = self
            .unpack(
                incoming,
                staged.as_ref(),
                unpack,
                (files, bytes, zip_bytes),
                &mut open,
            )
            .await;
        if let Some(Unpacking::InDestination(writer)) = open.take() {
            writer.discard().await;
        }
        let found = unpacked?;

        let found: Vec<(String, u64)> = found
            .into_iter()
            .map(|(path, size)| (format!("{name}/{path}"), size))
            .collect();
        let paths = found.iter().map(|(path, _)| path.as_str());
        if paths.clone().any(|p| peerdrop::path::check(p).is_err()) || !distinct(paths) {
            return Err(Error::Protocol("a path in the folder is not allowed"));
        }
        for (at, item) in self.prepare(found).await? {
            self.check_cancel()?;
            match &staged {
                Some(staged) => {
                    let staged = staged.0.join(at.to_string());
                    self.publish(at, &item, &staged).await?;
                }
                // Committed as it was unpacked.
                None => self.items[at].result = ItemResult::new(&item.id, Status::Received),
            }
        }
        Ok(())
    }

    /// Unpacks the zip into numbered files of `staged`, or of the destination,
    /// so that no name of the sender's reaches this disk. Returns the names and
    /// sizes, once the whole zip checked out. After an error, `open` is the file
    /// it was at.
    async fn unpack(
        &mut self,
        incoming: &mut Incoming,
        staged: Option<&Staged>,
        mut unpack: zip::Unpack,
        (files, bytes, zip_bytes): (u64, u64, u64),
        open: &mut Option<Unpacking>,
    ) -> Result<Vec<(String, u64)>, Error> {
        let other = || Error::Protocol("the folder is not what it offered");
        let (mut hash, mut got) = (Sha256::new(), 0u64);
        let mut meter = Meter::new(bytes);
        let mut found: Vec<(String, u64)> = Vec::new();
        let (mut pieces, mut unpacked) = (Vec::new(), 0u64);
        while got < zip_bytes {
            let record = self.record(incoming).await?;
            got += record.len() as u64;
            if got > zip_bytes {
                return Err(Error::Protocol("more bytes than it offered"));
            }
            hash.update(&record);
            // A record may unpack in several goes: no go holds much.
            let mut more = unpack.feed(&record, &mut pieces)?;
            loop {
                for piece in pieces.drain(..) {
                    self.check_cancel()?;
                    match piece {
                        zip::Piece::File(name) => {
                            if found.len() as u64 >= files {
                                return Err(other());
                            }
                            let id = found.len().to_string();
                            *open = Some(match staged {
                                Some(staged) => {
                                    let file = tokio::fs::File::create_new(staged.0.join(id)).await;
                                    Unpacking::Staged(file.map_err(staging_failed)?)
                                }
                                None => {
                                    let item = Item {
                                        id,
                                        kind: ItemKind::File,
                                        ..Item::default()
                                    };
                                    let writer = self.destination.open(&item, 0).await;
                                    Unpacking::InDestination(writer.map_err(Error::NotSaved)?)
                                }
                            });
                            found.push((name, 0));
                        }
                        zip::Piece::Bytes(data) => {
                            unpacked += data.len() as u64;
                            if let (Some(open), Some(last)) = (open.as_mut(), found.last_mut()) {
                                last.1 += data.len() as u64;
                                match open {
                                    Unpacking::Staged(file) => {
                                        file.write_all(&data).await.map_err(staging_failed)?;
                                    }
                                    Unpacking::InDestination(writer) => {
                                        writer.write(data).await.map_err(Error::NotSaved)?;
                                    }
                                }
                            }
                        }
                        zip::Piece::End => match open.take() {
                            Some(Unpacking::Staged(mut file)) => {
                                file.flush().await.map_err(staging_failed)?;
                            }
                            Some(Unpacking::InDestination(writer)) => {
                                let done = writer.commit(Intent::default()).await;
                                if !done.arrived() {
                                    let reason = done.reason.unwrap_or(FailReason::NotSaved);
                                    return Err(Error::NotSaved(reason));
                                }
                            }
                            None => {}
                        },
                    }
                }
                meter.say(self.events, unpacked);
                if !more {
                    break;
                }
                more = unpack.more(&mut pieces)?;
            }
        }
        unpack.finish()?;
        if found.len() as u64 != files || unpacked != bytes {
            return Err(other());
        }
        self.events.emit(Event::AllSent);
        self.sha256 = Some(HEXLOWER.encode(&hash.finalize()));
        Ok(found)
    }

    /// Saves one staged file. A file the destination cannot take is noted, and
    /// the others still go.
    async fn publish(&mut self, at: usize, item: &Item, staged: &PathBuf) -> Result<(), Error> {
        let mut file = tokio::fs::File::open(staged)
            .await
            .map_err(staging_failed)?;
        let mut writer = match self.destination.open(item, 0).await {
            Ok(writer) => writer,
            Err(reason) => {
                self.failed(at, reason);
                return Ok(());
            }
        };
        let mut chunk = vec![0; 256 * 1024];
        loop {
            let read = match self.check_cancel() {
                Ok(()) => file.read(&mut chunk).await.map_err(staging_failed),
                Err(cancelled) => Err(cancelled),
            };
            let n = match read {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) => {
                    writer.discard().await;
                    return Err(error);
                }
            };
            if let Err(reason) = writer
                .write(bytes::Bytes::copy_from_slice(&chunk[..n]))
                .await
            {
                writer.discard().await;
                self.failed(at, reason);
                return Ok(());
            }
        }
        self.items[at].result = writer.commit(Intent::default()).await;
        Ok(())
    }
}
