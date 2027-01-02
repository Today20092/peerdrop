//! What a stranger may do only so often.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::lock;

/// Questions of one address that end without a yes.
const PER_ADDRESS: usize = 3;
/// From all addresses together, since an address is cheap to change: past this,
/// one more each `LOCK / IN_ALL`.
const IN_ALL: usize = 20;
/// How long one counts.
const LOCK: Duration = Duration::from_secs(10 * 60);
const SPACING: Duration = Duration::from_secs(LOCK.as_secs() / IN_ALL as u64);

/// Questions that ended without a yes and still count.
#[derive(Default)]
pub(crate) struct Tries(Vec<(IpAddr, Instant)>);

impl Tries {
    /// Whether `ip` is shut out for now. Nothing is counted meanwhile, so the
    /// lock ends.
    pub(crate) fn locked(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.0.retain(|(_, at)| now.duration_since(*at) < LOCK);
        let here = self.0.iter().filter(|(from, _)| *from == ip).count();
        let just_now = |(_, at): &(IpAddr, Instant)| now.duration_since(*at) < SPACING;
        here >= PER_ADDRESS || self.0.len() >= IN_ALL && self.0.last().is_some_and(just_now)
    }

    pub(crate) fn forget(&mut self, ip: IpAddr) {
        self.0.retain(|(from, _)| *from != ip);
    }

    pub(crate) fn add(&mut self, ip: IpAddr, now: Instant) {
        self.0.push((ip, now));
    }
}

const WINDOW: Duration = Duration::from_secs(5);

/// What each address did within [`WINDOW`].
#[derive(Default)]
pub(crate) struct Recent(Vec<(IpAddr, Instant)>);

impl Recent {
    /// Whether `ip` may do it once more, which then counts.
    pub(crate) fn take(&mut self, ip: IpAddr, most: usize, now: Instant) -> bool {
        self.0.retain(|(_, at)| now.duration_since(*at) < WINDOW);
        let free = self.0.iter().filter(|(from, _)| *from == ip).count() < most;
        if free {
            self.0.push((ip, now));
        }
        free
    }
}

/// How many connections each address has.
#[derive(Default, Clone)]
pub(crate) struct Slots(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One of them, until it is dropped.
pub(crate) struct Slot(Slots, IpAddr);

impl Slots {
    pub(crate) fn take(&self, ip: IpAddr, most: usize) -> Option<Slot> {
        let mut map = lock(&self.0);
        let n = map.entry(ip).or_insert(0);
        if *n >= most {
            return None;
        }
        *n += 1;
        Some(Slot(self.clone(), ip))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut map = lock(&self.0.0);
        if let Some(n) = map.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, n])
    }

    #[test]
    fn questions_without_a_yes_lock_an_address_then_slow_everybody_and_run_out() {
        let now = Instant::now();
        let mut tries = Tries::default();
        for _ in 0..PER_ADDRESS {
            assert!(!tries.locked(ip(1), now));
            tries.add(ip(1), now);
        }
        assert!(tries.locked(ip(1), now));
        assert!(!tries.locked(ip(2), now));
        for n in PER_ADDRESS..IN_ALL {
            tries.add(ip(10 + n as u8), now);
        }
        assert!(tries.locked(ip(2), now), "everybody");
        assert!(!tries.locked(ip(2), now + SPACING), "one more each while");
        assert!(tries.locked(ip(1), now + SPACING), "its own three");
        tries.forget(ip(1));
        assert!(!tries.locked(ip(1), now));
        tries.add(ip(1), now);
        assert!(!tries.locked(ip(1), now + LOCK));
        assert!(tries.0.is_empty());
    }

    #[test]
    fn an_address_has_so_many_slots_and_so_many_calls() {
        let slots = Slots::default();
        let held: Vec<_> = (0..2).map(|_| slots.take(ip(1), 2)).collect();
        assert!(held.iter().all(Option::is_some));
        assert!(slots.take(ip(1), 2).is_none());
        assert!(slots.take(ip(2), 2).is_some());
        drop(held);
        assert!(lock(&slots.0).is_empty());

        let now = Instant::now();
        let mut recent = Recent::default();
        assert!(recent.take(ip(1), 1, now));
        assert!(!recent.take(ip(1), 1, now));
        assert!(recent.take(ip(2), 1, now));
        assert!(recent.take(ip(1), 1, now + WINDOW));
    }
}
