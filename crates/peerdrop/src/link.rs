//! `peerdrop://` links (spec §4.3): where a peer is, what to do there, and
//! the token that allows it.

use std::net::SocketAddr;

use crate::token::Secret;

/// The binding version a link names (§4.3).
const VERSION: &str = "v1";
const SCHEME: &str = "peerdrop://";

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
pub struct Link {
    /// The peer's id, as its transport spells it.
    pub peer: String,
    pub mode: Mode,
    pub relays: Vec<String>,
    pub addrs: Vec<SocketAddr>,
    pub token: Option<Secret>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadLink {
    #[error("that is not a PeerDrop link")]
    NotALink,
    #[error("that link is for another version of PeerDrop")]
    Version,
    #[error("that link is damaged")]
    Damaged,
}

impl Link {
    pub fn parse(text: &str) -> Result<Self, BadLink> {
        let rest = text.trim().strip_prefix(SCHEME).ok_or(BadLink::NotALink)?;
        let (rest, token) = match rest.split_once('#') {
            Some((rest, token)) => (rest, Some(token)),
            None => (rest, None),
        };
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (version, peer) = path.split_once('/').ok_or(BadLink::Damaged)?;
        if version != VERSION {
            return Err(BadLink::Version);
        }
        let id = peer.len() == 64 && peer.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !id {
            return Err(BadLink::Damaged);
        }
        let mut link = Self {
            peer: peer.to_owned(),
            mode: Mode::Push,
            relays: Vec::new(),
            addrs: Vec::new(),
            token: None,
        };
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
        if let Some(token) = token {
            link.token = Some(Secret::parse(token).map_err(|_| BadLink::Damaged)?);
        }
        Ok(link)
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

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn decode(text: &str) -> Option<String> {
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
