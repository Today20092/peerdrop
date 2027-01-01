//! Links (§10.1): read, written in full or short enough for a QR code, and
//! without the hints that a route policy forbids.

use std::net::{IpAddr, SocketAddr};

use iroh::{RelayUrl, TransportAddr};

use super::route::{Direct, Ours, Permissions, Services};
use crate::link::{BadLink, Link, Mode, SCHEME, decode, encode_but};

const VERSION: &str = "v2";
/// The longest link that still makes a QR code phones read with ease.
pub const QR_BYTES: usize = 250;

/// The volunteer and caller check this form before the caller reads the link (§11.12).
#[cfg(all(
    any(feature = "relay-server", feature = "unstable-rendezvous"),
    not(target_family = "wasm")
))]
pub(crate) fn is_hint(text: &str) -> bool {
    text.len() <= 512
        && text.starts_with("peerdrop://v2/")
        && text.bytes().all(|b| b.is_ascii_graphic() && b != b'#')
}

pub fn parse(text: &str) -> Result<Link, BadLink> {
    let (mut link, query) = Link::without_hints(text, VERSION)?;
    let mut mode = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = decode(value).ok_or(BadLink::Damaged)?;
        match name {
            "m" if mode.is_some() => return Err(BadLink::Damaged),
            "m" => {
                mode = Some(match &*value {
                    "push" => Mode::Push,
                    "pull" => Mode::Pull,
                    _ => return Err(BadLink::Damaged),
                });
            }
            "r" if relay(&value) => link.relays.push(value),
            "a" => link.addrs.push(address(&value).ok_or(BadLink::Damaged)?),
            "h" if host(&value) => link.hosts.push(value),
            "r" | "h" => return Err(BadLink::Damaged),
            // An experiment: what does not fit is passed over, as readers
            // without it do.
            "x-lan-tcp" => link.lan_tcp.extend(address(&value)),
            // Some readers would decode it, and see another link.
            _ if name.contains('%') => return Err(BadLink::Damaged),
            // A later version's hint.
            _ => {}
        }
    }
    link.mode = mode.unwrap_or_default();
    Ok(link)
}

/// The full link, secret included. It leaves out a hint that no reader takes,
/// such as an address that only means something on this device.
#[must_use]
pub fn expose(link: &Link) -> String {
    let mode = match link.mode {
        Mode::Push => "push",
        Mode::Pull => "pull",
    };
    let mut text = format!("{SCHEME}{VERSION}/{}?m={mode}", link.peer);
    let mut add = |name, value: &str| text += &format!("&{name}={}", encode_but(value, b":/"));
    for url in link.relays.iter().filter(|r| relay(r)) {
        add("r", url);
    }
    for addr in link.addrs.iter().map(ToString::to_string) {
        if address(&addr).is_some() {
            add("a", &addr);
        }
    }
    for name in link.hosts.iter().filter(|h| host(h)) {
        add("h", name);
    }
    for addr in link.lan_tcp.iter().map(ToString::to_string) {
        if address(&addr).is_some() {
            add("x-lan-tcp", &addr);
        }
    }
    if let Some(token) = &link.token {
        text += &format!("#{}", token.expose());
    }
    text
}

/// The link for a QR code, at most [`QR_BYTES`] long, secret included: one
/// relay and the best one or two addresses or names. `None` if not even one
/// of each fits: show [`expose`] as text, or save it to a file.
#[must_use]
pub fn qr(link: &Link) -> Option<String> {
    // Only hints that get into the text count.
    let full = parse(&expose(link)).ok()?;
    let mut short = Link {
        relays: Vec::new(),
        addrs: Vec::new(),
        hosts: Vec::new(),
        lan_tcp: Vec::new(),
        ..full.clone()
    };
    let mut direct = best_first(&full).into_iter();
    let mut add = |mut hints: &mut dyn Iterator<Item = Hint>| {
        Iterator::any(&mut hints, |hint| {
            let mut longer = short.clone();
            match hint {
                Hint::Relay(relay) => longer.relays.push(relay),
                Hint::Addr(addr) => longer.addrs.push(addr),
                Hint::Host(host) => longer.hosts.push(host),
            }
            let fits = expose(&longer).len() <= QR_BYTES;
            if fits {
                short = longer;
            }
            fits
        })
    };
    let reachable = add(&mut direct) || full.addrs.is_empty() && full.hosts.is_empty();
    let relayed = add(&mut full.relays.iter().cloned().map(Hint::Relay)) || full.relays.is_empty();
    add(&mut direct);
    (reachable && relayed).then(|| expose(&short))
}

enum Hint {
    Relay(String),
    Addr(SocketAddr),
    Host(String),
}

/// The best way from outside and the best on the same network come first.
fn best_first(link: &Link) -> Vec<Hint> {
    let hosts = link.hosts.iter().map(|h| (0, Hint::Host(h.clone())));
    let addrs = link.addrs.iter().map(|a| (rank(*a), Hint::Addr(*a)));
    let mut seen = [0; 4];
    let mut all: Vec<_> = hosts
        .chain(addrs)
        .map(|(rank, hint)| {
            seen[rank] += 1;
            // Public and private ones take turns.
            let turn = if rank < 2 {
                (0, seen[rank], rank)
            } else {
                (rank, 0, 0)
            };
            (turn, hint)
        })
        .collect();
    all.sort_by_key(|(turn, _)| *turn);
    all.into_iter().map(|(_, hint)| hint).collect()
}

/// 0: public. 1: private. 2: private, but often of a container or a VPN.
/// 3: of no use on another device.
fn rank(addr: SocketAddr) -> usize {
    match addr.ip().to_canonical() {
        IpAddr::V4(ip) => match ip.octets() {
            _ if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() => 3,
            [172, ..] if ip.is_private() => 2,
            [100, 64..=127, ..] => 2,
            _ => usize::from(ip.is_private()),
        },
        IpAddr::V6(ip) if ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified() => {
            3
        }
        IpAddr::V6(ip) => usize::from(ip.is_unique_local()),
    }
}

/// `link` with only the hints the policy allows. It has to come before a name
/// is looked up and before dialling (§5.1). A transport that cannot enforce
/// the policy must still refuse it, even when hints remain.
#[must_use]
pub fn allowed(link: &Link, routes: Permissions) -> Link {
    allowed_by(link, routes, &Ours::default())
}

/// [`allowed`], for a peer that may have a list of private services.
pub(crate) fn allowed_by(link: &Link, routes: Permissions, ours: &Ours) -> Link {
    let mut link = link.clone();
    let on = |addr| routes.control_on(ours.kind(&addr));
    link.relays.retain(|relay| {
        let url = relay.parse::<RelayUrl>();
        url.is_ok_and(|url| on(TransportAddr::Relay(url)))
    });
    // Loopback is local on every host (§9.1), even where interfaces cannot
    // be enumerated. This filters hints only, never live transport paths.
    if routes.direct_paths == Direct::Lan {
        link.addrs
            .retain(|addr| addr.ip().is_loopback() || on(TransportAddr::Ip(*addr)));
    }
    // The system's DNS is on nobody's list of private lookup services.
    let names = match routes.public_lookup {
        Services::All => true,
        Services::Private => ours.dns,
        Services::None => false,
    };
    if !names {
        link.hosts.clear();
    }
    link
}

fn relay(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
        && path.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn address(value: &str) -> Option<SocketAddr> {
    let (ip, number) = value.rsplit_once(':')?;
    // A zone names an interface of one device.
    let fine = port(number) && !ip.contains('%');
    fine.then(|| value.parse().ok())?
}

pub(super) fn host(value: &str) -> bool {
    let Some((name, number)) = value.rsplit_once(':') else {
        return false;
    };
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    // A last label that starts with a digit may be a number, so an address.
    let last = name.rsplit('.').next().unwrap_or("");
    port(number)
        && name.len() <= 253
        && name.split('.').all(label)
        && last.starts_with(|c: char| c.is_ascii_alphabetic())
}

/// 1 to 65535, as a number is written.
pub(crate) fn port(text: &str) -> bool {
    let plain = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    plain && text.parse::<u16>().is_ok()
}
