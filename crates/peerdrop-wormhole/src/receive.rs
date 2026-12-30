//! Joining a sender with a code.

use std::time::Duration;

use data_encoding::HEXLOWER;
use peerdrop::wire::{Item, ItemKind, ItemResult, Status};
use peerdrop::{Accepted, ActivePath, Cancel, Destination, Event, Events, Intent, ItemWriter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout};

use crate::mailbox::{self, Mailbox};
use crate::transit::{self, Hints, Pipe, Role};
use crate::{Code, Error, Options, PROGRESS_EVERY, gave_up, transit_key};

/// How long a receive waits for the sender's side of the key exchange and its
/// offer: a mistyped nameplate would otherwise wait for nobody.
const OFFER_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });

/// What a sender offers. The names and numbers are the sender's word.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Listing {
    File { name: String, size: u64 },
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
        if offer.get("directory").is_some() {
            return Err(Error::Unsupported("receiving a folder"));
        }
        if offer.get("message").is_some() {
            return Err(Error::Unsupported("a text message"));
        }
        Err(malformed())
    }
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
/// another one is refused with [`Error::ServerNotAllowed`].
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
        let mut mailbox = mailbox::join(&options.mailbox, &code.code).await?;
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
    /// Its `cancel`, and the one given to [`receive`], stop it. Dropping this
    /// future instead closes the connections but leaves the destination's
    /// unfinished files.
    pub async fn accept(mut self, accepted: Accepted) -> ReceiveReport {
        let Listing::File { name, size } = self.listing.clone();
        let item = Item {
            id: "0".to_owned(),
            kind: ItemKind::File,
            path: Some(name),
            size: Some(size),
            ..Item::default()
        };
        let mut take = vec![item.clone()];
        accepted.select(&mut take);
        let Accepted {
            destination,
            cancel,
            events,
            ..
        } = accepted;
        let cancels = [cancel, self.cancel.clone()];
        let mut receiving = Receiving {
            destination: destination.as_ref(),
            cancels: &cancels,
            events: &events,
            results: vec![ItemResult::new(&item.id, Status::Skipped)],
            path: None,
            pipe: None,
            sha256: None,
        };
        let mut error = if take.is_empty() {
            None
        } else {
            receiving.file(&mut self, &item).await.err()
        };

        // Nothing unfinished is left, and the destination hears the end once.
        destination.discard_partials().await;
        let whole = error.is_none() && receiving.results.iter().all(ItemResult::arrived);
        if let Err(reason) = destination.finish(whole).await {
            for result in receiving.results.iter_mut().filter(|r| r.arrived()) {
                *result = ItemResult::failed(&result.id, reason);
            }
            error = Some(Error::NotSaved(reason));
        }

        let results = receiving.results;
        let path = receiving.path;
        match (receiving.pipe, receiving.sha256) {
            // Every byte came: say whether it is saved.
            (Some(mut pipe), Some(sha256)) => {
                let saved = results.iter().all(ItemResult::arrived);
                let ack = json!({ "ack": if saved { "ok" } else { "failed" }, "sha256": sha256 });
                // What is saved here stays saved when the sender never hears it.
                let _ = pipe.send(ack.to_string().as_bytes()).await;
                pipe.shutdown().await;
                self.mailbox.close("happy").await;
            }
            _ => {
                if !self.answered || error.as_ref().is_some_and(|e| *e != Error::GaveUp) {
                    self.mailbox.give_up("transfer rejected").await;
                }
                self.answered = true;
                self.mailbox.close("errory").await;
            }
        }
        ReceiveReport {
            items: vec![Received {
                path: item.path,
                result: results
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| ItemResult::new("0", Status::Skipped)),
            }],
            cancelled: matches!(error, Some(Error::Cancelled | Error::GaveUp)),
            error,
            path,
        }
    }
}

struct Receiving<'a> {
    destination: &'a dyn Destination,
    cancels: &'a [Cancel; 2],
    events: &'a Events,
    results: Vec<ItemResult>,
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

impl Receiving<'_> {
    async fn file(&mut self, incoming: &mut Incoming, item: &Item) -> Result<(), Error> {
        self.destination
            .prepare(std::slice::from_ref(item))
            .await
            .map_err(Error::Declined)?;
        self.pipe = Some(self.connect(incoming).await?);
        let size = item.size.unwrap_or_default();
        let mut writer = self
            .destination
            .open(item, 0)
            .await
            .map_err(|reason| self.failed(&item.id, reason))?;
        match self.copy(incoming, writer.as_mut(), item, size).await {
            Ok(()) => {
                self.results[0] = writer.commit(Intent::default()).await;
                Ok(())
            }
            Err(error) => {
                writer.discard().await;
                Err(error)
            }
        }
    }

    fn failed(&mut self, id: &str, reason: peerdrop::wire::FailReason) -> Error {
        self.results[0] = ItemResult::failed(id, reason);
        Error::NotSaved(reason)
    }

    /// Answers yes and finds a way to the sender.
    async fn connect(&mut self, incoming: &mut Incoming) -> Result<Pipe, Error> {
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
        Ok(pipe)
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
        // A hang-up often arrives before the word that says why.
        if matches!(record, Err(Error::Connection(_)))
            && timeout(Duration::from_secs(1), gave_up(mailbox))
                .await
                .is_ok()
        {
            return Err(Error::GaveUp);
        }
        record
    }

    /// Writes exactly `size` bytes of records. A write that began is waited
    /// for.
    async fn copy(
        &mut self,
        incoming: &mut Incoming,
        writer: &mut dyn ItemWriter,
        item: &Item,
        size: u64,
    ) -> Result<(), Error> {
        let mut hash = Sha256::new();
        let mut done = 0u64;
        let mut shown = Instant::now();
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
                .map_err(|reason| self.failed(&item.id, reason))?;
            if shown.elapsed() >= PROGRESS_EVERY || done == size {
                shown = Instant::now();
                self.events.emit(Event::Progress {
                    done,
                    total: Some(size),
                });
            }
        }
        self.events.emit(Event::AllSent);
        self.sha256 = Some(HEXLOWER.encode(&hash.finalize()));
        Ok(())
    }
}
