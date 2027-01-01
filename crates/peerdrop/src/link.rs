//! `peerdrop://` links (spec §4.3): where a peer is, what to do there, and
//! the token that allows it.

use std::net::SocketAddr;

use iroh::RelayUrl;

use crate::token::Secret;

/// The binding version a link names (§4.3).
const VERSION: &str = "v1";
pub(crate) const SCHEME: &str = "peerdrop://";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Connect and offer files.
    #[default]
    Push,
    /// Connect and fetch the share.
    Pull,
}

/// `Debug` leaves the secret out; [`Link::expose`] writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Link {
    /// The peer's id, as its transport spells it.
    pub peer: String,
    pub mode: Mode,
    pub relays: Vec<String>,
    pub addrs: Vec<SocketAddr>,
    /// Names with a port, which only [v2 links](crate::v2::link) have.
    pub hosts: Vec<String>,
    /// Where it listens for TCP on a local network (`x-lan-tcp`), an experiment
    /// of v2 links.
    pub lan_tcp: Vec<SocketAddr>,
    pub token: Option<Secret>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BadLink {
    #[error("that is not a PeerDrop link")]
    NotALink,
    #[error("that link is for another version of PeerDrop")]
    Version,
    #[error("that link is damaged")]
    Damaged,
}

impl Link {
    /// A link to `peer` with no hints and no token. Set those after, as needed.
    pub fn new(peer: String, mode: Mode) -> Self {
        Self {
            peer,
            mode,
            relays: Vec::new(),
            addrs: Vec::new(),
            hosts: Vec::new(),
            lan_tcp: Vec::new(),
            token: None,
        }
    }

    pub fn parse(text: &str) -> Result<Self, BadLink> {
        let (mut link, query) = Self::without_hints(text, VERSION)?;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').ok_or(BadLink::Damaged)?;
            let value = decode(value).ok_or(BadLink::Damaged)?;
            match name {
                "m" if value == "push" => link.mode = Mode::Push,
                "m" if value == "pull" => link.mode = Mode::Pull,
                "m" => return Err(BadLink::Damaged),
                "r" if value.starts_with("https://") || value.starts_with("http://") => {
                    link.relays.push(value);
                }
                "r" => return Err(BadLink::Damaged),
                "a" => link
                    .addrs
                    .push(value.parse().map_err(|_| BadLink::Damaged)?),
                // A later version's hint.
                _ => {}
            }
        }
        Ok(link)
    }

    /// All of a link of this version but its query, which comes beside it.
    pub(crate) fn without_hints<'a>(
        text: &'a str,
        wanted: &str,
    ) -> Result<(Self, &'a str), BadLink> {
        let rest = text.trim().strip_prefix(SCHEME).ok_or(BadLink::NotALink)?;
        let (rest, token) = match rest.split_once('#') {
            Some((rest, token)) => (rest, Some(token)),
            None => (rest, None),
        };
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (version, peer) = path.split_once('/').ok_or(BadLink::Damaged)?;
        if version != wanted {
            return Err(BadLink::Version);
        }
        let id = peer.len() == 64 && peer.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !id {
            return Err(BadLink::Damaged);
        }
        let token = token.map(|token| Secret::parse(token).map_err(|_| BadLink::Damaged));
        let link = Self {
            token: token.transpose()?,
            ..Self::new(peer.to_owned(), Mode::Push)
        };
        Ok((link, query))
    }

    /// The whole link, secret included.
    #[must_use]
    pub fn expose(&self) -> String {
        let mode = match self.mode {
            Mode::Push => "push",
            Mode::Pull => "pull",
        };
        let mut link = format!("{SCHEME}{VERSION}/{}?m={mode}", self.peer);
        for relay in &self.relays {
            link += &format!("&r={}", encode(relay));
        }
        for addr in &self.addrs {
            link += &format!("&a={}", encode(&addr.to_string()));
        }
        if let Some(token) = &self.token {
            link += &format!("#{}", token.expose());
        }
        link
    }
}

/// Whether others may read the address of this relay, as everyone with a link
/// does: it holds no user name, password, query or fragment. A secret in its
/// path cannot be told from an ordinary path.
#[must_use]
pub fn may_share(relay: &RelayUrl) -> bool {
    without_secret(relay) == relay.as_str()
}

/// The address of `relay` without what [`may_share`] looks for.
#[must_use]
pub fn without_secret(relay: &RelayUrl) -> String {
    let host = relay.host_str().unwrap_or_default();
    let port = relay.port().map(|port| format!(":{port}"));
    let port = port.unwrap_or_default();
    format!("{}://{host}{port}{}", relay.scheme(), relay.path())
}

fn encode(text: &str) -> String {
    encode_but(text, b"")
}

/// Percent-encodes all but the unreserved characters and those in `plain`.
pub(crate) fn encode_but(text: &str, plain: &[u8]) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || plain.contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub(crate) fn decode(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut out = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(data_encoding::HEXLOWER_PERMISSIVE.decode(&hex).ok()?[0]);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_address_of_a_relay_is_shared_without_a_secret_alone() {
        for (text, left) in [
            ("https://relay.example/", None),
            ("https://[2001:db8::1]:8443/behind/", None),
            ("https://me@relay.example/", Some("https://relay.example/")),
            (
                "https://me:made-up@relay.example:8443/behind/",
                Some("https://relay.example:8443/behind/"),
            ),
            (
                "https://:made-up@relay.example/",
                Some("https://relay.example/"),
            ),
            (
                "https://relay.example/?token=made-up",
                Some("https://relay.example/"),
            ),
            (
                "https://relay.example/#made-up",
                Some("https://relay.example/"),
            ),
        ] {
            let relay: RelayUrl = text.parse().unwrap();
            assert_eq!(may_share(&relay), left.is_none(), "{text}");
            assert_eq!(without_secret(&relay), left.unwrap_or(text));
        }
    }
}
