//! Meeting by code across networks (§11.12, `x-rendezvous`): volunteers hold
//! where the peer behind a code is, for ten minutes at most. A group can have
//! a directory of its own in their place.
//!
//! An experiment that nobody outside the project has reviewed. Use it only
//! where a person turned it on, beside `x-short-code`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use data_encoding::HEXLOWER;
use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use n0_future::task::AbortOnDropHandle;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout, timeout_at};

use super::capability::X_SHORT_CODE;
use super::code::{Code, LONGEST};
use super::frame::{code_text, object};
use super::link;
use super::relays::{self, Entry, ROLE_RENDEZVOUS};
use super::route::Services;
use crate::link::{Link, Mode};
use crate::now_ms;
use crate::state::{State, StateError, lock};

mod names;
pub(crate) use names::Names;
use names::plain;

const PATH: &str = ".well-known/peerdrop/rendezvous";
const MAX_BYTES: usize = 1024;
/// Seconds that a ranking holds, and the longest that a hint is held.
const BUCKET: u64 = 600;
/// How far two clocks may differ, in seconds.
const SKEW: u64 = 120;
const PLACES: usize = 5;
/// Volunteers that shall hold a hint.
const HOLDERS: usize = 3;
/// Codes that a listener makes before it gives up.
const CODES: usize = 3;
/// The most volunteers of one bucket whose names are looked up.
const NAMES: usize = 15;
/// For a whole lookup, or a round of registrations. Shorter in tests, where some volunteers never answer.
const WITHIN: Duration = Duration::from_millis(if cfg!(test) { 3000 } else { 10_000 });
/// For one request.
const ONE: Duration = Duration::from_millis(if cfg!(test) { 1500 } else { 4000 });
/// For one name.
const NAME: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 2000 });
// A name without an answer in every group still leaves the time of a request.
const _: () = assert!(
    NAMES.div_ceil(PLACES) as u128 * NAME.as_millis() + ONE.as_millis() <= WITHIN.as_millis()
);
/// That other volunteers have to say something else, after the first hint.
const AFTER_A_HINT: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 2000 });

/// Why two devices do not meet by a code. No text here holds a part of it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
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
    #[error("the route policy allows no such lookup, so nobody is asked")]
    NotAllowed,
    /// Under `private_only`, the system's DNS is asked for no directory.
    #[error(
        "private_only looks up the name of a directory only at a DNS server on its own list; add \
         one, or give the IP address of the directory"
    )]
    NoDns,
    /// No part of what was given is in here: it may be a secret.
    #[error(
        "a directory needs an address like https://meet.example:7443/ and an access token of 64 \
         characters, 0-9 and a-f, and its certificates are in PEM"
    )]
    BadDirectory,
    #[error("the directory refused the access token; ask its owner for the one of now")]
    Denied,
    #[error("the directory knows no such code; check it, or make a new one")]
    Unknown,
    /// Nobody else was asked.
    #[error("the directory gave no answer; nobody else was asked")]
    NoAnswer,
    #[error("the directory is busy, as in its first ten minutes; nobody else was asked")]
    Busy,
    #[error("the code is taken at the directory; make a new one")]
    Taken,
    /// What the hint of a directory names is forbidden here.
    #[error("the route policy leaves no way to the other device")]
    NoRoute,
    /// Any other node could show who it is, or go where nobody checked.
    /// [`NodeOptions::meeting`](crate::NodeOptions::meeting) makes one.
    #[error("a meeting by volunteers needs a node that was started for it")]
    WrongNode,
    /// A proxy looks up the names of relays itself, so no address is checked.
    #[error(
        "the other device is only reached by a relay, and this one uses a proxy, which could \
         lead elsewhere; meet on one network, send a link, or go without the proxy"
    )]
    Proxy,
    #[error("this device has no relay and no public address that a volunteer may show")]
    NoWay,
    #[error("too few volunteers took the code; meet on one network, or send a link")]
    TooFewVolunteers,
    /// No code could be made or kept on this device.
    #[error("{0}")]
    Code(String),
}

/// Why a code that was shown no longer works. Nobody hears from a volunteer
/// that a stranger asked for the code first: the other person says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CodeEnd {
    /// Somebody proved to know it, or it was taken back.
    #[error("this code was used")]
    Used,
    /// The third try may still be on its way, and turn this into `Used`.
    #[error("the three tries for this code are used up; make a new one")]
    Guessed,
    #[error("the time of this code is over; make a new one")]
    RanOut,
    #[error("{}", MeetError::Denied)]
    DirectoryDenied,
    #[error("{}", MeetError::Busy)]
    DirectoryBusy,
    #[error("{}", MeetError::Taken)]
    DirectoryTaken,
    #[error("{}", MeetError::NoAnswer)]
    DirectoryLost,
}

/// Who holds the hints for a meeting: the volunteers of a list of §11.8, or the
/// one directory of a group. Never both, and neither stands in for the other: a
/// person chooses before the code is made or read. Experimental.
#[derive(Clone)]
pub struct Volunteers {
    entries: HashMap<[u8; 32], relays::Body>,
    /// Then `entries` holds this one only.
    group: Option<Arc<Group>>,
    world: World,
}

/// The directory of a group, as a person entered it.
struct Group {
    host: String,
    port: u16,
    ip: Option<IpAddr>,
    /// A secret.
    access: String,
    authorities: Vec<rustls_pki_types::CertificateDer<'static>>,
}

impl std::fmt::Debug for Volunteers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.group {
            Some(_) => f.write_str("Volunteers(directory)"),
            None => write!(f, "Volunteers({})", self.entries.len()),
        }
    }
}

impl Volunteers {
    /// Takes the merged list that this peer holds. An entry that is not valid
    /// now, or has no role `rendezvous`, is passed over.
    #[must_use]
    pub fn new(entries: &[Entry]) -> Self {
        Self::within(entries, World::new())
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
        Self {
            entries,
            group: None,
            world,
        }
    }

    /// The directory of one group, and nobody else. `url` is its `https`
    /// address, by name or IP address, and `access` the token that its owner
    /// gave, 64 lowercase hex characters. `authorities` are certificates in PEM
    /// of who signed its certificate, on top of the well-known ones, or empty.
    pub fn directory(url: &str, access: &str, authorities: &[u8]) -> Result<Self, MeetError> {
        use rustls_pki_types::pem::PemObject;

        let (host, port, ip) = directory_address(url).ok_or(MeetError::BadDirectory)?;
        let fine = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        let authorities = rustls_pki_types::CertificateDer::pem_slice_iter(authorities)
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .filter(|all| all.is_empty() == authorities.is_empty())
            .ok_or(MeetError::BadDirectory)?;
        if access.len() != 64 || !access.bytes().all(fine) {
            return Err(MeetError::BadDirectory);
        }
        let written = match ip {
            Some(IpAddr::V6(ip)) => format!("https://[{ip}]:{port}/"),
            _ => format!("https://{host}:{port}/"),
        };
        let entry = relays::Body {
            key: String::new(),
            url: written,
            signed: 0,
            expires: u64::MAX,
            limits: None,
        };
        let key = *blake3::hash(entry.url.as_bytes()).as_bytes();
        Ok(Self {
            entries: HashMap::from([(key, entry)]),
            group: Some(Arc::new(Group {
                host,
                port,
                ip,
                access: access.to_owned(),
                authorities,
            })),
            world: World::new(),
        })
    }

    /// Whether a peer may ask here, with this lookup of its policy (§5.1).
    /// `dns`: a DNS server is on its own list.
    pub(crate) fn allowed(&self, lookup: Services, dns: bool) -> Result<(), MeetError> {
        match (&self.group, lookup) {
            (_, Services::All) => Ok(()),
            (Some(group), Services::Private) if dns || group.ip.is_some() => Ok(()),
            (Some(_), Services::Private) => Err(MeetError::NoDns),
            _ => Err(MeetError::NotAllowed),
        }
    }

    /// The volunteers whose entry is valid now.
    fn live(&self) -> impl Iterator<Item = &[u8; 32]> {
        let now = self.world.now();
        let live = self.entries.iter().filter(move |(_, e)| now < e.expires);
        live.map(|(key, _)| key)
    }

    /// The volunteers for `bucket`, the first to ask first, with the addresses
    /// that were checked.
    async fn places(&self, locator: &str, bucket: u64, names: &Names) -> Vec<([u8; 32], At)> {
        if let Some(group) = &self.group {
            // A person entered it, so its address may be private.
            let all = match group.ip {
                Some(ip) => vec![ip],
                None => names.resolve(&self.world, (&group.host, group.port)).await,
            };
            let keys = self.entries.keys().filter(|_| !all.is_empty());
            let at = |key: &[u8; 32]| {
                let used = all.clone();
                (
                    *key,
                    At {
                        all: used.clone(),
                        used,
                    },
                )
            };
            return keys.map(at).collect();
        }
        let mut order = ranking(self.live(), locator, bucket);
        order.truncate(NAMES);
        let (mut places, mut networks) = (Vec::new(), HashSet::new());
        for some in order.chunks(PLACES) {
            let found = some
                .iter()
                .map(|key| self.world.resolve(name_of(&self.entries[key].url)));
            for (key, addresses) in some.iter().zip(join_all(found).await) {
                let used = takes_place(&addresses, &mut networks, |ip| self.world.public(ip));
                if let (true, Some(used)) = (places.len() < PLACES, used) {
                    let all = addresses;
                    places.push((*key, At { all, used }));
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
        let (name, authorities, access) = match &self.group {
            Some(group) => (&*group.host, &group.authorities[..], Some(&*group.access)),
            None => (name_of(url).0, &[][..], None),
        };
        let client = self.world.client(name, addresses, authorities)?;
        let request = client
            .post(format!("{url}{PATH}"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&Asked { request, access }).ok()?);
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
    /// peer's meeting: with the same one, volunteers know it again. From then
    /// on `names` leads to the relays of the link only where they were checked.
    pub(crate) async fn find(
        &self,
        code: &Code,
        own: &[u8; 32],
        names: &Names,
    ) -> Result<Link, MeetError> {
        let locator = code.locator().ok_or(MeetError::OneNetwork)?;
        let end = Instant::now() + WITHIN;
        let every = match &self.group {
            Some(_) => vec![0],
            None => buckets(self.world.now()),
        };
        let every = every
            .iter()
            .map(|bucket| self.places(locator, *bucket, names));
        let every = join_all(every);
        let once: HashMap<_, _> = every.await.into_iter().flatten().collect();
        let mut asking: FuturesUnordered<_> = once
            .iter()
            .map(|(key, at)| async move {
                let caller = secret(own, key, locator);
                let request = Request::Lookup { locator, caller };
                self.ask(key, &at.used, &request).await
            })
            .collect();
        let (mut hint, mut crowded, mut until) = (None, false, end);
        let mut failure = MeetError::NoAnswer;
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
                Some(Answer::Refused { reason }) => {
                    crowded |= reason == "crowded";
                    failure = match reason.as_str() {
                        "denied" => MeetError::Denied,
                        "unknown" => MeetError::Unknown,
                        "busy" => MeetError::Busy,
                        _ => MeetError::NoAnswer,
                    };
                }
                Some(Answer::Held { .. }) | None => {}
            }
        }
        let Some(hint) = hint else {
            return Err(match &self.group {
                _ if crowded => MeetError::Crowded,
                None => MeetError::NotFound,
                Some(_) => failure,
            });
        };
        let mut link = read_hint(&hint, |ip| self.world.public(ip)).ok_or(MeetError::BadHint)?;
        if self.group.is_some() {
            // The policy comes before any name here (§11.12).
            link.relays.retain(|relay| names.may_use(relay));
        } else if names.proxied {
            link.relays.clear();
        }
        if link.relays.is_empty() && link.addrs.is_empty() {
            return Err(match names.proxied {
                true => MeetError::Proxy,
                false => MeetError::NoRoute,
            });
        }
        names.check(&link.relays, &self.world).await?;
        Ok(link)
    }

    /// Where the relays of this peer's own `hint` are. Behind a proxy no name of
    /// a relay is looked up here.
    async fn relays_of(&self, hint: &str, names: &Names) -> Relays {
        let Some(link) = read_hint(hint, |ip| self.world.public(ip)) else {
            return Relays::default();
        };
        if names.proxied && !link.relays.is_empty() {
            return Relays::default();
        }
        let mut relays = Relays::default();
        let hosts = link
            .relays
            .iter()
            .filter_map(|url| relay_host(url))
            .filter(|(name, _)| relays.names.insert(plain(name)));
        for found in join_all(hosts.map(|at| self.world.resolve(at))).await {
            if found.is_empty() {
                return Relays::default();
            }
            relays.networks.extend(found.into_iter().map(network));
        }
        relays.known = true;
        relays
    }

    /// Makes a code of `state`, and has volunteers hold the public part of
    /// `link`, which leads to this peer.
    pub(crate) async fn show(
        &self,
        link: &Link,
        state: &State,
        own: &[u8; 32],
        lifetime: Duration,
        names: &Names,
    ) -> Result<Shown, MeetError> {
        let hint = write_hint(link, |ip| self.world.public(ip)).ok_or(MeetError::NoWay)?;
        let relays = match &self.group {
            // There is no other place to put first.
            Some(_) => Relays::default(),
            None => self.relays_of(&hint, names).await,
        };
        for attempt in 1..=CODES {
            let ends = self.world.now() + lifetime.min(LONGEST).as_secs();
            let (code, expires_ms) = state
                .open(X_SHORT_CODE, lifetime, &HashSet::new(), true)
                .map_err(|error| MeetError::Code(error.to_string()))?;
            let held = Arc::new(Held {
                volunteers: self.clone(),
                own: *own,
                locator: code.locator().unwrap_or_default().to_owned(),
                hint: hint.clone(),
                near: AtomicBool::new(!relays.known),
                relays: relays.clone(),
                names: names.clone(),
                ends,
                asked: Mutex::default(),
                taken: AtomicBool::new(false),
                refusal: Mutex::new(MeetError::NoAnswer),
                ended: Mutex::default(),
            });
            let bucket = self.world.now() / BUCKET;
            if held.register(bucket).await {
                let renewing = held.clone();
                let withdraw = state.withdrawal(code.slot(), expires_ms);
                let renewing = n0_future::task::spawn(async move {
                    if let Some(reason) = renewing.renew(bucket).await {
                        let held = renewing.clone();
                        let close = move || {
                            let mut ended = lock(&held.ended);
                            *ended = match withdraw() {
                                Ok(false) => None,
                                result => Some(result.map(|_| reason)),
                            };
                        };
                        if let Err(error) = tokio::task::spawn_blocking(close).await {
                            *lock(&renewing.ended) = Some(Err(StateError::new(error)));
                        }
                    }
                });
                return Ok(Shown {
                    code,
                    expires_ms,
                    held,
                    renewing: AbortOnDropHandle::new(renewing),
                });
            }
            // Nobody hears this code, so it just runs out.
            held.release().await;
            let taken = held.taken.load(Ordering::Relaxed);
            if self.group.is_some() && (!taken || attempt == CODES) {
                return Err(if taken {
                    MeetError::Taken
                } else {
                    lock(&held.refusal).clone()
                });
            }
            if !taken {
                break;
            }
        }
        Err(MeetError::TooFewVolunteers)
    }
}

/// A code that volunteers hold the hint for. They get it again every ten
/// minutes while the code lasts. Dropped without [`close`](Self::close), it
/// leaves the hint with them for ten minutes at most.
pub struct Shown {
    code: Code,
    expires_ms: u64,
    held: Arc<Held>,
    renewing: AbortOnDropHandle<()>,
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Shown").field(&self.code).finish()
    }
}

impl Shown {
    /// For the one person who has to hear it.
    #[must_use]
    pub fn code(&self) -> &Code {
        &self.code
    }

    /// Why the code no longer works. `None` while it does. `state` is the one
    /// that [`Node::show_code`](crate::Node::show_code) got.
    pub fn end(&self, state: &State) -> Result<Option<CodeEnd>, StateError> {
        let status = state.code_end(self.code.slot(), self.expires_ms)?;
        lock(&self.held.ended)
            .clone()
            .transpose()
            .map(|end| end.or(status))
    }

    /// Whether the relays of the hint are known to be in other networks than
    /// each volunteer that was told where this peer is. `false` also if that is
    /// not known, such as behind a proxy, and it may become `false` later. With
    /// no relay in the hint it is `true`.
    ///
    /// Another network is no proof of another operator: one party can have
    /// servers in two. And nobody is anonymous here: the caller asks a volunteer
    /// that was passed over too, and a relay sees where both devices are.
    #[must_use]
    pub fn relay_on_another_network(&self) -> bool {
        !self.held.near.load(Ordering::Relaxed)
    }

    /// Has the volunteers forget where this peer is. Call it once the code was
    /// used or is over. To take back a code that still works, call
    /// [`State::close_codes`] as well.
    pub async fn close(self) {
        drop(self.renewing);
        self.held.release().await;
    }
}

/// The addresses of a volunteer.
struct At {
    /// What its name gives.
    all: Vec<IpAddr>,
    /// Those that this peer goes to.
    used: Vec<IpAddr>,
}

/// The relays that a hint names.
#[derive(Clone, Default)]
struct Relays {
    names: HashSet<String>,
    networks: HashSet<IpAddr>,
    /// Whether `networks` holds those of every relay.
    known: bool,
}

/// The hint of one code, and who may hold it.
struct Held {
    volunteers: Volunteers,
    own: [u8; 32],
    locator: String,
    hint: String,
    relays: Relays,
    names: Names,
    /// Whether a volunteer that may have the hint is, or may be, in the network
    /// of a relay of it.
    near: AtomicBool,
    /// When the code ends, in seconds since 1970.
    ends: u64,
    asked: Mutex<HashMap<[u8; 32], Vec<IpAddr>>>,
    /// Whether another device has this locator.
    taken: AtomicBool,
    /// Why the directory refused registration, or the default for silence.
    refusal: Mutex<MeetError>,
    ended: Mutex<Option<Result<CodeEnd, StateError>>>,
}

impl Held {
    fn left(&self) -> u64 {
        let left = self.ends.saturating_sub(self.volunteers.world.now());
        left.min(BUCKET)
    }

    /// Whether a volunteer is a relay of the hint, or in the network of one.
    fn is_near(&self, key: &[u8; 32], addresses: &[IpAddr]) -> bool {
        let (name, _) = name_of(&self.volunteers.entries[key].url);
        self.relays.names.contains(&plain(name)) || shares(addresses, &self.relays.networks)
    }

    async fn hold(&self, key: &[u8; 32], at: &At, held: &AtomicUsize) {
        let seconds = self.left();
        if seconds == 0 {
            return;
        }
        // Also without an answer it may hold the hint.
        lock(&self.asked).insert(*key, at.used.clone());
        if self.is_near(key, &at.all) {
            self.near.store(true, Ordering::Relaxed);
        }
        let request = Request::Register {
            locator: &self.locator,
            hint: &self.hint,
            owner: secret(&self.own, key, &self.locator),
            seconds,
        };
        match self.volunteers.ask(key, &at.used, &request).await {
            Some(Answer::Held { seconds }) if seconds > 0 => {
                held.fetch_add(1, Ordering::Relaxed);
            }
            Some(Answer::Refused { reason }) if reason == "taken" => {
                self.taken.store(true, Ordering::Relaxed);
            }
            Some(Answer::Refused { reason }) if reason == "denied" => {
                *lock(&self.refusal) = MeetError::Denied;
            }
            Some(Answer::Refused { reason }) if reason == "busy" => {
                *lock(&self.refusal) = MeetError::Busy;
            }
            _ => {}
        }
    }

    /// Whether enough volunteers of the bucket of now hold the hint. Each
    /// counts at once, also if the time ends before the others answered.
    async fn register(&self, bucket: u64) -> bool {
        let valid = self.volunteers.live().count();
        let held = AtomicUsize::new(0);
        let round = async {
            let mut places = self
                .volunteers
                .places(&self.locator, bucket, &self.names)
                .await;
            // Those come last, so they hold the hint only if too few others do.
            places.sort_by_key(|(key, at)| self.is_near(key, &at.all));
            let (first, more) = places.split_at(places.len().min(HOLDERS));
            join_all(first.iter().map(|(key, at)| self.hold(key, at, &held))).await;
            let missing = HOLDERS - held.load(Ordering::Relaxed);
            let more = more.iter().take(missing);
            join_all(more.map(|(key, at)| self.hold(key, at, &held))).await;
        };
        let _ = timeout(WITHIN, round).await;
        self.left() > 0 && !self.taken.load(Ordering::Relaxed) && enough(valid, held.into_inner())
    }

    /// Registers at the volunteers of each new bucket, while the code lasts.
    async fn renew(&self, mut bucket: u64) -> Option<CodeEnd> {
        loop {
            // The first answers may already have crossed into the next bucket.
            let next = (bucket + 1) * BUCKET + 1;
            tokio::time::sleep(Duration::from_secs(
                next.saturating_sub(self.volunteers.world.now()),
            ))
            .await;
            if self.left() < 1 {
                return None;
            }
            bucket = self.volunteers.world.now() / BUCKET;
            if !self.register(bucket).await && self.volunteers.group.is_some() {
                return Some(match *lock(&self.refusal) {
                    _ if self.taken.load(Ordering::Relaxed) => CodeEnd::DirectoryTaken,
                    MeetError::Denied => CodeEnd::DirectoryDenied,
                    MeetError::Busy => CodeEnd::DirectoryBusy,
                    _ => CodeEnd::DirectoryLost,
                });
            }
        }
    }

    async fn release(&self) {
        let asked = std::mem::take(&mut *lock(&self.asked));
        let all = asked.iter().map(|(key, addresses)| async move {
            let request = Request::Release {
                locator: &self.locator,
                owner: secret(&self.own, key, &self.locator),
            };
            self.volunteers.ask(key, addresses, &request).await
        });
        join_all(all).await;
    }
}

/// What this reaches. Only tests and debug builds can put another one in its
/// place: a release build has neither the field nor the code for it.
#[derive(Clone)]
struct World {
    #[cfg(any(test, debug_assertions))]
    test: Option<Elsewhere>,
}

/// Volunteers on 127.0.0.1, whatever their names are.
#[cfg(any(test, debug_assertions))]
#[derive(Clone)]
struct Elsewhere {
    /// What the time was at an instant. `None` is the time of this computer.
    clock: Option<(u64, Instant)>,
    /// A name that is missing here never gets an answer. `None` gives every name one public address, and lets a hint name
    /// loopback, for a program that runs beside a real relay.
    names: Option<HashMap<String, Vec<IpAddr>>>,
    root: rustls_pki_types::CertificateDer<'static>,
    /// Every name that was looked up.
    #[cfg(test)]
    looked_up: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl World {
    fn new() -> Self {
        Self {
            #[cfg(any(test, debug_assertions))]
            test: std::env::var_os("PEERDROP_TEST_VOLUNTEERS").map(|file| {
                use rustls_pki_types::pem::PemObject;
                let root = rustls_pki_types::CertificateDer::from_pem_file(file);
                Elsewhere {
                    clock: None,
                    names: None,
                    root: root.expect("PEERDROP_TEST_VOLUNTEERS is a certificate"),
                    #[cfg(test)]
                    looked_up: Default::default(),
                }
            }),
        }
    }

    fn now(&self) -> u64 {
        #[cfg(any(test, debug_assertions))]
        if let Some((then, since)) = self.test.as_ref().and_then(|test| test.clock) {
            return then + since.elapsed().as_secs();
        }
        now_ms() / 1000
    }

    fn public(&self, ip: IpAddr) -> bool {
        #[cfg(any(test, debug_assertions))]
        if ip.is_loopback() && self.test.as_ref().is_some_and(|test| test.names.is_none()) {
            return true;
        }
        public(ip)
    }

    /// Where the relay at `addresses` is reached: a real one beside this program
    /// has a made-up address.
    fn reached(&self, addresses: Vec<IpAddr>) -> Vec<IpAddr> {
        #[cfg(any(test, debug_assertions))]
        if self.test.as_ref().is_some_and(|test| test.names.is_none()) {
            return vec![Ipv4Addr::LOCALHOST.into()];
        }
        addresses
    }

    /// Every address of a name, or none.
    async fn resolve(&self, at: (&str, u16)) -> Vec<IpAddr> {
        timeout(NAME, self.look_up(at)).await.unwrap_or_default()
    }

    async fn look_up(&self, (name, port): (&str, u16)) -> Vec<IpAddr> {
        #[cfg(any(test, debug_assertions))]
        if let Some(test) = &self.test {
            #[cfg(test)]
            test.looked_up.lock().unwrap().push(name.to_owned());
            return match &test.names {
                Some(names) => match names.get(name) {
                    Some(found) => found.clone(),
                    None => std::future::pending().await,
                },
                None => vec![Ipv4Addr::new(5, 6, 7, 8).into()],
            };
        }
        match tokio::net::lookup_host((name, port)).await {
            Ok(found) => found.map(|at| at.ip()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// A client that reaches `name` only at `addresses`, which were checked:
    /// it does not look the name up again.
    fn client(
        &self,
        name: &str,
        addresses: &[IpAddr],
        authorities: &[rustls_pki_types::CertificateDer<'static>],
    ) -> Option<reqwest::Client> {
        let trust = iroh::tls::CaTlsConfig::default().with_extra_roots(authorities.iter().cloned());
        #[cfg(any(test, debug_assertions))]
        let trust = match &self.test {
            Some(test) => trust.with_extra_roots([test.root.clone()]),
            None => trust,
        };
        #[cfg(any(test, debug_assertions))]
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
    #[serde(rename = "x-rendezvous_register")]
    Register {
        locator: &'a str,
        hint: &'a str,
        owner: String,
        seconds: u64,
    },
    #[serde(rename = "x-rendezvous_release")]
    Release { locator: &'a str, owner: String },
}

/// A request, with the token of a group for its directory.
#[derive(Serialize)]
struct Asked<'a> {
    #[serde(flatten)]
    request: &'a Request<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    access: Option<&'a str>,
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

/// Whether `held` volunteers are enough for a listener whose list has `valid`
/// ones. The places don't count: one volunteer could leave only itself there.
fn enough(valid: usize, held: usize) -> bool {
    held >= if valid < HOLDERS { 1 } else { 2 }
}

/// Whether one of the addresses is in one of the networks.
fn shares(addresses: &[IpAddr], networks: &HashSet<IpAddr>) -> bool {
    addresses.iter().any(|ip| networks.contains(&network(*ip)))
}

/// Where a volunteer is reached if it gets a place, which takes its networks.
/// It counts with one network of each family, that of its smallest address, so
/// its name can't keep the others out by listing theirs.
fn takes_place(
    all: &[IpAddr],
    networks: &mut HashSet<IpAddr>,
    public: impl Fn(IpAddr) -> bool,
) -> Option<Vec<IpAddr>> {
    if all.is_empty() || !all.iter().all(|ip| public(*ip)) {
        return None;
    }
    let least = |v4| all.iter().filter(|ip| ip.is_ipv4() == v4).min();
    let own = [least(true), least(false)].map(|ip| ip.map(|ip| network(*ip)));
    let mut used = all.to_vec();
    used.retain(|ip| own.contains(&Some(network(*ip))));
    if shares(&used, networks) {
        return None;
    }
    networks.extend(own.into_iter().flatten());
    Some(used)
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

/// The hint for as many of the public ways in `to` as fit, or `None` if there
/// is none.
fn write_hint(to: &Link, public: impl Fn(IpAddr) -> bool) -> Option<String> {
    let mut link = Link::new(to.peer.clone(), Mode::Push);
    let fits = |link: &Link| read_hint(&super::link::expose(link), &public).is_some();
    for relay in &to.relays {
        link.relays.push(relay.clone());
        if !fits(&link) {
            link.relays.pop();
        }
    }
    for address in &to.addrs {
        link.addrs.push(*address);
        if !fits(&link) {
            link.addrs.pop();
        }
    }
    fits(&link).then(|| super::link::expose(&link))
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

/// The host, the port, and the IP address if the host is one.
fn directory_address(text: &str) -> Option<(String, u16, Option<IpAddr>)> {
    let middle = text.strip_prefix("https://")?;
    let middle = middle.strip_suffix('/').unwrap_or(middle);
    let (host, port, ip) = if let Some(rest) = middle.strip_prefix('[') {
        let (host, port) = rest.split_once(']')?;
        let port = if port.is_empty() { ":443" } else { port };
        let ip: Ipv6Addr = host.parse().ok()?;
        (host, port.strip_prefix(':')?, Some(IpAddr::V6(ip)))
    } else {
        let (host, port) = middle.split_once(':').unwrap_or((middle, "443"));
        let ip = match host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            true => Some(IpAddr::V4(host.parse().ok()?)),
            false => link::host(&format!("{host}:{port}")).then_some(None)?,
        };
        (host, port, ip)
    };
    link::port(port).then_some(())?;
    Some((host.to_owned(), port.parse().ok()?, ip))
}

/// The name and port of an entry's `url`, whose form was checked.
fn name_of(url: &str) -> (&str, u16) {
    relay_host(url).unwrap_or_default()
}

#[cfg(test)]
mod tests;
