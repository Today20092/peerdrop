use crate::{
    CONSENT, Code, Error, IDLE, Network, Progress, Result, wait,
    wire::{CONTROL, DRIVE, File, MAX_FILES, Peer},
};
use peerdrop::{
    Accepted, Cancel, Event, Intent, ItemWriter,
    wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status},
};
use serde_json::{Value, json};

/// Only possession of the join code was verified. There is no durable identity.
#[non_exhaustive]
pub struct Offer {
    /// Fresh local id for Folder::delivery.
    pub id: String,
    /// Checked relative paths, untrusted names and sizes, no hashes.
    pub items: Vec<Item>,
}

/// The app decides what to take. A closure returning a future works too.
pub trait Host {
    fn incoming(
        &self,
        offer: Offer,
    ) -> impl Future<Output = std::result::Result<Accepted, DeclineReason>> + Send;
}

impl<F, Fut> Host for F
where
    F: Fn(Offer) -> Fut,
    Fut: Future<Output = std::result::Result<Accepted, DeclineReason>> + Send,
{
    fn incoming(
        &self,
        offer: Offer,
    ) -> impl Future<Output = std::result::Result<Accepted, DeclineReason>> + Send {
        self(offer)
    }
}

/// Local outcomes in offer order, including skipped and unfinished items.
#[non_exhaustive]
pub struct ReceiveReport {
    pub items: Vec<ItemResult>,
    pub error: Option<Error>,
}

impl Network {
    /// Join a sender. Cancel and await the call to let pending writes and
    /// destination cleanup finish. Returns a report once the host has said yes.
    pub async fn receive(
        &self,
        code: &Code,
        host: &(impl Host + Sync),
        cancel: Cancel,
    ) -> Result<ReceiveReport> {
        let mut conn = self.connect(code, false, &cancel).await?;
        let listing = wait(&cancel, IDLE, Listing::read(&mut conn.peer)).await?;
        let mut take = listing.items.clone();
        let offer = Offer {
            id: peerdrop::token::new_id(),
            items: listing.items,
        };
        let answer = wait(&cancel, CONSENT, async {
            host.incoming(offer).await.map_err(Error::Declined)
        })
        .await;
        let accepted = match answer {
            Ok(accepted) => accepted,
            Err(error) => {
                conn.close().await;
                return Err(error);
            }
        };
        accepted.select(&mut take);
        let mut items: Vec<_> = (0..listing.files.len())
            .map(|i| ItemResult::new(&i.to_string(), Status::Skipped))
            .collect();
        for item in &take {
            items[index(item)] = ItemResult::failed(&item.id, FailReason::NotReceived);
        }
        conn.path(&accepted.events);
        let mut download = Download {
            peer: &mut conn.peer,
            transfer: &listing.transfer,
            cancel: &cancel,
            accepted: &accepted,
            progress: Progress {
                events: &accepted.events,
                done: 0,
                total: Some(take.iter().filter_map(|i| i.size).sum()),
            },
        };
        let mut error = download
            .fetch(&take, &listing.files, &mut items)
            .await
            .err();
        if error.is_none() && take.len() != items.len() {
            let _ = conn.peer.send(CONTROL, json!({"type":"session-end"})).await;
        }
        conn.close().await;
        let destination = &accepted.destination;
        destination.discard_partials().await;
        if error == Some(Error::Cancelled) {
            for result in &mut items {
                if result.reason == Some(FailReason::NotReceived) {
                    *result = ItemResult::new(&result.id, Status::Cancelled);
                }
            }
        }
        let whole = take.iter().all(|i| items[index(i)].arrived());
        if let Err(reason) = destination.finish(whole).await {
            for result in items.iter_mut().filter(|r| r.arrived()) {
                *result = ItemResult::failed(&result.id, reason);
            }
            error = Some(Error::NotSaved(reason));
        }
        Ok(ReceiveReport { items, error })
    }
}

fn index(item: &Item) -> usize {
    item.id.parse().expect("local sequential id")
}

struct Listing {
    transfer: String,
    files: Vec<File>,
    items: Vec<Item>,
}

fn text(value: &Value) -> Result<String> {
    value.as_str().map(String::from).ok_or(Error::Protocol)
}

impl Listing {
    async fn read(peer: &mut Peer) -> Result<Self> {
        let start = peer.message(CONTROL, "transfer-start").await?;
        let transfer = text(&start["transferId"])?;
        let count = start["totalFiles"].as_u64().ok_or(Error::Protocol)?;
        if transfer.is_empty() || transfer.len() > 128 || !(1..=MAX_FILES as u64).contains(&count) {
            return Err(Error::Protocol);
        }
        let offer = peer.message(CONTROL, "transfer-ready").await?;
        let entries = offer["files"].as_array().ok_or(Error::Protocol)?;
        if offer["transferId"] != transfer || entries.len() as u64 != count {
            return Err(Error::Protocol);
        }
        let mut files = Vec::new();
        let mut items = Vec::new();
        let mut total = 0;
        let mut ids = std::collections::HashSet::new();
        for entry in entries {
            let file = File {
                id: text(&entry["id"])?,
                name: text(&entry["name"])?,
                path: text(&entry["path"])?,
                size: entry["size"].as_u64().ok_or(Error::Protocol)?,
            };
            file.check()?;
            if entry["kind"] != "file"
                || entry["transferId"] != transfer
                || !ids.insert(file.id.clone())
            {
                return Err(Error::Protocol);
            }
            // AlterSend permits a display name different from the source basename.
            let (parent, _) = file.path.rsplit_once('/').ok_or(Error::Protocol)?;
            let path = format!("{parent}/{}", file.name);
            let relative = &path[1..];
            peerdrop::path::check(relative).map_err(|_| Error::Protocol)?;
            items.push(Item {
                id: items.len().to_string(),
                kind: ItemKind::File,
                path: Some(relative.into()),
                size: Some(file.size),
                ..Item::default()
            });
            total += file.size;
            files.push(file);
        }
        if start["totalBytes"] != total {
            return Err(Error::Protocol);
        }
        Ok(Self {
            transfer,
            files,
            items,
        })
    }
}

struct Download<'a> {
    peer: &'a mut Peer,
    transfer: &'a str,
    accepted: &'a Accepted,
    cancel: &'a Cancel,
    progress: Progress<'a>,
}

impl Download<'_> {
    fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() || self.accepted.cancel.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn fetch(
        &mut self,
        take: &[Item],
        files: &[File],
        items: &mut [ItemResult],
    ) -> Result<()> {
        self.check()?;
        if take.is_empty() {
            return Ok(());
        }
        self.accepted
            .destination
            .prepare(take)
            .await
            .map_err(Error::Declined)?;
        self.check()?;
        self.accepted.events.emit(Event::Accepted);
        for (position, item) in take.iter().enumerate() {
            self.check()?;
            let i = index(item);
            let file = &files[i];
            let result = self.save(item, file).await;
            match result {
                Ok(saved) => items[i] = saved,
                Err(error) => {
                    if let Error::NotSaved(reason) = error {
                        items[i] = ItemResult::failed(&item.id, reason);
                    }
                    self.peer.stop(&file.id).await;
                    return Err(error);
                }
            }
            if !items[i].arrived() {
                self.peer.stop(&file.id).await;
                return Err(Error::NotSaved(
                    items[i].reason.unwrap_or(FailReason::NotSaved),
                ));
            }
            // Losing the receipt cannot undo a commit.
            let receipt = self.receipt(file).await;
            if position + 1 < take.len() {
                receipt?;
            }
        }
        Ok(())
    }

    async fn receipt(&mut self, file: &File) -> Result<()> {
        self.peer
            .send(DRIVE, json!({"type": "ack", "transferId": file.id}))
            .await?;
        let complete = json!({
            "type": "download-complete", "transferId": self.transfer,
            "fileId": file.id, "fileName": file.name, "savedTo": file.name
        });
        self.peer.send(CONTROL, complete).await
    }

    async fn save(&mut self, item: &Item, file: &File) -> Result<ItemResult> {
        let mut writer = self
            .accepted
            .destination
            .open(item, 0)
            .await
            .map_err(Error::NotSaved)?;
        match self.write(file, writer.as_mut()).await {
            Ok(()) => Ok(writer.commit(Intent::default()).await),
            Err(error) => {
                writer.discard().await;
                Err(error)
            }
        }
    }

    async fn write(&mut self, file: &File, writer: &mut dyn ItemWriter) -> Result<()> {
        let cancel = self.cancel;
        let local = &self.accepted.cancel;
        let start = async {
            let request = json!({
                "type": "download-request", "transferId": self.transfer,
                "fileId": file.id, "fileName": file.name, "path": file.path,
                "totalBytes": file.size
            });
            self.peer.send(CONTROL, request).await?;
            let begin = self.peer.message(DRIVE, "start").await?;
            if begin["transferId"] != file.id
                || begin["name"] != file.name
                || begin["size"] != file.size
                || begin["chunkSize"] != file.chunk_size()
            {
                return Err(Error::Protocol);
            }
            let indices: Vec<_> = (0..file.count()).collect();
            let need = json!({"type": "need", "transferId": file.id, "indices": indices});
            self.peer.send(DRIVE, need).await
        };
        receiving(cancel, local, start).await?;
        for i in 0..file.count() {
            let data = receiving(cancel, local, self.peer.chunk(file, i)).await?;
            writer.write(data).await.map_err(Error::NotSaved)?;
            self.progress.add(file.len(i));
        }
        let end = receiving(cancel, local, self.peer.message(DRIVE, "complete")).await?;
        if end["transferId"] != file.id {
            return Err(Error::Protocol);
        }
        self.check()
    }
}

async fn receiving<T>(
    cancel: &Cancel,
    local: &Cancel,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        ()=local.cancelled()=>Err(Error::Cancelled),
        done=wait(cancel,IDLE,work)=>done,
    }
}
