//! A certificate for a bare IPv4 address, from Let's Encrypt or another ACME
//! authority. It proves the address by TLS-ALPN-01 (RFC 8737 and 8738), which
//! comes in on TCP port 443 of that address.
//!
//! **Publishes the address.** Let's Encrypt writes every certificate to public
//! logs that nobody can take it out of. Ask the person who owns the address
//! first, and call [`AddressCertificate::obtain`] only after a clear yes.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use http_body_util::BodyExt;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse,
    CertificateIdentifier, ChallengeType, Error, HttpClient, Identifier, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use iroh_relay::server::streams::MaybeTlsStream;
use iroh_relay::tls::{CaTlsConfig, default_provider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use x509_parser::extensions::GeneralName;

use super::limits::{Clock, system_clock};
use super::server::{Tls, server_config};
use crate::owner_only;

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// The protocol by which an authority asks for the proof.
const PROOF: &[u8] = b"acme-tls/1";
/// Let's Encrypt gives certificates for an address in this profile only.
const PROFILE: &str = "shortlived";
/// How long one request to the authority may take.
const ANSWER: Duration = Duration::from_secs(30);
/// How long the authority may take to check the address or to sign.
const WORK: RetryPolicy = RetryPolicy::new()
    .initial_delay(Duration::from_millis(500))
    .timeout(Duration::from_secs(90));
/// The wait after the authority could not be reached. Nothing was ordered.
const UNREACHED: u64 = 300;
/// The longest wait that an authority can ask for.
const LONGEST: u64 = 7 * DAY;

/// Who gives the certificate.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Authority {
    /// Let's Encrypt. Using it accepts its subscriber agreement.
    LetsEncrypt,
    /// Its test service. Nobody trusts these certificates. The address is
    /// published in logs for tests.
    LetsEncryptStaging,
    /// Another ACME server, such as one on this computer for tests.
    Other {
        /// The URL of its directory.
        directory: String,
        /// Trusted for requests to it, beside the web's authorities.
        roots: Vec<CertificateDer<'static>>,
    },
}

impl Authority {
    fn directory(&self) -> &str {
        match self {
            Self::LetsEncrypt => "https://acme-v02.api.letsencrypt.org/directory",
            Self::LetsEncryptStaging => "https://acme-staging-v02.api.letsencrypt.org/directory",
            Self::Other { directory, .. } => directory,
        }
    }

    /// The name of its folder, so that no test certificate passes for a real
    /// one.
    fn folder(&self) -> String {
        match self {
            Self::LetsEncrypt => "lets-encrypt".into(),
            Self::LetsEncryptStaging => "lets-encrypt-staging".into(),
            Self::Other { directory, .. } => {
                format!("other-{}", blake3::hash(directory.as_bytes()))
            }
        }
    }
}

/// Why there is no new certificate. Holds no text of the authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CertificateProblem {
    /// The authority did not answer, or not in a way that makes sense.
    Unreachable,
    /// It could not check the address: its connection to TCP port 443 did not
    /// arrive here.
    NotProven,
    /// It gave too many certificates for this address, or saw too many failures.
    RateLimited,
    /// It refused for another reason.
    Refused,
    /// The files of the certificate could not be read or written.
    Storage,
}

impl CertificateProblem {
    /// The same as a fixed word.
    pub fn word(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::NotProven => "not_proven",
            Self::RateLimited => "rate_limited",
            Self::Refused => "refused",
            Self::Storage => "storage",
        }
    }
}

impl std::fmt::Display for CertificateProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

impl std::error::Error for CertificateProblem {}

impl From<std::io::Error> for CertificateProblem {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

impl From<Error> for CertificateProblem {
    fn from(error: Error) -> Self {
        let Error::Api(problem) = error else {
            return Self::Unreachable;
        };
        let kind = problem.r#type.unwrap_or_default();
        match kind.rsplit(':').next().unwrap_or_default() {
            "rateLimited" => Self::RateLimited,
            "connection" | "tls" | "unauthorized" | "incorrectResponse" => Self::NotProven,
            "serverInternal" => Self::Unreachable,
            _ => Self::Refused,
        }
    }
}

/// How a certificate stands, as numbers and fixed words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CertificateStatus {
    /// Seconds until it ends. `None`: there is none that is valid now.
    pub expires_in: Option<u64>,
    /// Seconds until the one that is there becomes valid. The clock of this
    /// computer is then most likely behind.
    pub starts_in: Option<u64>,
    /// What went wrong the last time, if nothing went right since.
    pub problem: Option<CertificateProblem>,
    /// Seconds until the next attempt is allowed, after a problem.
    pub retry_in: Option<u64>,
}

/// What is kept between runs, so that a relay that starts again and again
/// asks no more often than one that runs on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Notes {
    /// When to get the next certificate.
    renew_at: u64,
    /// When to ask the authority again for its advice on that.
    ask_at: u64,
    failures: u32,
    next_try: u64,
    problem: Option<CertificateProblem>,
}

impl Notes {
    /// The seconds until the next try. A longer wait than any that is given
    /// comes from a clock that was wrong, and does not count.
    fn wait(&self, now: u64) -> u64 {
        let left = self.next_try.saturating_sub(now);
        if left > LONGEST { 0 } else { left }
    }
}

/// A certificate with its key, and how long it is valid.
struct Held {
    key: Arc<CertifiedKey>,
    from: u64,
    until: u64,
}

impl Held {
    /// Reads the key and the chain, if they are for `address` and belong
    /// together.
    fn read(pem: &[u8], address: Ipv4Addr) -> Option<Self> {
        let key = PrivateKeyDer::from_pem_slice(pem).ok()?;
        let chain: Vec<_> = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<_, _>>()
            .ok()?;
        let (_, leaf) = x509_parser::parse_x509_certificate(chain.first()?).ok()?;
        let names = leaf.subject_alternative_name().ok()??;
        let ours = GeneralName::IPAddress(&address.octets());
        if !names.value.general_names.contains(&ours) {
            return None;
        }
        let valid = leaf.validity();
        let (from, until) = (valid.not_before.timestamp(), valid.not_after.timestamp());
        // This refuses a key that belongs to another certificate.
        let key = CertifiedKey::from_der(chain, key, &default_provider()).ok()?;
        Some(Self {
            key: Arc::new(key),
            from: from.try_into().ok()?,
            until: until.try_into().ok()?,
        })
    }

    fn halfway(&self) -> u64 {
        self.from + self.until.saturating_sub(self.from) / 2
    }
}

/// What a TLS handshake needs to know.
struct Live {
    held: RwLock<Option<Held>>,
    /// Answers the authority while it checks the address.
    proof: RwLock<Option<Arc<rustls::ServerConfig>>>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Live")
    }
}

impl ResolvesServerCert for Live {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let held = self.held.read().expect("certificate");
        held.as_ref().map(|held| held.key.clone())
    }
}

/// How the relay uses an [`AddressCertificate`]. See [`AddressCertificate::tls`].
#[derive(Clone)]
pub struct AddressTls {
    live: Arc<Live>,
    config: Arc<rustls::ServerConfig>,
}

impl AddressTls {
    pub(super) fn config(&self) -> rustls::ServerConfig {
        self.config.as_ref().clone()
    }

    pub(super) async fn accept(&self, stream: TcpStream) -> Option<MaybeTlsStream> {
        let start = tokio_rustls::LazyConfigAcceptor::new(Default::default(), stream);
        let start = start.await.ok()?;
        let asks_for_proof = start
            .client_hello()
            .alpn()
            .is_some_and(|mut all| all.any(|one| one == PROOF));
        if !asks_for_proof {
            let stream = start.into_stream(self.config.clone()).await.ok()?;
            return Some(MaybeTlsStream::Tls(stream));
        }
        let proof = self.live.proof.read().expect("proof").clone()?;
        if let Ok(mut stream) = start.into_stream(proof).await {
            let _ = stream.shutdown().await;
        }
        None
    }
}

/// Takes the proof away again, however the order ends.
struct Proving<'a>(&'a Live);

impl Drop for Proving<'_> {
    fn drop(&mut self) {
        *self.0.proof.write().expect("proof") = None;
    }
}

/// The certificate of one address: kept in a folder, got and renewed by
/// [`obtain`](Self::obtain), and used by a relay through [`tls`](Self::tls).
///
/// The account key and the certificate's key are secrets. They are in files
/// that only this user can read, and no method gives them out.
pub struct AddressCertificate {
    address: Ipv4Addr,
    authority: Authority,
    folder: PathBuf,
    tls: AddressTls,
    notes: Mutex<Notes>,
    /// One order at a time.
    ordering: tokio::sync::Mutex<()>,
    clock: Clock,
}

impl AddressCertificate {
    /// Reads what `folder` holds for `address`. Sends nothing.
    pub fn open(address: Ipv4Addr, authority: Authority, folder: &Path) -> std::io::Result<Self> {
        Self::with_clock(address, authority, folder, system_clock())
    }

    fn with_clock(
        address: Ipv4Addr,
        authority: Authority,
        folder: &Path,
        clock: Clock,
    ) -> std::io::Result<Self> {
        let folder = folder.join(authority.folder());
        owner_only::create_dir(&folder)?;
        let held = read(&folder.join(format!("{address}.pem")))?;
        let held = held.and_then(|pem| Held::read(&pem, address));
        let notes = read(&folder.join(format!("{address}.json")))?;
        let notes = notes.and_then(|text| serde_json::from_slice(&text).ok());
        let mut notes: Notes = notes.unwrap_or_default();
        if let Some(held) = held.as_ref().filter(|_| notes.renew_at == 0) {
            notes.renew_at = held.halfway();
        }
        let live = Arc::new(Live {
            held: RwLock::new(held),
            proof: RwLock::default(),
        });
        let config = server_config()
            .with_no_client_auth()
            .with_cert_resolver(live.clone());
        Ok(Self {
            address,
            authority,
            folder,
            tls: AddressTls {
                live,
                config: Arc::new(config),
            },
            notes: Mutex::new(notes),
            ordering: tokio::sync::Mutex::default(),
            clock,
        })
    }

    /// For [`Config::new`](super::Config::new). The relay has to run already
    /// when the first certificate is ordered, as it answers the check. Until
    /// then it refuses TLS. A renewed certificate serves new connections, and
    /// open ones go on.
    pub fn tls(&self) -> Tls {
        Tls::Address(self.tls.clone())
    }

    /// How it stands now.
    pub fn status(&self) -> CertificateStatus {
        let now = (self.clock)();
        let notes = self.notes.lock().expect("notes");
        let held = self.tls.live.held.read().expect("certificate");
        let from = held.as_ref().map(|held| held.from);
        drop(held);
        CertificateStatus {
            expires_in: self.valid_for(now),
            starts_in: from.filter(|from| *from > now).map(|from| from - now),
            problem: notes.problem,
            retry_in: notes.problem.map(|_| notes.wait(now)),
        }
    }

    fn valid_for(&self, now: u64) -> Option<u64> {
        let held = self.tls.live.held.read().expect("certificate");
        let held = held.as_ref()?;
        (held.from..held.until)
            .contains(&now)
            .then(|| held.until - now)
    }

    /// Whether [`obtain`](Self::obtain) would talk to the authority now.
    pub fn is_due(&self) -> bool {
        let now = (self.clock)();
        let notes = self.notes.lock().expect("notes");
        // A clock before the start of the certificate is no reason to order another.
        let held = self.tls.live.held.read().expect("certificate");
        let wanted = held.as_ref().is_none_or(|held| now >= held.until)
            || now >= notes.renew_at.min(notes.ask_at);
        wanted && notes.wait(now) == 0
    }

    /// Gets the certificate, or a new one when it is time. Call it every
    /// minute or so. **When it is due, this publishes the address.**
    ///
    /// It renews when the authority advises it, else after half of the time.
    /// After a failure it waits 1, 2, 4 and then 6 hours, or longer if the
    /// authority says so. The waits are kept in the folder, and a call during
    /// one sends nothing and gives the last problem again.
    pub async fn obtain(&self) -> Result<(), CertificateProblem> {
        let _one = self.ordering.lock().await;
        let now = (self.clock)();
        if !self.is_due() {
            let problem = self.notes.lock().expect("notes").problem;
            return problem.map_or(Ok(()), Err);
        }
        let mut notes = self.notes.lock().expect("notes").clone();
        notes.next_try = 0;
        let wait = Arc::new(AtomicU64::new(0));
        let done = self.work(now, &mut notes, &wait).await;
        if let Err(problem) = done {
            // Before an order nothing was counted yet.
            if notes.next_try <= now {
                notes.next_try = now + UNREACHED;
                if problem != CertificateProblem::Unreachable {
                    self.count(now, &mut notes);
                }
            }
            let asked = wait.load(Ordering::Relaxed).min(LONGEST);
            notes.next_try = notes.next_try.max((self.clock)() + asked);
            notes.problem = Some(problem);
        }
        let saved = self.save(&notes);
        *self.notes.lock().expect("notes") = notes;
        done?;
        Ok(saved?)
    }

    fn count(&self, now: u64, notes: &mut Notes) {
        let hours = 1 << notes.failures.min(3);
        notes.failures = notes.failures.saturating_add(1);
        notes.next_try = now + HOUR * hours.min(6);
    }

    fn save(&self, notes: &Notes) -> std::io::Result<()> {
        let text = serde_json::to_vec(notes)?;
        replace(&self.folder.join(format!("{}.json", self.address)), &text)
    }

    /// Asks for advice, and orders if it is time.
    async fn work(
        &self,
        now: u64,
        notes: &mut Notes,
        wait: &Arc<AtomicU64>,
    ) -> Result<(), CertificateProblem> {
        let account = self.account(wait).await?;
        let held = {
            let held = self.tls.live.held.read().expect("certificate");
            held.as_ref()
                .filter(|held| held.until > now)
                .map(|held| (held.key.cert[0].clone(), held.until))
        };
        let mut replaces = None;
        if let Some((leaf, until)) = &held {
            notes.ask_at = now + 6 * HOUR;
            if let Ok(id) = CertificateIdentifier::try_from(leaf)
                && let Ok((advice, again)) = account.renewal_info(&id).await
            {
                let window = advice.suggested_window;
                let start = window.start.unix_timestamp().max(0) as u64;
                let end = window.end.unix_timestamp().max(0) as u64;
                // Somewhere in the window, so that not everybody comes at once.
                if !(start..=end).contains(&notes.renew_at) {
                    let width = end.saturating_sub(start) + 1;
                    notes.renew_at = start + rand::random::<u64>() % width;
                }
                notes.ask_at = now + again.as_secs().clamp(HOUR, DAY);
                replaces = Some(id.into_owned());
            }
            // Whatever it advises, leave a day for things that go wrong.
            notes.renew_at = notes.renew_at.min(until.saturating_sub(DAY));
            if now < notes.renew_at {
                (notes.failures, notes.problem) = (0, None);
                return Ok(());
            }
        }
        // An authority can refuse the name of the old certificate.
        let replaces = replaces.filter(|_| notes.failures == 0);
        // Kept before the order, so that a crash does not lead to the next one.
        self.count(now, notes);
        notes.problem = Some(CertificateProblem::Refused);
        self.save(notes)?;
        let held = self.order(&account, replaces, now).await?;
        *notes = Notes {
            renew_at: held.halfway(),
            ask_at: now + 6 * HOUR,
            ..Notes::default()
        };
        *self.tls.live.held.write().expect("certificate") = Some(held);
        self.forget_others(now);
        Ok(())
    }

    /// The account at the authority, made on first use.
    async fn account(&self, wait: &Arc<AtomicU64>) -> Result<Account, CertificateProblem> {
        let file = self.folder.join("account.json");
        let http = Box::new(Http::new(&self.authority, wait.clone())?);
        let builder = Account::builder_with_http(http);
        if let Some(text) = read(&file)? {
            let kept: AccountCredentials =
                serde_json::from_slice(&text).map_err(std::io::Error::from)?;
            return Ok(builder.from_credentials(kept).await?);
        }
        let new = NewAccount {
            contact: &[],
            terms_of_service_agreed: true,
            only_return_existing: false,
        };
        let directory = self.authority.directory().to_owned();
        let (account, credentials) = builder.create(&new, directory, None).await?;
        let text = serde_json::to_vec(&credentials).map_err(std::io::Error::from)?;
        replace(&file, &text)?;
        Ok(account)
    }

    async fn order(
        &self,
        account: &Account,
        replaces: Option<CertificateIdentifier<'static>>,
        now: u64,
    ) -> Result<Held, CertificateProblem> {
        let names = [Identifier::Ip(self.address.into())];
        let mut new = NewOrder::new(&names).profile(PROFILE);
        if let Some(old) = replaces {
            new = new.replaces(old);
        }
        let mut order = account.new_order(&new).await.inspect_err(|error| {
            // The authority forgot the account. The next attempt makes another.
            let gone = |kind: &str| kind.ends_with(":accountDoesNotExist");
            if matches!(error, Error::Api(p) if p.r#type.as_deref().is_some_and(gone)) {
                let _ = std::fs::remove_file(self.folder.join("account.json"));
            }
        })?;
        let _proving = Proving(&self.tls.live);
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            // One of the last hours still counts.
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::TlsAlpn01)
                .ok_or(CertificateProblem::Refused)?;
            let proof = self.proof(challenge.key_authorization().digest().as_ref());
            *self.tls.live.proof.write().expect("proof") =
                Some(proof.ok_or(CertificateProblem::Refused)?);
            challenge.set_ready().await?;
        }
        if order.poll_ready(&WORK).await? != OrderStatus::Ready {
            return Err(CertificateProblem::NotProven);
        }
        let refused = |_| CertificateProblem::Refused;
        let key = rcgen::KeyPair::generate().map_err(refused)?;
        let mut params =
            rcgen::CertificateParams::new(vec![self.address.to_string()]).map_err(refused)?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        let request = params.serialize_request(&key).map_err(refused)?;
        order.finalize_csr(request.der()).await?;
        let chain = order.poll_certificate(&WORK).await?;
        let pem = format!("{}{chain}", key.serialize_pem());
        let held = Held::read(pem.as_bytes(), self.address)
            .filter(|held| held.until > now)
            .ok_or(CertificateProblem::Refused)?;
        replace(
            &self.folder.join(format!("{}.pem", self.address)),
            pem.as_bytes(),
        )?;
        Ok(held)
    }

    /// The self-signed certificate that proves to the authority who answers.
    fn proof(&self, digest: &[u8]) -> Option<Arc<rustls::ServerConfig>> {
        let key = rcgen::KeyPair::generate().ok()?;
        let mut params = rcgen::CertificateParams::new(vec![self.address.to_string()]).ok()?;
        params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
        let made = params.self_signed(&key).ok()?;
        let key = PrivateKeyDer::Pkcs8(key.serialize_der().into());
        let key = default_provider().key_provider.load_private_key(key).ok()?;
        // Not `with_single_cert`: it refuses the extension of the proof, which
        // has to be critical.
        let shown = CertifiedKey::new(vec![made.der().clone()], key);
        let mut config = server_config()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(shown)));
        config.alpn_protocols = vec![PROOF.to_vec()];
        Some(Arc::new(config))
    }

    /// Removes what is kept for addresses that this relay left: a certificate
    /// that ended, and waits that are over.
    fn forget_others(&self, now: u64) {
        for entry in std::fs::read_dir(&self.folder).into_iter().flatten() {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some((ip, "pem" | "json")) = name.to_str().and_then(|name| name.rsplit_once('.'))
            else {
                continue;
            };
            if !ip.parse::<Ipv4Addr>().is_ok_and(|ip| ip != self.address) {
                continue;
            }
            let changed = entry.metadata().and_then(|data| data.modified()).ok();
            let changed = changed.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
            let old = changed.is_some_and(|at| at.as_secs() + 2 * LONGEST < now);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replaces a file that only this user can read, in one step.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension(format!("{}.tmp", crate::token::new_id()));
    let write = || {
        let mut file = owner_only::create_file(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Sends the requests, and keeps how long the authority asks to wait, which
/// instant-acme does not tell.
struct Http {
    client: reqwest::Client,
    wait: Arc<AtomicU64>,
}

impl Http {
    fn new(authority: &Authority, wait: Arc<AtomicU64>) -> std::io::Result<Self> {
        let mut tls = CaTlsConfig::default();
        if let Authority::Other { roots, .. } = authority {
            tls = tls.with_extra_roots(roots.clone());
        }
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls.client_config(default_provider())?)
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!matches!(authority, Authority::Other { .. }))
            .timeout(ANSWER)
            .build()
            .map_err(std::io::Error::other)?;
        Ok(Self { client, wait })
    }
}

impl HttpClient for Http {
    fn request(
        &self,
        request: http::Request<BodyWrapper<bytes::Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let (client, wait) = (self.client.clone(), self.wait.clone());
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let body = match body.collect().await {
                Ok(body) => body.to_bytes(),
                Err(never) => match never {},
            };
            let request = http::Request::from_parts(parts, body);
            let request = request.try_into().map_err(|e| Error::Other(Box::new(e)))?;
            let answer = client.execute(request).await;
            let mut answer = answer.map_err(|e| Error::Other(Box::new(e)))?;
            let after = answer.headers().get(http::header::RETRY_AFTER);
            let after: Option<u64> = after.and_then(|text| {
                let text = text.to_str().ok()?.trim();
                text.parse().ok().or_else(|| {
                    let date = httpdate::parse_http_date(text).ok()?;
                    let left = date.duration_since(std::time::SystemTime::now()).ok()?;
                    Some(left.as_secs() + 1)
                })
            });
            // instant-acme adds it to the clock, which panics if it is huge.
            if after.is_some_and(|after| after > LONGEST) {
                let headers = answer.headers_mut();
                headers.insert(http::header::RETRY_AFTER, LONGEST.into());
            }
            if !answer.status().is_success() {
                wait.store(after.unwrap_or(0), Ordering::Relaxed);
            }
            Ok(http::Response::<reqwest::Body>::from(answer).into())
        })
    }
}

#[cfg(test)]
mod tests;
