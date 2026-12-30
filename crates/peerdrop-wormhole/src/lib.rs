//! Exchange files with [Magic Wormhole](https://github.com/magic-wormhole/magic-wormhole)
//! programs, using the sources and destinations of [`peerdrop`].
//!
//! [`allocate`] makes a code and sends to whoever types it; [`parse_code`] and
//! [`receive`] join a sender. This is an adapter crate: it keeps
//! [the rules for one](https://github.com/Today20092/peerdrop/blob/main/docs/bindings/adapter-crates.md)
//! and never opens a PeerDrop session.
//!
//! Written from the protocol documents
//! (<https://github.com/magic-wormhole/magic-wormhole-protocols>) and checked
//! against the MIT Python program; nothing comes from the EUPL Rust crate.
//! The cryptography is RustCrypto's `spake2`, `crypto_secretbox`, `hkdf` and
//! `sha2`.
//!
//! Tested against the Python program 0.25.0 and wormhole-william 1.0.8, both
//! ways, [on one Windows computer](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/compatibility/wormhole.md#the-rust-crate).
//! **Not yet tested** with other Magic Wormhole programs, between two
//! computers, or on other systems.
//!
//! What it does not do: text messages, Dilation, receiving a code by sending
//! (`role=leader`), servers that ask for proof of work, resuming, and
//! browsers, which cannot open the TCP connections of transit. A Wormhole
//! proves no identity: the other side is only someone who knows the code.
//!
//! What it sends: files of a known size, one as a file and several as a folder
//! under 4 GB and 65 535 files. Items that are empty folders, texts or links
//! are refused. No execute bit, date or MIME type goes along, and a source's
//! `blake3`, if it has one, is checked but not sent.
//!
//! Empty folders inside a received folder are left out, and a folder with
//! nothing in it may be refused.
//!
//! The `Debug` output of listings and reports holds file names and addresses:
//! keep it out of logs that are shared. Names in an offer come from the other
//! side; show them to a person through [`peerdrop::path::visible`].

mod mailbox;
mod receive;
mod send;
mod transit;
mod words;
mod zip;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crypto_secretbox::aead::{Aead, KeyInit};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};
use hkdf::Hkdf;
use peerdrop::wire::{DeclineReason, FailReason};
use sha2::{Digest, Sha256};

pub use receive::{Incoming, Listing, ReceiveReport, Received, Staging, receive};
pub use send::{Pending, SendReport, Sent, allocate};

/// The file-transfer app every Wormhole client uses.
const APPID: &str = "lothar.com/wormhole/text-or-file-xfer";
/// The public mailbox server that the Magic Wormhole programs use.
pub const PUBLIC_MAILBOX: &str = "wss://relay.magic-wormhole.io/v1";
/// The public transit relay that they use.
pub const PUBLIC_RELAY: &str = "transit.magic-wormhole.io:4001";
/// How much of a file goes in one transit record.
const RECORD: usize = 256 * 1024;
/// How often a transfer reports progress, at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// Why something could not be done. No variant holds a code, a file name or an
/// address.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// What the app gave cannot be used.
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    /// The link names a mailbox server that `Options` does not.
    #[error("the link names a mailbox server that was not allowed")]
    ServerNotAllowed,
    #[error("the mailbox server: {0}")]
    Server(&'static str),
    #[error("the code is already in use")]
    CodeInUse,
    #[error("the code is wrong")]
    WrongCode,
    #[error("{0} did not answer in time")]
    TimedOut(&'static str),
    /// The other side stopped, or turned the offer down.
    #[error("the other side gave up")]
    GaveUp,
    #[error("cancelled")]
    Cancelled,
    #[error("the other side broke the protocol: {0}")]
    Protocol(&'static str),
    #[error("the connection to the other side failed: {0}")]
    Connection(&'static str),
    /// A source could not be read, or is not what its item says.
    #[error("a source could not be read, or changed")]
    Source,
    #[error("more bytes or files than allowed")]
    TooLarge,
    /// The destination refused the offer before anything moved.
    #[error("declined: {0:?}")]
    Declined(DeclineReason),
    /// The destination could not save.
    #[error("the destination could not save: {0:?}")]
    NotSaved(FailReason),
    #[error("the staging folder: {0}")]
    Staging(std::io::ErrorKind),
}

/// Which way the file bytes may go. A relay is written `host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transit {
    /// No relay is offered or used, also not one the other side names.
    DirectOnly,
    /// Direct connections first, then this relay or one the other side names.
    DirectOrRelay(String),
    /// No direct connection is offered or tried and no relay the other side
    /// names is used, so neither side learns the other's address from it. Two
    /// sides that are both `RelayOnly` need the same relay.
    RelayOnly(String),
}

/// The servers and names of one transfer. The default uses the public servers
/// of Magic Wormhole.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Options {
    /// The mailbox server's `ws://` or `wss://` URL. For a link that names
    /// one ([`Code::rendezvous`]), put that URL here to allow it.
    pub mailbox: String,
    pub transit: Transit,
    /// Addresses of this device to offer besides that of the default route.
    pub interfaces: Vec<IpAddr>,
    /// The folder's name when several items are sent that share none.
    pub bundle_name: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mailbox: PUBLIC_MAILBOX.to_owned(),
            transit: Transit::DirectOrRelay(PUBLIC_RELAY.to_owned()),
            interfaces: Vec::new(),
            bundle_name: "files".to_owned(),
        }
    }
}

impl Options {
    fn check(&self) -> Result<(), Error> {
        if !(self.mailbox.starts_with("ws://") || self.mailbox.starts_with("wss://")) {
            return Err(Error::Invalid("a mailbox server is a ws:// or wss:// URL"));
        }
        if let Transit::DirectOrRelay(relay) | Transit::RelayOnly(relay) = &self.transit {
            transit::relay_address(relay)?;
        }
        Ok(())
    }
}

/// A code such as `7-guitarist-revenge`. It is a secret until the transfer
/// ends.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    code: String,
    rendezvous: Option<String>,
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Code(…)")
    }
}

impl Code {
    /// The code itself, to show to a person.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.code
    }

    /// The mailbox server that a link named, which [`receive`] uses only if
    /// [`Options::mailbox`] is the same.
    #[must_use]
    pub fn rendezvous(&self) -> Option<&str> {
        self.rendezvous.as_deref()
    }
}

/// The code in what someone typed or scanned: a code, or a
/// `wormhole-transfer:` URI. `None` when it is neither.
#[must_use]
pub fn parse_code(text: &str) -> Option<Result<Code, Error>> {
    let text = text.trim();
    let Some(uri) = text.strip_prefix("wormhole-transfer:") else {
        return is_code(text).then(|| {
            Ok(Code {
                code: text.to_owned(),
                rendezvous: None,
            })
        });
    };
    let (code, query) = uri.split_once('?').unwrap_or((uri, ""));
    let code = decode(code).filter(|c| is_code(c))?;
    let mut rendezvous = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (name, value) = (decode(name)?, decode(value)?);
        match (name.as_str(), value.as_str()) {
            ("version", "0") | ("role", "follower") => {}
            ("rendezvous", url) if public_wss(url) => {
                rendezvous = Some(format!("{}/v1", url.trim_end_matches('/')));
            }
            ("rendezvous", _) => {
                return Some(Err(Error::Unsupported(
                    "a mailbox server without TLS, or on this network",
                )));
            }
            ("role", "leader") => {
                return Some(Err(Error::Unsupported("receiving a code by sending")));
            }
            _ => return Some(Err(Error::Invalid("the Wormhole link is malformed"))),
        }
    }
    Some(Ok(Code { code, rendezvous }))
}

fn decode(text: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(text).decode_utf8();
    decoded.ok().map(Into::into)
}

/// Whether a link's mailbox server is reached over TLS and doesn't name this
/// device or its LAN: a link could otherwise point an app at local services.
/// What a name resolves to is checked again when it is dialled.
fn public_wss(url: &str) -> bool {
    let Ok(uri) = url.parse::<http::Uri>() else {
        return false;
    };
    let (Some(authority), Some(host)) = (uri.authority(), uri.host()) else {
        return false;
    };
    let plain = authority.as_str() == host
        || uri
            .port_u16()
            .is_some_and(|port| authority.as_str() == format!("{host}:{port}"));
    if uri.scheme_str() != Some("wss") || !plain {
        return false;
    }
    if let Some(v6) = host.strip_prefix('[') {
        let v6 = v6
            .strip_suffix(']')
            .and_then(|v6| v6.parse::<Ipv6Addr>().ok());
        return v6.is_some_and(|ip| is_public(ip.into()));
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return is_public(ip.into());
    }
    let name = host.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    let Some((_, last)) = name.rsplit_once('.') else {
        return false;
    };
    // A name ending in a number is an address in another spelling.
    let numeric = last.bytes().all(|b| b.is_ascii_digit()) || last.starts_with("0x");
    let local = ["localhost", "local", "lan", "internal"].contains(&last)
        || name == "home.arpa"
        || name.ends_with(".home.arpa");
    let letters = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    !numeric && !local && name.bytes().all(letters)
}

/// Whether an address is on the public internet, as far as its number says.
fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            // Also "this network", the shared space of carriers and VPNs, and
            // the reserved top.
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || a >= 240)
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let v4 = |high: u16, low: u16| {
                let [a, b] = high.to_be_bytes();
                let [c, d] = low.to_be_bytes();
                is_public(Ipv4Addr::new(a, b, c, d).into())
            };
            match s {
                // NAT64 and 6to4 carry an IPv4 address.
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => v4(high, low),
                [0x2002, high, low, ..] => v4(high, low),
                // Otherwise only global unicast.
                _ => s[0] & 0xe000 == 0x2000,
            }
        }
    }
}

/// `<number>-<word>[-<word>…]`.
fn is_code(text: &str) -> bool {
    let mut parts = text.split('-');
    let nameplate = parts.next().unwrap_or_default();
    let words: Vec<_> = parts.collect();
    !nameplate.is_empty()
        && nameplate.bytes().all(|b| b.is_ascii_digit())
        && !words.is_empty()
        && words
            .iter()
            .all(|w| !w.is_empty() && !w.chars().any(char::is_whitespace))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system's random source works");
    bytes
}

/// HKDF-SHA256 of `key` for `purpose`, no salt: Wormhole's `derive_key`.
fn derive_key(key: &[u8], purpose: &[u8]) -> [u8; 32] {
    // Not `[0; 32]`: CodeQL reads a zero literal that becomes a key as hard-coded.
    let mut out = <[u8; 32]>::default();
    Hkdf::<Sha256>::new(None, key)
        .expand(purpose, &mut out)
        .expect("32 bytes is a valid HKDF length");
    out
}

/// The key one side's messages in one phase are sealed with.
fn phase_key(key: &[u8], side: &str, phase: &str) -> [u8; 32] {
    let mut purpose = b"wormhole:phase:".to_vec();
    purpose.extend_from_slice(&Sha256::digest(side.as_bytes()));
    purpose.extend_from_slice(&Sha256::digest(phase.as_bytes()));
    derive_key(key, &purpose)
}

/// Transit's key. The app id is fixed here even when a client changes its own
/// (the Python reference's "BUG339").
fn transit_key(key: &[u8]) -> [u8; 32] {
    derive_key(key, format!("{APPID}/transit-key").as_bytes())
}

/// NaCl secretbox with a random nonce, prepended.
fn seal(key: &[u8; 32], plain: &[u8]) -> Vec<u8> {
    let nonce = random_bytes::<24>();
    let sealed = XSalsa20Poly1305::new(Key::from_slice(key))
        .encrypt(Nonce::from_slice(&nonce), plain)
        .expect("secretbox encrypts any length");
    [nonce.as_slice(), &sealed].concat()
}

/// Opens what [`seal`] made; `None` if the key is wrong or it was altered.
fn open(key: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, sealed) = sealed.split_at_checked(24)?;
    XSalsa20Poly1305::new(Key::from_slice(key))
        .decrypt(Nonce::from_slice(nonce), sealed)
        .ok()
}

/// TLS for a `wss://` mailbox: the web's roots, ring as the crypto. Built
/// once: the root store is a few hundred certificates.
fn tls_connector() -> tokio_websockets::Connector {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    #[allow(deprecated, reason = "ring, as iroh and the rest of PeerDrop use")]
    let config = CONFIG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let ring = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(ring)
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(config)
    });
    tokio_websockets::Connector::Rustls(tokio_rustls::TlsConnector::from(config.clone()))
}

/// Whether no path is there twice, or is both a file and a folder.
fn distinct<'a>(paths: impl Iterator<Item = &'a str> + Clone) -> bool {
    let mut files = HashSet::new();
    paths.clone().all(|path| files.insert(path))
        && paths.into_iter().all(|path| {
            let mut above = path.match_indices('/').map(|(at, _)| &path[..at]);
            !above.any(|folder| files.contains(folder))
        })
}

/// Resolves once the other side says over the mailbox that it gave up.
async fn gave_up(mailbox: &mut mailbox::Mailbox) {
    loop {
        match mailbox.read().await {
            Ok(message) if message.get("error").is_some() => return,
            Ok(_) => {}
            // The server going away is no word from the other side.
            Err(_) => std::future::pending().await,
        }
    }
}

/// `result`, or that the other side gave up: a hang-up often arrives before
/// the word that says why.
async fn or_gave_up<T>(
    result: Result<T, Error>,
    mailbox: &mut mailbox::Mailbox,
) -> Result<T, Error> {
    if matches!(result, Err(Error::Connection(_)))
        && tokio::time::timeout(Duration::from_secs(1), gave_up(mailbox))
            .await
            .is_ok()
    {
        return Err(Error::GaveUp);
    }
    result
}
