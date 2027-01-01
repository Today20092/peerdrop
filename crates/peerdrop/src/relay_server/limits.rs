//! The limits of a relay that iroh does not have: a rate for all traffic
//! together, and a cap on the bytes of a day or a month.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use super::EndpointId;

/// Seconds since 1970. Tests give their own.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| crate::now_ms() / 1000)
}

/// How long a data cap counts before it starts again, in UTC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Period {
    /// Reset at midnight UTC.
    Day,
    /// Reset at midnight UTC on the first day of each month.
    #[default]
    Month,
}

/// Days since 1970 of the first day of a month. Months count from 0.
fn first_day(year: i64, month: i64) -> i64 {
    // Howard Hinnant's days_from_civil, for the first of a month.
    let (y, m) = if month < 2 {
        (year - 1, month + 10)
    } else {
        (year, month - 2)
    };
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let of_year = (153 * m + 2) / 5;
    let day = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + day - 719_468
}

impl Period {
    /// A number for the period that `now` is in, and the second it ends.
    fn at(self, now: u64) -> (u64, u64) {
        let days = now / 86_400;
        match self {
            Self::Day => (days, (days + 1) * 86_400),
            Self::Month => {
                // The year and month of `days`, from Hinnant's civil_from_days.
                let z = days as i64 + 719_468;
                let era = z.div_euclid(146_097);
                let of_era = z.rem_euclid(146_097);
                let year_of_era =
                    (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
                let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
                let m = (5 * of_year + 2) / 153;
                let (year, month) = match m {
                    0..=9 => (year_of_era + era * 400, m + 2),
                    _ => (year_of_era + era * 400 + 1, m - 10),
                };
                let months = year * 12 + month;
                let next = first_day((months + 1) / 12, (months + 1) % 12);
                (months as u64, next as u64 * 86_400)
            }
        }
    }
}

/// A rate for everything that takes from it, together.
#[derive(Debug)]
pub struct Bucket {
    rate: Option<f64>,
    burst: f64,
    /// The bytes that may go now, which is less than nothing while the last
    /// ones are still paid for, and when that was counted.
    state: Mutex<(f64, Instant)>,
}

impl Bucket {
    /// `rate` is bytes per second; `None` is no limit.
    pub fn new(rate: Option<u64>) -> Self {
        Self::with_burst(rate, rate.unwrap_or(0))
    }

    pub(super) fn with_burst(rate: Option<u64>, burst: u64) -> Self {
        let burst = burst as f64;
        Self {
            rate: rate.map(|rate| rate.max(1) as f64),
            burst,
            state: Mutex::new((burst, Instant::now())),
        }
    }

    fn replenished(&self) -> bool {
        let (bytes, last) = *self.state.lock().unwrap_or_else(|e| e.into_inner());
        bytes + last.elapsed().as_secs_f64() * self.rate.unwrap_or_default() >= self.burst
    }

    /// Returns once `bytes` may go.
    pub async fn take(&self, bytes: usize) {
        if let Some(wait) = self.charge(bytes) {
            tokio::time::sleep(wait).await;
        }
    }

    /// Takes `bytes` at once. What they are over the rate, the next ones wait
    /// for: gives how long.
    pub(super) fn charge(&self, bytes: usize) -> Option<Duration> {
        let rate = self.rate?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let filled = state.0 + now.duration_since(state.1).as_secs_f64() * rate;
        *state = (filled.min(self.burst) - bytes as f64, now);
        (state.0 < 0.0).then(|| Duration::from_secs_f64(-state.0 / rate))
    }

    /// Whether nothing is still to be paid for.
    pub(super) fn ready(&self) -> bool {
        self.charge(0).is_none()
    }
}

/// TLS and HTTP setup use the aggregate allowance. Only an admitted socket has an ID.
pub(super) type Incoming = OnceLock<Arc<Bucket>>;

/// Only headers survive iroh's HTTP upgrade. Always replace the client's value.
pub(super) const SOCKET: &str = "x-peerdrop-internal-socket";

pub(super) struct DeviceRates {
    rate: u64,
    limit: usize,
    serial: u64,
    pending: HashMap<http::HeaderValue, Weak<Incoming>>,
    devices: HashMap<EndpointId, Arc<Bucket>>,
}

impl DeviceRates {
    pub(super) fn new(rate: u64, connections: usize) -> Self {
        Self {
            rate,
            limit: connections.saturating_add(super::front::CONNECTIONS),
            serial: 0,
            pending: HashMap::new(),
            devices: HashMap::new(),
        }
    }

    pub(super) fn identify(&mut self, incoming: &Arc<Incoming>) -> http::HeaderValue {
        // Prune before the map would grow: the limit itself may be unbounded.
        if self.pending.len() >= self.pending.capacity() {
            self.pending.retain(|_, socket| socket.strong_count() > 0);
        }
        self.serial += 1;
        let key = http::HeaderValue::from(self.serial);
        self.pending.insert(key.clone(), Arc::downgrade(incoming));
        key
    }

    pub(super) fn admit(&mut self, headers: &http::HeaderMap, id: EndpointId) -> Option<()> {
        let socket = self.pending.remove(headers.get(SOCKET)?)?.upgrade()?;
        if self.devices.len() >= self.limit.min(self.devices.capacity())
            && !self.devices.contains_key(&id)
        {
            // Keep rate debt across reconnects, but never accumulate unbounded IDs.
            self.devices
                .retain(|_, bucket| Arc::strong_count(bucket) > 1 || !bucket.replenished());
            if self.devices.len() >= self.limit {
                return None;
            }
        }
        let bucket = self
            .devices
            .entry(id)
            .or_insert_with(|| Arc::new(Bucket::with_burst(Some(self.rate), self.rate / 10)));
        socket.set(bucket.clone()).ok()
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Counted {
    period: u64,
    bytes: u64,
    /// The days since 1970, and the bytes of address discovery on this one.
    /// A file from before there was any has neither.
    #[serde(default)]
    day: u64,
    #[serde(default)]
    discovery: u64,
}

/// The bytes carried in the current period, and whether its cap is reached.
pub struct Usage {
    cap: Option<u64>,
    period: Period,
    clock: Clock,
    counted: Mutex<Counted>,
    /// Counts up each time the cap is reached, for the connections to end.
    full: watch::Sender<u64>,
}

impl Usage {
    pub(super) fn new(cap: Option<u64>, period: Period, clock: Clock) -> Self {
        let counted = Counted {
            period: period.at(clock()).0,
            ..Counted::default()
        };
        Self {
            cap,
            period,
            clock,
            counted: Mutex::new(counted),
            full: watch::Sender::new(0),
        }
    }

    /// The count of the current period, with a new period started if it is time.
    fn now(&self) -> std::sync::MutexGuard<'_, Counted> {
        let mut counted = self.counted.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.clock)();
        let (period, day) = (self.period.at(now).0, Period::Day.at(now).0);
        if counted.period != period {
            (counted.period, counted.bytes) = (period, 0);
        }
        if counted.day != day {
            (counted.day, counted.discovery) = (day, 0);
        }
        counted
    }

    /// Whether traffic may pass now.
    pub fn open(&self) -> bool {
        let bytes = self.now().bytes;
        self.cap.is_none_or(|cap| bytes < cap)
    }

    /// Counts bytes that pass. `false`: the cap is reached with them, and
    /// every connection ends.
    pub(super) fn add(&self, bytes: usize) -> bool {
        let mut counted = self.now();
        let before = counted.bytes;
        counted.bytes = before.saturating_add(bytes as u64);
        let Some(cap) = self.cap else {
            return true;
        };
        if counted.bytes >= cap && before < cap {
            self.full.send_modify(|times| *times += 1);
        }
        counted.bytes < cap
    }

    /// Counts bytes of address discovery, which are part of all.
    pub(super) fn add_discovery(&self, bytes: usize) {
        let mut counted = self.now();
        counted.discovery = counted.discovery.saturating_add(bytes as u64);
        drop(counted);
        self.add(bytes);
    }

    /// Whether address discovery has something left today. It gets a twentieth
    /// of the cap, spread over the days of the period: no flood of datagrams
    /// uses up the cap, and one bad day ends at midnight.
    pub(super) fn discovery_open(&self) -> bool {
        let Some(cap) = self.cap else {
            return true;
        };
        let days = match self.period {
            Period::Day => 1,
            Period::Month => {
                let (month, next) = self.period.at((self.clock)());
                let first = first_day((month / 12) as i64, (month % 12) as i64);
                next / 86_400 - first as u64
            }
        };
        let counted = self.now();
        counted.bytes < cap && counted.discovery < cap / 20 / days
    }

    /// Changes each time the cap is reached.
    pub(super) fn full(&self) -> watch::Receiver<u64> {
        self.full.subscribe()
    }

    /// The bytes of this period, the second it ends, and what is left of the cap.
    pub fn state(&self) -> (u64, u64, Option<u64>) {
        let bytes = self.now().bytes;
        let ends = self.period.at((self.clock)()).1;
        (bytes, ends, self.cap.map(|cap| cap.saturating_sub(bytes)))
    }

    /// Takes up the count that an earlier run kept, if it is of this period.
    pub fn load(&self, file: &Path) -> std::io::Result<()> {
        let kept: Counted = serde_json::from_slice(&std::fs::read(file)?)?;
        let mut counted = self.now();
        if kept.period == counted.period {
            counted.bytes = counted.bytes.max(kept.bytes);
        }
        if kept.day == counted.day {
            counted.discovery = counted.discovery.max(kept.discovery);
        }
        Ok(())
    }

    /// Save to a dedicated file in a private directory. Replaces its .tmp sibling.
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let counted = *self.now();
        let text = serde_json::to_vec(&counted).map_err(std::io::Error::from)?;
        let temporary = file.with_extension("tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(temporary, file)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// 1970 was a Thursday; these are the firsts of some months.
    const JAN_2026: u64 = 1_767_225_600;
    const FEB_2024: u64 = 1_706_745_600;
    const MAR_2024: u64 = 1_709_251_200;
    const DEC_2026: u64 = 1_796_083_200;

    #[test]
    fn a_month_ends_with_the_month() {
        assert_eq!(Period::Month.at(FEB_2024).1, MAR_2024);
        assert_eq!(Period::Month.at(MAR_2024 - 1).1, MAR_2024);
        assert_eq!(Period::Month.at(DEC_2026).1, DEC_2026 + 31 * 86_400);
        assert_eq!(Period::Month.at(JAN_2026 - 1).1, JAN_2026);
        let (december, january) = (
            Period::Month.at(JAN_2026 - 1).0,
            Period::Month.at(JAN_2026).0,
        );
        assert_eq!(december + 1, january);
        assert_eq!(Period::Month.at(0), (1970 * 12, 31 * 86_400));
    }

    #[test]
    fn a_day_ends_at_midnight() {
        assert_eq!(
            Period::Day.at(JAN_2026 + 5),
            (JAN_2026 / 86_400, JAN_2026 + 86_400)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_does_not_grant_a_new_burst() {
        let mut rates = DeviceRates::new(1000, 1);
        rates.limit = 1;
        let id = iroh::SecretKey::generate().public();
        let first = Arc::new(Incoming::default());
        let mut headers = http::HeaderMap::new();
        headers.insert(SOCKET, rates.identify(&first));
        rates.admit(&headers, id).unwrap();
        first.get().unwrap().take(100).await;
        drop(first);

        let second = Arc::new(Incoming::default());
        headers.insert(SOCKET, rates.identify(&second));
        let other = iroh::SecretKey::generate().public();
        assert!(rates.admit(&headers, other).is_none());
        headers.insert(SOCKET, rates.identify(&second));
        rates.admit(&headers, id).unwrap();
        let start = Instant::now();
        second.get().unwrap().take(100).await;
        assert!(start.elapsed() >= Duration::from_millis(100));
        drop(second);

        tokio::time::advance(Duration::from_millis(101)).await;
        let replacement = Arc::new(Incoming::default());
        headers.insert(SOCKET, rates.identify(&replacement));
        assert!(rates.admit(&headers, other).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn ended_connections_are_forgotten_without_a_connection_limit() {
        let mut rates = DeviceRates::new(1000, usize::MAX);
        let mut headers = http::HeaderMap::new();
        for _ in 0..1000 {
            rates.identify(&Arc::new(Incoming::default()));
            let admitted = Arc::new(Incoming::default());
            headers.insert(SOCKET, rates.identify(&admitted));
            let id = iroh::SecretKey::generate().public();
            rates.admit(&headers, id).unwrap();
        }
        assert!(rates.pending.len() < 100, "{}", rates.pending.len());
        assert!(rates.devices.len() < 100, "{}", rates.devices.len());
    }

    #[tokio::test(start_paused = true)]
    async fn a_bucket_keeps_its_rate_for_all_takers() {
        let bucket = Arc::new(Bucket::new(Some(1000)));
        let start = Instant::now();
        let takers = (0..5).map(|_| {
            let bucket = bucket.clone();
            tokio::spawn(async move {
                for _ in 0..10 {
                    bucket.take(100).await;
                }
            })
        });
        for taker in takers.collect::<Vec<_>>() {
            taker.await.unwrap();
        }
        // 5000 bytes at 1000 a second, of which the first second's go at once.
        let took = start.elapsed().as_secs_f64();
        assert!((3.9..=4.1).contains(&took), "{took}");
        let free = Bucket::new(None);
        free.take(usize::MAX).await;
        assert!(start.elapsed().as_secs_f64() < 4.2);
    }

    #[test]
    fn a_cap_refuses_and_admits_again_in_the_next_period() {
        let now = Arc::new(AtomicU64::new(JAN_2026 + 100));
        let clock: Clock = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        let usage = Usage::new(Some(1000), Period::Day, clock);
        let full = usage.full();
        assert!(usage.open() && usage.add(600));
        assert_eq!(usage.state(), (600, JAN_2026 + 86_400, Some(400)));
        assert!(!usage.add(400), "the cap is reached");
        assert!(!usage.open() && full.has_changed().unwrap());
        assert_eq!(usage.state().2, Some(0));
        now.store(JAN_2026 + 86_400, Ordering::Relaxed);
        assert!(usage.open(), "a new day");
        assert_eq!(usage.state(), (0, JAN_2026 + 2 * 86_400, Some(1000)));
    }

    #[test]
    fn a_count_survives_a_restart_within_its_period() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("usage.json");
        let clock: Clock = Arc::new(|| JAN_2026);
        let usage = Usage::new(Some(1000), Period::Month, clock.clone());
        usage.add(700);
        usage.save(&file).unwrap();
        let again = Usage::new(Some(1000), Period::Month, clock);
        again.load(&file).unwrap();
        assert_eq!(again.state().0, 700);
        let later = Usage::new(Some(1000), Period::Month, Arc::new(|| DEC_2026));
        later.load(&file).unwrap();
        assert_eq!(later.state().0, 0);
        // As a version without address discovery wrote it.
        let period = Period::Month.at(JAN_2026).0;
        std::fs::write(&file, format!(r#"{{"period":{period},"bytes":300}}"#)).unwrap();
        let old = Usage::new(Some(1000), Period::Month, Arc::new(|| JAN_2026));
        old.load(&file).unwrap();
        assert_eq!(old.state().0, 300);
    }

    #[test]
    fn address_discovery_gets_a_part_of_the_cap_each_day() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("usage.json");
        let now = Arc::new(AtomicU64::new(FEB_2024));
        let clock: Clock = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        // February 2024 had 29 days: 100 bytes for each.
        let new = || Usage::new(Some(100 * 29 * 20), Period::Month, clock.clone());
        let usage = new();
        usage.add_discovery(99);
        assert!(usage.discovery_open());
        usage.add_discovery(1);
        assert!(!usage.discovery_open() && usage.open());
        usage.save(&file).unwrap();
        let again = new();
        again.load(&file).unwrap();
        assert!(!again.discovery_open(), "a restart gives nothing back");
        now.store(FEB_2024 + 86_400, Ordering::Relaxed);
        assert!(again.discovery_open(), "a new day");
        assert_eq!(again.state().0, 100, "the month goes on");

        let daily = Usage::new(Some(2000), Period::Day, clock.clone());
        daily.add_discovery(99);
        assert!(daily.discovery_open());
        daily.add_discovery(1);
        assert!(!daily.discovery_open());
        let full = new();
        full.add(100 * 29 * 20);
        assert!(!full.discovery_open(), "the cap ends it too");
        let free = Usage::new(None, Period::Month, clock);
        free.add_discovery(usize::MAX);
        assert!(free.discovery_open());
    }
}
