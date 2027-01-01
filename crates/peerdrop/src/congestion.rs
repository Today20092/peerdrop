//! Keep BBR from treating idle keep-alives, or a standstill of this program, as
//! the capacity of the path.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::Instant;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use n0_future::time::Instant;
use noq_proto::RttEstimator;
use noq_proto::congestion::{Bbr3Config, Controller, ControllerFactory, ControllerMetrics};

use crate::standstill;

#[derive(Debug)]
pub(crate) struct IdleAware;

impl ControllerFactory for IdleAware {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(IdleBbr {
            inner: fresh(now, current_mtu),
            pending: None,
            mtu: current_mtu,
            last: now,
            silence: None,
        })
    }
}

fn fresh(now: Instant, mtu: u16) -> Box<dyn Controller> {
    Arc::new(Bbr3Config::default()).build(now, mtu)
}

#[derive(Debug)]
struct IdleBbr {
    inner: Box<dyn Controller>,
    /// The last app-limited ACK: its time, the bytes still in flight, its packet.
    pending: Option<(Instant, u64, u64)>,
    mtu: u16,
    /// When a packet last went out or was acknowledged.
    last: Instant,
    /// The last long time without one.
    silence: Option<(Instant, Instant)>,
}

impl IdleBbr {
    /// Begins again like a new connection when this program stood still (#488).
    /// BBR would measure the round trip after it, with 4 packets on their way,
    /// and in the first seconds of a connection take that for a full path.
    fn hear(&mut self, now: Instant) {
        if standstill::may_be(self.last, now) {
            self.silence = Some((self.last, now));
        }
        self.last = now;
        // The watch can notice it a little later than the first packet.
        if let Some((from, until)) = self.silence {
            if standstill::covers(from, until) {
                self.silence = None;
                self.pending = None;
                self.inner = fresh(now, self.mtu);
            } else if standstill::may_be(until, now) {
                // Only the network was silent. Stop asking for each packet.
                self.silence = None;
            }
        }
    }
}

impl Controller for IdleBbr {
    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest: Option<u64>,
    ) {
        self.inner.on_end_acks(now, in_flight, app_limited, largest);
        // In noq-proto 1.6 and 1.7, expiring an old app-limited mark skips its renewal.
        self.pending = largest
            .filter(|_| app_limited)
            .map(|pn| (now, in_flight, pn));
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, pn: u64) {
        self.hear(now);
        // Renew only after loss and ECN processing have used the ACK's packet record.
        if let Some((acked, 0, last)) = self.pending.take() {
            self.inner.on_end_acks(acked, 0, true, Some(last));
        }
        self.inner.on_packet_sent(now, bytes, pn);
    }

    fn on_sent(&mut self, now: Instant, bytes: u64, largest_pn: u64) {
        self.inner.on_sent(now, bytes, largest_pn);
    }

    fn on_cwnd_limited(&mut self) {
        self.inner.on_cwnd_limited();
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        pn: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.hear(now);
        self.inner.on_ack(now, sent, bytes, pn, app_limited, rtt);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        persistent: bool,
        ecn: bool,
        lost: u64,
        largest: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, persistent, ecn, lost, largest);
    }

    fn on_packet_lost(&mut self, bytes: u16, pn: u64, now: Instant) {
        // A lost keep-alive leaves the path as idle as an acknowledged one.
        if let Some((_, in_flight, _)) = &mut self.pending {
            *in_flight = in_flight.saturating_sub(bytes.into());
        }
        self.inner.on_packet_lost(bytes, pn, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.inner.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = new_mtu;
        self.inner.on_mtu_update(new_mtu);
    }

    fn on_ack_frequency_update(&mut self, threshold: u64, max_delay: Duration) {
        self.inner.on_ack_frequency_update(threshold, max_delay);
    }

    fn window(&self) -> u64 {
        self.inner.window()
    }

    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            pending: self.pending,
            mtu: self.mtu,
            last: self.last,
            silence: self.silence,
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[allow(clippy::unwrap_used)]
mod tests;
