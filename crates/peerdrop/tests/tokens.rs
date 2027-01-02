//! Capability tokens end to end: what they open, what they refuse, and how
//! their uses are counted (spec §3.4).
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Operation, Policy, Token};
use peerdrop::v2::Chosen;
use peerdrop::wire::{
    Auth, DeclineReason, FailReason, Hello, Item, ItemKind, Message, Offer, PROTOCOL, capability,
};
use peerdrop::{
    Destination, Error, Event, Events, FetchOptions, Folder, FolderOptions, Incoming, Node,
    SendEnd, SendOptions, from_reader,
};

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

/// The offer is out and the holder's person thinks (#455).
#[tokio::test]
async fn a_share_withdrawn_before_the_yes_sends_nothing() {
    let receiver = Receiver::start(false).await;
    let host = &receiver.host;
    host.shares_openly.store(true, Ordering::Relaxed);
    // In memory, so all of it is ready at the first look.
    let flow = Arc::new(Flow::default());
    *host.extra.lock().unwrap() = vec![Generated::file("a", 5, &flow)];
    let me = node(None).await;
    for (v2, by_token) in [(false, true), (true, true), (false, false), (true, false)] {
        let say = format!("v2: {v2}, by token: {by_token}");
        let token = by_token.then(|| receiver.token(Grant::Pull("album".into()), Some(1)));
        if !by_token {
            let mine = me.link(Mode::Push, None).await;
            host.state.import_paired(mine, "Phone", 1).unwrap();
        }
        let link = receiver.link(Mode::Pull, token.as_ref()).await;
        let state = Arc::new(State::new(Memory::default()));
        let to = tempfile::tempdir().unwrap();
        let folder = Folder::open(to.path(), FolderOptions::default()).unwrap();
        let destination: Box<dyn Destination> = Box::new(folder.delivery(&link.peer, "d"));
        let (issuer, id, holder) = (host.state.clone(), token.map(|t| t.id()), me.id());
        let spent = id.clone();
        let withdraw = move || match id {
            Some(id) => assert!(issuer.revoke(&id).unwrap()),
            None => assert!(issuer.unpair(&holder).unwrap()),
        };
        let (secret, options) = (link.token.as_ref(), FetchOptions::default());
        let fetched = if v2 {
            let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
            let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
                withdraw();
                Box::pin(async move { Ok((offer.items, destination)) })
            };
            session.fetch(&state, secret, options, choose).await
        } else {
            let choose = async move |_: &Offer, items: Vec<Item>| {
                withdraw();
                Ok((items, destination))
            };
            let session = dial(&me, &link).await;
            session.fetch(&state, secret, options, choose).await
        };
        assert!(!fetched.is_ok_and(|report| report.arrived()), "{say}");
        assert!(files_in(to.path()).is_empty(), "{say}");
        until("the issuer knows", || {
            !host.shared.lock().unwrap().is_empty()
        })
        .await;
        let sent = host.shared.lock().unwrap().pop().unwrap();
        assert!(sent.cancelled, "{say}: {sent:?}");
        assert_eq!(sent.items[0].end, SendEnd::Cancelled, "{say}");
        assert_eq!(flow.made.load(Ordering::Relaxed), 0, "{say}");
        if let Some(id) = spent {
            assert_eq!(host.state.uses(&id).unwrap(), 0, "{say}");
        }
    }
}

/// The offer of v1 holds the text itself, and that of v2 the names.
#[tokio::test]
async fn a_peer_unpaired_before_the_offer_gets_none() {
    let receiver = Receiver::start(false).await;
    let host = &receiver.host;
    host.shares_openly.store(true, Ordering::Relaxed);
    *host.text.lock().unwrap() = Some("a note".into());
    let me = node(None).await;
    let link = receiver.link(Mode::Pull, None).await;
    let state = Arc::new(State::new(Memory::default()));
    for v2 in [false, true] {
        let mine = me.link(Mode::Push, None).await;
        host.state.import_paired(mine, "Phone", 1).unwrap();
        *host.unpairs.lock().unwrap() = Some(me.id());
        let options = FetchOptions::default();
        let fetched = if v2 {
            let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
            let choose = |_: Incoming| -> BoxFuture<Chosen> { panic!("an offer came") };
            session.fetch(&state, None, options, choose).await
        } else {
            let session = dial(&me, &link).await;
            let choose = async |_: &Offer, _: Vec<Item>| panic!("an offer came");
            session.fetch(&state, None, options, choose).await
        };
        assert!(
            matches!(fetched, Err(Error::Declined(DeclineReason::Unauthorized))),
            "v2: {v2}: {fetched:?}"
        );
    }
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
async fn a_v1_share_reports_only_the_selection_even_when_the_last_write_fails() {
    let receiver = Receiver::start(false).await;
    let host = &receiver.host;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "album").unwrap();
    *host.share.lock().unwrap() = vec![dir.path().join("a")];
    *host.text.lock().unwrap() = Some("a note".into());
    let token = receiver.token(Grant::Pull("album".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let me = node(None).await;
    let session = dial(&me, &link).await;
    let state = Arc::new(State::new(Memory::default()));
    let to = tempfile::tempdir().unwrap();
    let folder = Folder::open(to.path(), FolderOptions::default()).unwrap();
    let choose = async |offer: &Offer, mut items: Vec<Item>| {
        // The text in the offer already cost a use. Only the final write remains.
        assert_eq!(host.state.uses(&token.id()).unwrap(), 1);
        assert!(host.sharing.lock().unwrap().is_empty());
        host.dead.store(true, Ordering::SeqCst);
        items.retain(|i| i.kind == ItemKind::File);
        let to: Box<dyn Destination> = Box::new(folder.delivery(&link.peer, offer.delivery()));
        Ok((items, to))
    };
    let options = FetchOptions::default();
    let report = session
        .fetch(&state, link.token.as_ref(), options, choose)
        .await
        .unwrap();
    let taken = host.sharing.lock().unwrap().clone();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].path.as_deref(), Some("a"));
    until("the watch ends", || !host.shared.lock().unwrap().is_empty()).await;
    assert_eq!(
        host.shared.lock().unwrap()[0].delivery_id,
        report.delivery_id
    );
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

/// A share is live, but a delivery is what its first offer said (v2 §8.4).
#[tokio::test]
async fn a_share_that_changes_during_a_fetch_needs_another_use() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    let content = noise(40_000_000);
    std::fs::write(&path, &content).unwrap();
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    *receiver.host.share.lock().unwrap() = vec![path.clone()];
    let token = receiver.token(Grant::Pull("album".into()), Some(1));
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let to = tempfile::tempdir().unwrap();
    let state = Arc::new(State::new(Memory::default()));
    let me = node(None).await;
    let (tx, mut moved) = tokio::sync::mpsc::unbounded_channel();
    let cut = FetchOptions {
        events: Events::new(move |event| {
            let _ = tx.send(event);
        }),
        ..FetchOptions::default()
    };
    let fetching = tokio::spawn({
        let (me, state, to) = (me.clone(), state.clone(), to.path().to_owned());
        async move { fetch(&me, &link, &state, &to, cut).await }
    });
    let moving = |e| matches!(e, Some(Event::Progress { done, .. }) if done > 0);
    while !moving(moved.recv().await) {}
    let receiver = receiver.restart().await;
    let first = fetching.await.unwrap().unwrap();
    assert!(!first.arrived(), "{first:?}");
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let again = || FetchOptions {
        delivery_id: Some(first.delivery_id.clone()),
        ..FetchOptions::default()
    };
    let uses = || receiver.host.state.uses(&token.id()).unwrap();

    std::fs::write(&path, "edited").unwrap();
    for options in [again(), FetchOptions::default()] {
        let edited = fetch(&me, &link, &state, to.path(), options).await;
        assert!(
            matches!(edited, Err(Error::Declined(DeclineReason::TokenUsedUp))),
            "{edited:?}"
        );
    }
    assert_eq!(uses(), 1);
    assert_eq!(files_in(to.path()), []);

    // Nothing is lost: with the file as it was, the same use still pays.
    std::fs::write(&path, &content).unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    let last = fetch(&me, &link, &state, to.path(), again()).await.unwrap();
    assert!(last.arrived(), "{last:?}");
    assert_eq!(uses(), 1);
    assert_eq!(files_in(to.path()), [("a".to_owned(), content)]);
}

#[tokio::test]
async fn a_pull_is_held_to_its_bytes() {
    let receiver = Receiver::start(false).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "123456").unwrap();
    *receiver.host.share.lock().unwrap() = vec![dir.path().join("a")];
    let token = limited(&receiver, Grant::Pull("album".into()), |t| {
        t.max_total_bytes = Some(11);
    });
    let link = receiver.link(Mode::Pull, Some(&token)).await;
    let state = Arc::new(State::new(Memory::default()));
    let (me, to) = (node(None).await, tempfile::tempdir().unwrap());
    let get = async || fetch(&me, &link, &state, to.path(), FetchOptions::default()).await;
    assert!(get().await.unwrap().arrived());
    let more = get().await;
    assert!(
        matches!(more, Err(Error::Declined(DeclineReason::TokenUsedUp))),
        "{more:?}"
    );
    assert_eq!(receiver.host.state.bytes_used(&token.id()).unwrap(), 6);
}

fn limited(receiver: &Receiver, grant: Grant, limit: impl FnOnce(&mut Token)) -> Token {
    let mut token = Token::new(grant, Policy::AutoAccept);
    limit(&mut token);
    receiver.host.state.issue(&token).unwrap();
    token
}

/// Sends one item over the version, and says how it ended.
async fn give(
    v2: bool,
    node: &Node,
    link: &Link,
    delivery: &str,
    content: &[u8],
    known: bool,
) -> Result<SendEnd, DeclineReason> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(delivery);
    std::fs::write(&path, content).unwrap();
    // A retry is of the same file, so it has the same time.
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + SOON).unwrap();
    let pipe = Box::pin(std::io::Cursor::new(content.to_vec()));
    let options = SendOptions {
        delivery_id: Some(delivery.to_owned()),
        ..SendOptions::default()
    };
    let token = link.token.as_ref();
    let report = if v2 {
        let items = match known {
            true => peerdrop::v2::from_paths(&[path]).unwrap().items,
            false => vec![peerdrop::v2::from_reader(delivery, pipe)],
        };
        let session = node.connect_v2(link, SOON, Some(&profile())).await.unwrap();
        session.send(items, token, options).await.unwrap()
    } else {
        let items = match known {
            true => peerdrop::from_paths(&[path]).unwrap().items,
            false => vec![from_reader(delivery, pipe).unwrap()],
        };
        let session = dial(node, link).await;
        session.send(items, token, options).await.unwrap()
    };
    // Only seen when the test fails.
    println!("{report:?}");
    match report.declined {
        Some(reason) => Err(reason),
        None => Ok(report.items[0].end),
    }
}

#[tokio::test]
async fn pushes_are_held_to_their_bytes_in_both_versions() {
    for v2 in [false, true] {
        let receiver = Receiver::start(false).await;
        let million = || {
            limited(&receiver, Grant::Push(".".into()), |t| {
                t.max_total_bytes = Some(1_000_000);
            })
        };
        let link = receiver.link(Mode::Push, Some(&million())).await;
        let me = node(None).await;
        let saved = |end| assert_eq!(end, Ok(SendEnd::Saved), "v2 {v2}");
        // Nobody knew that this one is too long until it was.
        let long = give(v2, &me, &link, "long", &noise(1_000_001), false).await;
        assert_eq!(long, Ok(SendEnd::Failed(FailReason::TooLarge)), "v2 {v2}");
        assert!(receiver.names().is_empty());

        let (token, half) = (million(), noise(500_000));
        let link = receiver.link(Mode::Push, Some(&token)).await;
        let used = || receiver.host.state.bytes_used(&token.id()).unwrap();
        saved(give(v2, &me, &link, "one", &half, true).await);
        assert_eq!(used(), 500_000);
        let over = give(v2, &me, &link, "over", &noise(500_001), true).await;
        assert_eq!(over.err(), Some(DeclineReason::TokenUsedUp));
        // Exactly the rest, as it comes.
        saved(give(v2, &me, &link, "two", &half, false).await);
        assert_eq!(used(), 1_000_000);
        let more = give(v2, &me, &link, "more", b"x", false).await;
        assert_eq!(more.err(), Some(DeclineReason::TokenUsedUp));
        assert_eq!(receiver.names(), ["one", "two"]);
    }
}

/// More items than one page holds, with a file on the first and on the last.
#[tokio::test]
async fn an_offer_in_pages_is_held_to_the_bytes_of_them_all() {
    let items = || {
        let file = |at: &str, size| {
            let mut file = peerdrop::v2::from_text(&"x".repeat(size));
            file.item.id = at.into();
            file.item.path = Some(at.into());
            file
        };
        let dir = |n: u32| {
            let mut dir = file(&format!("{n:05}"), 0);
            (dir.item.kind, dir.item.size) = (ItemKind::Dir, None);
            (dir.item.mime, dir.source) = (None, None);
            dir
        };
        let mut items: Vec<_> = (1..=10_000).map(dir).collect();
        items.insert(0, file("00000", 600));
        items.push(file("99999", 400));
        items
    };
    let receiver = Receiver::start(false).await;
    // Whoever asks got past the token, and nothing has to be saved.
    let no = DeclineReason::UserDeclined;
    receiver.host.answer.send_replace(Some(Err(no)));
    let me = node(None).await;
    for (bytes, reason) in [(1000, no), (999, DeclineReason::TokenUsedUp)] {
        let token = limited(&receiver, Grant::Push(".".into()), |t| {
            t.max_total_bytes = Some(bytes);
        });
        let link = receiver.link(Mode::Push, Some(&token)).await;
        let session = me.connect_v2(&link, SOON, Some(&profile())).await.unwrap();
        let report = session.send(items(), link.token.as_ref(), SendOptions::default());
        assert_eq!(report.await.unwrap().declined, Some(reason), "{bytes}");
    }
    let asked: Vec<_> = receiver.host.offers.lock().unwrap().drain(..).collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].items.len(), 10_002);
    assert!(asked[0].token.is_some());
}

/// Nor what it left unfinished (v2 §8.4): a retry is checked like any offer.
#[tokio::test]
async fn a_token_that_is_over_does_not_carry_on_a_cut_push() {
    for v2 in [false, true] {
        let receiver = Receiver::start(false).await;
        let mut token = receiver.token(Grant::Push(".".into()), Some(1));
        let me = node(None).await;
        let content = Arc::new(noise(40_000_000));
        let link = receiver.link(Mode::Push, Some(&token)).await;
        let sending = tokio::spawn({
            let (me, content) = (me.clone(), content.clone());
            async move { give(v2, &me, &link, "d", &content, true).await }
        });
        let inbox = receiver.host.inbox.clone();
        until("it started", || !partials(&inbox).is_empty()).await;
        let receiver = receiver.restart().await;
        let cut = sending.await.unwrap();
        assert!(!matches!(cut, Ok(SendEnd::Saved)), "v2 {v2}: {cut:?}");
        let link = receiver.link(Mode::Push, Some(&token)).await;
        let state = &receiver.host.state;

        token.expires_ms = Some(1);
        state.issue(&token).unwrap();
        let expired = give(v2, &me, &link, "d", &content, true).await;
        assert_eq!(expired, Err(DeclineReason::TokenExpired), "v2 {v2}");
        state.revoke(&token.id()).unwrap();
        let revoked = give(v2, &me, &link, "d", &content, true).await;
        assert_eq!(revoked, Err(DeclineReason::TokenInvalid), "v2 {v2}");
        assert!(receiver.names().is_empty() && receiver.host.offers.lock().unwrap().is_empty());

        // It was the token that stopped it, and nothing else.
        token.expires_ms = None;
        state.issue(&token).unwrap();
        let last = give(v2, &me, &link, "d", &content, true).await;
        assert_eq!(last, Ok(SendEnd::Saved), "v2 {v2}");
        assert_eq!(state.uses(&token.id()).unwrap(), 1);
    }
}

#[tokio::test]
async fn a_token_of_one_peer_looks_unknown_to_every_other() {
    for v2 in [false, true] {
        let receiver = Receiver::start(false).await;
        let (me, other) = (node(None).await, node(None).await);
        let mine = limited(&receiver, Grant::Push(".".into()), |t| {
            t.allowed_peer = Some(me.id());
        });
        let first = limited(&receiver, Grant::Push(".".into()), |t| {
            t.lock_to_first_peer = true;
        });
        for token in [&mine, &first] {
            let link = receiver.link(Mode::Push, Some(token)).await;
            let id = token.id();
            let used = give(v2, &me, &link, &id, b"x", true).await;
            assert_eq!(used, Ok(SendEnd::Saved), "v2 {v2}");
            let theirs = give(v2, &other, &link, "theirs", b"x", true).await;
            assert_eq!(theirs.err(), Some(DeclineReason::TokenInvalid), "v2 {v2}");
            receiver.host.state.revoke(&id).unwrap();
            let revoked = give(v2, &me, &link, "late", b"x", true).await;
            assert_eq!(revoked.err(), Some(DeclineReason::TokenInvalid), "v2 {v2}");
        }
        assert_eq!(receiver.names().len(), 2);
    }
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
