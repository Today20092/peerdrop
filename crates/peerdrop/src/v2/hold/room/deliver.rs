//! How a holder brings a sealed file to its recipient (§11.11), and gives it up
//! for what that one signed.
use super::*;
use crate::control::Canceller;
use crate::send::{Outgoing, Source, SourceReader};
use crate::state::StateError;
use crate::v2::hold::give::PRESENT;
use crate::v2::hold::{Held, Outcome};
use std::sync::Arc;

/// One copy on its way. Only one runs for each file.
pub(crate) struct Delivery {
    state: Arc<State>,
    file: [u8; 16],
    /// Always the same bytes, so that the recipient knows a repeat.
    pub(crate) present: HoldMessage,
    sender: String,
    hold_id: String,
    recipient: String,
    sealed_bytes: u64,
    sealed_blake3: String,
    expires_at_ms: u64,
    pub(crate) cancel: Canceller,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        lock(&self.state.uploads).sending.remove(&self.file);
    }
}

impl State {
    /// The files that this peer holds for `recipient`, by sender and `hold_id`.
    /// Not those on standby, which their senders try to bring themselves.
    /// Bring each with [`Persistent::deliver_hold`](crate::v2::Persistent::deliver_hold)
    /// when the two meet.
    pub fn held_for(&self, recipient: &str) -> Result<Vec<(String, String)>> {
        let _peers = self.alone()?;
        let shelf = self.live_shelf(crate::now_ms())?;
        let held = shelf.placed.into_iter().filter(|p| {
            let whole = |u: &Upload| u.committed.is_some() && !u.standby;
            let whole = p.upload.as_ref().is_some_and(whole);
            whole && !p.stopping && p.recipient == recipient
        });
        Ok(held.map(|p| (p.sender, p.hold_id)).collect())
    }

    /// Starts to bring a held file to `recipient`. `None`: a delivery of it runs,
    /// or it is on standby.
    pub(crate) fn begin_delivery(
        self: &Arc<Self>,
        sender: &str,
        hold_id: &str,
        recipient: &str,
    ) -> std::result::Result<Option<Delivery>, Error> {
        let _peers = self.alone()?;
        let shelf = self.live_shelf(crate::now_ms())?;
        let whole = shelf.placed.iter().find_map(|p| {
            let upload = p.upload.as_ref()?;
            let fits = p.is(sender, hold_id) && p.recipient == recipient && !p.stopping;
            fits.then_some((p, upload, upload.committed.as_ref()?))
        });
        let Some((placed, upload, evidence)) = whole else {
            return Err(Error::Unsupported("a file that is not held for this peer"));
        };
        if upload.standby {
            return Ok(None);
        }
        let file = upload.file;
        let cancel = Canceller::default();
        {
            let mut uploads = lock(&self.uploads);
            if uploads.sending.contains_key(&file) {
                return Ok(None);
            }
            uploads.sending.insert(file, cancel.clone());
        }
        // Of the private name of the file, so the same after a restart.
        let pickup_id = blake3::derive_key("peerdrop x-peerdrop-hold pickup id v1", &file);
        Ok(Some(Delivery {
            state: self.clone(),
            file,
            present: HoldMessage {
                pickup_id: Some(data_encoding::HEXLOWER.encode(&pickup_id[..16])),
                permission: Some(placed.permission.clone()),
                proof: Some(evidence.proof.clone()),
                envelope: Some(evidence.envelope.clone()),
                ..HoldMessage::ask(PRESENT, hold_id, sender)
            },
            sender: sender.into(),
            hold_id: hold_id.into(),
            recipient: recipient.into(),
            sealed_bytes: placed.sealed_bytes,
            sealed_blake3: upload.digest.clone().unwrap_or_default(),
            expires_at_ms: placed.expires_at_ms,
            cancel,
        }))
    }
}

impl Delivery {
    /// The sealed bytes, as the push after `ready` offers them.
    pub(crate) fn outgoing(&self) -> Result<Outgoing> {
        let path = self.state.upload_path(self.file)?;
        let open = move || {
            let path = path.clone();
            Box::pin(async move {
                let file = tokio::fs::File::open(path).await?;
                Ok(Box::pin(file) as SourceReader)
            }) as _
        };
        Ok(Outgoing {
            item: crate::wire::Item {
                id: "0".into(),
                kind: crate::wire::ItemKind::File,
                path: Some("0".into()),
                size: Some(self.sealed_bytes),
                ..Default::default()
            },
            source: Some(Source::new(open)),
        })
    }

    /// Whether this peer still wants to bring it: nobody stopped or dropped it,
    /// and there is time.
    pub(crate) fn stands(&self) -> bool {
        let look = || {
            let _peers = self.state.alone()?;
            let shelf = self.state.live_shelf(crate::now_ms())?;
            let ours = |p: &&Placed| p.upload.as_ref().is_some_and(|u| u.file == self.file);
            Ok::<_, StateError>(shelf.placed.iter().find(ours).is_some_and(|p| !p.stopping))
        };
        // Where the disk says nothing, the next look may.
        look().unwrap_or(true)
    }

    /// Takes the recipient's reply. `Some`: it signed how the file ended, which
    /// is on disk now, and this peer gave the file up in the same step.
    pub(crate) fn heard(&self, reply: &HoldMessage) -> Result<Option<Outcome>> {
        let about = |m: &HoldMessage| (m.op.clone(), m.hold_id.clone(), m.sender.clone());
        let Some(result) = reply
            .result
            .as_ref()
            .filter(|_| reply.state.as_deref() == Some("ended"))
            .filter(|_| about(reply) == about(&self.present))
        else {
            return Ok(None);
        };
        let held = Held {
            hold_id: &self.hold_id,
            recipient: &self.recipient,
            sender: &self.sender,
            sealed_blake3: &self.sealed_blake3,
        };
        let Ok(outcome) = Outcome::read(result, &held) else {
            return Ok(None);
        };
        let _peers = self.state.alone()?;
        let mut shelf = self.state.shelf()?;
        let ours = |p: &Placed| p.upload.as_ref().is_some_and(|u| u.file == self.file);
        if let Some(at) = shelf.placed.iter().position(ours) {
            shelf.remove(at, false);
        }
        // Also of one that was dropped or stopped, or whose time ended meanwhile.
        shelf
            .ended
            .retain(|e| e.sender != self.sender || e.hold_id != self.hold_id);
        shelf.ended.push(Ended {
            sender: self.sender.clone(),
            hold_id: self.hold_id.clone(),
            expires_at_ms: self.expires_at_ms,
            stopped: false,
            result: Some(result.clone()),
        });
        self.state.save_shelf(&mut shelf)?;
        Ok(Some(outcome))
    }
}
