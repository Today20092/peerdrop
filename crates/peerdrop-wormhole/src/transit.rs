//! Classic transit: each side listens and offers direct TCP hints, both try
//! every hint and the relay, and the sender picks the first connection that
//! completes the handshake. Bytes then travel as encrypted records. Written
//! from `transit.md`, checked against the Python reference's `transit.py`
//! (both MIT).

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use crypto_secretbox::aead::{AeadInPlace, KeyInit};
use crypto_secretbox::{Key, Nonce, Tag, XSalsa20Poly1305};
use data_encoding::HEXLOWER;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{AbortHandle, JoinSet};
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
/// How long a sender lets a connection that came in speak first. Some apps'
/// receivers (wormhole-william) dial and then wait for the sender to speak.
const SPEAK_AFTER: Duration = Duration::from_secs(1);
/// A record's nonce and Poly1305 tag, before its ciphertext.
const NONCE: usize = 24;
const TAG: usize = 16;
/// The biggest record this side reads; the spec's suggested default.
const MAX_RECORD: usize = 64 << 20;
/// The same for the receiver's acknowledgement, a line of JSON.
const MAX_ACK: usize = 4 << 10;
/// The wait after a failed accept: one connection's error, or no room for more.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);
/// How long one record (or the receiver's ack) may take to cross before the
/// other side counts as gone.
const IDLE: Duration = Duration::from_secs(120);
/// The most of the other side's direct and relay hints this side dials: a
/// legitimate peer sends one or two of each, and every hint is a connection.
const MAX_DIRECT: usize = 8;
const MAX_RELAYS: usize = 4;
/// The most incoming connections the listener handshakes with at once.
const MAX_ACCEPTING: usize = 8;
/// The most addresses dialled for one hint's name, and for all the direct
/// hints together; the relays the other side names share as many again.
const MAX_PER_NAME: usize = 4;
const MAX_ADDRESSES: usize = 16;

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
            // Dialling a relay of theirs would show it this device's address.
            Transit::RelayOnly(_) => self = Self::default(),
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
/// one of this device's own (#483): a name can point at loopback. `left` is
/// how many addresses may still be dialled.
async fn dial_direct(host: &str, port: u16, left: &Semaphore) -> std::io::Result<TcpStream> {
    let found = tokio::net::lookup_host((host, port)).await?;
    TcpStream::connect(&dialable(found, left)[..]).await
}

/// The addresses of one name that get dialled: at most [`MAX_PER_NAME`], and
/// no more than `left`.
fn dialable(found: impl Iterator<Item = SocketAddr>, left: &Semaphore) -> Vec<SocketAddr> {
    found
        .filter(|a| !is_self_ip(a.ip()))
        .take(MAX_PER_NAME)
        .take_while(|_| left.try_acquire().map(|one| one.forget()).is_ok())
        .collect()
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
            // The connections still handshaking, oldest first.
            let mut waiting = VecDeque::new();
            // Ends with `tries`, after CONNECT_WAIT at the latest.
            loop {
                let Ok((stream, from)) = listener.accept().await else {
                    tokio::time::sleep(ACCEPT_PAUSE).await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                while accepting.try_join_next().is_some() {}
                waiting.retain(|(task, _): &(AbortHandle, Arc<AtomicBool>)| !task.is_finished());
                // Full: the oldest that has not shown it knows the code goes.
                if waiting.len() >= MAX_ACCEPTING {
                    let unknown =
                        |(_, known): &(_, Arc<AtomicBool>)| !known.load(Ordering::Relaxed);
                    let at = waiting.iter().position(unknown).unwrap_or(0);
                    if let Some((task, _)) = waiting.remove(at) {
                        task.abort();
                    }
                }
                let known = Arc::new(AtomicBool::new(false));
                let (keys, tx, shown) = (keys.clone(), tx.clone(), known.clone());
                let task = accepting.spawn(async move {
                    if let Ok(stream) = handshake(stream, &keys, Some(&shown)).await {
                        let _ = tx.send((stream, ActivePath::Direct(from))).await;
                    }
                });
                waiting.push_back((task, known));
            }
        });
    }
    let left = Arc::new(Semaphore::new(MAX_ADDRESSES));
    for (host, port) in theirs.direct.clone() {
        let (keys, tx, left) = (keys.clone(), tx.clone(), left.clone());
        tries.spawn(async move {
            let Ok(stream) = dial_direct(&host, port, &left).await else {
                return;
            };
            let _ = stream.set_nodelay(true);
            let Ok(peer) = stream.peer_addr() else {
                return;
            };
            let route = ActivePath::Direct(peer);
            if let Ok(stream) = handshake(stream, &keys, None).await {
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
    let left = Arc::new(Semaphore::new(MAX_ADDRESSES));
    for ((host, port), ours) in relays {
        let (keys, tx, left) = (keys.clone(), tx.clone(), left.clone());
        tries.spawn(async move {
            tokio::time::sleep(delay).await;
            let dialled = if ours {
                TcpStream::connect((host.as_str(), port)).await
            } else {
                dial_direct(&host, port, &left).await
            };
            let Ok(mut stream) = dialled else {
                return;
            };
            let _ = stream.set_nodelay(true);
            if stream.write_all(&keys.relay_handshake()).await.is_err()
                || !expect(&mut stream, &mut Vec::new(), b"ok\n").await
            {
                return;
            }
            if let Ok(stream) = handshake(stream, &keys, None).await {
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
/// the sender's chosen connection gets one. A connection that came in should
/// show theirs before it gets ours, and then `known` is set; a sender stops
/// insisting after [`SPEAK_AFTER`]. One this side dialled sends first, so that
/// both don't wait.
async fn handshake(
    mut stream: TcpStream,
    keys: &Keys,
    known: Option<&AtomicBool>,
) -> std::result::Result<TcpStream, ()> {
    let (theirs, go): (_, &[u8]) = match keys.role {
        Role::Sender => (Role::Receiver, b""),
        Role::Receiver => (Role::Sender, b"go\n"),
    };
    let theirs = keys.handshake(theirs);
    let mut got = Vec::new();
    if let Some(known) = known {
        let first = expect(&mut stream, &mut got, &theirs);
        let shown = match keys.role {
            Role::Sender => timeout(SPEAK_AFTER, first).await.ok(),
            Role::Receiver => Some(first.await),
        };
        match shown {
            Some(true) => known.store(true, Ordering::Relaxed),
            Some(false) => return Err(()),
            None => {}
        }
    }
    stream
        .write_all(&keys.handshake(keys.role))
        .await
        .map_err(drop)?;
    if expect(&mut stream, &mut got, &[&theirs, go].concat()).await {
        Ok(stream)
    } else {
        Err(())
    }
}

/// Whether `got` and the next bytes on `stream` are exactly `expected`. What
/// came stays in `got`, so this can be stopped and called again. Compared only
/// once all of it came: an earlier no would tell how much was right.
async fn expect(stream: &mut TcpStream, got: &mut Vec<u8>, expected: &[u8]) -> bool {
    let all = async {
        while got.len() < expected.len() {
            let left = (expected.len() - got.len()) as u64;
            if !matches!((&mut *stream).take(left).read_buf(got).await, Ok(1..)) {
                return false;
            }
        }
        got == expected
    };
    timeout(CONNECT_WAIT, all).await.unwrap_or(false)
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
        timeout(IDLE, self.read_now(MAX_RECORD))
            .await
            .map_err(|_| stalled())?
    }

    pub(crate) async fn read_ack(&mut self, wait: Duration) -> Result<Bytes> {
        timeout(wait, self.read_now(MAX_ACK))
            .await
            .map_err(|_| stalled())?
    }

    /// The next record, of at most `most` bytes.
    async fn read_now(&mut self, most: usize) -> Result<Bytes> {
        let gone = |_| Error::Connection("the other side hung up");
        let mut len = [0; 4];
        self.stream.read_exact(&mut len).await.map_err(gone)?;
        let len = u32::from_be_bytes(len) as usize;
        if !(NONCE + TAG..=most).contains(&len) {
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

    /// A listening side and where it listens.
    async fn on_loopback() -> (Listener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ours = Listener {
            listener: Some(listener),
            hints: Hints::default(),
        };
        (ours, addr)
    }

    fn keys(role: Role) -> Keys {
        Keys {
            transit: [0; 32],
            role,
            side: String::new(),
        }
    }

    /// A full listener drops its oldest unfinished connection for a new one,
    /// and greets none before it showed it knows the code.
    #[tokio::test]
    async fn a_full_listener_still_takes_the_other_side() {
        let (ours, addr) = on_loopback().await;
        let waiting = tokio::spawn(async move {
            let none = Hints::default();
            connect([0; 32], Role::Receiver, ours, &none, &Transit::DirectOnly)
                .await
                .is_ok()
        });
        let mut silent = Vec::new();
        for _ in 0..MAX_ACCEPTING {
            silent.push(TcpStream::connect(addr).await.unwrap());
        }
        let quiet = timeout(Duration::from_millis(300), silent[0].read(&mut [0])).await;
        assert!(
            quiet.is_err(),
            "a silent connection got an answer: {quiet:?}"
        );
        let mut real = TcpStream::connect(addr).await.unwrap();
        let dropped = timeout(Duration::from_secs(2), silent[0].read(&mut [0])).await;
        assert!(matches!(dropped, Ok(Ok(0) | Err(_))), "{dropped:?}");
        let hello = keys(Role::Sender).handshake(Role::Sender);
        real.write_all(&hello).await.unwrap();
        real.write_all(b"go\n").await.unwrap();
        assert!(waiting.await.unwrap(), "the other side was kept out");
    }

    /// A connection that is gone before it is accepted keeps nobody else out.
    #[tokio::test]
    async fn a_connection_reset_early_does_not_stop_the_listener() {
        let (ours, addr) = on_loopback().await;
        let gone = TcpStream::connect(addr).await.unwrap();
        gone.set_zero_linger().unwrap();
        drop(gone);
        let waiting = tokio::spawn(async move {
            let (none, mode) = (Hints::default(), Transit::DirectOnly);
            connect([0; 32], Role::Receiver, ours, &none, &mode)
                .await
                .is_ok()
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut real = TcpStream::connect(addr).await.unwrap();
        let hello = keys(Role::Sender).handshake(Role::Sender);
        real.write_all(&hello).await.unwrap();
        real.write_all(b"go\n").await.unwrap();
        assert!(waiting.await.unwrap(), "the other side was kept out");
    }

    /// A receiver that waits for the sender's half first still connects, even
    /// if part of its own half came early.
    #[tokio::test]
    async fn a_receiver_that_reads_first_connects() {
        for early in [0, 10] {
            let (ours, addr) = on_loopback().await;
            let sending = tokio::spawn(async move {
                connect(
                    [0; 32],
                    Role::Sender,
                    ours,
                    &Hints::default(),
                    &Transit::DirectOnly,
                )
                .await
                .is_ok()
            });
            let mut dialled = TcpStream::connect(addr).await.unwrap();
            let hello = keys(Role::Receiver).handshake(Role::Receiver);
            dialled.write_all(&hello[..early]).await.unwrap();
            let mut got = vec![0; keys(Role::Sender).handshake(Role::Sender).len()];
            dialled.read_exact(&mut got).await.unwrap();
            dialled.write_all(&hello[early..]).await.unwrap();
            assert!(sending.await.unwrap(), "both waited for each other");
        }
    }

    /// Someone who does not know the code cannot make either side pick them
    /// by at once passing on what the other side's listener says.
    #[tokio::test]
    async fn a_listener_says_nothing_to_carry_across() {
        for role in [Role::Sender, Role::Receiver] {
            let (ours, addr) = on_loopback().await;
            let waiting = tokio::spawn(async move {
                let none = Hints::default();
                let _ = connect([0; 32], role, ours, &none, &Transit::DirectOnly).await;
            });
            let mut stranger = TcpStream::connect(addr).await.unwrap();
            let said = timeout(Duration::from_millis(300), stranger.read(&mut [0; 64])).await;
            assert!(said.is_err(), "{said:?}");
            waiting.abort();
        }
    }

    /// `RelayOnly` uses no address the other side names.
    #[test]
    fn relay_only_takes_no_hint_of_theirs() {
        let named = Hints {
            direct: vec![("192.168.1.5".to_owned(), 1)],
            relays: vec![("relay.example".to_owned(), 2)],
        };
        let only = Transit::RelayOnly("ours.example:1".to_owned());
        assert_eq!(named.allowed(&only), Hints::default());
    }

    #[test]
    fn a_name_and_all_names_get_only_so_many_dials() {
        let many = || (1..=100).map(|port| SocketAddr::from(([192, 168, 1, 5], port)));
        let left = Semaphore::new(MAX_ADDRESSES);
        let dials: Vec<_> = (0..MAX_DIRECT)
            .map(|_| dialable(many(), &left).len())
            .collect();
        assert_eq!(dials, [4, 4, 4, 4, 0, 0, 0, 0]);
    }

    /// Other spellings of this device are caught once resolved.
    #[tokio::test]
    async fn no_spelling_of_loopback_is_dialled() {
        let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = service.local_addr().unwrap().port();
        for host in ["127.1", "2130706433", "localhost.", "::ffff:7f00:1"] {
            let left = Semaphore::new(MAX_ADDRESSES);
            let dialled = timeout(Duration::from_millis(500), dial_direct(host, port, &left)).await;
            assert!(!matches!(dialled, Ok(Ok(_))), "{host}");
        }
    }
}
