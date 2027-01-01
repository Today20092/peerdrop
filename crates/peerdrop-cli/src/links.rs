//! Links and spoken codes as the person hands them over, and links as written out.

use std::fs::File;
use std::io::{self, Read};

use peerdrop::link::{BadLink, Link};
use peerdrop::v2::{self, Code};

use crate::reply::{Exit, Reply, Result, unreadable};
use crate::transfer::Protocol;

/// What the owner reads on stderr when a link is made without their relay.
pub const RELAY_LEFT_OUT: &str = "a relay was left out of the link: its address holds a name, a \
    password or a part after ? or #, and everyone with the link would read that. Without a direct \
    way the link does not work. PeerDrop does not log in with these parts, so give the address \
    without them";

/// Reads a spoken code: from a file, or from stdin (`-`).
pub fn read_code(from: &str) -> Result<Code> {
    let typed = read_secret(from, Code::parse(from).is_ok())?;
    Code::parse(&typed).map_err(|e| Reply::fail(Exit::Usage, "code_damaged", e.to_string()))
}

/// The same for a code or link of Magic Wormhole.
pub fn read_wormhole_code(from: &str) -> Result<peerdrop_wormhole::Code> {
    let typed = read_secret(from, is_wormhole_code(from))?;
    let none = "that is no Magic Wormhole code, which looks like 7-guitarist-revenge";
    let none = || Reply::fail(Exit::Usage, "code_damaged", none);
    Ok(peerdrop_wormhole::parse_code(&typed).ok_or_else(none)??)
}

pub fn is_wormhole_code(text: &str) -> bool {
    peerdrop_wormhole::parse_code(text).is_some()
}

/// The same for a ticket of sendme.
pub fn read_ticket(from: &str) -> Result<peerdrop_sendme::Ticket> {
    Ok(read_secret(from, is_ticket(from))?.parse::<peerdrop_sendme::Ticket>()?)
}

/// Also one of a kind that is not supported: it is as secret.
pub fn is_ticket(text: &str) -> bool {
    let ticket = text.parse::<peerdrop_sendme::Ticket>();
    !matches!(ticket, Err(peerdrop_sendme::Error::NotATicket))
}

fn read_secret(from: &str, is_secret: bool) -> Result<String> {
    if is_secret {
        let message = "others can read a command line; put the secret in a file, or pass `-` and \
                       type it. If this is the name of a file, write it as ./NAME";
        return Err(Reply::fail(Exit::Usage, "secret_on_command_line", message));
    }
    match from {
        "-" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            Ok(line)
        }
        file => Ok(std::fs::read_to_string(file)?),
    }
}

/// A link of v1, or also one of v2 where that is what the transfer speaks.
pub fn parse_link(text: &str, protocol: Protocol) -> std::result::Result<Link, BadLink> {
    match Link::parse(text) {
        Err(BadLink::Version) if protocol == Protocol::V2 => v2::link::parse(text),
        read => read,
    }
}

/// Reads a link: from a file, from stdin (`-`), or given as it is if it holds
/// no secret. Others can read a command line, so a secret there is refused.
/// Also says which version it is of; a peer's id alone is of none.
pub fn read_link(from: &str) -> Result<(Link, Option<Protocol>)> {
    let from = from.trim();
    let damaged = |e: BadLink| Reply::fail(Exit::Usage, "link_damaged", e.to_string());
    let parse = |text: &str| match Link::parse(text) {
        Err(BadLink::Version) => v2::link::parse(text).map(|link| (link, Some(Protocol::V2))),
        read => read.map(|link| (link, Some(Protocol::V1))),
    };
    if from.starts_with("peerdrop:") {
        let (link, version) = parse(from).map_err(damaged)?;
        if link.token.is_some() {
            let message = "a link with a token is a secret, and others can read a command line; \
                           put it in a file and pass the file, or pass - and write it to stdin";
            return Err(Reply::fail(Exit::Usage, "secret_on_command_line", message));
        }
        return Ok((link, version));
    }
    if from.len() == 64 && from.bytes().all(|b| b.is_ascii_hexdigit()) {
        let link = Link::new(from.to_ascii_lowercase(), peerdrop::link::Mode::Push);
        return Ok((link, None));
    }
    let mut text = String::new();
    let source: Box<dyn Read> = if from == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(from).map_err(|e| unreadable(from.as_ref(), &e))?)
    };
    // No link is longer; a wrong file may be.
    source.take(64 << 10).read_to_string(&mut text)?;
    parse(text.trim()).map_err(damaged)
}

/// A link's text as `protocol` writes it, secret included.
pub fn write_link(link: &Link, protocol: Protocol) -> String {
    match protocol {
        Protocol::V2 => v2::link::expose(link),
        Protocol::V1 => link.expose(),
    }
}
