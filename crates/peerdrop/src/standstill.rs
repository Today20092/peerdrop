//! Notice that this program itself stood still: a computer that slept or was
//! too busy, or a blocked runtime.

use std::sync::Mutex;
use std::time::Duration;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::Instant;

use n0_future::task::AbortOnDropHandle;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use n0_future::time::Instant;

/// Shorter than the 5 s without a new round trip after which BBR measures it again.
const STILL: Duration = Duration::from_millis(4500);
const TICK: Duration = Duration::from_millis(500);

/// The last one: from when, until when.
static LAST: Mutex<Option<(Instant, Instant)>> = Mutex::new(None);

/// Notices it as long as this lives.
pub(crate) fn watch() -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(n0_future::task::spawn(async {
        loop {
            let from = Instant::now();
            n0_future::time::sleep(TICK).await;
            note(from, Instant::now());
        }
    }))
}

pub(crate) fn note(from: Instant, until: Instant) {
    if until.saturating_duration_since(from) >= STILL {
        *crate::state::lock(&LAST) = Some((from, until));
    }
}

/// Whether the program stood still for most of this time.
pub(crate) fn covers(from: Instant, until: Instant) -> bool {
    let last = *crate::state::lock(&LAST);
    last.is_some_and(|(start, end)| {
        until.min(end).saturating_duration_since(from.max(start)) >= STILL
    })
}

/// Whether so long a silence can be a standstill at all.
pub(crate) fn may_be(from: Instant, until: Instant) -> bool {
    until.saturating_duration_since(from) >= STILL
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_program_that_stood_still_is_noticed() {
        let _watch = watch();
        let start = Instant::now();
        tokio::time::sleep(STILL + TICK).await;
        assert!(!covers(start, Instant::now()), "it only waited");
        let start = Instant::now();
        std::thread::sleep(STILL + TICK);
        tokio::time::sleep(TICK).await;
        assert!(covers(start, Instant::now()));
    }
}
