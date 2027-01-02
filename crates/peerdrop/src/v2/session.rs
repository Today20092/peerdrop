//! Control streams (§4.2): stream 0, and that of each operation of a persistent
//! session.

use std::time::Duration;

use crate::connection::{RecvStream, SendStream};

use crate::connection::Connection;
use n0_future::time::Instant;

use super::progress::Board;
use super::{Close, FrameLimits, Frames, GREETING, Message, Negotiated, capability};
use crate::control::{Error, REPLY_TIMEOUT, Stop};
use crate::wire::WireError;

/// One end of a control stream.
pub(crate) struct Control {
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
    limits: FrameLimits,
    /// Once both `hello`s are over.
    negotiated: Option<Negotiated>,
    /// A frame is on its way out, so no word fits behind it.
    writing: bool,
    /// The other peer finished its side, between two frames.
    finished: bool,
}

impl Control {
    pub(crate) async fn open(conn: &Connection) -> Result<Self, Error> {
        let (send, recv) = conn.open_bi().await.map_err(Error::connection)?;
        Ok(Self::new(send, recv))
    }

    pub(crate) async fn accept(conn: &Connection) -> Result<Self, Error> {
        let (send, recv) = conn.accept_bi().await.map_err(Error::connection)?;
        Ok(Self::new(send, recv))
    }

    pub(super) fn new(send: SendStream, recv: RecvStream) -> Self {
        Self {
            send,
            recv,
            frames: Frames::default(),
            limits: GREETING,
            negotiated: None,
            writing: false,
            finished: false,
        }
    }

    /// The number that a proof covers (§2.1).
    pub(crate) fn number(&self) -> u64 {
        self.send.id()
    }

    /// The `hello`s are over: their limits count from here on.
    pub(crate) fn greeted(&mut self, negotiated: &Negotiated) {
        self.limits = FrameLimits::of(negotiated.limits());
        self.negotiated = Some(negotiated.clone());
    }

    /// Whether both peers have `capability` (§4.3).
    pub(crate) fn has(&self, capability: &str) -> bool {
        let negotiated = self.negotiated.as_ref();
        negotiated.is_some_and(|negotiated| negotiated.has(capability))
    }

    /// Says a wish to stop, in as many messages as it takes.
    pub(crate) async fn say_stop(&mut self, transfer_id: &str, stop: &Stop) -> Result<(), Error> {
        for message in stop.messages(transfer_id, self.limits) {
            self.say(&message).await?;
        }
        Ok(())
    }

    /// Says what is new on `board`, if it is time. A peer that no longer reads
    /// gives an [`Error::Timeout`]: advice must not hold up the deadlines.
    pub(crate) async fn advise(&mut self, board: &Board) -> Result<(), Error> {
        let Some(progress) = board.next() else {
            return Ok(());
        };
        n0_future::time::timeout(REPLY_TIMEOUT, self.say(&progress))
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// Whether a frame is on its way out, which no word fits behind.
    pub(crate) fn writing(&self) -> bool {
        self.writing
    }

    pub(crate) async fn say(&mut self, message: &Message) -> Result<(), Error> {
        let frame = message.frame(self.limits)?;
        self.write_frame(&frame).await
    }

    /// A single offer already encoded against the negotiated limits.
    pub(super) async fn say_offer(&mut self, frame: &[u8]) -> Result<(), Error> {
        let len = frame.len().saturating_sub(4);
        if len > self.limits.list {
            return Err(crate::wire::WireError::TooLong(len).into());
        }
        self.write_frame(frame).await
    }

    async fn write_frame(&mut self, frame: &[u8]) -> Result<(), Error> {
        if self.writing {
            // Behind half a frame any other one is garbage.
            return Err(Error::Timeout);
        }
        self.writing = true;
        let said = self.send.write_all(frame).await;
        self.writing = false;
        said.map_err(Error::connection)
    }

    /// The next message, where an `offer`, `accept` or `complete` may come.
    /// Safe to drop and call again: what was read stays.
    pub(crate) async fn hear(&mut self) -> Result<Message, Error> {
        self.hear_within(self.limits).await
    }

    /// The next message, where none with a list may come (§3.1).
    pub(crate) async fn hear_short(&mut self) -> Result<Message, Error> {
        self.hear_within(self.limits.without_lists()).await
    }

    /// Splits this control stream into borrowed send and receive halves so
    /// pipelined offer pages can be written while acknowledgements are read
    /// concurrently (§6.5).
    pub(super) fn split_mut(&mut self) -> (ControlWriter<'_>, ControlReader<'_>) {
        (
            ControlWriter {
                send: &mut self.send,
                limits: self.limits,
                writing: &mut self.writing,
            },
            ControlReader {
                recv: &mut self.recv,
                frames: &mut self.frames,
                limits: self.limits,
                negotiated: &self.negotiated,
                finished: &mut self.finished,
            },
        )
    }

    async fn hear_within(&mut self, limits: FrameLimits) -> Result<Message, Error> {
        hear_from(
            &mut self.recv,
            &mut self.frames,
            self.negotiated.as_ref(),
            &mut self.finished,
            limits,
        )
        .await
    }

    /// [`hear`](Self::hear), where no person is asked (§3.4).
    pub(crate) async fn reply(&mut self) -> Result<Message, Error> {
        n0_future::time::timeout(REPLY_TIMEOUT, self.hear())
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// [`hear_short`](Self::hear_short), where no person is asked (§3.4).
    pub(super) async fn reply_short(&mut self) -> Result<Message, Error> {
        n0_future::time::timeout(REPLY_TIMEOUT, self.hear_short())
            .await
            .map_err(|_| Error::Timeout)?
    }

    /// [`reply`](Self::reply), or `None` once the other peer finished its side
    /// without a word.
    pub(super) async fn reply_or_end(&mut self) -> Result<Option<Message>, Error> {
        match self.reply().await {
            Err(Error::Connection(_)) if self.finished => Ok(None),
            heard => heard.map(Some),
        }
    }

    /// No more messages from this end.
    pub(crate) fn finish(&mut self) {
        // Half a frame would be malformed.
        let _ = match self.writing {
            true => self.send.reset(Close::Done.into()),
            false => self.send.finish(),
        };
    }

    /// Ends only this stream, whose messages broke the protocol (§3.3).
    pub(super) fn refuse(&mut self) {
        let _ = self.send.reset(Close::ProtocolError.into());
        let _ = self.recv.stop(Close::ProtocolError.into());
    }

    /// Waits until the other peer finished its side, and drops what it still
    /// says.
    pub(super) async fn drained(&mut self) {
        while let Ok(Some(_)) = self.recv.read_chunk(64 * 1024).await {}
    }

    /// Waits until the other peer finishes its side, and it may say nothing
    /// before. Safe to drop and call again.
    pub(super) async fn ended(&mut self) -> Result<(), Error> {
        let heard = self.recv.read_chunk(1).await;
        match heard.map_err(Error::connection)? {
            None if self.frames.is_empty() => Ok(()),
            _ => Err(Error::Unexpected),
        }
    }
}

pub(super) struct ControlWriter<'a> {
    send: &'a mut SendStream,
    limits: FrameLimits,
    writing: &'a mut bool,
}

impl ControlWriter<'_> {
    pub(super) fn check_offer(&self, frame: &[u8]) -> Result<(), Error> {
        let len = frame.len().saturating_sub(4);
        if len > self.limits.list {
            return Err(crate::wire::WireError::TooLong(len).into());
        }
        Ok(())
    }

    pub(super) fn set_writing(&mut self, writing: bool) {
        *self.writing = writing;
    }

    /// Writes some bytes of an already-checked offer frame. Cancel-safe: the
    /// caller advances its offset only by the returned count.
    pub(super) async fn write_some(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        let written = self.send.write(bytes).await.map_err(Error::connection)?;
        if written == 0 {
            return Err(Error::Connection("control stream closed".into()));
        }
        Ok(written)
    }
}

pub(super) struct ControlReader<'a> {
    recv: &'a mut RecvStream,
    frames: &'a mut Frames,
    limits: FrameLimits,
    negotiated: &'a Option<Negotiated>,
    finished: &'a mut bool,
}

impl ControlReader<'_> {
    pub(super) async fn hear_short(&mut self) -> Result<Message, Error> {
        hear_from(
            self.recv,
            self.frames,
            self.negotiated.as_ref(),
            self.finished,
            self.limits.without_lists(),
        )
        .await
    }
}

async fn hear_from(
    recv: &mut RecvStream,
    frames: &mut Frames,
    negotiated: Option<&Negotiated>,
    finished: &mut bool,
    limits: FrameLimits,
) -> Result<Message, Error> {
    loop {
        if let Some(message) = frames.next(limits)? {
            let most = negotiated.map(|n| {
                let limits = n.limits();
                let whole = match &message {
                    Message::Offer(offer) => offer.page_index.is_none(),
                    Message::DeliveryStatus(status) => status.paging() == Ok(None),
                    _ => false,
                };
                if whole && n.has(capability::PAGED_MANIFEST) {
                    limits.max_items_per_page.min(limits.max_total_items)
                } else {
                    limits.max_items_per_page
                }
            });
            let too_many = most.is_some_and(|most| message.listed() as u64 > most);
            // Never read as if it were not there (§4.3).
            let has = |needed: &&str| negotiated.is_some_and(|n| n.has(needed));
            if too_many || !message.needs().iter().all(has) {
                return Err(WireError::Malformed.into());
            }
            return Ok(message);
        }
        // A long frame is read in bounded chunks.
        let chunk = recv.read_chunk(64 * 1024).await;
        match chunk.map_err(Error::connection)? {
            Some(bytes) => frames.push(&bytes),
            None if frames.is_empty() => {
                *finished = true;
                return Err(Error::Connection("the other peer hung up".into()));
            }
            None => return Err(WireError::Malformed.into()),
        }
    }
}

/// Runs `work`, and meanwhile refuses every further control stream (§4.2,
/// rule 4).
pub(crate) async fn alone<T>(conn: &Connection, work: impl Future<Output = T>) -> T {
    let refuse = async {
        while let Ok((send, recv)) = conn.accept_bi().await {
            Control::new(send, recv).refuse();
        }
        std::future::pending().await
    };
    tokio::select! {
        biased;
        done = work => done,
        never = refuse => never,
    }
}

/// Whether the other peer broke the protocol, which ends the connection with
/// code 1 and without an answer (§3.3).
pub(crate) fn broken(error: &Error) -> bool {
    matches!(error, Error::Unexpected | Error::Protocol(_))
}

/// The two clocks of a receiver that waits for data, which one does not reset
/// for the other (§3.4): some sign of life within `patience`, and a change in
/// some item within 10 min, whatever `progress` says.
pub(crate) struct Stall {
    quiet: Quiet,
    unchanged: Quiet,
}

impl Stall {
    pub(crate) fn new() -> Self {
        Self {
            quiet: Quiet::new(),
            unchanged: Quiet::new(),
        }
    }

    /// Whether to stop waiting. `items` counts the changes in items, `life`
    /// every other sign, such as `progress`.
    pub(crate) fn over(&mut self, items: u64, life: u64, patience: Duration) -> bool {
        let unchanged = self.unchanged.at(items) >= super::frame::NO_CHANGE;
        let quiet = self.quiet.at(items.wrapping_add(life)) >= patience;
        unchanged || quiet
    }
}

/// How long a count has stood still.
pub(crate) struct Quiet {
    count: u64,
    since: Instant,
}

impl Quiet {
    /// How often to look.
    pub(crate) const STEP: Duration = Duration::from_millis(250);

    pub(crate) fn new() -> Self {
        Self {
            count: 0,
            since: Instant::now(),
        }
    }

    pub(crate) fn at(&mut self, count: u64) -> Duration {
        if count != self.count {
            self.count = count;
            self.since = Instant::now();
        }
        self.since.elapsed()
    }
}

#[cfg(test)]
mod stall_tests {
    use super::*;

    /// `progress` every 30 s keeps no item alive for longer than 10 min (#61).
    #[tokio::test(start_paused = true)]
    async fn progress_alone_does_not_keep_an_item_waiting() {
        let (mut stall, patience) = (Stall::new(), Duration::from_secs(60));
        let mut life = 0;
        for half_minutes in 1..=19 {
            tokio::time::advance(Duration::from_secs(30)).await;
            life += 1;
            assert!(!stall.over(0, life, patience), "{half_minutes}");
        }
        tokio::time::advance(Duration::from_secs(30)).await;
        assert!(stall.over(0, life + 1, patience), "10 min without a change");
    }

    /// An item that moves now and then waits as long as it moves, and the
    /// other clock still ends a silence.
    #[tokio::test(start_paused = true)]
    async fn an_item_that_moves_keeps_waiting() {
        let (mut stall, patience) = (Stall::new(), Duration::from_secs(60));
        for minute in 1..=30 {
            tokio::time::advance(Duration::from_secs(59)).await;
            assert!(!stall.over(minute, 0, patience), "{minute}");
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(stall.over(30, 0, patience), "a minute of silence");
    }
}
