//! A recipient gives a sender its permission for a holder and takes it back
//! (v2 §11.11), in sessions over endpoints that only this device can reach.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Fault, Receiver, SOON, profile, state_in, until};
use iroh::endpoint::{Connection, PortmapperConfig, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::State;
use peerdrop::v2::capability::X_PEERDROP_HOLD;
use peerdrop::v2::hold::{Holder, HolderChoice};
use peerdrop::v2::{self, Persistent, RoutePolicy, Session};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Error, FolderOptions, Host, Incoming, NodeOptions, ReceiveReport, Server,
};
use serde_json::Map;

const HOLDER: u8 = 9;

fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

fn id(seed: u8) -> String {
    key(seed).public().to_string()
}

/// An app that does nothing but keep its sessions.
struct App {
    state: Arc<State>,
    experiments: Vec<String>,
    sessions: Mutex<Vec<Persistent>>,
    /// Messages that the library left to the app.
    heard: Mutex<Vec<String>>,
}

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, _: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }

    fn received(&self, _: ReceiveReport) {}

    fn connected(&self, session: Persistent) {
        self.sessions.lock().unwrap().push(session);
    }

    fn experiments(&self) -> Vec<String> {
        self.experiments.clone()
    }

    fn extension(
        &self,
        _: &str,
        kind: &str,
        _: Map<String, serde_json::Value>,
    ) -> BoxFuture<Option<Map<String, serde_json::Value>>> {
        self.heard.lock().unwrap().push(kind.to_owned());
        Box::pin(async { None })
    }
}

/// One process of a device. Its records stay in `home`.
struct Device {
    seed: u8,
    home: tempfile::TempDir,
    endpoint: Endpoint,
    app: Arc<App>,
    serving: tokio::task::JoinHandle<()>,
}

impl Device {
    async fn new(seed: u8) -> Self {
        Self::on(tempfile::tempdir().unwrap(), seed, true, None).await
    }

    async fn on(home: tempfile::TempDir, seed: u8, holding: bool, fault: Option<Fault>) -> Self {
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .secret_key(key(seed))
            .alpns(vec![v2::ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let app = Arc::new(App {
            state: Arc::new(state_in(&home.path().join("state"), fault)),
            experiments: holding
                .then(|| X_PEERDROP_HOLD.into())
                .into_iter()
                .collect(),
            sessions: Mutex::default(),
            heard: Mutex::default(),
        });
        let serving = tokio::spawn({
            let (endpoint, app) = (endpoint.clone(), app.clone());
            async move {
                let server = Server::default();
                while let Some(incoming) = endpoint.accept().await {
                    let (server, app) = (server.clone(), app.clone());
                    tokio::spawn(async move {
                        let conn: Connection = incoming.await.unwrap();
                        let _ = server.serve(conn, &id(seed), &*app).await;
                    });
                }
            }
        });
        Self {
            seed,
            home,
            endpoint,
            app,
            serving,
        }
    }

    /// The same device after its process died.
    async fn restart(self, fault: Option<Fault>) -> Self {
        self.serving.abort();
        self.endpoint.close().await;
        Self::on(self.home, self.seed, true, fault).await
    }

    fn state(&self) -> &Arc<State> {
        &self.app.state
    }

    /// Both sessions of one connection that this device makes.
    async fn meet(&self, there: &Self) -> (Persistent, Persistent) {
        let at = there.endpoint.bound_sockets()[0];
        let addr = EndpointAddr::new(there.endpoint.id()).with_ip_addr(at);
        let conn = self.endpoint.connect(addr, v2::ALPN).await.unwrap();
        let listed: Vec<_> = self.app.experiments.iter().map(String::as_str).collect();
        let me = profile();
        let session = Session::open_with(conn, id(self.seed), Some(&me), &listed);
        let ours = session.await.unwrap().keep(self.app.clone()).unwrap();
        until("the session on the other side", || {
            !there.app.sessions.lock().unwrap().is_empty()
        })
        .await;
        let theirs = there.app.sessions.lock().unwrap().pop().unwrap();
        (ours, theirs)
    }

    fn pair(&self, with: u8) {
        let link = Link::new(id(with), Mode::Push);
        let name = format!("device {with}");
        self.state().import_paired(link, &name, 1).unwrap();
    }

    fn choose(&self, sender: u8, choice: Option<HolderChoice>) {
        let chosen = self
            .state()
            .choose_holders(&id(self.seed), &id(sender), choice);
        chosen.unwrap();
    }

    /// The holders that this device may use for `recipient`, with the ids.
    fn may_use(&self, recipient: u8) -> Vec<(String, Holder)> {
        let all = self.state().hold_permissions(&id(recipient)).unwrap();
        let all = all.into_iter().map(|(_, p)| (p.permission_id, p.holder));
        all.collect()
    }
}

fn choice(any: bool) -> HolderChoice {
    HolderChoice {
        holders: vec![id(HOLDER)],
        any,
        max_sealed_bytes: 1 << 30,
        ends_ms: None,
    }
}

const R: u8 = 1;
const S: u8 = 2;

#[tokio::test]
async fn a_permission_is_given_and_taken_back_whoever_connects() {
    for recipient_connects in [true, false] {
        let (r, s) = (Device::new(R).await, Device::new(S).await);
        s.pair(R);
        let (at_r, _at_s) = match recipient_connects {
            true => r.meet(&s).await,
            false => {
                let (at_s, at_r) = s.meet(&r).await;
                (at_r, at_s)
            }
        };
        // Nothing is given before the person chose.
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert!(s.may_use(R).is_empty());

        r.choose(S, Some(choice(true)));
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        let given = s.may_use(R);
        let holders: Vec<_> = given.iter().map(|(_, holder)| holder.clone()).collect();
        assert_eq!(holders, [Holder::Named(id(HOLDER)), Holder::Any]);
        // Again: the same ones.
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert_eq!(s.may_use(R), given);
        for (permission, _) in &given {
            assert!(r.state().is_permitted(permission, &id(HOLDER)).unwrap());
        }

        r.choose(S, Some(choice(false)));
        // At once for the recipient, and for the sender once it hears it.
        assert!(!r.state().is_permitted(&given[1].0, &id(7)).unwrap());
        assert_eq!(s.may_use(R), given);
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert_eq!(s.may_use(R), given[..1]);

        r.choose(S, None);
        assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
        assert!(s.may_use(R).is_empty());
        // The library answers these. The app never sees one, nor sends one.
        assert!(s.app.heard.lock().unwrap().is_empty());
        let own = at_r.extension(X_PEERDROP_HOLD, Map::new()).await;
        assert!(matches!(own, Err(Error::Unsupported(_))), "{own:?}");
    }
}

#[tokio::test]
async fn a_sender_that_does_not_know_the_recipient_refuses() {
    let (r, s) = (Device::new(R).await, Device::new(S).await);
    r.choose(S, Some(choice(false)));
    let (at_r, _at_s) = r.meet(&s).await;
    assert!(!at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    assert!(s.may_use(R).is_empty());
    // Once they are paired, the next time gives it.
    s.pair(R);
    assert!(at_r.settle_holding(r.state(), &key(R)).await.unwrap());
    assert_eq!(s.may_use(R).len(), 1);
    let other = at_r.settle_holding(r.state(), &key(7)).await;
    assert!(matches!(other, Err(Error::Unsupported(_))), "{other:?}");
}

#[tokio::test]
async fn a_peer_without_the_experiment_sees_none_of_it() {
    for (at_recipient, at_sender) in [(true, false), (false, true)] {
        let home = || tempfile::tempdir().unwrap();
        let r = Device::on(home(), R, at_recipient, None).await;
        let s = Device::on(home(), S, at_sender, None).await;
        s.pair(R);
        r.choose(S, Some(choice(false)));
        let (at_r, at_s) = r.meet(&s).await;
        let settled = at_r.settle_holding(r.state(), &key(R)).await;
        assert!(matches!(settled, Err(Error::Unsupported(_))), "{settled:?}");
        assert!(s.may_use(R).is_empty());
        // The session itself is fine.
        assert!(!at_s.negotiated().has(X_PEERDROP_HOLD));
        assert!(at_r.check("unknown").await.is_ok());
    }
}

/// Gives a permission and takes it back, while one of the two dies before or
/// after one of its writes. After it is back, the same act is asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn either_peer_may_die_at_every_write() {
    let mut died = 0;
    for (seed, name) in [(R, "hold-given"), (S, "hold-from-")] {
        for nth in 1..=4 {
            for after in [false, true] {
                let what = format!("{name} {nth} {after}");
                let fault = Fault {
                    key: name,
                    nth,
                    after,
                };
                died += usize::from(give_and_take_back(seed, fault, &what).await);
            }
        }
    }
    // The recipient writes its choice, the permission, the new choice and the
    // sender's word; the sender writes what it gets, and that it is gone.
    assert_eq!(died, 2 * (4 + 2));
}

async fn give_and_take_back(seed: u8, fault: Fault, what: &str) -> bool {
    let (mut r, mut s) = (Device::new(R).await, Device::new(S).await);
    s.pair(R);
    match seed {
        R => r = r.restart(Some(fault)).await,
        _ => s = s.restart(Some(fault)).await,
    }
    let mut died = false;
    for wanted in [Some(choice(false)), None] {
        let mut done = false;
        for _ in 0..3 {
            let (at_r, _at_s) = r.meet(&s).await;
            let (state, wanted) = (r.state().clone(), wanted.clone());
            // A task of its own, because a write that kills it panics.
            let act = tokio::spawn(async move {
                state.choose_holders(&id(R), &id(S), wanted).unwrap();
                at_r.settle_holding(&state, &key(R)).await
            });
            done = matches!(
                tokio::time::timeout(Duration::from_secs(2), act).await,
                Ok(Ok(Ok(true)))
            );
            // Whatever happened, the sender never has one that the recipient
            // does not know, but for one that was taken back.
            if wanted_is_on(&r) {
                for (permission, _) in s.may_use(R) {
                    let known = r.state().is_permitted(&permission, &id(HOLDER));
                    assert!(known.unwrap(), "{what}");
                }
            }
            if done {
                break;
            }
            died = true;
            (r, s) = (r.restart(None).await, s.restart(None).await);
        }
        assert!(done, "{what}");
        let left = usize::from(wanted_is_on(&r));
        assert_eq!(s.may_use(R).len(), left, "{what}");
    }
    assert!(!wanted_is_on(&r), "{what}");
    died
}

fn wanted_is_on(recipient: &Device) -> bool {
    let choice = recipient.state().holder_choice(&id(S)).unwrap();
    choice.is_some()
}

/// Over a `Node`, which every network can reach.
#[tokio::test]
async fn a_node_gives_no_permission_for_any_under_another_policy_than_auto() {
    let r = Receiver::routed(RoutePolicy::DirectOnly, true, FolderOptions::default()).await;
    let s = Receiver::as_peer(NodeOptions::default(), true, FolderOptions::default()).await;
    for peer in [&r, &s] {
        *peer.host.experiments.lock().unwrap() = vec![X_PEERDROP_HOLD.into()];
    }
    let link = Link::new(r.node.id(), Mode::Push);
    s.host.state.import_paired(link, "Phone", 1).unwrap();
    let me = r.node.id();
    let chosen = r
        .host
        .state
        .choose_holders(&me, &s.node.id(), Some(choice(true)));
    chosen.unwrap();
    let link = r.link(Mode::Push, None).await;
    let mut addr = EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = s.node.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let about = profile();
    let session = Session::open_with(conn, s.node.id(), Some(&about), &[X_PEERDROP_HOLD]);
    let _ours = session.await.unwrap().keep(s.host.clone()).unwrap();
    until("the session of the recipient", || {
        r.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let at_r = r.host.sessions.lock().unwrap().pop().unwrap();
    let key = r.node.endpoint().secret_key().clone();
    let settled = tokio::time::timeout(SOON, at_r.settle_holding(&r.host.state, &key));
    let settled = settled.await.unwrap();
    assert!(matches!(settled, Err(Error::Unsupported(_))), "{settled:?}");
    let given = s.host.state.hold_permissions(&me).unwrap();
    let holders: Vec<_> = given.into_iter().map(|(_, p)| p.holder).collect();
    assert_eq!(holders, [Holder::Named(id(HOLDER))]);
}
