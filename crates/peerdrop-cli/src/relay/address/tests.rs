#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Mutex;

use clap::Parser;

use super::super::list::World;
use super::super::router::tests::Fake;
use super::super::{RelayCommand, run_relay};
use super::*;
use crate::home::Home;

#[path = "../../../../peerdrop/tests/acme/mod.rs"]
mod acme;

use acme::{Ca, look};

/// Public in form only. Everything here stays on this computer: the router,
/// the authority, and the connection it makes to check the address.
const ADDRESS: &str = "9.9.9.9";
const NEW: &str = "9.9.9.10";

#[derive(Debug, Parser)]
struct Line {
    #[command(subcommand)]
    command: RelayCommand,
}

struct Place {
    ca: Ca,
    fake: Fake,
    dir: tempfile::TempDir,
    /// What tells the router from others.
    router: Arc<Mutex<Seen>>,
    port: u16,
    /// Lets it also tell devices their address, on any two free ports.
    discovers: bool,
    /// The TCP and UDP ports of a relay that does.
    ports: Arc<Mutex<Option<(u16, u16)>>>,
    /// Seconds between two looks at the router.
    renew_every: u64,
    /// The events it told, and whether the status was there by then.
    said: Arc<Mutex<Vec<(String, bool)>>>,
}

fn known(router: &str) -> Seen {
    Seen::Known(router.to_owned())
}

type Ended = tokio::task::JoinHandle<Result<Reply>>;

impl Place {
    async fn new() -> Self {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = free.local_addr().unwrap();
        let ca = Ca::start();
        ca.told().target = Some(at);
        Self {
            ca,
            fake: Fake::new(vec![]).await,
            dir: tempfile::tempdir().unwrap(),
            router: Arc::new(Mutex::new(known("a"))),
            port: at.port(),
            discovers: false,
            ports: Arc::default(),
            renew_every: 1,
            said: Arc::default(),
        }
    }

    fn run(&self, more: &[&str]) -> Ended {
        let port = if self.discovers { 0 } else { self.port }.to_string();
        let mut line = vec!["relay", "run", "--bind", "127.0.0.1", "--port", &port];
        if !self.discovers {
            line.push("--no-address-discovery");
        }
        line.extend(more);
        let RelayCommand::Run(args) = Line::try_parse_from(line).unwrap().command else {
            unreachable!()
        };
        let (router, fake, ca) = (self.router.clone(), self.fake.clone(), self.ca.clone());
        let (said, note) = (self.said.clone(), self.file("status.json"));
        let (discovers, ports) = (self.discovers, self.ports.clone());
        let around = Around {
            authority: Some(Authority::Other {
                directory: format!("{}/directory", self.ca.url),
                roots: Vec::new(),
            }),
            route: Some(self.fake.route()),
            router: Arc::new(move || {
                // The relay asks this after it opened its ports and before it orders.
                if let (true, Some(tcp), Some(udp)) =
                    (discovers, fake.inside("TCP"), fake.inside("UDP"))
                {
                    *ports.lock().unwrap() = Some((tcp, udp));
                    ca.told().target = Some(([127, 0, 0, 1], tcp).into());
                }
                router.lock().unwrap().clone()
            }),
            renew_every: self.renew_every,
            say: Arc::new(move |event, _| {
                said.lock().unwrap().push((event.to_owned(), note.exists()));
            }),
        };
        let home = self.dir.path().to_owned();
        tokio::spawn(async move {
            let home = Home::open(Some(home)).unwrap();
            run_relay(&home, *args, &around).await
        })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("relay").join(name)
    }

    fn status(&self) -> Value {
        let text = std::fs::read(self.file("status.json")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    async fn until(&self, what: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..300 {
            let status = self.status();
            if what(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("it did not happen: {}", self.status());
    }

    async fn valid(&self) -> Value {
        self.until(|s| s["certificate"]["state"] == "valid").await
    }

    async fn stop(&self, relay: Ended) {
        std::fs::write(self.file("stop"), "").unwrap();
        relay.await.unwrap().unwrap();
        self.is_closed().await;
    }

    /// Neither this computer nor the router keeps a port open.
    async fn is_closed(&self) {
        let at: SocketAddr = ([127, 0, 0, 1], self.port).into();
        assert!(tokio::net::TcpStream::connect(at).await.is_err());
        assert_eq!(self.fake.entries(), []);
    }

    async fn shown(&self, ip: &str) -> Option<Vec<u8>> {
        let (at, ip) = (([127, 0, 0, 1], self.port).into(), ip.parse().unwrap());
        tokio::task::spawn_blocking(move || look(at, ip, None))
            .await
            .unwrap()
    }

    fn orders(&self) -> Vec<String> {
        let told = self.ca.told();
        let name = |one: &Value| one["identifiers"][0]["value"].as_str().unwrap().to_owned();
        told.orders.iter().map(name).collect()
    }

    fn requests(&self) -> usize {
        self.ca.told().asked.len()
    }
}

async fn refused(relay: Ended) -> (String, String) {
    // A relay that runs although it should refuse would never end.
    let ended = tokio::time::timeout(Duration::from_secs(60), relay).await;
    let reply = ended.expect("the relay runs on").unwrap().unwrap_err();
    (reply.reason().unwrap().to_owned(), reply.line())
}

const YES: [&str; 3] = ["--address", ADDRESS, "--publish-address"];

#[tokio::test(flavor = "multi_thread")]
async fn without_a_yes_nothing_is_asked_and_nothing_opens() {
    let place = Place::new().await;
    assert!(Line::try_parse_from(["relay", "run", "--publish-address"]).is_err());
    let (_, test) = refused(place.run(&["--address", ADDRESS, "--acme-staging"])).await;
    assert!(test.contains(r#""--acme-staging""#), "{test}");
    let (reason, line) = refused(place.run(&["--address", ADDRESS, "--save"])).await;
    assert_eq!(reason, "usage");
    for part in [
        "public log for good",
        "If your address changes later at this router, each new one is published for good too",
        "an agent or a script must ask them first",
        r#""needs":["approval"]"#,
        "--publish-address",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    // Nor for an address that is not public, whatever was agreed.
    let private = ["--address", "192.168.1.5", "--publish-address"];
    assert_eq!(refused(place.run(&private)).await.0, "usage");
    assert_eq!(place.requests(), 0);
    place.is_closed().await;
    assert!(!place.file("address-acme").exists());
    assert!(!place.file("settings.json").exists());
    // A saved test service must be explicit when the person gives fresh approval.
    std::fs::write(place.file("settings.json"), r#"{"acme_staging":true}"#).unwrap();
    let (_, line) = refused(place.run(&["--address", NEW])).await;
    let reply: Value = serde_json::from_str(&line).unwrap();
    let message = reply["message"].as_str().unwrap();
    let flags = "--publish-address --acme-staging";
    assert!(message.contains(flags), "{message}");
    assert!(reply["next"][0].as_str().unwrap().contains(flags));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_gets_its_certificate_and_closes_its_port_at_the_end() {
    let place = Place::new().await;
    let relay = place.run(&[&YES[..], &["--save"]].concat());
    let status = place.valid().await;
    assert_eq!(status["reached_by"], "address_lets_encrypt");
    assert_eq!(status["certificate"]["address_changes"], 0);
    assert_eq!(place.fake.entries().len(), 1);
    assert!(place.shown(ADDRESS).await.is_some());
    // The status names no address and no router, and holds no secret.
    let text = status.to_string();
    for secret in [ADDRESS, "PRIVATE", "\"a\"", "://"] {
        assert!(!text.contains(secret), "{text}");
    }
    place.stop(relay).await;
    for name in ["address-acme", "address-acme/yes.json"] {
        assert!(peerdrop::owner_only::is_private(&place.file(name)).unwrap());
    }
    // The saved yes is enough for the next run, which orders nothing.
    let relay = place.run(&[]);
    place.valid().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS]);
    // It is for this address only, and not for another that is typed.
    let (reason, line) = refused(place.run(&["--address", NEW])).await;
    assert!(reason == "usage" && line.contains(NEW), "{line}");
    assert_eq!(place.orders(), [ADDRESS]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_certificate_that_fails_closes_the_port_and_waits() {
    let place = Place::new().await;
    let target = place.ca.told().target.take();
    let (reason, line) = refused(place.run(&YES)).await;
    assert_eq!(reason, "certificate_failed");
    assert!(line.contains(r#""problem":"not_proven""#), "{line}");
    place.is_closed().await;
    place.ca.told().refuses = Some(("malformed", 400, "0"));
    let requests = place.requests();
    for _ in 0..3 {
        let (reason, line) = refused(place.run(&YES)).await;
        assert_eq!(reason, "certificate_failed");
        assert!(line.contains(r#""retry_in_s":3"#), "{line}");
        assert!(!line.contains("SECRET-TEXT"), "{line}");
    }
    assert_eq!(place.requests(), requests, "it waits");
    assert_eq!(place.fake.entries(), []);
    place.ca.told().target = target;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_address_at_the_same_router_gets_a_certificate() {
    let place = Place::new().await;
    let relay = place.run(&[&YES[..], &["--save"]].concat());
    place.valid().await;
    let first = place.shown(ADDRESS).await.unwrap();
    place.fake.moves_to(NEW);
    let changed = |s: &Value| s["certificate"]["address_changes"] == 1;
    let status = place.until(changed).await;
    assert_eq!(status["certificate"]["state"], "valid", "{status}");
    assert_eq!(place.orders(), [ADDRESS, NEW]);
    assert_ne!(place.shown(NEW).await.unwrap(), first);
    place.stop(relay).await;
    let told = [("ready".to_owned(), true), ("moved".to_owned(), true)];
    assert_eq!(*place.said.lock().unwrap(), told, "the status comes first");
    // The next run knows the new address. It can also change in between.
    let relay = place.run(&[]);
    place.valid().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS, NEW]);
    place.fake.moves_to("9.9.9.11");
    let relay = place.run(&[]);
    place.valid().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS, NEW, "9.9.9.11"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_address_inside_and_outside_at_once_moves_the_relay() {
    let place = Place::new().await;
    let relay = place.run(&YES);
    place.valid().await;
    place.fake.restarts(NEW);
    let moved = |s: &Value| s["certificate"]["address_changes"] == 1;
    let status = place.until(moved).await;
    assert_eq!(status["port_mapping"], "router", "{status}");
    assert!(place.fake.inside("TCP").is_some());
    assert_eq!(place.orders(), [ADDRESS, NEW]);
    place.stop(relay).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_or_an_unknown_router_needs_a_new_yes() {
    let cases = [
        (known("b"), true),
        (known("b"), false),
        (Seen::Unclear, true),
        (Seen::Unclear, false),
    ];
    let cases = cases.map(|(router, moves)| async move {
        // While it runs.
        let place = Place::new().await;
        let relay = place.run(&[&YES[..], &["--save"]].concat());
        place.valid().await;
        assert_eq!(place.fake.changes(), ["add"]);
        *place.router.lock().unwrap() = router.clone();
        if moves {
            place.fake.moves_to(NEW);
        }
        let (reason, line) = refused(relay).await;
        assert_eq!(reason, "new_yes_needed");
        let reply: Value = serde_json::from_str(&line).unwrap();
        if router != Seen::Unclear {
            assert_eq!(reply["next_steps"][0]["needs"], json!(["IPV4", "approval"]));
        } else {
            assert!(reply.get("next_steps").is_none());
        }
        place.is_closed().await;
        // And at the next start.
        let requests = place.requests();
        assert_eq!(refused(place.run(&[])).await.0, "new_yes_needed");
        assert_eq!(place.requests(), requests);
        assert_eq!(place.orders(), [ADDRESS]);
        place.is_closed().await;
        assert_eq!(place.fake.changes(), ["delete"]);
    });
    n0_future::join_all(cases).await;
    // A new yes counts for the new place.
    let place = Place::new().await;
    let relay = place.run(&YES);
    place.valid().await;
    place.stop(relay).await;
    *place.router.lock().unwrap() = known("b");
    place.fake.moves_to(NEW);
    let relay = place.run(&["--address", NEW, "--publish-address"]);
    place.valid().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS, NEW]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_router_that_nobody_can_recognise_gets_no_relay() {
    let place = Place::new().await;
    *place.router.lock().unwrap() = Seen::Unclear;
    // At one such router and then at another, they would look the same.
    for more in [&["--save"][..], &["--no-port-mapping"]] {
        let (reason, line) = refused(place.run(&[&YES[..], more].concat())).await;
        assert_eq!(reason, "new_yes_needed");
        assert!(line.contains("cannot be recognised"), "{line}");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply.get("next").is_none() && reply.get("next_steps").is_none());
        place.is_closed().await;
    }
    // Nor does one that nobody has seen yet.
    *place.router.lock().unwrap() = Seen::Nobody;
    assert_eq!(refused(place.run(&YES)).await.0, "new_yes_needed");
    assert!(!place.file("address-acme").exists());
    assert_eq!(place.fake.changes(), [""; 0]);
    assert_eq!(place.requests(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newly_identified_router_cannot_inherit_an_earlier_certificate() {
    let place = Place::new().await;
    let relay = place.run(&YES);
    place.valid().await;
    place.stop(relay).await;
    *place.router.lock().unwrap() = Seen::Unclear;
    assert_eq!(refused(place.run(&YES)).await.0, "new_yes_needed");
    *place.router.lock().unwrap() = known("b");
    place.fake.moves_to(NEW);
    assert_eq!(refused(place.run(&YES)).await.0, "other_address");
    assert_eq!(place.orders(), [ADDRESS]);
    place.is_closed().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_cap_defers_the_first_order() {
    let place = Place::new().await;
    std::fs::create_dir_all(place.file("")).unwrap();
    let usage = json!({"period": acme::now() / 86400, "bytes": 100});
    std::fs::write(place.file("usage.json"), usage.to_string()).unwrap();
    let relay = place.run(&[&YES[..], &["--cap", "100", "--cap-period", "day", "--save"]].concat());
    place.until(|s| s["carries"] == false).await;
    place.stop(relay).await;
    assert_eq!(place.requests(), 0);
    let relay = place.run(&["--cap", "none"]);
    place.valid().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_the_router_does_not_have_is_not_published() {
    let place = Place::new().await;
    let wrong = ["--address", NEW, "--publish-address"];
    let (reason, line) = refused(place.run(&wrong)).await;
    assert_eq!(reason, "other_address");
    assert!(line.contains(ADDRESS), "{line}");
    assert_eq!(place.requests(), 0);
    place.is_closed().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_renewal_shows_in_the_status_and_the_relay_goes_on() {
    let place = Place::new().await;
    // Past half of its time from the start, so the next look renews it.
    place.ca.told().life = (100, 60);
    let relay = place.run(&YES);
    place.valid().await;
    place.ca.told().refuses = Some(("rateLimited", 429, "7200"));
    let failed = |s: &Value| s["certificate"]["state"] == "renewal_failed";
    let status = place.until(failed).await;
    assert_eq!(status["certificate"]["problem"], "rate_limited");
    let wait = status["certificate"]["retry_in_s"].as_u64().unwrap();
    assert!((7100..=7200).contains(&wait), "{status}");
    assert!(place.shown(ADDRESS).await.is_some());
    place.stop(relay).await;
}

impl Place {
    fn sees(&self, router: Seen) {
        *self.router.lock().unwrap() = router;
    }

    async fn waits(&self) -> Value {
        self.until(|s| s["waiting_for"] == "router").await
    }

    async fn runs(&self) {
        self.until(|s| s["port_mapping"] == "router").await;
    }

    fn events(&self) -> Vec<String> {
        let said = self.said.lock().unwrap();
        said.iter().map(|(event, _)| event.clone()).collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_router_comes_back_and_the_relay_with_it() {
    let place = Place::new().await;
    let relay = place.run(&[&YES[..], &["--save"]].concat());
    place.valid().await;
    place.sees(Seen::Nobody);
    let status = place.waits().await;
    assert_eq!(status["certificate"]["state"], "valid", "{status}");
    assert!(!status.to_string().contains("\"a\""), "{status}");
    place.is_closed().await;
    // It may have another address already, which nobody asks for yet.
    place.fake.moves_to(NEW);
    let requests = place.requests();
    place.fake.changes();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        (place.requests(), place.fake.changes().len()),
        (requests, 0)
    );
    place.sees(known("a"));
    place.runs().await;
    assert_eq!(place.events(), ["ready", "waiting", "moved"]);
    assert_eq!(place.orders(), [ADDRESS, NEW]);
    // The address stays the next time.
    place.sees(Seen::Nobody);
    place.waits().await;
    place.sees(known("a"));
    place.runs().await;
    assert_eq!(place.events()[3..], ["waiting", "ready"]);
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS, NEW]);

    // The computer can be up before the router. This is what a service runs.
    place.sees(Seen::Nobody);
    let relay = place.run(&[]);
    place.waits().await;
    place.is_closed().await;
    place.sees(known("a"));
    place.runs().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS, NEW]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_that_waits_takes_no_other_router_and_can_stop() {
    let cases = [None, Some(known("b")), Some(Seen::Unclear)];
    let cases = cases.map(|then| async move {
        let place = Place::new().await;
        let relay = place.run(&[&YES[..], &["--save"]].concat());
        place.valid().await;
        place.sees(Seen::Nobody);
        place.waits().await;
        place.fake.moves_to(NEW);
        let requests = place.requests();
        place.fake.changes();
        match then {
            Some(other) => {
                place.sees(other);
                assert_eq!(refused(relay).await.0, "new_yes_needed");
                // A yes that comes with the start is not for a router that
                // answers only later.
                place.sees(Seen::Nobody);
                let relay = place.run(&YES);
                place.waits().await;
                place.sees(known("b"));
                assert_eq!(refused(relay).await.0, "new_yes_needed");
            }
            None => {
                let stopped = Files(place.file("")).stop().await.unwrap();
                assert_eq!(stopped, (true, true));
                relay.await.unwrap().unwrap();
            }
        }
        place.is_closed().await;
        assert!(place.fake.changes().is_empty());
        assert_eq!(place.requests(), requests);
        assert!(!place.file("status.json").exists());
    });
    n0_future::join_all(cases).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_router_that_is_back_can_take_a_while_to_open_the_port() {
    let place = Place::new().await;
    let relay = place.run(&YES);
    place.valid().await;
    place.sees(Seen::Nobody);
    place.waits().await;
    // It has no address of its provider yet.
    place.fake.moves_to("0.0.0.0");
    place.sees(known("a"));
    place.until(|s| s["port_mapping"] == "carrier_nat").await;
    place.fake.moves_to(ADDRESS);
    place.runs().await;
    assert_eq!(place.events(), ["ready", "waiting", "ready"]);
    place.stop(relay).await;
    // The same at a start without a person, such as that of a service.
    let place = Place::new().await;
    let relay = place.run(&[&YES[..], &["--save"]].concat());
    place.valid().await;
    place.stop(relay).await;
    place.fake.moves_to("0.0.0.0");
    let relay = place.run(&[]);
    place.until(|s| s["port_mapping"] == "carrier_nat").await;
    place.is_closed().await;
    place.fake.moves_to(ADDRESS);
    place.runs().await;
    place.stop(relay).await;
    assert_eq!(place.orders(), [ADDRESS]);
}

/// The rule outlasts a router that only this computer did not see.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_stays_is_named_and_goes_when_it_can() {
    let place = Place::new().await;
    // It gives every rule a name of its own.
    place.fake.renames();
    let relay = place.run(&[&YES[..], &["--save"]].concat());
    place.valid().await;
    place.fake.clings(Some(("TCP", true)));
    place.sees(Seen::Nobody);
    place.waits().await;
    assert_eq!(place.fake.entries().len(), 1);
    place.sees(known("a"));
    place.runs().await;
    // The relay stops, and the router still keeps it.
    let files = Files(place.file(""));
    assert_eq!(files.stop().await.unwrap(), (true, true));
    let line = relay.await.unwrap().unwrap().line();
    let reply: Value = serde_json::from_str(&line).unwrap();
    let left = json!(["TCP 443"]);
    assert_eq!(reply["warnings"][0]["reason"], "router_rule_left", "{line}");
    assert_eq!(reply["warnings"][0]["ports"], left);
    assert_eq!(json!(files.left()), left, "`relay stop` says it too");

    // One that only a later round can take out.
    let place = Place::new().await;
    place.fake.renames();
    let relay = place.run(&YES);
    place.valid().await;
    place.fake.clings(Some(("TCP", true)));
    place.sees(Seen::Nobody);
    place.waits().await;
    place.fake.clings(None);
    place.sees(known("a"));
    place.runs().await;
    place.stop(relay).await;
    assert!(Files(place.file("")).left().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_a_slow_start_counts_when_the_start_is_done() {
    let mut place = Place::new().await;
    place.discovers = true;
    // Two entries for TCP, and then UDP hangs: longer than `relay stop` waits.
    place.fake.slow(Duration::from_secs(2));
    place.fake.hangs(|request| {
        request.contains(">UDP<")
            && (request.contains("#AddPortMapping") || request.contains("#DeletePortMapping"))
    });
    let relay = place.run(&YES);
    place
        .until(|_| place.file("address-acme/yes.json").exists())
        .await;
    let stopped = Files(place.file("")).stop().await.unwrap();
    assert_eq!(stopped, (true, false));
    let ended = tokio::time::timeout(Duration::from_secs(30), relay).await;
    ended.expect("it forgot the stop").unwrap().unwrap();
    assert_eq!(place.requests(), 0);
    assert!(place.events().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_runs_without_a_status_that_can_be_written() {
    let place = Place::new().await;
    std::fs::create_dir_all(place.file("status.json")).unwrap();
    let relay = place.run(&YES);
    place.until(|_| !place.events().is_empty()).await;
    assert_eq!(place.events(), ["ready"]);
    assert!(place.shown(ADDRESS).await.is_some());
    place.stop(relay).await;
}

/// The ports of a relay that tells devices their address are closed, here and
/// at the router.
async fn both_are_closed(place: &Place) {
    let (tcp, udp) = place.ports.lock().unwrap().unwrap();
    let tcp: SocketAddr = ([127, 0, 0, 1], tcp).into();
    assert!(tokio::net::TcpStream::connect(tcp).await.is_err());
    assert!(UdpSocket::bind(("127.0.0.1", udp)).is_ok());
    assert_eq!(place.fake.entries(), []);
    assert_eq!(place.fake.changes(), ["add", "add", "delete", "delete"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn address_discovery_shows_the_certificate_and_ends_with_the_relay() {
    let mut place = Place::new().await;
    place.discovers = true;
    let relay = place.run(&YES);
    let status = place.valid().await;
    assert_eq!(status["address_discovery"]["state"], "listening");
    let at = ([127, 0, 0, 1], place.ports.lock().unwrap().unwrap().1).into();
    let url = format!("https://{ADDRESS}/");
    let mut world = World::default();
    assert!(!world.tells_address(&url, at).await, "nobody trusts it");
    world.roots.push(place.ca.root.clone());
    assert!(world.tells_address(&url, at).await);
    let other = format!("https://{NEW}/");
    assert!(!world.tells_address(&other, at).await, "another address");
    place.stop(relay).await;
    both_are_closed(&place).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_router_that_hangs_in_a_renewal_does_not_outlast_relay_stop() {
    // One router goes silent. The other still lists its rules and renews TCP.
    tokio::join!(
        stop_during_renewal(|_| true),
        stop_during_renewal(|request| {
            request.contains("#GetExternalIPAddress")
                || request.contains("#DeletePortMapping")
                || (request.contains("#AddPortMapping") && request.contains(">UDP<"))
        })
    );
}

async fn stop_during_renewal(hangs: fn(&str) -> bool) {
    let mut place = Place::new().await;
    place.discovers = true;
    let relay = place.run(&YES);
    place.valid().await;
    place.fake.hangs(hangs);
    place.until(|_| place.fake.left_open()).await;
    let stopped = Files(place.file("")).stop().await.unwrap();
    assert_eq!(stopped, (true, true));
    relay.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_certificate_that_fails_closes_both_ports() {
    let mut place = Place::new().await;
    place.discovers = true;
    place.ca.told().refuses = Some(("malformed", 400, "0"));
    assert_eq!(refused(place.run(&YES)).await.0, "certificate_failed");
    both_are_closed(&place).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_asks_nothing_behind_another_or_an_unknown_router() {
    let cases = [known("b"), Seen::Unclear].map(|router| async move {
        let mut place = Place::new().await;
        // The look for the next half hour does not come before the renewal.
        place.renew_every = 3600;
        // Past half of its time from the start, so it is due at once.
        place.ca.told().life = (100, 60);
        let relay = place.run(&YES);
        place.valid().await;
        let requests = place.requests();
        *place.router.lock().unwrap() = router;
        assert_eq!(refused(relay).await.0, "new_yes_needed");
        assert_eq!(place.requests(), requests);
        place.is_closed().await;
    });
    n0_future::join_all(cases).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_the_first_certificate_orders_no_second_one() {
    // What a crash left: the certificate, and the yes without `issued`. If it
    // came earlier, also the note from before the order. With a clock that is
    // far behind, its wait does not count.
    let year = 3600 * 24 * 365;
    for (wait, ask_at) in [
        (None, 0),
        // As the relay writes it: it never asked for advice before.
        (Some(3600), 0),
        (Some(year), 0),
        (Some(year), acme::now() + year),
    ] {
        let place = Place::new().await;
        let relay = place.run(&[&YES[..], &["--save"]].concat());
        place.valid().await;
        place.stop(relay).await;
        let yes = place.file("address-acme/yes.json");
        let folders = std::fs::read_dir(place.file("address-acme")).unwrap();
        let mut folders = folders.map(|one| one.unwrap().path());
        let folder = folders.find(|path| path.is_dir()).unwrap();
        let crash = || {
            let text = std::fs::read_to_string(&yes).unwrap();
            let before = text.replace(r#""issued":true"#, r#""issued":false"#);
            assert_ne!(before, text);
            std::fs::write(&yes, before).unwrap();
            if let Some(wait) = wait {
                let next = acme::now() + wait;
                let note = json!({
                    "renew_at": 0, "ask_at": ask_at, "failures": 1, "next_try": next,
                    "problem": "refused"
                });
                std::fs::write(folder.join(format!("{ADDRESS}.json")), note.to_string()).unwrap();
            }
        };
        crash();
        // The router's new address was never agreed to.
        place.fake.moves_to(NEW);
        let (reason, line) = refused(place.run(&[])).await;
        assert_eq!(reason, "other_address", "{line}");
        place.fake.moves_to(ADDRESS);
        // The clock can be behind the start of the saved certificate.
        let path = folder.join(format!("{ADDRESS}.pem"));
        let saved = std::fs::read(&path).unwrap();
        let mut params = rcgen::CertificateParams::new(vec![ADDRESS.to_owned()]).unwrap();
        params.not_before = rcgen::date_time_ymd(2100, 1, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        let future = params.self_signed(&key).unwrap();
        std::fs::write(&path, key.serialize_pem() + &future.pem()).unwrap();
        let (reason, line) = refused(place.run(&[])).await;
        assert_eq!(reason, "certificate_failed");
        assert!(line.contains("Check the clock"), "{line}");
        assert_eq!(place.fake.entries(), []);
        std::fs::write(path, saved).unwrap();
        let relay = place.run(&[]);
        place
            .until(|s| s["certificate"]["expires_in_s"].is_u64())
            .await;
        assert!(place.shown(ADDRESS).await.is_some());
        place.stop(relay).await;
        assert_eq!(place.orders(), [ADDRESS]);
        let text = std::fs::read_to_string(&yes).unwrap();
        assert!(text.contains(r#""issued":true"#), "{text}");
    }
}

#[test]
fn a_yes_to_the_test_service_is_none_to_the_real_one() {
    let files = Files("relay".into());
    assert_ne!(Own::place(&files, true).0, Own::place(&files, false).0);
}

#[test]
fn the_router_is_known_by_its_hardware_address() {
    let ip = "192.168.1.1".parse().unwrap();
    // Made up, in the form of Linux, Windows and macOS.
    for text in [
        "IP address       HW type     Flags       HW address            Mask     Device\n\
         192.168.1.10     0x1         0x2         08:00:27:00:00:02     *        eth0\n\
         192.168.1.1      0x1         0x2         08:00:27:0a:00:01     *        eth0\n",
        "\r\nInterface: 192.168.1.7 --- 0xb\r\n  Internet Address      Physical Address      Type\r\n\
         \x20 192.168.1.1           08-00-27-0a-00-01     dynamic\r\n",
        "? (192.168.1.1) at 8:0:27:a:0:1 on en0 ifscope [ethernet]\n",
    ] {
        let found = hardware(text, ip).and_then(telling);
        assert_eq!(found.as_deref(), Some("08:00:27:0a:00:01"), "{text}");
    }
    assert_eq!(hardware("192.168.1.1 (incomplete)", ip), None);
    let incomplete = "192.168.1.1 0x1 0x0 00:00:00:00:00:00 * eth0";
    assert_eq!(hardware(incomplete, ip), None);
    let rows = format!(
        "{incomplete}\n192.168.1.1 0x1 0x0 08:00:27:00:00:02 * eth1\n192.168.1.1 0x1 0x2 08:00:27:0a:00:01 * eth2"
    );
    assert_eq!(hardware(&rows, ip), Some([8, 0, 39, 10, 0, 1]));
    for shared in [
        [0; 6],
        [0x00, 0x00, 0x5e, 0x00, 0x01, 0x07],
        [0x00, 0x00, 0x0c, 0x07, 0xac, 0x01],
        [0x00, 0x07, 0xb4, 0x00, 0x01, 0x01],
        [0x52, 0x54, 0x00, 0x12, 0x35, 0x02],
        [0xff; 6],
    ] {
        assert_eq!(telling(shared), None, "{shared:02x?}");
    }
}

/// Only a relay with its own certificate has a router to wait for.
#[tokio::test]
async fn a_relay_with_a_certificate_of_yours_still_ends_without_a_port() {
    let place = Place::new().await;
    let made = rcgen::generate_simple_self_signed(vec![ADDRESS.to_owned()]).unwrap();
    std::fs::create_dir_all(place.file("")).unwrap();
    let (cert, key) = (place.file("cert.pem"), place.file("key.pem"));
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    place.fake.moves_to("0.0.0.0");
    let (cert, key) = (cert.to_str().unwrap(), key.to_str().unwrap());
    let line = ["--address", ADDRESS, "--cert", cert, "--cert-key", key];
    let start = std::time::Instant::now();
    assert_eq!(refused(place.run(&line)).await.0, "no_port_mapping");
    assert!(
        start.elapsed() < super::super::MAPPING,
        "it asked a real router"
    );
    let line = [&line[..], &["--public-port", "443"]].concat();
    assert_eq!(refused(place.run(&line)).await.0, "carrier_nat");
    place.is_closed().await;
}
