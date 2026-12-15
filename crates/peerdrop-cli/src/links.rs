//! Links and spoken codes as the person hands them over, and links as written out.

use std::fs::File;
use std::io::{self, Read};

use peerdrop::link::{BadLink, Link};
use peerdrop::v2::{self, Code};

use crate::reply::{Exit, Reply, Result};
use crate::transfer::Protocol;

/// Reads a spoken code: from a file, or from stdin (`-`).
pub fn read_code(from: &str) -> Result<Code> {
    if Code::parse(from).is_ok() {
        let message = "others can read a command line; put the code in a file, or pass `-` and \
                       type it";
        return Err(Reply::fail(Exit::Usage, "secret_on_command_line", message));
    }
    let typed = match from {
        "-" => {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            line
        }
        file => std::fs::read_to_string(file)?,
    };
    Code::parse(&typed).map_err(|e| Reply::fail(Exit::Usage, "code_damaged", e.to_string()))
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
        let link = Link {
            peer: from.to_ascii_lowercase(),
            mode: peerdrop::link::Mode::Push,
            relays: Vec::new(),
            addrs: Vec::new(),
            hosts: Vec::new(),
            token: None,
        };
        return Ok((link, None));
    }
    let mut text = String::new();
    let source: Box<dyn Read> = if from == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(
            File::open(from).map_err(|e| Reply::fail(Exit::Usage, "io", format!("{from}: {e}")))?,
        )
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
