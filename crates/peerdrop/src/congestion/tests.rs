use std::any::Any;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use noq_proto::congestion::{Bbr3Config, Controller, ControllerFactory};
use noq_proto::{
    ClientConfig, Connection, DatagramEvent, Endpoint, RttEstimator, ServerConfig, TransportConfig,
};
use rustls::RootCertStore;
use rustls::pki_types::PrivatePkcs8KeyDer;

use super::IdleBbr;

const RTT: Duration = Duration::from_millis(20);
const MTU: u16 = 1200;

#[test]
fn idle_pings_leave_startup_pacing_for_the_file() {
    let mut now = Instant::now();
    let rtt = initial_rtt(now);
    let mut stock = Arc::new(Bbr3Config::default()).build(now, MTU);
    let mut wrapped = crate::v2::congestion().build(now, MTU);
    let startup = stock.metrics().pacing_rate.unwrap();

    let mut pn = 0;
    for _ in 0..10 {
        pn += 1;
        for cc in [&mut stock, &mut wrapped] {
            cc.on_packet_sent(now, 40, pn);
            cc.on_ack(now + RTT, now, 40, pn, true, &rtt);
            cc.on_end_acks(now + RTT, 0, true, Some(pn));
        }
        now += Duration::from_millis(200);
    }
    // Stock BBR can hit the plateau here or enter ProbeRTT two rounds in
    // and count the first payload ACK as the third round without growth.
    assert!(stock.metrics().pacing_rate.unwrap() < startup);
    assert_eq!(wrapped.metrics().pacing_rate.unwrap(), startup);
    let idle = wrapped.metrics().bandwidth_estimate.unwrap();

    // A steady burst must still teach BBR the path rate and end startup.
    for _ in 0..6 {
        let burst = pn + 1..=pn + 10;
        for packet in burst.clone() {
            wrapped.on_packet_sent(now, MTU, packet);
        }
        for packet in burst {
            wrapped.on_ack(now + RTT, now, MTU.into(), packet, false, &rtt);
        }
        pn += 10;
        wrapped.on_end_acks(now + RTT, 0, false, Some(pn));
        now += RTT;
    }
    assert!(wrapped.metrics().bandwidth_estimate.unwrap() > idle);
    let bulk = wrapped.metrics().pacing_rate.unwrap();
    assert!(stock.metrics().pacing_rate.unwrap() < bulk && bulk < startup);
}

#[test]
fn lost_pings_leave_startup_pacing_for_the_file() {
    let mut now = Instant::now();
    let rtt = initial_rtt(now);
    let mut cc = crate::v2::congestion().build(now, MTU);
    let startup = cc.metrics().pacing_rate.unwrap();
    let mut pn = 0;
    for ping in 0..100 {
        // One in ten is lost. The ACK of its probe arrives before QUIC says so.
        let lost = (ping % 10 == 0).then(|| {
            pn += 1;
            cc.on_packet_sent(now, 40, pn);
            now += RTT * 3;
            pn
        });
        pn += 1;
        cc.on_packet_sent(now, 40, pn);
        cc.on_ack(now + RTT, now, 40, pn, true, &rtt);
        cc.on_end_acks(now + RTT, lost.map_or(0, |_| 40), true, Some(pn));
        if let Some(lost) = lost {
            cc.on_packet_lost(40, lost, now + RTT);
            cc.on_congestion_event(now + RTT, now - RTT * 3, false, false, 40, lost);
        }
        now += Duration::from_millis(200);
    }
    assert_eq!(cc.metrics().pacing_rate.unwrap(), startup);
}

#[test]
fn renew_only_once_the_path_has_drained() {
    let now = Instant::now();
    let replay = |in_flight, limited, largest, signal: fn(&mut dyn Controller, Instant)| {
        let capture = Capture::default();
        let mut cc = wrap(capture.clone_box(), now);
        cc.on_end_acks(now, in_flight, limited, largest);
        assert_eq!(capture.batches.load(Ordering::Relaxed), 1);
        signal(&mut cc, now);
        // QUIC can migrate the path between the ACK and the next send.
        let mut moved = cc.clone_box();
        moved.on_packet_sent(now + RTT, MTU, 2);
        moved.on_packet_sent(now + RTT, MTU, 3);
        capture.batches.load(Ordering::Relaxed) - 1
    };
    let none = |_: &mut dyn Controller, _: Instant| {};
    assert_eq!(replay(0, true, Some(1), none), 1);
    assert_eq!(replay(1, true, Some(1), none), 0);
    assert_eq!(replay(0, false, Some(1), none), 0);
    assert_eq!(replay(0, true, None, none), 0);
    // Bytes that are lost have left the path too. An ACK-only packet has none.
    let after_loss = |signal| replay(MTU.into(), true, Some(1), signal);
    assert_eq!(after_loss(|cc, now| cc.on_packet_lost(0, 0, now)), 0);
    assert_eq!(after_loss(|cc, now| cc.on_packet_lost(MTU - 1, 0, now)), 0);
    assert_eq!(after_loss(|cc, now| cc.on_packet_lost(MTU, 0, now)), 1);
}

#[test]
fn ecn_reaches_the_controller_before_its_packet_record_expires() {
    let now = Instant::now();
    let capture = Capture::default();
    let mut cc = wrap(capture.clone_box(), now);
    cc.on_packet_sent(now, MTU, 7);
    cc.on_end_acks(now + RTT, 0, true, Some(7));
    cc.on_congestion_event(now + RTT, now, false, true, 0, 7);
    cc.on_packet_sent(now + RTT * 2, MTU, 8);
    // BBR saw the mark after one batch of ACKs, before the renewal made it two.
    assert_eq!(capture.ecn.get(), Some(&(1, 7)));
    assert_eq!(capture.batches.load(Ordering::Relaxed), 2);
}

#[test]
fn persistent_loss_and_recovery_keep_the_same_window_as_bbr() {
    let now = Instant::now();
    let rtt = initial_rtt(now);
    let mut stock = Arc::new(Bbr3Config::default()).build(now, MTU);
    let mut wrapped = wrap(stock.clone_box(), now);
    let original = stock.window();
    for cc in [&mut *stock, &mut wrapped as &mut dyn Controller] {
        cc.on_packet_sent(now, MTU, 1);
        cc.on_ack(now + RTT, now, MTU.into(), 1, true, &rtt);
        cc.on_end_acks(now + RTT, 0, true, Some(1));
        cc.on_congestion_event(now + RTT, now, true, false, MTU.into(), 1);
    }
    assert!(stock.window() < original);
    assert_eq!(wrapped.window(), stock.window());
    for cc in [&mut *stock, &mut wrapped as &mut dyn Controller] {
        cc.on_spurious_congestion_event();
        cc.on_packet_sent(now + RTT * 2, MTU, 2);
        cc.on_ack(now + RTT * 3, now + RTT * 2, MTU.into(), 2, false, &rtt);
        cc.on_end_acks(now + RTT * 3, 0, false, Some(2));
    }
    assert_eq!(wrapped.window(), stock.window());
    assert_eq!(wrapped.metrics().pacing_rate, stock.metrics().pacing_rate);
}

fn wrap(inner: Box<dyn Controller>, now: Instant) -> IdleBbr {
    IdleBbr {
        inner,
        pending: None,
        mtu: MTU,
        last: now,
        silence: None,
    }
}

/// One test, as there is one last standstill for the process. Its time is far
/// ahead, so that no other test lives through it.
#[test]
fn a_standstill_begins_again_and_a_silent_network_does_not() {
    let start = Instant::now() + Duration::from_secs(3600);
    let rtt = initial_rtt(start);
    let woke = start + RTT + Duration::from_secs(5);
    let window = |cc: &mut dyn Controller| {
        for pn in 1..=10 {
            cc.on_packet_sent(start, MTU, pn);
        }
        for pn in 1..=10 {
            cc.on_ack(woke, start, MTU.into(), pn, false, &rtt);
            cc.on_end_acks(woke, u64::from(MTU) * (10 - pn), false, Some(pn));
        }
        cc.window()
    };
    let mut stock = Arc::new(Bbr3Config::default()).build(start, MTU);
    let went_on = window(&mut *stock);
    assert!(went_on > stock.initial_window());
    let mut ours = crate::v2::congestion().build(start, MTU);
    assert_eq!(window(&mut *ours), went_on, "only the network was silent");

    crate::standstill::note(start + RTT, woke);
    ours.on_packet_sent(woke, MTU, 11);
    assert_eq!(ours.window(), ours.initial_window(), "noticed late");
    let mut ours = crate::v2::congestion().build(start, MTU);
    assert_eq!(window(&mut *ours), ours.initial_window());
}

// RttEstimator has a private constructor. Copy it from the first ACK of an
// in-memory handshake, before QUIC updates the configured initial RTT.
fn initial_rtt(now: Instant) -> RttEstimator {
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let mut roots = RootCertStore::empty();
    roots.add(identity.cert.der().clone()).unwrap();
    let server = ServerConfig::with_single_cert(vec![identity.cert.into()], key.into()).unwrap();
    let mut client = ClientConfig::with_root_certificates(Arc::new(roots)).unwrap();
    let capture = Arc::new(Capture::default());
    let mut transport = TransportConfig::default();
    transport
        .initial_rtt(RTT)
        .congestion_controller_factory(capture.clone());
    client.transport_config(Arc::new(transport));

    let mut caller = Endpoint::new(Arc::default(), None, false);
    let mut host = Endpoint::new(Arc::default(), Some(Arc::new(server)), false);
    let addr = SocketAddr::from(([127, 0, 0, 1], 4433));
    let (_, mut outgoing) = caller.connect(now, client, addr, "localhost").unwrap();
    let deliver = |from: &mut Connection, to: &mut Endpoint, source: SocketAddr, at: Instant| {
        let mut buf = Vec::new();
        let tx = from.poll_transmit(at, NonZeroUsize::MIN, &mut buf).unwrap();
        to.handle(
            at + RTT / 2,
            source.into(),
            tx.ecn,
            (&buf[..tx.size]).into(),
            &mut Vec::new(),
        )
        .unwrap()
    };
    let peer = SocketAddr::from(([127, 0, 0, 1], 4434));
    let DatagramEvent::NewConnection(incoming) = deliver(&mut outgoing, &mut host, peer, now)
    else {
        panic!("expected a client Initial");
    };
    let (_, mut accepted) = host
        .accept(incoming, now + RTT / 2, &mut Vec::new(), None)
        .unwrap();
    let DatagramEvent::ConnectionEvent(_, ack) =
        deliver(&mut accepted, &mut caller, addr, now + RTT / 2)
    else {
        panic!("expected the server's first ACK");
    };
    outgoing.handle_event(ack);
    *capture.rtt.get().unwrap()
}

#[derive(Clone, Debug, Default)]
struct Capture {
    rtt: Arc<OnceLock<RttEstimator>>,
    batches: Arc<AtomicUsize>,
    ecn: Arc<OnceLock<(usize, u64)>>,
}

impl ControllerFactory for Capture {
    fn build(self: Arc<Self>, _: Instant, _: u16) -> Box<dyn Controller> {
        self.clone_box()
    }
}

impl Controller for Capture {
    fn on_ack(&mut self, _: Instant, _: Instant, _: u64, _: u64, _: bool, rtt: &RttEstimator) {
        self.rtt.get_or_init(|| *rtt);
    }
    fn on_end_acks(&mut self, _: Instant, _: u64, _: bool, _: Option<u64>) {
        self.batches.fetch_add(1, Ordering::Relaxed);
    }
    fn on_congestion_event(
        &mut self,
        _: Instant,
        _: Instant,
        persistent: bool,
        ecn: bool,
        lost: u64,
        pn: u64,
    ) {
        if ecn && !persistent && lost == 0 {
            self.ecn
                .get_or_init(|| (self.batches.load(Ordering::Relaxed), pn));
        }
    }
    fn on_mtu_update(&mut self, _: u16) {}
    fn window(&self) -> u64 {
        self.initial_window()
    }
    fn initial_window(&self) -> u64 {
        12_000
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }
    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
