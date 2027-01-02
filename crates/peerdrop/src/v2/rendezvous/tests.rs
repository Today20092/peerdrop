use iroh::SecretKey;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::v2::relays::{Body, ROLE_RELAY};

const NOW: u64 = 1_766_102_400 + 300;
const OWN: [u8; 32] = [7; 32];
const PEER: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/rendezvous-v2.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn rows(of: &Value) -> impl Iterator<Item = (&str, &Value)> {
    let rows = of.as_array().unwrap();
    assert!(!rows.is_empty());
    rows.iter()
        .map(|row| (row["name"].as_str().unwrap_or(""), row))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn codes() {
    for (_, row) in rows(&vectors()["codes"]) {
        let typed = text(&row["typed"]);
        let Some(wanted) = row["code"].as_str() else {
            assert!(Code::parse_ring(typed).is_err(), "{typed:?}");
            continue;
        };
        let code = Code::parse_ring(typed).unwrap();
        assert_eq!(code.expose(), wanted);
        assert_eq!(code.locator(), row["locator"].as_str());
        assert_eq!(json!(code.slot()), row["slot"]);
        // Without the experiment it is no code, and the two kinds stay apart.
        assert!(Code::parse(typed).is_err());
    }
    let near = Code::parse("417-abandon-zebra-useful").unwrap();
    assert_eq!(near.locator(), None);
    let error = Code::parse_ring(near.expose()).unwrap_err();
    assert!(error.to_string().contains("three numbers"));
}

#[test]
fn addresses() {
    for (_, row) in rows(&vectors()["addresses"]) {
        let ip = text(&row["address"]).parse().unwrap();
        assert_eq!(json!(public(ip)), row["public"], "{ip}");
    }
}

#[test]
fn rankings_and_places() {
    for (name, row) in rows(&vectors()["rankings"]) {
        let volunteers: HashMap<[u8; 32], Vec<IpAddr>> = row["addresses"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, all)| {
                let key = HEXLOWER.decode(key.as_bytes()).unwrap();
                let all = all.as_array().unwrap();
                let all = all.iter().map(|ip| text(ip).parse().unwrap());
                (key.try_into().unwrap(), all.collect())
            })
            .collect();
        let bucket = row["now"].as_u64().unwrap() / BUCKET;
        let order = ranking(volunteers.keys(), text(&row["locator"]), bucket);
        let hex =
            |keys: &[[u8; 32]]| json!(keys.iter().map(|k| HEXLOWER.encode(k)).collect::<Vec<_>>());
        assert_eq!(hex(&order), row["ranking"], "{name}");
        let mut networks = HashSet::new();
        let mut places = order;
        places.retain(|key| takes_place(&volunteers[key], &mut networks, public).is_some());
        places.truncate(PLACES);
        assert_eq!(hex(&places), row["places"], "{name}");
    }
}

#[test]
fn who_holds_a_hint_first() {
    for (name, row) in rows(&vectors()["holders"]) {
        let all = |of: &Value| -> Vec<IpAddr> {
            let all = of.as_array().unwrap().iter();
            all.map(|ip| text(ip).parse().unwrap()).collect()
        };
        let networks = all(&row["relays"]).into_iter().map(network).collect();
        let places = row["places"].as_array().unwrap();
        let mut order: Vec<_> = (0..places.len()).collect();
        order.sort_by_key(|n| shares(&all(&places[*n]), &networks));
        assert_eq!(json!(order), row["order"], "{name}");
    }
}

#[test]
fn where_a_volunteer_is_reached() {
    for (name, row) in rows(&vectors()["reached"]) {
        let all = row["addresses"].as_array().unwrap().iter();
        let all: Vec<IpAddr> = all.map(|ip| text(ip).parse().unwrap()).collect();
        let used = takes_place(&all, &mut HashSet::new(), public).unwrap_or_default();
        assert_eq!(json!(used), row["reached"], "{name}");
    }
}

#[test]
fn how_many_have_to_hold_a_hint() {
    for (_, row) in rows(&vectors()["enough"]) {
        let number = |of: &str| row[of].as_u64().unwrap() as usize;
        assert_eq!(
            json!(enough(number("valid"), number("held"))),
            row["enough"]
        );
    }
}

#[test]
fn buckets_to_ask_about() {
    for (_, row) in rows(&vectors()["buckets"]) {
        let now = row["now"].as_u64().unwrap();
        assert_eq!(json!(buckets(now)), row["buckets"], "{now}");
    }
}

#[test]
fn hints_to_take_and_to_refuse() {
    for (name, row) in rows(&vectors()["hints"]) {
        let read = read_hint(text(&row["hint"]), public);
        assert_eq!(json!(read.is_some()), row["valid"], "{name}");
    }
}

#[test]
fn relay_names_use_the_host_limit_even_with_an_implicit_port() {
    let label = "a".repeat(63);
    let prefix = format!("{label}.{label}.{label}.");
    let name = format!("{prefix}{}", "b".repeat(54));
    let url = format!("https://{name}/");
    assert_eq!(url.len(), 255);
    assert!(relays::relay_url(&url));
    assert_eq!(name_of(&url), (name.as_str(), 443));
    let last = format!("{prefix}{}", "b".repeat(61));
    assert_eq!(last.len(), 253);
    assert!(relay_host(&format!("https://{last}.:65535/")).is_some());
    assert!(relay_host(&format!("https://{last}x/")).is_none());
}

#[test]
fn answers_to_take_and_to_refuse() {
    let all = vectors();
    for (name, row) in rows(&all["answers"]["valid"]) {
        assert!(
            Answer::parse(text(&row["text"]).as_bytes()).is_some(),
            "{name}"
        );
    }
    for (name, row) in rows(&all["answers"]["malformed"]) {
        assert!(
            Answer::parse(text(&row["text"]).as_bytes()).is_none(),
            "{name}"
        );
    }
}

#[test]
fn a_lookup_is_written_as_in_the_vectors() {
    let all = vectors();
    let (_, row) = rows(&all["requests"]["valid"])
        .find(|(name, _)| *name == "lookup")
        .unwrap();
    let request = Request::Lookup {
        locator: "417-829-361",
        caller: "02".repeat(32),
    };
    assert_eq!(serde_json::to_string(&request).unwrap(), text(&row["text"]));
}

#[test]
fn each_volunteer_knows_this_peer_by_another_text() {
    let one = secret(&OWN, &[1; 32], "1-2-3");
    assert_eq!(one, secret(&OWN, &[1; 32], "1-2-3"));
    assert_eq!(one.len(), 64);
    for other in [
        secret(&OWN, &[2; 32], "1-2-3"),
        secret(&OWN, &[1; 32], "1-2-4"),
        secret(&[8; 32], &[1; 32], "1-2-3"),
    ] {
        assert_ne!(one, other);
    }
}

/// What a false volunteer does with a request.
#[derive(Clone)]
enum Does {
    Say(Duration, String),
    /// Holds what it is given, and answers a lookup with this.
    Hold(Value),
    Nothing,
}

/// How volunteers are lost that worked before.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lost {
    /// They end every connection.
    Gone,
    /// They take a connection, and say nothing more.
    Silent,
    /// Their names no longer get an answer.
    Nameless,
}

fn says(answer: &Value) -> Does {
    says_after(0, answer)
}

fn says_after(ms: u64, answer: &Value) -> Does {
    let body = answer.to_string();
    let text = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{body}");
    Does::Say(Duration::from_millis(ms), text)
}

fn refuses(reason: &str) -> Value {
    json!({ "type": "x-rendezvous_refused", "reason": reason })
}

fn hints(ways: &str) -> Value {
    let hint = format!("peerdrop://v2/{PEER}?m=push&{ways}");
    json!({ "type": "x-rendezvous_hint", "hint": hint, "seconds": 9 })
}

/// A ring of volunteers over TLS, each in a network of its own, and every
/// request that arrived: the whole text, by the number of the volunteer.
struct Ring {
    volunteers: Volunteers,
    heard: Arc<Mutex<Vec<(usize, String)>>>,
    lost: Arc<Mutex<Option<Lost>>>,
}

impl Ring {
    async fn of(all: Vec<Does>) -> Self {
        let name = |n: usize| format!("v{n}.example");
        // The last is for the directory of a group, which can be at an address.
        let names = (0..all.len()).map(name).chain(["127.0.0.1".into()]);
        let names: Vec<String> = names.collect();
        let made = rcgen::generate_simple_self_signed(names).unwrap();
        let root = made.cert.der().clone();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
        let tls = rustls::ServerConfig::builder_with_provider(iroh::tls::default_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![root.clone()], key)
            .unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let lost = Arc::new(Mutex::new(None));
        let (mut entries, mut names) = (Vec::new(), HashMap::new());
        for (n, does) in all.into_iter().enumerate() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let key = SecretKey::from_bytes(&[n as u8 + 1; 32]);
            let body = Body {
                key: key.public().to_string(),
                url: format!("https://{}:{port}/", name(n)),
                signed: NOW - 60,
                expires: NOW + 7200,
                limits: None,
            };
            let roles = &[ROLE_RELAY, ROLE_RENDEZVOUS];
            entries.push(Entry::sign_with_roles(&key, &body, roles));
            names.insert(name(n), vec![IpAddr::from([5, 6, n as u8, 1])]);
            let (tls, heard, lost) = (tls.clone(), heard.clone(), lost.clone());
            tokio::spawn(async move {
                let mut silent = Vec::new();
                while let Ok((stream, _)) = listener.accept().await {
                    let now = *lock(&lost);
                    if now.is_some() {
                        silent.extend((now == Some(Lost::Silent)).then_some(stream));
                        continue;
                    }
                    let Ok(mut stream) = tls.accept(stream).await else {
                        continue;
                    };
                    let (does, heard) = (does.clone(), heard.clone());
                    tokio::spawn(async move {
                        let mut all = Vec::new();
                        // The body ends with the only `}`.
                        while !all.ends_with(b"}") {
                            let mut some = [0; 2048];
                            let Ok(n @ 1..) = stream.read(&mut some).await else {
                                return;
                            };
                            all.extend_from_slice(&some[..n]);
                        }
                        let all = String::from_utf8(all).unwrap();
                        let does = match does {
                            Does::Hold(hint) if all.contains("_lookup") => says(&hint),
                            Does::Hold(_) => says(&held()),
                            other => other,
                        };
                        heard.lock().unwrap().push((n, all));
                        match does {
                            Does::Nothing | Does::Hold(_) => std::future::pending().await,
                            Does::Say(after, text) => {
                                tokio::time::sleep(after).await;
                                let _ = stream.write_all(text.as_bytes()).await;
                                let _ = stream.shutdown().await;
                            }
                        }
                    });
                }
            });
        }
        let test = Some(Elsewhere {
            clock: Some((NOW, Instant::now())),
            names: Some(names),
            root,
            looked_up: Arc::default(),
        });
        let volunteers = Volunteers::within(&entries, World { test });
        assert_eq!(volunteers.entries.len(), entries.len());
        Self {
            volunteers,
            heard,
            lost,
        }
    }

    async fn find(&self) -> Result<Link, MeetError> {
        self.find_with(&Names::default()).await
    }

    async fn find_with(&self, names: &Names) -> Result<Link, MeetError> {
        let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
        self.volunteers.find(&code, &OWN, names).await
    }

    /// The relays of hints that were looked up.
    fn relays_looked_up(&self) -> Vec<String> {
        let test = self.volunteers.world.test.as_ref().unwrap();
        let mut all = test.looked_up.lock().unwrap().clone();
        all.retain(|name| !name.starts_with('v'));
        all
    }

    /// How often each volunteer was asked.
    fn asked(&self) -> Vec<usize> {
        let heard = self.heard.lock().unwrap();
        let mut all: Vec<_> = heard.iter().map(|(n, _)| *n).collect();
        all.sort_unstable();
        all
    }
}

#[tokio::test]
async fn expired_entries_are_skipped_when_reusing_a_list() {
    let mut ring = Ring::of(vec![says(&hints("a=1.2.3.4:4000"))]).await;
    ring.volunteers.world.test.as_mut().unwrap().clock = Some((NOW + 7199, Instant::now()));
    assert!(ring.find().await.is_ok());
    ring.volunteers.world.test.as_mut().unwrap().clock = Some((NOW + 7200, Instant::now()));
    assert_eq!(ring.find().await.unwrap_err(), MeetError::NotFound);
    assert_eq!(ring.asked(), [0]);
}

#[tokio::test]
async fn malformed_hint_answers_do_not_conflict_with_a_good_hint() {
    let mut replies = vec![says(&hints("a=1.2.3.4:4000"))];
    for hint in [
        "",
        "peerdrop://v2/#",
        "peerdrop://v2/a b",
        "peerdrop://v2/é",
    ] {
        replies.push(says(
            &json!({"type":"x-rendezvous_hint", "hint":hint, "seconds":1}),
        ));
    }
    assert_eq!(Ring::of(replies).await.find().await.unwrap().peer, PEER);
}

#[tokio::test]
async fn a_hint_leads_to_the_peer_and_each_volunteer_is_asked_once() {
    let good = || says(&hints("a=1.2.3.4:4000"));
    let ring = Ring::of(vec![
        good(),
        says(&refuses("unknown")),
        says(&refuses("busy")),
    ])
    .await;
    let link = ring.find().await.unwrap();
    assert_eq!(link.peer, PEER);
    assert_eq!(link.addrs, ["1.2.3.4:4000".parse().unwrap()]);
    assert_eq!(ring.asked(), [0, 1, 2]);
    let heard = ring.heard.lock().unwrap().clone();
    let mut callers = HashSet::new();
    for (_, request) in heard {
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /.well-known/peerdrop/rendezvous HTTP/1.1"));
        let head = head.to_ascii_lowercase();
        assert_eq!(head.matches("content-type: application/json").count(), 1);
        assert!(!head.contains("origin:"));
        assert!(!request.contains("abandon"));
        let body: Value = serde_json::from_str(body).unwrap();
        assert!(callers.insert(text(&body["caller"]).to_owned()));
    }
}

#[tokio::test]
async fn nobody_who_answers_badly_counts() {
    let plain = |text: &str| Does::Say(Duration::ZERO, text.to_owned());
    let long = format!("{}{}", hints("a=1.2.3.4:4000"), " ".repeat(1024));
    for does in [
        Does::Nothing,
        says(&refuses("busy")),
        says(&refuses("unknown")),
        says(&json!({ "type": "x-rendezvous_held", "seconds": 9 })),
        plain(&format!("HTTP/1.1 200 OK\r\n\r\n{long}")),
        plain("HTTP/1.1 302 Found\r\nlocation: https://v1.example/\r\ncontent-length: 0\r\n\r\n"),
        plain(&format!(
            "HTTP/1.1 500 No\r\n\r\n{}",
            hints("a=1.2.3.4:4000")
        )),
        plain("HTTP/1.1 200 OK\r\n\r\n<html>"),
    ] {
        let ring = Ring::of(vec![does.clone(), does]).await;
        let since = Instant::now();
        assert_eq!(ring.find().await.unwrap_err(), MeetError::NotFound);
        assert!(since.elapsed() < WITHIN + ONE);
        // `busy` is not asked again, and a redirect leads to nobody.
        assert_eq!(ring.asked(), [0, 1]);
    }
}

#[tokio::test]
async fn a_volunteer_with_a_certificate_for_nobody_counts_as_lost() {
    let mut ring = Ring::of(vec![says(&hints("a=1.2.3.4:4000"))]).await;
    let other = rcgen::generate_simple_self_signed(["v0.example".to_owned()]).unwrap();
    ring.volunteers.world.test.as_mut().unwrap().root = other.cert.der().clone();
    assert_eq!(ring.find().await.unwrap_err(), MeetError::NotFound);
    assert_eq!(ring.asked(), [] as [usize; 0]);
}

#[tokio::test]
async fn one_good_hint_beside_crowded_is_used_in_either_order() {
    let good = hints("a=1.2.3.4:4000");
    for (first, second) in [(0, 200), (200, 0)] {
        let all = vec![
            says_after(first, &good),
            says_after(second, &refuses("crowded")),
        ];
        assert_eq!(Ring::of(all).await.find().await.unwrap().peer, PEER);
    }
}

#[tokio::test]
async fn crowded_without_a_hint_asks_for_a_new_code() {
    let all = vec![
        says(&refuses("crowded")),
        says(&refuses("unknown")),
        Does::Nothing,
    ];
    let ring = Ring::of(all).await;
    let error = ring.find().await.unwrap_err();
    assert_eq!(error, MeetError::Crowded);
    assert_eq!(
        error.to_string(),
        "this code was already asked for; make a new one"
    );
    assert_eq!(ring.asked(), [0, 1, 2]);
}

#[test]
fn nothing_that_is_shown_holds_a_part_of_a_code() {
    use MeetError as E;
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    assert_eq!(format!("{code:?}"), "Code(361-***)");
    for error in [
        E::BadCode,
        E::Crowded,
        E::NotFound,
        E::TwoDevices,
        E::BadHint,
        E::OneNetwork,
        E::NotAllowed,
        E::WrongNode,
        E::Proxy,
        E::NoWay,
        E::TooFewVolunteers,
    ] {
        let shown = format!("{error:?} {error}");
        assert!(!shown.contains(|c: char| c.is_ascii_digit()), "{shown}");
    }
}

#[tokio::test]
async fn two_hints_stop_the_meeting() {
    let all = vec![
        says(&hints("a=1.2.3.4:4000")),
        says_after(100, &hints("a=1.2.3.5:4000")),
        Does::Nothing,
    ];
    let error = Ring::of(all).await.find().await.unwrap_err();
    assert_eq!(error, MeetError::TwoDevices);
}

/// Only a search for a code looks up the relay of a hint, and only that of the
/// one hint that it uses.
#[tokio::test]
async fn the_relays_of_hints_that_are_not_used_are_never_looked_up() {
    let relay = |name: &str| says(&hints(&format!("r=https://{name}.example/")));
    let ring = Ring::of(vec![relay("one"), relay("two")]).await;
    assert_eq!(ring.find().await.unwrap_err(), MeetError::TwoDevices);
    assert_eq!(ring.relays_looked_up(), [] as [&str; 0]);
    let ring = Ring::of(vec![relay("one"), relay("one")]).await;
    assert_eq!(ring.relays_looked_up(), [] as [&str; 0]);
    assert_eq!(ring.find().await.unwrap_err(), MeetError::BadHint);
    assert_eq!(ring.relays_looked_up(), ["one.example"]);
}

/// A relay's name may lead into a network at home, also beside a public address.
#[tokio::test]
async fn a_hint_that_leads_home_is_refused() {
    let ways = [
        ("a=1.2.3.4:1&a=192.168.1.4:1", vec![]),
        ("r=https://relay.example/", vec![]),
        ("r=https://relay.example/", vec!["192.168.1.4"]),
        ("r=https://relay.example/", vec!["1.2.3.4", "127.0.0.1"]),
    ];
    for (way, leads) in ways {
        let mut ring = Ring::of(vec![says(&hints(way))]).await;
        let leads = leads.iter().map(|ip| ip.parse().unwrap()).collect();
        let world = ring.volunteers.world.test.as_mut().unwrap();
        world
            .names
            .as_mut()
            .unwrap()
            .insert("relay.example".into(), leads);
        assert_eq!(ring.find().await.unwrap_err(), MeetError::BadHint, "{way}");
    }
    let mut ring = Ring::of(vec![says(&hints("r=https://relay.example/"))]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    let leads = vec!["1.2.3.4".parse().unwrap()];
    world
        .names
        .as_mut()
        .unwrap()
        .insert("relay.example".into(), leads);
    let names = Names::default();
    assert!(ring.find_with(&names).await.is_ok());
    let url = "https://relay.example/".parse::<iroh::RelayUrl>().unwrap();
    let leads = names.resolver().resolve_host(&url, false, MINUTE).await;
    assert_eq!(leads.unwrap(), IpAddr::from([1, 2, 3, 4]));
}

#[tokio::test]
async fn a_meeting_checks_each_relay_name_once_even_on_retry() {
    let ways = "r=https://relay.example/&r=https://RELAY.example.:7443/";
    let mut ring = Ring::of(vec![says(&hints(ways))]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    let first = IpAddr::from([1, 2, 3, 4]);
    let answers = world.names.as_mut().unwrap();
    answers.insert("relay.example".into(), vec![first]);
    answers.insert("RELAY.example.".into(), vec![[5, 6, 7, 8].into()]);
    let names = Names::default();
    let retry = names.clone();
    tokio::try_join!(ring.find_with(&names), ring.find_with(&retry)).unwrap();
    ring.find_with(&names).await.unwrap();
    assert_eq!(ring.relays_looked_up(), ["relay.example"]);
    let url = "https://relay.example/".parse().unwrap();
    let leads = names.resolver().resolve_host(&url, false, MINUTE).await;
    assert_eq!(leads.unwrap(), first);
}

/// A proxy would look the name up again, and could be led home.
#[tokio::test]
async fn behind_a_proxy_no_relay_of_a_hint_is_used() {
    let proxy = "http://127.0.0.1:1/".parse().unwrap();
    let names = Names::new(&[], Some(&proxy));
    let ring = Ring::of(vec![says(&hints("r=https://relay.example/"))]).await;
    assert_eq!(ring.find_with(&names).await.unwrap_err(), MeetError::Proxy);
    let both = hints("r=https://relay.example/&a=1.2.3.4:4000");
    let beside = Ring::of(vec![says(&both)]).await;
    let link = beside.find_with(&names).await.unwrap();
    assert_eq!((link.relays.len(), link.addrs.len()), (0, 1));
    for ring in [ring, beside] {
        assert_eq!(ring.relays_looked_up(), [] as [&str; 0]);
    }
}

#[tokio::test]
async fn a_node_for_a_meeting_has_no_lookup_service_and_only_a_new_key() {
    use crate::v2::RoutePolicy;
    use crate::{Node, NodeOptions};

    let meeting = |route_policy| NodeOptions {
        internet: true,
        route_policy,
        meeting: true,
        ..NodeOptions::default()
    };
    // The directory of a group needs no more than DNS, and another service could
    // name a relay that nobody checked.
    let looks_up = |service: &str| {
        let mut options = meeting(RoutePolicy::PrivateOnly);
        options.private.lookup = vec![service.parse().unwrap()];
        options
    };
    looks_up("dns://192.0.2.1").check().unwrap();
    for wrong in [
        meeting(RoutePolicy::LocalOnly),
        NodeOptions {
            internet: false,
            ..meeting(RoutePolicy::Auto)
        },
        NodeOptions {
            internet: false,
            ..meeting(RoutePolicy::PrivateOnly)
        },
        looks_up("dht"),
        looks_up("https://dns.example/pkarr"),
        looks_up("dns://192.0.2.1/peers.example"),
        NodeOptions {
            key: Some([9; 32]),
            ..meeting(RoutePolicy::Auto)
        },
    ] {
        assert!(wrong.check().is_err(), "{wrong:?}");
    }
    meeting(RoutePolicy::Auto).check().unwrap();
    let node = Node::start(meeting(RoutePolicy::DirectOnly)).await.unwrap();
    let services = node.endpoint().address_lookup().unwrap();
    assert_eq!(services.len(), 0);
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    let nobody = Volunteers::new(&[]);
    let error = node.find_code(&code, &nobody).await.unwrap_err();
    assert_eq!(error, MeetError::NotFound);
    services.add(iroh::address_lookup::memory::MemoryLookup::new());
    let error = node.find_code(&code, &nobody).await.unwrap_err();
    assert_eq!(error, MeetError::WrongNode);
    node.close().await;
}

#[tokio::test]
async fn a_volunteer_at_an_address_that_is_not_public_is_never_reached() {
    let mut ring = Ring::of(vec![says(&hints("a=1.2.3.4:4000"))]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    let leads = vec!["5.6.7.8".parse().unwrap(), "10.0.0.1".parse().unwrap()];
    world
        .names
        .as_mut()
        .unwrap()
        .insert("v0.example".into(), leads);
    assert_eq!(ring.find().await.unwrap_err(), MeetError::NotFound);
    assert_eq!(ring.asked(), [] as [usize; 0]);
}

#[test]
fn only_entries_with_the_role_are_volunteers() {
    let key = SecretKey::from_bytes(&[1; 32]);
    let now = now_ms() / 1000;
    let body = Body {
        key: key.public().to_string(),
        url: "https://v.example/".into(),
        signed: now - 60,
        expires: now + 7200,
        limits: None,
    };
    for (entry, count) in [
        (Entry::sign(&key, &body), 0),
        (Entry::sign_with_roles(&key, &body, &[ROLE_RELAY]), 0),
        (Entry::sign_with_roles(&key, &body, &[ROLE_RENDEZVOUS]), 1),
    ] {
        let volunteers = Volunteers::new(&[entry]);
        assert_eq!(volunteers.entries.len(), count);
        assert_eq!(format!("{volunteers:?}"), format!("Volunteers({count})"));
    }
}

#[tokio::test]
async fn a_code_of_one_network_asks_nobody() {
    let ring = Ring::of(vec![says(&hints("a=1.2.3.4:4000"))]).await;
    let near = Code::parse("417-abandon-zebra-useful").unwrap();
    let names = Names::default();
    let error = ring.volunteers.find(&near, &OWN, &names);
    let error = error.await.unwrap_err();
    assert_eq!(error, MeetError::OneNetwork);
    assert_eq!(ring.asked(), [] as [usize; 0]);
}

/// A policy comes before everything, and then what the node was made for.
#[tokio::test]
async fn a_node_refuses_before_it_asks() {
    use crate::v2::RoutePolicy;
    use crate::{Node, NodeOptions};

    let ring = Ring::of(vec![says(&hints("a=1.2.3.4:4000"))]).await;
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    for (internet, route_policy, key, wanted) in [
        (false, RoutePolicy::Auto, None, MeetError::NotAllowed),
        (true, RoutePolicy::LocalOnly, None, MeetError::NotAllowed),
        (
            true,
            RoutePolicy::DirectOnly,
            Some([9; 32]),
            MeetError::WrongNode,
        ),
        (true, RoutePolicy::DirectOnly, None, MeetError::WrongNode),
    ] {
        let options = NodeOptions {
            key,
            internet,
            route_policy,
            ..NodeOptions::default()
        };
        let node = Node::start(options).await.unwrap();
        let found = node.find_code(&code, &ring.volunteers).await;
        assert_eq!(found.unwrap_err(), wanted);
        let shown = node.show_code(&memory(), &ring.volunteers, MINUTE).await;
        assert_eq!(shown.unwrap_err(), wanted);
        node.close().await;
    }
    assert_eq!(ring.asked(), [] as [usize; 0]);
}

const MINUTE: Duration = Duration::from_secs(60);

fn held() -> Value {
    json!({ "type": "x-rendezvous_held", "seconds": 60 })
}

fn home() -> Link {
    let mut link = Link::new(PEER.to_owned(), Mode::Push);
    link.addrs = ["192.168.1.4:1", "1.2.3.4:1"]
        .map(|at| at.parse().unwrap())
        .into();
    link
}

impl Ring {
    async fn show(&self, state: &State, lifetime: Duration) -> Result<Shown, MeetError> {
        self.show_with(&home(), state, lifetime, &Names::default())
            .await
    }

    async fn show_with(
        &self,
        link: &Link,
        state: &State,
        lifetime: Duration,
        names: &Names,
    ) -> Result<Shown, MeetError> {
        self.volunteers
            .show(link, state, &OWN, lifetime, names)
            .await
    }

    /// Every body that arrived with this type, in order.
    fn bodies(&self, kind: &str) -> Vec<Value> {
        let heard = self.heard.lock().unwrap();
        let bodies = heard.iter().map(|(_, request)| {
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            serde_json::from_str::<Value>(body).unwrap()
        });
        let kind = format!("x-rendezvous_{kind}");
        bodies
            .filter(|body| body["type"] == kind.as_str())
            .collect()
    }
}

fn memory() -> State {
    State::new(crate::state::Memory::default())
}

#[test]
fn a_hint_holds_only_what_others_may_see() {
    let mut link = home();
    link.relays = [
        "https://a.example/",
        "https://10.0.0.1/",
        "https://b.example./",
        "https://c.example/",
    ]
    .map(str::to_owned)
    .into();
    link.lan_tcp = vec!["1.2.3.4:5".parse().unwrap()];
    link.hosts = vec!["nas.example:4000".into()];
    let text = write_hint(&link, public).unwrap();
    let hint = read_hint(&text, public).unwrap();
    assert_eq!(hint.relays, ["https://a.example/", "https://b.example./"]);
    assert_eq!(hint.addrs, ["1.2.3.4:1".parse().unwrap()]);
    link.addrs = vec!["1.2.3.4:4000".parse().unwrap(); 99];
    assert!(super::link::is_hint(&write_hint(&link, public).unwrap()));
    link.relays.clear();
    link.addrs = vec!["192.168.1.4:1".parse().unwrap()];
    assert_eq!(write_hint(&link, public), None);
}

/// A volunteer that leaves no place for the others does not get a code alone.
#[tokio::test]
async fn one_holder_is_enough_only_in_a_list_of_fewer_than_three() {
    for (size, expired, enough) in [(2, 0, true), (3, 0, false), (3, 1, true)] {
        let mut ring = Ring::of(vec![says(&held()); size]).await;
        let world = ring.volunteers.world.test.as_mut().unwrap();
        // All in one network, so there is one place.
        for at in world.names.as_mut().unwrap().values_mut() {
            *at = vec![[5, 6, 7, 8].into()];
        }
        for entry in ring.volunteers.entries.values_mut().take(expired) {
            entry.expires = NOW;
        }
        let shown = ring.show(&memory(), MINUTE).await;
        assert_eq!(ring.bodies("register").len(), 1);
        match enough {
            true => assert!(shown.is_ok()),
            false => assert_eq!(shown.err(), Some(MeetError::TooFewVolunteers)),
        }
        // What one did hold is taken back.
        assert_eq!(ring.bodies("release").len(), usize::from(!enough));
    }
}

/// A second data centre beside the relay counts as near, and nobody goes there.
#[tokio::test]
async fn a_volunteer_is_near_the_relay_with_an_address_that_is_not_used() {
    let mut ring = Ring::of(vec![says(&held()); 3]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    let names = world.names.as_mut().unwrap();
    names.insert("relay.example".into(), vec![[9, 9, 9, 9].into()]);
    names
        .get_mut("v0.example")
        .unwrap()
        .push([9, 9, 9, 1].into());
    let mut link = home();
    link.relays = vec!["https://relay.example/".into()];
    let names = Names::default();
    let shown = ring.show_with(&link, &memory(), MINUTE, &names).await;
    let shown = shown.unwrap();
    assert!(!shown.relay_on_another_network());
    let asked = lock(&shown.held.asked);
    assert_eq!(asked.len(), 3);
    assert!(
        asked
            .values()
            .flatten()
            .all(|ip| *ip != IpAddr::from([9, 9, 9, 1]))
    );
}

/// An owner may put a password for the relay into its address.
#[tokio::test]
async fn no_volunteer_hears_a_secret_in_the_address_of_a_relay() {
    let ring = Ring::of(vec![says(&held()); 5]).await;
    let mut link = home();
    link.relays = [
        "https://a.example/?token=made-up",
        "https://a.example?token=made-up",
        "https://made-up:made-up@a.example/",
        "https://a.example/#made-up",
        "https://a.example/made-up",
        "https://b.example/",
    ]
    .map(str::to_owned)
    .into();
    let shown = ring
        .show_with(&link, &memory(), MINUTE, &Names::default())
        .await;
    shown.unwrap().close().await;
    let registered = ring.bodies("register");
    assert_eq!(registered.len(), HOLDERS);
    for body in &registered {
        let hint = read_hint(text(&body["hint"]), public).unwrap();
        assert_eq!(hint.relays, ["https://b.example/"]);
    }
    let heard = ring.heard.lock().unwrap();
    assert!(heard.iter().all(|(_, all)| !all.contains("made-up")));
}

#[tokio::test]
async fn three_volunteers_hold_the_hint_until_it_is_closed() {
    let ring = Ring::of(vec![says(&held()); 5]).await;
    let state = memory();
    let shown = ring.show(&state, MINUTE).await.unwrap();
    let code = shown.code();
    let registered = ring.bodies("register");
    assert_eq!(registered.len(), HOLDERS);
    let mut owners = HashSet::new();
    for body in &registered {
        assert_eq!(body["locator"].as_str(), code.locator());
        assert_eq!(text(&body["hint"]), write_hint(&home(), public).unwrap());
        assert!((1..=60).contains(&body["seconds"].as_u64().unwrap()));
        assert!(owners.insert(text(&body["owner"]).to_owned()));
    }
    // It reads as a person types it, and no volunteer or trace has the words.
    assert_eq!(&Code::parse_ring(code.expose()).unwrap(), code);
    let words = code.expose().splitn(4, '-').last().unwrap();
    assert!(!format!("{:?}", ring.heard).contains(words));
    assert_eq!(
        format!("{shown:?}"),
        format!("Shown(Code({}-***))", code.slot())
    );
    assert_eq!(shown.end(&state).unwrap(), None);
    shown.close().await;
    let released = ring.bodies("release");
    let again: HashSet<_> = released
        .iter()
        .map(|b| text(&b["owner"]).to_owned())
        .collect();
    assert_eq!(again, owners);
}

/// Two are enough, and the other two places are asked for each that is lost.
#[tokio::test]
async fn others_stand_in_for_volunteers_that_do_not_hold_it() {
    let busy = || says(&refuses("busy"));
    for (bad, works) in [(3, true), (4, false)] {
        let mut all = vec![busy(); bad];
        all.resize(5, says(&held()));
        let ring = Ring::of(all).await;
        let shown = ring.show(&memory(), MINUTE).await;
        match works {
            true => shown.unwrap().close().await,
            false => assert_eq!(shown.unwrap_err(), MeetError::TooFewVolunteers),
        }
        let asked = ring.bodies("register").len();
        assert!((HOLDERS..=PLACES).contains(&asked));
        assert_eq!(ring.bodies("release").len(), asked);
    }
}

/// A volunteer in the network of the relay gets the hint only if fewer than
/// three others hold it, and the app hears of it.
#[tokio::test]
async fn volunteers_in_other_networks_than_the_relay_come_first() {
    let mut link = home();
    link.relays = vec!["https://relay.example/".into()];
    let busy = || says(&refuses("busy"));
    // Five volunteers, and whether this one is a relay of the hint itself.
    for (others, itself, known, apart) in [
        (vec![says(&held()); 4], false, true, true),
        (vec![says(&held()); 4], true, true, true),
        // One of four is lost, so the last of the others stands in.
        (
            vec![busy(), says(&held()), says(&held()), says(&held())],
            false,
            true,
            true,
        ),
        // Too few others hold it. That goes on, and says so.
        (
            vec![busy(), busy(), busy(), says(&held())],
            false,
            true,
            false,
        ),
        // Nobody knows where the relay is.
        (vec![says(&held()); 4], false, false, false),
    ] {
        let mut all = vec![says(&held())];
        all.extend(others);
        let mut ring = Ring::of(all).await;
        let names = ring.volunteers.world.test.as_mut().unwrap();
        let names = names.names.as_mut().unwrap();
        // The first is at 5.6.0.1, and a name that is missing gets no answer.
        let relay = match itself {
            true => [9, 9, 9, 9],
            false => [5, 6, 0, 77],
        };
        if known {
            names.insert("relay.example".into(), vec![relay.into()]);
        }
        let mut link = link.clone();
        if itself {
            let url = ring.volunteers.entries.values();
            let url = url.map(|entry| &entry.url).find(|url| url.contains("v0."));
            link.relays = vec![url.unwrap().replace("v0", "V0")];
            names.insert("V0.example".into(), vec![relay.into()]);
        }
        let shown = ring
            .show_with(&link, &memory(), MINUTE, &Names::default())
            .await;
        let shown = shown.unwrap();
        assert_eq!(shown.relay_on_another_network(), apart);
        if known {
            assert_eq!(ring.asked().contains(&0), !apart);
        }
    }
    // Without a relay there is nothing to keep apart.
    let ring = Ring::of(vec![says(&held()); 3]).await;
    let shown = ring.show(&memory(), MINUTE).await.unwrap();
    assert!(shown.relay_on_another_network());
}

#[tokio::test]
async fn a_proxy_or_missing_relay_leaves_the_original_ranking_alone() {
    let proxy = "http://127.0.0.1:1/".parse().unwrap();
    let mut link = home();
    link.relays = vec![
        "https://v0.example/".into(),
        "https://missing.example/".into(),
    ];
    for names in [Names::new(&[], Some(&proxy)), Names::default()] {
        let ring = Ring::of(vec![says(&held()); 3]).await;
        let shown = ring
            .show_with(&link, &memory(), MINUTE, &names)
            .await
            .unwrap();
        assert!(!shown.relay_on_another_network());
        assert_eq!(ring.relays_looked_up().is_empty(), names.proxied);
        for (key, at) in &*lock(&shown.held.asked) {
            assert!(!shown.held.is_near(key, at));
        }
    }
}

#[tokio::test]
async fn a_listener_looks_up_one_relay_name_only_once_across_ports() {
    let mut ring = Ring::of(vec![says(&held()); 3]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    world
        .names
        .as_mut()
        .unwrap()
        .insert("relay.example".into(), vec![[9, 9, 9, 9].into()]);
    let mut link = home();
    link.relays = vec![
        "https://relay.example/".into(),
        "https://RELAY.example.:7443/".into(),
    ];
    let shown = ring
        .show_with(&link, &memory(), MINUTE, &Names::default())
        .await
        .unwrap();
    assert_eq!(ring.relays_looked_up(), ["relay.example"]);
    assert!(shown.relay_on_another_network());
}

/// Each answer counts at once, and a code gets no more volunteers than that.
#[tokio::test]
async fn a_silent_volunteer_does_not_undo_what_two_hold() {
    let ring = Ring::of(vec![says(&held()), says(&held()), Does::Nothing]).await;
    let since = Instant::now();
    ring.show(&memory(), MINUTE).await.unwrap();
    assert!(since.elapsed() < WITHIN + ONE);
    let ring = Ring::of(vec![says(&held())]).await;
    ring.show(&memory(), MINUTE).await.unwrap();
}

#[tokio::test]
async fn a_locator_that_is_taken_gives_way_to_a_new_code_three_times() {
    let ring = Ring::of(vec![says(&held()), says(&held()), says(&refuses("taken"))]).await;
    let error = ring.show(&memory(), MINUTE).await.unwrap_err();
    assert_eq!(error, MeetError::TooFewVolunteers);
    let locators = |kind| -> HashSet<String> {
        let bodies = ring.bodies(kind);
        bodies
            .iter()
            .map(|b| text(&b["locator"]).to_owned())
            .collect()
    };
    assert_eq!(locators("register").len(), CODES);
    assert_eq!(locators("register"), locators("release"));
}

/// Both sides hear of it within the time of a round and of one more request,
/// and neither asks anybody but the volunteers.
#[tokio::test]
async fn a_meeting_ends_in_time_when_every_volunteer_is_lost() {
    let all = [Lost::Gone, Lost::Silent, Lost::Nameless].map(async |lost| {
        let mut ring = Ring::of(vec![Does::Hold(hints("a=1.2.3.4:1")); PLACES]).await;
        let state = memory();
        let shown = ring.show(&state, MINUTE).await.unwrap();
        let names = Names::default();
        let code = shown.code();
        let found = ring.volunteers.find(code, &OWN, &names).await.unwrap();
        assert_eq!(found.peer, PEER);
        // The test volunteers answer any lookup. Check it was for the code they took.
        for request in ring.bodies("register").iter().chain(&ring.bodies("lookup")) {
            assert_eq!(request["locator"].as_str(), code.locator());
        }
        let heard = ring.asked().len();
        *lock(&ring.lost) = Some(lost);
        if lost == Lost::Nameless {
            let world = ring.volunteers.world.test.as_mut().unwrap();
            world.names = Some(HashMap::new());
        }

        let since = Instant::now();
        let error = ring.volunteers.find(code, &OWN, &names).await.unwrap_err();
        assert_eq!(error, MeetError::NotFound, "{lost:?}");
        assert!(
            since.elapsed() < WITHIN + Duration::from_millis(500),
            "{lost:?}"
        );
        // No try of the code was spent, and it can still be taken back.
        let key = format!("code-{}", code.slot());
        assert_eq!(state.get::<Value>(&key).unwrap().unwrap()["guesses"], 0);
        assert_eq!(shown.end(&state).unwrap(), None);
        let since = Instant::now();
        shown.close().await;
        assert!(since.elapsed() < 2 * ONE, "{lost:?}");

        let since = Instant::now();
        let error = ring.show(&state, MINUTE).await.unwrap_err();
        assert_eq!(error, MeetError::TooFewVolunteers, "{lost:?}");
        assert!(since.elapsed() < WITHIN + 2 * ONE, "{lost:?}");

        assert_eq!(ring.asked().len(), heard, "{lost:?}");
        assert_eq!(ring.relays_looked_up(), [] as [&str; 0]);
    });
    join_all(all).await;
}

/// The next second starts in 400 ms, so that an answer after 500 ms comes in it
/// and still has a second before the request gives up.
fn late_in_second(now: u64) -> Option<(u64, Instant)> {
    Some((now, Instant::now() - Duration::from_millis(600)))
}

#[tokio::test]
async fn a_registration_needs_time_left() {
    let ring = Ring::of(vec![says(&held())]).await;
    assert!(ring.show(&memory(), Duration::ZERO).await.is_err());
    assert!(ring.asked().is_empty());

    let released = json!({ "type": "x-rendezvous_held", "seconds": 0 });
    let ring = Ring::of(vec![says(&released)]).await;
    assert!(ring.show(&memory(), MINUTE).await.is_err());

    let mut ring = Ring::of(vec![says_after(500, &held())]).await;
    ring.volunteers.world.test.as_mut().unwrap().clock = late_in_second(NOW);
    assert!(ring.show(&memory(), Duration::from_secs(1)).await.is_err());
    assert_eq!(ring.bodies("release").len(), 1);
}

#[tokio::test]
async fn the_hint_goes_to_the_volunteers_of_the_next_bucket() {
    // The first answers arrive in the next bucket.
    let mut ring = Ring::of(vec![says_after(500, &held()); 3]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    world.clock = late_in_second(NOW + 299);
    let shown = ring.show(&memory(), MINUTE).await.unwrap();
    let end = Instant::now() + 3 * ONE;
    while ring.bodies("register").len() < 2 * HOLDERS {
        assert!(Instant::now() < end, "never registered again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Never beyond the end of the code.
    let last = ring.bodies("register").pop().unwrap();
    assert!(last["seconds"].as_u64().unwrap() < 60);
    shown.close().await;
}

#[tokio::test]
async fn a_listener_hears_why_its_code_ended() {
    let ring = Ring::of(vec![says(&held()); 3]).await;
    let state = memory();
    let shown = ring.show(&state, MINUTE).await.unwrap();
    let slot = shown.code().slot();
    for _ in 0..3 {
        assert_eq!(shown.end(&state).unwrap(), None);
        assert!(state.admit(slot).unwrap().is_some());
    }
    let end = shown.end(&state).unwrap().unwrap();
    assert_eq!(end, CodeEnd::Guessed);
    assert!(end.to_string().contains("make a new one"));

    let shown = ring.show(&state, MINUTE).await.unwrap();
    let admitted = state.admit(shown.code().slot()).unwrap().unwrap();
    assert!(state.redeem(&admitted).unwrap());
    assert_eq!(shown.end(&state).unwrap(), Some(CodeEnd::Used));

    let shown = ring.show(&state, Duration::from_secs(1)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(shown.end(&state).unwrap(), Some(CodeEnd::RanOut));
}

/// Four good volunteers and eleven whose names never get an answer: each group
/// of five has one of those, and no group fills the places.
async fn with_names_that_hang(good: Does) -> Ring {
    let mut ring = Ring::of(vec![good; NAMES]).await;
    let world = ring.volunteers.world.test.as_mut().unwrap();
    let names = world.names.as_mut().unwrap();
    names.retain(|name, _| {
        ["v0.", "v1.", "v2.", "v3."]
            .iter()
            .any(|v| name.starts_with(v))
    });
    ring
}

#[tokio::test]
async fn names_that_never_answer_do_not_cost_the_volunteers_that_were_found() {
    let ring = with_names_that_hang(says(&hints("a=1.2.3.4:4000"))).await;
    assert_eq!(ring.find().await.unwrap().peer, PEER);
    assert_eq!(ring.asked(), [0, 1, 2, 3]);
    let ring = with_names_that_hang(says(&held())).await;
    ring.show(&memory(), MINUTE).await.unwrap();
    assert_eq!(ring.bodies("register").len(), HOLDERS);
}

// --- the directory of a group ---

fn group() -> Value {
    vectors()["directory"].take()
}

#[test]
fn the_address_of_a_directory() {
    let all = group();
    let access = text(&all["access"]);
    for case in all["addresses"].as_array().unwrap() {
        let address = text(&case["address"]);
        let read = directory_address(address).map(|(host, port, _)| json!([host, port]));
        let wanted = [&case["host"], &case["port"]];
        let wanted = wanted[0].is_string().then(|| json!(wanted));
        assert_eq!(read, wanted, "{address:?}");
        match Volunteers::directory(address, access, &[]) {
            Ok(made) => assert_eq!(format!("{made:?}"), "Volunteers(directory)"),
            Err(error) => {
                assert!(wanted.is_none(), "{address:?}");
                assert_eq!(error, MeetError::BadDirectory);
                assert!(!format!("{error} {error:?}").contains("made-up"));
            }
        }
    }
}

#[test]
fn a_directory_needs_a_whole_token_and_repeats_none() {
    let fine = "a1".repeat(32);
    let url = "https://meet.example/";
    for wrong in [
        "",
        &fine[1..],
        &format!("{fine}0"),
        &fine.to_uppercase(),
        &format!("{fine}\n"),
    ] {
        let error = Volunteers::directory(url, wrong, &[]).unwrap_err();
        assert_eq!(error, MeetError::BadDirectory);
        assert!(wrong.is_empty() || !format!("{error} {error:?}").contains(wrong));
    }
    let error = Volunteers::directory(url, &fine, b"no certificate").unwrap_err();
    assert_eq!(error, MeetError::BadDirectory);
}

#[test]
fn a_policy_says_who_may_be_asked() {
    use crate::v2::RoutePolicy;

    let all = group();
    let access = text(&all["access"]);
    let directory = |url| Volunteers::directory(url, access, &[]).unwrap();
    for case in all["policies"].as_array().unwrap() {
        let policy: RoutePolicy = serde_json::from_value(case["policy"].clone()).unwrap();
        let (lookup, dns) = (policy.permissions().public_lookup, case["dns"] == true);
        for (who, name) in [
            (Volunteers::new(&[]), "volunteers"),
            (directory("https://meet.example/"), "by_name"),
            (directory("https://192.168.1.4/"), "by_address"),
            (directory("https://[fd00::4]/"), "by_address"),
        ] {
            let may = who.allowed(lookup, dns).is_ok();
            assert_eq!(json!(may), case[name], "{case} {name}");
        }
    }
}

/// Answers every question for an IPv4 address with 192.168.1.4, and counts.
async fn dns() -> (SocketAddr, Arc<AtomicUsize>) {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let (at, asked) = (socket.local_addr().unwrap(), Arc::new(AtomicUsize::new(0)));
    let count = asked.clone();
    tokio::spawn(async move {
        let mut question = [0; 512];
        while let Ok((len, from)) = socket.recv_from(&mut question).await {
            count.fetch_add(1, Ordering::Relaxed);
            // The one name ends with a zero byte, and its type and class follow.
            let end = 12 + question[12..len].iter().position(|b| *b == 0).unwrap() + 5;
            let v4 = question[end - 3] == 1;
            let mut answer = question[..end].to_vec();
            answer[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, v4.into(), 0, 0, 0, 0]);
            if v4 {
                answer.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 9, 0, 4, 192, 168, 1, 4]);
            }
            let _ = socket.send_to(&answer, from).await;
        }
    });
    (at, asked)
}

#[tokio::test]
async fn what_a_policy_leaves_of_a_hint() {
    let list = crate::Private {
        lookup: vec!["dns://192.0.2.1".parse().unwrap()],
        ..Default::default()
    };
    for case in group()["hints"].as_array().unwrap() {
        let name = text(&case["name"]);
        let Some(mut link) = read_hint(text(&case["hint"]), public) else {
            assert!(case["left"].is_null() && case["taken"] == false, "{name}");
            continue;
        };
        let own = case["own"].as_array().unwrap().iter();
        let own: Arc<[iroh::RelayUrl]> = own.map(|url| text(url).parse().unwrap()).collect();
        let mut names = Names::default();
        if case["relays"] == false {
            names = names.without_relays();
        }
        if case["policy"] == "private_only" {
            let none = crate::Private::default();
            names = names.private(&own, if case["dns"] == true { &list } else { &none });
        }
        link.relays.retain(|relay| names.may_use(relay));
        assert_eq!(json!([link.relays, link.addrs]), case["left"], "{name}");
        // What is checked then is the same for every policy, with a resolver of this test.
        let ring = Ring::of(Vec::new()).await;
        let mut world = ring.volunteers.world.clone();
        let found = case["addresses"].as_object().unwrap().iter();
        let found =
            found.map(|(name, at)| (name.clone(), serde_json::from_value(at.clone()).unwrap()));
        world.test.as_mut().unwrap().names = Some(found.collect());
        let checked = Names::default().check(&link.relays, &world).await;
        let some = !link.relays.is_empty() || !link.addrs.is_empty();
        assert_eq!(json!(some && checked.is_ok()), case["taken"], "{name}");
        let looked_up = world.test.unwrap().looked_up.lock().unwrap().clone();
        assert_eq!(json!(looked_up), case["looked_up"], "{name}");
    }
}

/// What a caller with these `names` takes of a hint with a relay and an address.
async fn taken_from_a_directory(names: &Names, ip: Option<&str>) -> (Value, Vec<String>) {
    let does = says(&hints("r=https://home.example/&a=1.2.3.4:4000"));
    let ring = Ring::of(vec![does]).await;
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    let found = ring.directory(ip).find(&code, &OWN, names).await;
    let taken = found.map(|link| json!([link.relays, link.addrs]));
    let world = ring.volunteers.world.test.as_ref().unwrap();
    let looked_up = world.looked_up.lock().unwrap().clone();
    (json!(taken.map_err(|e| e.to_string())), looked_up)
}

#[tokio::test]
async fn a_caller_without_relays_looks_up_none_of_a_hint() {
    let names = Names::default().without_relays();
    let (taken, looked_up) = taken_from_a_directory(&names, None).await;
    assert_eq!(looked_up, ["v0.example"]);
    assert_eq!(taken, json!({ "Ok": [[], ["1.2.3.4:4000"]] }));
}

#[tokio::test]
async fn a_private_caller_asks_its_dns_for_no_relay_off_its_list() {
    let (at, asked) = dns().await;
    let list = crate::Private {
        lookup: vec![format!("dns://{at}").parse().unwrap()],
        ..Default::default()
    };
    let own = Arc::from(["https://own.example/".parse().unwrap()]);
    let names = Names::default().private(&own, &list);
    let (taken, looked_up) = taken_from_a_directory(&names, Some("127.0.0.1")).await;
    assert_eq!((asked.load(Ordering::Relaxed), looked_up.len()), (0, 0));
    assert_eq!(taken, json!({ "Ok": [[], ["1.2.3.4:4000"]] }));
}

const ACCESS: &str = "0404040404040404040404040404040404040404040404040404040404040404";

impl Ring {
    /// The first of these is the directory of a group, and the others are
    /// volunteers that could be asked. By its name, or else by `ip`.
    fn directory(&self, ip: Option<&str>) -> Volunteers {
        let first = SecretKey::from_bytes(&[1; 32]);
        let url = &self.volunteers.entries[first.public().as_bytes()].url;
        let url = url.replace("v0.example", ip.unwrap_or("v0.example"));
        let mut made = Volunteers::directory(&url, ACCESS, &[]).unwrap();
        made.world = self.volunteers.world.clone();
        made
    }

    fn looked_up(&self) -> usize {
        let test = self.volunteers.world.test.as_ref().unwrap();
        test.looked_up.lock().unwrap().len()
    }
}

#[tokio::test]
async fn a_group_asks_its_directory_and_no_volunteer() {
    let does = Does::Hold(hints("a=1.2.3.4:4000"));
    let ring = Ring::of(vec![does; 4]).await;
    let mut group = ring.directory(None);
    // A person entered it, so it may be at home.
    let world = group.world.test.as_mut().unwrap();
    let private = vec!["192.168.1.4".parse().unwrap()];
    world
        .names
        .as_mut()
        .unwrap()
        .insert("v0.example".into(), private);
    let (state, names) = (memory(), Names::default());
    let shown = group.show(&home_link(), &state, &OWN, MINUTE, &names).await;
    let shown = shown.unwrap();
    assert!(!shown.relay_on_another_network());
    assert_eq!(
        group.find(shown.code(), &OWN, &names).await.unwrap().peer,
        PEER
    );
    shown.close().await;
    assert_eq!(ring.asked(), [0, 0, 0]);
    for kind in ["register", "lookup", "release"] {
        let bodies = ring.bodies(kind);
        assert!(bodies.len() == 1 && bodies[0]["access"] == ACCESS, "{kind}");
    }
    // The other way round, with the directory in reach.
    let others = Ring::of(vec![Does::Hold(hints("a=1.2.3.4:4000")); 4]).await;
    let mut volunteers = others.volunteers.clone();
    let first = SecretKey::from_bytes(&[1; 32]);
    volunteers.entries.remove(first.public().as_bytes());
    let shown = volunteers.show(&home(), &state, &OWN, MINUTE, &names).await;
    let shown = shown.unwrap();
    volunteers.find(shown.code(), &OWN, &names).await.unwrap();
    shown.close().await;
    assert!(!others.asked().contains(&0));
    let heard = others.heard.lock().unwrap();
    assert!(!heard.is_empty() && heard.iter().all(|(_, all)| !all.contains("access")));
}

fn home_link() -> Link {
    let mut link = home();
    link.relays = vec!["https://relay.example/".into()];
    link
}

#[tokio::test]
async fn a_directory_that_is_no_help_ends_the_meeting() {
    let redirect = "HTTP/1.1 302 Found\r\nlocation: https://v1.example/\r\n\r\n";
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    for (does, showing, finding) in [
        (
            says(&refuses("denied")),
            MeetError::Denied,
            MeetError::Denied,
        ),
        (says(&refuses("busy")), MeetError::Busy, MeetError::Busy),
        (
            says(&refuses("taken")),
            MeetError::Taken,
            MeetError::NoAnswer,
        ),
        (
            Does::Say(Duration::ZERO, redirect.into()),
            MeetError::NoAnswer,
            MeetError::NoAnswer,
        ),
        (Does::Nothing, MeetError::NoAnswer, MeetError::NoAnswer),
        (
            says(&refuses("unknown")),
            MeetError::NoAnswer,
            MeetError::Unknown,
        ),
        (
            says(&refuses("crowded")),
            MeetError::NoAnswer,
            MeetError::Crowded,
        ),
    ] {
        let good = says(&hints("a=1.2.3.4:4000"));
        let ring = Ring::of(vec![does, good.clone(), good]).await;
        let (group, names) = (ring.directory(None), Names::default());
        let found = group.find(&code, &OWN, &names).await.unwrap_err();
        let shown = group.show(&home(), &memory(), &OWN, MINUTE, &names).await;
        if showing == MeetError::Taken {
            assert_eq!(ring.bodies("register").len(), CODES);
        }
        assert_eq!((shown.unwrap_err(), &found), (showing, &finding));
        assert!(!found.to_string().contains(ACCESS));
        assert!(ring.asked().iter().all(|n| *n == 0) && !ring.asked().is_empty());
    }
}

#[tokio::test]
async fn losing_the_directory_on_renewal_ends_only_that_code() {
    let mut ring = Ring::of(vec![says(&held())]).await;
    ring.volunteers.world.test.as_mut().unwrap().clock = late_in_second(NOW + 299);
    let state = memory();
    let group = ring.directory(None);
    let shown = group
        .show(&home(), &state, &OWN, MINUTE, &Names::default())
        .await
        .unwrap();
    *lock(&ring.lost) = Some(Lost::Gone);
    let other = state
        .open_code(X_SHORT_CODE, MINUTE, &HashSet::new())
        .unwrap();
    let end = Instant::now() + 3 * ONE;
    while shown.end(&state).unwrap().is_none() {
        assert!(Instant::now() < end, "never ended the meeting");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(shown.end(&state).unwrap(), Some(CodeEnd::DirectoryLost));
    assert!(state.admit(shown.code().slot()).unwrap().is_none());
    assert!(state.admit(other.slot()).unwrap().is_some());
    shown.close().await;
}

/// Each way a node may be set up, each place and each side. Where a policy
/// says yes the same counters move, so their zeros mean something.
#[tokio::test]
async fn a_policy_is_checked_before_any_name_or_request() {
    use crate::v2::RoutePolicy;
    use crate::{Node, NodeOptions};

    let (server, questions) = dns().await;
    let code = Code::parse_ring("417-829-361-abandon-zebra-useful").unwrap();
    let all = group();
    for case in all["policies"].as_array().unwrap() {
        let policy: RoutePolicy = serde_json::from_value(case["policy"].clone()).unwrap();
        let mut options = NodeOptions {
            internet: true,
            route_policy: policy,
            // A node under `local_only` can't even be made for a meeting.
            meeting: policy != RoutePolicy::LocalOnly,
            ..NodeOptions::default()
        };
        if case["dns"] == true {
            options.private.lookup = vec![crate::Lookup::Dns {
                server,
                domain: None,
            }];
        }
        let node = Node::start(options).await.unwrap();
        for (place, by) in [
            ("volunteers", None),
            ("by_name", None),
            ("by_address", Some("127.0.0.1")),
        ] {
            for side in ["find", "show"] {
                let ring = Ring::of(vec![says(&refuses("unknown")); 3]).await;
                let whom = match place {
                    "volunteers" => ring.volunteers.clone(),
                    _ => ring.directory(by),
                };
                questions.store(0, Ordering::Relaxed);
                let error = match side {
                    "find" => node.find_code(&code, &whom).await.unwrap_err(),
                    _ => match node.show_code(&memory(), &whom, MINUTE).await {
                        // This computer may have no public address to show. With
                        // one, the same node goes on.
                        Err(MeetError::NoWay) => {
                            let (own, names) = node.may_meet(&whom).unwrap();
                            let (link, state) = (home(), memory());
                            let shown = whom.show(&link, &state, &own, MINUTE, names);
                            shown.await.unwrap_err()
                        }
                        shown => shown.unwrap_err(),
                    },
                };
                let asked = questions.load(Ordering::Relaxed);
                let counts = (ring.looked_up(), asked, ring.asked().len());
                let what = format!("{case} {place} {side}: {error}, {counts:?}");
                let own_dns = case["dns"] == true;
                if case[place] == false {
                    let wanted = match (policy, place) {
                        (RoutePolicy::PrivateOnly, "by_name") => MeetError::NoDns,
                        _ => MeetError::NotAllowed,
                    };
                    assert_eq!((&error, counts), (&wanted, (0, 0, 0)), "{what}");
                } else if place == "by_address" {
                    assert_eq!((counts.0, counts.1), (0, 0), "{what}");
                    assert!(counts.2 > 0, "{what}");
                } else {
                    assert_eq!((counts.0 > 0, asked > 0), (!own_dns, own_dns), "{what}");
                    assert!(counts.2 > 0, "{what}");
                }
            }
        }
        node.close().await;
    }
}
