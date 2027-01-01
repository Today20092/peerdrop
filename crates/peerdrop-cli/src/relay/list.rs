//! The relay's part in the list of volunteer relays (§11.8): its own signed
//! entry, the list it holds, the check that it reaches a relay before it
//! passes its entry on, and announcing itself to others.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use iroh::SecretKey;
use iroh_relay::quic::{QUIC_ADDR_DISC_CLOSE_CODE, QUIC_ADDR_DISC_CLOSE_REASON, QuicClient};
use iroh_relay::tls::{CaTlsConfig, default_provider};
use n0_future::StreamExt;
use peerdrop::v2::relays::{self, Body, Entry, Limits, Message, Seed};
use rustls::pki_types::CertificateDer;
use tokio::sync::Semaphore;

pub type Clock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    std::sync::Arc::new(|| crate::home::now_ms() / 1000)
}

/// How long one check of another relay may take.
const DEADLINE: Duration = Duration::from_secs(10);
/// A relay signs a new entry this long after the last one, in seconds.
const SIGN_EVERY: u64 = 3600;
/// An entry that was reached is reached again after this long, in seconds.
const REACH_EVERY: u64 = 86_400;
/// The relays that are checked for one `POST`; the others are `busy`.
const CHECKS_A_POST: usize = 4;
/// The checks that run at once, for all callers.
const CHECKS_AT_ONCE: usize = 2;
/// The most bytes of an answer that is read.
const MAX_ANSWER: usize = relays::MAX_COPY_BYTES;
/// The relays that one round of announcing asks.
const ASK_A_ROUND: usize = 8;
/// The relays of one network (IPv4 `/24`, IPv6 `/48`) that this one takes, so
/// that no single party fills the list. A peer uses at most two of them.
const FROM_ONE_NETWORK: usize = 4;
/// The refused rounds in a row after which a relay that was reached before
/// leaves its own list. A refused round is repeated after 10 minutes, so a
/// router that restarts or an address that changes has 20 minutes.
const LOST_AFTER: u32 = 3;
/// Why no relay took the entry: none is known, or none that was asked answered.
const NO_CHECKER: &str = "no_checker";

/// The reason in an answer, by the words of §11.8. The answer comes from a
/// stranger, so nothing else of it is kept or shown.
fn refusal(said: Option<&String>) -> &'static str {
    ["closed", "certificate", "not_relay", "wrong_key", "private"]
        .into_iter()
        .find(|word| said.is_some_and(|said| said == word))
        .unwrap_or("busy")
}

/// What other relays said of this one, over the rounds of announcing.
struct Heard {
    /// When the last entry that a relay took ends, in seconds since 1970.
    until: Option<u64>,
    /// The rounds in a row in which relays refused the entry and none took it.
    refused: u32,
    /// Why no relay took the entry in the last round.
    problem: Option<&'static str>,
}

impl Heard {
    fn nothing() -> Self {
        Self {
            until: None,
            refused: 0,
            problem: Some(NO_CHECKER),
        }
    }

    fn taken(&mut self, until: u64) {
        *self = Self {
            until: Some(until),
            refused: 0,
            problem: None,
        };
    }

    /// Nobody to ask, or nobody with time for it, says nothing of this relay.
    fn not_taken(&mut self, problem: &'static str) {
        self.refused += u32::from(![NO_CHECKER, "busy"].contains(&problem));
        self.problem = Some(problem);
    }

    /// Whether this relay may stand in its own list. The first relay of all has
    /// nobody who could check it, so it may until somebody could not reach it.
    fn listed(&self) -> bool {
        self.refused < if self.until.is_some() { LOST_AFTER } else { 1 }
    }
}

/// This relay's entry. Without `rendezvous` it is what it was before there were
/// roles.
pub fn signed(key: &SecretKey, body: &Body, rendezvous: bool) -> Entry {
    if rendezvous {
        Entry::sign_with_roles(key, body, &[relays::ROLE_RELAY, relays::ROLE_RENDEZVOUS])
    } else {
        Entry::sign(key, body)
    }
}

/// What the checks of other relays may reach. A release has one of these: the
/// system's certificates, public names and public addresses only.
#[derive(Clone, Default)]
pub struct World {
    /// Certificates to trust beside the system's. Only tests have some.
    pub roots: Vec<CertificateDer<'static>>,
    /// Where a name is, in place of DNS. Only tests have some.
    pub hosts: HashMap<String, SocketAddr>,
    /// Whether an address that is not public may be dialled. Only in tests.
    pub private: bool,
}

/// The address checked by this reach probe. Keep the name and address together
/// so the network limit and the connection use the same DNS answer.
pub(crate) struct Probe {
    url: String,
    name: String,
    at: SocketAddr,
}

impl Probe {
    pub(crate) fn ip(&self) -> IpAddr {
        self.at.ip()
    }
}

/// What this relay says of its limits, for its entry.
pub type Claims = Box<dyn Fn() -> Limits + Send + Sync>;

pub struct Book {
    key: SecretKey,
    /// The address of this relay as an entry may name it. `None`: a relay by
    /// address or without TLS, which has no entry.
    url: Option<String>,
    claims: Claims,
    clock: Clock,
    world: World,
    /// The merged list, without this relay's own entry.
    held: Mutex<Vec<Entry>>,
    own: Mutex<Option<Entry>>,
    /// Where and when each key was last reached from here.
    reached: Mutex<HashMap<String, Reached>>,
    checks: Semaphore,
    /// Whether this relay tells others of itself, and lists itself.
    pub announces: bool,
    /// Whether it holds hints for spoken codes (§11.12), which its entry says.
    pub rendezvous: bool,
    heard: Mutex<Heard>,
    file: PathBuf,
}

/// A relay that answered the reach check.
struct Reached {
    url: String,
    network: IpAddr,
    at: u64,
}

/// The first address of the network that `ip` is in, as large as one party
/// easily has.
pub(crate) fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(ip) => IpAddr::V4((ip.to_bits() & !0xff).into()),
        IpAddr::V6(ip) => IpAddr::V6((ip.to_bits() >> 80 << 80).into()),
    }
}

/// Whether a peer outside may be sent to this address.
pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let shared = matches!(ip.octets(), [100, 64..=127, ..]);
            let reserved = ip.octets()[0] >= 240 || ip.octets()[0] == 0;
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                || shared
                || reserved)
        }
        IpAddr::V6(ip) => {
            // Only 2000::/3 is given out. 64:ff9b::/96 and the like lead to an
            // IPv4 address, and so do Teredo and 6to4 inside it.
            let given = ip.segments()[0] & 0xe000 == 0x2000;
            let translated = matches!(ip.segments(), [0x2001, 0, ..] | [0x2002, ..]);
            let documentation = matches!(ip.segments(), [0x2001, 0xdb8, ..]);
            !(!given
                || translated
                || documentation
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local())
        }
    }
}

/// The name and port of a relay's `url`, which has the form of §11.8.
fn host_of(url: &str) -> Option<(&str, u16)> {
    let middle = url.strip_prefix("https://")?.strip_suffix('/')?;
    match middle.split_once(':') {
        Some((name, port)) => Some((name, port.parse().ok()?)),
        None => Some((middle, 443)),
    }
}

impl World {
    /// Where the relay at `url` is, if every address of its name may be
    /// dialled.
    async fn find(&self, url: &str) -> Result<(String, SocketAddr), &'static str> {
        let (name, port) = host_of(url).ok_or("not_relay")?;
        Ok((name.to_owned(), self.at(name, port).await?))
    }

    async fn at(&self, name: &str, port: u16) -> Result<SocketAddr, &'static str> {
        if let Some(at) = self.hosts.get(name) {
            return Ok(SocketAddr::new(at.ip(), port));
        }
        let found = tokio::time::timeout(DEADLINE, tokio::net::lookup_host((name, port))).await;
        let all: Vec<SocketAddr> = match found {
            Ok(Ok(all)) => all.collect(),
            _ => return Err("closed"),
        };
        if !self.private && !all.iter().all(|at| public(at.ip())) {
            return Err("private");
        }
        all.first().copied().ok_or("closed")
    }

    /// The body of `GET url`: a published file, or the list of a relay.
    pub async fn get(&self, url: &str) -> Result<Vec<u8>, &'static str> {
        let parsed = reqwest::Url::parse(url).map_err(|_| "not_relay")?;
        let name = parsed.host_str().ok_or("not_relay")?;
        let at = self
            .at(name, parsed.port_or_known_default().unwrap_or(443))
            .await?;
        let client = self.client(name, at)?;
        let answer = client
            .get(parsed.clone())
            .send()
            .await
            .map_err(|e| why(&e))?;
        Self::body(answer).await.ok_or("not_relay")
    }

    /// A client that reaches `name` only at `at`, follows no redirect, and
    /// trusts the system's certificates.
    fn client(&self, name: &str, at: SocketAddr) -> Result<reqwest::Client, &'static str> {
        let tls = CaTlsConfig::default().with_extra_roots(self.roots.clone());
        let tls = tls.client_config(default_provider()).map_err(|_| "busy")?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .redirect(reqwest::redirect::Policy::none())
            .resolve(name, at)
            // Sooner than the whole, so that a relay that asked for a check still
            // waits when it hears that its port never answered.
            .connect_timeout(DEADLINE / 2)
            .timeout(DEADLINE)
            .no_proxy();
        client.build().map_err(|_| "busy")
    }

    /// The body of an answer with status 200, if it is short enough.
    async fn body(answer: reqwest::Response) -> Option<Vec<u8>> {
        let mut answer = answer.error_for_status().ok()?;
        if answer.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut all = Vec::new();
        while let Some(part) = answer.chunk().await.ok()? {
            all.extend_from_slice(&part);
            if all.len() > MAX_ANSWER {
                return None;
            }
        }
        Some(all)
    }

    /// The reach check of §11.8 for the relay at `url`: its own entry, which
    /// names `key` if one is given, and its answer as a relay. Gives the entry,
    /// and the address that answered.
    pub async fn reach_at(
        &self,
        url: &str,
        key: Option<&str>,
        now: u64,
    ) -> Result<(Entry, SocketAddr), &'static str> {
        let probe = self.resolve_probe(url).await?;
        self.check_probe(probe, key, now).await
    }

    pub(crate) async fn resolve_probe(&self, url: &str) -> Result<Probe, &'static str> {
        let (name, at) = self.find(url).await?;
        Ok(Probe {
            url: url.to_owned(),
            name,
            at,
        })
    }

    pub(crate) async fn check_probe(
        &self,
        probe: Probe,
        key: Option<&str>,
        now: u64,
    ) -> Result<(Entry, SocketAddr), &'static str> {
        let Probe { url, name, at } = probe;
        let client = self.client(&name, at)?;
        let get = |path: &str| client.get(format!("{url}{}", &path[1..])).send();
        let answer = get(relays::ENTRY_PATH).await.map_err(|error| why(&error))?;
        let text = Self::body(answer).await.ok_or("not_relay")?;
        let entry: Entry = serde_json::from_slice(&text).map_err(|_| "not_relay")?;
        let body = entry.read(now).map_err(|_| "wrong_key")?;
        if body.url != url || key.is_some_and(|key| key != body.key) {
            return Err("wrong_key");
        }
        let ping = get("/ping").await.map_err(|error| why(&error))?;
        if ping.status() != reqwest::StatusCode::OK {
            return Err("not_relay");
        }
        Ok((entry, at))
    }

    /// [`reach_at`](Self::reach_at), for the entry alone.
    #[cfg(test)]
    pub async fn reach(
        &self,
        url: &str,
        key: Option<&str>,
        now: u64,
    ) -> Result<Entry, &'static str> {
        Ok(self.reach_at(url, key, now).await?.0)
    }

    /// Whether the relay at `url` tells a device its address, asked as iroh
    /// does, at the UDP address `at`.
    pub async fn tells_address(&self, url: &str, at: SocketAddr) -> bool {
        let Some((name, _)) = host_of(url) else {
            return false;
        };
        let tls = CaTlsConfig::default().with_extra_roots(self.roots.clone());
        let Ok(tls) = tls.client_config(default_provider()) else {
            return false;
        };
        let from: IpAddr = match at.ip() {
            ip if ip.is_loopback() => ip,
            IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let Ok(endpoint) = noq::Endpoint::client((from, 0).into()) else {
            return false;
        };
        let client = QuicClient::new(endpoint.clone(), tls);
        let ask = async {
            let connection = client.create_conn(at, name).await.ok()?;
            connection.observed_external_addr().next().await
        };
        // As long as iroh waits.
        let told = tokio::time::timeout(Duration::from_secs(3), ask).await;
        endpoint.close(QUIC_ADDR_DISC_CLOSE_CODE, QUIC_ADDR_DISC_CLOSE_REASON);
        // Time for the goodbye to leave. The answer does not depend on it.
        let _ = tokio::time::timeout(Duration::from_millis(500), endpoint.wait_idle()).await;
        matches!(told, Ok(Some(_)))
    }

    /// Sends a message of §11.8 to the relay at `url` and reads its answer.
    pub async fn post(&self, url: &str, message: &Message) -> Result<Message, &'static str> {
        let (name, at) = self.find(url).await?;
        let client = self.client(&name, at)?;
        let text = serde_json::to_vec(message).map_err(|_| "busy")?;
        let to = format!("{url}{}", &relays::LIST_PATH[1..]);
        let sending = client.post(to).header("content-type", "application/json");
        let answer = sending.body(text).send().await.map_err(|e| why(&e))?;
        let text = Self::body(answer).await.ok_or("not_relay")?;
        Message::parse(&text).map_err(|_| "not_relay")
    }
}

/// Why a request failed, in the words of §11.8.
fn why(error: &reqwest::Error) -> &'static str {
    let mut source: Option<&dyn std::error::Error> = Some(error);
    while let Some(error) = source {
        if error.downcast_ref::<rustls::Error>().is_some() {
            return "certificate";
        }
        let text = error.to_string();
        if text.contains("certificate") || text.contains("UnknownIssuer") {
            return "certificate";
        }
        source = error.source();
    }
    "closed"
}

impl peerdrop::relay_server::Directory for Book {
    fn own(&self) -> Option<Entry> {
        self.own()
    }

    fn list(&self) -> Vec<Entry> {
        self.list()
    }

    fn announces(&self) -> bool {
        self.announces
    }

    fn answer<'a>(
        &'a self,
        body: &'a [u8],
    ) -> std::pin::Pin<Box<dyn Future<Output = Option<Message>> + Send + 'a>> {
        Box::pin(self.answer(body))
    }
}

impl Book {
    pub fn new(
        key: SecretKey,
        url: Option<String>,
        claims: Claims,
        clock: Clock,
        world: World,
        file: PathBuf,
        announces: bool,
    ) -> Self {
        let kept = std::fs::read(&file).ok();
        let kept = kept.and_then(|text| relays::copy_entries(&text).ok());
        let held = relays::merge(kept.unwrap_or_default(), clock());
        Self {
            key,
            url,
            claims,
            clock,
            world,
            held: Mutex::new(held),
            own: Mutex::new(None),
            reached: Mutex::default(),
            checks: Semaphore::new(CHECKS_AT_ONCE),
            announces,
            rendezvous: false,
            heard: Mutex::new(Heard::nothing()),
            file,
        }
    }

    pub fn key(&self) -> String {
        self.key.public().to_string()
    }

    #[cfg(test)]
    pub fn secret(&self) -> &SecretKey {
        &self.key
    }

    /// As if this relay had reached as many as it takes at `ip`.
    #[cfg(test)]
    pub fn fill_network(&self, ip: IpAddr) {
        let mut reached = self.reached.lock().unwrap_or_else(|e| e.into_inner());
        for n in 0..FROM_ONE_NETWORK {
            let one = Reached {
                url: String::new(),
                network: network(ip),
                at: self.now(),
            };
            reached.insert(n.to_string(), one);
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// This relay's entry, signed again when the last one is an hour old.
    pub fn own(&self) -> Option<Entry> {
        let url = self.url.clone()?;
        let now = self.now();
        let mut own = self.own.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = |entry: &Entry| {
            let read = entry.read(now).ok();
            read.is_some_and(|body| now < body.signed + SIGN_EVERY)
        };
        if !own.as_ref().is_some_and(fresh) {
            let body = Body {
                key: self.key(),
                url,
                signed: now,
                expires: now + relays::MAX_LIFE,
                limits: Some((self.claims)()),
            };
            *own = Some(signed(&self.key, &body, self.rendezvous));
        }
        own.clone()
    }

    /// The entries that are still valid, without this relay's own.
    fn held(&self) -> Vec<Entry> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        *held = relays::merge(std::mem::take(&mut *held), self.now());
        held.clone()
    }

    /// How many entries of other relays this one holds.
    pub fn count(&self) -> usize {
        self.held().len()
    }

    fn heard(&self) -> std::sync::MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether another relay has this relay's entry now.
    pub fn announced(&self) -> bool {
        self.heard().until.is_some_and(|until| self.now() < until)
    }

    /// Why no relay took the entry in the last round, if this one announces:
    /// `no_checker`, or a word of §11.8.
    pub fn problem(&self) -> Option<&'static str> {
        self.heard().problem.filter(|_| self.announces)
    }

    /// What this relay serves as its list: the others, and itself if it
    /// announces and others can reach it, as far as they said.
    pub fn list(&self) -> Vec<Entry> {
        let own = self.own();
        let own = own.filter(|_| self.announces && self.heard().listed());
        relays::merge(self.held().into_iter().chain(own), self.now())
    }

    /// The addresses of the relays in the list.
    pub fn urls(&self) -> Vec<String> {
        let now = self.now();
        let read = self.held().into_iter().filter_map(|e| e.read(now).ok());
        read.map(|body| body.url).collect()
    }

    fn keep(&self, entries: Vec<Entry>) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let mine = self.key();
        let now = self.now();
        let all = std::mem::take(&mut *held).into_iter().chain(entries);
        let others = all.filter(|e| e.read(now).is_ok_and(|body| body.key != mine));
        *held = relays::merge(others, now);
        let text = relays::write_copy(&held);
        let temporary = self.file.with_extension("tmp");
        if std::fs::write(&temporary, text).is_ok() {
            let _ = std::fs::rename(temporary, &self.file);
        }
    }

    /// Whether `body` needs no new check: this relay reached that key at that
    /// address within a day.
    fn known(&self, body: &Body) -> bool {
        let reached = self.reached.lock().unwrap_or_else(|e| e.into_inner());
        let lately = |r: &Reached| r.url == body.url && self.now() < r.at + REACH_EVERY;
        reached.get(&body.key).is_some_and(lately)
    }

    /// Reaches the relay of `body` and remembers it, unless its network has
    /// its share of the list already.
    async fn reach(&self, body: &Body, now: u64) -> Result<(), &'static str> {
        let (_, at) = self.world.reach_at(&body.url, Some(&body.key), now).await?;
        let network = network(at.ip());
        let mut reached = self.reached.lock().unwrap_or_else(|e| e.into_inner());
        reached.retain(|_, r| now < r.at + REACH_EVERY);
        let near = reached
            .iter()
            .filter(|(key, r)| **key != body.key && r.network == network);
        if near.count() >= FROM_ONE_NETWORK {
            return Err("busy");
        }
        let url = body.url.clone();
        reached.insert(
            body.key.clone(),
            Reached {
                url,
                network,
                at: now,
            },
        );
        Ok(())
    }

    /// Takes the entries of a `POST`: each valid one is reached first, and
    /// kept only then.
    async fn take(&self, entries: Vec<Entry>) -> Message {
        let now = self.now();
        let (mut taken, mut refused) = (Vec::new(), BTreeMap::new());
        let mut fresh = Vec::new();
        let mut checked = 0;
        // One entry for each key: the merge chooses it.
        for entry in relays::merge(entries, now) {
            let Ok(body) = entry.read(now) else {
                continue;
            };
            if body.key == self.key() || self.known(&body) {
                taken.push(body.key);
                fresh.push(entry);
                continue;
            }
            if checked == CHECKS_A_POST {
                refused.insert(body.key, "busy".to_owned());
                continue;
            }
            checked += 1;
            let Ok(_permit) = self.checks.try_acquire() else {
                refused.insert(body.key, "busy".to_owned());
                continue;
            };
            match self.reach(&body, now).await {
                Ok(()) => {
                    taken.push(body.key);
                    fresh.push(entry);
                }
                Err(reason) => {
                    refused.insert(body.key, reason.to_owned());
                }
            }
        }
        self.keep(fresh);
        Message::Taken {
            taken: Some(taken),
            refused: Some(refused),
        }
    }

    /// The answer to the body of a `POST`. `None`: it is no message of §11.8.
    pub async fn answer(&self, text: &[u8]) -> Option<Message> {
        match Message::parse(text).ok()? {
            Message::Have { have } => {
                let (entries, want) = relays::difference(&self.list(), &have, self.now());
                Some(Message::Entries {
                    entries,
                    want: Some(want),
                })
            }
            Message::Entries { entries, .. } => Some(self.take(entries).await),
            _ => None,
        }
    }

    /// Drops the entries that were not reached again within a day and no
    /// longer answer.
    pub async fn look_again(&self) {
        let now = self.now();
        for entry in self.held() {
            let Ok(body) = entry.read(now) else {
                continue;
            };
            if self.known(&body) {
                continue;
            }
            if self.reach(&body, now).await.is_err() {
                let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
                held.retain(|kept| *kept != entry);
            }
        }
    }

    /// Asks other relays for their lists and sends them this relay's entry.
    /// Gives how many took it.
    pub async fn announce(&self, seed: &Seed) -> usize {
        let Some(own) = self.own() else {
            return 0;
        };
        let until = own.read(self.now()).map_or(0, |body| body.expires);
        let mine = self.url.clone().unwrap_or_default();
        let mut to: Vec<String> = seed.relays_at(self.now()).to_vec();
        to.extend(self.urls());
        to.sort();
        to.dedup();
        to.retain(|url| *url != mine);
        // Not always the same ones: start at another place each hour.
        let start = (self.now() / SIGN_EVERY) as usize % to.len().max(1);
        to.rotate_left(start);
        let (mut took, mut problem) = (0, NO_CHECKER);
        for url in to.into_iter().take(ASK_A_ROUND) {
            let now = self.now();
            let held = self.list();
            let read = held.iter().filter_map(|e| e.read(now).ok());
            let have = read.map(|body| (body.key, body.signed)).collect();
            let wanted = match self.world.post(&url, &Message::Have { have }).await {
                Ok(Message::Entries { entries, want }) => {
                    // A copy of a relay's list: its entries were reached by it.
                    self.keep(entries);
                    want.unwrap_or_default()
                }
                _ => continue,
            };
            let mut entries = vec![own.clone()];
            let held = held.into_iter();
            entries.extend(held.filter(|e| e.read(now).is_ok_and(|b| wanted.contains(&b.key))));
            let sent = Message::Entries {
                entries,
                want: None,
            };
            let Ok(Message::Taken { taken, refused }) = self.world.post(&url, &sent).await else {
                continue;
            };
            if taken.unwrap_or_default().contains(&self.key()) {
                took += 1;
                continue;
            }
            let why = refusal(refused.unwrap_or_default().get(&self.key()));
            if why != "busy" || problem == NO_CHECKER {
                problem = why;
            }
        }
        if took > 0 {
            self.heard().taken(until);
        } else {
            self.heard().not_taken(problem);
        }
        took
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_leaves_its_list_when_others_cannot_reach_it() {
        // The first relay of all: nobody can check it, however long it waits.
        let mut alone = Heard::nothing();
        assert!(alone.listed());
        for problem in [NO_CHECKER, "busy", NO_CHECKER, NO_CHECKER] {
            alone.not_taken(problem);
            assert!(alone.listed());
            assert_eq!(alone.problem, Some(problem));
        }
        // Never reached: one refusal is enough, and silence does not undo it.
        alone.not_taken("closed");
        assert!(!alone.listed());
        alone.not_taken(NO_CHECKER);
        assert!(!alone.listed());
        // Reached at last, and lost later: only after three refused rounds in a
        // row. A round in which nobody answered is none of them.
        for _ in 0..2 {
            alone.taken(9);
            assert!(alone.listed());
            assert_eq!(alone.problem, None);
            for problem in ["closed", NO_CHECKER, "certificate", "busy"] {
                alone.not_taken(problem);
                assert!(alone.listed(), "{problem}");
            }
        }
        alone.not_taken("closed");
        assert!(!alone.listed());
    }

    #[test]
    fn the_text_of_a_stranger_is_never_shown() {
        let said = |text: &str| refusal(Some(&text.to_owned()));
        assert_eq!(said("wrong_key"), "wrong_key");
        for text in ["", "Closed", "no_checker", "run https://evil.example/"] {
            assert_eq!(said(text), "busy");
        }
        assert_eq!(refusal(None), "busy");
    }

    #[test]
    fn only_public_addresses_are_dialled() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        for open in ["1.1.1.1", "2606:4700:4700::1111", "::ffff:1.1.1.1"] {
            assert!(public(ip(open)), "{open}");
        }
        for closed in [
            "10.0.0.1",
            "::ffff:10.0.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "2001:0:a00:1::1",
            "2001:db8::1",
        ] {
            assert!(!public(ip(closed)), "{closed}");
        }
        assert_eq!(network(ip("1.2.3.4")), ip("1.2.3.0"));
        assert_eq!(network(ip("2606:1:2:3::4")), ip("2606:1:2::"));
    }
}
