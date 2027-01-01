//! `private_only` with relays and lookup services of its own (v2 §5.1).
//! `scripts/route-capture.sh` checks on the wire that nothing else is called.

#![allow(clippy::unwrap_used)]

mod common;
#[path = "common/private.rs"]
mod servers;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Receiver, SOON, profile, until};
use iroh::endpoint::presets;
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl};
use peerdrop::link::{Link, Mode};
use peerdrop::v2::{self, PathKind, RoutePolicy};
use peerdrop::{
    ActivePath, Error, Event, Events, FolderOptions, Lookup, Node, NodeOptions, Private,
    SendOptions, SendReport, Source, SourceReader,
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use servers::{Answer, PrivateServers};
use tokio::io::AsyncReadExt;

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

async fn servers() -> PrivateServers {
    PrivateServers::start(HERE, None).await
}

/// All that `servers` offers but DNS.
fn list(servers: &PrivateServers) -> Private {
    Private {
        relays: vec![servers.relay.clone()],
        lookup: vec![Lookup::Pkarr(servers.pkarr.clone())],
        authorities: servers.certificate.clone().into_bytes(),
    }
}

fn options(private: Private) -> NodeOptions {
    NodeOptions {
        internet: true,
        route_policy: RoutePolicy::PrivateOnly,
        private,
        ..NodeOptions::default()
    }
}

async fn node(private: Private) -> Node {
    Node::start(options(private)).await.unwrap()
}

async fn receiver(private: Private) -> Receiver {
    Receiver::as_peer(options(private), true, FolderOptions::default()).await
}

/// Sends one file, and says which ways it took.
async fn send(from: &Node, link: &Link) -> Result<(SendReport, Vec<ActivePath>), Error> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
    let session = from.connect_v2(link, SOON, Some(&profile())).await?;
    let items = peerdrop::v2::from_paths(&[dir.path().join("a.txt")]).unwrap();
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    let options = SendOptions {
        events: Events::new(move |event| {
            if let Event::Path(path) = event {
                seen.lock().unwrap().push(path);
            }
        }),
        ..SendOptions::default()
    };
    let report = session.send(items.items, None, options).await?;
    assert!(report.arrived(), "{report:?}");
    let paths = paths.lock().unwrap().clone();
    Ok((report, paths))
}

fn bare(peer: &str) -> Link {
    peerdrop::v2::link::parse(&format!("peerdrop://v2/{peer}")).unwrap()
}

/// The relay works, but what is in its address is for its owner alone.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_reads_the_secret_in_the_address_of_a_relay() {
    let servers = servers().await;
    let host = servers.relay["https://".len()..].trim_end_matches('/');
    let plain = node(list(&servers)).await;
    assert_eq!(
        plain.link(Mode::Push, None).await.relays,
        std::slice::from_ref(&servers.relay)
    );
    until("the plain address is published", || servers.publishes(host)).await;
    let mut shown = Vec::new();
    /// Keeps what every lookup service of a peer is handed, the DHT too.
    #[derive(Debug, Clone, Default)]
    struct Handed(Arc<Mutex<Vec<String>>>);
    impl iroh::address_lookup::AddressLookup for Handed {
        fn publish(&self, data: &iroh::address_lookup::EndpointData) {
            self.0.lock().unwrap().push(format!("{data:?}"));
        }
    }
    let handed = Handed::default();
    for secret in [
        format!("https://me:made-up@{host}/"),
        format!("https://made-up@{host}/"),
        format!("https://{host}/?token=made-up"),
        format!("https://{host}/#made-up"),
    ] {
        let private = Private {
            relays: vec![secret.clone()],
            ..list(&servers)
        };
        let node = node(private).await;
        let services = node.endpoint().address_lookup().unwrap();
        services.add(handed.clone());
        let link = node.link(Mode::Push, None).await;
        assert_eq!(node.endpoint().addr().relay_urls().count(), 1, "{secret}");
        for text in [link.expose(), v2::link::expose(&link)] {
            if text.contains("made-up") {
                shown.push(text);
            }
        }
        // Long enough for a record with the relay to get there.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if servers.publishes("made-up") {
            shown.push(format!("the lookup service has {secret}"));
        }
    }
    let handed = handed.0.lock().unwrap().clone();
    assert!(!handed.is_empty());
    shown.extend(handed.into_iter().filter(|data| data.contains("made-up")));
    assert!(shown.is_empty(), "{shown:#?}");
}

/// The one in use first, then the one after it on the list, and no third.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_names_the_relay_in_use_and_the_next_of_the_list() {
    let servers = servers().await;
    let here = servers.relay.as_str();
    // Nothing listens there, so neither becomes the one in use.
    let (one, two) = ("https://127.0.0.1:1/", "https://127.0.0.1:2/");
    let secret = "https://me:made-up@127.0.0.1:3/";
    for (given, named) in [
        (&[here][..], &[here][..]),
        (&[one, here], &[here, one]),
        (&[one, here, two], &[here, two]),
        (&[one, two, here], &[here, one]),
        (&[here, secret, two], &[here, two]),
    ] {
        let private = Private {
            relays: given.iter().map(ToString::to_string).collect(),
            ..list(&servers)
        };
        let node = node(private).await;
        assert_eq!(node.link(Mode::Push, None).await.relays, named, "{given:?}");
    }
}

#[tokio::test]
async fn a_link_names_no_relay_under_a_policy_without_one() {
    for route_policy in [RoutePolicy::DirectOnly, RoutePolicy::LocalOnly] {
        let none = NodeOptions {
            internet: true,
            route_policy,
            ..NodeOptions::default()
        };
        let node = Node::start(none.clone()).await.unwrap();
        assert_eq!(node.link(Mode::Push, None).await.relays, [""; 0]);
        let relay = || vec!["https://relay.example".to_owned(); 2];
        let own = NodeOptions {
            private: Private {
                relays: relay(),
                ..Private::default()
            },
            ..none.clone()
        };
        let volunteers = NodeOptions {
            volunteers: relay(),
            ..none
        };
        for refused in [own, volunteers] {
            assert!(Node::start(refused).await.is_err());
        }
    }
}

#[tokio::test]
async fn a_file_goes_by_the_private_relay_and_the_private_lookup() {
    let servers = servers().await;
    let mut receiver = receiver(list(&servers)).await;
    let link = receiver.link(Mode::Push, None).await;
    assert_eq!(link.relays, std::slice::from_ref(&servers.relay));
    until("the receiver is known", || servers.published() > 0).await;
    // Only its id is known, so it takes the lookup.
    let (report, paths) = send(&node(list(&servers)).await, &bare(&link.peer))
        .await
        .unwrap();
    assert_eq!(receiver.files(), [("a.txt".into(), b"hello".to_vec())]);
    assert!(!paths.is_empty());
    assert_eq!(report.path.as_ref(), paths.last());
    let received = receiver.report().await;
    assert!(received.path.is_some());
}

#[tokio::test]
async fn a_private_relay_connects_the_peers_even_if_the_transfer_goes_direct() {
    let servers = servers().await;
    let mut private = list(&servers);
    private.lookup.clear();
    let receiver = receiver(private.clone()).await;
    let mut link = receiver.link(Mode::Push, None).await;
    assert_eq!(link.relays, std::slice::from_ref(&servers.relay));
    link.addrs.clear();

    // Only the relay can introduce these peers. By the time send starts
    // reporting paths, the connection may already have gone direct.
    let before = servers.relayed();
    let (report, paths) = send(&node(private).await, &link).await.unwrap();
    assert!(servers.relayed() > before);
    assert!(!paths.is_empty());
    assert_eq!(report.path.as_ref(), paths.last());
    for path in paths {
        match path {
            ActivePath::Direct(_) => {}
            ActivePath::Relay(url) => assert_eq!(url, servers.relay),
            _ => panic!("unexpected path"),
        }
    }
}

#[tokio::test]
async fn a_relay_on_the_list_counts_as_private_and_both_sides_agree() {
    let servers = servers().await;
    let receiver = receiver(list(&servers)).await;
    let link = receiver.link(Mode::Push, None).await;
    let sender = node(list(&servers)).await;
    let session = sender.connect_v2(&link, SOON, None).await.unwrap();
    let routes = session.negotiated().routes();
    assert!(routes.payload_on(PathKind::PrivateRelay));
    assert!(!routes.payload_on(PathKind::PublicRelay));
}

#[tokio::test]
async fn a_relay_that_is_not_listed_is_not_called() {
    let (mine, theirs) = (servers().await, servers().await);
    let receiver = receiver(list(&theirs)).await;
    let mut link = receiver.link(Mode::Push, None).await;
    assert_eq!(link.relays, std::slice::from_ref(&theirs.relay));
    link.addrs.clear();
    let mut private = list(&mine);
    // Trusted, so that a call would go through.
    private.authorities = theirs.certificate.clone().into_bytes();
    private.lookup.clear();
    let sender = node(private.clone()).await;
    let refused = sender.connect_v2(&link, SOON, None).await.err().unwrap();
    assert!(matches!(refused, Error::NoRoute(_)), "{refused}");

    // Nor one that a lookup names, also if the link has none.
    until("the receiver is known", || theirs.published() > 0).await;
    private.lookup = vec![Lookup::Dns {
        server: theirs.dns,
        domain: Some("p2p.example".into()),
    }];
    let id: iroh::EndpointId = link.peer.parse().unwrap();
    let name = format!("_iroh.{}.p2p.example", id.to_z32());
    let text = Answer::Texts(vec![format!("relay={}", theirs.relay)]);
    theirs.names.lock().unwrap().insert(name.clone(), text);
    let before = theirs.relayed();
    let sender = node(private.clone()).await;
    let by_id = bare(&link.peer);
    let failed = sender.connect_v2(&by_id, Duration::from_secs(3), None);
    assert!(failed.await.is_err());
    assert!(theirs.asked.lock().unwrap().contains(&name));
    assert_eq!(theirs.relayed(), before);

    // It was the list: with that relay on it, the same lookup leads there.
    private.relays.push(theirs.relay.clone());
    let sender = node(private).await;
    let session = sender.connect_v2(&by_id, SOON, None).await;
    session.unwrap();
}

#[tokio::test]
async fn an_unreachable_private_relay_ends_the_transfer() {
    let servers = servers().await;
    let receiver = receiver(list(&servers)).await;
    let mut link = receiver.link(Mode::Push, None).await;
    link.addrs.clear();
    let mut private = list(&servers);
    private.lookup.clear();
    let sender = node(private).await;
    servers.stop_relay().await;
    // Nothing will answer, so the waits need not be real.
    tokio::time::pause();
    // QUIC gives up after 30 s. The reason is the same before and after that.
    for within in [3, 60] {
        let failed = sender.connect_v2(&link, Duration::from_secs(within), None);
        let failed = failed.await.err().unwrap();
        assert!(matches!(failed, Error::NoRoute(_)), "{failed}");
    }
}

/// The relay goes away in the middle of a file, and the next attempt goes over
/// another one (§9.4). The sender has no socket of its own, like a browser, so
/// a relay is the only way.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_on_over_another_relay_when_its_own_stops() {
    const PART: usize = 512 * 1024;
    let mut relays = vec![servers().await, servers().await];
    let authorities = relays
        .iter()
        .map(|r| r.certificate.as_str())
        .collect::<String>()
        .into_bytes();
    let peer = NodeOptions {
        internet: true,
        volunteers: relays.iter().map(|r| r.relay.clone()).collect(),
        private: Private {
            authorities,
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let mut receiver = Receiver::as_peer(peer, true, FolderOptions::default()).await;
    let sender = no_sockets(&relays).await;
    let content: Vec<u8> = common::noise(3 * PART);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big"), &content).unwrap();
    let resumed = Arc::new(Mutex::new(0));
    let link = receiver.link(Mode::Push, None).await;
    let home = relays
        .iter()
        .position(|r| link.relays.first() == Some(&r.relay));
    let gone = relays.remove(home.expect("a home relay"));
    let other = relays[0].relay.clone();
    let full = v2::link::parse(&v2::link::expose(&link)).unwrap();
    assert_eq!(full.relays, [gone.relay.clone(), other.clone()]);
    let qr = v2::link::parse(&v2::link::qr(&link).unwrap()).unwrap();
    assert_eq!(qr.relays, std::slice::from_ref(&gone.relay));
    // The sender keeps its original invitation. It cannot ask for a fresh one.
    let mut to = EndpointAddr::new(full.peer.parse().unwrap());
    for relay in &full.relays {
        to = to.with_relay_url(relay.parse().unwrap());
    }
    let attempt = async |source: Option<Source>| {
        let conn = sender.connect(to.clone(), v2::ALPN).await.unwrap();
        let me = sender.id().to_string();
        let session = v2::Session::open(conn, me, Some(&profile())).await.unwrap();
        let mut items = v2::from_paths(&[dir.path().join("big")]).unwrap().items;
        if source.is_some() {
            items[0].source = source;
        }
        let seen = resumed.clone();
        let options = SendOptions {
            delivery_id: Some("d".into()),
            events: Events::new(move |event| {
                if let Event::Resumed(bytes) = event {
                    *seen.lock().unwrap() = bytes;
                }
            }),
            ..SendOptions::default()
        };
        session.send(items, None, options).await.unwrap()
    };

    // It sends a part and no more, so that the relay stops in the middle.
    let first = content[..PART].to_vec();
    let stuck = Source::new(move || {
        let (more, never) = tokio::io::duplex(1);
        std::mem::forget(more);
        let part = std::io::Cursor::new(first.clone());
        let reader: SourceReader = Box::pin(part.chain(never));
        Box::pin(async { Ok(reader) })
    });
    let inbox = receiver.host.inbox.clone();
    let sending = tokio::time::timeout(5 * SOON, attempt(Some(stuck)));
    let (cut, ()) = tokio::join!(sending, async {
        let long = |m: std::fs::Metadata| m.len() as usize >= PART - 32;
        until("the part is on disk", || {
            let parts = common::partials(&inbox);
            parts.iter().flat_map(std::fs::metadata).any(long)
        })
        .await;
        gone.stop_relay().await;
    });
    let cut = cut.expect("the first attempt did not end after the relay stopped");
    assert!(!cut.arrived(), "{cut:?}");
    assert!(receiver.files().is_empty());
    receiver.report().await;

    let at_home = async {
        while receiver.link(Mode::Push, None).await.relays.first() != Some(&other) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(5 * SOON, at_home).await.unwrap();
    let whole = attempt(None).await;
    assert!(whole.arrived(), "{whole:?}");
    assert_eq!(whole.path, Some(ActivePath::Relay(other)));
    assert_eq!(receiver.files(), [("big".into(), content)]);
    assert!(*resumed.lock().unwrap() > 0, "it began again");
}

/// An endpoint that reaches others only by `relays`.
async fn no_sockets(relays: &[PrivateServers]) -> Endpoint {
    let urls = relays.iter().map(|r| r.relay.parse::<RelayUrl>().unwrap());
    let private = |r: &PrivateServers| CertificateDer::from_pem_slice(r.certificate.as_bytes());
    let trusted = relays.iter().map(|r| private(r).unwrap());
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::custom(urls))
        .ca_tls_config(CaTlsConfig::embedded().with_extra_roots(trusted))
        .clear_ip_transports()
        .bind()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_name_is_asked_of_the_private_dns_server_only() {
    let servers = servers().await;
    let receiver = receiver(Private::default()).await;
    let sockets = receiver.node.endpoint().bound_sockets();
    let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
    let mut link = bare(&receiver.node.id());
    link.hosts = vec![format!("nas.example:{port}")];
    let found = Answer::Address([127, 0, 0, 1]);
    servers
        .names
        .lock()
        .unwrap()
        .insert("nas.example".into(), found);
    let dns = Private {
        lookup: vec![format!("dns://{}", servers.dns).parse().unwrap()],
        ..Private::default()
    };
    let asked = || {
        servers
            .asked
            .lock()
            .unwrap()
            .contains(&"nas.example".into())
    };
    // The probe looks the name up by itself (#67), and so does the transfer.
    node(dns.clone()).await.probe_v2(&link, SOON).await.unwrap();
    assert!(asked(), "the probe");
    servers.asked.lock().unwrap().clear();
    send(&node(dns).await, &link).await.unwrap();
    assert!(asked(), "the transfer");
    // Without such a server nobody is asked, as the system's DNS is public.
    let sender = node(Private::default()).await;
    let failed = sender.connect_v2(&link, SOON, None).await.err().unwrap();
    assert!(matches!(failed, Error::NoRoute(_)), "{failed}");
}

#[tokio::test]
async fn a_list_that_would_not_be_kept_to_is_refused() {
    let private = Private {
        relays: vec!["https://relay.example".into()],
        ..Private::default()
    };
    let refused = async |options| {
        let error = Node::start(options).await.err().unwrap();
        assert!(matches!(error, Error::Invalid(_)), "{error}");
    };
    for route_policy in [
        RoutePolicy::Auto,
        RoutePolicy::DirectOnly,
        RoutePolicy::LocalOnly,
    ] {
        let options = options(private.clone());
        refused(NodeOptions {
            route_policy,
            ..options
        })
        .await;
    }
    let offline = options(private.clone());
    refused(NodeOptions {
        internet: false,
        ..offline
    })
    .await;
    for relay in ["http://relay.example", "relay.example", ""] {
        let relays = vec![relay.into()];
        refused(options(Private {
            relays,
            ..Private::default()
        }))
        .await;
    }
    let authorities = b"not a certificate".to_vec();
    refused(options(Private {
        authorities,
        ..private
    }))
    .await;
}

/// #67: a probe of a name, which finds a peer that never answers, ends when
/// its time does, with the lookup and the connection in that time.
#[tokio::test]
async fn a_probe_of_a_name_keeps_to_its_time() {
    let servers = servers().await;
    let alpns = vec![peerdrop::v2::ALPN.to_vec()];
    let presets = iroh::endpoint::presets::Minimal;
    let silent = iroh::Endpoint::builder(presets)
        .alpns(alpns)
        .bind()
        .await
        .unwrap();
    let holds = silent.clone();
    tokio::spawn(async move {
        let conn = holds.accept().await.unwrap().await.unwrap();
        conn.closed().await
    });
    let sockets = silent.bound_sockets();
    let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
    let mut link = bare(&silent.id().to_string());
    link.hosts = vec![format!("quiet.example:{port}")];
    let found = Answer::Address([127, 0, 0, 1]);
    servers
        .names
        .lock()
        .unwrap()
        .insert("quiet.example".into(), found);
    let dns = Private {
        lookup: vec![format!("dns://{}", servers.dns).parse().unwrap()],
        ..Private::default()
    };
    let prober = node(dns).await;
    let within = Duration::from_secs(2);
    let start = std::time::Instant::now();
    let probed = prober.probe_v2(&link, within).await;
    assert!(matches!(probed, Err(Error::Timeout)), "{probed:?}");
    assert!(
        start.elapsed() < within + Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(
        servers
            .asked
            .lock()
            .unwrap()
            .contains(&"quiet.example".into())
    );
}
