//! Receive grants (`docs/protocol/extensions/receive-grants.md`) between two
//! real peers: when nobody is asked, and that everything else asks as always.
//! `receive-grants.json` has the decisions one by one.
// The experiment's tests substitute a home folder and network paths in debug builds.
#![cfg(any(debug_assertions, not(feature = "unstable-receive-grants")))]
#![allow(clippy::unwrap_used)]

mod common;

#[cfg(feature = "unstable-receive-grants")]
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::{Node, SendEnd, SendOptions, SendReport, v2};

/// A receiver that takes paired devices, and one of them.
async fn paired() -> (Receiver, Node, Link) {
    paired_on(v2::RoutePolicy::Auto).await
}

async fn paired_on(policy: v2::RoutePolicy) -> (Receiver, Node, Link) {
    // Over a VPN of this computer a connection can leave its local path.
    #[cfg(debug_assertions)]
    peerdrop::force_loopback();
    let receiver = Receiver::routed(policy, true, peerdrop::FolderOptions::default()).await;
    std::fs::create_dir_all(&receiver.host.inbox).unwrap();
    let sender = node(None).await;
    let state = &receiver.host.state;
    let known = Link::new(sender.id(), Mode::Push);
    state.import_paired(known, "Phone", 1).unwrap();
    receiver.host.grants.store(true, Relaxed);
    let link = receiver.link(Mode::Push, None).await;
    #[cfg(debug_assertions)]
    assert!(link.addrs.iter().all(|addr| addr.ip().is_loopback()));
    (receiver, sender, link)
}

/// Sends `bytes` as `name`. `stops`: the sender gets stuck halfway.
async fn send(
    sender: &Node,
    link: &Link,
    delivery: &str,
    (name, bytes): (&str, &[u8]),
    stops: bool,
) -> Result<SendReport, peerdrop::Error> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    let mut items = v2::from_paths(std::slice::from_ref(&path)).unwrap().items;
    // The same file each time, as far as a receiver can tell.
    items[0].item.modified_ms = Some(1_000);
    if stops {
        items[0].source = Some(stuck(path));
    }
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        ..SendOptions::default()
    };
    let session = sender.connect_v2(link, SOON, Some(&profile())).await?;
    session.send(items, link.token.as_ref(), options).await
}

#[track_caller]
fn saved(report: Result<SendReport, peerdrop::Error>) {
    let report = report.unwrap();
    assert!(report.error.is_none(), "{:?}", report.error);
    let ends: Vec<_> = report.items.into_iter().map(|item| item.end).collect();
    assert_eq!(ends, [SendEnd::Saved]);
}

fn asked(receiver: &Receiver) -> usize {
    receiver.host.offers.lock().unwrap().len()
}

fn granted(receiver: &Receiver) -> usize {
    receiver.host.granted.lock().unwrap().len()
}

#[cfg(feature = "unstable-receive-grants")]
fn part_arrived(inbox: &Path) -> bool {
    let parts = partials(inbox).into_iter();
    parts
        .flat_map(std::fs::metadata)
        .any(|m| m.len() >= PART as u64 - 32)
}

/// A program without the experiment finds the grant of one that had it. CI
/// builds every feature, so run this by hand:
/// `cargo test -p peerdrop --test v2_grants`.
#[cfg(not(feature = "unstable-receive-grants"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_build_without_the_experiment_asks_as_always() {
    let (receiver, sender, link) = paired().await;
    let store = peerdrop::state::Files::open(receiver.home().join("state")).unwrap();
    let peer = sender.id();
    let inbox = receiver.host.inbox.canonicalize().unwrap();
    let grant = serde_json::json!({
        "v": 1, "id": "g", "paired_ms": 1, "made_ms": 2, "ends": "never", "ended": false,
        "revoked": false, "routes": "local", "files": 500, "file_size": 1_000_000,
        "daily_deliveries": 20, "daily_bytes": 1_000_000, "at_once": 4,
        "folder": inbox, "folder_number": "1", "folder_made_ns": 1,
    });
    use peerdrop::state::Storage;
    store
        .save(&format!("grant-{peer}"), &grant.to_string())
        .unwrap();
    let uses = r#"{"last_ms":0,"uses":[]}"#;
    store.save(&format!("granted-{peer}"), uses).unwrap();

    saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
    assert_eq!((asked(&receiver), granted(&receiver)), (1, 0));
    let after = store.load(&format!("granted-{peer}")).unwrap();
    assert_eq!(after.as_deref(), Some(uses));
}

#[cfg(feature = "unstable-receive-grants")]
mod with_the_experiment {
    use std::time::{Duration, Instant};

    use peerdrop::state::{Files, Storage};
    use peerdrop::v2::grants::{GrantDetails, NewGrant, ReceiveLimits, Routes, Until, WhyAsked};
    use peerdrop::v2::{PathKind, see_paths_as};
    use peerdrop::wire::DeclineReason;

    use super::*;

    const PAUSED: &str = r#"{"paused":true,"stay_free":0,"avoid":[]}"#;

    async fn allowed() -> (Receiver, Node, Link) {
        // On Windows a temporary folder is among the settings of the real one.
        v2::grants::see_home_as(env!("CARGO_TARGET_TMPDIR").into());
        let (receiver, sender, link) = paired().await;
        allow(&receiver, &sender);
        (receiver, sender, link)
    }

    fn allow(receiver: &Receiver, sender: &Node) {
        allow_on(receiver, sender, Routes::Local);
    }

    fn allow_on(receiver: &Receiver, sender: &Node, routes: Routes) {
        let state = &receiver.host.state;
        let settings = state.change_grant_settings(|all| {
            all.stay_free = 0;
            all.paused = false;
        });
        settings.unwrap();
        let new = NewGrant {
            peer: sender.id(),
            folder: receiver.host.inbox.clone(),
            until: Until::TURNED_OFF,
            limits: ReceiveLimits::default(),
        };
        state.grant_receiving_on(&new, routes).unwrap();
    }

    fn details(receiver: &Receiver) -> GrantDetails {
        let mut all = receiver.host.state.receive_grants().unwrap();
        all.remove(0).details.unwrap()
    }

    /// Why the person was asked, each time.
    fn whys(receiver: &Receiver) -> Vec<Option<WhyAsked>> {
        let offers = receiver.host.offers.lock().unwrap();
        offers.iter().map(|offer| offer.not_covered).collect()
    }

    fn notes(receiver: &Receiver) -> usize {
        let store = Files::open(receiver.home().join("state")).unwrap();
        let records = store.list("got-").unwrap().into_iter();
        let texts = records.flat_map(|key| store.load(&key).unwrap());
        texts
            .filter(|text| text.contains(r#""by_grant":true"#))
            .count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_covered_offer_is_saved_and_nobody_is_asked() {
        let (mut receiver, sender, link) = allowed().await;
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        receiver.report().await;
        assert_eq!(receiver.files(), [("a".to_owned(), b"hi".to_vec())]);
        assert_eq!((asked(&receiver), granted(&receiver)), (0, 1));
        assert_eq!(notes(&receiver), 1);
        let used = details(&receiver);
        assert_eq!((used.deliveries, used.bytes), (1, 2));
        until("it runs no more", || details(&receiver).running == 0).await;
    }

    /// Nobody gets a program onto this disk unasked (G3): with `x-exec-mode` on
    /// the person is asked, and with it off the bit never arrives.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_would_get_an_execute_bit_is_asked_about() {
        use v2::capability::X_EXEC_MODE;
        for routes in [Routes::Local, Routes::Anywhere] {
            let (receiver, sender, link) = allowed().await;
            if routes == Routes::Anywhere {
                allow_on(&receiver, &sender, routes);
                see_paths_as(sender.endpoint().id(), Some(PathKind::OtherDirect));
            }
            let send = async |delivery: &str| {
                let mut file = known(delivery, 3);
                file.item.exec = true;
                let session = sender.connect_v2_with(&link, SOON, None, &[X_EXEC_MODE]);
                let options = SendOptions {
                    delivery_id: Some(delivery.into()),
                    ..SendOptions::default()
                };
                let sent = session.await.unwrap().send(vec![file], None, options).await;
                sent.unwrap()
            };
            let report = send("off").await;
            assert!(report.arrived() && report.exec_not_sent == 1, "{report:?}");
            assert_eq!((asked(&receiver), granted(&receiver)), (0, 1));

            *receiver.host.metadata.lock().unwrap() = vec![X_EXEC_MODE];
            let report = send("on").await;
            assert!(report.arrived() && report.exec_not_sent == 0, "{report:?}");
            assert_eq!(whys(&receiver), [Some(WhyAsked::Content)]);
            assert_eq!(granted(&receiver), 1);
            #[cfg(unix)]
            for (name, bits) in [("off", false), ("on", true)] {
                use std::os::unix::fs::PermissionsExt;
                let meta = std::fs::metadata(receiver.host.inbox.join(name)).unwrap();
                assert_eq!(meta.permissions().mode() & 0o111 != 0, bits, "{name}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn switched_off_an_offer_asks_as_always() {
        let (receiver, sender, link) = allowed().await;
        receiver.host.grants.store(false, Relaxed);
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        assert_eq!(whys(&receiver), [None]);
        assert_eq!((granted(&receiver), notes(&receiver)), (0, 0));
        assert_eq!(details(&receiver).deliveries, 0);
    }

    /// The switch is for new offers. What runs ends with the grant, as before (G1).
    #[tokio::test(flavor = "multi_thread")]
    async fn switched_off_what_runs_goes_on_until_the_grant_ends() {
        let (mut receiver, sender, link) = allowed().await;
        let big = noise(3 * PART);
        let inbox = receiver.host.inbox.clone();
        let stuck = send(&sender, &link, "d", ("a", &big), true);
        let (_, ()) = tokio::join!(stuck, async {
            until("a part arrived", || part_arrived(&inbox)).await;
            receiver.host.grants.store(false, Relaxed);
            // It looks once a second.
            let ended = tokio::time::timeout(Duration::from_secs(3), receiver.reports.recv());
            assert!(ended.await.is_err(), "it stopped");
            assert_eq!(details(&receiver).running, 1);
            let state = &receiver.host.state;
            assert!(state.revoke_receiving(&sender.id()).unwrap());
            assert!(receiver.report().await.cancelled);
        });
        assert!(receiver.files().is_empty());
        assert!(partials(&inbox).is_empty());
    }

    /// Nobody else's offer, and none with a token, has to do with the grant.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_device_itself_is_covered() {
        let (receiver, _sender, link) = allowed().await;
        let other = node(None).await;
        saved(send(&other, &link, "d", ("a", b"hi"), false).await);
        assert_eq!(whys(&receiver), [None]);
        assert_eq!(details(&receiver).deliveries, 0);
    }

    /// A spoken code and a token keep their own rules (G2), also for the device
    /// that may leave files from anywhere.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_code_or_a_token_never_looks_at_a_grant_from_anywhere() {
        use peerdrop::state::{Memory, State};
        use v2::capability::X_SHORT_CODE;
        let (receiver, sender, link) = allowed().await;
        allow_on(&receiver, &sender, Routes::Anywhere);
        receiver.host.short_code.store(true, Relaxed);
        let host = &receiver.host.state;
        let none = Default::default();
        let code = host.open_code(X_SHORT_CODE, SOON, &none).unwrap();
        let guest = State::new(Memory::default());
        let session = sender.connect_by_code(&link, SOON, &guest, &code);
        let items = vec![known("code", 3)];
        let sent = session.await.unwrap();
        let sent = sent.send(items, None, SendOptions::default()).await;
        assert!(sent.unwrap().arrived());
        assert_eq!(whys(&receiver), [None]);

        let token = receiver.token(peerdrop::token::Grant::Push(String::new()), None);
        let link = receiver.link(Mode::Push, Some(&token)).await;
        saved(send(&sender, &link, "d", ("token", b"hi"), false).await);
        assert_eq!((granted(&receiver), details(&receiver).deliveries), (0, 0));
    }

    /// What a person was asked about stays with the person (G3).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_persons_yes_ends_the_grants_for_that_delivery() {
        let (mut receiver, sender, link) = allowed().await;
        let big = noise(3 * PART);
        let inbox = receiver.host.inbox.clone();
        let stop = async |receiver: &mut Receiver, pause: bool| {
            let stuck = send(&sender, &link, "d", ("a", &big), true);
            let (_, ()) = tokio::join!(stuck, async {
                let runs = || asked(receiver) + granted(receiver) > usize::from(!pause);
                until("it runs", || runs() && part_arrived(&inbox)).await;
                if pause {
                    let paused = |all: &mut v2::grants::GrantSettings| all.paused = true;
                    receiver.host.state.change_grant_settings(paused).unwrap();
                } else {
                    receiver.host.canceller.lock().unwrap().cancel();
                }
            });
            receiver.report().await;
        };
        stop(&mut receiver, true).await;
        assert_eq!((whys(&receiver), notes(&receiver)), (vec![], 1));
        stop(&mut receiver, false).await;
        assert_eq!(whys(&receiver), [Some(WhyAsked::Paused)]);
        assert_eq!(notes(&receiver), 0);

        *receiver.host.canceller.lock().unwrap() = peerdrop::Canceller::default();
        allow(&receiver, &sender);
        saved(send(&sender, &link, "d", ("a", &big), false).await);
        let why = [Some(WhyAsked::Paused), Some(WhyAsked::AskedBefore)];
        assert_eq!(whys(&receiver), why);
        assert_eq!((granted(&receiver), details(&receiver).deliveries), (1, 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_grant_that_ends_stops_what_runs() {
        for how in ["revoked", "paused", "unpaired", "replaced"] {
            let (mut receiver, sender, link) = allowed().await;
            let big = noise(3 * PART);
            let inbox = receiver.host.inbox.clone();
            let stuck = send(&sender, &link, "d", ("a", &big), true);
            let (_, ended) = tokio::join!(stuck, async {
                until("a part arrived", || part_arrived(&inbox)).await;
                let state = &receiver.host.state;
                assert_eq!(details(&receiver).running, 1, "{how}");
                match how {
                    "revoked" => assert!(state.revoke_receiving(&sender.id()).unwrap()),
                    "paused" => state
                        .change_grant_settings(|all| all.paused = true)
                        .unwrap(),
                    "unpaired" => assert!(state.unpair(&sender.id()).unwrap()),
                    _ => allow(&receiver, &sender),
                }
                let ended = Instant::now();
                receiver.report().await;
                ended.elapsed()
            });
            assert!(ended < Duration::from_secs(5), "{how}: {ended:?}");
            assert!(receiver.files().is_empty(), "{how}");
            assert!(partials(&inbox).is_empty(), "{how}");
            // What was counted stays counted.
            assert_eq!(details(&receiver).deliveries, 1, "{how}");
            until("it runs no more", || details(&receiver).running == 0).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_journal_returns_the_use_without_announcing_acceptance() {
        let (receiver, sender, link) = allowed().await;
        // Make the delivery record unreadable between the offer and the journal write.
        let hash = blake3::hash(format!("{}\0d", sender.id()).as_bytes());
        let key = format!("got-{}", &hash.to_hex()[..32]);
        let broken = key.clone();
        let fail = move |files: &Files| files.save(&broken, "{").unwrap();
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(fail)));
        let _ = send(&sender, &link, "d", ("a", b"hi"), false).await;
        assert!(receiver.host.then.lock().unwrap().is_none());
        assert_eq!((asked(&receiver), granted(&receiver)), (0, 0));
        assert!(receiver.files().is_empty());
        until("the use is given back", || {
            details(&receiver).deliveries == 0
        })
        .await;

        let store = Files::open(receiver.home().join("state")).unwrap();
        store.remove(&key).unwrap();
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        assert_eq!((granted(&receiver), details(&receiver).deliveries), (1, 1));
    }

    /// The last look before `accept` (G6).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_grant_that_ends_just_before_the_accept_asks_the_person() {
        let (receiver, sender, link) = allowed().await;
        let pause = |files: &Files| files.save("grants-settings", PAUSED).unwrap();
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(pause)));
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        assert!(receiver.host.then.lock().unwrap().is_none());
        assert_eq!(whys(&receiver), [Some(WhyAsked::Paused)]);
        assert_eq!((granted(&receiver), notes(&receiver)), (0, 0));
        let back = || {
            let used = details(&receiver);
            (used.deliveries, used.bytes, used.running) == (0, 0, 0)
        };
        until("the use is given back", back).await;
    }

    /// The same look also repeats what is not in the store (G6).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_local_path_or_room_that_goes_just_before_the_accept_asks_the_person() {
        let (receiver, sender, link) = allowed().await;
        let id: iroh::EndpointId = sender.id().parse().unwrap();
        // Lose the path during the last look, when it clears a stale slot.
        let then = receiver.host.then.clone();
        let stale = move |files: &Files| {
            files.save("running-stale", "{}").unwrap();
            let leave = move |_: &Files| see_paths_as(id, Some(PathKind::OtherDirect));
            *then.lock().unwrap() = Some(("running-stale", Box::new(leave)));
        };
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(stale)));
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        see_paths_as(id, None);
        let full = |files: &Files| {
            let all = format!(r#"{{"paused":false,"stay_free":{},"avoid":[]}}"#, u64::MAX);
            files.save("grants-settings", &all).unwrap();
        };
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(full)));
        saved(send(&sender, &link, "e", ("b", b"hi"), false).await);
        let words = [WhyAsked::NotLocal, WhyAsked::FreeSpace].map(Some);
        assert_eq!((whys(&receiver), granted(&receiver)), (words.into(), 0));
        let back = || details(&receiver).deliveries == 0;
        until("the uses are given back", back).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pairing_that_ends_just_before_the_accept_is_unauthorized() {
        let (receiver, sender, link) = allowed().await;
        let key = format!("paired-{}", sender.id());
        let unpair = move |files: &Files| files.remove(&key).unwrap();
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(unpair)));
        let report = send(&sender, &link, "d", ("a", b"hi"), false).await;
        let declined = report.unwrap().declined;
        assert_eq!(declined, Some(DeclineReason::Unauthorized));
        assert_eq!((asked(&receiver), granted(&receiver)), (0, 0));
        assert!(receiver.files().is_empty());
        let back = || details(&receiver).deliveries == 0;
        until("the use is given back", back).await;
    }

    /// The count is on its way to the disk as the sender leaves. No `accept` was
    /// sent, so it is undone (G4).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sender_that_leaves_meanwhile_gets_its_use_back() {
        let (receiver, sender, link) = allowed().await;
        let (counted, hears) = std::sync::mpsc::channel();
        let slow = move |_: &Files| {
            counted.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(3));
        };
        *receiver.host.then.lock().unwrap() = Some(("granted-", Box::new(slow)));
        let sending = tokio::spawn({
            let (sender, link) = (sender.clone(), link.clone());
            async move { send(&sender, &link, "d", ("a", b"hi"), false).await }
        });
        let heard = tokio::task::spawn_blocking(move || hears.recv_timeout(SOON));
        heard.await.unwrap().unwrap();
        sending.abort();
        let back = || details(&receiver).deliveries == 0;
        until("the use is given back", back).await;
        until("it runs no more", || details(&receiver).running == 0).await;

        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        assert_eq!((asked(&receiver), details(&receiver).deliveries), (0, 1));
    }

    /// Another program holds the lock of the store and does not go on (G5).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lock_that_is_never_free_asks_the_person() {
        let (receiver, sender, link) = allowed().await;
        let store = Files::open(receiver.home().join("state")).unwrap();
        let held = store.exclusive().unwrap();
        let sending = send(&sender, &link, "d", ("a", b"hi"), false);
        saved(
            tokio::time::timeout(SOON, sending)
                .await
                .expect("a question"),
        );
        assert_eq!(whys(&receiver), [Some(WhyAsked::Unreadable)]);
        drop(held);
        // The look that came too late took nothing in the end.
        let back = || {
            let used = details(&receiver);
            (used.deliveries, used.running) == (0, 0)
        };
        until("the use is given back", back).await;
    }

    /// A look that nobody waits for any more still waits for the lock. However
    /// often a device offers and leaves, file work finds a thread.
    #[test]
    fn looks_that_were_given_up_do_not_pile_up() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .max_blocking_threads(6)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (receiver, sender, link) = allowed().await;
            let store = Files::open(receiver.home().join("state")).unwrap();
            let held = store.exclusive().unwrap();
            for n in 0..10 {
                let (sender, link) = (sender.clone(), link.clone());
                let leaves = async move {
                    send(&sender, &link, &format!("d{n}"), ("a", b"hi"), false).await
                };
                let gone = tokio::time::timeout(Duration::from_millis(500), leaves).await;
                assert!(gone.is_err(), "it waits for the lock");
            }
            let last = send(&sender, &link, "d", ("a", b"hi"), false);
            saved(tokio::time::timeout(SOON, last).await.expect("a thread"));
            assert_eq!(whys(&receiver), [Some(WhyAsked::Unreadable)]);
            drop(held);
        });
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lock_that_is_never_free_stops_what_runs() {
        let (mut receiver, sender, link) = allowed().await;
        let big = noise(3 * PART);
        let inbox = receiver.host.inbox.clone();
        let store = Files::open(receiver.home().join("state")).unwrap();
        let stuck = send(&sender, &link, "d", ("a", &big), true);
        let (_, held) = tokio::join!(stuck, async {
            until("a part arrived", || part_arrived(&inbox)).await;
            let held = store.exclusive().unwrap();
            receiver.report().await;
            held
        });
        assert!(receiver.files().is_empty());
        drop(held);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn anywhere_still_obeys_the_receivers_route_policy() {
        v2::grants::see_home_as(env!("CARGO_TARGET_TMPDIR").into());
        for policy in [v2::RoutePolicy::Auto, v2::RoutePolicy::LocalOnly] {
            let (receiver, sender, link) = paired_on(policy).await;
            allow_on(&receiver, &sender, Routes::Anywhere);
            let id = sender.endpoint().id();
            see_paths_as(id, Some(PathKind::OtherDirect));
            let out = send(&sender, &link, "d", ("a", b"hello"), false).await;
            see_paths_as(id, None);
            if policy == v2::RoutePolicy::LocalOnly {
                assert!(out.is_err());
                assert!(receiver.files().is_empty());
                assert_eq!((granted(&receiver), details(&receiver).deliveries), (0, 0));
            } else {
                saved(out);
                assert_eq!((granted(&receiver), details(&receiver).deliveries), (1, 1));
            }
            assert_eq!(asked(&receiver), 0);
            assert_eq!(details(&receiver).routes, Routes::Anywhere);
        }
    }

    /// File bytes leave the local network neither at the start nor later (G8).
    #[tokio::test(flavor = "multi_thread")]
    async fn it_covers_the_local_network_alone() {
        let (mut receiver, sender, link) = allowed().await;
        let id: iroh::EndpointId = sender.id().parse().unwrap();
        let big = noise(3 * PART);
        let inbox = receiver.host.inbox.clone();
        let stuck = send(&sender, &link, "d", ("a", &big), true);
        let (_, ()) = tokio::join!(stuck, async {
            until("a part arrived", || part_arrived(&inbox)).await;
            see_paths_as(id, Some(PathKind::OtherDirect));
            receiver.report().await;
        });
        assert!(receiver.files().is_empty());

        // Elsewhere, the person is asked about another one. Looking for a local
        // path first takes nothing of the time to answer.
        *receiver.host.answer_within.lock().unwrap() = Duration::from_secs(1);
        saved(send(&sender, &link, "other", ("b", b"hi"), false).await);
        assert_eq!(whys(&receiver), [Some(WhyAsked::NotLocal)]);

        // Back again, the first one goes on and is counted once.
        see_paths_as(id, None);
        saved(send(&sender, &link, "d", ("a", &big), false).await);
        assert_eq!((asked(&receiver), granted(&receiver)), (1, 2));
        assert_eq!(details(&receiver).deliveries, 1);
    }

    /// Who swaps the folder after the last look gets nothing. Windows does not let
    /// an open folder go.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn it_saves_into_the_folder_that_was_checked() {
        let (receiver, sender, link) = allowed().await;
        let (inbox, moved) = (receiver.host.inbox.clone(), receiver.home().join("moved"));
        let (from, to) = (inbox.clone(), moved.clone());
        let swap = move |_: &Files| {
            std::fs::rename(&from, &to).unwrap();
            std::fs::create_dir(&from).unwrap();
        };
        // The record of the delivery is written after that look.
        *receiver.host.then.lock().unwrap() = Some(("got-", Box::new(swap)));
        saved(send(&sender, &link, "d", ("a", b"hi"), false).await);
        assert_eq!(files_in(&moved), [("a".to_owned(), b"hi".to_vec())]);
        assert!(files_in(&inbox).is_empty());
        assert_eq!((asked(&receiver), granted(&receiver)), (0, 1));
    }
}
