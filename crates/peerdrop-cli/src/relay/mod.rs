//! `relay`: carries traffic for peers that cannot reach each other directly,
//! for anybody, within limits that the owner sets. It is iroh's relay, with a
//! total rate, a data cap and the list of volunteer relays (§11.8) on top.

mod address;
pub(crate) mod list;
mod router;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use igd_next::PortMappingProtocol;
use iroh::SecretKey;
use iroh_relay::tls::{CaTlsConfig, default_provider};
use n0_future::StreamExt;
use peerdrop::relay_server::{Access, Config, Limits as Chosen, Period, Relay, Tls};
use peerdrop::v2::relays::{self, Body, Limits, Message, Seed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_rustls_acme::caches::DirCache;

use self::address::{Around, Found, Own};
use self::list::{Book, Clock, World, system_clock};
use self::router::{Route, Why};
use crate::home::Home;
use crate::reply::{Exit, Reply, Result};
use crate::service::Service;

/// The port a relay listens on unless another is given: no system keeps it
/// for administrators, as it does 443.
const PORT: u16 = 7443;
/// The UDP port on which devices ask a relay for their address. iroh asks on
/// no other, and the entry of a relay cannot name one.
const DISCOVERY: u16 = iroh_relay::defaults::DEFAULT_RELAY_QUIC_PORT;
/// How long the router has to answer.
const MAPPING: Duration = Duration::from_secs(8);
/// How often the router is asked again to keep the ports, in seconds.
const RENEW_EVERY: u64 = router::LEASE as u64 / 2;
/// How often the running relay writes down what it carried, in seconds.
const NOTE_EVERY: u64 = 5;
/// A 5-second renewal and this cleanup fit in the 12 seconds of `relay stop`.
/// The lookup of the outside address can be interrupted.
const CLOSING: Duration = Duration::from_millis(5500);
/// The pauses between two looks for a router that is away, in seconds: the
/// first one, and the longest.
const LOOK_AGAIN: (u64, u64) = (5, 60);
/// A note older than this is of a relay that no longer runs, in seconds.
const STALE: u64 = 30;
pub(crate) const BUILT_IN_SEED: &str = include_str!("seed.json");

#[derive(Debug, clap::Subcommand)]
pub enum RelayCommand {
    /// Run a relay that other people's transfers may pass through, within the
    /// limits you set. It sees who connects, from where and how much, never
    /// what is in a file
    ///
    /// Example: peerdrop relay run --name relay.example.org --save
    Run(Box<RunArgs>),
    /// Say whether a relay can be reached from outside, and if not, why.
    /// Without a URL: this machine's relay, asked of another relay. With one:
    /// that relay, from here
    ///
    /// Example: peerdrop relay check https://relay.example.org/
    Check {
        /// The relay to reach from here, such as https://relay.example.org/
        url: Option<String>,
        /// Ask this relay to reach yours, in place of those of the list
        #[arg(long, value_name = "URL", conflicts_with = "url")]
        via: Option<String>,
    },
    /// Show the limits, what the relay carried in this period, and how many
    /// devices are connected
    ///
    /// These are numbers and fixed words only.
    ///
    /// Example: peerdrop relay status
    Status,
    /// Run the relay in the background, now and after every start, with the
    /// settings that `relay run --save` kept
    ///
    /// Example: peerdrop relay install
    Install,
    /// Stop the background relay and take it out of the start
    ///
    /// Example: peerdrop relay uninstall
    Uninstall,
    /// Stop the relay that runs in this home. One that `relay install` keeps
    /// running starts again with the machine: `relay uninstall` ends that
    ///
    /// Example: peerdrop relay stop
    Stop,
}

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub settings: Settings,
    /// Keep these settings in the home, for the next `relay run` without
    /// options and for `relay install`
    #[arg(long)]
    pub save: bool,
    /// The upload speed of your line in Mbit/s, as your provider states it,
    /// rounded down. The `ready` line then suggests limits for it. This
    /// changes no limit, measures nothing and is not kept
    #[arg(long, value_name = "MBIT", value_parser = clap::value_parser!(u64).range(1..=100_000))]
    pub upload_mbit: Option<u64>,
}

/// Every choice of a relay. The file in the home holds the same fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The domain name that leads to this machine. Without --cert, Let's
    /// Encrypt gives the certificate, which needs the name's port 443 to
    /// arrive here
    #[arg(long, value_name = "NAME", conflicts_with = "address")]
    pub name: Option<String>,
    /// Serve by IPv4 address instead of a name. Bring a certificate with
    /// --cert, or let Let's Encrypt give one with --publish-address. Devices
    /// use it with `--relay`. Such a relay is never announced
    #[arg(long, value_name = "IPV4")]
    pub address: Option<String>,
    /// Agree that Let's Encrypt gives a certificate for --address. That puts the
    /// address in a public log for good, and a later one of this place too. It
    /// needs the address's TCP port 443 to arrive here. Only the person whose
    /// address it is can agree: an agent must ask them first
    #[arg(long, requires = "address", conflicts_with_all = ["name", "cert", "insecure_http"])]
    pub publish_address: bool,
    /// The certificate chain in PEM, if you bring your own. Restart the relay
    /// after you renew it
    #[arg(long, value_name = "FILE", requires = "cert_key")]
    pub cert: Option<PathBuf>,
    /// The key of --cert, in PEM
    #[arg(long, value_name = "FILE", requires = "cert")]
    pub cert_key: Option<PathBuf>,
    /// Serve without TLS. Everyone between a device and this relay can then
    /// read which devices talk and change what the relay tells them; file
    /// content stays encrypted. Browsers cannot use it. Never announced
    #[arg(long, conflicts_with_all = ["cert", "acme_staging"])]
    pub insecure_http: bool,
    /// Use Let's Encrypt's test authority, whose certificates nobody trusts
    #[arg(long)]
    pub acme_staging: bool,
    /// The TCP port to listen on [default: 7443]
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// The port that the outside sees, if the router maps another one to
    /// --port [default: 443 with Let's Encrypt, else --port]
    #[arg(long, value_name = "PORT")]
    pub public_port: Option<u16>,
    /// The address to listen on [default: 0.0.0.0]
    #[arg(long, value_name = "IP")]
    pub bind: Option<IpAddr>,
    /// Do not ask the router for the port: you forwarded it yourself, or this
    /// machine has a public address
    #[arg(long)]
    pub no_port_mapping: bool,
    /// Do not tell devices the address they are seen from. That uses UDP port
    /// 7842 and helps two devices behind routers to connect directly, which
    /// saves this relay their traffic
    #[arg(long)]
    pub no_address_discovery: bool,
    /// The most one device may send through the relay, in bytes per second,
    /// at least 10, such as 500K, 2M or 2000000, or `none` [default: 2M]
    #[arg(long, value_name = "RATE", value_parser = limit)]
    pub device_rate: Option<u64>,
    /// The most all traffic together may take, counted in and out as your
    /// line counts it, in bytes per second, or `none` [default: 4M]
    #[arg(long, value_name = "RATE", value_parser = limit)]
    pub total_rate: Option<u64>,
    /// The most bytes in one period, counted in and out, such as 20G, or
    /// `none`. Once reached, the relay carries nothing until the period ends
    /// [default: 100G]
    #[arg(long, value_name = "SIZE", value_parser = limit)]
    pub cap: Option<u64>,
    /// When the count of --cap starts again, in UTC [default: month]
    #[arg(long, value_parser = period(), value_name = "PERIOD")]
    pub cap_period: Option<Period>,
    /// Tell other relays of this one, so that strangers' devices can find it.
    /// Needs a name and a certificate. An experiment (x-relay-list): its
    /// signing has had no outside review
    #[arg(long)]
    pub announce: bool,
    /// Hold the hints that lead one stranger's device to another by a spoken
    /// code, for ten minutes at most and in memory only. Needs --announce. You
    /// see the numbers of a code and the addresses of both devices, never the
    /// words. An experiment (x-rendezvous) without an outside review
    #[arg(long)]
    pub rendezvous: bool,
    /// Be the directory of one group: hold such hints only for devices that
    /// send the access token in FILE, which is made if it is missing. Give it
    /// to each member in a private way. Needs TLS. Never announced, and not
    /// with --rendezvous. An experiment (x-rendezvous) without an outside
    /// review
    #[arg(long, value_name = "FILE")]
    pub rendezvous_access: Option<PathBuf>,
    /// The relays and files to ask first, in place of those built in
    #[arg(long, value_name = "FILE")]
    pub seed: Option<PathBuf>,
}

fn period() -> impl clap::builder::TypedValueParser<Value = Period> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["day", "month"]).map(|name| {
        if name == "day" {
            Period::Day
        } else {
            Period::Month
        }
    })
}

/// A rate or a size in bytes, with K, M or G after it for steps of 1024, or
/// `none`, which is kept as 0.
fn limit(text: &str) -> std::result::Result<u64, String> {
    if text == "none" {
        return Ok(0);
    }
    if let Ok(bytes) = text.parse::<u64>()
        && bytes > 0
    {
        return Ok(bytes);
    }
    crate::rate(text)
        .map(std::num::NonZeroU64::get)
        .map_err(|_| format!("{text} is not a limit; write it like 500K, 2M or 20G, or none"))
}

impl Settings {
    /// These, with `saved` for what was not given.
    fn over(self, mut saved: Self) -> Self {
        if self.publish_address {
            // It replaces a saved certificate or plain HTTP.
            (saved.cert, saved.cert_key, saved.insecure_http) = (None, None, false);
        }
        // A yes counts for the address that the person read.
        let same = self.name.is_none() && (self.address.is_none() || self.address == saved.address);
        Self {
            publish_address: self.publish_address || (saved.publish_address && same),
            // A name replaces a saved address, and the other way round.
            name: self
                .name
                .clone()
                .or(saved.name.filter(|_| self.address.is_none())),
            address: self
                .address
                .clone()
                .or(saved.address.filter(|_| self.name.is_none())),
            cert: self.cert.or(saved.cert),
            cert_key: self.cert_key.or(saved.cert_key),
            insecure_http: self.insecure_http || saved.insecure_http,
            // A yes is for the service that this command names.
            acme_staging: self.acme_staging || (saved.acme_staging && !self.publish_address),
            port: self.port.or(saved.port),
            public_port: self.public_port.or(saved.public_port),
            bind: self.bind.or(saved.bind),
            no_port_mapping: self.no_port_mapping || saved.no_port_mapping,
            no_address_discovery: self.no_address_discovery || saved.no_address_discovery,
            device_rate: self.device_rate.or(saved.device_rate),
            total_rate: self.total_rate.or(saved.total_rate),
            cap: self.cap.or(saved.cap),
            cap_period: self.cap_period.or(saved.cap_period),
            announce: self.announce || saved.announce,
            rendezvous: self.rendezvous || saved.rendezvous,
            rendezvous_access: self.rendezvous_access.or(saved.rendezvous_access),
            seed: self.seed.or(saved.seed),
        }
    }

    fn limits(&self) -> Chosen {
        let mut limits = Chosen::default();
        let or = |given: Option<u64>, default| given.or(default).filter(|n| *n > 0);
        limits.device_rate = or(self.device_rate, limits.device_rate);
        limits.total_rate = or(self.total_rate, limits.total_rate);
        limits.cap = or(self.cap, limits.cap);
        limits.period = self.cap_period.unwrap_or_default();
        limits
    }
}

/// Limits for a line that uploads `mbit` Mbit/s, in the proportions of the
/// defaults.
fn suggested(mbit: u64) -> Chosen {
    let usual = Chosen::default();
    // The relay counts every byte twice, in and out. So a total as large as
    // the upload leaves half of the upload to its owner.
    let total = mbit * 1_000_000 / 8;
    let mut limits = usual;
    limits.total_rate = Some(total);
    limits.device_rate = Some(total / 2);
    // As many seconds at the full rate as the defaults allow. Never more bytes
    // than they do: the speed says nothing of what the provider allows.
    limits.cap = usual
        .cap
        .zip(usual.total_rate)
        .map(|(cap, rate)| cap.min(cap / rate * total));
    limits
}

/// How the relay is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reach {
    /// A name, and a certificate from Let's Encrypt.
    Acme(String),
    /// A name, and the owner's certificate.
    Named(String),
    /// An address, and the owner's certificate.
    Address(Ipv4Addr),
    /// An address, and a certificate from Let's Encrypt.
    AddressAcme(Ipv4Addr),
    /// No TLS, by name or address.
    Plain(String),
}

impl Reach {
    fn kind(&self) -> &'static str {
        match self {
            Self::Acme(_) => "name_lets_encrypt",
            Self::Named(_) => "name_own_certificate",
            Self::Address(_) => "address",
            Self::AddressAcme(_) => "address_lets_encrypt",
            Self::Plain(_) => "plain_http",
        }
    }

    /// The outside port that the check of Let's Encrypt needs.
    fn fixed_port(&self) -> Option<u16> {
        matches!(self, Self::Acme(_) | Self::AddressAcme(_)).then_some(443)
    }

    /// Whether an entry of §11.8 may name this relay.
    fn listable(&self) -> bool {
        matches!(self, Self::Acme(_) | Self::Named(_))
    }

    fn url(&self, port: u16) -> String {
        let (scheme, host, usual) = match self {
            Self::Acme(name) | Self::Named(name) => ("https", name.clone(), 443),
            Self::Address(ip) | Self::AddressAcme(ip) => ("https", ip.to_string(), 443),
            Self::Plain(host) => ("http", host.clone(), 80),
        };
        if port == usual {
            format!("{scheme}://{host}/")
        } else {
            format!("{scheme}://{host}:{port}/")
        }
    }
}

fn usage(message: impl Into<String>) -> Reply {
    Reply::fail(Exit::Usage, "usage", message).next("peerdrop describe relay run")
}

/// How the settings say the relay is reached, or what is wrong with them.
fn reach(settings: &Settings) -> Result<Reach> {
    settings
        .limits()
        .validate()
        .map_err(|error| usage(error.to_string()))?;
    let address = match &settings.address {
        // iroh 1.6 cannot connect to a relay URL with an IPv6 address in it.
        Some(text) if text.contains(':') => {
            let message = "a relay cannot be served by an IPv6 address: iroh cannot connect to \
                           one. Give the machine a name with --name";
            return Err(Reply::fail(Exit::Usage, "ipv6_literal", message));
        }
        Some(text) => {
            let ip = text.parse::<Ipv4Addr>();
            Some(ip.map_err(|_| usage(format!("{text} is not an IPv4 address")))?)
        }
        None => None,
    };
    if let Some(name) = &settings.name
        && !relays::relay_url(&format!("https://{name}/"))
    {
        return Err(usage(format!(
            "{name} is not a host name in lowercase, such as relay.example.org"
        )));
    }
    let reach = match (
        &settings.name,
        address,
        settings.insecure_http,
        &settings.cert,
    ) {
        (Some(name), _, true, _) => Reach::Plain(name.clone()),
        (None, Some(ip), true, _) => Reach::Plain(ip.to_string()),
        (Some(name), _, false, Some(_)) => Reach::Named(name.clone()),
        (Some(name), _, false, None) => Reach::Acme(name.clone()),
        (None, Some(ip), false, Some(_)) => Reach::Address(ip),
        (None, Some(ip), false, None) if !list::public(ip.into()) => {
            return Err(usage(format!(
                "Let's Encrypt gives no certificate for {ip}, as it is no public address. Bring \
                 one with --cert and --cert-key, or use --insecure-http for tests"
            )));
        }
        (None, Some(ip), false, None) if !settings.publish_address => {
            return Err(address::question(ip, settings.acme_staging));
        }
        (None, Some(ip), false, None) => Reach::AddressAcme(ip),
        (None, None, ..) => {
            return Err(usage(
                "say how the relay is reached: --name NAME (a domain name that leads here), or \
                 --address IPV4, with --cert and --cert-key or with a certificate from Let's \
                 Encrypt",
            ));
        }
    };
    if settings.announce && !reach.listable() {
        return Err(usage(
            "only a relay with a name and a certificate can announce itself (--name)",
        ));
    }
    if settings.rendezvous && !settings.announce {
        return Err(usage(
            "--rendezvous needs --announce: devices find it by the list of relays",
        ));
    }
    if settings.rendezvous_access.is_some() {
        if settings.announce || settings.rendezvous {
            return Err(usage(
                "--rendezvous-access is for one group: leave --announce and --rendezvous out. They \
                 may be among the saved settings",
            ));
        }
        if settings.insecure_http {
            return Err(usage(
                "--rendezvous-access needs TLS: without it, others can read the access token",
            ));
        }
    }
    if reach.fixed_port().is_some() && settings.public_port.is_some_and(|port| port != 443) {
        return Err(usage(
            "Let's Encrypt checks the relay on port 443. Leave --public-port out, or bring a \
             certificate with --cert and --cert-key",
        ));
    }
    Ok(reach)
}

/// The access token of a group, from `file`, which is made on first use. No
/// error here says what is in the file.
fn access(file: &Path) -> Result<String> {
    match crate::home::write_new(file, crate::home::new_key().as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(crate::reply::unreadable(file, &e));
        }
        _ => {}
    }
    let text = std::fs::read_to_string(file).ok();
    let text = text.filter(|text| crate::home::parse_key(text).is_ok());
    let Some(text) = text else {
        return Err(usage(format!(
            "{} holds no access token, which is 64 characters, 0-9 and a-f. Name a file that is \
             not there yet, and it is made",
            file.display()
        )));
    };
    peerdrop::owner_only::protect(file).map_err(|e| crate::reply::unreadable(file, &e))?;
    Ok(text.trim().to_owned())
}

/// The files of a relay, in the folder `relay` of the home.
struct Files(PathBuf);

impl Files {
    fn of(home: &Home) -> Result<Self> {
        Ok(Self(home.relay()?))
    }

    fn settings(&self) -> Result<Option<Settings>> {
        match std::fs::read(self.0.join("settings.json")) {
            Ok(text) => {
                let read = serde_json::from_slice(&text);
                let damaged = "the saved relay settings are damaged; run `relay run --save` again";
                Ok(Some(
                    read.map_err(|_| Reply::fail(Exit::Failed, "io", damaged))?,
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, settings: &Settings) -> Result<()> {
        let text = serde_json::to_vec_pretty(settings).map_err(std::io::Error::from)?;
        Ok(std::fs::write(self.0.join("settings.json"), text)?)
    }

    /// The relay's own key, made on first use. A secret.
    fn key(&self) -> Result<SecretKey> {
        let path = self.0.join("key");
        if !path.exists() {
            match crate::home::write_new(&path, crate::home::new_key().as_bytes()) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        let key = crate::home::parse_key(&std::fs::read_to_string(&path)?)?;
        Ok(SecretKey::from_bytes(&key))
    }

    fn seed(&self, settings: &Settings) -> Result<Seed> {
        let text = match &settings.seed {
            Some(file) => std::fs::read(file).map_err(|e| crate::reply::unreadable(file, &e))?,
            None => BUILT_IN_SEED.into(),
        };
        Seed::parse(&text).map_err(|_| usage("the seed file is not a seed of x-relay-list"))
    }

    /// Holds the right to run the relay of this home; `None` if one runs.
    fn claim(&self) -> Result<Option<std::fs::File>> {
        let file = std::fs::File::create(self.0.join("run.lock"))?;
        Ok(file.try_lock().is_ok().then_some(file))
    }

    /// Asks the relay that runs in this home to stop, and waits for it.
    /// Whether one ran, and whether it stopped.
    async fn stop(&self) -> Result<(bool, bool)> {
        if self.claim()?.is_some() {
            return Ok((false, true));
        }
        std::fs::write(self.0.join("stop"), "")?;
        for _ in 0..40 {
            tokio::time::sleep(crate::home::POLL).await;
            if self.claim()?.is_some() {
                return Ok((true, true));
            }
        }
        // The wish stays: a relay that is still starting hears it after that.
        Ok((true, false))
    }

    /// Whether `relay stop` or `relay install` asked, just once.
    fn is_asked_to_stop(&self) -> bool {
        std::fs::remove_file(self.0.join("stop")).is_ok()
    }

    /// Keeps which ports the router still sends here after a relay stopped.
    fn write_left(&self, ports: &[String]) {
        let file = self.0.join("left.json");
        let _ = match ports {
            [] => std::fs::remove_file(file),
            _ => std::fs::write(file, json!(ports).to_string()),
        };
    }

    fn left(&self) -> Vec<String> {
        let text = std::fs::read(self.0.join("left.json")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    /// Waits until `relay stop` or `relay install` asks.
    async fn asked_to_stop(&self) {
        while !self.is_asked_to_stop() {
            tokio::time::sleep(crate::home::POLL).await;
        }
    }

    fn note(&self) -> Option<Value> {
        let text = std::fs::read(self.0.join("status.json")).ok()?;
        serde_json::from_slice(&text).ok()
    }

    fn write_note(&self, note: &Value) {
        let temporary = self.0.join("status.tmp");
        if std::fs::write(&temporary, note.to_string()).is_ok() {
            let _ = std::fs::rename(temporary, self.0.join("status.json"));
        }
    }
}

/// A relay that runs: its servers, and what the status tells of them.
struct Running {
    url: String,
    relay: Relay,
    book: Arc<Book>,
}

/// What a relay needs to start, apart from its files.
struct Start {
    reach: Reach,
    tls: Tls,
    listener: TcpListener,
    discovery: Option<UdpSocket>,
    public_port: u16,
    limits: Chosen,
    key: SecretKey,
    clock: Clock,
    world: World,
    /// Whether it lists itself and tells other relays of itself.
    announce: bool,
    /// Whether it holds hints for spoken codes.
    rendezvous: bool,
    /// The access token of the group that it is the directory of.
    group: Option<String>,
}

impl Running {
    fn start(start: Start, dir: &Path) -> Result<Self> {
        let url = start.reach.url(start.public_port);
        let relay_url = url
            .parse()
            .map_err(|_| usage("the relay's address is no URL"))?;
        let limits = start.limits;
        let mut config = Config::new(relay_url, start.tls, Access::Open, limits);
        let counter = config.usage().clone();
        let _ = counter.load(&dir.join("usage.json"));
        let claims = Box::new(move || Limits {
            device_rate: limits.device_rate,
            total_rate: limits.total_rate,
            cap_left: counter.state().2,
        });
        let listed = (start.group.is_none() && start.reach.listable()).then(|| url.clone());
        let mut book = Book::new(
            start.key,
            listed,
            claims,
            start.clock,
            start.world,
            dir.join("list.json"),
            start.announce,
        );
        book.rendezvous = start.rendezvous;
        let book = Arc::new(book);
        config.rendezvous = start.rendezvous;
        if let Some(access) = &start.group {
            config.serve_group(access)?;
        } else {
            config.directory = Some(book.clone());
        }
        config.address_discovery = start.discovery;
        let relay = config.start(start.listener)?;
        Ok(Self { url, relay, book })
    }
}

/// Asks Let's Encrypt for a certificate of `name` by TLS-ALPN-01, which
/// comes in on the name's port 443. Account and certificate are kept in
/// `cache`.
fn acme(name: &str, cache: &Path, staging: bool) -> std::io::Result<Tls> {
    let client = CaTlsConfig::default().client_config(default_provider())?;
    let config =
        tokio_rustls_acme::AcmeConfig::new_with_client_tls_config([name], Arc::new(client))
            .directory_lets_encrypt(!staging)
            .cache(DirCache::new(cache.to_owned()));
    let mut state = config.state();
    let server = rustls::ServerConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()
        .expect("the provider has the default versions")
        .with_no_client_auth()
        .with_cert_resolver(state.resolver());
    let acceptor = state.acceptor();
    tokio::spawn(async move {
        // Orders and renews the certificate for as long as the relay runs.
        while let Some(event) = state.next().await {
            if let Err(error) = event {
                eprintln!("certificate: {error}");
            }
        }
    });
    Ok(Tls::Acme(acceptor, Arc::new(server)))
}

/// What the status shows of the limits.
fn limits_shown(limits: Chosen) -> Value {
    json!({
        "device_rate": limits.device_rate,
        "total_rate": limits.total_rate,
        "cap": limits.cap,
        "cap_period": if limits.period == Period::Day { "day" } else { "month" },
    })
}

/// A port that the router sends here.
enum Mapping {
    Chosen(Box<router::Opened>),
    /// Any port the router gave. This keeps it, until it is dropped.
    Any(portmapper::Client),
}

/// Renews a mapping, and says how it is then: `kept`, `lost`, or taken by
/// another device. Then it is given up, and the router not asked again.
async fn keep(
    mapping: &mut Option<Mapping>,
    kept: &'static str,
    lost: &'static str,
) -> &'static str {
    let renewed = match mapping {
        Some(Mapping::Chosen(opened)) => opened.renew().await,
        Some(Mapping::Any(_)) => Ok(()),
        None => Err(Why::Closed),
    };
    match renewed {
        Ok(()) => kept,
        Err(Why::Taken) => {
            *mapping = None;
            "router_port_taken"
        }
        Err(_) => lost,
    }
}

async fn renew_ports(
    tcp: &mut Option<Mapping>,
    udp: &mut Option<Mapping>,
    mapped: &mut &'static str,
    discovers: &mut &'static str,
) {
    // Leave time for cleanup within the wait of `relay stop`.
    tokio::join!(
        async {
            if tcp.is_some() {
                *mapped = keep(tcp, "router", "lost").await;
            }
        },
        async {
            if udp.is_some() {
                *discovers = keep(udp, "listening", "not_mapped").await;
            }
        }
    );
}

impl Mapping {
    /// The address that the router has outside now, if it says so.
    async fn outside(&self) -> Option<Ipv4Addr> {
        let ip = match self {
            Self::Chosen(opened) => opened.outside_address().await?,
            Self::Any(client) => *client.watch_external_address().borrow().as_ref()?.ip(),
        };
        list::public(ip.into()).then_some(ip)
    }

    async fn close(&mut self) {
        if let Self::Chosen(opened) = self {
            opened.close().await;
        }
    }

    /// The entry of this run that may still be in the router.
    fn left(&self) -> Option<&router::Opened> {
        match self {
            Self::Chosen(opened) if opened.left().is_some() => Some(opened),
            _ => None,
        }
    }
}

type Mapped = std::result::Result<(Mapping, SocketAddrV4), Why>;

/// Asks the router to send its port `outside`, or any without one, to `port`
/// here. Gives the address and port that the outside then sees.
async fn map_port(
    route: Option<&Route>,
    outside: Option<u16>,
    port: u16,
    protocol: PortMappingProtocol,
) -> Mapped {
    let mut config = portmapper::Config {
        protocol: match protocol {
            PortMappingProtocol::TCP => portmapper::Protocol::Tcp,
            PortMappingProtocol::UDP => portmapper::Protocol::Udp,
        },
        ..Default::default()
    };
    if let Some(outside) = outside {
        if let Some(route) = route {
            match route.open(protocol, outside, port).await {
                Ok((opened, ip)) => {
                    return Ok((
                        Mapping::Chosen(opened.into()),
                        SocketAddrV4::new(ip, outside),
                    ));
                }
                Err(Why::Closed) => {}
                Err(why) => return Err(why),
            }
        }
        // Over UPnP this asks for any port. Over the others the router often
        // gives the number of this device's own.
        config.enable_upnp = false;
    }
    // Only tests have a router on this computer. They ask no real one.
    if route.is_some_and(Route::is_loopback) {
        return Err(Why::Closed);
    }
    let client = portmapper::Client::new(config);
    let external = tokio::time::timeout(MAPPING, any_port(&client, port, outside.is_some()))
        .await
        .ok()
        .flatten()
        .ok_or(Why::Closed)?;
    Ok((Mapping::Any(client), external))
}

async fn any_port(client: &portmapper::Client, port: u16, probe: bool) -> Option<SocketAddrV4> {
    // Without UPnP, portmapper otherwise tries PCP alone, even on a NAT-PMP router.
    if probe {
        let found = client.probe().await.ok()?.ok()?;
        if !found.pcp && !found.nat_pmp {
            return None;
        }
    }
    client.update_local_port(std::num::NonZeroU16::new(port)?);
    let mut seen = client.watch_external_address();
    loop {
        if let Some(external) = *seen.borrow_and_update() {
            return Some(external);
        }
        seen.changed().await.ok()?;
    }
}

/// The UDP port for address discovery. No device asks on another one. Only on
/// loopback, for tests side by side, may it be any free one like the TCP port.
fn discovery_port(settings: &Settings, bind: IpAddr) -> u16 {
    if settings.port == Some(0) && bind.is_loopback() {
        0
    } else {
        DISCOVERY
    }
}

/// The mapping of the relay's own `port` and its number outside, if devices
/// can reach the relay there.
fn outside_port(
    mapped: Mapped,
    port: u16,
    fixed: Option<u16>,
) -> std::result::Result<(Mapping, u16), Reply> {
    let public_port = fixed.unwrap_or(port);
    let by_hand = format!(
        "forward TCP port {public_port} of the router to port {port} of this machine, then run \
         again with --no-port-mapping"
    );
    let fail = |reason, message| {
        Err(Reply::fail(Exit::Failed, reason, message)
            .with("port", port)
            .with("public_port", public_port))
    };
    match mapped {
        Ok((_, external)) if !list::public((*external.ip()).into()) => Err(carrier_nat()),
        Err(Why::Shared) => Err(carrier_nat()),
        Ok((_, external)) if fixed.is_some_and(|fixed| fixed != external.port()) => fail(
            "no_port_mapping",
            format!(
                "the router opened port {} and not {public_port}: {by_hand}",
                external.port()
            ),
        ),
        Ok((mapping, external)) => Ok((mapping, external.port())),
        Err(Why::Taken) => fail(
            "router_port_taken",
            format!(
                "the router already has a rule for TCP port {public_port}. PeerDrop leaves it \
                 alone. Check the rule's destination and restrictions before changing it"
            ),
        ),
        Err(Why::Closed) => fail(
            "no_port_mapping",
            format!("the router did not open a port (UPnP, NAT-PMP, PCP): {by_hand}"),
        ),
    }
}

fn carrier_nat() -> Reply {
    let message = "the router itself has no public address: the provider shares one among \
                   customers, so nothing outside can reach this machine. A relay needs a public \
                   address, or a server";
    Reply::fail(Exit::Failed, "carrier_nat", message)
}

/// The socket for address discovery, or a word for why there is none.
fn discovery_socket(
    settings: &Settings,
    reach: &Reach,
    bind: IpAddr,
) -> std::result::Result<UdpSocket, &'static str> {
    if settings.no_address_discovery {
        return Err("off");
    }
    if matches!(reach, Reach::Plain(_)) {
        return Err("no_tls");
    }
    UdpSocket::bind((bind, discovery_port(settings, bind))).map_err(|_| "port_in_use")
}

/// What an owner who never asked for address discovery should know of it.
fn about_discovery(state: &str) -> Option<&'static str> {
    Some(match state {
        "listening" => {
            "over UDP, devices learn here the address they are seen from, which helps them \
             connect directly. If you forward ports by hand, forward this UDP port too. \
             --no-address-discovery turns it off"
        }
        "port_in_use" => {
            "another program uses the UDP port, so devices cannot learn their address here. \
             The relay works without it. --no-address-discovery turns it off"
        }
        "failed" => {
            "the system cannot serve the UDP port, so devices cannot learn their address here. \
             The relay works without it. --no-address-discovery turns it off"
        }
        "not_mapped" => {
            "the router did not open the UDP port, so devices cannot learn their address here. \
             The relay works without it. To have it, forward the relay's TCP port and this UDP \
             port by hand, then run again with --no-port-mapping"
        }
        "router_port_taken" => {
            "the router already has a rule for UDP port 7842. PeerDrop leaves it alone. \
             Devices cannot learn their address here. The relay works without it"
        }
        _ => return None,
    })
}

/// One after the other: a router numbers its entries, so taking one out moves
/// the others, and a search for the next one would miss it. Gives those that
/// may still be there.
async fn close(mappings: impl IntoIterator<Item = Mapping>) -> Vec<Mapping> {
    let mut mappings: Vec<_> = mappings.into_iter().collect();
    let end = tokio::time::Instant::now() + CLOSING;
    let mut waiting = mappings.len() as u32;
    for mapping in &mut mappings {
        // A router that does not answer leaves time to try the next one.
        let share = end.saturating_duration_since(tokio::time::Instant::now()) / waiting;
        let _ = tokio::time::timeout(share, mapping.close()).await;
        waiting -= 1;
    }
    mappings.retain(|mapping| mapping.left().is_some());
    mappings
}

/// How one round of a relay ended.
enum Ended {
    Stopped,
    /// The address changed. The next round serves the new one.
    Moved,
    /// The router is away, or back and not ready. The next round waits for it.
    Away {
        /// Whether this round said that the relay runs.
        told: bool,
        /// How the port is, for the status.
        port: String,
    },
}

fn away(told: bool) -> Ended {
    let port = "lost".to_owned();
    Ended::Away { told, port }
}

async fn run_relay(home: &Home, args: RunArgs, around: &Around) -> Result<Reply> {
    let given_now = args.settings.publish_address;
    let files = Files::of(home)?;
    let mut settings = args.settings.over(files.settings()?.unwrap_or_default());
    let reach = reach(&settings)?;
    let seed = files.seed(&settings)?;
    let Some(_running_here) = files.claim()? else {
        return Err(running_already());
    };
    // A wish that no relay heard is not for this one.
    let _ = files.is_asked_to_stop();
    files.write_left(&[]);
    let mut own = None;
    let mut tls = match (&reach, &settings.cert, &settings.cert_key) {
        (Reach::Plain(_), ..) => Some(Tls::None),
        (Reach::Acme(name), ..) => {
            let cache = files.0.join("acme");
            Some(acme(name, &cache, settings.acme_staging)?)
        }
        (Reach::AddressAcme(ip), ..) => {
            let staging = settings.acme_staging;
            own = Some(Own::begin(&files, *ip, given_now, staging, around).await?);
            None
        }
        (_, Some(cert), Some(key)) => {
            let read = Tls::files(cert, key);
            Some(read.map_err(|e| Reply::fail(Exit::Usage, "io", e.to_string()))?)
        }
        _ => return Err(usage("--cert needs --cert-key")),
    };
    if args.save
        && let Some(path) = &mut settings.rendezvous_access
    {
        *path = std::path::absolute(&*path)?;
    }
    let group = settings.rendezvous_access.as_deref();
    let group = group.map(access).transpose()?;
    if args.save {
        files.save(&settings)?;
    }
    let mut round = Round {
        files: &files,
        settings: &settings,
        seed: &seed,
        upload_mbit: args.upload_mbit,
        group,
        around,
        event: "ready",
        ran: false,
        patient: own.is_some() && !given_now,
        waits: false,
        pause: 0,
        port: "lost".into(),
        left: std::sync::Mutex::default(),
    };
    let stopping = crate::service::asked_to_stop();
    tokio::pin!(stopping);
    let ended = loop {
        if let Some(own) = &own {
            match round.router_is_here(own, stopping.as_mut()).await {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(reply) => break Err(reply),
            }
        }
        let (reach, tls) = match &own {
            Some(own) => (Reach::AddressAcme(own.now()), own.certificate.tls()),
            None => (reach.clone(), tls.take().expect("only an address changes")),
        };
        match round.run(reach, tls, &mut own, stopping.as_mut()).await {
            Ok(Ended::Stopped) => break Ok(()),
            Ok(Ended::Moved) => (round.event, round.pause) = ("moved", 0),
            Ok(Ended::Away { told, port }) => {
                if told {
                    (round.event, round.ran) = ("ready", true);
                    (round.waits, round.pause) = (false, 0);
                }
                round.port = port;
                round.look_later();
            }
            Err(reply) => break Err(reply),
        }
    };
    let _ = std::fs::remove_file(files.0.join("status.json"));
    let left = round.left.into_inner().expect("rules");
    let ports = left.iter().filter_map(Mapping::left);
    let ports: Vec<_> = ports.map(router::Opened::port).collect();
    files.write_left(&ports);
    match ended {
        Ok(()) => Ok(with_left(
            Reply::ok(json!({})).with("event", "stopped"),
            &ports,
        )),
        Err(reply) => Err(with_left(reply, &ports)),
    }
}

/// Says which ports the router may still send here.
fn with_left(reply: Reply, ports: &[String]) -> Reply {
    match ports {
        [] => reply,
        _ => reply.warn("router_rule_left", json!({ "ports": ports })),
    }
}

/// What stays the same when a relay starts again with another address.
struct Round<'a> {
    files: &'a Files,
    settings: &'a Settings,
    seed: &'a Seed,
    upload_mbit: Option<u64>,
    /// The access token of the group that it is the directory of.
    group: Option<String>,
    around: &'a Around,
    /// The line that says it runs.
    event: &'static str,
    /// Whether an earlier round said that the relay runs.
    ran: bool,
    /// Whether it also waits for a router that is there and opens no port. Not
    /// at the first start, when a person is there to read why. A service
    /// starts without a person, and Windows does not start it again.
    patient: bool,
    /// Whether it waits now, and said so.
    waits: bool,
    /// Seconds until the next look for a router that is away.
    pause: u64,
    /// How the port is while the relay waits.
    port: String,
    /// What earlier rounds could not take out of the router.
    left: std::sync::Mutex<Vec<Mapping>>,
}

impl Round<'_> {
    /// The next look comes later each time.
    fn look_later(&mut self) {
        let first = LOOK_AGAIN.0.min(self.around.renew_every);
        self.pause = (self.pause * 2).clamp(first, LOOK_AGAIN.1);
    }

    /// Waits until the router that the yes is for answers. Until then no port
    /// is open and nobody outside is asked. `false` if the relay is to stop.
    async fn router_is_here(
        &mut self,
        own: &Own,
        mut stopping: std::pin::Pin<&mut impl Future<Output = ()>>,
    ) -> Result<bool> {
        let mut left = self.pause;
        let mut next_note = left;
        loop {
            if left == 0 {
                if own.still_here().await? {
                    return Ok(true);
                }
                self.look_later();
                left = self.pause;
                next_note = left;
            }
            if left <= next_note {
                next_note = left.saturating_sub(NOTE_EVERY);
                self.files.write_note(&json!({
                    "at": crate::home::now_ms() / 1000,
                    "waiting_for": "router",
                    "certificate": own.shown(),
                    "reached_by": Reach::AddressAcme(own.now()).kind(),
                    "port_mapping": self.port,
                    "carries": false,
                }));
            }
            if !self.waits {
                (self.waits, self.patient) = (true, true);
                let message = "the router does not answer or opens no port yet. The relay keeps \
                               no port open, asks for no certificate and starts again by itself \
                               when the same router is ready";
                let line = json!({
                    "waiting_for": "router", "port_mapping": self.port, "message": message
                });
                let line = Reply::ok(line).next("peerdrop relay status");
                (self.around.say)("waiting", &line);
            }
            tokio::select! {
                () = stopping.as_mut() => break,
                () = tokio::time::sleep(Duration::from_secs(1)) => left -= 1,
            }
            if self.files.is_asked_to_stop() {
                break;
            }
        }
        Ok(false)
    }

    /// Takes the rules of this round out of the router, and what earlier ones
    /// could not.
    async fn close(&self, mappings: impl IntoIterator<Item = Mapping>) {
        let mut all: Vec<_> = mappings.into_iter().collect();
        let mut left = std::mem::take(&mut *self.left.lock().expect("rules"));
        left.retain(|old| {
            let mut new = all.iter().filter_map(Mapping::left);
            old.left()
                .is_some_and(|old| !new.any(|new| new.is_for(old)))
        });
        all.extend(left);
        *self.left.lock().expect("rules") = close(all).await;
    }

    async fn run(
        &self,
        mut reach: Reach,
        mut tls: Tls,
        own: &mut Option<Own>,
        mut stopping: std::pin::Pin<&mut impl Future<Output = ()>>,
    ) -> Result<Ended> {
        let Self {
            files,
            settings,
            seed,
            around,
            ..
        } = self;
        let bind = settings.bind.unwrap_or(Ipv4Addr::UNSPECIFIED.into());
        let wanted = SocketAddr::new(bind, settings.port.unwrap_or(PORT));
        let listener = TcpListener::bind(wanted).await.map_err(|e| {
            let message = format!("cannot listen on {wanted}: {e}");
            let reply = Reply::fail(Exit::Failed, "port_in_use", message);
            reply.next("peerdrop relay run --port 7444")
        })?;
        let port = listener.local_addr()?.port();
        let mut discovery = discovery_socket(settings, &reach, bind);
        let discovery_port = match &discovery {
            Ok(socket) => socket.local_addr()?.port(),
            Err(_) => DISCOVERY,
        };
        let fixed = settings.public_port.or(reach.fixed_port());
        let mut public_port = fixed.unwrap_or(port);
        let mut mapped = "by_hand";
        let mut event = self.event;
        let mut told = false;
        let key = files.key()?;
        let (mut tcp, mut udp) = (None, None);
        if !settings.no_port_mapping && (!bind.is_loopback() || around.route.is_some()) {
            let mut route = around.route.clone().or_else(|| Route::find(bind));
            if let Some(route) = &mut route {
                let left = self.left.lock().expect("rules");
                let left = left.iter().filter_map(Mapping::left);
                route.left = left.filter_map(router::Opened::left).collect();
            }
            let route = route.as_ref();
            let (relay, discovers) = tokio::join!(
                map_port(route, fixed, port, PortMappingProtocol::TCP),
                async {
                    match &discovery {
                        Ok(_) => {
                            let udp = PortMappingProtocol::UDP;
                            Some(map_port(route, Some(DISCOVERY), discovery_port, udp).await)
                        }
                        Err(_) => None,
                    }
                }
            );
            match discovers {
                Some(Ok((mapping, external))) if external.port() == DISCOVERY => {
                    udp = Some(mapping)
                }
                Some(Err(Why::Taken)) => discovery = Err("router_port_taken"),
                Some(_) => discovery = Err("not_mapped"),
                None => {}
            }
            let outside = relay.as_ref().ok().map(|(_, external)| *external.ip());
            match outside_port(relay, port, fixed) {
                Ok((mapping, outside)) => (tcp, public_port) = (Some(mapping), outside),
                Err(reply) => {
                    self.close(udp).await;
                    // A router that just started can take a while for this.
                    if self.patient {
                        let port = reply.reason().unwrap_or("lost").to_owned();
                        return Ok(Ended::Away { told: false, port });
                    }
                    return Err(reply);
                }
            }
            mapped = "router";
            // The router may have another address since the last run.
            if let (Some(own), Some(outside)) = (own.as_mut(), outside) {
                match own.found(outside).await {
                    Ok(Found::Away) => {
                        self.close(tcp.into_iter().chain(udp)).await;
                        return Ok(away(false));
                    }
                    Ok(found) => {
                        if self.ran && matches!(found, Found::New) {
                            event = "moved";
                        }
                        reach = Reach::AddressAcme(own.now());
                        tls = own.certificate.tls();
                    }
                    Err(reply) => {
                        self.close(tcp.into_iter().chain(udp)).await;
                        return Err(reply);
                    }
                }
            }
        }
        let mut discovers = discovery.as_ref().map_or_else(|why| *why, |_| "listening");
        let limits = settings.limits();
        let start = Start {
            reach: reach.clone(),
            tls,
            listener,
            discovery: discovery.ok(),
            public_port,
            limits,
            key,
            clock: system_clock(),
            world: World::default(),
            announce: settings.announce,
            rendezvous: settings.rendezvous,
            group: self.group.clone(),
        };
        let running = match Running::start(start, &files.0) {
            Ok(running) => running,
            Err(error) => {
                self.close(tcp.into_iter().chain(udp)).await;
                return Err(error);
            }
        };
        if discovers == "listening" && running.relay.address_discovery().is_none() {
            discovers = "failed";
            self.close(udp.take()).await;
        }
        let mut ready = json!({
            "url": running.url,
            "key": running.book.key(),
            "reached_by": reach.kind(),
            "port": port,
            "port_mapping": mapped,
            "address_discovery": { "state": discovers, "port": discovery_port },
            "limits": limits_shown(limits),
            "announces": settings.announce,
            "rendezvous": settings.rendezvous,
            "group_directory": settings.rendezvous_access.is_some(),
        });
        if let Some(file) = &settings.rendezvous_access {
            ready["access_file"] = file.display().to_string().into();
        }
        if let Some(message) = about_discovery(discovers) {
            ready["address_discovery"]["message"] = message.into();
        }
        if event == "moved" {
            ready["message"] =
                "the address changed. The relay started again at the new url, which \
                            ended the transfers that ran through it. Devices that use the old \
                            url need this one"
                    .into();
        }
        if let Some(mbit) = self.upload_mbit {
            ready["suggested_limits"] = limits_shown(suggested(mbit));
        }
        let next = if settings.rendezvous_access.is_some() {
            "peerdrop relay status"
        } else {
            "peerdrop relay check"
        };
        let mut ready = Some(ready);

        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let (mut next_round, mut next_look, mut next_note) = (0, 0, 0);
        let mut next_renewal = crate::home::now_ms() / 1000 + around.renew_every;
        let mut renewing: Option<tokio::task::JoinHandle<_>> = None;
        let ended = loop {
            tokio::select! {
                () = stopping.as_mut() => break Ok(Ended::Stopped),
                _ = tick.tick() => {}
            }
            // `relay stop` and `relay install` ask this way.
            if files.is_asked_to_stop() {
                break Ok(Ended::Stopped);
            }
            let now = crate::home::now_ms() / 1000;
            if now < next_note {
                continue;
            }
            next_note = now + NOTE_EVERY;
            if now >= next_renewal {
                next_renewal = now + around.renew_every;
                if let Some(own) = own.as_ref() {
                    match own.still_here().await {
                        Ok(true) => {}
                        Ok(false) => break Ok(away(told)),
                        Err(reply) => break Err(reply),
                    }
                }
                renew_ports(&mut tcp, &mut udp, &mut mapped, &mut discovers).await;
                if mapped == "lost" || (udp.is_some() && discovers == "not_mapped") {
                    next_renewal = now + 60;
                }
                if let Some(own) = own.as_mut()
                    && let Some(mapping) = &tcp
                {
                    let outside = tokio::select! {
                        biased;
                        () = stopping.as_mut() => break Ok(Ended::Stopped),
                        () = files.asked_to_stop() => break Ok(Ended::Stopped),
                        address = mapping.outside() => address,
                    };
                    if let Some(outside) = outside {
                        match own.found(outside).await {
                            Ok(Found::New) => break Ok(Ended::Moved),
                            Ok(Found::Same) => {}
                            Ok(Found::Away) => break Ok(away(told)),
                            Err(reply) => break Err(reply),
                        }
                    }
                }
            }
            // While the cap is used up, the check of Let's Encrypt cannot come in.
            let open = running.relay.usage().open();
            let mut runs = None;
            if (own.is_none() || open)
                && let Some(mut line) = ready.take()
            {
                if let Some(own) = own.as_mut() {
                    match own.still_here().await {
                        Ok(true) => {}
                        Ok(false) => break Ok(away(told)),
                        Err(reply) => break Err(reply),
                    }
                    tokio::select! {
                        got = own.first() => if let Err(reply) = got { break Err(reply) },
                        () = stopping.as_mut() => break Ok(Ended::Stopped),
                        () = files.asked_to_stop() => break Ok(Ended::Stopped),
                    }
                    line["certificate"] = own.shown();
                }
                runs = Some(Reply::ok(line).next(next));
            } else if open
                && let Some(own) = own.as_ref()
                && own.certificate.is_due()
                && renewing.as_ref().is_none_or(|task| task.is_finished())
            {
                match own.still_here().await {
                    Ok(true) => {}
                    Ok(false) => break Ok(away(told)),
                    Err(reply) => break Err(reply),
                }
                let certificate = own.certificate.clone();
                renewing = Some(tokio::spawn(async move { certificate.obtain().await }));
            }
            let _ = running.relay.usage().save(&files.0.join("usage.json"));
            let now = crate::home::now_ms() / 1000;
            let (bytes, ends, left) = running.relay.usage().state();
            let mut discovery = json!({ "state": discovers, "port": discovery_port });
            if let Some(now) = running.relay.address_discovery() {
                if now.paused {
                    discovery["state"] = "paused".into();
                }
                discovery["connections"] = now.connections.into();
                discovery["dropped"] = now.dropped.into();
            }
            let certificate = own.as_ref().map(Own::shown);
            files.write_note(&json!({
                "at": now,
                "certificate": certificate,
                "reached_by": reach.kind(),
                "port_mapping": mapped,
                "address_discovery": discovery,
                "limits": limits_shown(limits),
                "bytes": bytes,
                "period_ends_in_s": ends.saturating_sub(now),
                "cap_left": left,
                "carries": running.relay.usage().open(),
                "devices": running.relay.devices(),
                "connections": running.relay.connections(),
                "entries": running.book.count(),
                "announces": settings.announce,
                "announced": running.book.announced(),
                "announce_problem": running.book.problem(),
                "rendezvous": settings.rendezvous,
                "group_directory": settings.rendezvous_access.is_some(),
                "hints": running.relay.hints(),
            }));
            // Whoever reads this line may ask for the status at once.
            if let Some(line) = runs {
                (around.say)(event, &line);
                told = true;
            }
            if settings.announce && now >= next_round {
                let took = running.book.announce(seed).await;
                // Until somebody took the entry, try again soon.
                next_round = now + if took > 0 { 3600 } else { 600 };
            }
            if settings.announce && now >= next_look {
                running.book.look_again().await;
                next_look = now + 3600;
            }
        };
        if let Some(task) = renewing {
            task.abort();
        }
        tokio::join!(running.relay.stop(), self.close(tcp.into_iter().chain(udp)));
        let _ = running.relay.usage().save(&files.0.join("usage.json"));
        let _ = std::fs::remove_file(files.0.join("status.json"));
        ended
    }
}

fn running_already() -> Reply {
    let message = "a relay runs in this home already";
    let reply = Reply::fail(Exit::Failed, "relay_running", message);
    reply
        .next("peerdrop relay status")
        .next("peerdrop relay stop")
}

/// A sentence for each reason of a reach check.
fn unreached(reason: &str) -> Reply {
    let message = match reason {
        "closed" => {
            "nothing answered at the relay's address and port. Is the relay running, \
                     and does the router send the port to it?"
        }
        "certificate" => "the relay's certificate is not trusted, or is for another name",
        "not_relay" => "the address answers, but not as a PeerDrop relay",
        "wrong_key" => "the relay does not serve a valid entry of its own for that address",
        "private" => "the relay's name leads to an address that is not public",
        _ => "the relay that was asked is busy; ask again later",
    };
    let reason = if message.contains("busy") {
        "busy"
    } else {
        reason
    };
    Reply::fail(Exit::Unreachable, reason, message)
}

async fn check(home: &Home, url: Option<String>, via: Option<String>) -> Result<Reply> {
    let world = World::default();
    let now = crate::home::now_ms() / 1000;
    let form = |url: String| {
        let url = if url.ends_with('/') {
            url
        } else {
            format!("{url}/")
        };
        let wrong = "that is not the address of a relay, such as https://relay.example.org/";
        relays::relay_url(&url)
            .then_some(url)
            .ok_or_else(|| usage(wrong))
    };
    if let Some(url) = url {
        let url = form(url)?;
        return match world.reach_at(&url, None, now).await {
            Ok((entry, at)) => {
                let body = entry.read(now).map_err(|_| unreached("wrong_key"))?;
                // The server that answered: the name may lead to several.
                let at = SocketAddr::new(at.ip(), DISCOVERY);
                let discovers = world.tells_address(&url, at).await;
                Ok(Reply::ok(json!({
                    "reached": true,
                    "from": "here",
                    "key": body.key,
                    "limits": body.limits,
                    "address_discovery": if discovers { "answered" } else { "silent" },
                })))
            }
            Err(reason) => Err(unreached(reason)),
        };
    }
    let files = Files::of(home)?;
    let Some(settings) = files.settings()? else {
        let message = "this home has no saved relay; start one with `relay run --save`";
        let reply = Reply::fail(Exit::Failed, "relay_not_set_up", message);
        return Err(reply.next_with("peerdrop relay run --name NAME --save", &["NAME"]));
    };
    let mut reach = reach(&settings)?;
    if let Reach::AddressAcme(ip) = &mut reach {
        *ip = Own::address(&files, settings.acme_staging, *ip);
    }
    let note = files
        .note()
        .filter(|note| now < note["at"].as_u64().unwrap_or(0) + STALE);
    let Some(note) = note else {
        let message = "no relay runs in this home";
        let reply = Reply::fail(Exit::Failed, "relay_not_running", message);
        return Err(reply
            .next("peerdrop relay run")
            .next("peerdrop relay install"));
    };
    if note["waiting_for"] == "router" {
        let message = "the relay waits for its router, and nobody can reach it until then";
        return Err(
            Reply::fail(Exit::Failed, "relay_not_running", message).next("peerdrop relay status")
        );
    }
    if settings.rendezvous_access.is_some() || note["group_directory"] == true {
        let message = "a group directory has no public entry for another relay to check";
        return Err(Reply::fail(Exit::Failed, "no_checker", message).next("peerdrop relay status"));
    }
    let fixed = settings.public_port.or(reach.fixed_port());
    let mine = reach.url(fixed.unwrap_or(settings.port.unwrap_or(PORT)));
    let none = |why: &str| {
        let message = format!(
            "{why}. Run `peerdrop relay check {mine}` on a machine in another network: it \
             reaches the relay from there"
        );
        Reply::fail(Exit::Failed, "no_checker", message)
    };
    if !reach.listable() {
        let message = format!(
            "a relay by address or without TLS has no entry that another relay could check. Open \
             {mine} in a browser on a device in another network: it shows the words \"A PeerDrop \
             volunteer relay\""
        );
        return Err(Reply::fail(Exit::Failed, "no_checker", message));
    }
    let askable = match via {
        Some(url) => vec![form(url)?],
        None => {
            let kept = std::fs::read(files.0.join("list.json")).ok();
            let kept = kept.and_then(|text| relays::copy_entries(&text).ok());
            let held = relays::merge(kept.unwrap_or_default(), now);
            let held = held.iter().filter_map(|e| e.read(now).ok()).map(|b| b.url);
            let mut all = files.seed(&settings)?.relays_at(now).to_vec();
            all.extend(held);
            all.retain(|url| *url != mine);
            all
        }
    };
    if askable.is_empty() {
        return Err(none(
            "no other relay is known yet that could reach this one from outside",
        ));
    }
    let key = files.key()?;
    let body = Body {
        key: key.public().to_string(),
        url: mine.clone(),
        signed: now,
        expires: now + 600,
        limits: None,
    };
    let sent = Message::Entries {
        entries: vec![list::signed(&key, &body, settings.rendezvous)],
        want: None,
    };
    let mut last = "closed";
    for url in askable.iter().take(4) {
        match world.post(url, &sent).await {
            Ok(Message::Taken { taken, refused }) => {
                if taken.unwrap_or_default().contains(&body.key) {
                    return Ok(Reply::ok(json!({
                        "reached": true,
                        "from": "another_relay",
                        // Relays ask each other over HTTPS only.
                        "address_discovery": "not_checked",
                    })));
                }
                let refused = refused.unwrap_or_default();
                let reason = refused.get(&body.key).map(String::as_str).unwrap_or("busy");
                // What a relay outside says of this one is the answer.
                return Err(unreached(reason));
            }
            Ok(_) => last = "not_relay",
            Err(reason) => last = reason,
        }
    }
    Err(none(&format!(
        "the relays that were asked did not answer ({last})"
    )))
}

fn status(home: &Home) -> Result<Reply> {
    let files = Files::of(home)?;
    let now = crate::home::now_ms() / 1000;
    let note = files
        .note()
        .filter(|note| now < note["at"].as_u64().unwrap_or(0) + STALE);
    let set_up = files.settings()?.is_some();
    let Some(Value::Object(mut note)) = note else {
        let reply = Reply::ok(json!({ "running": false, "set_up": set_up }));
        return Ok(reply.next("peerdrop relay run"));
    };
    note.remove("at");
    note.insert("running".into(), true.into());
    note.insert("set_up".into(), set_up.into());
    Ok(Reply::ok(Value::Object(note)))
}

pub async fn run(home: &Home, command: RelayCommand) -> Result<Reply> {
    match command {
        RelayCommand::Run(args) => run_relay(home, *args, &Around::default()).await,
        RelayCommand::Check { url, via } => check(home, url, via).await,
        RelayCommand::Status => status(home),
        RelayCommand::Install => {
            let files = Files::of(home)?;
            let Some(settings) = files.settings()? else {
                let message = "save the relay's settings first, with `relay run --save`: the \
                               background relay starts without options";
                let reply = Reply::fail(Exit::Failed, "relay_not_set_up", message);
                return Err(reply.next_with("peerdrop relay run --name NAME --save", &["NAME"]));
            };
            reach(&settings)?;
            // The background relay takes the place of one started by hand.
            if let (true, false) = files.stop().await? {
                return Err(running_already());
            }
            let program = std::env::current_exe()?;
            Service::Relay.install(&program, &std::path::absolute(home.folder())?)
        }
        RelayCommand::Uninstall => Service::Relay.uninstall(),
        RelayCommand::Stop => {
            let files = Files::of(home)?;
            match files.stop().await? {
                (true, true) => {
                    let reply = Reply::ok(json!({ "stopped": true }));
                    Ok(with_left(reply, &files.left()))
                }
                (true, false) => Err(running_already().with(
                    "message",
                    "the relay did not stop yet. If it is still starting, it stops right after that",
                )),
                (false, _) => {
                    let message = "no relay runs in this home";
                    Err(Reply::fail(Exit::Failed, "relay_not_running", message))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use peerdrop::v2::relays::Entry;
    use rustls::pki_types::CertificateDer;

    use super::*;

    /// A relay with a name, on a free loopback port, and its certificate.
    struct Named {
        running: Running,
        root: CertificateDer<'static>,
        at: SocketAddr,
        _dir: tempfile::TempDir,
    }

    /// A name with a certificate and a port, before its relay runs: the
    /// world of the other relays needs the port.
    struct Place {
        name: String,
        listener: TcpListener,
        tls: Tls,
        root: CertificateDer<'static>,
        limits: Chosen,
        dir: tempfile::TempDir,
    }

    async fn place(name: &str) -> Place {
        let dir = tempfile::tempdir().unwrap();
        let made = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
        let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
        std::fs::write(&cert, made.cert.pem()).unwrap();
        std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        let mut limits = Chosen::default();
        limits.device_rate = None;
        limits.total_rate = None;
        limits.cap = None;
        Place {
            name: name.to_owned(),
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            tls: Tls::files(&cert, &key).unwrap(),
            root: made.cert.der().clone(),
            limits,
            dir,
        }
    }

    /// A world in which these places are where they are, and trusted.
    fn around(places: &[&Place]) -> World {
        let host = |place: &&Place| (place.name.clone(), place.listener.local_addr().unwrap());
        World {
            roots: places.iter().map(|place| place.root.clone()).collect(),
            hosts: places.iter().map(host).collect::<HashMap<_, _>>(),
            private: true,
        }
    }

    async fn open(place: Place, world: World) -> Named {
        open_with(place, world, None, None).await
    }

    async fn open_with(
        place: Place,
        world: World,
        discovery: Option<UdpSocket>,
        group: Option<String>,
    ) -> Named {
        let at = place.listener.local_addr().unwrap();
        let start = Start {
            reach: Reach::Named(place.name),
            tls: place.tls,
            listener: place.listener,
            discovery,
            public_port: at.port(),
            limits: place.limits,
            key: SecretKey::from_bytes(&crate::home::parse_key(&crate::home::new_key()).unwrap()),
            clock: system_clock(),
            world,
            announce: group.is_none(),
            rendezvous: false,
            group,
        };
        Named {
            running: Running::start(start, place.dir.path()).unwrap(),
            root: place.root,
            at,
            _dir: place.dir,
        }
    }

    async fn named(name: &str, world: World) -> Named {
        open(place(name).await, world).await
    }

    /// A world in which the relays of these names are at these places.
    fn world(of: &[&Named]) -> World {
        let host = |relay: &&Named| {
            let name = relay.running.url.trim_start_matches("https://");
            (name.split(':').next().unwrap().to_owned(), relay.at)
        };
        World {
            roots: of.iter().map(|relay| relay.root.clone()).collect(),
            hosts: of.iter().map(host).collect::<HashMap<_, _>>(),
            private: true,
        }
    }

    fn now() -> u64 {
        crate::home::now_ms() / 1000
    }

    fn seed(relays: &[&str]) -> Seed {
        let seed = json!({"type": "x-relay-seed", "version": 1, "made": now(), "relays": relays});
        Seed::parse(seed.to_string().as_bytes()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_group_directory_has_no_volunteer_entry() {
        let here = place("group.test").await;
        let world = around(&[&here]);
        let token = crate::home::new_key();
        let group = open_with(here, World::default(), None, Some(token.clone())).await;
        assert!(group.running.book.own().is_none());
        let reached = world.reach(&group.running.url, None, now()).await;
        assert_eq!(reached.unwrap_err(), "not_relay");
        group.running.relay.stop().await;

        // Even a list that does not announce is a public route.
        let other = place("other.test").await;
        let url = "https://other.test/".parse().unwrap();
        let mut config = Config::new(url, other.tls, Access::Open, other.limits);
        config.serve_group(&token).unwrap();
        config.directory = Some(group.running.book);
        let error = config.start(other.listener).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_serves_its_own_entry_and_answers_as_a_relay() {
        let a = named("a.test", World::default()).await;
        let world = world(&[&a]);
        let entry = world.reach(&a.running.url, None, now()).await.unwrap();
        let body = entry.read(now()).unwrap();
        assert_eq!(
            (body.key, body.url),
            (a.running.book.key(), a.running.url.clone())
        );
        // No limit is claimed where none is set.
        let limits = body.limits.unwrap();
        assert_eq!(
            (limits.device_rate, limits.total_rate, limits.cap_left),
            (None, None, None)
        );
        // Another key than the one it serves.
        let other = SecretKey::from_bytes(&[7; 32]).public().to_string();
        let reached = world.reach(&a.running.url, Some(&other), now()).await;
        assert_eq!(reached.unwrap_err(), "wrong_key");
        a.running.relay.stop().await;
    }

    /// An address that leads one device to `to`, with each datagram `late`.
    async fn far(to: SocketAddr, late: Duration) -> SocketAddr {
        let bind = || tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
        let (near, away) = (Arc::new(bind().await.unwrap()), bind().await.unwrap());
        away.connect(to).await.unwrap();
        let (away, at) = (Arc::new(away), near.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut out, mut back, mut device) = ([0; 2048], [0; 2048], None);
            loop {
                let (data, socket, to) = tokio::select! {
                    Ok((n, from)) = near.recv_from(&mut out) => {
                        device = Some(from);
                        (out[..n].to_vec(), away.clone(), None)
                    }
                    Ok(n) = away.recv(&mut back) => (back[..n].to_vec(), near.clone(), device),
                    else => return,
                };
                tokio::spawn(async move {
                    tokio::time::sleep(late).await;
                    let _ = match to {
                        Some(to) => socket.send_to(&data, to).await,
                        None => socket.send(&data).await,
                    };
                });
            }
        });
        at
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_says_whether_a_relay_tells_a_device_its_address() {
        let place = place("a.test").await;
        let world = around(&[&place]);
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = socket.local_addr().unwrap();
        let a = open_with(place, World::default(), Some(socket), None).await;
        assert!(world.tells_address(&a.running.url, at).await);
        // Far away, where the answer comes in time but the goodbye after it does not.
        let far = far(at, Duration::from_millis(125)).await;
        assert!(world.tells_address(&a.running.url, far).await);
        let mut strange = world.clone();
        strange.roots.clear();
        assert!(!strange.tells_address(&a.running.url, at).await);
        a.running.relay.stop().await;
        let b = named("a.test", World::default()).await;
        assert!(!world.tells_address(&b.running.url, at).await);
        b.running.relay.stop().await;
    }

    #[test]
    fn address_discovery_says_why_it_is_not_there() {
        let here = Ipv4Addr::LOCALHOST.into();
        let named = Reach::Named("a.test".into());
        let mut settings = Settings {
            port: Some(0),
            ..Settings::default()
        };
        assert!(discovery_socket(&settings, &named, here).is_ok());
        // Devices elsewhere ask on the one port only, whatever the TCP port is.
        assert_eq!(
            discovery_port(&settings, Ipv4Addr::UNSPECIFIED.into()),
            DISCOVERY
        );
        let plain = Reach::Plain("a.test".into());
        let none = |settings: &Settings, reach| discovery_socket(settings, reach, here).err();
        assert_eq!(none(&settings, &plain), Some("no_tls"));
        settings.no_address_discovery = true;
        assert_eq!(none(&settings, &named), Some("off"));
        // Saved once, it stays off.
        assert!(Settings::default().over(settings).no_address_discovery);
        // Taken by this test, or by a relay that runs on this machine.
        let _taken = UdpSocket::bind((here, DISCOVERY));
        let taken = none(&Settings::default(), &named);
        assert_eq!(taken, Some("port_in_use"));
        for state in ["listening", "port_in_use", "failed", "not_mapped"] {
            assert!(about_discovery(state).is_some(), "{state}");
        }
        assert!(about_discovery("off").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_says_why_it_did_not_reach_a_relay() {
        let a = named("a.test", World::default()).await;
        // Its certificate is not one that the checker trusts.
        let mut strange = world(&[&a]);
        strange.roots.clear();
        let reached = strange.reach(&a.running.url, None, now()).await;
        assert_eq!(reached.unwrap_err(), "certificate");
        // Nothing listens there.
        let mut moved = world(&[&a]);
        let nobody = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        moved.hosts.insert("a.test".into(), nobody);
        let gone = format!("https://a.test:{}/", nobody.port());
        assert_eq!(moved.reach(&gone, None, now()).await.unwrap_err(), "closed");
        // A name that leads into this machine, for a checker of a release.
        let reached = World::default()
            .reach("https://localhost:9/", None, now())
            .await;
        assert_eq!(reached.unwrap_err(), "private");
        a.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_announces_itself_is_reached_and_then_passed_on() {
        let a = named("a.test", World::default()).await;
        let b = named("b.test", World::default()).await;
        let both = world(&[&a, &b]);
        // Books made by hand, so that the test chooses their keys.
        let book = |relay: &Named, key: [u8; 32]| {
            let claims = Box::new(|| Limits {
                device_rate: Some(1),
                total_rate: Some(2),
                cap_left: Some(3),
            });
            let file = relay._dir.path().join("other.json");
            let url = Some(relay.running.url.clone());
            Book::new(
                SecretKey::from_bytes(&key),
                url,
                claims,
                system_clock(),
                both.clone(),
                file,
                false,
            )
        };
        // A stranger's entry for b's address: b does not serve that key.
        let thief = book(&b, [9; 32]);
        let stolen = Message::Entries {
            entries: vec![thief.own().unwrap()],
            want: None,
        };
        // Hosting a relay enrolls nobody: the entry says so only when asked.
        for holds in [false, true] {
            let mut volunteer = book(&b, [10; 32]);
            volunteer.rendezvous = holds;
            let own = volunteer.own().unwrap();
            assert!(own.read(now()).is_ok() && own.has_role(relays::ROLE_RELAY));
            assert_eq!(own.has_role(relays::ROLE_RENDEZVOUS), holds);
        }
        let a_checks = book(&a, [8; 32]);
        let text = serde_json::to_vec(&stolen).unwrap();
        let Some(Message::Taken { taken, refused }) = a_checks.answer(&text).await else {
            panic!("an answer to entries");
        };
        assert_eq!(taken.unwrap(), Vec::<String>::new());
        assert_eq!(refused.unwrap()[&thief.key()], "wrong_key");
        assert_eq!(a_checks.count(), 0);

        // b's own entry, as b serves it: taken, and in the list from then on.
        let own = both.reach(&b.running.url, None, now()).await.unwrap();
        let honest = Message::Entries {
            entries: vec![own.clone()],
            want: None,
        };
        let text = serde_json::to_vec(&honest).unwrap();
        let Some(Message::Taken { taken, .. }) = a_checks.answer(&text).await else {
            panic!("an answer to entries");
        };
        assert_eq!(taken.unwrap(), [b.running.book.key()]);
        assert_eq!(a_checks.urls(), std::slice::from_ref(&b.running.url));
        // One who has nothing gets it, and is asked for nothing.
        let have = serde_json::to_vec(&Message::Have {
            have: Default::default(),
        })
        .unwrap();
        let Some(Message::Entries { entries, want }) = a_checks.answer(&have).await else {
            panic!("an answer to have");
        };
        assert_eq!((entries, want), (vec![own], Some(Vec::new())));
        a.running.relay.stop().await;
        b.running.relay.stop().await;
    }

    /// A key that was reached at one address says nothing of another, and one
    /// network gets no more than its share of the list.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_checks_each_address_and_takes_a_few_of_one_network() {
        let a = named("a.test", World::default()).await;
        let b = named("b.test", World::default()).await;
        let mut around = world(&[&a, &b]);
        let own = b.running.book.own().unwrap();
        let key = SecretKey::from_bytes(&[8; 32]);
        let claims = Box::new(Limits::default);
        let file = a._dir.path().join("other.json");
        let clock = system_clock();
        around.hosts.insert("elsewhere.test".into(), b.at);
        let book = Book::new(key, None, claims, clock, around, file, true);
        let ask = async |entry: Entry| {
            let entries = Message::Entries {
                entries: vec![entry],
                want: None,
            };
            let text = serde_json::to_vec(&entries).unwrap();
            let Some(Message::Taken { taken, refused }) = book.answer(&text).await else {
                panic!("an answer to entries");
            };
            (taken.unwrap(), refused.unwrap().into_values().next())
        };
        assert_eq!(ask(own.clone()).await.0, [b.running.book.key()]);
        let mut moved = own.read(now()).unwrap();
        moved.url = format!("https://elsewhere.test:{}/", b.at.port());
        moved.signed += 1;
        let moved = Entry::sign(b.running.book.secret(), &moved);
        assert_eq!(ask(moved).await.1.as_deref(), Some("certificate"));
        assert_eq!(book.urls(), std::slice::from_ref(&b.running.url));
        book.fill_network(b.at.ip());
        let other = a.running.book.own().unwrap();
        assert_eq!(ask(other).await.1.as_deref(), Some("busy"));
        assert_eq!(book.count(), 1);
        a.running.relay.stop().await;
        b.running.relay.stop().await;
    }

    #[test]
    fn suggested_limits_leave_half_of_the_upload_and_keep_the_usual_cap() {
        let of = |mbit| {
            let limits = suggested(mbit);
            limits.validate().unwrap();
            assert_eq!(limits.period, Period::Month);
            let all = (limits.device_rate, limits.total_rate, limits.cap);
            (all.0.unwrap(), all.1.unwrap(), all.2.unwrap())
        };
        // 10 Mbit/s are 1.25 MB/s: 625 kB/s come in and go out again.
        assert_eq!(of(10), (625_000, 1_250_000, 32_000_000_000));
        assert_eq!(of(1), (62_500, 125_000, 3_200_000_000));
        // A fast line gets faster limits, and no more data than the default.
        assert_eq!(of(1000), (62_500_000, 125_000_000, 100 << 30));
        assert_eq!(of(100_000).2, 100 << 30);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_first_relay_lists_itself_and_says_that_nobody_checked_it() {
        let a = place("a.test").await;
        let world = around(&[&a]);
        let a = open(a, world.clone()).await;
        // Nobody is known. Then one is, and does not answer.
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent = format!("https://a.test:{}/", nobody.local_addr().unwrap().port());
        drop(nobody);
        for known in [seed(&[]), seed(&[&silent])] {
            assert_eq!(a.running.book.announce(&known).await, 0);
            assert_eq!(a.running.book.problem(), Some("no_checker"));
            assert!(!a.running.book.announced());
        }
        // A device that knows this relay gets its entry from its list.
        let list = format!("{}{}", a.running.url, &relays::LIST_PATH[1..]);
        let entries = relays::copy_entries(&world.get(&list).await.unwrap()).unwrap();
        let key = entries[0].read(now()).unwrap().key;
        assert_eq!((entries.len(), key), (1, a.running.book.key()));
        a.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_relays_that_start_together_take_each_other() {
        let (a, b) = (place("a.test").await, place("b.test").await);
        let both = around(&[&a, &b]);
        let (a, b) = (open(a, both.clone()).await, open(b, both).await);
        let (to_b, to_a) = (seed(&[&b.running.url]), seed(&[&a.running.url]));
        let (one, other) = (&a.running.book, &b.running.book);
        assert_eq!(
            tokio::join!(one.announce(&to_b), other.announce(&to_a)),
            (1, 1)
        );
        assert!(one.announced() && other.announced());
        assert_eq!((one.list().len(), other.list().len()), (2, 2));
        a.running.relay.stop().await;
        b.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_that_others_cannot_reach_says_why_and_leaves_its_list() {
        let (a, b, c) = (
            place("a.test").await,
            place("b.test").await,
            place("c.test").await,
        );
        let all = around(&[&a, &b, &c]);
        // c does not trust b's certificate.
        let mut strict = around(&[&a, &b, &c]);
        strict.roots.remove(1);
        let a = open(a, all.clone()).await;
        let (b, c) = (open(b, all.clone()).await, open(c, strict).await);
        let (to_a, to_c) = (seed(&[&a.running.url]), seed(&[&c.running.url]));
        let own = |book: &Book| book.list().contains(&book.own().unwrap());
        // The router sends this port nowhere.
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://b.test:{}/", nobody.local_addr().unwrap().port());
        drop(nobody);
        let file = b._dir.path().join("closed.json");
        let (key, clock) = (SecretKey::from_bytes(&[7; 32]), system_clock());
        let claims = Box::new(Limits::default);
        let closed = Book::new(key, Some(url), claims, clock, all, file, true);
        assert_eq!(closed.announce(&to_a).await, 0);
        assert_eq!(closed.problem(), Some("closed"));
        assert!(!own(&closed) && !closed.announced());

        // Refused at first, then reached.
        let book = &b.running.book;
        assert_eq!(book.announce(&to_c).await, 0);
        assert_eq!(book.problem(), Some("certificate"));
        assert!(!own(book) && !book.announced());
        assert_eq!(book.announce(&to_a).await, 1);
        assert_eq!(book.problem(), None);
        assert!(own(book) && book.announced());

        // Lost later: a goes away, and c still refuses.
        a.running.relay.stop().await;
        for listed in [true, true, false] {
            assert_eq!(book.announce(&to_c).await, 0);
            assert_eq!(book.problem(), Some("certificate"));
            assert_eq!(own(book), listed);
        }
        // The entry that a took has not ended yet.
        assert!(book.announced());
        b.running.relay.stop().await;
        c.running.relay.stop().await;
    }

    /// Many routers drop what comes to a closed port. The other relay has to
    /// give up on it before this one gives up on the answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_port_that_never_answers_is_closed() {
        let a = place("a.test").await;
        let mut world = around(&[&a]);
        // It takes the connection and says nothing.
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = silent.local_addr().unwrap();
        world.hosts.insert("b.test".into(), at);
        let a = open(a, world.clone()).await;
        let url = format!("https://b.test:{}/", at.port());
        let file = a._dir.path().join("silent.json");
        let (key, claims) = (SecretKey::from_bytes(&[7; 32]), Box::new(Limits::default));
        let b = Book::new(key, Some(url), claims, system_clock(), world, file, true);
        assert_eq!(b.announce(&seed(&[&a.running.url])).await, 0);
        assert_eq!(b.problem(), Some("closed"));
        a.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_relays_learn_of_each_other_over_the_wire() {
        let (a, b) = (place("a.test").await, place("b.test").await);
        let both = around(&[&a, &b]);
        let (a, b) = (open(a, both.clone()).await, open(b, both.clone()).await);
        // Nobody has checked it yet, so it lists itself: a first relay has nobody.
        assert_eq!(b.running.book.problem(), Some("no_checker"));
        assert_eq!(b.running.book.list(), [b.running.book.own().unwrap()]);
        let took = b.running.book.announce(&seed(&[&a.running.url])).await;
        assert_eq!(took, 1);
        assert!(b.running.book.announced());
        assert_eq!(b.running.book.problem(), None);
        assert_eq!(a.running.book.urls(), std::slice::from_ref(&b.running.url));
        // What a serves to anybody now holds b, as a signed entry.
        let have = Message::Have {
            have: Default::default(),
        };
        let Ok(Message::Entries { entries, .. }) = both.post(&a.running.url, &have).await else {
            panic!("a list");
        };
        let keys: Vec<_> = entries.iter().map(|e| e.read(now()).unwrap().key).collect();
        let mut both_keys = [a.running.book.key(), b.running.book.key()];
        both_keys.sort();
        assert_eq!(keys, both_keys);
        // And the other way round: b hears of a when a announces itself.
        assert_eq!(a.running.book.announce(&seed(&[&b.running.url])).await, 1);
        assert_eq!(b.running.book.urls(), std::slice::from_ref(&a.running.url));
        a.running.relay.stop().await;
        b.running.relay.stop().await;
    }

    /// A peer under `auto` that uses these relays of volunteers.
    async fn peer(relays: &[&Named]) -> peerdrop::Node {
        let of = |relay: &&Named| (relay.running.url.clone(), relay.root.clone());
        peer_of(relays.iter().map(of).collect()).await
    }

    async fn peer_of(relays: Vec<(String, CertificateDer<'static>)>) -> peerdrop::Node {
        let pem = |(_, root): &(String, CertificateDer<'static>)| {
            let der = data_encoding::BASE64.encode(root);
            format!("-----BEGIN CERTIFICATE-----\n{der}\n-----END CERTIFICATE-----\n")
        };
        let options = peerdrop::NodeOptions {
            internet: true,
            private: peerdrop::Private {
                authorities: relays.iter().map(pem).collect::<String>().into_bytes(),
                ..Default::default()
            },
            volunteers: relays.into_iter().map(|(url, _)| url).collect(),
            ..Default::default()
        };
        peerdrop::Node::start(options).await.unwrap()
    }

    /// Waits until a peer is at home on this relay. iroh alone takes about 50 s to
    /// leave another one. The node asks it to measure again at once.
    async fn moves_to(node: &peerdrop::Node, url: &str) {
        let moved = async {
            loop {
                let link = node.link(peerdrop::link::Mode::Push, None).await;
                let at_home = |relay: &String| crate::volunteer::same(url, relay);
                if link.relays.first().is_some_and(at_home) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let begun = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(30), moved)
            .await
            .expect("another home relay");
        eprintln!("moved to the other relay after {:?}", begun.elapsed());
    }

    /// The relay that a peer is at home on, once it has one.
    async fn home_relay(node: &peerdrop::Node, within: Duration) -> Option<String> {
        let found = async {
            loop {
                let link = node.link(peerdrop::link::Mode::Push, None).await;
                if let Some(relay) = link.relays.first() {
                    return relay.clone();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(within, found).await.ok()
    }

    fn store(dir: &Path, world: &World, relays: &[&str]) -> crate::volunteer::Store {
        crate::volunteer::Store::new(dir.to_owned(), world.clone(), seed(relays))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_takes_a_relay_from_the_list_and_is_at_home_on_it() {
        let place = place("localhost").await;
        let world = around(&[&place]);
        let relay = open(place, world.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), &world, &[&relay.running.url]);
        // From the seed alone: the relay's list holds the relay itself.
        let chosen = store.candidates(now()).await;
        assert_eq!(chosen, std::slice::from_ref(&relay.running.url));
        assert!(dir.path().join("list.json").exists());
        // The copy is used again without asking: the relay may be gone.
        let other = tempfile::tempdir().unwrap();
        std::fs::copy(dir.path().join("list.json"), other.path().join("list.json")).unwrap();
        std::fs::copy(
            dir.path().join("notes.json"),
            other.path().join("notes.json"),
        )
        .unwrap();
        let kept = crate::volunteer::Store::new(other.path().to_owned(), world.clone(), seed(&[]));
        assert_eq!(kept.candidates(now()).await, chosen);

        let (a, b) = (peer(&[&relay]).await, peer(&[&relay]).await);
        for node in [&a, &b] {
            let home = home_relay(node, Duration::from_secs(20))
                .await
                .expect("a home relay");
            assert!(crate::volunteer::same(&relay.running.url, &home), "{home}");
            let link = node.link(peerdrop::link::Mode::Push, None).await;
            assert_eq!(link.relays, [home]);
        }
        // The relay counts a device just after it tells the device that it is in.
        let counted = async {
            while relay.running.relay.devices() != 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), counted)
            .await
            .expect("the relay counts both devices");
        // Any other policy refuses such relays, before anything is dialled.
        for route_policy in [
            peerdrop::v2::RoutePolicy::DirectOnly,
            peerdrop::v2::RoutePolicy::LocalOnly,
            peerdrop::v2::RoutePolicy::PrivateOnly,
        ] {
            let options = peerdrop::NodeOptions {
                internet: true,
                route_policy,
                volunteers: vec![relay.running.url.clone()],
                ..Default::default()
            };
            assert!(options.check().is_err(), "{route_policy:?}");
        }
        relay.running.relay.stop().await;
    }

    /// Its owner may offer to hold hints only.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_takes_no_relay_that_offers_no_traffic() {
        let place = place("localhost").await;
        let world = around(&[&place]);
        let relay = open(place, world.clone()).await;
        let book = &relay.running.book;
        let body = book.own().unwrap().read(now()).unwrap();
        for (role, used) in [(relays::ROLE_RENDEZVOUS, 0), (relays::ROLE_RELAY, 1)] {
            let entry = Entry::sign_with_roles(book.secret(), &body, &[role]);
            let dir = tempfile::tempdir().unwrap();
            let copy = relays::write_copy(&[entry]);
            std::fs::write(dir.path().join("list.json"), copy).unwrap();
            let notes = json!({ "fetched": now() }).to_string();
            std::fs::write(dir.path().join("notes.json"), notes).unwrap();
            let store = store(dir.path(), &world, &[]);
            assert_eq!(store.candidates(now()).await.len(), used, "{role}");
        }
        relay.running.relay.stop().await;
    }

    /// A list of one relay that works and many that do not: closed ports,
    /// and servers that take a connection and never answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_list_that_is_mostly_dead_or_hostile_costs_a_bounded_time() {
        let place = place("localhost").await;
        let mut world = around(&[&place]);
        // Keep the silent names in one range, separate from the working and closed ports.
        let silent = TcpListener::bind("[::1]:0").await.unwrap();
        let silent_at = silent.local_addr().unwrap();
        let accepted = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&accepted);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = silent.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                held.push(stream);
            }
        });
        let closed = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let mut entries = Vec::new();
        for n in 0..10u8 {
            let at = if n < 3 { closed } else { silent_at };
            let name = format!("bad{n}.test");
            world.hosts.insert(name.clone(), at);
            let key = SecretKey::from_bytes(&[n + 1; 32]);
            let body = Body {
                key: key.public().to_string(),
                url: format!("https://{name}:{}/", at.port()),
                signed: now(),
                expires: now() + 3600,
                limits: None,
            };
            entries.push(Entry::sign(&key, &body));
        }
        let relay = open(place, world.clone()).await;
        entries.push(relay.running.book.own().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let copy = relays::write_copy(&relays::merge(entries, now()));
        std::fs::write(dir.path().join("list.json"), copy).unwrap();
        let notes = json!({ "fetched": now() }).to_string();
        std::fs::write(dir.path().join("notes.json"), notes).unwrap();
        let store = store(dir.path(), &world, &[]);
        // Three closed names in the same range must not displace a favourite.
        store.measured(&relay.running.url, 2 << 20, Duration::from_secs(1), now());
        // How late the computer wakes a sleeper says whether it was the
        // computer that took long, or the probe.
        let late = Arc::new(AtomicU64::new(0));
        let latest = Arc::clone(&late);
        tokio::spawn(async move {
            let nap = Duration::from_millis(10);
            loop {
                let begun = std::time::Instant::now();
                tokio::time::sleep(nap).await;
                let over = begun.elapsed().saturating_sub(nap).as_millis() as u64;
                latest.fetch_max(over, Ordering::Relaxed);
            }
        });
        let in_time = |took: Duration| {
            let late = late.load(Ordering::Relaxed);
            // One probe after the other would take two of them, also on a busy computer.
            let bound = crate::volunteer::PROBE + Duration::from_secs(2);
            assert!(took <= bound, "{took:?}, and a sleeper woke {late} ms late");
        };
        let begun = std::time::Instant::now();
        let chosen = store.candidates(now()).await;
        let took = begun.elapsed();
        assert_eq!(chosen, std::slice::from_ref(&relay.running.url));
        assert_eq!(accepted.load(Ordering::Relaxed), 2);
        in_time(took);
        // If nobody answers, even the previous favourite should keep its score.
        let scores = || std::fs::read(dir.path().join("notes.json")).unwrap();
        let before = scores();
        relay.running.relay.stop().await;
        let begun = std::time::Instant::now();
        assert!(store.candidates(now()).await.is_empty());
        in_time(begun.elapsed());
        assert_eq!(accepted.load(Ordering::Relaxed), 4);
        assert_eq!(scores(), before);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_moves_to_another_relay_when_its_own_stops() {
        let (first, second) = (place("localhost").await, place("localhost").await);
        let world = around(&[&first]);
        let (first, second) = (open(first, world.clone()).await, open(second, world).await);
        let node = peer(&[&first, &second]).await;
        let home = home_relay(&node, Duration::from_secs(20))
            .await
            .expect("a home relay");
        let (gone, left) = if crate::volunteer::same(&first.running.url, &home) {
            (&first, &second)
        } else {
            (&second, &first)
        };
        gone.running.relay.stop().await;
        moves_to(&node, &left.running.url).await;
        left.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_leaves_a_relay_that_stopped_before_it_connected() {
        let (first, second) = (place("localhost").await, place("localhost").await);
        let world = around(&[&first]);
        let port = second.listener.local_addr().unwrap().port();
        let late = (format!("https://localhost:{port}/"), second.root.clone());
        let first = open(first, world.clone()).await;
        let known = (first.running.url.clone(), first.root.clone());
        let node = peer_of(vec![known, late]).await;
        // Only the first answers the probes, within half a second. iroh makes it the home after 3 s,
        // when it stops waiting for QUIC. By then it is gone, so it was never seen connected (#446).
        tokio::time::sleep(Duration::from_millis(1500)).await;
        first.running.relay.stop().await;
        let second = open(second, world).await;
        moves_to(&node, &second.running.url).await;
        second.running.relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_leaves_a_silent_relay_before_its_dial_times_out() {
        let (first, second) = (place("localhost").await, place("localhost").await);
        let world = around(&[&first]);
        let port = second.listener.local_addr().unwrap().port();
        let late = (format!("https://localhost:{port}/"), second.root.clone());
        let first = open(first, world.clone()).await;
        // The peer reaches the first through this door.
        let door = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let port = door.local_addr().unwrap().port();
        let known = (format!("https://localhost:{port}/"), first.root.clone());
        let (outside, inside) = (Arc::clone(&door), first.at);
        let passing = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            loop {
                let (mut near, _) = outside.accept().await.unwrap();
                open.spawn(async move {
                    let mut far = tokio::net::TcpStream::connect(inside).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                });
            }
        });
        let node = peer_of(vec![known, late]).await;
        let online = home_relay(&node, Duration::from_secs(20)).await;
        online.expect("a home relay");
        // iroh dials a lost relay again at once only if it had answered a ping.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let second = open(second, world).await;
        // Open connections end. The door still listens, so a new one gets no answer,
        // and iroh reports that dial as failed only after 10 s.
        passing.abort();
        let begun = std::time::Instant::now();
        moves_to(&node, &second.running.url).await;
        assert!(begun.elapsed() < Duration::from_secs(10));
        first.running.relay.stop().await;
        second.running.relay.stop().await;
    }

    /// How long 512 KiB take from one device to another over a relay with this
    /// limit. Neither has a socket of its own, so there is no other way.
    async fn half_a_mebibyte(device_rate: Option<u64>) -> Duration {
        const BYTES: usize = 512 * 1024;
        let mut place = place("localhost").await;
        place.limits.device_rate = device_rate;
        let relay = open(place, World::default()).await;
        let device = async || {
            let url = relay.running.url.parse::<iroh::RelayUrl>().unwrap();
            let trusted = iroh::tls::CaTlsConfig::embedded().with_extra_roots([relay.root.clone()]);
            iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
                .relay_mode(iroh::RelayMode::custom([url]))
                .ca_tls_config(trusted)
                .clear_ip_transports()
                .alpns(vec![b"test".to_vec()])
                .bind()
                .await
                .unwrap()
        };
        let (from, to) = (device().await, device().await);
        tokio::time::timeout(Duration::from_secs(20), to.online())
            .await
            .expect("at home on the relay");
        let accepted = async { to.accept().await.unwrap().await.unwrap() };
        let (out, into) = tokio::join!(from.connect(to.addr(), b"test"), accepted);
        let out = out.unwrap();
        let begun = std::time::Instant::now();
        let send = async {
            let mut stream = out.open_uni().await.unwrap();
            stream.write_all(&vec![7; BYTES]).await.unwrap();
            stream.finish().unwrap();
        };
        let take = async {
            let mut stream = into.accept_uni().await.unwrap();
            stream.read_to_end(BYTES).await.unwrap().len()
        };
        let ((), got) = tokio::join!(send, take);
        let took = begun.elapsed();
        assert_eq!(got, BYTES);
        relay.running.relay.stop().await;
        took
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_device_keeps_its_rate() {
        // 512 KiB at 128 KiB a second are 4 s, less what may go at once.
        let least = Duration::from_millis(3500);
        let took = half_a_mebibyte(Some(128 * 1024)).await;
        assert!(took >= least, "{took:?}");
        // It was the limit, and not the relay or this computer.
        let took = half_a_mebibyte(None).await;
        assert!(took < least, "{took:?}");
    }

    /// Time and traffic to find a home relay, then how often it changes.
    /// Run with `--ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "a measurement"]
    async fn measure_the_time_to_a_home_relay_by_the_number_of_relays() {
        for count in [1, 5, 8, 12, 20, 50] {
            let mut relays = Vec::new();
            for _ in 0..count {
                let place = place("localhost").await;
                let world = around(&[&place]);
                relays.push(open(place, world).await);
            }
            let all: Vec<&Named> = relays.iter().collect();
            let mut times = Vec::new();
            let bytes = |relay: &Named| relay.running.relay.usage().state().0;
            let mut traffic = Vec::new();
            for _ in 0..5 {
                let before: Vec<_> = relays.iter().map(bytes).collect();
                let begun = std::time::Instant::now();
                let node = peer(&all).await;
                let home = home_relay(&node, Duration::from_secs(60))
                    .await
                    .expect("a home relay");
                times.push(begun.elapsed().as_millis());
                // Traffic at the other relays measures probes without counting
                // the home connection. The home relay itself also saw probes.
                let mut total = 0;
                let mut selected = None;
                for (relay, prior) in relays.iter().zip(before) {
                    let delta = bytes(relay) - prior;
                    total += delta;
                    if crate::volunteer::same(&relay.running.url, &home) {
                        selected = Some(delta);
                    }
                }
                traffic.push((total, total - selected.expect("a relay from the list")));
                node.endpoint().close().await;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            times.sort_unstable();
            let asked: u64 = relays.iter().map(|r| r.running.relay.accepts()).sum();
            eprintln!(
                "{count} relays: {times:?} ms to a home relay, {asked} relay connections in 5 starts, bytes (all, other) {traffic:?}"
            );
            let node = peer(&all).await;
            let mut last = home_relay(&node, Duration::from_secs(60)).await.unwrap();
            let (mut changes, mut missing) = (0, 0);
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let addr = node.endpoint().addr();
                if let Some(url) = addr.relay_urls().next() {
                    let current = url.to_string();
                    if last != current {
                        changes += 1;
                        last = current;
                    }
                } else {
                    missing += 1;
                }
            }
            eprintln!("{count} relays: {changes} changes, {missing} missing in 60 samples");
            node.endpoint().close().await;
            for relay in &relays {
                relay.running.relay.stop().await;
            }
        }
    }

    #[test]
    fn settings_say_how_a_relay_is_reached() {
        let with = |change: fn(&mut Settings)| {
            let mut settings = Settings::default();
            change(&mut settings);
            reach(&settings).map_err(|reply| reply.reason().map(str::to_owned))
        };
        assert_eq!(with(|_| ()).unwrap_err().as_deref(), Some("usage"));
        let named = with(|s| s.name = Some("relay.example.org".into())).unwrap();
        assert_eq!(named, Reach::Acme("relay.example.org".into()));
        assert_eq!(named.url(443), "https://relay.example.org/");
        assert_eq!(named.url(7443), "https://relay.example.org:7443/");
        let wrong = with(|s| s.name = Some("Relay.Example".into()));
        assert_eq!(wrong.unwrap_err().as_deref(), Some("usage"));
        let six = with(|s| s.address = Some("2001:db8::1".into()));
        assert_eq!(six.unwrap_err().as_deref(), Some("ipv6_literal"));
        let bare = with(|s| s.address = Some("192.0.2.1".into()));
        assert_eq!(bare.unwrap_err().as_deref(), Some("usage"));
        let plain = with(|s| {
            s.address = Some("192.0.2.1".into());
            s.insecure_http = true;
        });
        assert_eq!(plain.unwrap().url(7443), "http://192.0.2.1:7443/");
        // Only a name with a certificate may be announced.
        let loud = with(|s| {
            s.address = Some("192.0.2.1".into());
            s.insecure_http = true;
            s.announce = true;
        });
        assert_eq!(loud.unwrap_err().as_deref(), Some("usage"));
    }

    #[test]
    fn device_rate_is_checked_after_loading_saved_settings() {
        let saved = Settings {
            name: Some("relay.example.org".into()),
            device_rate: Some(9),
            ..Settings::default()
        };
        assert!(reach(&saved).is_err());
        for text in ["10", "none"] {
            let given = Settings {
                device_rate: Some(limit(text).unwrap()),
                ..Settings::default()
            };
            assert!(reach(&given.over(saved.clone())).is_ok());
        }
    }

    #[test]
    fn saved_settings_fill_in_what_was_not_given() {
        let saved = Settings {
            name: Some("relay.example.org".into()),
            total_rate: Some(1 << 20),
            cap: Some(0),
            ..Settings::default()
        };
        let given = Settings {
            device_rate: Some(1 << 10),
            ..Settings::default()
        };
        let both = given.over(saved.clone());
        assert_eq!(both.name, saved.name);
        let limits = both.limits();
        assert_eq!(limits.device_rate, Some(1 << 10));
        assert_eq!(limits.total_rate, Some(1 << 20));
        assert_eq!(limits.cap, None, "`none` is kept as 0");
        // An address takes the place of a saved name.
        let moved = Settings {
            address: Some("192.0.2.1".into()),
            ..Settings::default()
        };
        assert_eq!(moved.over(saved).name, None);
        let test = Settings {
            address: Some("203.0.113.7".into()),
            publish_address: true,
            acme_staging: true,
            ..Settings::default()
        };
        let real = Settings {
            acme_staging: false,
            ..test.clone()
        };
        assert!(Settings::default().over(test.clone()).acme_staging);
        assert!(!real.over(test).acme_staging);
        assert_eq!(Settings::default().limits().total_rate, Some(4 << 20));
    }
}
