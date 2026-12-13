//! Capability tokens end to end: what they open, what they refuse, and how
//! their uses are counted (spec §3.4).
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Operation, Token};
use peerdrop::wire::{Auth, DeclineReason, Hello, Message, PROTOCOL, capability};
use peerdrop::{Error, Event, Events, FetchOptions, Node, SendEnd, SendOptions, from_reader};

/// A proof made by hand for the greeting `hello`.
fn prove(token: &Token, hello: &Hello, link: &Link, me: &Node, operation: Operation) -> Auth {
    let challenge = hello.challenge.as_ref().unwrap();
    let challenge = data_encoding::HEXLOWER.decode(challenge.as_bytes());
    let challenge = challenge.unwrap().try_into().unwrap();
    token
        .secret
        .prove(&challenge, &link.peer, &me.id(), operation)
}

#[tokio::test]
async fn a_token_opens_one_folder_and_nothing_else() {
    let receiver = Receiver::start(false).await;
    let token = receiver.token(Grant::Push("only-here".into()), None);
    let sender = node(None).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, "x").unwrap();
    let link = receiver.link(Mode::Push, Some(&token)).await;
    assert!(send(&sender, &link, &[&path], "d").await.arrived());
    assert_eq!(receiver.names(), ["only-here/a"]);
    // The same token does not fetch.
    let state = Arc::new(State::new(Memory::default()));
    let to = tempfile::tempdir().unwrap();
    let fetched = fetch(&sender, &link, &state, to.path(), FetchOptions::default()).await;
    assert!(
        matches!(fetched, Err(Error::Declined(DeclineReason::TokenInvalid))),
        "{fetched:?}"
    );
    receiver.host.state.revoke(&token.id()).unwrap();
    let report = send(&sender, &link, &[&path], "d2").await;
    assert_eq!(report.declined, Some(DeclineReason::TokenInvalid));
}

#[tokio::test]
async fn a_proof_works_once() {
    let receiver = Receiver::start(false).await;
    let token = receiver.token(Grant::Push(".".into()), None);
    let sender = node(None).await;
    let link = receiver.link(Mode::Push, Some(&token)).await;
    // A good proof gets as far as the items, of which none can be taken.
    let (good, bad) = (DeclineReason::Unsupported, DeclineReason::TokenInvalid);
    let mut raw = Raw::dial(&sender, &link).await;
    let mut steps = 0;
    let mut offered = async |raw: &mut Raw, auth: &Auth, expected| {
        steps += 1;
        let id = format!("t{steps}");
        let mut offer = offer(&id, &id, vec![file("1", "../x", Some(0))]);
        offer.auth = Some(auth.clone());
        raw.say(Message::Offer(offer)).await;
        let Some(Message::Decline { reason, .. }) = raw.hear().await else {
            panic!("not declined");
        };
        assert_eq!(reason, expected, "step {steps}");
    };
    let hello = raw.greet(&capability::ALL).await;
    let auth = prove(&token, &hello, &link, &sender, Operation::Offer);
    offered(&mut raw, &auth, good).await;
    offered(&mut raw, &auth, bad).await;
    // A new greeting on the same stream brings a new challenge.
    raw.greet(&capability::ALL).await;
    offered(&mut raw, &auth, bad).await;
    let hello = raw.greet(&capability::ALL).await;
    let auth = prove(&token, &hello, &link, &sender, Operation::Offer);
    offered(&mut raw, &auth, good).await;
    // Without a greeting there is nothing to prove against.
    let mut raw = Raw::dial(&sender, &link).await;
    offered(&mut raw, &auth, bad).await;
}

#[tokio::test]
async fn one_use_lets_one_delivery_in_and_lets_it_finish() {
    let receiver = Receiver::start(false).await;
    let token = receiver.token(Grant::Push(".".into()), Some(1));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, noise(100_000)).unwrap();
    let link = receiver.link(Mode::Push, Some(&token)).await;
    let sender = node(None).await;
    let answer = &receiver.host.answer;
    // A refused offer gives the use back.
    answer.send_replace(Some(Err(DeclineReason::UserDeclined)));
    let report = send(&sender, &link, &[&path], "refused").await;
    assert_eq!(report.declined, Some(DeclineReason::UserDeclined));
    // Two race: the second finds it reserved, then gone.
    answer.send_replace(None);
    let racing = {
        let (sender, link, path) = (sender.clone(), link.clone(), path.clone());
        tokio::spawn(async move { send(&sender, &link, &[&path], "winner").await })
    };
    let offers = &receiver.host.offers;
    until("the first is asked", || offers.lock().unwrap().len() == 2).await;
    let report = send(&sender, &link, &[&path], "loser").await;
    assert_eq!(report.declined, Some(DeclineReason::Busy));
    answer.send_replace(Some(Ok(())));
    assert!(racing.await.unwrap().arrived());
    let report = send(&sender, &link, &[&path], "loser").await;
    assert_eq!(report.declined, Some(DeclineReason::TokenUsedUp));
    // The winner may come back, also after a restart; another peer may not.
    let receiver = receiver.restart().await;
    let link = receiver.link(Mode::Push, Some(&token)).await;
    assert!(send(&sender, &link, &[&path], "winner").await.arrived());
    let report = send(&node(None).await, &link, &[&path], "winner").await;
    assert_eq!(report.declined, Some(DeclineReason::TokenUsedUp));
    assert_eq!(receiver.names(), ["a"]);
}

#[tokio::test]
async fn revoking_a_token_stops_what_it_started() {
    let mut receiver = Receiver::start(false).await;
    let token = receiver.token(Grant::Push(".".into()), None);
    let link = receiver.link(Mode::Push, Some(&token)).await;
    let sender = node(None).await;
    let (mut endless, reader) = tokio::io::duplex(1 << 20);
    tokio::io::AsyncWriteExt::write_all(&mut endless, &noise(600_000))
        .await
        .unwrap();
    let items = vec![from_reader("endless", Box::pin(reader)).unwrap()];
    let session = dial(&sender, &link).await;
    let secret = token.secret.clone();
    let sending = tokio::spawn(async move {
        session
            .send(items, Some(&secret), SendOptions::default())
            .await
    });
    let inbox = receiver.host.inbox.clone();
    until("it started", || !partials(&inbox).is_empty()).await;
    receiver.host.state.revoke(&token.id()).unwrap();
    let report = sending.await.unwrap().unwrap();
    assert_eq!(report.items[0].end, SendEnd::Cancelled);
    assert!(receiver.report().await.cancelled);
}

#[tokio::test]
async fn a_share_is_fetched_once_per_use_and_carried_on_by_its_id() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "album").unwrap();
    *receiver.host.share.lock().unwrap() = vec![dir.path().join("a")];
    *receiver.host.text.lock().unwrap() = Some("a note".into());
    let token = receiver.token(Grant::Pull("album".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let to = tempfile::tempdir().unwrap();
    let state = Arc::new(State::new(Memory::default()));
    let me = node(None).await;
    let first = fetch(&me, &link, &state, to.path(), FetchOptions::default())
        .await
        .unwrap();
    assert!(first.arrived() && first.error.is_none(), "{first:?}");
    let saved = |name: &str| std::fs::read_to_string(to.path().join(name)).unwrap();
    assert_eq!(saved("a"), "album");
    assert_eq!(saved("message.txt"), "a note");
    let shared = &receiver.host.shared;
    until("the sender knows", || shared.lock().unwrap().len() == 1).await;
    assert!(shared.lock().unwrap()[0].arrived());
    // The same delivery again costs no use and makes no copy.
    let again = FetchOptions {
        delivery_id: Some(first.delivery_id.clone()),
        ..FetchOptions::default()
    };
    let second = fetch(&me, &link, &state, to.path(), again.clone())
        .await
        .unwrap();
    assert!(second.arrived());
    assert_eq!(second.delivery_id, first.delivery_id);
    assert_eq!(std::fs::read_dir(to.path()).unwrap().count(), 2);
    // A new delivery needs a use of its own.
    let third = fetch(&me, &link, &state, to.path(), FetchOptions::default()).await;
    assert!(
        matches!(third, Err(Error::Declined(DeclineReason::TokenUsedUp))),
        "{third:?}"
    );
    // On another token that delivery is unknown: nothing is taken unasked.
    let token = receiver.token(Grant::Pull("album".into()), None);
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let gone = fetch(&me, &link, &state, to.path(), again).await;
    assert!(matches!(gone, Err(Error::DeliveryGone)), "{gone:?}");
}

#[tokio::test]
async fn a_text_whose_offer_was_lost_is_fetched_again_on_the_same_use() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "album").unwrap();
    *receiver.host.share.lock().unwrap() = vec![dir.path().join("a")];
    *receiver.host.text.lock().unwrap() = Some("a note".into());
    let token = receiver.token(Grant::Pull("note".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let me = node(None).await;
    let mut raw = Raw::dial(&me, &link).await;
    let hello = raw.greet(&capability::ALL).await;
    raw.say(Message::Fetch {
        protocol: PROTOCOL,
        auth: Some(prove(&token, &hello, &link, &me, Operation::Fetch)),
        delivery_id: None,
    })
    .await;
    let Some(Message::Offer(lost)) = raw.hear().await else {
        panic!("no offer");
    };
    raw.conn.close(9u32.into(), b"lost");
    let state = Arc::new(State::new(Memory::default()));
    let to = tempfile::tempdir().unwrap();
    let report = fetch(&me, &link, &state, to.path(), FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(report.delivery_id, lost.delivery());
    assert!(report.arrived());
}

/// The app that fetches need not keep the delivery id itself.
#[tokio::test]
async fn a_cut_fetch_carries_on_where_it_stopped() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    let content = noise(40_000_000);
    std::fs::write(dir.path().join("a"), &content).unwrap();
    *receiver.host.share.lock().unwrap() = vec![dir.path().join("a")];
    let token = receiver.token(Grant::Pull("album".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let to = tempfile::tempdir().unwrap();
    let state = Arc::new(State::new(Memory::default()));
    let me = node(None).await;
    let (tx, mut moved) = tokio::sync::mpsc::unbounded_channel();
    let cut = FetchOptions {
        carry_on: true,
        events: Events::new(move |event| {
            let _ = tx.send(event);
        }),
        ..FetchOptions::default()
    };
    let fetching = tokio::spawn({
        let (me, link, state, to) = (me.clone(), link, state.clone(), to.path().to_owned());
        async move { fetch(&me, &link, &state, &to, cut).await }
    });
    let moving = |e| matches!(e, Some(Event::Progress { done, .. }) if done > 0);
    while !moving(moved.recv().await) {}
    let receiver = receiver.restart().await;
    let first = fetching.await.unwrap().unwrap();
    assert!(first.error.is_some() && !first.arrived(), "{first:?}");
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let resumed = Arc::new(AtomicU64::new(0));
    let again = || FetchOptions {
        carry_on: true,
        events: Events::new({
            let resumed = resumed.clone();
            move |event| {
                if let Event::Resumed(from) = event {
                    resumed.store(from, Ordering::Relaxed);
                }
            }
        }),
        ..FetchOptions::default()
    };
    let second = fetch(&me, &link, &state, to.path(), again()).await.unwrap();
    assert!(second.arrived(), "{second:?}");
    assert_eq!(second.delivery_id, first.delivery_id);
    assert!(resumed.load(Ordering::Relaxed) > 0);
    assert_eq!(files_in(to.path()), [("a".to_owned(), content)]);
    // It arrived, so the next fetch is a new delivery, and the use is spent.
    let third = fetch(&me, &link, &state, to.path(), again()).await;
    assert!(
        matches!(third, Err(Error::Declined(DeclineReason::TokenUsedUp))),
        "{third:?}"
    );
}

#[tokio::test]
async fn a_list_too_long_to_send_says_so_and_spends_nothing() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    for n in 1..=peerdrop::wire::MAX_ITEMS {
        std::fs::write(dir.path().join(n.to_string()), "").unwrap();
    }
    *receiver.host.share.lock().unwrap() = vec![dir.path().to_path_buf()];
    *receiver.host.text.lock().unwrap() = Some("one more".into());
    let token = receiver.token(Grant::Pull("all".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let to = tempfile::tempdir().unwrap();
    let state = Arc::new(State::new(Memory::default()));
    let me = node(None).await;
    let many = fetch(&me, &link, &state, to.path(), FetchOptions::default()).await;
    assert!(
        matches!(many, Err(Error::Declined(DeclineReason::TooLarge))),
        "{many:?}"
    );
    // Split, it goes on the same use.
    *receiver.host.share.lock().unwrap() = vec![dir.path().join("1")];
    let few = fetch(&me, &link, &state, to.path(), FetchOptions::default()).await;
    assert!(few.unwrap().arrived());
}

#[tokio::test]
async fn strangers_cannot_push_out_one_who_waits_for_an_answer() {
    let receiver = Receiver::start(true).await;
    receiver.host.answer.send_replace(None);
    let token = receiver.token(Grant::Push(".".into()), None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    std::fs::write(&path, "x").unwrap();
    let waiting = {
        let link = receiver.link(Mode::Push, Some(&token)).await;
        tokio::spawn(async move { send(&node(None).await, &link, &[&path], "d").await })
    };
    let offers = &receiver.host.offers;
    until("it is asked", || offers.lock().unwrap().len() == 1).await;
    let link = receiver.link(Mode::Push, None).await;
    let mut idle = Vec::new();
    for _ in 0..9 {
        let stranger = node(None).await;
        for _ in 0..8 {
            let mut raw = Raw::dial(&stranger, &link).await;
            raw.greet(&[]).await;
            idle.push((stranger.clone(), raw));
        }
    }
    receiver.host.answer.send_replace(Some(Ok(())));
    assert!(waiting.await.unwrap().arrived());
}
