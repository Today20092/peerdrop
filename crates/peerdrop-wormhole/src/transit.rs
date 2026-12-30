//! Classic transit: each side listens and offers direct TCP hints, both try
//! every hint and the relay, and the sender picks the first connection that
//! completes the handshake. Bytes then travel as encrypted records. Written
//! from `transit.md`, checked against the Python reference's `transit.py`
//! (both MIT).

use std::net::IpAddr;
use std::time::Duration;

use bytes::Bytes;
use crypto_secretbox::aead::{AeadInPlace, KeyInit};
use crypto_secretbox::{Key, Nonce, Tag, XSalsa20Poly1305};
use data_encoding::HEXLOWER;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio::time::timeout;

use peerdrop::ActivePath;

use crate::{Error, Transit, derive_key, random_bytes};

type Result<T> = std::result::Result<T, Error>;

/// How long both sides try to find a connection before giving up.
const CONNECT_WAIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });
/// Direct hints get a head start before the relay is tried: on a LAN they
/// connect within milliseconds, and dialing the public relay for every LAN
/// send would load it for nothing.
const RELAY_DELAY: Duration = Duration::from_millis(300);
/// A record's nonce and Poly1305 tag, before its ciphertext.
const NONCE: usize = 24;
const TAG: usize = 16;
/// The biggest record this side reads; the spec's suggested default.
const MAX_RECORD: usize = 64 << 20;
/// How long one record (or the receiver's ack) may take to cross before the
/// other side counts as gone.
const IDLE: Duration = Duration::from_secs(120);
/// The most of the other side's direct and relay hints this side dials: a
/// legitimate peer sends one or two of each, and every hint is a connection.
const MAX_DIRECT: usize = 8;
const MAX_RELAYS: usize = 4;
/// The most incoming connections the listener handshakes with at once.
const MAX_ACCEPTING: usize = 8;

/// Which end of the transfer this side is: the protocol isn't symmetric.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Sender,
    Receiver,
}

/// Where to reach one side: its direct addresses and the relays it uses.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Hints {
    pub direct: Vec<(String, u16)>,
    pub relays: Vec<(String, u16)>,
}

impl Hints {
    /// The `transit` message body for these hints. It names a relay only if
    /// this side has one.
    pub(crate) fn to_json(&self, mode: &Transit) -> Value {
        let tcp = |(host, port): &(String, u16)| json!({ "type": "direct-tcp-v1", "priority": 0.0, "hostname": host, "port": port });
        let mut hints: Vec<Value> = self.direct.iter().map(tcp).collect();
        if !self.relays.is_empty() {
            let relays: Vec<Value> = self.relays.iter().map(tcp).collect();
            hints.push(json!({ "type": "relay-v1", "hints": relays }));
        }
        let abilities: &[&str] = match mode {
            Transit::DirectOnly => &["direct-tcp-v1"],
            Transit::DirectOrRelay(_) => &["direct-tcp-v1", "relay-v1"],
            Transit::RelayOnly(_) => &["relay-v1"],
        };
        let abilities: Vec<Value> = abilities.iter().map(|a| json!({ "type": a })).collect();
        json!({ "abilities-v1": abilities, "hints-v1": hints })
    }

    /// Drops what `mode` does not let this side use.
    fn allowed(mut self, mode: &Transit) -> Self {
        match mode {
            Transit::DirectOnly => self.relays.clear(),
            Transit::RelayOnly(_) => self.direct.clear(),
            Transit::DirectOrRelay(_) => {}
        }
        self
    }

    /// Reads the other side's `transit` message; hint types we can't use, and
    /// hints pointing at this device itself, are skipped, and only the first
    /// [`MAX_DIRECT`] and [`MAX_RELAYS`] are kept.
    pub(crate) fn from_json(transit: &Value) -> Self {
        let tcp = |hint: &Value| {
            let host = hint["hostname"].as_str()?;
            let port = u16::try_from(hint["port"].as_u64()?).ok()?;
            (hint["type"] == "direct-tcp-v1" && !is_self(host)).then(|| (host.to_owned(), port))
        };
        let mut hints = Self::default();
        for hint in transit["hints-v1"].as_array().into_iter().flatten() {
            if hint["type"] == "relay-v1" {
                let relays = hint["hints"].as_array().into_iter().flatten();
                hints.relays.extend(relays.filter_map(tcp));
            } else if let Some(direct) = tcp(hint) {
                hints.direct.push(direct);
            }
            if hints.direct.len() >= MAX_DIRECT && hints.relays.len() >= MAX_RELAYS {
                break;
            }
        }
        hints.direct.truncate(MAX_DIRECT);
        hints.relays.truncate(MAX_RELAYS);
        hints
    }
}

/// Whether a peer's hint names this device (loopback) or no address at all:
/// dialing it would only reach local services, never the peer. A host name
/// is checked again once resolved, by [`dial_direct`].
fn is_self(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => is_self_ip(ip),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

fn is_self_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

/// Dials a peer's direct hint at the addresses its name resolves to, never
/// one of this device's own (#483): a name can point at loopback.
async fn dial_direct(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let addrs: Vec<_> = tokio::net::lookup_host((host, port))
        .await?
        .filter(|a| !is_self_ip(a.ip()))
        .collect();
    TcpStream::connect(&addrs[..]).await
}

/// This side's listener, opened before its hints are sent.
pub(crate) struct Listener {
    listener: Option<TcpListener>,
    pub hints: Hints,
}

/// A relay's `host:port`.
pub(crate) fn relay_address(relay: &str) -> Result<(String, u16)> {
    let parsed = relay.rsplit_once(':').and_then(|(host, port)| {
        let host = host.trim_matches(['[', ']']);
        let port = port.parse().ok()?;
        (!host.is_empty()).then(|| (host.to_owned(), port))
    });
    parsed.ok_or(Error::Invalid("a transit relay is `host:port`"))
}

/// Listens for direct connections, if `mode` allows any, and lists the ways to
/// reach this side: `interfaces` (the app's addresses), the address of the
/// default route, and the relay.
pub(crate) async fn listen(mode: &Transit, interfaces: &[IpAddr]) -> Result<Listener> {
    let mut hints = Hints::default();
    if let Transit::DirectOrRelay(relay) | Transit::RelayOnly(relay) = mode {
        hints.relays.push(relay_address(relay)?);
    }
    if matches!(mode, Transit::RelayOnly(_)) {
        return Ok(Listener {
            listener: None,
            hints,
        });
    }
    let listener = TcpListener::bind("0.0.0.0:0").await.ok();
    if let Some(port) = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
    {
        let mut ips: Vec<IpAddr> = lan_address().into_iter().collect();
        // The listener is IPv4 only, and the other side dials at most MAX_DIRECT.
        for ip in interfaces.iter().map(|ip| ip.to_canonical()) {
            if ip.is_ipv4() && !is_self_ip(ip) && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        ips.truncate(MAX_DIRECT);
        hints
            .direct
            .extend(ips.iter().map(|ip| (ip.to_string(), port)));
    }
    Ok(Listener { listener, hints })
}

/// The address this device uses to reach the internet: connecting a UDP
/// socket picks it without sending anything.
fn lan_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// The keys one transit connection uses, derived from the transit key.
#[derive(Clone)]
struct Keys {
    transit: [u8; 32],
    role: Role,
    /// The relay handshake's random per-session side.
    side: String,
}

impl Keys {
    fn handshake(&self, of: Role) -> Vec<u8> {
        let (name, purpose): (&str, &[u8]) = match of {
            Role::Sender => ("sender", b"transit_sender"),
            Role::Receiver => ("receiver", b"transit_receiver"),
        };
        let id = HEXLOWER.encode(&derive_key(&self.transit, purpose));
        format!("transit {name} {id} ready\n\n").into_bytes()
    }

    fn relay_handshake(&self) -> Vec<u8> {
        let token = HEXLOWER.encode(&derive_key(&self.transit, b"transit_relay_token"));
        format!("please relay {token} for side {}\n", self.side).into_bytes()
    }
}

/// Connects to the other side over the first path that works: direct
/// connections either way, then the relays. `listener` is this side's (its
/// hints are already sent), `theirs` the other side's hints.
pub(crate) async fn connect(
    transit_key: [u8; 32],
    role: Role,
    listener: Listener,
    theirs: &Hints,
    mode: &Transit,
) -> Result<(Pipe, ActivePath)> {
    let theirs = theirs.clone().allowed(mode);
    let keys = Keys {
        transit: transit_key,
        role,
        side: HEXLOWER.encode(&random_bytes::<8>()),
    };
    let (tx, mut rx) = mpsc::channel::<(TcpStream, ActivePath)>(8);
    let mut tries = JoinSet::new();
    if let Some(listener) = listener.listener {
        let (keys, tx) = (keys.clone(), tx.clone());
        tries.spawn(async move {
            let mut accepting = JoinSet::new();
            let room = std::sync::Arc::new(Semaphore::new(MAX_ACCEPTING));
            // Waiting for room first leaves extra connections in the backlog.
            while let Ok(permit) = room.clone().acquire_owned().await
                && let Ok((stream, from)) = listener.accept().await
            {
                let _ = stream.set_nodelay(true);
                while accepting.try_join_next().is_some() {}
                let (keys, tx) = (keys.clone(), tx.clone());
                accepting.spawn(async move {
                    let _permit = permit;
                    if let Ok(stream) = handshake(stream, &keys).await {
                        let _ = tx.send((stream, ActivePath::Direct(from))).await;
                    }
                });
            }
        });
    }
    for (host, port) in theirs.direct.clone() {
        let (keys, tx) = (keys.clone(), tx.clone());
        tries.spawn(async move {
            let Ok(stream) = dial_direct(&host, port).await else {
                return;
            };
            let _ = stream.set_nodelay(true);
            let Ok(peer) = stream.peer_addr() else {
                return;
            };
            let route = ActivePath::Direct(peer);
            if let Ok(stream) = handshake(stream, &keys).await {
                let _ = tx.send((stream, route)).await;
            }
        });
    }
    // A relay the other side names may not point at this device either.
    let mut relays: Vec<_> = theirs.relays.iter().map(|r| (r.clone(), false)).collect();
    for relay in listener.hints.relays {
        relays.retain(|(named, _)| *named != relay);
        relays.push((relay, true));
    }
    let delay = if theirs.direct.is_empty() {
        Duration::ZERO
    } else {
        RELAY_DELAY
    };
    for ((host, port), ours) in relays {
        let (keys, tx) = (keys.clone(), tx.clone());
        tries.spawn(async move {
            tokio::time::sleep(delay).await;
            let dialled = if ours {
                TcpStream::connect((host.as_str(), port)).await
            } else {
                dial_direct(&host, port).await
            };
            let Ok(mut stream) = dialled else {
                return;
            };
            let _ = stream.set_nodelay(true);
            if stream.write_all(&keys.relay_handshake()).await.is_err()
                || !expect(&mut stream, b"ok\n").await
            {
                return;
            }
            if let Ok(stream) = handshake(stream, &keys).await {
                let route = ActivePath::Relay(format!("{host}:{port}"));
                let _ = tx.send((stream, route)).await;
            }
        });
    }
    drop(tx);
    let (mut stream, route) = timeout(CONNECT_WAIT, rx.recv())
        .await
        .ok()
        .flatten()
        .ok_or(Error::Connection("no way to the other side worked"))?;
    // Dropping the other tries hangs up their connections.
    drop(tries);
    if role == Role::Sender {
        stream
            .write_all(b"go\n")
            .await
            .map_err(|_| Error::Connection("the other side hung up"))?;
    }
    let (send, read): (&[u8], &[u8]) = match role {
        Role::Sender => (b"transit_record_sender_key", b"transit_record_receiver_key"),
        Role::Receiver => (b"transit_record_receiver_key", b"transit_record_sender_key"),
    };
    let cipher =
        |purpose| XSalsa20Poly1305::new(Key::from_slice(&derive_key(&transit_key, purpose)));
    let pipe = Pipe {
        stream,
        send_cipher: cipher(send),
        read_cipher: cipher(read),
        out: Vec::new(),
        sent: 0,
        read: 0,
    };
    Ok((pipe, route))
}

/// Swaps handshakes on one connection. The receiver also waits for `go`: only
/// the sender's chosen connection gets one.
async fn handshake(mut stream: TcpStream, keys: &Keys) -> std::result::Result<TcpStream, ()> {
    let theirs = match keys.role {
        Role::Sender => Role::Receiver,
        Role::Receiver => Role::Sender,
    };
    stream
        .write_all(&keys.handshake(keys.role))
        .await
        .map_err(drop)?;
    let mut expected = keys.handshake(theirs);
    if keys.role == Role::Receiver {
        expected.extend_from_slice(b"go\n");
    }
    if expect(&mut stream, &expected).await {
        Ok(stream)
    } else {
        Err(())
    }
}

/// Whether the next bytes on `stream` are exactly `expected`.
async fn expect(stream: &mut TcpStream, expected: &[u8]) -> bool {
    let mut got = vec![0; expected.len()];
    matches!(
        timeout(CONNECT_WAIT, stream.read_exact(&mut got)).await,
        Ok(Ok(_))
    ) && got == expected
}

/// The chosen connection, carrying encrypted records each way.
pub(crate) struct Pipe {
    stream: TcpStream,
    send_cipher: XSalsa20Poly1305,
    read_cipher: XSalsa20Poly1305,
    /// The next record going out, reused: length, nonce, tag, ciphertext.
    out: Vec<u8>,
    sent: u64,
    read: u64,
}

/// Records count up from zero as a 24-byte big-endian nonce, as the Python
/// reference does (`transit.md` says little endian, but nobody does that).
fn nonce(n: u64) -> [u8; 24] {
    let mut nonce = [0; 24];
    nonce[16..].copy_from_slice(&n.to_be_bytes());
    nonce
}

impl Pipe {
    pub(crate) async fn send(&mut self, plain: &[u8]) -> Result<()> {
        let nonce = nonce(self.sent);
        self.sent += 1;
        let len = u32::try_from(NONCE + TAG + plain.len())
            .map_err(|_| Error::Invalid("a record is too big"))?;
        self.out.clear();
        self.out.extend_from_slice(&len.to_be_bytes());
        self.out.extend_from_slice(&nonce);
        self.out.extend_from_slice(&[0; TAG]);
        self.out.extend_from_slice(plain);
        let (head, body) = self.out.split_at_mut(4 + NONCE + TAG);
        let tag = self
            .send_cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), b"", body)
            .expect("secretbox encrypts any length");
        head[4 + NONCE..].copy_from_slice(&tag);
        // One write: the length alone would go out as its own tiny packet.
        match timeout(IDLE, self.stream.write_all(&self.out)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(Error::Connection("the other side hung up")),
            Err(_) => Err(stalled()),
        }
    }

    pub(crate) async fn read(&mut self) -> Result<Bytes> {
        self.read_within(IDLE).await
    }

    pub(crate) async fn read_within(&mut self, wait: Duration) -> Result<Bytes> {
        timeout(wait, self.read_now())
            .await
            .map_err(|_| stalled())?
    }

    async fn read_now(&mut self) -> Result<Bytes> {
        let gone = |_| Error::Connection("the other side hung up");
        let mut len = [0; 4];
        self.stream.read_exact(&mut len).await.map_err(gone)?;
        let len = u32::from_be_bytes(len) as usize;
        if !(NONCE + TAG..=MAX_RECORD).contains(&len) {
            return Err(Error::Protocol("a bad record"));
        }
        let mut record = vec![0; len];
        self.stream.read_exact(&mut record).await.map_err(gone)?;
        let n = nonce(self.read);
        if record[..NONCE] != n {
            return Err(Error::Protocol("a record out of order"));
        }
        self.read += 1;
        let (head, body) = record.split_at_mut(NONCE + TAG);
        let tag = Tag::clone_from_slice(&head[NONCE..]);
        self.read_cipher
            .decrypt_in_place_detached(Nonce::from_slice(&n), b"", body, &tag)
            .map_err(|_| Error::Protocol("a record did not decrypt"))?;
        // The plaintext, in place: no second buffer.
        Ok(Bytes::from(record).slice(NONCE + TAG..))
    }

    pub(crate) async fn shutdown(&mut self) {
        let _ = self.stream.shutdown().await;
    }
}

fn stalled() -> Error {
    Error::TimedOut("the other side")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer can't make this side dial thousands of hints, or itself.
    #[test]
    fn hints_are_capped_and_never_point_here() {
        let tcp = |host: &str, port: u16| json!({ "type": "direct-tcp-v1", "hostname": host, "port": port });
        let mut list: Vec<Value> = [
            "127.0.0.1",
            "0.0.0.0",
            "::1",
            "[::1]",
            "::",
            "::ffff:127.0.0.1",
            "LocalHost",
        ]
        .into_iter()
        .map(|h| tcp(h, 80))
        .collect();
        list.extend((1..=15_000).map(|port| tcp("192.168.1.5", port)));
        let relays: Vec<Value> = (1..=100).map(|port| tcp("relay.example", port)).collect();
        list.push(json!({ "type": "relay-v1", "hints": [tcp("127.0.0.2", 1)] }));
        list.push(json!({ "type": "relay-v1", "hints": relays }));
        let hints = Hints::from_json(&json!({ "hints-v1": list }));
        let ports = |v: &[(String, u16)]| v.iter().map(|(_, p)| *p).collect::<Vec<_>>();
        assert_eq!(ports(&hints.direct), (1..=8).collect::<Vec<_>>());
        assert!(hints.direct.iter().all(|(h, _)| h == "192.168.1.5"));
        assert_eq!(ports(&hints.relays), (1..=4).collect::<Vec<_>>());
        assert!(hints.relays.iter().all(|(h, _)| h == "relay.example"));
    }

    /// The listener handshakes with at most `MAX_ACCEPTING` connections at
    /// once; the next waits until one of them goes.
    #[tokio::test]
    async fn the_listener_limits_connections_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ours = Listener {
            listener: Some(listener),
            hints: Hints::default(),
        };
        let waiting = tokio::spawn(async move {
            let none = Hints::default();
            connect([0; 32], Role::Receiver, ours, &none, &Transit::DirectOnly).await
        });
        let hello = Keys {
            transit: [0; 32],
            role: Role::Receiver,
            side: String::new(),
        }
        .handshake(Role::Receiver);
        let greeted = |mut s: TcpStream, wait: Duration| {
            let len = hello.len();
            async move {
                let mut got = vec![0; len];
                let ok = matches!(timeout(wait, s.read_exact(&mut got)).await, Ok(Ok(_)));
                (s, ok)
            }
        };
        let mut first = Vec::new();
        for _ in 0..MAX_ACCEPTING {
            let (s, ok) = greeted(
                TcpStream::connect(addr).await.unwrap(),
                Duration::from_secs(5),
            )
            .await;
            assert!(ok, "one of the first connections got no handshake");
            first.push(s);
        }
        let extra = TcpStream::connect(addr).await.unwrap();
        let (extra, ok) = greeted(extra, Duration::from_millis(300)).await;
        assert!(!ok, "a connection over the limit was handshaken");
        drop(first.pop());
        let (_extra, ok) = greeted(extra, Duration::from_secs(5)).await;
        assert!(ok, "a freed slot wasn't reused");
        waiting.abort();
    }
}
