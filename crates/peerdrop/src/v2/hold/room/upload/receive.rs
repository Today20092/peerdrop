//! Reuse §7.2 with a private destination. The ordinary delivery journal is
//! transient here. Only the placement can attest to storage after restart.
use super::*;
use crate::control::{Cancel, Events};
use crate::delivery::{Intent, Key, Side};
use crate::receive::{Destination, ItemWriter};
use crate::send::SourceReader;
use crate::serve::Host;
use crate::state::Memory;
use crate::v2::route::{CONTROL_PATH, reached};
use crate::v2::{Offer, persistent::Hub, receive, serve::Handled, session::Control};
use crate::wire::{DeclineReason, FailReason, Item, ItemResult, Status};
use bytes::Bytes;
use n0_future::boxed::BoxFuture;

impl Stage {
    async fn on_disk(
        self: &Arc<Self>,
        f: impl FnOnce(&Stage) -> Result<()> + Send + 'static,
    ) -> std::result::Result<(), FailReason> {
        let stage = self.clone();
        tokio::task::spawn_blocking(move || f(&stage))
            .await
            .map_err(|_| FailReason::NotSaved)?
            .map_err(|_| FailReason::NotSaved)
    }
}

/// Whether `offer` is the one file that the sender reserved room for.
pub(super) fn is_reserved(offer: &Offer, reservation: &HoldMessage) -> bool {
    offer.valid()
        && offer.hold_id == reservation.hold_id
        && offer.delivery_id == reservation.upload_id
        && matches!(&offer.items[..], [item] if item.size == reservation.sealed_bytes)
}

impl Hub {
    pub(in crate::v2) async fn receive_upload(
        &self,
        control: &mut Control,
        host: &dyn Host,
        offer: &Offer,
        reservation: &HoldMessage,
    ) -> std::result::Result<Handled, Error> {
        let peer = self.negotiated.peer().to_string();
        let [item] = offer.items.as_slice() else {
            return Err(Error::Unexpected);
        };
        if !is_reserved(offer, reservation) {
            return Ok(Handled::Declined(DeclineReason::Unauthorized));
        }
        // As for any offer, and before anything is on disk (§4.5, §5.2).
        if offer.over_a_cap(self.negotiated.limits()) {
            return Ok(Handled::Declined(DeclineReason::TooLarge));
        }
        let routes = self.negotiated.routes();
        let payload_on = |path| routes.payload_on(path);
        if !reached(&self.conn, &self.ours, CONTROL_PATH, payload_on).await {
            return Ok(Handled::Declined(DeclineReason::RoutePolicy));
        }
        let (state, asked, me, from, free) = (
            host.state().clone(),
            reservation.clone(),
            self.me.clone(),
            peer.clone(),
            host.hold_free(),
        );
        let stage = match tokio::task::spawn_blocking(move || {
            state.stage_upload(&asked, &me, &from, free, crate::now_ms)
        })
        .await
        .map_err(|_| Error::Cancelled)?
        {
            Ok(stage) => Arc::new(stage),
            Err(Error::Declined(reason)) => return Ok(Handled::Declined(reason)),
            Err(error) => return Err(error),
        };
        let items = [Item::from(item)];
        let limits = self.negotiated.limits();
        let key = Key::new(Side::Receiver, &peer, offer.delivery());
        let mut journal = Arc::new(State::new(Memory::default())).journal(
            &key,
            &peer,
            offer.delivery(),
            &items,
            None,
        )?;
        let mut streams = self.streams(&offer.transfer_id);
        let outcome = {
            let work = receive::Run {
                conn: &self.conn,
                negotiated: &self.negotiated,
                ours: &self.ours,
                control,
                streams: &mut streams,
                offer,
                limits: *limits,
                take: &items,
                prove: &[],
                destination: Some(&stage),
                journal: &mut journal,
                resume: true,
                local: false,
                cancel: Cancel::never(),
                events: Events::default(),
            }
            .go();
            tokio::pin!(work);
            let mut tick = n0_future::time::interval(std::time::Duration::from_secs(1));
            loop {
                tokio::select! {
                    outcome=&mut work=>break outcome,
                    _=tick.tick()=>{
                        stage.on_disk(|s|s.sync(crate::now_ms(),false,None)).await.map_err(|_|Error::Cancelled)?;
                    }
                }
            }
        };
        stage
            .on_disk(|s| s.sync(crate::now_ms(), true, None))
            .await
            .map_err(|_| Error::Cancelled)?;
        drop(stage);
        if let Some(error) = outcome.lost {
            return Err(error);
        }
        let result = outcome
            .results
            .into_values()
            .next()
            .unwrap_or_else(|| ItemResult::failed("0", FailReason::NotReceived));
        let saved = result.arrived();
        receive::tell(&self.conn, control, offer, limits, &[result]).await?;
        Ok(if saved {
            Handled::Over
        } else {
            Handled::Refused
        })
    }
}

impl Destination for Arc<Stage> {
    fn prepare(&self, _: &[Item]) -> BoxFuture<std::result::Result<(), DeclineReason>> {
        Box::pin(async { Ok(()) })
    }
    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        let path = self.path();
        Box::pin(async move {
            let file = tokio::fs::File::open(path.ok()?).await.ok()?;
            let len = file.metadata().await.ok()?.len();
            Some((len, Box::pin(file) as SourceReader))
        })
    }
    fn open(
        &self,
        _: &Item,
        offset: u64,
    ) -> BoxFuture<std::result::Result<Box<dyn ItemWriter>, FailReason>> {
        let stage = self.clone();
        Box::pin(async move {
            stage
                .on_disk(move |s| s.start(offset, crate::now_ms()))
                .await?;
            Ok(Box::new(stage) as Box<dyn ItemWriter>)
        })
    }
    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.link(item)
    }
    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        self.link(item)
    }
    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

impl ItemWriter for Arc<Stage> {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<std::result::Result<(), FailReason>> {
        let stage = self.clone();
        Box::pin(async move {
            let mut left = bytes.len();
            while left > 0 {
                let now = Instant::now();
                let (n, turn) = {
                    let uploads = lock(&stage.state.uploads);
                    let rates = uploads
                        .total
                        .iter()
                        .chain(uploads.rates.get(&stage.placement));
                    let n = rates
                        .clone()
                        .fold(left, |n, rate| n.min((rate.rate() / 4) as usize));
                    let turn = rates.map(|rate| rate.turn(n, now)).max().unwrap_or(now);
                    (n, turn)
                };
                if turn > now {
                    n0_future::time::sleep_until(turn).await;
                }
                left -= n;
            }
            stage
                .on_disk(move |s| s.append(&bytes, crate::now_ms()))
                .await
        })
    }
    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        Box::pin(async move {
            match intent.digest() {
                Some(digest)
                    if self
                        .on_disk(move |s| s.sync(crate::now_ms(), true, Some(digest)))
                        .await
                        .is_ok() =>
                {
                    ItemResult::new("0", Status::Saved)
                }
                _ => ItemResult::failed("0", FailReason::NotSaved),
            }
        })
    }
    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move {
            let _ = self.on_disk(|s| s.sync(crate::now_ms(), true, None)).await;
        })
    }
    fn discard(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move {
            let _ = self
                .on_disk(|s| {
                    let now = crate::now_ms();
                    s.sync(now, true, None)?;
                    s.start(0, now)
                })
                .await;
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::v2::{Message, Offer, capability};

    #[test]
    fn marked_upload_needs_negotiation_and_exactly_one_opaque_file() {
        let offer: Offer = serde_json::from_str(
            r#"{
            "transfer_id":"test","delivery_id":"up","x-peerdrop-hold":"held",
            "items":[{"id":"0","kind":"file","path":"0","size":16}]
        }"#,
        )
        .unwrap();
        assert!(offer.valid());
        assert!(
            Message::Offer(offer.clone())
                .needs()
                .contains(&capability::X_PEERDROP_HOLD)
        );
        let mut invalid = offer.clone();
        invalid.items.push(offer.items[0].clone());
        assert!(!invalid.valid());
        let mut invalid = offer.clone();
        invalid.delivery_id = None;
        assert!(!invalid.valid());
        let mut invalid = offer.clone();
        invalid.items[0].mime = Some("text/plain".into());
        assert!(!invalid.valid());
        let mut invalid = offer;
        invalid.items[0].path = "inbox".into();
        assert!(!invalid.valid());
    }
}
