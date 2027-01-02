//! The one task that knows who is connected and what is asked. Connections and
//! questions run beside it and tell it what happened.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peerdrop::{Cancel, Canceller};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, Id, JoinSet};

use crate::gate::{Recent, Slot, Slots};
use crate::link::{self, Linked};
use crate::receive::{self, Batch};
use crate::wire::{self, Claim, Packet, Share};
use crate::{
    Error, Host, KdeConnect, Link, Order, PairQuestion, Paired, Seen, lock, net, send, tls,
};

/// Connections that are being set up.
const SETUPS: usize = 32;
/// Connections of one address, and new ones in a short while.
pub(crate) const PER_IP: usize = 8;
const NEW_PER_IP: usize = 12;
/// Announced devices that are being called, and calls to one address in a while.
const CALLS: usize = 8;
const CALLS_PER_IP: usize = 3;
/// Unpaired devices that are connected.
pub(crate) const STRANGERS: usize = 16;
/// How far a request to pair may be from this device's clock, in seconds.
const CLOCK: u64 = 30 * 60;
/// Announcements right after the start, as UDP loses some. Then one each
/// `Net::quiet`.
const SOON: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// For the last lines when it stops.
const LAST: Duration = Duration::from_secs(1);
/// Devices that are sent files at once.
const SENDS: usize = 8;
/// Offered files that wait for their turn. KDE Connect has fewer ports.
const WAITING: usize = 64;
/// Files left at the device at once after a no. One that offers more waits.
const REFUSALS: usize = 8;

struct Device {
    seen: Seen,
    key: Vec<u8>,
    /// Closing it ends the connection.
    out: mpsc::Sender<String>,
    /// Tells this connection from an earlier one of the device.
    number: u64,
    at: IpAddr,
    gone: Gone,
    slot: Option<Slot>,
}

/// Tells the app that its question is over, or transfers that the connection is
/// not used any more, however it ends.
#[derive(Default)]
struct Gone(Canceller);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// The one receive, from its question to its end.
struct Receiving {
    task: Id,
    of: Together,
    more: mpsc::Sender<Share>,
}

/// Files that a device sends together, as far as its packets show it.
struct Together {
    id: String,
    number: u64,
    /// The first one: with it, the device begins again.
    first: String,
    count: usize,
    total: u64,
    /// How many of them were named.
    named: usize,
}

impl Together {
    fn has(&self, id: &str, number: u64, share: &Share) -> bool {
        self.id == id
            && self.number == number
            && (self.count, self.total) == (share.count, share.total)
    }
}

/// The one open question. Each side has to say yes.
struct Asking {
    device: Seen,
    /// Who called [`KdeConnect::pair`]. `None`: the other device began.
    reply: Option<oneshot::Sender<Result<Paired, Error>>>,
    here: bool,
    there: bool,
    until: tokio::time::Instant,
    gone: Gone,
    question: AbortHandle,
}

struct Run<'a> {
    local: &'a KdeConnect,
    host: Arc<dyn Host>,
    devices: HashMap<String, Device>,
    slots: Slots,
    next: u64,
    asking: Option<Asking>,
    /// The answers of the person here.
    answers: JoinSet<bool>,
    links: JoinSet<(String, u64)>,
    packets: mpsc::Sender<(String, u64, Packet)>,
    /// Receives and sends, which `over` stops.
    transfers: JoinSet<()>,
    over: Canceller,
    /// Who is being sent files.
    sending: HashMap<Id, String>,
    receiving: Option<Receiving>,
    /// Offers for a different batch, or while the last one is finishing.
    later: VecDeque<(String, u64, Share)>,
    /// The last receive, if it ended before all its files were named. The rest
    /// of them is refused, and not asked about again.
    ended: Option<Together>,
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

// A new connection may be a paired device, in either direction.
pub(crate) fn make_room(pending: &mut VecDeque<AbortHandle>, limit: usize) {
    pending.retain(|setup| !setup.is_finished());
    if pending.len() >= limit
        && let Some(oldest) = pending.pop_front()
    {
        oldest.abort();
    }
}

pub(crate) async fn run(
    local: &KdeConnect,
    host: Arc<dyn Host>,
    stop: Cancel,
    mut orders: mpsc::Receiver<Order>,
) -> Result<(), Error> {
    let failed = |error: std::io::Error| Error::Listen(error.kind());
    let listener = net::listen(local).await.map_err(failed)?;
    let port = listener.local_addr().map_err(failed)?.port();
    let udp = net::hear(local.net.udp).map_err(failed)?;
    local.shared.port.store(port, Ordering::SeqCst);

    let (packets, mut heard) = mpsc::channel(64);
    let mut run = Run {
        local,
        host: host.clone(),
        devices: HashMap::new(),
        slots: Slots::default(),
        next: 0,
        asking: None,
        answers: JoinSet::new(),
        links: JoinSet::new(),
        packets,
        transfers: JoinSet::new(),
        over: Canceller::default(),
        sending: HashMap::new(),
        receiving: None,
        later: VecDeque::new(),
        ended: None,
    };
    let (mut came, mut called) = (Recent::default(), Recent::default());
    let (mut setups, mut calls) = (JoinSet::new(), JoinSet::new());
    // The oldest first.
    let (mut silent, mut pending) = (VecDeque::new(), VecDeque::new());
    let mut announcing = JoinSet::new();
    let mut soon = SOON.into_iter();
    let announce = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(announce);
    let mut datagram = vec![0; 64 * 1024];
    loop {
        let until = run.asking.as_ref().map(|asking| asking.until);
        tokio::select! {
            () = stop.cancelled() => break,
            Some(order) = orders.recv() => run.order(order),
            Some(done) = run.transfers.join_next_with_id() => {
                run.transferred(done.map_or_else(|broke| broke.id(), |(id, ())| id));
            }
            Some(answer) = run.answers.join_next_with_id() => match answer {
                Ok((question, yes)) => run.answered(question, yes),
                // The app's code broke, or the question was taken back.
                Err(broke) => run.answered(broke.id(), false),
            },
            () = tokio::time::sleep_until(until.unwrap_or_else(tokio::time::Instant::now)),
                if until.is_some() => run.end(Error::Timeout),
            Some((id, number, packet)) = heard.recv() => run.packet(&id, number, &packet),
            Some(ended) = run.links.join_next() => {
                // What it said last counts.
                for _ in 0..heard.len() {
                    if let Ok((id, number, packet)) = heard.try_recv() {
                        run.packet(&id, number, &packet);
                    }
                }
                if let Ok((id, number)) = ended {
                    run.closed(&id, number);
                }
            }
            accepted = listener.accept() => {
                let Ok((tcp, addr)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                // Drop what is too much rather than queue it.
                if let IpAddr::V4(ip) = addr.ip().to_canonical()
                    && net::is_local(ip)
                    && let Some(slot) = run.slots.take(ip.into(), PER_IP)
                    && came.take(ip.into(), NEW_PER_IP, Instant::now())
                {
                    make_room(&mut silent, SETUPS);
                    let setup = answer(local.clone(), host.clone(), tcp, addr, slot);
                    silent.push_back(setups.spawn(setup));
                }
            }
            Some(linked) = setups.join_next() => run.admit(linked),
            Some(linked) = calls.join_next() => run.admit(linked),
            got = udp.recv_from(&mut datagram) => {
                let Ok((n, from)) = got else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                // Anyone can send one in another's name: it only makes this
                // device call that address.
                let line = datagram[..n].trim_ascii_end();
                if n <= link::OPEN_LINE
                    && let IpAddr::V4(ip) = from.ip().to_canonical()
                    && net::is_local(ip)
                    && let Some(claim) = Claim::read(line)
                    && claim.id != local.shared.identity.device_id()
                    && !run.transfers_with(&claim.id)
                    && let Some(port) = claim.port.filter(|port| local.net.ports.contains(port))
                    && let Some(slot) = run.slots.take(ip.into(), PER_IP)
                    && called.take(ip.into(), CALLS_PER_IP, Instant::now())
                {
                    make_room(&mut pending, CALLS);
                    let setup = call(local.clone(), host.clone(), (ip, port).into(), claim, slot);
                    pending.push_back(calls.spawn(setup));
                }
            }
            () = local.shared.announce.notified() => {
                soon = SOON.into_iter();
                announce.as_mut().reset(tokio::time::Instant::now());
            }
            () = &mut announce => {
                let burst = soon.next();
                announce.as_mut().reset(tokio::time::Instant::now() + burst.unwrap_or(local.net.quiet));
                // To a device that is connected, one more makes it connect anew.
                // For a stranger that is no harm, and it must not keep others out. It
                // would end a receive, so there is none while a transfer runs.
                let busy = run.asking.is_some()
                    || run.devices.values().any(|device| run.is_paired(&device.seen));
                if run.transfers.is_empty() && (burst.is_some() || !busy) {
                    let id = local.shared.identity.device_id();
                    let message = wire::identity(id, &host.profile(), Some(port), None);
                    let called = lock(&local.shared.called).clone();
                    let to = local.net.announce;
                    announcing.spawn(net::announce(host.interfaces(), called, to, message));
                }
            }
            Some(_) = announcing.join_next() => {}
        }
    }
    // No new ones, then the last lines, then nothing is open.
    drop((listener, udp));
    run.over.cancel();
    drop(orders);
    while run.transfers.join_next().await.is_some() {}
    run.end(Error::NotRunning);
    for (id, _) in run.devices.drain() {
        host.lost(&id);
    }
    // Nobody reads what comes now.
    drop(heard);
    let last = async { while run.links.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(LAST, last).await;
    run.links.shutdown().await;
    setups.shutdown().await;
    calls.shutdown().await;
    announcing.shutdown().await;
    run.answers.shutdown().await;
    Ok(())
}

async fn answer(
    local: KdeConnect,
    host: Arc<dyn Host>,
    tcp: TcpStream,
    addr: SocketAddr,
    slot: Slot,
) -> Option<Linked> {
    let setup = link::answer(&local, &host, tcp, addr, slot);
    tokio::time::timeout(link::SETUP, setup).await.ok()?.ok()
}

async fn call(
    local: KdeConnect,
    host: Arc<dyn Host>,
    addr: SocketAddr,
    claim: Claim,
    slot: Slot,
) -> Option<Linked> {
    let setup = link::call(&local, &host, addr, claim, slot);
    tokio::time::timeout(link::SETUP, setup).await.ok()?.ok()
}

impl Run<'_> {
    fn is_paired(&self, seen: &Seen) -> bool {
        self.host.paired(&seen.id).as_ref() == Some(&seen.fingerprint)
    }

    fn transfers_with(&self, id: &str) -> bool {
        self.receiving.as_ref().is_some_and(|r| r.of.id == id)
            || self.sending.values().any(|to| to == id)
    }

    fn is_asked(&self, id: &str) -> bool {
        self.asking.as_ref().is_some_and(|a| a.device.id == id)
    }

    /// Sends a line to a device. One that takes none is let go.
    fn say(&mut self, id: &str, line: String) {
        if let Some(device) = self.devices.get(id)
            && device.out.try_send(line).is_err()
        {
            self.drop_device(id);
        }
    }

    fn drop_device(&mut self, id: &str) {
        if self.devices.remove(id).is_none() {
            return;
        }
        if self.is_asked(id) {
            self.end(Error::Network);
        }
        self.host.lost(id);
    }

    fn closed(&mut self, id: &str, number: u64) {
        if self.devices.get(id).is_some_and(|d| d.number == number) {
            self.drop_device(id);
        }
    }

    /// Takes a connection whose device is known. A new one of the same device
    /// takes the place of the old one, and an open question goes on over it.
    fn admit(&mut self, linked: Result<Option<Linked>, tokio::task::JoinError>) {
        let Ok(Some(linked)) = linked else { return };
        let Linked {
            mut seen,
            key,
            at,
            slot,
            wire,
        } = linked;
        let id = seen.id.clone();
        // Asked again: a pairing may have been made or ended meanwhile.
        let saved = self.host.paired(&id);
        seen.paired = saved.as_ref() == Some(&seen.fingerprint);
        let other = |known: &Device| known.seen.fingerprint != seen.fingerprint;
        if saved.is_some() && !seen.paired
            || !seen.paired && self.devices.get(&id).is_some_and(other)
        {
            return;
        }
        // Only with a paired device: what the other one asked is not its.
        if self.devices.get(&id).is_some_and(other) {
            self.drop_device(&id);
        }
        self.next += 1;
        let number = self.next;
        let (out, lines) = mpsc::channel(8);
        let (packets, from) = (self.packets.clone(), id.clone());
        self.links.spawn(async move {
            wire.run(lines, packets, &from, number).await;
            (from, number)
        });
        let device = Device {
            seen: seen.clone(),
            key,
            out,
            number,
            at,
            gone: Gone::default(),
            // A paired device does not count against its address.
            slot: (!seen.paired).then_some(slot),
        };
        self.devices.insert(id, device);
        self.host.seen(seen);
        self.limit_strangers();
    }

    fn limit_strangers(&mut self) {
        let strangers = self.devices.values().filter(|d| !self.is_paired(&d.seen));
        let strangers: Vec<_> = strangers.collect();
        if strangers.len() > STRANGERS {
            let idle = strangers.iter().filter(|d| !self.is_asked(&d.seen.id));
            let oldest = idle.min_by_key(|d| d.number).map(|d| d.seen.id.clone());
            if let Some(oldest) = oldest {
                self.drop_device(&oldest);
            }
        }
    }

    /// Ends the pairing with a device that is connected. Who asks to pair anew
    /// has to stay for its question, so apply the limit after the answer.
    fn forget(&mut self, id: &str) {
        self.host.unpaired(id);
        let Some(device) = self.devices.get_mut(id) else {
            return;
        };
        device.seen.paired = false;
        if device.slot.is_none() {
            let ip = device.seen.addr.ip().to_canonical();
            let Some(slot) = self.slots.take(ip, PER_IP) else {
                self.drop_device(id);
                return;
            };
            device.slot = Some(slot);
        }
    }

    fn order(&mut self, order: Order) {
        match order {
            Order::Pair(id, reply) => {
                let Some(device) = self.devices.get(&id) else {
                    let _ = reply.send(Err(Error::NotConnected));
                    return;
                };
                let paired = self.is_paired(&device.seen);
                // The person here comes before whoever asked them.
                self.end(Error::Busy);
                // To the other device this ends the old pairing.
                if paired {
                    self.forget(&id);
                }
                let timestamp = now();
                self.say(&id, wire::pair(true, Some(timestamp)));
                self.ask(&id, timestamp, Some(reply));
            }
            Order::Unpair(id, reply) => {
                if self.is_asked(&id) {
                    self.end(Error::Refused);
                } else {
                    self.say(&id, wire::pair(false, None));
                }
                // Again: a yes that was on its way can have saved it since.
                self.forget(&id);
                self.limit_strangers();
                let _ = reply.send(());
            }
            Order::Link(id, reply) => drop(reply.send(self.link(&id))),
            Order::Send(mut job) => {
                let busy =
                    self.sending.len() >= SENDS || self.sending.values().any(|to| *to == job.id);
                let link = self.link(&job.id);
                match link.and_then(|link| if busy { Err(Error::Busy) } else { Ok(link) }) {
                    Ok(link) => {
                        let (local, id) = (self.local.clone(), job.id.clone());
                        let (host, stop) = (self.host.clone(), self.over.token());
                        let sent = send::run(local, host, link, stop, job);
                        self.sending.insert(self.transfers.spawn(sent).id(), id);
                    }
                    Err(error) => {
                        job.report.error = Some(error);
                        let _ = job.reply.send(job.report);
                    }
                }
            }
        }
    }

    /// What a transfer needs of a connection. Files go to paired devices only.
    fn link(&self, id: &str) -> Result<Link, Error> {
        let device = self.devices.get(id).ok_or(Error::NotConnected)?;
        if !self.is_paired(&device.seen) {
            return Err(Error::NotPaired);
        }
        Ok(Link {
            seen: device.seen.clone(),
            at: device.at,
            out: device.out.clone(),
            gone: device.gone.0.token(),
        })
    }

    /// A device offers a file. It belongs to the receive that runs, or begins
    /// one with a question.
    fn share(&mut self, id: &str, number: u64, share: Share) {
        let known = self.devices.get(id).is_some_and(|d| d.number == number);
        let Some(link) = self.link(id).ok().filter(|_| known) else {
            return;
        };
        if let Some(receiving) = &mut self.receiving {
            if receiving.of.id != id && !receiving.more.is_closed() {
                return;
            }
            let next = if receiving.of.has(id, number, &share) {
                match receiving.more.try_send(share) {
                    Ok(()) => {
                        receiving.of.named += 1;
                        return;
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => return,
                    Err(mpsc::error::TrySendError::Closed(share)) => share,
                }
            } else {
                share
            };
            if self.later.len() < WAITING {
                self.later.push_back((id.to_owned(), number, next));
            }
            return;
        }
        if let Some(ended) = self.ended.as_mut().filter(|e| e.has(id, number, &share)) {
            ended.named += 1;
            if ended.named <= ended.count && ended.first != share.name {
                // A device offers them one after the other.
                if self.transfers.len() < REFUSALS {
                    let (local, over) = (self.local.clone(), self.over.token());
                    let host = self.host.clone();
                    self.transfers.spawn(async move {
                        tokio::select! {
                            biased;
                            () = over.cancelled() => {}
                            () = link.gone.cancelled() => {}
                            () = receive::unpaired(&host, &link.seen) => {}
                            () = receive::refuse(&local, &link.seen, &share) => {}
                        }
                    });
                }
                return;
            }
        }
        self.ended = None;
        let of = Together {
            id: id.to_owned(),
            number,
            first: share.name.clone(),
            count: share.count,
            total: share.total,
            named: 1,
        };
        let (more, next) = mpsc::channel(WAITING);
        let task = self.transfers.spawn(receive::run(Batch {
            local: self.local.clone(),
            host: self.host.clone(),
            device: link.seen,
            first: share,
            more: next,
            gone: link.gone,
            stop: self.over.token(),
        }));
        self.receiving = Some(Receiving {
            task: task.id(),
            of,
            more,
        });
    }

    fn transferred(&mut self, task: Id) {
        self.sending.remove(&task);
        let Some(done) = self.receiving.take_if(|r| r.task == task) else {
            return;
        };
        self.ended = (done.of.named < done.of.count).then_some(done.of);
        for (id, number, share) in std::mem::take(&mut self.later) {
            self.share(&id, number, share);
        }
    }

    fn packet(&mut self, id: &str, number: u64, packet: &Packet) {
        let Some(device) = self.devices.get(id).filter(|d| d.number == number) else {
            return;
        };
        if packet.kind == wire::SHARE {
            if let Some(share) = Share::read(packet, &self.local.net.ports) {
                self.share(id, number, share);
            }
            return;
        }
        let seen = device.seen.clone();
        match packet.body["pair"].as_bool() {
            Some(false) if self.is_asked(id) => self.end(Error::Declined),
            Some(false) if self.is_paired(&seen) => {
                self.forget(id);
                self.limit_strangers();
            }
            Some(true) => {
                if let Some(asking) = &mut self.asking
                    && asking.device.id == id
                    && asking.reply.is_some()
                {
                    asking.there = true;
                    self.settle();
                    return;
                }
                // Without the time it is a yes that nobody asked for.
                let Some(timestamp) = wire::number(&packet.body["timestamp"]) else {
                    return;
                };
                // Who asks anew is not paired any more, whatever comes of it.
                if self.is_paired(&seen) {
                    self.forget(id);
                }
                // A second request has another code: the first one is over.
                if self.is_asked(id) {
                    self.end(Error::Busy);
                }
                let ip = seen.addr.ip();
                if self.asking.is_some()
                    || now().abs_diff(timestamp) > CLOCK
                    || lock(&self.local.shared.tries).locked(ip, Instant::now())
                {
                    self.say(id, wire::pair(false, None));
                    self.limit_strangers();
                    return;
                }
                self.ask(id, timestamp, None);
            }
            _ => {}
        }
    }

    /// Opens the question here.
    fn ask(
        &mut self,
        id: &str,
        timestamp: u64,
        reply: Option<oneshot::Sender<Result<Paired, Error>>>,
    ) {
        let own = tls::public_key_of(self.local.shared.identity.certificate());
        let (Some(device), Ok(own)) = (self.devices.get(id), own) else {
            if let Some(reply) = reply {
                let _ = reply.send(Err(Error::Network));
            }
            return;
        };
        let question = PairQuestion {
            device: device.seen.clone(),
            code: wire::code(&own, &device.key, timestamp),
            asked_here: reply.is_some(),
        };
        let gone = Gone::default();
        let device = device.seen.clone();
        let asked = self.host.pairing(question, gone.0.token());
        self.asking = Some(Asking {
            device,
            here: false,
            there: reply.is_none(),
            reply,
            until: tokio::time::Instant::now() + self.local.net.answer,
            gone,
            question: self.answers.spawn(asked),
        });
    }

    /// The person here answered. An answer to an earlier question, which can
    /// still come after the next one is open, counts for nothing.
    fn answered(&mut self, question: Id, yes: bool) {
        let open = self.asking.as_mut().filter(|a| a.question.id() == question);
        let Some(asking) = open else { return };
        if yes {
            asking.here = true;
            self.settle();
        } else {
            self.end(Error::Refused);
        }
    }

    /// Pairs once both said yes.
    fn settle(&mut self) {
        let Some(asking) = self.asking.take_if(|a| a.here && a.there) else {
            return;
        };
        let id = asking.device.id.clone();
        let paired = Paired {
            id: id.clone(),
            fingerprint: asking.device.fingerprint.clone(),
            name: asking.device.info.name.clone(),
        };
        if !self.host.save(paired.clone()) {
            self.asking = Some(asking);
            self.end(Error::NotSaved);
            return;
        }
        lock(&self.local.shared.tries).forget(asking.device.addr.ip());
        if let Some(device) = self.devices.get_mut(&id) {
            device.seen.paired = true;
            device.slot = None;
            self.host.seen(device.seen.clone());
        }
        match asking.reply {
            Some(reply) => drop(reply.send(Ok(paired))),
            None => self.say(&id, wire::pair(true, None)),
        }
    }

    /// Takes the open question back, tells both sides, and counts it if a
    /// stranger asked.
    fn end(&mut self, why: Error) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        asking.gone.0.cancel();
        asking.question.abort();
        if why != Error::Declined {
            self.say(&asking.device.id, wire::pair(false, None));
        }
        self.limit_strangers();
        match asking.reply {
            Some(reply) => drop(reply.send(Err(why))),
            None => {
                let mut tries = lock(&self.local.shared.tries);
                tries.add(asking.device.addr.ip(), Instant::now());
            }
        }
    }
}
