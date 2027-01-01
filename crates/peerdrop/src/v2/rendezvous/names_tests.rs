use super::*;

const LATER: Duration = Duration::from_secs(1);

/// DNS that leads everybody home, as after an answer that changed.
#[derive(Debug, Clone, Default)]
struct Home(Arc<Mutex<Vec<String>>>);

impl Resolver for Home {
    fn lookup_ipv4(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv4Addr>, DnsError>> {
        lock(&self.0).push(host);
        let home = Ipv4Addr::new(10, 0, 0, 5);
        Box::pin(async move { Ok(Box::new(std::iter::once(home)) as BoxIter<_>) })
    }

    fn lookup_ipv6(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv6Addr>, DnsError>> {
        lock(&self.0).push(host);
        Box::pin(async { Ok(Box::new(std::iter::once(Ipv6Addr::LOCALHOST)) as BoxIter<_>) })
    }

    fn lookup_txt(&self, host: String) -> BoxFuture<Result<BoxIter<TxtRecordData>, DnsError>> {
        lock(&self.0).push(host);
        let text = TxtRecordData::from(vec!["relay=https://10.0.0.5/".to_owned()]);
        Box::pin(async { Ok(Box::new(std::iter::once(text)) as BoxIter<_>) })
    }

    fn clear_cache(&self) {}

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(self.clone())
    }
}

fn names(own: &[&str]) -> (Names, Home) {
    let own: Vec<RelayUrl> = own.iter().map(|url| url.parse().unwrap()).collect();
    let home = Home::default();
    let names = Names {
        usual: DnsResolver::custom(home.clone()),
        ..Names::new(&own, None)
    };
    (names, home)
}

/// As iroh looks a relay up before it dials.
async fn dialled(resolver: &DnsResolver, url: &str) -> Option<IpAddr> {
    let url: RelayUrl = url.parse().unwrap();
    resolver.resolve_host(&url, false, LATER).await.ok()
}

#[tokio::test]
async fn a_checked_name_is_never_looked_up_again_however_it_is_written() {
    let checked = IpAddr::from([1, 2, 3, 4]);
    for (hint, dials) in [
        ("https://relay.example/", "https://relay.example/"),
        (
            "https://RELAY.Example.:7443/",
            "https://relay.example:7443/",
        ),
        ("https://relay.example", "https://Relay.EXAMPLE./"),
        (
            "https://xn--bcher-kva.example/",
            "https://XN--BCHER-KVA.example./",
        ),
        (
            "https://xn--bcher-kva.example/",
            "https://b\u{fc}cher.example/",
        ),
    ] {
        let (names, home) = names(&[]);
        let resolver = names.resolver();
        assert_eq!(dialled(&resolver, dials).await, None, "not checked yet");
        let name = name_of(&hint.parse().unwrap()).unwrap();
        lock(&names.checked).insert(name, vec![checked]);
        for dial in [hint, dials] {
            assert_eq!(dialled(&resolver, dial).await, Some(checked), "{dial}");
        }
        // iroh does this when the network changes.
        resolver.reset();
        resolver.clear_cache();
        assert_eq!(dialled(&resolver, dials).await, Some(checked));
        assert!(lock(&home.0).is_empty(), "{hint} was looked up");
    }
}

#[tokio::test]
async fn only_the_relays_of_the_owner_are_looked_up_and_nothing_else_at_all() {
    let (names, home) = names(&["https://own.example./"]);
    let resolver = names.resolver();
    assert!(dialled(&resolver, "https://own.example/").await.is_some());
    assert_eq!(*lock(&home.0), ["own.example", "own.example"]);
    for other in ["https://other.example/", "https://own.example.evil/"] {
        assert_eq!(dialled(&resolver, other).await, None);
    }
    let texts = resolver.lookup_txt("own.example", LATER).await.unwrap();
    assert_eq!(texts.count(), 0);
    assert_eq!(lock(&home.0).len(), 2);
    // A family without a checked address does not fall through either.
    lock(&names.checked).insert("own.example".into(), vec![Ipv6Addr::LOCALHOST.into()]);
    let v4 = resolver.lookup_ipv4("own.example", LATER).await.unwrap();
    assert_eq!(v4.count(), 0);
    assert_eq!(lock(&home.0).len(), 2);
}

/// iroh asks nobody for these, so they must not pass for a name.
#[test]
fn an_address_in_any_form_is_no_relay_of_a_hint() {
    for host in [
        "10.0.0.5",
        "10.0.0.5.",
        "0x7f.1",
        "0x7f000001",
        "2130706433",
        "0177.0.0.1",
        "127.1",
        "[::ffff:10.0.0.5]",
        "[::ffff:a00:5]",
        "[64:ff9b::a00:5]",
        "[2002:a00:5::1]",
        "[::1]",
        "relay.0x7f",
        "%31%30.0.0.5",
        "\u{ff11}\u{ff10}.0.0.5",
    ] {
        let url = format!("https://{host}/");
        assert!(super::super::relay_host(&url).is_none(), "{host}");
        if let Ok(url) = url.parse::<RelayUrl>() {
            assert_eq!(name_of(&url), None, "{host}");
        }
    }
}

/// The real relay client of iroh goes to the checked address, over and over,
/// and wants a certificate for the name.
#[cfg(feature = "relay-server")]
#[tokio::test(flavor = "multi_thread")]
async fn iroh_reaches_a_relay_only_at_its_checked_address_and_by_its_name() {
    use iroh::endpoint::{ConnectOptions, presets};
    use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, SecretKey, TransportAddr, Watcher};

    use crate::dial::Dialer;
    use crate::relay_server::{Access, Config, Limits, Tls};
    use crate::{Private, v2};

    let dir = tempfile::tempdir().unwrap();
    for (of, fine) in [("relay.example", true), ("other.example", false)] {
        let made = rcgen::generate_simple_self_signed(vec![of.into()]).unwrap();
        let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
        std::fs::write(&cert, made.cert.pem()).unwrap();
        std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url: RelayUrl = format!("https://relay.example:{port}/").parse().unwrap();
        let tls = Tls::files(&cert, &key).unwrap();
        let config = Config::new(url.clone(), tls, Access::Open, Limits::default());
        let relay = config.start(listener).unwrap();

        let (names, home) = names(&[]);
        lock(&names.checked).insert("relay.example".into(), vec![Ipv4Addr::LOCALHOST.into()]);
        let trust =
            || iroh::tls::CaTlsConfig::embedded().with_extra_roots([made.cert.der().clone()]);
        let bind = async |mode| {
            Endpoint::builder(presets::Minimal)
                .relay_mode(mode)
                .ca_tls_config(trust())
                .dns_resolver(names.resolver())
                .clear_ip_transports()
                .alpns(vec![v2::ALPN.to_vec()])
                .bind()
                .await
                .unwrap()
        };
        let there = bind(RelayMode::Custom(RelayMap::from(url.clone()))).await;
        let mut status = there.home_relay_status();
        // iroh says nothing of a relay that it never reached. The good one shows how long that takes.
        let wait = Duration::from_secs(if fine { 10 } else { 5 });
        let came = tokio::time::timeout(wait, async {
            while !status.get().iter().any(|home| home.is_connected()) {
                status.updated().await.unwrap();
            }
        });
        assert_eq!(came.await.is_ok(), fine, "{of}");

        if fine {
            // The relay counts a client in a task of its own, maybe after the client knows.
            let counted = tokio::time::timeout(Duration::from_secs(10), async {
                while relay.devices() != 1 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            counted.await.expect("the relay counts the client");
            let accepts = there.clone();
            let accepting = tokio::spawn(async move {
                while let Some(incoming) = accepts.accept().await {
                    if let Ok(conn) = incoming.await {
                        tokio::spawn(async move { conn.closed().await });
                    }
                }
            });
            let builder = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .secret_key(SecretKey::generate());
            let here = crate::lan::hold(builder, 0).unwrap().bind().await.unwrap();
            if crate::lan::loopback_only() {
                assert!(here.bound_sockets().iter().all(|at| at.ip().is_loopback()));
            }
            // The second dialer makes endpoints of its own: the first has no relay.
            let private = Private {
                authorities: made.cert.pem().into_bytes(),
                ..Private::default()
            };
            let dialer = Dialer::with_relays(here.clone(), private, None, Some(names.resolver()));
            let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let ways = [
                TransportAddr::Ip(silent.local_addr().unwrap()),
                TransportAddr::Relay(url.clone()),
            ];
            let to = EndpointAddr::from_parts(there.id(), ways);
            let conn = dialer.connect(to, v2::ALPN, ConnectOptions::new());
            let conn = tokio::time::timeout(Duration::from_secs(15), conn);
            assert_eq!(conn.await.unwrap().unwrap().remote_id(), there.id());
            dialer.close().await;
            here.close().await;
            accepting.abort();
        }
        there.close().await;
        if !fine {
            // This waits for the task of every client, so the count is final.
            relay.stop().await;
            assert_eq!(relay.accepts(), 0, "{of}");
        }
        assert!(lock(&home.0).is_empty());
    }
}
