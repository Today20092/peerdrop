//! Relays of volunteers for this peer's own transfers (v2 §11.8): the list it
//! keeps, the few it gives its transport, and which of them were slow.
//!
//! The rule, in the order it is applied:
//!
//! 1. The list is fetched again when the copy is an hour old, from the files
//!    and relays of the seed and from two relays that worked before, within
//!    [`FETCH`]. What does not answer in time is left out.
//! 2. At most [`TRIED`] relays are tried: first up to [`USED_BEFORE`] that
//!    carried a transfer well and have no probe penalty, the newest first.
//!    A relay that was slow comes last, for a day.
//! 3. After resolution, at most two checks per IPv4 `/24` or IPv6 `/48`, all
//!    within [`PROBE`]. Rank the answers by time, shuffled within 50 ms buckets.
//! 4. Keep at most [`CANDIDATES`], preferring reliable relays and comparing
//!    measured rates across the cut. Only use slow ones if no other answered.
//! 5. A relay that carried at least [`SLOW_BYTES`] at less than [`SLOW_RATE`]
//!    is slow from then on, for [`SLOW_FOR`]. Latency does not show this, and
//!    the transport chooses by latency alone.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use peerdrop::v2::relays::{self, Body, Entry, Seed};
use peerdrop::{ActivePath, Event};
use serde::{Deserialize, Serialize};

use crate::relay::list::{World, network};
use crate::reply::{Exit, Reply, Result};

/// After this long the list is fetched again, in seconds.
const REFRESH: u64 = 3600;
/// How long fetching the list may take, for all sources together.
pub const FETCH: Duration = Duration::from_secs(4);
/// How long the relays have to answer the probe, all together.
pub const PROBE: Duration = Duration::from_secs(3);
/// The relays that are probed for one start.
pub const TRIED: usize = 12;
/// The relays that the transport gets.
pub const CANDIDATES: usize = 8;
/// The relays that are tried first because they worked before.
pub const USED_BEFORE: usize = 4;
/// The relays of one address range that are used together.
const OF_ONE_RANGE: usize = 2;
/// A relay that carried file bytes below this rate was slow, in bytes per second.
pub const SLOW_RATE: u64 = 128 << 10;
/// Fewer bytes than this say nothing about a rate.
pub const SLOW_BYTES: u64 = 1 << 20;
/// How long a slow relay comes last, in seconds.
pub const SLOW_FOR: u64 = 86_400;
/// The relays that something is remembered of.
const MARKS: usize = 512;
/// The relays that worked before and are asked for their list.
const ASKED_BESIDE_SEED: usize = 2;

/// What this peer remembers of the relays it used.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Notes {
    /// When the list was last fetched.
    #[serde(default)]
    fetched: u64,
    /// By the relay's address.
    #[serde(default)]
    marks: BTreeMap<String, Mark>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Mark {
    /// When it last carried a transfer well.
    good: u64,
    /// It comes last until then.
    slow_until: u64,
    /// Bytes per second, with drops felt immediately and gains smoothed.
    rate: u64,
    /// Probe penalty at the last check. Halve each hour and on each success.
    errors: u8,
    checked: u64,
}

impl Mark {
    fn recent_rate(self, now: u64) -> Option<u64> {
        (self.rate >= SLOW_RATE && self.good > 0 && now.checked_sub(self.good)? < SLOW_FOR)
            .then_some(self.rate)
    }

    fn penalty(self, now: u64) -> u8 {
        let hours = now.saturating_sub(self.checked) / 3600;
        self.errors.checked_shr(hours.min(8) as u32).unwrap_or(0)
    }
}

impl Notes {
    fn mark(&self, body: &Body) -> Mark {
        self.marks.get(&body.url).copied().unwrap_or_default()
    }

    fn probed(
        &mut self,
        url: &str,
        result: std::result::Result<Duration, &str>,
        now: u64,
    ) -> Option<Duration> {
        // A local limit or somebody else's key at this URL is not a failed relay.
        let mark = match result {
            Err("busy" | "wrong_key") => return None,
            Ok(_) => self.marks.get_mut(url),
            Err(_) => Some(self.marks.entry(url.to_owned()).or_default()),
        };
        if let Some(mark) = mark {
            let errors = mark.penalty(now);
            mark.errors = if result.is_ok() {
                errors / 2
            } else {
                errors.saturating_add(8)
            };
            mark.checked = if mark.errors == 0 { 0 } else { now };
        }
        result.ok()
    }
}

/// The list and the notes of one home, in its folder `relays`.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    world: World,
    seed: Seed,
}

fn shuffle<T>(items: &mut [T], mut chance: impl FnMut() -> u64) {
    // Fisher and Yates.
    for last in (1..items.len()).rev() {
        items.swap(last, (chance() % (last as u64 + 1)) as usize);
    }
}

/// The sample to probe (rule 2).
fn order(mut bodies: Vec<Body>, notes: &Notes, now: u64, chance: impl FnMut() -> u64) -> Vec<Body> {
    let mark = |body: &Body| notes.mark(body);
    shuffle(&mut bodies, chance);
    let (slow, fine): (Vec<_>, Vec<_>) = bodies.into_iter().partition(|b| now < mark(b).slow_until);
    let (mut used, others): (Vec<_>, Vec<_>) = fine
        .into_iter()
        .partition(|b| mark(b).good > 0 && mark(b).penalty(now) == 0);
    used.sort_by_key(|body| std::cmp::Reverse(mark(body).good));
    let later = used.split_off(used.len().min(USED_BEFORE));
    // Those used longer ago stand with the ones never used, where chance put them.
    used.into_iter()
        .chain(others)
        .chain(later)
        .chain(slow)
        .take(TRIED)
        .collect()
}

/// Stable sorting keeps the shuffle within each bucket, even for past favourites.
fn rank(mut reached: Vec<(Body, Duration)>, chance: impl FnMut() -> u64) -> Vec<Body> {
    shuffle(&mut reached, chance);
    reached.sort_by_key(|(_, elapsed)| elapsed.as_millis() / 50);
    reached.into_iter().map(|(body, _)| body).collect()
}

/// A failed connection costs a slot too.
fn reserve(ranges: &mut BTreeMap<IpAddr, usize>, ip: IpAddr) -> bool {
    let used = ranges.entry(network(ip)).or_default();
    if *used == OF_ONE_RANGE {
        return false;
    }
    *used += 1;
    true
}

/// Rule 4, for relays that answered, in ranked order.
fn shortlist(
    mut reached: Vec<Body>,
    notes: &Notes,
    now: u64,
    mut chance: impl FnMut() -> u64,
) -> Vec<String> {
    let fine = |body: &Body| now >= notes.mark(body).slow_until;
    if reached.iter().any(fine) {
        reached.retain(fine);
    }
    let penalty = |body: &Body| notes.mark(body).penalty(now);
    reached.sort_by_key(penalty);
    if reached.len() > CANDIDATES {
        // A map has no preferred first relay. Compare pairs across its cutoff
        // so that winning changes membership, leaving unknown rates alone.
        let (kept, spare) = reached.split_at_mut(CANDIDATES);
        let measured = |group: &[Body]| {
            group
                .iter()
                .enumerate()
                .filter_map(|(i, body)| Some((i, notes.mark(body).recent_rate(now)?)))
                .collect::<Vec<_>>()
        };
        let (mut inside, mut outside) = (measured(kept), measured(spare));
        shuffle(&mut inside, &mut chance);
        shuffle(&mut outside, chance);
        for ((i, rate), (j, other)) in inside.into_iter().zip(outside) {
            if other / 2 >= rate && penalty(&kept[i]) == penalty(&spare[j]) {
                std::mem::swap(&mut kept[i], &mut spare[j]);
            }
        }
    }
    reached
        .into_iter()
        .take(CANDIDATES)
        .map(|body| body.url)
        .collect()
}

/// Numbers from the system's randomness, stretched by xorshift.
fn chance() -> impl FnMut() -> u64 {
    let mut seed = [0; 8];
    let _ = getrandom::fill(&mut seed);
    let mut state = u64::from_le_bytes(seed) | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    }
}

/// The folder `relays` of the home that this process works in.
pub static DIR: OnceLock<PathBuf> = OnceLock::new();

impl Store {
    pub fn new(dir: PathBuf, world: World, seed: Seed) -> Self {
        Self { dir, world, seed }
    }

    /// The store in `dir`, for a peer that trusts `authorities` (PEM) beside
    /// the well-known ones and starts from the seed in `seed`.
    pub fn open(dir: &std::path::Path, authorities: &[u8], seed: &[u8]) -> Result<Self> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        let usage = |message: &str| Reply::fail(Exit::Usage, "usage", message);
        let roots =
            CertificateDer::pem_slice_iter(authorities).collect::<std::result::Result<_, _>>();
        let roots = roots.map_err(|_| usage("the authorities are not certificates in PEM"))?;
        let seed =
            Seed::parse(seed).map_err(|_| usage("the seed file is not a seed of x-relay-list"))?;
        peerdrop::owner_only::create_dir(dir)?;
        let world = World {
            roots,
            ..World::default()
        };
        Ok(Self::new(dir.to_owned(), world, seed))
    }

    fn notes(&self, now: u64) -> Notes {
        use std::io::Read;
        // 512 URLs of at most 255 bytes and their numeric marks fit easily.
        let read = || {
            let file = std::fs::File::open(self.dir.join("notes.json")).ok()?;
            let mut text = Vec::new();
            file.take(relays::MAX_COPY_BYTES as u64 + 1)
                .read_to_end(&mut text)
                .ok()?;
            if text.len() > relays::MAX_COPY_BYTES {
                return None;
            }
            let notes: Notes = serde_json::from_slice(&text).ok()?;
            (notes.marks.len() <= MARKS).then_some(notes)
        };
        let mut notes = read().unwrap_or_default();
        if notes.fetched > now {
            notes.fetched = 0;
        }
        notes.marks.retain(|url, mark| {
            relays::relay_url(url)
                && mark.good <= now
                && mark.checked <= now
                && mark.slow_until <= now.saturating_add(SLOW_FOR)
        });
        notes
    }

    fn keep_notes(&self, notes: &mut Notes) {
        // Evict stale observations first, retaining active slow cutoffs.
        while notes.marks.len() > MARKS {
            let oldest = notes
                .marks
                .iter()
                .min_by_key(|(_, mark)| mark.good.max(mark.slow_until).max(mark.checked));
            let Some(oldest) = oldest.map(|(url, _)| url.clone()) else {
                break;
            };
            notes.marks.remove(&oldest);
        }
        self.write("notes.json", &serde_json::to_vec(notes).unwrap_or_default());
    }

    fn write(&self, name: &str, text: &[u8]) {
        let temporary = self
            .dir
            .join(format!("{name}.{}.tmp", peerdrop::token::new_id()));
        if crate::home::write_new(&temporary, text).is_ok()
            && std::fs::rename(&temporary, self.dir.join(name)).is_err()
        {
            let _ = std::fs::remove_file(temporary);
        }
    }

    /// The list as it was kept, without what is no longer valid.
    fn held(&self, now: u64) -> Vec<Entry> {
        let text = std::fs::read(self.dir.join("list.json")).ok();
        let kept = text.and_then(|text| relays::copy_entries(&text).ok());
        relays::merge(kept.unwrap_or_default(), now)
    }

    /// The list, fetched again if the copy is old or empty (rule 1).
    async fn list(&self, now: u64, notes: &mut Notes) -> Vec<Entry> {
        let held = self.held(now);
        if !held.is_empty() && now < notes.fetched.saturating_add(REFRESH) {
            return held;
        }
        let mut sources: Vec<String> = self.seed.files.clone();
        let of_relay = |url: &String| format!("{url}{}", &relays::LIST_PATH[1..]);
        sources.extend(self.seed.relays_at(now).iter().map(of_relay));
        let mut good: Vec<_> = notes
            .marks
            .iter()
            .filter(|(_, mark)| mark.good > 0)
            .collect();
        good.sort_by_key(|(_, mark)| std::cmp::Reverse(mark.good));
        sources.extend(
            good.iter()
                .take(ASKED_BESIDE_SEED)
                .map(|(url, _)| of_relay(url)),
        );
        sources.sort();
        sources.dedup();
        let mut fetching = tokio::task::JoinSet::new();
        for url in sources {
            let world = self.world.clone();
            fetching.spawn(async move { world.get(&url).await });
        }
        let mut all = held;
        let mut heard = false;
        let fetched = async {
            while let Some(answer) = fetching.join_next().await {
                // A copy that is too large or no copy at all is passed over.
                if let Ok(Ok(text)) = answer
                    && let Ok(entries) = relays::copy_entries(&text)
                {
                    heard = true;
                    all.extend(entries);
                }
            }
        };
        let _ = tokio::time::timeout(FETCH, fetched).await;
        let merged = relays::merge(all, now);
        if heard {
            notes.fetched = now;
            self.write("list.json", relays::write_copy(&merged).as_bytes());
        }
        merged
    }

    /// The relays for the transport of a peer that starts now (rules 1 to 4).
    /// Empty when no relay of the list answered.
    pub async fn candidates(&self, now: u64) -> Vec<String> {
        let mut notes = self.notes(now);
        let list = self.list(now, &mut notes).await;
        let bodies = list
            .iter()
            .filter(|entry| entry.has_role(relays::ROLE_RELAY))
            .filter_map(|entry| entry.read(now).ok())
            .collect();
        let mut random = chance();
        let begun = tokio::time::Instant::now();
        let deadline = begun + PROBE;
        let ordered = order(bodies, &notes, now, &mut random);
        let resolving = ordered.into_iter().map(|body| async move {
            let start = Instant::now();
            let found =
                tokio::time::timeout_at(begun + PROBE / 3, self.world.resolve_probe(&body.url))
                    .await
                    .unwrap_or(Err("busy"));
            (body, found, start.elapsed())
        });
        let mut probing = tokio::task::JoinSet::new();
        let mut ranges = BTreeMap::new();
        let mut results = Vec::new();
        // join_all keeps the shortlist order even if DNS answers in reverse.
        for (body, found, lookup) in n0_future::join_all(resolving).await {
            let probe = match found {
                Ok(probe) if reserve(&mut ranges, probe.ip()) => probe,
                Ok(_) => continue,
                Err(reason) => {
                    results.push((body, Err(reason)));
                    continue;
                }
            };
            let world = self.world.clone();
            probing.spawn(async move {
                let start = Instant::now();
                let check = world.check_probe(probe, Some(&body.key), now);
                let result = tokio::time::timeout_at(deadline, check)
                    .await
                    .unwrap_or(Err("timeout"))
                    .map(|_| lookup + start.elapsed());
                (body, result)
            });
        }
        while let Some(answer) = probing.join_next().await {
            if let Ok(answer) = answer {
                results.push(answer);
            }
        }
        let mut reached = Vec::new();
        // A local outage can make every relay look bad.
        if results.iter().any(|(_, result)| result.is_ok()) {
            for (body, result) in results {
                if let Some(elapsed) = notes.probed(&body.url, result, now) {
                    reached.push((body, elapsed));
                }
            }
        }
        let chosen = shortlist(rank(reached, &mut random), &notes, now, random);
        self.keep_notes(&mut notes);
        chosen
    }

    /// Writes down how the relay at `url` carried `bytes` in `time` (rule 5).
    pub fn measured(&self, url: &str, bytes: u64, time: Duration, now: u64) {
        if bytes < SLOW_BYTES || time.is_zero() {
            return;
        }
        let mut notes = self.notes(now);
        let mark = notes.marks.entry(url.to_owned()).or_default();
        let per_second = u128::from(bytes) * 1_000_000_000 / time.as_nanos().max(1_000_000);
        let rate = u64::try_from(per_second).unwrap_or(u64::MAX);
        if rate < SLOW_RATE {
            mark.slow_until = now.saturating_add(SLOW_FOR);
            mark.rate = 0;
        } else {
            // Peak EWMA for a cost: a drop in speed is a rise in cost.
            let previous = mark.recent_rate(now).unwrap_or(rate);
            mark.rate = rate.min(previous.midpoint(rate));
            mark.good = now;
            mark.slow_until = 0;
        }
        self.keep_notes(&mut notes);
    }
}

/// The relays of volunteers that this process gave its transport, and the
/// store they came from. One process starts one peer with them.
struct Chosen {
    store: Store,
    urls: Vec<String>,
    carrying: Mutex<Option<Carrying>>,
}

struct Carrying {
    url: String,
    first: Option<(Instant, u64)>,
    done: u64,
}

impl Carrying {
    fn observe(&mut self, event: &Event, at: Instant) {
        let done = match event {
            Event::Accepted => 0,
            Event::Progress { done, .. } => *done,
            _ => return,
        };
        // A retry resets the counter. On a mid-transfer path change only
        // progress after the first report is attributable to this relay.
        if done == 0 || done < self.done || self.first.is_none() {
            self.first = Some((at, done));
        }
        self.done = done;
    }

    fn sample(&self, end: Instant) -> Option<(u64, Duration)> {
        let (start, from) = self.first?;
        // A sender can queue the last byte long before the peer gets it.
        Some((
            self.done.saturating_sub(from),
            end.saturating_duration_since(start),
        ))
    }
}

static CHOSEN: OnceLock<Arc<Chosen>> = OnceLock::new();

/// Remembers what this process uses, for [`is_volunteer`] and [`saw`].
pub fn chose(store: Store, urls: Vec<String>) {
    let chosen = Chosen {
        store,
        urls,
        carrying: Mutex::new(None),
    };
    let _ = CHOSEN.set(Arc::new(chosen));
}

/// Whether a transfer's path is a relay of a volunteer.
pub fn is_volunteer(path: &ActivePath) -> bool {
    let ActivePath::Relay(url) = path else {
        return false;
    };
    CHOSEN
        .get()
        .is_some_and(|chosen| chosen.urls.iter().any(|ours| same(ours, url)))
}

/// iroh writes a relay's name with a dot at its end.
pub(crate) fn same(ours: &str, theirs: &str) -> bool {
    let plain = |url: &str| {
        url.trim_end_matches('/')
            .replace("./", "/")
            .replace(".:", ":")
    };
    let (ours, theirs) = (plain(ours), plain(theirs));
    ours == theirs || ours == theirs.trim_end_matches('.')
}

/// Follows a transfer's events, to measure the relay that carries it.
pub fn saw(event: &Event) {
    if let Some(chosen) = CHOSEN.get() {
        chosen.saw(event, Instant::now());
    }
}

/// A timeout or our own rate limit says nothing about the relay's speed.
pub fn ended(measurable: bool) {
    if let Some(chosen) = CHOSEN.get() {
        chosen.ended(measurable, Instant::now());
    }
}

impl Chosen {
    fn saw(&self, event: &Event, at: Instant) {
        let mut carrying = crate::transfer::lock(&self.carrying);
        if let Event::Path(path) = event {
            // Queued bytes may still travel on the new path.
            *carrying = None;
            if let ActivePath::Relay(url) = path
                && let Some(ours) = self.urls.iter().find(|ours| same(ours, url))
            {
                *carrying = Some(Carrying {
                    url: ours.clone(),
                    first: None,
                    done: 0,
                });
            }
        } else if let Some(current) = carrying.as_mut() {
            current.observe(event, at);
        }
    }

    fn ended(&self, measurable: bool, at: Instant) {
        let last = crate::transfer::lock(&self.carrying).take();
        if measurable
            && let Some(carried) = last
            && let Some((bytes, elapsed)) = carried.sample(at)
        {
            let now = crate::home::now_ms() / 1000;
            self.store.measured(&carried.url, bytes, elapsed, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(name: &str) -> Body {
        Body {
            key: "0".repeat(64),
            url: format!("https://{name}/"),
            signed: 0,
            expires: 1,
            limits: None,
        }
    }

    fn counting() -> impl FnMut() -> u64 {
        let mut n = 0;
        move || {
            n += 7;
            n
        }
    }

    #[test]
    fn relays_that_worked_come_first_and_slow_ones_last() {
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let all: Vec<Body> = names.iter().map(|name| body(name)).collect();
        let mut notes = Notes::default();
        let mut mark = |name: &str, good, slow_until| {
            notes.marks.insert(
                format!("https://{name}/"),
                Mark {
                    good,
                    slow_until,
                    ..Mark::default()
                },
            );
        };
        // Five worked before; only the four newest are tried first.
        for (name, at) in [("a", 10), ("b", 50), ("c", 30), ("d", 40), ("e", 20)] {
            mark(name, at, 0);
        }
        // Slow until 200, though it worked once.
        mark("f", 60, 200);
        let urls = |order: Vec<Body>| -> Vec<String> {
            let names = order.iter().map(|b| b.url[8..b.url.len() - 1].to_owned());
            names.collect()
        };
        let tried = urls(order(all.clone(), &notes, 100, counting()));
        assert_eq!(tried[..4], ["b", "d", "c", "e"]);
        assert_eq!(tried[7], "f");
        let mut middle = tried[4..7].to_vec();
        middle.sort();
        assert_eq!(middle, ["a", "g", "h"]);
        // Once the day is over, it is one that worked: the newest of all.
        let later = urls(order(all, &notes, 200, counting()));
        assert_eq!(later[0], "f");
    }

    #[test]
    fn chance_selects_at_most_twelve_unused_relays() {
        let all: Vec<Body> = (0..20).map(|n| body(&format!("r{n}"))).collect();
        let notes = Notes::default();
        let first = order(all.clone(), &notes, 0, || 0);
        let second = order(all, &notes, 0, || 1);
        assert_eq!(first.len(), 12);
        assert_eq!(first[0].url, "https://r1/");
        assert_eq!(second[0].url, "https://r0/");
    }

    #[test]
    fn checks_shuffle_within_each_50_ms_bucket() {
        let checked = |name, ms| (body(name), Duration::from_millis(ms));
        let reached = vec![checked("a", 1), checked("b", 50), checked("c", 49)];
        let choose = |draw| {
            shortlist(
                rank(reached.clone(), || draw),
                &Notes::default(),
                0,
                counting(),
            )
        };
        // Draws of 5 leave the three in place, draws of 0 rotate them left.
        assert_eq!(choose(5), ["https://a/", "https://c/", "https://b/"]);
        assert_eq!(choose(0), ["https://c/", "https://a/", "https://b/"]);
    }

    #[test]
    fn at_most_two_probes_of_one_range_and_eight_candidates_in_all() {
        let mut ranges = BTreeMap::new();
        let mut allow = |ip: &str| reserve(&mut ranges, ip.parse().unwrap());
        assert!(allow("203.0.113.1"));
        assert!(allow("203.0.113.2"));
        assert!(!allow("::ffff:203.0.113.3"));
        assert!(allow("198.51.100.1"));
        assert!(allow("2001:db8:1:1::1"));
        assert!(allow("2001:db8:1:2::1"));
        assert!(!allow("2001:db8:1:3::1"));
        assert!(allow("2001:db8:2::1"));
        let many = (0..12).map(|n| body(&format!("r{n}"))).collect();
        assert_eq!(
            shortlist(many, &Notes::default(), 0, counting()).len(),
            CANDIDATES
        );
    }

    #[test]
    fn a_slow_relay_is_used_only_when_no_other_answered() {
        let mut notes = Notes::default();
        let slow = Mark {
            good: 0,
            slow_until: 100,
            ..Mark::default()
        };
        notes.marks.insert("https://a/".into(), slow);
        let both = vec![body("a"), body("b")];
        assert_eq!(
            shortlist(both.clone(), &notes, 50, counting()),
            ["https://b/"]
        );
        assert_eq!(
            shortlist(both[..1].to_vec(), &notes, 50, counting()),
            ["https://a/"]
        );
        assert_eq!(shortlist(both, &notes, 100, counting()).len(), 2);
    }

    fn store(dir: &tempfile::TempDir) -> Store {
        let seed = Seed::parse(br#"{"type":"x-relay-seed","version":1,"made":0}"#).unwrap();
        Store::new(dir.path().to_owned(), World::default(), seed)
    }

    #[test]
    fn a_relay_that_carried_file_bytes_slowly_is_remembered_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let mark = |url: &str| store.notes(2000).marks.get(url).copied();
        // Too few bytes say nothing.
        store.measured("https://a/", SLOW_BYTES - 1, Duration::from_secs(600), 1000);
        assert_eq!(mark("https://a/"), None);
        // 1 MiB in 10 s is 102 KiB/s: slow.
        store.measured("https://a/", SLOW_BYTES, Duration::from_secs(10), 1000);
        let slow = Mark {
            good: 0,
            slow_until: 1000 + SLOW_FOR,
            ..Mark::default()
        };
        assert_eq!(mark("https://a/"), Some(slow));
        // 1 MiB in 8 s is 128 KiB/s: fine, and what was slow is forgiven.
        store.measured("https://a/", SLOW_BYTES, Duration::from_secs(8), 2000);
        assert_eq!(
            mark("https://a/"),
            Some(Mark {
                good: 2000,
                rate: SLOW_RATE,
                ..Mark::default()
            })
        );
    }

    #[test]
    fn rates_drop_at_once_recover_by_halves_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let url = "https://a/";
        let sample = |bytes, now| {
            store.measured(url, bytes, Duration::from_secs(1), now);
            store.notes(now).marks[url].rate
        };
        assert_eq!(sample(5 * SLOW_BYTES, 1), 5 * SLOW_BYTES);
        assert_eq!(sample(SLOW_BYTES, 2), SLOW_BYTES);
        assert_eq!(sample(5 * SLOW_BYTES, 3), 3 * SLOW_BYTES);
        assert_eq!(sample(u64::MAX, 3 + SLOW_FOR), u64::MAX);
        assert_eq!(sample(u64::MAX, 4 + SLOW_FOR), u64::MAX);
        store.measured(url, SLOW_BYTES, Duration::from_secs(9), u64::MAX);
        assert_eq!(store.notes(u64::MAX).marks[url].slow_until, u64::MAX);
    }

    #[test]
    fn two_choices_can_replace_the_quickest_check_but_keep_unknown_rates() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let choose = |now, draw| {
            let checks = (0..9).map(|n| (body(&format!("r{n}")), Duration::from_millis(n * 50)));
            shortlist(
                rank(checks.collect(), counting()),
                &store.notes(now),
                now,
                || draw,
            )
        };
        let near = body("r0").url;
        let far = body("r8").url;
        store.measured(&near, SLOW_BYTES, Duration::from_secs(4), 1);
        let original = choose(1, 0);
        assert!(original.contains(&near) && !original.contains(&far));
        store.measured(&far, SLOW_BYTES, Duration::from_secs(2), 1);
        assert!(!choose(1, 0).contains(&near));
        assert!(choose(1, 0).contains(&far));
        assert_eq!(choose(1 + SLOW_FOR, 0), original);
        // Two possible incumbents. Only one loses to the challenger.
        store.measured(&body("r1").url, SLOW_BYTES, Duration::from_secs(1), 1);
        assert_eq!(choose(1, 0), original);
        assert!(!choose(1, 1).contains(&near));
    }

    #[test]
    fn failed_probes_cost_a_slot_until_successes_or_time_clear_the_penalty() {
        let mut notes = Notes::default();
        let relays: Vec<_> = (0..9).map(|n| body(&format!("r{n}"))).collect();
        let url = &relays[0].url;
        let kept =
            |notes: &Notes, now| shortlist(relays.clone(), notes, now, counting()).contains(url);
        for reason in ["busy", "wrong_key"] {
            assert_eq!(notes.probed(url, Err(reason), 1), None);
        }
        assert!(notes.marks.is_empty());
        let ok = Duration::from_millis(1);
        assert_eq!(notes.probed(url, Err("timeout"), 1), None);
        assert_eq!(notes.probed(url, Ok(ok), 1), Some(ok));
        assert!(!kept(&notes, 1));
        assert!(kept(&notes, 1 + 3 * 3600));
        for _ in 0..3 {
            assert_eq!(notes.probed(url, Ok(ok), 1), Some(ok));
        }
        assert!(kept(&notes, 1));
        for _ in 0..40 {
            assert_eq!(notes.probed(url, Err("closed"), 1), None);
        }
        assert_eq!(notes.marks[url].errors, u8::MAX);
        assert!(kept(&notes, u64::MAX));
    }

    #[test]
    fn only_the_last_path_of_a_completed_transfer_counts() {
        let dir = tempfile::tempdir().unwrap();
        let url = body("a").url;
        let chosen = Chosen {
            store: store(&dir),
            urls: vec![url.clone()],
            carrying: Mutex::new(None),
        };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let transmit = |second| {
            chosen.saw(&Event::Path(ActivePath::Relay(url.clone())), at(second));
            chosen.saw(&Event::Accepted, at(second));
            chosen.saw(
                &Event::Progress {
                    done: 2 * SLOW_BYTES,
                    total: None,
                },
                at(second + 1),
            );
        };
        let marks = || chosen.store.notes(crate::home::now_ms() / 1000).marks;
        transmit(0);
        let direct = ActivePath::Direct("127.0.0.1:1".parse().unwrap());
        chosen.saw(&Event::Path(direct), at(2));
        chosen.ended(true, at(3));
        assert!(marks().is_empty());
        transmit(5);
        chosen.ended(true, at(7));
        let first = marks();
        assert_eq!(first[&url].rate, SLOW_BYTES);
        // Data made good progress and then the peer went silent for a minute.
        transmit(10);
        chosen.ended(false, at(71));
        assert_eq!(marks(), first);
        // No old progress may be credited to the next attempt.
        chosen.ended(true, at(74));
        assert_eq!(marks(), first);
    }

    #[test]
    fn rates_include_delivery_after_writes_and_reset_on_retries_or_path_changes() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut relay = Carrying {
            url: body("a").url,
            first: None,
            done: 0,
        };
        let progress = |done| Event::Progress { done, total: None };
        relay.observe(&progress(3 * SLOW_BYTES), at(10));
        relay.observe(&progress(4 * SLOW_BYTES), at(12));
        assert_eq!(
            relay.sample(at(12)),
            Some((SLOW_BYTES, Duration::from_secs(2)))
        );
        relay.observe(&Event::Accepted, at(40));
        relay.observe(&progress(SLOW_BYTES), at(41));
        relay.observe(&Event::AllSent, at(80));
        assert_eq!(
            relay.sample(at(90)),
            Some((SLOW_BYTES, Duration::from_secs(50)))
        );
        relay.observe(&progress(1), at(100));
        assert_eq!(relay.sample(at(100)), Some((0, Duration::ZERO)));
    }

    #[test]
    fn old_notes_stay_private_and_bad_or_excess_marks_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let path = dir.path().join("notes.json");
        let old = br#"{"marks":{
            "https://a/":{"good":1,"slow_until":2},
            "https://bad/path":{"good":1},
            "https://future/":{"checked":42}
        }}"#;
        std::fs::write(&path, old).unwrap();
        let mut notes = store.notes(1);
        assert_eq!(notes.marks.len(), 1);
        assert_eq!(notes.marks["https://a/"].slow_until, 2);
        for n in 0..MARKS {
            let _ = notes.probed(&body(&format!("r{n}")).url, Err("closed"), 1);
        }
        store.keep_notes(&mut notes);
        assert!(peerdrop::owner_only::is_private(&path).unwrap());
        assert_eq!(store.notes(1).marks.len(), MARKS);
        std::fs::write(&path, b"{").unwrap();
        assert!(store.notes(1).marks.is_empty());
        let mut oversized = old.to_vec();
        oversized.resize(relays::MAX_COPY_BYTES + 1, b' ');
        std::fs::write(&path, oversized).unwrap();
        assert!(store.notes(1).marks.is_empty());
    }

    #[test]
    fn a_relay_is_known_by_its_address_with_or_without_the_dot() {
        assert!(same(
            "https://relay.example.org/",
            "https://relay.example.org./"
        ));
        assert!(same(
            "https://relay.example.org:7443/",
            "https://relay.example.org.:7443/"
        ));
        assert!(!same(
            "https://relay.example.org/",
            "https://relay.example.com/"
        ));
    }
}
