//! Meeting by code across networks (§11.12, `x-rendezvous`): volunteers hold
//! where the peer behind a code is, for ten minutes at most.
//!
//! An experiment that nobody outside the project has reviewed. Use it only
//! where a person turned it on, beside `x-short-code`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use data_encoding::HEXLOWER;
use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout, timeout_at};

use super::Code;
use super::frame::{code_text, object};
use super::link;
use super::relays::{self, Entry, ROLE_RENDEZVOUS};
use crate::link::{Link, Mode};
use crate::now_ms;

const PATH: &str = ".well-known/peerdrop/rendezvous";
const MAX_BYTES: usize = 1024;
/// Seconds that a ranking holds, and the longest that a hint is held.
const BUCKET: u64 = 600;
/// How far two clocks may differ, in seconds.
const SKEW: u64 = 120;
const PLACES: usize = 5;
/// The most volunteers of one bucket whose names are looked up.
const NAMES: usize = 15;
/// For a whole lookup. Shorter in tests, where some volunteers never answer.
const WITHIN: Duration = Duration::from_millis(if cfg!(test) { 3000 } else { 10_000 });
/// For one request, or for one name.
const ONE: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 4000 });
/// That other volunteers have to say something else, after the first hint.
const AFTER_A_HINT: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 2000 });

/// Why two devices do not meet by a code. No text here holds a part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MeetError {
    #[error("a code for other networks needs three numbers and three words from the list")]
    BadCode,
    /// A volunteer gives a hint to one caller only. This peer after a restart
    /// is another caller to it, so nobody knows who that was.
    #[error("this code was already asked for; make a new one")]
    Crowded,
    #[error("no volunteer knows this code; check it, or make a new one")]
    NotFound,
    /// One of them may be after the code, so this peer tries neither.
    #[error("volunteers name two devices for this code; make a new one")]
    TwoDevices,
    #[error("a volunteer gave a hint that breaks the rules; make a new code")]
    BadHint,
    /// A code of one network, without a [`locator`](Code::locator).
    #[error("this code works on one network only")]
    OneNetwork,
    #[error("the route policy allows no public lookup, so no volunteer is asked")]
    NotAllowed,
    /// A node that was given its key would show who it is to a stranger.
    #[error("a meeting by volunteers needs a node with a new key")]
    LastingKey,
}

/// The volunteers of a list of §11.8 that hold hints. Experimental.
pub struct Volunteers {
    entries: HashMap<[u8; 32], relays::Body>,
    world: World,
}

impl std::fmt::Debug for Volunteers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Volunteers({})", self.entries.len())
    }
}

impl Volunteers {
    /// Takes the merged list that this peer holds. An entry that is not valid
    /// now, or has no role `rendezvous`, is passed over.
    #[must_use]
    pub fn new(entries: &[Entry]) -> Self {
        Self::within(entries, World::default())
    }

    fn within(entries: &[Entry], world: World) -> Self {
        let now = world.now();
        let entries = relays::merge(entries.iter().cloned(), now)
            .iter()
            .filter(|entry| entry.has_role(ROLE_RENDEZVOUS))
            .filter_map(|entry| {
                let body = entry.read(now).ok()?;
                let key = HEXLOWER.decode(body.key.as_bytes()).ok()?;
                Some((key.try_into().ok()?, body))
            })
            .collect();
        Self { entries, world }
    }

    /// The volunteers for `bucket`, the first to ask first, with the addresses
    /// that were checked.
    async fn places(&self, locator: &str, bucket: u64) -> Vec<([u8; 32], Vec<IpAddr>)> {
        let now = self.world.now();
        let live = self
            .entries
            .iter()
            .filter_map(|(key, entry)| (now < entry.expires).then_some(key));
        let mut order = ranking(live, locator, bucket);
        order.truncate(NAMES);
        let (mut places, mut networks) = (Vec::new(), HashSet::new());
        for some in order.chunks(PLACES) {
            let found = some
                .iter()
                .map(|key| self.world.resolve(name_of(&self.entries[key].url)));
            for (key, addresses) in some.iter().zip(join_all(found).await) {
                let fits = takes_place(&addresses, &mut networks, |ip| self.world.public(ip));
                if places.len() < PLACES && fits {
                    places.push((*key, addresses));
                }
            }
            if places.len() == PLACES {
                break;
            }
        }
        places
    }

    /// The answer to one request. `None` for anything but a good one.
    async fn ask(
        &self,
        key: &[u8; 32],
        addresses: &[IpAddr],
        request: &Request<'_>,
    ) -> Option<Answer> {
        let url = &self.entries[key].url;
        let client = self.world.client(name_of(url).0, addresses)?;
        let request = client
            .post(format!("{url}{PATH}"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(request).ok()?);
        let mut answer = request.send().await.ok()?;
        if answer.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut all = Vec::new();
        while let Some(part) = answer.chunk().await.ok()? {
            if all.len() + part.len() > MAX_BYTES {
                return None;
            }
            all.extend_from_slice(&part);
        }
        Answer::parse(&all)
    }

    /// Where the one peer is that shows `code`. `own` is the key of this
    /// peer's meeting: with the same one, volunteers know it again.
    pub(crate) async fn find(&self, code: &Code, own: &[u8; 32]) -> Result<Link, MeetError> {
        let locator = code.locator().ok_or(MeetError::OneNetwork)?;
        let end = Instant::now() + WITHIN;
        let every = buckets(self.world.now());
        let every = join_all(every.iter().map(|bucket| self.places(locator, *bucket)));
        let every = timeout_at(end, every).await.unwrap_or_default();
        let once: HashMap<_, _> = every.into_iter().flatten().collect();
        let mut asking: FuturesUnordered<_> = once
            .iter()
            .map(|(key, addresses)| async move {
                let caller = secret(own, key, locator);
                let request = Request::Lookup { locator, caller };
                self.ask(key, addresses, &request).await
            })
            .collect();
        let (mut hint, mut crowded, mut until) = (None, false, end);
        while let Ok(Some(answer)) = timeout_at(until, asking.next()).await {
            match answer {
                Some(Answer::Hint { hint: other, .. }) => match &hint {
                    Some(hint) if *hint != other => return Err(MeetError::TwoDevices),
                    Some(_) => {}
                    None => {
                        hint = Some(other);
                        until = end.min(Instant::now() + AFTER_A_HINT);
                    }
                },
                Some(Answer::Refused { reason }) => crowded |= reason == "crowded",
                Some(Answer::Held { .. }) | None => {}
            }
        }
        let Some(hint) = hint else {
            return Err(match crowded {
                true => MeetError::Crowded,
                false => MeetError::NotFound,
            });
        };
        let link = read_hint(&hint, |ip| self.world.public(ip)).ok_or(MeetError::BadHint)?;
        for relay in &link.relays {
            let name = relay_host(relay).ok_or(MeetError::BadHint)?;
            let found = self.world.resolve(name).await;
            if found.is_empty() || !found.iter().all(|ip| self.world.public(*ip)) {
                return Err(MeetError::BadHint);
            }
        }
        Ok(link)
    }
}

/// What this reaches. Only the unit tests of this crate can put another one
/// in its place: no other build has the fields for it.
#[derive(Default)]
struct World {
    #[cfg(test)]
    test: Option<tests::Elsewhere>,
}

impl World {
    fn now(&self) -> u64 {
        #[cfg(test)]
        if let Some(test) = &self.test {
            return test.now;
        }
        now_ms() / 1000
    }

    fn public(&self, ip: IpAddr) -> bool {
        public(ip)
    }

    /// Every address of a name, or none.
    async fn resolve(&self, (name, port): (&str, u16)) -> Vec<IpAddr> {
        #[cfg(test)]
        if let Some(test) = &self.test {
            return test.names.get(name).cloned().unwrap_or_default();
        }
        match timeout(ONE, tokio::net::lookup_host((name, port))).await {
            Ok(Ok(found)) => found.map(|at| at.ip()).collect(),
            _ => Vec::new(),
        }
    }

    /// A client that reaches `name` only at `addresses`, which were checked:
    /// it does not look the name up again.
    fn client(&self, name: &str, addresses: &[IpAddr]) -> Option<reqwest::Client> {
        let trust = iroh::tls::CaTlsConfig::default();
        #[cfg(test)]
        let trust = match &self.test {
            Some(test) => trust.with_extra_roots([test.root.clone()]),
            None => trust,
        };
        #[cfg(test)]
        let addresses = match &self.test {
            Some(_) => &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
            None => addresses,
        };
        let tls = trust.client_config(iroh::tls::default_provider()).ok()?;
        // The port is that of the URL.
        let at: Vec<_> = addresses.iter().map(|ip| SocketAddr::new(*ip, 0)).collect();
        reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(name, &at)
            .timeout(ONE)
            .build()
            .ok()
    }
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum Request<'a> {
    #[serde(rename = "x-rendezvous_lookup")]
    Lookup { locator: &'a str, caller: String },
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Answer {
    #[serde(rename = "x-rendezvous_held")]
    Held { seconds: u64 },
    #[serde(rename = "x-rendezvous_hint")]
    Hint { hint: String, seconds: u64 },
    #[serde(rename = "x-rendezvous_refused")]
    Refused {
        #[serde(deserialize_with = "code_text")]
        reason: String,
    },
}

#[derive(Deserialize)]
struct Strict(#[serde(deserialize_with = "object")] Answer);

impl Answer {
    fn parse(text: &[u8]) -> Option<Self> {
        let Strict(answer) = serde_json::from_slice(text).ok()?;
        let fine = match &answer {
            Self::Held { seconds } => *seconds <= BUCKET,
            Self::Hint { hint, seconds } => *seconds <= BUCKET && link::is_hint(hint),
            Self::Refused { .. } => true,
        };
        fine.then_some(answer)
    }
}

/// What a volunteer knows this peer by: another text at each one, and the same
/// again for the same code. Nobody without `own` can guess it.
fn secret(own: &[u8; 32], volunteer: &[u8; 32], locator: &str) -> String {
    let mut text = blake3::Hasher::new_derive_key("peerdrop x-rendezvous caller and owner v1");
    text.update(own)
        .update(volunteer)
        .update(locator.as_bytes());
    text.finalize().to_hex().to_string()
}

fn ranking<'a>(
    keys: impl Iterator<Item = &'a [u8; 32]>,
    locator: &str,
    bucket: u64,
) -> Vec<[u8; 32]> {
    let mut before = b"peerdrop/hrw/v1\0".to_vec();
    for text in ["public", locator] {
        before.extend_from_slice(&(text.len() as u16).to_be_bytes());
        before.extend_from_slice(text.as_bytes());
    }
    before.extend_from_slice(&bucket.to_be_bytes());
    let score = |key: &[u8; 32]| *blake3::hash(&[&before[..], key].concat()).as_bytes();
    let mut all: Vec<[u8; 32]> = keys.copied().collect();
    all.sort_by_cached_key(|key| (Reverse(score(key)), *key));
    all
}

/// The buckets that a caller asks about.
fn buckets(now: u64) -> Vec<u64> {
    let (bucket, into) = (now / BUCKET, now % BUCKET);
    let mut all = vec![bucket, bucket.saturating_sub(1)];
    if into < SKEW {
        all.push(bucket.saturating_sub(2));
    }
    if into >= BUCKET - SKEW {
        all.push(bucket + 1);
    }
    all
}

/// The IPv4 /24 or IPv6 /48 of an address.
fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(ip) => IpAddr::V4((ip.to_bits() & !0xff).into()),
        IpAddr::V6(ip) => IpAddr::V6((ip.to_bits() >> 80 << 80).into()),
    }
}

/// Whether a volunteer gets a place, which takes its networks.
fn takes_place(
    addresses: &[IpAddr],
    networks: &mut HashSet<IpAddr>,
    public: impl Fn(IpAddr) -> bool,
) -> bool {
    let fits = !addresses.is_empty()
        && addresses
            .iter()
            .all(|ip| public(*ip) && !networks.contains(&network(*ip)));
    if fits {
        networks.extend(addresses.iter().map(|ip| network(*ip)));
    }
    fits
}

/// The table of §11.12.
fn public(ip: IpAddr) -> bool {
    const V4: [([u8; 4], u32); 13] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 3),
    ];
    const V6: [([u16; 2], u32); 4] = [
        ([0x2001, 0], 23),
        ([0x2001, 0xdb8], 32),
        ([0x2002, 0], 16),
        ([0x3fff, 0], 20),
    ];
    match ip {
        IpAddr::V4(ip) => !V4
            .iter()
            .any(|(net, bits)| (ip.to_bits() ^ Ipv4Addr::from(*net).to_bits()) >> (32 - bits) == 0),
        IpAddr::V6(ip) => {
            let given = ip.segments()[0] & 0xe000 == 0x2000;
            given
                && !V6.iter().any(|([a, b], bits)| {
                    let net = Ipv6Addr::new(*a, *b, 0, 0, 0, 0, 0, 0);
                    (ip.to_bits() ^ net.to_bits()) >> (128 - bits) == 0
                })
        }
    }
}

/// The link in a hint, if it keeps every rule of §11.12 but the one on the
/// addresses behind the names of its relays.
fn read_hint(text: &str, public: impl Fn(IpAddr) -> bool) -> Option<Link> {
    let (_, query) = text.split_once('?').filter(|_| link::is_hint(text))?;
    let mut names = query.split('&').map(|pair| pair.split('=').next());
    // A link without `m` is one for `push` too, but no hint.
    let moded = query.split('&').any(|pair| pair.starts_with("m="));
    if !moded || !names.all(|name| matches!(name, Some("m" | "r" | "a"))) {
        return None;
    }
    let link = link::parse(text).ok()?;
    let fine = link.mode == Mode::Push
        && link.relays.len() <= 2
        && !(link.relays.is_empty() && link.addrs.is_empty())
        && link.addrs.iter().all(|at| public(at.ip()))
        && link.relays.iter().all(|url| relay_host(url).is_some());
    fine.then_some(link)
}

/// The name and port of a relay in a hint: a name, with or without a dot at its
/// end, and no path.
fn relay_host(url: &str) -> Option<(&str, u16)> {
    let middle = url.strip_prefix("https://")?;
    let middle = middle.strip_suffix('/').unwrap_or(middle);
    let (name, port) = middle.split_once(':').unwrap_or((middle, "443"));
    let bare = name.strip_suffix('.').unwrap_or(name);
    link::host(&format!("{bare}:{port}")).then_some(())?;
    Some((name, port.parse().ok()?))
}

/// The name and port of an entry's `url`, whose form was checked.
fn name_of(url: &str) -> (&str, u16) {
    relay_host(url).unwrap_or_default()
}

#[cfg(test)]
mod tests;
