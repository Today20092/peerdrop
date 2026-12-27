use super::{
    Discoverer, Peer, guardian,
    socket::{Mode, Sockets},
    updater,
};
use acto::{AcTokioRuntime, ActoCell, ActoInput, ActoRef};
use hickory_proto::{
    op::{Message, MessageType, OpCode, Query},
    rr::{
        DNSClass, Name, RData, Record, RecordType,
        rdata::{self, TXT},
    },
};
use rand::{RngExt, rng};
use std::{collections::BTreeMap, net::IpAddr, ops::Range, str::FromStr, time::Duration};
use tokio::time::Instant;

const RESPONSE_DELAY: Duration = Duration::from_millis(100);

// Changed by Waft (startup query and announcements; see WAFT.md): upstream
// sleeps a full `tau` before its first query and never announces, so a new
// peer is found only after up to `tau` (700 ms interactive, 10 s default).
/// Jitter before the first query and before an announcement, so peers that
/// start or change together don't all send at once (RFC 6762 §8.1 and §8.3).
const STARTUP_JITTER: Range<Duration> = Duration::from_millis(10)..Duration::from_millis(30);
/// The least time between two announcements, or an announcement and an
/// answer, so address churn can't flood a busy LAN.
const ANNOUNCE_COOLDOWN: Duration = Duration::from_millis(200);

// a TTL of 0 is an mDNS "goodbye" packet per RFC 6762 §10.1 - it tells a
// strictly RFC-compliant receiver (e.g. apple's mDNSResponder, which
// backs `NWBrowser` on macOS/iOS, and android's `NsdManager`) to
// immediately remove/flush the record, NOT that it exists. every record
// this crate previously announced (PTR/SRV/TXT/A/AAAA) used a literal
// `0` TTL, meaning a strict receiver was told to delete every single
// announcement on arrival - this crate's own receiver (which just
// matches on content, ignoring TTL semantics entirely) never noticed,
// but it made every announcement invisible to the OS's Bonjour
// browse/discovery apis on macOS/iOS/android. 120 seconds is the
// conventional Bonjour/DNS-SD default for SRV/TXT/A/PTR records, and
// comfortably longer than this crate's own re-announce cadence (as low
// as 700ms for `Discoverer::new_interactive`, 10s by default - see
// `Discoverer::new`'s own `tau: Duration::from_secs(10)`), so a live
// peer's record is always refreshed well before it would ever expire.
const ANNOUNCE_TTL_SECS: u32 = 120;

pub enum MdnsMsg {
    QueryV4,
    QueryV6,
    Response(BTreeMap<String, Peer>),
    Timeout(usize),
    SizeUpdate(usize),
    Update(guardian::Input),
    Announce,
}

fn jitter() -> Duration {
    rng().random_range(STARTUP_JITTER)
}

/// Added by Waft: who answered a query. On several networks the same answer
/// arrives once from each, and counted twice it would silence this device.
#[derive(Default)]
struct Heard(std::collections::BTreeSet<String>);

impl Heard {
    fn add<'a>(&mut self, peers: impl Iterator<Item = &'a String>) -> u32 {
        self.0.extend(peers.cloned());
        self.0.len() as u32
    }
}

/// Debounces and rate-limits unsolicited announcements of our own records.
#[derive(Debug, Default)]
struct Announcer {
    last_sent: Option<Instant>,
    pending: bool,
}

impl Announcer {
    /// Asks for an announcement; returns the delay to wait before sending
    /// it, or `None` when one is already scheduled (it will carry this change).
    fn schedule(&mut self, now: Instant, jitter: Duration) -> Option<Duration> {
        if self.pending {
            return None;
        }
        self.pending = true;
        let cooldown = self.last_sent.map_or(Duration::ZERO, |t| {
            (t + ANNOUNCE_COOLDOWN).saturating_duration_since(now)
        });
        Some(cooldown + jitter)
    }

    /// Records that our records went out (as an announcement or an answer).
    fn sent(&mut self, now: Instant) {
        self.last_sent = Some(now);
    }
}

/// Added by PeerDrop: the longest random wait before a question or an answer.
/// Upstream's grows with the number of peers without an end, and anybody on the
/// network can make names up.
const MOST_WAIT: Duration = Duration::from_secs(2);

/// `step` for each of `peers`, up to [`MOST_WAIT`].
fn spread(step: Duration, peers: usize) -> Duration {
    step.saturating_mul(peers.try_into().unwrap_or(u32::MAX))
        .min(MOST_WAIT)
}

pub async fn sender(
    mut ctx: ActoCell<MdnsMsg, AcTokioRuntime>,
    sockets: Sockets,
    updater: ActoRef<updater::Input>,
    mut discoverer: Discoverer,
    service_name: Name,
) {
    let tau = discoverer.tau;
    let phi = discoverer.phi;
    let cutoff = (tau.as_secs_f32() * phi).ceil() as u32;

    let query = make_query(&service_name);
    let mut response = make_response(&discoverer, &service_name);

    let mut timeout_count = 0;

    updater.send(updater::Input::SizeSubscription(
        ctx.me().contramap(MdnsMsg::SizeUpdate),
    ));

    let mut swarm_size = 1;
    let mut extra_delay = Duration::ZERO;
    let mut has_responded = false;
    let mut announcer = Announcer::default();
    let mut first_query = true;

    loop {
        let me = ctx.me();
        let timeout = tokio::spawn(async move {
            // grow the interval from which the randomized part is draw
            // with the swarm size to keep the number of duplicates low
            let interval = spread(tau / 10, swarm_size);
            let millionth = rng().random_range(0..1_000_000);
            let delay = if first_query {
                jitter()
            } else {
                tau + interval / 1_000_000 * millionth
            };
            tracing::debug!(?delay, "waiting for query");
            tokio::time::sleep(delay).await;
            me.send(MdnsMsg::Timeout(timeout_count));
        });

        let mode = loop {
            if let ActoInput::Message(msg) = ctx.recv().await {
                match msg {
                    MdnsMsg::QueryV4 => {
                        timeout.abort();
                        break Mode::V4;
                    }
                    MdnsMsg::QueryV6 => {
                        timeout.abort();
                        break Mode::V6;
                    }
                    MdnsMsg::Response(resp) => {
                        updater.send(updater::Input::Peers(resp));
                    }
                    MdnsMsg::Timeout(count) if count == timeout_count => {
                        sockets.send_msg(&query, Mode::Any).await;
                        break Mode::Any;
                    }
                    MdnsMsg::Timeout(_) => {}
                    MdnsMsg::SizeUpdate(size) => {
                        swarm_size = size;
                    }
                    MdnsMsg::Update(msg) => {
                        on_update(
                            ctx.me(),
                            &mut discoverer,
                            &service_name,
                            &mut response,
                            &mut announcer,
                            msg,
                        );
                    }
                    MdnsMsg::Announce => announce(&sockets, &response, &mut announcer).await,
                }
            } else {
                return;
            }
        };

        first_query = false;
        timeout_count += 1;

        let me = ctx.me();
        // for fairness: if we have sent and the swarm is large, delay some more
        if has_responded {
            extra_delay = RESPONSE_DELAY * (swarm_size as u32 / cutoff).min(10);
        } else {
            extra_delay = extra_delay.checked_sub(RESPONSE_DELAY).unwrap_or_default();
        }
        let timeout = tokio::spawn(async move {
            // grow the interval from which the randomized part is draw
            // with the swarm size to keep the number of duplicates low
            // goal is "cutoff within 100ms"
            let interval = spread(RESPONSE_DELAY / cutoff, swarm_size);
            let millionth = rng().random_range(0..1_000_000);
            let mut delay = interval / 1_000_000 * millionth;
            delay += extra_delay;
            tracing::debug!(?delay, "waiting to respond");
            tokio::time::sleep(delay).await;
            me.send(MdnsMsg::Timeout(timeout_count));
        });

        let mut heard = Heard::default();
        has_responded = false;
        loop {
            if let ActoInput::Message(msg) = ctx.recv().await {
                match msg {
                    MdnsMsg::Response(resp) => {
                        let answered = heard.add(resp.keys());
                        updater.send(updater::Input::Peers(resp));
                        if answered >= cutoff {
                            timeout.abort();
                            break;
                        }
                    }
                    MdnsMsg::Timeout(count) if count == timeout_count => {
                        if let Some(response) = &response {
                            sockets.send_msg(response, mode).await;
                            has_responded = true;
                            announcer.sent(Instant::now());
                        }
                        break;
                    }
                    MdnsMsg::SizeUpdate(size) => {
                        swarm_size = size;
                    }
                    MdnsMsg::Update(msg) => {
                        on_update(
                            ctx.me(),
                            &mut discoverer,
                            &service_name,
                            &mut response,
                            &mut announcer,
                            msg,
                        );
                    }
                    MdnsMsg::Announce => announce(&sockets, &response, &mut announcer).await,
                    MdnsMsg::QueryV4 => {}
                    MdnsMsg::QueryV6 => {}
                    MdnsMsg::Timeout(_) => {}
                }
            }
        }

        timeout_count += 1;
    }
}

/// Applies an update to our records and schedules an announcement when we
/// become announceable (no response before) or our TXT attributes changed.
fn on_update(
    me: ActoRef<MdnsMsg>,
    discoverer: &mut Discoverer,
    service_name: &Name,
    response: &mut Option<Message>,
    announcer: &mut Announcer,
    msg: guardian::Input,
) {
    let txt = |d: &Discoverer| d.peers.get(&d.peer_id).map(|p| p.txt.clone());
    let txt_before = txt(discoverer);
    let was_announceable = response.is_some();
    *response = update_response(discoverer, service_name, msg);
    if response.is_none() || (was_announceable && txt(discoverer) == txt_before) {
        return;
    }
    if let Some(delay) = announcer.schedule(Instant::now(), jitter()) {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            me.send(MdnsMsg::Announce);
        });
    }
}

/// Sends our current records unsolicited (RFC 6762 §8.3), if we have any.
async fn announce(sockets: &Sockets, response: &Option<Message>, announcer: &mut Announcer) {
    announcer.pending = false;
    if let Some(response) = response {
        tracing::debug!("announcing");
        sockets.send_msg(response, Mode::Any).await;
        announcer.sent(Instant::now());
    }
}

fn make_query(service_name: &Name) -> Message {
    let mut msg = Message::new(0, MessageType::Query, OpCode::Query);
    let mut query = Query::new();
    query.set_query_class(DNSClass::IN);
    query.set_query_type(RecordType::PTR);
    query.set_name(service_name.clone());
    msg.add_query(query);
    msg
}

fn make_response(discoverer: &Discoverer, service_name: &Name) -> Option<Message> {
    if let Some(peer) = discoverer.peers.get(&discoverer.peer_id) {
        let mut msg = Message::new(0, MessageType::Response, OpCode::Query);
        msg.metadata.authoritative = true;

        let my_srv_name = Name::from_str(&discoverer.peer_id)
            .expect("PeerId was checked in spawn()")
            .append_domain(service_name)
            .expect("was checked in spawn()");

        // a standard DNS-SD/RFC 6763 service-type enumeration needs a PTR
        // record under the plain service type (e.g. `_foo._udp.local.`)
        // pointing at each instance's own name - this is the only record
        // that lets a browser with no specific instance name in hand
        // discover "what instances exist" for this service type at all.
        // without it, OS-level Bonjour/mDNS-SD browse APIs that strictly
        // follow the spec (notably Apple's `NWBrowser` on macOS/iOS, and
        // Android's `NsdManager`) never see anything announced by this
        // crate, even though its own receiver (which matches SRV/TXT
        // records directly, with no PTR dependency) discovers peers using
        // this same crate just fine.
        msg.add_answer(Record::from_rdata(
            service_name.clone(),
            ANNOUNCE_TTL_SECS,
            RData::PTR(rdata::PTR(my_srv_name.clone())),
        ));

        let mut srv_map = BTreeMap::new();
        for (ip, port) in &peer.addrs {
            srv_map.entry(*port).or_insert_with(Vec::new).push(*ip);
        }

        for (port, addrs) in srv_map {
            let target = Name::from_str(&format!("{}-{}.local.", discoverer.peer_id, port))
                .expect("PeerId was checked in spawn()");
            msg.add_answer(Record::from_rdata(
                my_srv_name.clone(),
                ANNOUNCE_TTL_SECS,
                RData::SRV(rdata::SRV::new(0, 0, port, target.clone())),
            ));
            for addr in addrs {
                match addr {
                    IpAddr::V4(addr) => {
                        msg.add_additional(Record::from_rdata(
                            target.clone(),
                            ANNOUNCE_TTL_SECS,
                            RData::A(rdata::A::from(addr)),
                        ));
                    }
                    IpAddr::V6(addr) => {
                        msg.add_additional(Record::from_rdata(
                            target.clone(),
                            ANNOUNCE_TTL_SECS,
                            RData::AAAA(rdata::AAAA::from(addr)),
                        ));
                    }
                }
            }
        }
        if !peer.txt.is_empty() {
            let parts = peer
                .txt
                .iter()
                .filter_map(|(k, v)| {
                    if k.is_empty() {
                        None
                    } else {
                        Some(match v {
                            None => k.to_string(),
                            Some(v) => format!("{k}={v}"),
                        })
                    }
                })
                .collect();
            let rdata = TXT::new(parts);
            let record = Record::from_rdata(my_srv_name, ANNOUNCE_TTL_SECS, RData::TXT(rdata));
            msg.add_answer(record);
        }
        Some(msg)
    } else {
        tracing::info!("no addresses for peer, not announcing");
        None
    }
}

fn update_response(
    discoverer: &mut Discoverer,
    service_name: &Name,
    msg: guardian::Input,
) -> Option<Message> {
    match msg {
        guardian::Input::RemoveAll => {
            discoverer.peers.remove(&discoverer.peer_id);
            make_response(discoverer, service_name)
        }
        guardian::Input::RemovePort(port) => {
            if let Some(peers) = discoverer.peers.get_mut(&discoverer.peer_id) {
                peers.addrs.retain(|(_, p)| *p != port);
            }
            make_response(discoverer, service_name)
        }
        guardian::Input::RemoveAddr(addr) => {
            if let Some(peers) = discoverer.peers.get_mut(&discoverer.peer_id) {
                peers.addrs.retain(|(a, _)| *a != addr);
            }
            make_response(discoverer, service_name)
        }
        guardian::Input::AddAddr(port, addrs) => {
            let peer = discoverer
                .peers
                .entry(discoverer.peer_id.clone())
                .or_insert_with(Peer::new);
            for addr in addrs {
                peer.addrs.push((addr, port));
                peer.addrs.sort_unstable();
                peer.addrs.dedup();
            }
            make_response(discoverer, service_name)
        }
        guardian::Input::SetTxt(key, value) => {
            let peer = discoverer
                .peers
                .entry(discoverer.peer_id.clone())
                .or_insert_with(Peer::new);
            peer.txt.insert(key, value);
            make_response(discoverer, service_name)
        }
        guardian::Input::RemoveTxt(key) => {
            if let Some(peer) = discoverer.peers.get_mut(&discoverer.peer_id) {
                let _ = peer.txt.remove(&key);
                make_response(discoverer, service_name)
            } else {
                None
            }
        }
        guardian::Input::AddInterface(_addr) => {
            // Interface changes don't affect the response content
            None
        }
        guardian::Input::RemoveInterface(_addr) => {
            // Interface changes don't affect the response content
            None
        }
    }
}

// Added by Waft: tests for the startup query and announcements (see WAFT.md).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_heard_on_two_networks_counts_once() {
        let mut heard = Heard::default();
        let (a, b) = ("a".to_owned(), "b".to_owned());
        assert_eq!(heard.add([&a].into_iter()), 1);
        assert_eq!(heard.add([&a].into_iter()), 1);
        assert_eq!(heard.add([&b].into_iter()), 2);
    }

    #[test]
    fn a_crowd_makes_no_wait_long() {
        let step = Duration::from_millis(50);
        assert_eq!(spread(step, 4), step * 4);
        assert_eq!(spread(step, usize::MAX), MOST_WAIT);
    }

    const J: Duration = Duration::from_millis(20);

    #[test]
    fn jitter_stays_small() {
        for _ in 0..1000 {
            assert!(STARTUP_JITTER.contains(&jitter()));
        }
    }

    #[test]
    fn first_announcement_waits_only_the_jitter() {
        let mut a = Announcer::default();
        assert_eq!(a.schedule(Instant::now(), J), Some(J));
    }

    #[test]
    fn changes_while_pending_join_the_scheduled_announcement() {
        let mut a = Announcer::default();
        let now = Instant::now();
        assert!(a.schedule(now, J).is_some());
        assert_eq!(a.schedule(now, J), None);
        assert_eq!(a.schedule(now + J, J), None);
    }

    #[test]
    fn announcements_keep_the_cooldown() {
        let mut a = Announcer::default();
        let now = Instant::now();
        a.sent(now);
        let soon = now + Duration::from_millis(50);
        assert_eq!(
            a.schedule(soon, J),
            Some(ANNOUNCE_COOLDOWN - Duration::from_millis(50) + J)
        );
        a.pending = false;
        assert_eq!(a.schedule(now + ANNOUNCE_COOLDOWN * 3, J), Some(J));
    }
}
