//! Peers on one network: who is there, how they are reached without multicast
//! or the internet, and what strangers there can't use up (v2 §9.1, §10).
#![allow(clippy::unwrap_used)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Receiver, SOON, fetch_v2, node, profile, send, until};
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;
use peerdrop::link::{Link, Mode};
use peerdrop::nearby::{Detailed, Nearby, NearbyOptions, Sighting};
use peerdrop::state::{Memory, State};
use peerdrop::token::Grant;
use peerdrop::wire::{DeclineReason, ItemKind};
use peerdrop::{Error, FetchOptions, Node, Outgoing, SendOptions, SendReport, v2};
use tokio::net::UdpSocket;

async fn send_v2(node: &Node, link: &Link, paths: &[&Path], delivery: &str) -> SendReport {
    let paths: Vec<_> = paths.iter().map(|p| p.to_path_buf()).collect();
    let items = v2::from_paths(&paths).unwrap().items;
    let options = SendOptions {
        delivery_id: Some(delivery.into()),
        ..SendOptions::default()
    };
    let session = node.connect_v2(link, SOON, Some(&profile())).await.unwrap();
    session.send(items, None, options).await.unwrap()
}

#[tokio::test]
async fn a_peer_that_shows_itself_says_who_it_is() {
    for open in [true, false] {
        let receiver = Receiver::start(open).await;
        let link = receiver.link(Mode::Push, None).await;
        let probed = node(None).await.probe_v2(&link, SOON).await.unwrap();
        let name = probed.map(|probed| probed.profile.device_name);
        assert_eq!(name.as_deref(), open.then_some("receiver"));
    }
}

/// As on a hotspot: there is no lookup, no relay, and nobody runs mDNS.
#[tokio::test]
async fn an_address_in_a_link_is_enough() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let text = v2::link::expose(&link);
    assert!(text.contains("&a=") && !text.contains("&r="), "{text}");
    let link = v2::link::parse(&text).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    std::fs::write(&a, "x").unwrap();
    assert!(
        send_v2(&node(None).await, &link, &[&a], "d")
            .await
            .arrived()
    );
    assert_eq!(receiver.names(), ["a"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_open_only_so_many_questions() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::write(&a, "x").unwrap();
    std::fs::write(&b, "y").unwrap();
    // One peer is known: it brought a part of this delivery before.
    let known = node(None).await;
    *receiver.host.takes.lock().unwrap() = Some(vec!["a".into()]);
    send_v2(&known, &link, &[&a, &b], "known").await;
    *receiver.host.takes.lock().unwrap() = None;
    receiver.host.offers.lock().unwrap().clear();
    receiver.host.answer.send_replace(None);

    let busy = Arc::new(AtomicUsize::new(0));
    let mut strangers = tokio::task::JoinSet::new();
    for n in 0..20 {
        let (link, a, busy) = (link.clone(), a.clone(), busy.clone());
        strangers.spawn(async move {
            let stranger = node(None).await;
            let report = match n % 2 {
                0 => send(&stranger, &link, &[&a], "d").await,
                _ => send_v2(&stranger, &link, &[&a], "d").await,
            };
            if report.declined == Some(DeclineReason::Busy) {
                busy.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    let asked = || receiver.host.offers.lock().unwrap().len();
    until("the rest was told to wait", || {
        busy.load(Ordering::Relaxed) == 12
    })
    .await;
    // The last of them may still be on its way.
    until("the others were asked about", || asked() == 8).await;
    // To ask for files is a question too.
    let (to, state) = (
        dir.path().join("got"),
        Arc::new(State::new(Memory::default())),
    );
    let stranger = node(None).await;
    let options = FetchOptions::default();
    let fetched = fetch_v2(&stranger, &link, None, &state, &to, options).await;
    assert!(matches!(fetched, Err(Error::Declined(DeclineReason::Busy))));

    let token = receiver.token(Grant::Push("mine".into()), None);
    let push = receiver.link(Mode::Push, Some(&token)).await;
    let holder = node(None).await;
    let questions = async {
        until("all three were asked about", || asked() == 11).await;
        receiver.host.answer.send_replace(Some(Ok(())));
    };
    let (one, both): ([&Path; 1], [&Path; 2]) = ([&a], [&a, &b]);
    let over_v2 = async {
        let items = v2::from_paths(std::slice::from_ref(&b)).unwrap().items;
        let session = holder.connect_v2(&link, SOON, Some(&profile())).await;
        let token = Some(&token.secret);
        let sending = session.unwrap().send(items, token, SendOptions::default());
        sending.await.unwrap()
    };
    let (with_token, again, over_v2, ()) = tokio::join!(
        send(&holder, &push, &one, "d"),
        send_v2(&known, &link, &both, "known"),
        over_v2,
        questions
    );
    assert!(with_token.arrived() && again.arrived() && over_v2.arrived());
    // Every answer makes room for another question.
    while strangers.join_next().await.is_some() {}
    assert!(send(&node(None).await, &link, &[&a], "d").await.arrived());
}

/// Passes packets on to `to`, and drops every answer, so that no handshake
/// through it ends.
async fn one_way(to: SocketAddr) -> SocketAddr {
    let outside = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let inside = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let at = outside.local_addr().unwrap();
    tokio::spawn(async move {
        let mut packet = vec![0; 1 << 16];
        loop {
            // Windows tells of a port that is gone as an error to receive.
            if let Ok((len, _)) = outside.recv_from(&mut packet).await {
                let _ = inside.send_to(&packet[..len], to).await;
            }
        }
    });
    at
}

/// Three waves, each with as many connections as there are places, so that
/// every one pushes out the one before. It is no endless loop: the order is
/// what matters, and not the load.
///
/// A wave starts once the person is asked about the peers that must stay.
/// Until its offer is read, a known peer is a stranger like the others here,
/// who share its address, and may be told `busy`.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_fresh_keys_keeps_no_token_or_known_peer_out() {
    let receiver = Receiver::start(true).await;
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::write(&a, "x").unwrap();
    std::fs::write(&b, "y").unwrap();
    let (one, both): ([&Path; 1], [&Path; 2]) = ([&a], [&a, &b]);
    let mut link = receiver.link(Mode::Push, None).await;
    let token = receiver.token(Grant::Push("mine".into()), None);
    let mut push = receiver.link(Mode::Push, Some(&token)).await;

    // More handshakes than there are places, and none of them ends.
    let sockets = receiver.node.endpoint().bound_sockets();
    let port = sockets.iter().find(|s| s.is_ipv4()).unwrap().port();
    let here = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stalled = link.clone();
    stalled.addrs = vec![one_way(here).await];
    let mut handshakes = tokio::task::JoinSet::new();
    let stalling = node(None).await;
    for _ in 0..80 {
        let (stalling, stalled) = (stalling.clone(), stalled.clone());
        handshakes.spawn(async move {
            let _ = stalling.connect_v2(&stalled, 3 * SOON, None).await;
        });
    }
    // A token gets through them, and so does the peer that is known later: it
    // brings a part of each delivery.
    assert!(send(&node(None).await, &push, &one, "d").await.arrived());
    let key = Some([7; 32]);
    let known = node(key).await;
    *receiver.host.takes.lock().unwrap() = Some(vec!["a".into()]);
    for n in 0..3 {
        send(&known, &link, &both, &format!("v1-{n}")).await;
        send_v2(&known, &link, &both, &format!("v2-{n}")).await;
    }
    *receiver.host.takes.lock().unwrap() = None;
    receiver.host.offers.lock().unwrap().clear();
    // Strangers hold every question.
    receiver.host.answer.send_replace(None);
    let mut flood = tokio::task::JoinSet::new();
    let mut held = Vec::new();
    for _ in 0..8 {
        let (stranger, link, a) = (node(None).await, link.clone(), a.clone());
        flood.spawn(async move {
            send_v2(&stranger, &link, &[&a], "d").await;
        });
    }
    let asked = || receiver.host.offers.lock().unwrap().len();
    until("every question is taken", || asked() == 8).await;
    handshakes.shutdown().await;

    // The address with the most connections makes room, so all come from one.
    // A node that was here before may take another, so each wave has new ones.
    (link.addrs, push.addrs) = (vec![here], vec![here]);
    for n in 0..3 {
        let wave = async {
            for _ in 0..8 {
                let stranger = node(None).await;
                let connections = (0..8).map(|_| stranger.connect_v2(&link, SOON, None));
                let connections = n0_future::join_all(connections).await;
                held.push((stranger.clone(), connections));
            }
        };
        // The person's yes comes when the whole wave is there.
        let before = asked();
        let (holder, known) = (node(None).await, node(key).await);
        let (d, v1, v2) = (format!("d{n}"), format!("v1-{n}"), format!("v2-{n}"));
        let sent = async {
            tokio::join!(
                send(&holder, &push, &one, &d),
                send(&known, &link, &both, &v1),
                send_v2(&known, &link, &both, &v2),
            )
        };
        let answered = async {
            until("all three are asked about", || asked() == before + 3).await;
            wave.await;
            receiver.host.answer.send_replace(Some(Ok(())));
        };
        let ((with_token, over_v1, over_v2), ()) = tokio::join!(sent, answered);
        assert!(with_token.arrived(), "wave {n}: {with_token:?}");
        assert!(over_v1.arrived(), "wave {n}: {over_v1:?}");
        assert!(over_v2.arrived(), "wave {n}: {over_v2:?}");
        receiver.host.answer.send_replace(None);
    }
    // Every wave was whole, so each had to push others out.
    assert_eq!(held.iter().flat_map(|(_, all)| all).flatten().count(), 192);
    flood.shutdown().await;
}

/// Too many items for one frame. Nobody has to make them all.
fn large_list() -> Vec<Outgoing> {
    let folder = |n| {
        let mut folder = v2::from_text("");
        folder.item.id = format!("{n}");
        folder.item.kind = ItemKind::Dir;
        folder.item.path = Some(format!("d{n:05}"));
        (folder.item.size, folder.item.mime) = (None, None);
        folder
    };
    (0..10_001).map(folder).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn large_lists_of_strangers_leave_room_for_a_known_peer() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let offer = async |node: &Node| {
        let options = SendOptions {
            delivery_id: Some("large".into()),
            ..SendOptions::default()
        };
        let session = node.connect_v2(&link, SOON, Some(&profile())).await;
        let sent = session.unwrap().send(large_list(), None, options).await;
        sent.unwrap()
    };
    let known = node(None).await;
    *receiver.host.takes.lock().unwrap() = Some(vec!["d00000".into()]);
    assert_eq!(offer(&known).await.declined, None);
    receiver.host.offers.lock().unwrap().clear();
    receiver.host.answer.send_replace(None);

    let asked = || receiver.host.offers.lock().unwrap().len();
    let strangers = n0_future::join_all((0..4).map(|_| async { offer(&node(None).await).await }));
    let others = async {
        until("strangers have all their places", || asked() == 4).await;
        let refused = offer(&node(None).await).await;
        assert_eq!(refused.declined, Some(DeclineReason::Busy));
        let asked = until("the known peer is asked about", || asked() == 5);
        tokio::select! {
            () = asked => {}
            report = offer(&known) => panic!("nobody answered: {report:?}"),
        }
    };
    tokio::select! {
        _ = strangers => panic!("nobody answered"),
        () = others => {}
    }
}

/// An app that runs its own endpoint shows the slot of a code, and another one
/// finds it there.
#[tokio::test]
async fn an_app_shows_its_slot_on_its_own_endpoint() {
    let bind = async || {
        let builder = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal);
        builder
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .unwrap()
    };
    let (shows, looks) = (bind().await, bind().await);
    let shown = Nearby::attach(&shows, true).unwrap();
    let finder = Nearby::attach(&looks, false).unwrap();
    // Of its key, so that no other test, or device here, shows it.
    let id = shows.id();
    let slot = u16::from_le_bytes([id.as_bytes()[0], id.as_bytes()[1]]);
    shown.show_slot(Some(slot));
    let found = finder.find_slot(slot, Duration::from_secs(20)).await;
    assert_eq!(found.unwrap().peer, shows.id().to_string());
    shown.show_slot(None);
    tokio::join!(shows.close(), looks.close());
}

async fn endpoint() -> iroh::Endpoint {
    let builder = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal);
    let builder = builder.relay_mode(iroh::RelayMode::Disabled);
    builder.bind().await.unwrap()
}

/// A service of one test's own, so that nothing else on the network is in it.
fn service(of: &iroh::Endpoint) -> NearbyOptions {
    NearbyOptions {
        service: Some(format!("t-{}", &of.id().to_string()[..8])),
        ..NearbyOptions::default()
    }
}

fn shown(mut options: NearbyOptions) -> NearbyOptions {
    options.advertise = true;
    options
}

/// The next sighting of `peer` that `wanted` takes.
async fn next_of(
    events: &mut BoxStream<Detailed>,
    peer: &iroh::Endpoint,
    wanted: impl Fn(&Detailed) -> bool,
) -> Detailed {
    let id = peer.id().to_string();
    let mut others = Vec::new();
    let found = async {
        loop {
            let event = events.next().await.expect("the watch ended");
            let of = match &event.sighting {
                Sighting::Seen { link, .. } => &link.peer,
                Sighting::Gone(gone) => gone,
            };
            if *of == id && wanted(&event) {
                return event;
            }
            others.push((*of == id, event.user_data));
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(30), found).await;
    found.unwrap_or_else(|_| panic!("only saw (of this peer, text): {others:?}"))
}

fn seen(event: &Detailed) -> bool {
    matches!(event.sighting, Sighting::Seen { .. })
}

fn gone(event: &Detailed) -> bool {
    matches!(event.sighting, Sighting::Gone(_))
}

/// Only a wait shows that something does not happen.
async fn never_seen(events: &mut BoxStream<Detailed>, peer: &iroh::Endpoint) {
    let seen = next_of(events, peer, seen);
    let window = tokio::time::timeout(Duration::from_secs(4), seen).await;
    assert!(window.is_err(), "{window:?}");
}

/// Makes iroh publish again, to every lookup.
fn republish(endpoint: &iroh::Endpoint) {
    let data = "again".parse().unwrap();
    endpoint.set_user_data_for_address_lookup(Some(data));
}

#[tokio::test]
async fn advertising_stops_and_starts_again() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let showing = Nearby::attach_with(&shows, shown(service(&shows))).unwrap();
    let finder = Nearby::attach_with(&looks, service(&shows)).unwrap();
    let mut events = finder.watch_detailed().await;
    next_of(&mut events, &shows, seen).await;

    showing.set_advertise(false);
    republish(&shows);
    next_of(&mut events, &shows, gone).await;
    republish(&shows);
    never_seen(&mut events, &shows).await;

    showing.set_advertise(true);
    next_of(&mut events, &shows, seen).await;
    tokio::join!(shows.close(), looks.close());
}

#[tokio::test]
async fn a_refresh_keeps_the_slot_and_rev_and_ends_watches() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let showing = Nearby::attach(&shows, true).unwrap();
    let finder = Nearby::attach(&looks, false).unwrap();
    // Of its key, so that no other test shows it.
    let slot = u16::from_le_bytes([shows.id().as_bytes()[4], shows.id().as_bytes()[5]]);
    showing.show_slot(Some(slot));
    let mut events = finder.watch_detailed().await;
    let has_slot = |e: &Detailed| {
        let text = e.user_data.as_deref();
        text.is_some_and(|text| text.contains(&format!("slot={slot}")))
    };
    let before = next_of(&mut events, &shows, has_slot).await;

    // A search goes on, and finds what only the new sockets can have heard.
    showing.show_slot(None);
    let without = |e: &Detailed| seen(e) && !has_slot(e);
    next_of(&mut events, &shows, without).await;
    let searching = finder.find_slot(slot, Duration::from_secs(20));
    let refreshing = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        finder.refresh().unwrap();
        showing.show_slot(Some(slot));
        showing.refresh().unwrap();
    };
    let (found, ()) = tokio::join!(searching, refreshing);
    assert_eq!(found.unwrap().peer, shows.id().to_string());
    let ended = async { while events.next().await.is_some() {} };
    tokio::time::timeout(SOON, ended).await.unwrap();
    let mut events = finder.watch_detailed().await;
    let after = next_of(&mut events, &shows, has_slot).await;
    assert_eq!(after.user_data, before.user_data);
    tokio::join!(shows.close(), looks.close());
}

/// On a service of its own: a peer takes longer to leave a crowded one.
#[tokio::test]
async fn a_hidden_peer_stays_hidden_through_a_refresh() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let mut own = shown(service(&shows));
    own.user_data = Some("mine".into());
    let showing = Nearby::attach_with(&shows, own).unwrap();
    let finder = Nearby::attach_with(&looks, service(&shows)).unwrap();
    let mut events = finder.watch_detailed().await;
    next_of(&mut events, &shows, seen).await;

    showing.set_advertise(false);
    showing.refresh().unwrap();
    next_of(&mut events, &shows, gone).await;
    republish(&shows);
    never_seen(&mut events, &shows).await;

    showing.set_advertise(true);
    let after = next_of(&mut events, &shows, seen).await;
    assert_eq!(after.user_data.as_deref(), Some("mine"));
    tokio::join!(shows.close(), looks.close());
}

#[tokio::test]
async fn a_dropped_nearby_is_silent_and_leaves_no_task() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let finder = Nearby::attach_with(&looks, service(&shows)).unwrap();
    let mut events = finder.watch_detailed().await;
    let tasks = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    // The first one, so that what the endpoints start late is counted too.
    let showing = Nearby::attach_with(&shows, shown(service(&shows))).unwrap();
    next_of(&mut events, &shows, seen).await;
    let mut own = showing.watch().await;
    drop(showing);
    let ended = async { while own.next().await.is_some() {} };
    tokio::time::timeout(SOON, ended).await.unwrap();
    republish(&shows);
    next_of(&mut events, &shows, gone).await;
    never_seen(&mut events, &shows).await;

    let before = tasks();
    for round in 0..5 {
        // Something new to say, or the finder, which may still know it, is silent.
        let mut again = shown(service(&shows));
        again.user_data = Some(format!("round {round}"));
        let both = (
            Nearby::attach_with(&shows, again).unwrap(),
            Nearby::attach(&shows, false).unwrap(),
        );
        let said = format!("round {round}");
        next_of(&mut events, &shows, |e| e.user_data.as_ref() == Some(&said)).await;
        drop(both);
    }
    until("every task of the dropped ones ended", || tasks() <= before).await;
    tokio::join!(shows.close(), looks.close());
}

#[tokio::test]
async fn a_new_rev_tells_a_change_from_a_slot() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let showing = Nearby::attach(&shows, true).unwrap();
    let finder = Nearby::attach(&looks, false).unwrap();
    let mut events = finder.watch_detailed().await;
    let first = next_of(&mut events, &shows, seen).await.rev.unwrap();
    // Of its key, so that no other test shows it.
    let slot = u16::from_le_bytes([shows.id().as_bytes()[2], shows.id().as_bytes()[3]]);
    let slot_text = format!("slot={slot}");
    let has_slot = |e: &Detailed| {
        let text = e.user_data.as_deref();
        text.is_some_and(|text| text.contains(&slot_text))
    };

    showing.show_slot(Some(slot));
    let with = next_of(&mut events, &shows, has_slot).await;
    assert_eq!(with.rev.as_ref(), Some(&first));

    showing.details_changed();
    let renewed = |e: &Detailed| e.rev.as_ref().is_some_and(|rev| *rev != first);
    let changed = next_of(&mut events, &shows, renewed).await;
    assert!(has_slot(&changed), "the slot stays: {changed:?}");

    showing.show_slot(None);
    let without = next_of(&mut events, &shows, |e| seen(e) && !has_slot(e)).await;
    assert_eq!(without.rev, changed.rev);
    tokio::join!(shows.close(), looks.close());
}

#[tokio::test]
async fn an_apps_own_service_runs_beside_peerdrop() {
    let (shows, looks) = (endpoint().await, endpoint().await);
    let mut own = shown(service(&shows));
    own.user_data = Some("one".into());
    let own = Nearby::attach_with(&shows, own).unwrap();
    let public = Nearby::attach(&shows, false).unwrap();
    let own_finder = Nearby::attach_with(&looks, service(&shows)).unwrap();
    let public_finder = Nearby::attach(&looks, false).unwrap();
    let mut own_events = own_finder.watch_detailed().await;
    let mut public_events = public_finder.watch_detailed().await;

    let says = |text: &'static str| move |e: &Detailed| e.user_data.as_deref() == Some(text);
    let found = next_of(&mut own_events, &shows, says("one")).await;
    assert_eq!(found.rev, None);
    never_seen(&mut public_events, &shows).await;

    own.set_user_data(Some("two".into())).unwrap();
    next_of(&mut own_events, &shows, says("two")).await;

    // Now the other way round.
    own.set_advertise(false);
    public.set_advertise(true);
    let found = next_of(&mut public_events, &shows, seen).await;
    assert!(found.rev.is_some(), "not the app's text: {found:?}");
    next_of(&mut own_events, &shows, gone).await;
    never_seen(&mut own_events, &shows).await;

    assert!(public.set_user_data(Some("mine".into())).is_err());
    assert!(own.set_user_data(Some("x".repeat(246))).is_err());
    let mut named = NearbyOptions {
        user_data: Some("mine".into()),
        ..NearbyOptions::default()
    };
    assert!(Nearby::attach_with(&shows, named.clone()).is_err());
    named.service = Some("a.b".into());
    assert!(Nearby::attach_with(&shows, named).is_err());
    tokio::join!(shows.close(), looks.close());
}
