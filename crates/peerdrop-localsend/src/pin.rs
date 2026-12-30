//! What a stranger may try only so often: wrong PINs, and offers that end
//! without a yes.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use hyper::StatusCode;

/// From one address, as many wrong PINs as LocalSend allows.
const PER_ADDRESS: usize = 3;
/// From all addresses together: an address is cheap to change.
const IN_ALL: usize = 20;
/// How long one counts.
const LOCK: Duration = Duration::from_secs(10 * 60);

/// What still counts, at most [`IN_ALL`] while [`Tries::locked`] is asked first.
#[derive(Default)]
pub(crate) struct Tries(Vec<(IpAddr, Instant)>);

impl Tries {
    /// Whether `ip` is shut out for now.
    pub(crate) fn locked(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.0.retain(|(_, at)| now.duration_since(*at) < LOCK);
        let here = self.0.iter().filter(|(from, _)| *from == ip).count();
        here >= PER_ADDRESS || self.0.len() >= IN_ALL
    }

    pub(crate) fn add(&mut self, ip: IpAddr, now: Instant) {
        self.0.push((ip, now));
    }

    /// Whether `ip` may offer something with what it `given`. Nothing is counted
    /// while it is locked, so the lock ends.
    pub(crate) fn check(
        &mut self,
        ip: IpAddr,
        required: &str,
        given: Option<&str>,
        now: Instant,
    ) -> Result<(), StatusCode> {
        if self.locked(ip, now) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        // A sender asks without one first, which is no try.
        let given = given.ok_or(StatusCode::UNAUTHORIZED)?;
        // Digests, compared in constant time.
        if blake3::hash(given.as_bytes()) == blake3::hash(required.as_bytes()) {
            self.0.retain(|(from, _)| *from != ip);
            Ok(())
        } else {
            self.add(ip, now);
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_tries_lock_an_address_then_everybody_and_run_out() {
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let wrong = Err(StatusCode::UNAUTHORIZED);
        let locked = Err(StatusCode::TOO_MANY_REQUESTS);
        let now = Instant::now();
        let mut tries = Tries::default();
        let mut try_ = |from, given, at| tries.check(from, "1234", given, at);

        for _ in 0..10 {
            assert_eq!(try_(ip(1), None, now), wrong, "asking counts for nothing");
        }
        for _ in 0..PER_ADDRESS {
            assert_eq!(try_(ip(1), Some("0000"), now), wrong);
        }
        // Locked, also with the right one. Another address is not.
        assert_eq!(try_(ip(1), Some("1234"), now), locked);
        assert_eq!(try_(ip(2), Some("1234"), now), Ok(()));
        for n in 0..IN_ALL - PER_ADDRESS {
            assert_eq!(try_(ip(10 + n as u8), Some("0000"), now), wrong);
        }
        assert_eq!(try_(ip(99), Some("1234"), now), locked);
        assert_eq!(try_(ip(99), None, now), locked);
        assert_eq!(tries.0.len(), IN_ALL, "bounded");
        let later = now + LOCK;
        assert_eq!(tries.check(ip(1), "1234", Some("1234"), later), Ok(()));
        assert!(tries.0.is_empty());
    }
}
