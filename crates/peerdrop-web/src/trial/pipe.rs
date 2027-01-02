//! An iroh transport whose packets go through two bounded queues to one other
//! device. Whoever owns a [`Link`] moves them over a WebRTC data channel.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use iroh::endpoint::transports::{
    CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit,
};
use iroh_base::CustomAddr;

/// Not registered with iroh: only for this trial.
const TRANSPORT: u64 = 0x7064_7274_6331;
/// No QUIC packet is larger, whatever the channel would carry.
const LARGEST: usize = 65_535;
/// Packets that wait in one direction.
const WAITING: usize = 256;

/// A device's address on the pipe. Each pipe has two ends, so the peer's id names one.
pub fn addr(peer: iroh::EndpointId) -> CustomAddr {
    CustomAddr::from_parts(TRANSPORT, peer.as_bytes())
}

#[derive(Debug, Default)]
struct Inner {
    packets: VecDeque<Bytes>,
    readers: Vec<Waker>,
    writers: Vec<Waker>,
    closed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Queue(Arc<Mutex<Inner>>);

fn wait(all: &mut Vec<Waker>, cx: &Context<'_>) {
    if !all.iter().any(|waker| waker.will_wake(cx.waker())) {
        all.push(cx.waker().clone());
    }
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops the packet when the queue is full or closed, as a network does. QUIC sends it again.
    pub fn push(&self, packet: Bytes) {
        let mut inner = self.lock();
        if inner.closed || packet.len() > LARGEST || inner.packets.len() >= WAITING {
            return;
        }
        inner.packets.push_back(packet);
        let readers = std::mem::take(&mut inner.readers);
        drop(inner);
        readers.into_iter().for_each(Waker::wake);
    }

    fn poll_room(&self, cx: &Context<'_>) -> Poll<()> {
        let mut inner = self.lock();
        if inner.closed || inner.packets.len() < WAITING {
            return Poll::Ready(());
        }
        wait(&mut inner.writers, cx);
        Poll::Pending
    }

    /// The next packet, or `None` once the pipe is closed.
    pub fn poll_pop(&self, cx: &Context<'_>) -> Poll<Option<Bytes>> {
        let mut inner = self.lock();
        if let Some(packet) = inner.packets.pop_front() {
            let writers = std::mem::take(&mut inner.writers);
            drop(inner);
            writers.into_iter().for_each(Waker::wake);
            return Poll::Ready(Some(packet));
        }
        if inner.closed {
            return Poll::Ready(None);
        }
        wait(&mut inner.readers, cx);
        Poll::Pending
    }

    pub fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        let mut wakers = std::mem::take(&mut inner.readers);
        wakers.append(&mut inner.writers);
        drop(inner);
        wakers.into_iter().for_each(Waker::wake);
    }
}

/// Both directions of one pipe.
#[derive(Debug, Clone, Default)]
pub struct Link {
    /// What iroh sends.
    pub out: Queue,
    /// What the channel brought.
    pub inbox: Queue,
}

impl Link {
    pub fn close(&self) {
        self.out.close();
        self.inbox.close();
    }
}

/// The only transport of an endpoint that talks to `peer` and nobody else.
#[derive(Debug, Clone)]
pub struct Pipe {
    pub me: iroh::EndpointId,
    pub peer: iroh::EndpointId,
    pub link: Link,
}

impl CustomTransport for Pipe {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        Ok(Box::new(End {
            local: n0_watcher::Watchable::new(vec![addr(self.me)]),
            pipe: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct End {
    local: n0_watcher::Watchable<Vec<CustomAddr>>,
    pipe: Pipe,
}

impl CustomEndpoint for End {
    fn watch_local_addrs(&self) -> n0_watcher::Direct<Vec<CustomAddr>> {
        self.local.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(self.pipe.clone())
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        let mut filled = 0;
        while filled < bufs.len() {
            let Poll::Ready(Some(packet)) = self.pipe.link.inbox.poll_pop(cx) else {
                break; // once closed nothing comes, and the endpoint is closed by its owner
            };
            let Some(room) = bufs[filled].get_mut(..packet.len()) else {
                continue;
            };
            room.copy_from_slice(&packet);
            metas[filled].len = packet.len();
            metas[filled].stride = packet.len();
            infos[filled] = RecvInfo::new(addr(self.pipe.peer), Some(addr(self.pipe.me)));
            filled += 1;
        }
        if filled == 0 && !bufs.is_empty() {
            return Poll::Pending;
        }
        Poll::Ready(Ok(filled))
    }
}

impl CustomSender for Pipe {
    fn is_valid_send_addr(&self, to: &CustomAddr) -> bool {
        *to == addr(self.peer)
    }

    fn poll_send(
        &self,
        cx: &mut Context<'_>,
        _: &CustomAddr,
        _: Option<&CustomAddr>,
        transmit: &Transmit<'_>,
    ) -> Poll<io::Result<()>> {
        if self.link.out.poll_room(cx).is_pending() {
            return Poll::Pending;
        }
        let size = transmit.segment_size.unwrap_or(transmit.contents.len());
        for packet in transmit.contents.chunks(size.max(1)) {
            self.link.out.push(Bytes::copy_from_slice(packet));
        }
        Poll::Ready(Ok(()))
    }
}
