//! The streams of a session over one ordered, encrypted channel
//! (`docs/protocol/extensions/lan-bindings.md` §3). TCP with TLS is one.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use iroh::EndpointId;
use iroh::endpoint::{
    ApplicationClose, ClosedStream, ConnectionError, ReadError, VarInt, WriteError,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::state::lock;

const DATA: u8 = 0;
const FIN: u8 = 1;
const RESET: u8 = 2;
const STOP: u8 = 3;
const CREDIT: u8 = 4;
const STREAMS: u8 = 5;
const CLOSE: u8 = 6;
const PING: u8 = 7;

/// A header: the kind, the stream and the length of the body.
const HEAD: usize = 7;
/// Data in one frame.
const MOST: usize = 16_384;
/// Bytes that may be on their way at first, of one stream and of all together.
const WINDOW: u64 = 1 << 20;
const WHOLE: u64 = 1 << 24;
/// Streams of a kind that a side may open at first.
const OPEN: u32 = 32;
/// The number that stands for all streams together.
const ALL: u32 = u32::MAX;
/// Bytes of one stream that wait here before a writer has to.
const BUFFER: usize = 1 << 18;
/// What goes to the channel in one piece. A cancel waits for no more than this.
const PIECE: usize = 1 << 16;
/// Short frames that wait to leave. A peer that reads never lets so many gather.
const WORDS: usize = 1024;
/// Without a word for so long this side says `PING`, or gives up.
const QUIET: Duration = Duration::from_secs(10);
const SILENT: Duration = Duration::from_secs(30);
/// How long the end of a connection may take.
const LAST: Duration = Duration::from_secs(5);
const DONE: u32 = 0;
const PROTOCOL_ERROR: u32 = 1;

/// The other peer broke the rules of this layer.
#[derive(Debug)]
struct Broken;

/// A frame other than `DATA`.
#[derive(Debug)]
struct Word(u8, u32, Option<u32>);

impl Word {
    fn write(&self, out: &mut Vec<u8>) {
        let body = self.2.map(u32::to_be_bytes);
        head(out, self.0, self.1, body.map_or(0, |body| body.len()));
        out.extend_from_slice(body.as_ref().map_or(&[], |body| body));
    }
}

fn head(out: &mut Vec<u8>, kind: u8, stream: u32, len: usize) {
    out.push(kind);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(&(len as u16).to_be_bytes());
}

/// One stream, until both directions are over and nobody here holds it.
#[derive(Debug, Default)]
struct Stream {
    // What this side sends.
    out: VecDeque<Bytes>,
    waiting: usize,
    may_send: u64,
    ending: bool,
    /// `FIN` or `RESET` left.
    sent: bool,
    stopped: Option<u32>,
    writer: Option<Waker>,
    // What the other one sends.
    got: BytesMut,
    may_take: u64,
    eaten: u64,
    /// `FIN` or `RESET` came.
    received: bool,
    reset: Option<u32>,
    stopping: bool,
    reader: Option<Waker>,
    /// The halves that somebody here holds, or will.
    held: u8,
    /// Not while one of the other side waits for this one to take it.
    accepted: bool,
    /// Its place went back to the other side.
    freed: bool,
}

impl Stream {
    fn new(sends: bool, receives: bool, accepted: bool) -> Self {
        Self {
            may_send: WINDOW,
            sent: !sends,
            may_take: WINDOW,
            received: !receives,
            held: u8::from(sends) + u8::from(receives),
            accepted,
            ..Self::default()
        }
    }

    fn wake(&mut self) {
        let wakers = [self.writer.take(), self.reader.take()];
        wakers.into_iter().flatten().for_each(Waker::wake);
    }
}

/// The streams of one kind: those that carry both ways, or one way.
#[derive(Debug)]
struct Kind {
    /// Those this side opened, and how many it may.
    opened: u32,
    may_open: u32,
    /// Those the other side opened, and how many of them are over.
    theirs: u32,
    over: u32,
    /// How many of its may be open at once, and what it was told so far.
    room: u32,
    told: u32,
    new: VecDeque<u32>,
}

#[derive(Debug)]
struct State {
    /// The last bit of the streams that this side opens.
    ours: u32,
    streams: HashMap<u32, Stream>,
    kinds: [Kind; 2],
    may_send: u64,
    may_take: u64,
    eaten: u64,
    window: u64,
    /// Streams that may still send, in turn.
    turns: VecDeque<u32>,
    words: VecDeque<Word>,
    ended: Option<ConnectionError>,
    /// The code of this side's `CLOSE`.
    closing: Option<u32>,
    /// When each side last said something.
    heard: Instant,
    said: Instant,
}

/// Every code of the protocol fits into a frame.
fn small(code: VarInt) -> u32 {
    u32::try_from(code.into_inner()).unwrap_or(PROTOCOL_ERROR)
}

fn way(id: u32) -> usize {
    (id >> 1 & 1) as usize
}

impl State {
    fn new(initiator: bool) -> Self {
        let kind = || Kind {
            opened: 0,
            may_open: OPEN,
            theirs: 0,
            over: 0,
            room: OPEN,
            told: OPEN,
            new: VecDeque::new(),
        };
        Self {
            ours: u32::from(!initiator),
            streams: HashMap::new(),
            kinds: [kind(), kind()],
            may_send: WHOLE,
            may_take: WHOLE,
            eaten: 0,
            window: WHOLE,
            turns: VecDeque::new(),
            words: VecDeque::new(),
            ended: None,
            closing: None,
            heard: Instant::now(),
            said: Instant::now(),
        }
    }

    fn end(&mut self, why: ConnectionError) {
        if self.ended.is_none() {
            self.ended = Some(why);
            self.streams.values_mut().for_each(Stream::wake);
        }
    }

    /// Whoever holds the connection learns that this side ended it.
    fn close(&mut self, code: u32) {
        if self.ended.is_none() {
            self.closing = Some(code);
            self.end(ConnectionError::LocallyClosed);
        }
    }

    /// Lets the other side send as much again, half a window at a time.
    fn ate(&mut self, id: u32, count: usize) {
        self.eaten += count as u64;
        if self.eaten >= WHOLE / 2 {
            self.may_take += self.eaten;
            self.words
                .push_back(Word(CREDIT, ALL, Some(self.eaten as u32)));
            self.eaten = 0;
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        stream.eaten += count as u64;
        if stream.eaten >= WINDOW / 2 && !stream.received && !stream.stopping {
            stream.may_take += stream.eaten;
            self.words
                .push_back(Word(CREDIT, id, Some(stream.eaten as u32)));
            stream.eaten = 0;
        }
    }

    /// Forgets what nobody will read.
    fn drop_got(&mut self, id: u32) {
        if let Some(stream) = self.streams.get_mut(&id) {
            let count = std::mem::take(&mut stream.got).len();
            self.ate(id, count);
        }
    }

    /// Ends what this side sends, at once.
    fn cut(&mut self, id: u32, code: u32) -> Result<(), ClosedStream> {
        let stream = self.streams.get_mut(&id).filter(|stream| !stream.sent);
        let stream = stream.ok_or_else(ClosedStream::default)?;
        stream.out.clear();
        (stream.waiting, stream.sent) = (0, true);
        stream.wake();
        self.words.push_back(Word(RESET, id, Some(code)));
        self.settle(id);
        Ok(())
    }

    fn stop(&mut self, id: u32, code: u32) -> Result<(), ClosedStream> {
        let stream = self.streams.get_mut(&id).filter(|stream| !stream.stopping);
        let stream = stream.ok_or_else(ClosedStream::default)?;
        stream.stopping = true;
        if !stream.received {
            self.words.push_back(Word(STOP, id, Some(code)));
        }
        self.drop_got(id);
        self.settle(id);
        Ok(())
    }

    /// Gives the place of a stream back once it is over, and forgets the stream
    /// once nobody holds it either.
    fn settle(&mut self, id: u32) {
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        // One that nobody took yet still waits in memory, so it keeps its place.
        if !(stream.sent && stream.received && stream.got.is_empty() && stream.accepted) {
            return;
        }
        let free = !std::mem::replace(&mut stream.freed, true) && id & 1 != self.ours;
        if stream.held == 0 {
            self.streams.remove(&id);
        }
        if free {
            self.kinds[way(id)].over += 1;
            self.tell(way(id), false);
        }
    }

    /// How many streams the other side may open, counted from the first.
    fn tell(&mut self, way: usize, at_once: bool) {
        let kind = &mut self.kinds[way];
        let most = kind.over.saturating_add(kind.room);
        let more = most.saturating_sub(kind.told);
        if more > 0 && (at_once || more >= kind.room / 2) {
            kind.told = most;
            self.words
                .push_back(Word(STREAMS, (way as u32) << 1, Some(most)));
        }
    }

    /// Takes the whole frames off the front of `came`.
    fn take_all(&mut self, came: &mut BytesMut) -> Result<(), Broken> {
        while self.ended.is_none()
            && let Some((head, body)) = came.split_first_chunk::<HEAD>()
        {
            let [kind, a, b, c, d, e, f] = *head;
            let (id, len) = (
                u32::from_be_bytes([a, b, c, d]),
                usize::from(u16::from_be_bytes([e, f])),
            );
            let fits = match kind {
                DATA => (1..=MOST).contains(&len),
                FIN | PING => len == 0,
                _ => len == 4,
            };
            if kind > PING || !fits || (matches!(kind, CLOSE | PING) && id != 0) {
                return Err(Broken);
            }
            let Some(body) = body.get(..len) else {
                return Ok(());
            };
            match (kind, body) {
                (DATA, body) => self.take_data(id, body)?,
                (kind, &[a, b, c, d]) => self.take(kind, id, u32::from_be_bytes([a, b, c, d]))?,
                (kind, _) => self.take(kind, id, 0)?,
            }
            came.advance(HEAD + len);
            if self.words.len() > WORDS {
                return Err(Broken); // it asks and does not read
            }
        }
        Ok(())
    }

    fn take_data(&mut self, id: u32, body: &[u8]) -> Result<(), Broken> {
        let len = body.len() as u64;
        self.may_take = self.may_take.checked_sub(len).ok_or(Broken)?;
        let stream = self.named(DATA, id)?.ok_or(Broken)?;
        if stream.received {
            return Err(Broken);
        }
        stream.may_take = stream.may_take.checked_sub(len).ok_or(Broken)?;
        if stream.stopping {
            self.ate(id, body.len());
        } else {
            stream.got.extend_from_slice(body);
            stream.wake();
        }
        Ok(())
    }

    fn take(&mut self, kind: u8, id: u32, value: u32) -> Result<(), Broken> {
        match kind {
            PING => return Ok(()),
            CLOSE => {
                self.end(ConnectionError::ApplicationClosed(ApplicationClose {
                    error_code: value.into(),
                    reason: Bytes::new(),
                }));
                return Ok(());
            }
            CREDIT if id == ALL => {
                self.may_send = self.may_send.saturating_add(value.into());
                return Ok(());
            }
            STREAMS if matches!(id, 0 | 2) => {
                let most = &mut self.kinds[way(id)].may_open;
                *most = value.max(*most);
                return Ok(());
            }
            STREAMS => return Err(Broken),
            _ => {}
        }
        let ends = matches!(kind, FIN | RESET);
        let Some(stream) = self.named(kind, id)? else {
            // What crossed the end of a stream counts for nothing.
            return if ends { Err(Broken) } else { Ok(()) };
        };
        if ends {
            if std::mem::replace(&mut stream.received, true) {
                return Err(Broken);
            }
            stream.wake();
            if kind == RESET {
                stream.reset = Some(value);
                self.drop_got(id);
            }
            self.settle(id);
        } else if !stream.sent {
            if kind == CREDIT {
                stream.may_send = stream.may_send.saturating_add(value.into());
            } else {
                stream.stopped = Some(value);
                let _ = self.cut(id, value);
            }
        }
        Ok(())
    }

    /// The stream that a frame is about, which may open it. `None` if it is over.
    fn named(&mut self, kind: u8, id: u32) -> Result<Option<&mut Stream>, Broken> {
        let (index, own, one_way) = (id >> 2, id & 1 == self.ours, id & 2 != 0);
        // Who only sends on a stream gets no data there, nor may the other one
        // stop it or give it room.
        if one_way && own == matches!(kind, DATA | FIN | RESET) {
            return Err(Broken);
        }
        let known = &mut self.kinds[way(id)];
        if own && index >= known.opened || !own && index >= known.told {
            return Err(Broken);
        }
        if !own {
            // It also opened those before this one.
            for new in known.theirs..=index {
                let new = new << 2 | id & 3;
                self.streams.insert(new, Stream::new(!one_way, true, false));
                known.new.push_back(new);
                if !one_way {
                    self.turns.push_back(new);
                }
            }
            known.theirs = known.theirs.max(index + 1);
        }
        Ok(self.streams.get_mut(&id))
    }

    /// What to say next: first the short words, then a piece of each stream in
    /// turn.
    fn fill(&mut self, out: &mut Vec<u8>) {
        while out.len() < PIECE {
            if let Some(word) = self.words.pop_front() {
                word.write(out);
            } else if !self.piece(out) {
                break;
            }
        }
    }

    fn piece(&mut self, out: &mut Vec<u8>) -> bool {
        for _ in 0..self.turns.len() {
            let Some(id) = self.turns.pop_front() else {
                break;
            };
            let Some(stream) = self.streams.get_mut(&id).filter(|stream| !stream.sent) else {
                continue;
            };
            self.turns.push_back(id);
            let room = stream.may_send.min(self.may_send).min(MOST as u64) as usize;
            if let Some(next) = stream.out.front_mut() {
                if room == 0 {
                    continue;
                }
                let part = next.split_to(room.min(next.len()));
                if next.is_empty() {
                    stream.out.pop_front();
                }
                head(out, DATA, id, part.len());
                out.extend_from_slice(&part);
                stream.waiting -= part.len();
                stream.may_send -= part.len() as u64;
                self.may_send -= part.len() as u64;
                if stream.waiting <= BUFFER / 2
                    && let Some(writer) = stream.writer.take()
                {
                    writer.wake();
                }
                return true;
            }
            if stream.ending {
                stream.sent = true;
                Word(FIN, id, None).write(out);
                self.settle(id);
                return true;
            }
        }
        false
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    /// There may be something to say.
    speak: Notify,
    /// A stream came, there is room for one more, or the connection ended.
    moved: Notify,
}

impl Shared {
    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let done = change(&mut lock(&self.state));
        self.speak.notify_one();
        self.moved.notify_waiters();
        done
    }

    /// Waits until `ready` finds what it looks for.
    async fn until<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> T {
        loop {
            let moved = self.moved.notified();
            if let Some(found) = ready(&mut lock(&self.state)) {
                return found;
            }
            moved.await;
        }
    }
}

/// Ends the connection once nobody holds it or a stream of it, as noq does.
#[derive(Debug)]
struct Handle {
    shared: Arc<Shared>,
    peer: EndpointId,
    remote: SocketAddr,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.change(|state| state.close(DONE));
    }
}

/// A connection, with the calls of noq's that a session uses.
#[derive(Debug, Clone)]
pub(crate) struct Mux(Arc<Handle>);

#[derive(Debug, Clone)]
pub(crate) struct WeakMux(Weak<Handle>);

impl WeakMux {
    pub(crate) fn upgrade(&self) -> Option<Mux> {
        self.0.upgrade().map(Mux)
    }
}

impl Mux {
    /// The connection, and the work that carries it. That is over once the
    /// channel is closed.
    pub(crate) fn new<C: AsyncRead + AsyncWrite>(
        channel: C,
        initiator: bool,
        peer: EndpointId,
        remote: SocketAddr,
    ) -> (Self, impl Future<Output = ()> + use<C>) {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::new(initiator)),
            speak: Notify::new(),
            moved: Notify::new(),
        });
        let work = carry(channel, shared.clone());
        let handle = Handle {
            shared,
            peer,
            remote,
        };
        (Self(Arc::new(handle)), work)
    }

    pub(crate) fn peer(&self) -> EndpointId {
        self.0.peer
    }

    pub(crate) fn remote(&self) -> SocketAddr {
        self.0.remote
    }

    pub(crate) fn stable_id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    pub(crate) fn weak(&self) -> WeakMux {
        WeakMux(Arc::downgrade(&self.0))
    }

    pub(crate) fn close_reason(&self) -> Option<ConnectionError> {
        lock(&self.0.shared.state).ended.clone()
    }

    /// The reason stays here: a frame has no room for it.
    pub(crate) fn close(&self, code: VarInt, _reason: &[u8]) {
        self.0.shared.change(|state| state.close(small(code)));
    }

    /// Resolves at the end, and does not keep the connection open.
    pub(crate) fn closed(&self) -> impl Future<Output = ConnectionError> + Send + use<> {
        let shared = self.0.shared.clone();
        async move { shared.until(|state| state.ended.clone()).await }
    }

    /// More room for all streams together. It never shrinks.
    pub(crate) fn set_receive_window(&self, window: VarInt) {
        self.0.shared.change(|state| {
            let window = window.into_inner().min(u32::MAX.into());
            let more = window.saturating_sub(state.window);
            if more > 0 {
                state.window = window;
                state.may_take += more;
                state.words.push_back(Word(CREDIT, ALL, Some(more as u32)));
            }
        });
    }

    pub(crate) fn set_max_concurrent_uni_streams(&self, most: VarInt) {
        self.0.shared.change(|state| {
            state.kinds[1].room = u32::try_from(most.into_inner()).unwrap_or(OPEN);
            state.tell(1, true);
        });
    }

    async fn open(&self, way: usize) -> Result<u32, ConnectionError> {
        let opened = self.0.shared.until(|state| {
            if let Some(why) = &state.ended {
                return Some(Err(why.clone()));
            }
            let kind = &mut state.kinds[way];
            if kind.opened >= kind.may_open {
                return None;
            }
            let id = kind.opened << 2 | (way as u32) << 1 | state.ours;
            kind.opened += 1;
            state.streams.insert(id, Stream::new(true, way == 0, true));
            state.turns.push_back(id);
            Some(Ok(id))
        });
        opened.await
    }

    async fn accept(&self, way: usize) -> Result<u32, ConnectionError> {
        let accepted = self.0.shared.until(|state| {
            let Some(id) = state.kinds[way].new.pop_front() else {
                return state.ended.clone().map(Err);
            };
            if let Some(stream) = state.streams.get_mut(&id) {
                stream.accepted = true;
            }
            state.settle(id);
            Some(Ok(id))
        });
        let id = accepted.await?;
        self.0.shared.speak.notify_one();
        Ok(id)
    }

    fn halves(&self, id: u32) -> (SendHalf, RecvHalf) {
        let conn = self.clone();
        (SendHalf { conn, id }, self.half(id))
    }

    fn half(&self, id: u32) -> RecvHalf {
        let conn = self.clone();
        RecvHalf { conn, id }
    }

    pub(crate) async fn open_bi(&self) -> Result<(SendHalf, RecvHalf), ConnectionError> {
        self.open(0).await.map(|id| self.halves(id))
    }

    pub(crate) async fn open_uni(&self) -> Result<SendHalf, ConnectionError> {
        let id = self.open(1).await?;
        let conn = self.clone();
        Ok(SendHalf { conn, id })
    }

    pub(crate) async fn accept_bi(&self) -> Result<(SendHalf, RecvHalf), ConnectionError> {
        self.accept(0).await.map(|id| self.halves(id))
    }

    pub(crate) async fn accept_uni(&self) -> Result<RecvHalf, ConnectionError> {
        self.accept(1).await.map(|id| self.half(id))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0.shared.state)
    }
}

/// What this side sends on a stream. Dropped, it ends the stream in order, as
/// noq's does.
#[derive(Debug)]
pub(crate) struct SendHalf {
    conn: Mux,
    id: u32,
}

impl SendHalf {
    pub(crate) fn id(&self) -> u64 {
        self.id.into()
    }

    /// Waits while too much of the stream is still here. Then all of `bytes`
    /// wait their turn.
    pub(crate) async fn write_chunk(&mut self, bytes: Bytes) -> Result<(), WriteError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut bytes = Some(bytes);
        std::future::poll_fn(|cx| self.poll_write(cx, &mut bytes)).await?;
        self.conn.0.shared.speak.notify_one();
        Ok(())
    }

    fn poll_write(
        &self,
        cx: &mut Context<'_>,
        bytes: &mut Option<Bytes>,
    ) -> Poll<Result<(), WriteError>> {
        let mut state = self.conn.state();
        let ended = state.ended.clone();
        let Some(stream) = state.streams.get_mut(&self.id) else {
            return Poll::Ready(Err(WriteError::ClosedStream));
        };
        if let Some(code) = stream.stopped {
            return Poll::Ready(Err(WriteError::Stopped(code.into())));
        }
        if let Some(why) = ended {
            return Poll::Ready(Err(WriteError::ConnectionLost(why)));
        }
        if stream.sent || stream.ending {
            return Poll::Ready(Err(WriteError::ClosedStream));
        }
        if stream.waiting >= BUFFER {
            stream.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        if let Some(bytes) = bytes.take() {
            stream.waiting += bytes.len();
            stream.out.push_back(bytes);
        }
        Poll::Ready(Ok(()))
    }

    pub(crate) fn finish(&mut self) -> Result<(), ClosedStream> {
        self.conn.0.shared.change(|state| {
            let stream = state.streams.get_mut(&self.id);
            match stream.filter(|stream| !stream.sent && !stream.ending) {
                Some(stream) => stream.ending = true,
                None => return Err(ClosedStream::default()),
            }
            Ok(())
        })
    }

    pub(crate) fn reset(&mut self, code: VarInt) -> Result<(), ClosedStream> {
        let shared = &self.conn.0.shared;
        shared.change(|state| state.cut(self.id, small(code)))
    }
}

impl Drop for SendHalf {
    fn drop(&mut self) {
        let _ = self.finish();
        self.conn.release(self.id);
    }
}

/// What the other side sends on a stream. Dropped before the end, it stops the
/// stream, as noq's does.
#[derive(Debug)]
pub(crate) struct RecvHalf {
    conn: Mux,
    id: u32,
}

impl RecvHalf {
    /// At most `most` bytes, or `None` at the end.
    pub(crate) async fn read_chunk(&mut self, most: usize) -> Result<Option<Bytes>, ReadError> {
        std::future::poll_fn(|cx| self.poll_chunk(cx, most)).await
    }

    pub(crate) fn poll_chunk(
        &mut self,
        cx: &mut Context<'_>,
        most: usize,
    ) -> Poll<Result<Option<Bytes>, ReadError>> {
        let mut state = self.conn.state();
        let ended = state.ended.clone();
        let Some(stream) = state.streams.get_mut(&self.id) else {
            return Poll::Ready(Err(ReadError::ClosedStream));
        };
        if !stream.got.is_empty() {
            let part = stream.got.split_to(most.min(stream.got.len())).freeze();
            state.ate(self.id, part.len());
            state.settle(self.id);
            let speaks = !state.words.is_empty();
            drop(state);
            if speaks {
                self.conn.0.shared.speak.notify_one();
            }
            return Poll::Ready(Ok(Some(part)));
        }
        if let Some(code) = stream.reset {
            return Poll::Ready(Err(ReadError::Reset(code.into())));
        }
        if stream.stopping {
            return Poll::Ready(Err(ReadError::ClosedStream));
        }
        if stream.received {
            return Poll::Ready(Ok(None));
        }
        if let Some(why) = ended {
            return Poll::Ready(Err(ReadError::ConnectionLost(why)));
        }
        stream.reader = Some(cx.waker().clone());
        Poll::Pending
    }

    pub(crate) fn stop(&mut self, code: VarInt) -> Result<(), ClosedStream> {
        let shared = &self.conn.0.shared;
        shared.change(|state| state.stop(self.id, small(code)))
    }
}

impl Drop for RecvHalf {
    fn drop(&mut self) {
        let _ = self.stop(DONE.into());
        self.conn.release(self.id);
    }
}

impl Mux {
    fn release(&self, id: u32) {
        self.0.shared.change(|state| {
            if let Some(stream) = state.streams.get_mut(&id) {
                stream.held -= 1;
            }
            state.settle(id);
        });
    }
}

/// Moves everything between the streams and the channel, until both sides
/// closed it.
async fn carry(channel: impl AsyncRead + AsyncWrite, shared: Arc<Shared>) {
    let (mut reader, mut writer) = tokio::io::split(channel);

    let reads = async {
        let mut came = BytesMut::new();
        loop {
            came.reserve(PIECE);
            // Also after the end: closed with bytes unread, TCP may take back
            // the last word of this side.
            if !matches!(reader.read_buf(&mut came).await, Ok(1..)) {
                return shared.change(|state| state.end(ConnectionError::Reset));
            }
            shared.change(|state| {
                state.heard = Instant::now();
                if state.take_all(&mut came).is_err() {
                    state.close(PROTOCOL_ERROR);
                }
                if state.ended.is_some() {
                    came.clear();
                }
            });
        }
    };
    let writes = async {
        let mut out = Vec::with_capacity(PIECE + HEAD + MOST);
        loop {
            let spoken = shared.speak.notified();
            out.clear();
            let over = {
                let mut state = lock(&shared.state);
                if state.ended.is_none() {
                    state.fill(&mut out);
                } else if let Some(code) = state.closing.take() {
                    Word(CLOSE, 0, Some(code)).write(&mut out);
                }
                state.ended.is_some()
            };
            if !out.is_empty() {
                let written = async {
                    writer.write_all(&out).await?;
                    writer.flush().await
                };
                if written.await.is_err() {
                    return shared.change(|state| state.end(ConnectionError::Reset));
                }
                lock(&shared.state).said = Instant::now();
            } else if !over {
                spoken.await;
            }
            if over {
                let _ = writer.shutdown().await;
                return;
            }
        }
    };
    let watches = async {
        while lock(&shared.state).ended.is_none() {
            let ended = shared.until(|state| state.ended.is_some().then_some(()));
            let _ = tokio::time::timeout(Duration::from_secs(1), ended).await;
            shared.change(|state| {
                if state.heard.elapsed() >= SILENT {
                    state.end(ConnectionError::TimedOut);
                } else if state.said.elapsed() >= QUIET {
                    state.words.push_back(Word(PING, 0, None));
                }
            });
        }
        // The other peer may not read. This ends a write that waits for it.
        tokio::time::sleep(LAST).await;
    };
    tokio::select! {
        _ = async { tokio::join!(reads, writes) } => {}
        () = watches => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn cases(kind: &str) -> Vec<Value> {
        let file = "../../docs/protocol/fixtures/bindings-draft.json";
        let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        all[kind].as_array().unwrap().clone()
    }

    /// What a fresh acceptor makes of the frames of `case`, in pieces of `size`.
    fn heard(case: &Value, size: usize) -> (State, Result<(), Broken>) {
        let mut sent = Vec::new();
        for part in case["send"].as_array().unwrap() {
            let hex = part["hex"].as_str().unwrap().as_bytes();
            let mut frame = data_encoding::HEXLOWER.decode(hex).unwrap();
            frame.resize(frame.len() + part["zeros"].as_u64().unwrap() as usize, 0);
            for _ in 0..part["times"].as_u64().unwrap() {
                sent.extend_from_slice(&frame);
            }
        }
        let mut state = State::new(false);
        let mut came = BytesMut::new();
        for piece in sent.chunks(size) {
            came.extend_from_slice(piece);
            if state.take_all(&mut came).is_err() {
                return (state, Err(Broken));
            }
        }
        assert!(came.is_empty());
        (state, Ok(()))
    }

    #[test]
    fn frames_to_accept_leave_what_the_fixture_says() {
        for case in cases("accepted") {
            for size in [5, 100_000, usize::MAX] {
                let (mut state, taken) = heard(&case, size);
                assert!(taken.is_ok(), "{case}");
                let mut answer = Vec::new();
                state.fill(&mut answer);
                let answer = data_encoding::HEXLOWER.encode(&answer);
                assert_eq!(answer, case["answer_hex"], "{case}");

                let mut left = serde_json::Map::new();
                for (id, stream) in &state.streams {
                    // Over both ways: only its handles would still know it.
                    if way(*id) == 0 && stream.sent && stream.received && stream.got.is_empty() {
                        continue;
                    }
                    let end = match stream.reset {
                        Some(code) => code.into(),
                        None if stream.received => "fin".into(),
                        None => Value::Null,
                    };
                    let got = std::str::from_utf8(&stream.got).unwrap();
                    left.insert(id.to_string(), serde_json::json!({"data": got, "end": end}));
                }
                let mut wanted = case["streams"].as_object().unwrap().clone();
                for stream in wanted.values_mut() {
                    if let Some(zeros) = stream.as_object_mut().unwrap().remove("zeros") {
                        stream["data"] = "\0".repeat(zeros.as_u64().unwrap() as usize).into();
                    }
                }
                assert!(left == wanted, "{case}");
            }
        }
    }

    #[test]
    fn frames_to_refuse_are_refused() {
        for case in cases("refused") {
            for size in [100_000, usize::MAX] {
                assert!(heard(&case, size).1.is_err(), "{case}");
            }
        }
    }

    #[test]
    fn a_peer_that_never_reads_cannot_pile_up_answers() {
        let mut state = State::new(false);
        let refused = (0..2 * WORDS as u32).find(|n| {
            let mut sent = Vec::new();
            Word(FIN, 4 * n, None).write(&mut sent);
            Word(STOP, 4 * n, Some(0)).write(&mut sent);
            let taken = state.take_all(&mut sent[..].into());
            // Somebody here takes each and drops it.
            for id in state.kinds[0].new.split_off(0) {
                let stream = state.streams.get_mut(&id).unwrap();
                (stream.accepted, stream.held) = (true, 0);
                state.settle(id);
            }
            taken.is_err()
        });
        assert!(refused.is_some());
        assert!(state.words.len() <= WORDS + 1 && state.streams.len() <= 1);
    }

    fn pair() -> (Mux, Mux) {
        let (here, there) = tokio::io::duplex(1 << 16);
        let peer = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let addr = SocketAddr::from(([127, 0, 0, 1], 1));
        let (dialled, work) = Mux::new(here, true, peer, addr);
        tokio::spawn(work);
        let (accepted, work) = Mux::new(there, false, peer, addr);
        tokio::spawn(work);
        (dialled, accepted)
    }

    /// More than the room of all streams together goes through, and a stream that
    /// nobody reads holds no other one back.
    #[tokio::test]
    async fn room_comes_back_as_the_bytes_are_read() {
        let (dialled, accepted) = pair();
        let mut stuck = dialled.open_uni().await.unwrap();
        for _ in 0..4 {
            let part = Bytes::from(vec![7; BUFFER]);
            stuck.write_chunk(part).await.unwrap();
        }
        let _unread = accepted.accept_uni().await.unwrap();
        let sending = tokio::spawn(async move {
            // More streams than may be open at once, one after the other.
            for _ in 0..3 * OPEN {
                let mut out = dialled.open_uni().await.unwrap();
                let whole = Bytes::from(vec![7; BUFFER]);
                out.write_chunk(whole).await.unwrap();
                out.finish().unwrap();
            }
            (dialled, stuck)
        });
        for _ in 0..3 * OPEN {
            let mut stream = accepted.accept_uni().await.unwrap();
            let mut read = 0;
            while let Some(bytes) = stream.read_chunk(1 << 16).await.unwrap() {
                read += bytes.len();
            }
            assert_eq!(read, BUFFER);
        }
        drop(sending.await.unwrap());
    }

    /// Dropped halves and connections end as noq's do.
    #[tokio::test]
    async fn what_is_dropped_tells_the_other_side() {
        let (dialled, accepted) = pair();
        let (mut send, mut recv) = dialled.open_bi().await.unwrap();
        send.write_chunk(Bytes::from_static(b"hello"))
            .await
            .unwrap();
        drop(send);
        let (mut answer, mut heard) = accepted.accept_bi().await.unwrap();
        assert_eq!(heard.read_chunk(64).await.unwrap().unwrap(), "hello");
        assert_eq!(heard.read_chunk(64).await.unwrap(), None);
        answer.reset(7u32.into()).unwrap();
        let cut = recv.read_chunk(64).await;
        assert!(matches!(cut, Err(ReadError::Reset(code)) if code == 7u32.into()));

        let mut stopped = dialled.open_uni().await.unwrap();
        stopped.write_chunk(Bytes::from_static(b"x")).await.unwrap();
        drop(accepted.accept_uni().await.unwrap());
        let refused = loop {
            tokio::task::yield_now().await;
            if let Err(error) = stopped.write_chunk(Bytes::from_static(b"x")).await {
                break error;
            }
        };
        assert!(matches!(refused, WriteError::Stopped(code) if code == 0u32.into()));

        drop((recv, stopped, dialled));
        let why = accepted.closed().await;
        assert!(
            matches!(why, ConnectionError::ApplicationClosed(why) if why.error_code == 0u32.into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_peer_is_given_up_and_a_quiet_one_is_not() {
        let (quiet, _other) = pair();
        let peer = quiet.peer();
        let (channel, _never) = tokio::io::duplex(1 << 16);
        let (silent, work) = Mux::new(channel, true, peer, quiet.remote());
        tokio::spawn(work);
        let start = Instant::now();
        assert!(matches!(silent.closed().await, ConnectionError::TimedOut));
        assert!(start.elapsed() < SILENT + QUIET);
        tokio::time::sleep(SILENT * 3).await;
        assert!(quiet.close_reason().is_none());
    }
}
