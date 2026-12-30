//! Multicast announcements on 224.0.0.167:53317. A device that hears one
//! answers with `POST /register`.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

use crate::wire::{Info, is_local};
use crate::{Host, LocalSend, PORT, Peer};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const ANNOUNCE_EVERY: Duration = Duration::from_secs(30);
/// The whole `/register` answer to one announcement, connection included.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// Answers at once. A device left out is answered at its next announcement.
const LOOKUPS: usize = 8;
/// Anyone can multicast anything. Within this time a device is listed `REPEATS`
/// times at most (LocalSend repeats an announcement in case the answer to one
/// fails), one address `PER_ADDRESS` times, and `HEARD` in all.
const QUIET: Duration = Duration::from_secs(5);
const REPEATS: usize = 3;
const PER_ADDRESS: usize = 4 * REPEATS;
const HEARD: usize = 256;

/// The answers that run, one per device and address. Dropping it ends them.
#[derive(Default)]
struct Lookups {
    tasks: JoinSet<Peer>,
    asking: HashSet<String>,
}

/// Who was listed lately.
#[derive(Default)]
pub(crate) struct Heard(Vec<(String, IpAddr, Instant)>);

impl Heard {
    /// Whether a sighting of `peer` is worth passing on now.
    pub(crate) fn news(&mut self, peer: &Peer, now: Instant) -> bool {
        let (key, ip) = (key(peer), peer.addr.ip());
        self.0.retain(|(.., at)| now.duration_since(*at) < QUIET);
        let here = self.0.iter().filter(|(_, from, _)| *from == ip);
        if self.0.len() >= HEARD
            || here.count() >= PER_ADDRESS
            || self.0.iter().filter(|(known, ..)| *known == key).count() >= REPEATS
        {
            return false;
        }
        self.0.push((key, ip, now));
        true
    }
}

/// Runs until dropped.
pub(crate) async fn run(local: LocalSend, host: Arc<dyn Host>) {
    let mut socket = None;
    // The networks that `socket` is on.
    let mut joined = Vec::new();
    let mut lookups = Lookups::default();
    let mut tick = tokio::time::interval(ANNOUNCE_EVERY);
    // A computer that slept announces once, not for every turn it missed.
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let heard_from = async {
            match &socket {
                Some(socket) => UdpSocket::recv_from(socket, &mut buf).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = local.shared.announce_now.notified() => tick.reset_immediately(),
            Some(Ok(peer)) = lookups.tasks.join_next() => {
                lookups.asking.remove(&key(&peer));
            }
            _ = tick.tick() => {
                let mut ours = host.interfaces();
                ours.retain(|ip| !ip.is_loopback() && !ip.is_unspecified());
                ours.sort_unstable();
                // A new socket leaves the networks that the app took off.
                if ours != joined {
                    socket = None;
                    joined.clone_from(&ours);
                }
                if ours.is_empty() {
                    continue;
                }
                // No multicast here: the server still answers who finds it.
                socket = socket.take().or_else(|| multicast().ok());
                let Some(socket) = &socket else { continue };
                for ip in &ours {
                    // Joined already on most ticks, which the error says.
                    let _ = socket.join_multicast_v4(GROUP, *ip);
                }
                let fingerprint = local.shared.identity.fingerprint();
                let mut info = Info::of(&host.profile(), fingerprint, local.port());
                info.announce = Some(true);
                let Ok(message) = serde_json::to_vec(&info) else { continue };
                announce(socket, &ours, &message).await;
            }
            got = heard_from => {
                let Ok((n, from)) = got else {
                    // It may fail again at once.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                heard(&local, &host, &mut lookups, &buf[..n], from.ip().to_canonical());
            }
        }
    }
}

fn key(peer: &Peer) -> String {
    format!("{}@{}", peer.fingerprint, peer.addr)
}

/// Takes a multicast message from `from`: tells the app, and if the device
/// announced itself, introduces this one to it.
fn heard(
    local: &LocalSend,
    host: &Arc<dyn Host>,
    lookups: &mut Lookups,
    message: &[u8],
    from: IpAddr,
) {
    let Ok(info) = serde_json::from_slice::<Info>(message) else {
        return;
    };
    if !is_local(from) || info.is_http() {
        return;
    }
    let announced = info.announce == Some(true);
    // Anyone can multicast: this only claims the fingerprint.
    let Some(seen) = info.seen(from, None) else {
        return;
    };
    if seen.peer.fingerprint == local.shared.identity.fingerprint() {
        return;
    }
    if !local.news(&seen) {
        return;
    }
    let peer = seen.peer.clone();
    host.seen(seen);
    if !announced || lookups.tasks.len() >= LOOKUPS || !lookups.asking.insert(key(&peer)) {
        return;
    }
    let (local, host) = (local.clone(), host.clone());
    lookups.tasks.spawn(async move {
        let me = host.profile();
        let register = local.register(&me, &peer);
        // shortcut: no multicast answer when this fails; the device still finds
        // us at our next announcement.
        if let Ok(Ok(seen)) = tokio::time::timeout(REGISTER_TIMEOUT, register).await {
            host.seen(seen);
        }
        peer
    });
}

/// Shares the port with a LocalSend app on the same computer.
fn multicast() -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// Sends on each of the app's networks, and no other.
async fn announce(socket: &UdpSocket, ours: &[Ipv4Addr], message: &[u8]) {
    let group = SocketAddr::from((GROUP, PORT));
    let sock = socket2::SockRef::from(socket);
    for ip in ours {
        if sock.set_multicast_if_v4(ip).is_ok() {
            let _ = socket.send_to(message, group).await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use n0_future::boxed::BoxFuture;
    use peerdrop::wire::{DeclineReason, DeviceKind};
    use peerdrop::{Accepted, Cancel};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;
    use crate::{Identity, Offer, Profile, ReceiveReport, Seen};

    /// The second value counts the announcements that were due.
    struct Listening(mpsc::UnboundedSender<Seen>, AtomicUsize);

    impl Host for Listening {
        fn profile(&self) -> Profile {
            Profile {
                alias: "Alpha".into(),
                model: None,
                kind: DeviceKind::Desktop,
            }
        }
        fn interfaces(&self) -> Vec<Ipv4Addr> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }
        fn seen(&self, seen: Seen) {
            let _ = self.0.send(seen);
        }
        fn incoming(&self, _: Offer, _: Cancel) -> BoxFuture<Result<Accepted, DeclineReason>> {
            Box::pin(async { Err(DeclineReason::UserDeclined) })
        }
        fn finished(&self, _: String, _: ReceiveReport) {}
    }

    #[test]
    fn sightings_are_bounded_and_the_port_tells_devices_apart() {
        let peer = |n: u16, port: u16| Peer {
            addr: SocketAddr::from(([10, 0, (n >> 8) as u8, n as u8], port)),
            fingerprint: "a".into(),
        };
        let now = Instant::now();
        let mut heard = Heard::default();
        for _ in 0..REPEATS {
            assert!(heard.news(&peer(1, 0), now));
        }
        assert!(!heard.news(&peer(1, 0), now), "heard enough lately");
        for n in REPEATS..PER_ADDRESS {
            assert!(heard.news(&peer(1, n as u16), now));
        }
        assert!(!heard.news(&peer(1, 99), now), "address full");
        for n in 0..HEARD as u16 {
            heard.news(&peer(n + 2, 1), now);
        }
        assert_eq!(heard.0.len(), HEARD);
        assert!(heard.news(&peer(1, 99), now + QUIET));
    }

    #[test]
    fn made_up_devices_do_not_crowd_out_a_proven_one() {
        let local = LocalSend::new(Identity::generate().unwrap());
        let seen = |n: u16, proven| Seen {
            peer: Peer {
                addr: SocketAddr::from(([10, 0, (n >> 8) as u8, n as u8], 1)),
                fingerprint: "a".into(),
            },
            info: Profile {
                alias: "Alpha".into(),
                model: None,
                kind: DeviceKind::Phone,
            },
            proven,
        };
        for n in 0..HEARD as u16 {
            assert!(local.news(&seen(n, false)));
        }
        let another = HEARD as u16;
        assert!(!local.news(&seen(another, false)));
        assert!(local.news(&seen(another, true)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_that_slept_announces_once_and_not_for_every_missed_turn() {
        let local = LocalSend::new(Identity::generate().unwrap());
        let host = Arc::new(Listening(mpsc::unbounded_channel().0, AtomicUsize::new(0)));
        let running = tokio::spawn(run(local, host.clone()));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(host.1.load(Ordering::SeqCst), 1);
        tokio::time::advance(ANNOUNCE_EVERY * 100).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(host.1.load(Ordering::SeqCst), 2);
        running.abort();
    }

    /// An announcement is only a claim, and is answered with `/register` over
    /// TLS pinned to it; the device's own, HTTP ones and junk are passed over.
    #[tokio::test]
    async fn an_announcement_is_listed_and_answered() {
        let local = LocalSend::new(Identity::generate().unwrap());
        let phone = Identity::generate().unwrap();
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = server.local_addr().unwrap().port();
        let (tx, mut seen) = mpsc::unbounded_channel();
        let host: Arc<dyn Host> = Arc::new(Listening(tx, AtomicUsize::new(0)));
        let mut lookups = Lookups::default();
        let from = IpAddr::from(Ipv4Addr::LOCALHOST);
        let announce = |fingerprint: &str, protocol: &str| {
            format!(
                r#"{{"alias":"Nice Orange","version":"2.0","fingerprint":"{fingerprint}",
                "port":{port},"protocol":"{protocol}","announce":true}}"#
            )
            .into_bytes()
        };
        for junk in [
            announce(phone.fingerprint(), "http"),
            announce(local.shared.identity.fingerprint(), "https"),
            announce("short", "https"),
            b"not json".to_vec(),
        ] {
            heard(&local, &host, &mut lookups, &junk, from);
        }
        let outside = IpAddr::from([8, 8, 8, 8]);
        let message = announce(phone.fingerprint(), "https");
        heard(&local, &host, &mut lookups, &message, outside);
        assert!(seen.try_recv().is_err());
        assert!(lookups.tasks.is_empty());

        heard(&local, &host, &mut lookups, &message, from);
        heard(&local, &host, &mut lookups, &message, from);
        heard(&local, &host, &mut lookups, &message, from);
        heard(&local, &host, &mut lookups, &message, from);
        for _ in 0..REPEATS {
            assert!(!seen.recv().await.unwrap().proven);
        }
        assert!(seen.try_recv().is_err(), "enough for now");
        assert_eq!(lookups.tasks.len(), 1, "one answer at a time");

        let acceptor = tokio_rustls::TlsAcceptor::from(phone.server_config().unwrap());
        let tcp = server.accept().await.unwrap().0;
        let answered = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let mut request = Vec::new();
            while !String::from_utf8_lossy(&request).contains("\"protocol\"") {
                let mut buf = [0; 4096];
                let n = tls.read(&mut buf).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
            }
            let reply = r#"{"alias":"Orange Phone"}"#;
            let answer = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            );
            tls.write_all(answer.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        let proven = seen.recv().await.unwrap();
        assert!(proven.proven);
        assert_eq!(proven.info.alias, "Orange Phone");
        assert_eq!(proven.peer.fingerprint, phone.fingerprint());
        assert_eq!(proven.peer.addr.port(), port);
        let request = answered.await.unwrap();
        assert!(request.starts_with("POST /api/localsend/v2/register HTTP/1.1"));
    }
}
