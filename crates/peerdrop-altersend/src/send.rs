use crate::{
    CONSENT, Code, Error, IDLE, Network, Progress, Result,
    wire::{self, CONTROL, DRIVE, File, Peer},
};
use peerdrop::{Cancel, Event, Events, Outgoing, SendEnd, wire::ItemKind};
use serde_json::json;
use tokio::{io::AsyncReadExt, time::timeout};

/// One entry per offered file, in order. The id is the app's original id.
#[non_exhaustive]
pub struct Sent {
    pub id: String,
    pub end: SendEnd,
}

/// A drive acknowledgement proves at most receipt. A receiver can request
/// any subset, and need not say which other files it skipped.
#[non_exhaustive]
pub struct SendReport {
    pub items: Vec<Sent>,
    pub error: Option<Error>,
}

impl Network {
    /// Host a fresh code and serve one receiver. Share the code privately.
    /// Returns an error before the offer, then a report even on interruption.
    pub async fn send(
        &self,
        code: &Code,
        files: Vec<Outgoing>,
        cancel: Cancel,
        events: Events,
    ) -> Result<SendReport> {
        let transfer = hex::encode(rand::random::<[u8; 16]>());
        let offer = Offer::new(&transfer, &files)?;
        let mut conn = self.connect(code, true, &cancel).await?;
        conn.path(&events);
        let mut items: Vec<_> = files
            .iter()
            .map(|f| Sent {
                id: f.item.id.clone(),
                end: SendEnd::NotDelivered,
            })
            .collect();
        let mut active = None;
        let mut progress = Progress {
            events: &events,
            done: 0,
            total: None,
        };
        let peer = &mut conn.peer;
        let work = async {
            peer.write(&offer.start).await?;
            peer.write(&offer.ready).await?;
            events.emit(Event::Offered);
            for n in 0..files.len() {
                let request = timeout(
                    if n == 0 { CONSENT } else { IDLE },
                    peer.message(CONTROL, "download-request"),
                )
                .await
                .map_err(|_| Error::Timeout)??;
                if request["type"] == "session-end" {
                    for sent in &mut items {
                        if sent.end == SendEnd::NotDelivered {
                            sent.end = SendEnd::Skipped
                        }
                    }
                    return Ok(());
                }
                let i = offer
                    .files
                    .iter()
                    .position(|f| request["fileId"] == f.id)
                    .ok_or(Error::Protocol)?;
                let file = &offer.files[i];
                if request["transferId"] != transfer
                    || request["fileName"] != file.name
                    || request["path"] != file.path
                    || request["totalBytes"] != file.size
                    || items[i].end != SendEnd::NotDelivered
                {
                    return Err(Error::Protocol);
                }
                if n == 0 {
                    events.emit(Event::Accepted)
                }
                active = Some(i);
                request_chunks(peer, file).await?;
                // Drain progress while writing. An early ack cannot count, and
                // a peer's cancel interrupts even a blocked source.
                let receipt = peer.reader.message(DRIVE, "ack");
                tokio::pin!(receipt);
                tokio::select! {
                    biased;
                    early=&mut receipt=>return Err(early.err().unwrap_or(Error::Protocol)),
                    sent=send_file(&mut peer.writer,file,&files[i],&mut progress)=>sent?,
                }
                items[i].end = SendEnd::Unconfirmed;
                if n + 1 == files.len() {
                    events.emit(Event::AllSent);
                }
                peer.writer
                    .write(&wire::encode(
                        DRIVE,
                        json!({"type":"complete","transferId":file.id}),
                    )?)
                    .await?;
                let ack = timeout(IDLE, receipt).await.map_err(|_| Error::Timeout)??;
                if ack["transferId"] != file.id {
                    return Err(Error::Protocol);
                }
                items[i].end = SendEnd::Received;
                active = None;
            }
            Ok(())
        };
        let result = tokio::select! {
            biased;
            ()=cancel.cancelled()=>Err(Error::Cancelled),
            result=work=>result,
        };
        if let Some(i) = active {
            if result == Err(Error::Cancelled) && items[i].end == SendEnd::NotDelivered {
                items[i].end = SendEnd::Cancelled;
            }
            peer.stop(&offer.files[i].id).await;
        }
        conn.close().await;
        Ok(SendReport {
            items,
            error: result.err(),
        })
    }
}

struct Offer {
    start: Vec<u8>,
    ready: Vec<u8>,
    files: Vec<File>,
}

impl Offer {
    fn new(transfer: &str, outgoing: &[Outgoing]) -> Result<Self> {
        if outgoing.is_empty() || outgoing.len() > wire::MAX_FILES {
            return Err(Error::Invalid);
        }
        let mut files = Vec::new();
        let mut entries = Vec::new();
        let mut total = 0;
        let mut ids = std::collections::HashSet::new();
        for out in outgoing {
            let item = &out.item;
            if item.kind != ItemKind::File
                || out.source.is_none()
                || !ids.insert(&item.id)
                || item
                    .blake3
                    .as_ref()
                    .is_some_and(|hash| blake3::Hash::from_hex(hash).is_err())
            {
                return Err(Error::Invalid);
            }
            let path = item.path.as_deref().ok_or(Error::Invalid)?;
            let file = File {
                id: hex::encode(rand::random::<[u8; 12]>()),
                name: path.rsplit('/').next().ok_or(Error::Invalid)?.into(),
                path: format!("/{path}"),
                size: item.size.ok_or(Error::Invalid)?,
            };
            file.check().map_err(|_| Error::Invalid)?;
            total += file.size;
            entries.push(json!({
                "kind": "file", "id": file.id, "transferId": transfer,
                "size": file.size, "name": file.name, "path": file.path
            }));
            files.push(file);
        }
        Ok(Self {
            start: wire::encode(
                CONTROL,
                json!({"type":"transfer-start","transferId":transfer,"totalBytes":total,"totalFiles":files.len()}),
            )?,
            ready: wire::encode(
                CONTROL,
                json!({"type":"transfer-ready","transferId":transfer,"files":entries}),
            )?,
            files,
        })
    }
}

async fn request_chunks(peer: &mut Peer, file: &File) -> Result<()> {
    let start = json!({
        "type": "start", "transferId": file.id, "name": file.name,
        "size": file.size, "chunkSize": file.chunk_size()
    });
    peer.send(DRIVE, start).await?;
    let need = timeout(IDLE, peer.message(DRIVE, "need"))
        .await
        .map_err(|_| Error::Timeout)??;
    let indices = need["indices"].as_array().ok_or(Error::Protocol)?;
    if need["transferId"] != file.id
        || indices.len() as u64 != file.count()
        || !indices.iter().enumerate().all(|(i, v)| *v == i)
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

async fn send_file(
    peer: &mut wire::Writer,
    file: &File,
    out: &Outgoing,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let mut source = out
        .source
        .as_ref()
        .ok_or(Error::Invalid)?
        .open()
        .await
        .map_err(|_| Error::Source)?;
    let mut hash = blake3::Hasher::new();
    // Check EOF and the optional digest before releasing the last chunk.
    for index in 0..file.count().max(1) {
        let mut data = vec![DRIVE, 1];
        data.extend(file.header(index));
        let head = data.len();
        data.resize(head + file.len(index), 0);
        source
            .read_exact(&mut data[head..])
            .await
            .map_err(|_| Error::Source)?;
        if out.item.blake3.is_some() {
            hash.update(&data[head..]);
        }
        if index + 1 >= file.count()
            && (source.read(&mut [0]).await.map_err(|_| Error::Source)? != 0
                || out
                    .item
                    .blake3
                    .as_ref()
                    .is_some_and(|want| !hash.finalize().to_hex().eq_ignore_ascii_case(want)))
        {
            return Err(Error::Source);
        }
        if file.size > 0 {
            peer.write(&data).await?;
        }
        progress.add(data.len() - head);
        if index + 1 < file.count() {
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}
