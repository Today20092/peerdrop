//! Relays of volunteers for this peer's own transfers (v2 §11.8): the list it
//! keeps, the few it gives its transport, and which of them were slow.
//!
//! The rule, in the order it is applied:
//!
//! 1. The list is fetched again when the copy is an hour old, from the files
//!    and relays of the seed and from two relays that worked before, within
//!    [`FETCH`]. What does not answer in time is left out.
//! 2. At most [`TRIED`] relays are tried: first up to [`USED_BEFORE`] that
//!    carried a transfer well, the newest first, then the others in an order
//!    that chance gives. A relay that was slow comes last, for a day.
//! 3. Each one is reached as §11.8 says, all at once, within [`PROBE`]. Only
//!    those that answered are ranked, shortest check first, with a shuffle
//!    within each 50 ms bucket.
//! 4. Of those, at most two whose names lead into one IPv4 `/24` or one IPv6
//!    `/48`, and at most [`CANDIDATES`] in all. A slow one is used only if no
//!    other answered.
//! 5. A relay that carried at least [`SLOW_BYTES`] at less than [`SLOW_RATE`]
//!    is slow from then on, for [`SLOW_FOR`]. Latency does not show this, and
//!    the transport chooses by latency alone.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use peerdrop::v2::relays::{self, Body, Entry, Seed};
use peerdrop::{ActivePath, Event};
use serde::{Deserialize, Serialize};

use crate::relay::list::World;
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
struct Mark {
    /// When it last carried a transfer well.
    #[serde(default)]
    good: u64,
    /// It comes last until then.
    #[serde(default)]
    slow_until: u64,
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
    let mark = |body: &Body| notes.marks.get(&body.url).copied().unwrap_or_default();
    shuffle(&mut bodies, chance);
    let (slow, fine): (Vec<_>, Vec<_>) = bodies.into_iter().partition(|b| now < mark(b).slow_until);
    let (mut used, others): (Vec<_>, Vec<_>) = fine.into_iter().partition(|b| mark(b).good > 0);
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
fn rank(
    mut reached: Vec<(Body, SocketAddr, Duration)>,
    chance: impl FnMut() -> u64,
) -> Vec<(Body, SocketAddr)> {
    shuffle(&mut reached, chance);
    reached.sort_by_key(|(_, _, elapsed)| elapsed.as_millis() / 50);
    reached
        .into_iter()
        .map(|(body, at, _)| (body, at))
        .collect()
}

/// The range that rule 4 counts by.
fn range(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.octets()[..3].to_vec(),
        IpAddr::V6(ip) => ip.octets()[..6].to_vec(),
    }
}

/// Rule 4, for relays that answered, in ranked order.
fn spread(reached: Vec<(Body, SocketAddr)>, notes: &Notes, now: u64) -> Vec<String> {
    let slow = |body: &Body| {
        notes
            .marks
            .get(&body.url)
            .is_some_and(|m| now < m.slow_until)
    };
    let any_fine = reached.iter().any(|(body, _)| !slow(body));
    let mut ranges: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    let mut chosen = Vec::new();
    for (body, at) in reached {
        if any_fine && slow(&body) {
            continue;
        }
        let of_range = ranges.entry(range(at.ip())).or_default();
        if *of_range == OF_ONE_RANGE || chosen.len() == CANDIDATES {
            continue;
        }
        *of_range += 1;
        chosen.push(body.url);
    }
    chosen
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

    fn notes(&self) -> Notes {
        let text = std::fs::read(self.dir.join("notes.json")).ok();
        text.and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    fn keep_notes(&self, notes: &mut Notes) {
        // The ones that were good longest ago go first.
        while notes.marks.len() > MARKS {
            let oldest = notes
                .marks
                .iter()
                .min_by_key(|(_, mark)| mark.good.max(mark.slow_until));
            let Some(oldest) = oldest.map(|(url, _)| url.clone()) else {
                break;
            };
            notes.marks.remove(&oldest);
        }
        self.write("notes.json", &serde_json::to_vec(notes).unwrap_or_default());
    }

    fn write(&self, name: &str, text: &[u8]) {
        let temporary = self.dir.join(format!("{name}.tmp"));
        if std::fs::write(&temporary, text).is_ok() {
            let _ = std::fs::rename(temporary, self.dir.join(name));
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
        let mut notes = self.notes();
        let list = self.list(now, &mut notes).await;
        let bodies = list
            .iter()
            .filter_map(|entry| entry.read(now).ok())
            .collect();
        let mut random = chance();
        let mut probing = tokio::task::JoinSet::new();
        for body in order(bodies, &notes, now, &mut random) {
            let world = self.world.clone();
            probing.spawn(async move {
                let start = Instant::now();
                let reached = world.reach_at(&body.url, Some(&body.key), now).await;
                reached.ok().map(|(_, at)| (body, at, start.elapsed()))
            });
        }
        let mut reached = Vec::new();
        let probed = async {
            while let Some(answer) = probing.join_next().await {
                reached.extend(answer.ok().flatten());
            }
        };
        let _ = tokio::time::timeout(PROBE, probed).await;
        let chosen = spread(rank(reached, random), &notes, now);
        self.keep_notes(&mut notes);
        chosen
    }

    /// Writes down how the relay at `url` carried `bytes` in `time` (rule 5).
    pub fn measured(&self, url: &str, bytes: u64, time: Duration, now: u64) {
        if bytes < SLOW_BYTES {
            return;
        }
        let mut notes = self.notes();
        let mark = notes.marks.entry(url.to_owned()).or_default();
        let rate = bytes as f64 / time.as_secs_f64().max(0.001);
        if rate < SLOW_RATE as f64 {
            mark.slow_until = now + SLOW_FOR;
        } else {
            *mark = Mark {
                good: now,
                slow_until: 0,
            };
        }
        self.keep_notes(&mut notes);
    }
}

/// The relays of volunteers that this process gave its transport, and the
/// store they came from. One process starts one peer with them.
struct Chosen {
    store: Store,
    urls: Vec<String>,
    /// The relay that carries bytes now, since when, and the bytes then and now.
    carrying: Mutex<Option<(String, Instant, u64, u64)>>,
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
    let Some(chosen) = CHOSEN.get() else {
        return;
    };
    let mut carrying = chosen.carrying.lock().unwrap_or_else(|e| e.into_inner());
    match event {
        Event::Path(path) => {
            let before = carrying.take();
            if let ActivePath::Relay(url) = path
                && let Some(ours) = chosen.urls.iter().find(|ours| same(ours, url))
            {
                let done = before.as_ref().map_or(0, |(.., done)| *done);
                *carrying = Some((ours.clone(), Instant::now(), done, done));
            }
            note(chosen, before);
        }
        Event::Progress { done, .. } => {
            if let Some((_, _, from, to)) = carrying.as_mut() {
                // The first progress on this path says where its bytes begin.
                if *to == *from && *from == 0 {
                    *from = *done;
                }
                *to = *done;
            }
        }
        _ => {}
    }
}

/// Call when the process ends, so that the last relay is measured too.
pub fn ended() {
    if let Some(chosen) = CHOSEN.get() {
        let last = chosen
            .carrying
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        note(chosen, last);
    }
}

fn note(chosen: &Chosen, carried: Option<(String, Instant, u64, u64)>) {
    if let Some((url, since, from, to)) = carried {
        let now = crate::home::now_ms() / 1000;
        chosen
            .store
            .measured(&url, to.saturating_sub(from), since.elapsed(), now);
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
            notes
                .marks
                .insert(format!("https://{name}/"), Mark { good, slow_until });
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
    fn checks_in_the_same_50_ms_bucket_shuffle_before_the_range_limit() {
        let checked = |name, ip: &str, ms| {
            (
                body(name),
                SocketAddr::new(ip.parse().unwrap(), 443),
                Duration::from_millis(ms),
            )
        };
        let reached = vec![
            checked("a", "203.0.113.1", 1),
            checked("b", "203.0.113.2", 50),
            checked("c", "203.0.113.3", 49),
        ];
        let choose = |draw| spread(rank(reached.clone(), || draw), &Notes::default(), 0);
        // Draws of 5 leave the three in place, draws of 0 rotate them left.
        assert_eq!(choose(5), ["https://a/", "https://c/"]);
        assert_eq!(choose(0), ["https://c/", "https://a/"]);
    }

    #[test]
    fn at_most_two_relays_of_one_range_and_eight_in_all() {
        let at = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 443);
        let reached = vec![
            (body("a"), at("203.0.113.1")),
            (body("b"), at("203.0.113.2")),
            (body("c"), at("203.0.113.3")),
            (body("d"), at("198.51.100.1")),
            (body("e"), at("2001:db8:1:1::1")),
            (body("f"), at("2001:db8:1:2::1")),
            (body("g"), at("2001:db8:1:3::1")),
            (body("h"), at("2001:db8:2::1")),
        ];
        let chosen = spread(reached, &Notes::default(), 0);
        let names: Vec<_> = chosen.iter().map(|url| &url[8..9]).collect();
        assert_eq!(names, ["a", "b", "d", "e", "f", "h"]);
        let many = (0..20).map(|n| (body(&format!("r{n}")), at(&format!("192.0.{n}.1"))));
        assert_eq!(
            spread(many.collect(), &Notes::default(), 0).len(),
            CANDIDATES
        );
    }

    #[test]
    fn a_slow_relay_is_used_only_when_no_other_answered() {
        let at = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 443);
        let mut notes = Notes::default();
        let slow = Mark {
            good: 0,
            slow_until: 100,
        };
        notes.marks.insert("https://a/".into(), slow);
        let both = vec![
            (body("a"), at("203.0.113.1")),
            (body("b"), at("198.51.100.1")),
        ];
        assert_eq!(spread(both.clone(), &notes, 50), ["https://b/"]);
        assert_eq!(spread(both[..1].to_vec(), &notes, 50), ["https://a/"]);
        assert_eq!(spread(both, &notes, 100).len(), 2);
    }

    #[test]
    fn a_relay_that_carried_file_bytes_slowly_is_remembered_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let seed = Seed::parse(br#"{"type":"x-relay-seed","version":1,"made":0}"#).unwrap();
        let store = Store::new(dir.path().to_owned(), World::default(), seed);
        let mark = |url: &str| store.notes().marks.get(url).copied();
        // Too few bytes say nothing.
        store.measured("https://a/", SLOW_BYTES - 1, Duration::from_secs(600), 1000);
        assert_eq!(mark("https://a/"), None);
        // 1 MiB in 10 s is 102 KiB/s: slow.
        store.measured("https://a/", SLOW_BYTES, Duration::from_secs(10), 1000);
        let slow = Mark {
            good: 0,
            slow_until: 1000 + SLOW_FOR,
        };
        assert_eq!(mark("https://a/"), Some(slow));
        // 1 MiB in 8 s is 128 KiB/s: fine, and what was slow is forgiven.
        store.measured("https://a/", SLOW_BYTES, Duration::from_secs(8), 2000);
        assert_eq!(
            mark("https://a/"),
            Some(Mark {
                good: 2000,
                slow_until: 0
            })
        );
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
