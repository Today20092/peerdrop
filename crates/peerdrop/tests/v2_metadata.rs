//! Execute bits and links (§11.4), and hints for texts (§11.10): off unless both people turn them on, and
//! a token permits them.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::capability::{X_EXEC_MODE, X_SYMLINK, X_TEXT_INTENT};
use peerdrop::v2::{Chosen, TextIntent, from_text_as};
use peerdrop::wire::{DeclineReason, Item, ItemKind};
use peerdrop::{
    Error, FetchOptions, Folder, FolderOptions, Incoming, Outgoing, ReceiveReport, SendEnd,
    SendOptions, SendReport,
};

const BOTH: [&str; 2] = [X_EXEC_MODE, X_SYMLINK];

/// An id is the last part of the path.
fn id(path: &str) -> String {
    path.rsplit('/').next().unwrap().into()
}

fn link_to(path: &str, target: &str) -> Outgoing {
    let item = Item {
        id: id(path),
        kind: ItemKind::Link,
        path: Some(path.into()),
        link: Some(target.into()),
        ..Item::default()
    };
    Outgoing { item, source: None }
}

fn runnable(name: &str) -> Outgoing {
    let mut file = known(name, 3);
    file.item.id = id(name);
    file.item.exec = true;
    file
}

async fn send(
    receiver: &Receiver,
    token: Option<&Token>,
    experiments: &[&str],
    items: Vec<Outgoing>,
) -> Result<SendReport, Error> {
    let link = on_the_lan(receiver.link(Mode::Push, token).await);
    let sender = node(None).await;
    let me = profile();
    let session = sender.connect_v2_with(&link, SOON, Some(&me), experiments);
    let session = session.await?;
    session
        .send(items, link.token.as_ref(), SendOptions::default())
        .await
}

fn end(report: &SendReport, id: &str) -> SendEnd {
    report.items.iter().find(|i| i.id == id).unwrap().end
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_capability_a_link_stops_the_send_and_an_execute_bit_is_left_out() {
    let receiver = Receiver::start(true).await;
    let link = vec![link_to("d/l", "a"), runnable("run")];
    let sent = send(&receiver, None, &BOTH, link).await;
    assert!(
        matches!(sent, Err(Error::Unsupported(X_SYMLINK))),
        "{sent:?}"
    );
    assert!(receiver.host.offers.lock().unwrap().is_empty());

    let items = || vec![runnable("run"), known("plain", 3)];
    let report = send(&receiver, None, &BOTH, items()).await.unwrap();
    assert!(report.arrived(), "{report:?}");
    assert_eq!(report.exec_not_sent, 1, "the sender's person hears of it");
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    assert!(offered.items.iter().all(|i| !i.exec));

    *receiver.host.takes.lock().unwrap() = Some(vec!["plain".into()]);
    let report = send(&receiver, None, &BOTH, items()).await.unwrap();
    assert_eq!(end(&report, "run"), SendEnd::Skipped);
    assert_eq!(report.exec_not_sent, 0);
    *receiver.host.takes.lock().unwrap() = None;

    *receiver.host.metadata.lock().unwrap() = vec![X_EXEC_MODE];
    let report = send(&receiver, None, &BOTH, items()).await.unwrap();
    assert!(report.arrived(), "{report:?}");
    assert_eq!(report.exec_not_sent, 0);
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    assert_eq!(offered.items.iter().filter(|i| i.exec).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_counts_only_new_executables() {
    let mut receiver = Receiver::start(true).await;
    *receiver.host.metadata.lock().unwrap() = vec![X_EXEC_MODE];
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let sender = node(None).await;
    for selection in [Some(vec!["first".into()]), None] {
        *receiver.host.takes.lock().unwrap() = selection;
        let session = sender.connect_v2_with(&link, SOON, None, &[X_EXEC_MODE]);
        let options = SendOptions {
            delivery_id: Some("same".into()),
            ..SendOptions::default()
        };
        let items = vec![runnable("first"), runnable("second")];
        let sent = session
            .await
            .unwrap()
            .send(items, None, options)
            .await
            .unwrap();
        assert_eq!(end(&sent, "first"), SendEnd::Saved);
        let got = receiver.report().await;
        assert_eq!((got.executables, got.exec_dropped), (1, 0));
    }
    assert_eq!(receiver.files().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_execute_bit_on_a_folder_is_invalid_even_without_the_capability() {
    let receiver = Receiver::start(true).await;
    let item = Item {
        id: "d".into(),
        kind: ItemKind::Dir,
        path: Some("d".into()),
        exec: true,
        ..Item::default()
    };
    let folder = Outgoing { item, source: None };
    let sent = send(&receiver, None, &BOTH, vec![folder]).await;
    assert!(matches!(sent, Err(Error::Invalid(_))), "{sent:?}");
    assert!(receiver.host.offers.lock().unwrap().is_empty());
}

/// Fetches all of what `sharer` shares, and says what the fetcher's app saw.
async fn fetch(
    sharer: &Receiver,
    experiments: &[&'static str],
    into: &std::path::Path,
) -> (Result<ReceiveReport, Error>, Vec<Item>) {
    let token = sharer.token(Grant::Pull("album".into()), None);
    let link = on_the_lan(sharer.link(Mode::Pull, Some(&token)).await);
    let me = node(None).await;
    let session = me.connect_v2_with(&link, SOON, None, experiments);
    let session = session.await.unwrap().applying(experiments.to_vec());
    let folder = Folder::open(into, FolderOptions::default()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let shown = seen.clone();
    let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
        *shown.lock().unwrap() = offer.items.clone();
        let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok((offer.items, to as _)) })
    };
    let state = Arc::new(State::new(Memory::default()));
    let options = FetchOptions::default();
    let got = session.fetch(&state, Some(&token.secret), options, choose);
    let got = got.await;
    let seen = seen.lock().unwrap().clone();
    (got, seen)
}

/// The sharing side is a sender too: it never offers what the fetcher did not
/// list, which that one would read as malformed (§4.4).
#[tokio::test(flavor = "multi_thread")]
async fn a_share_leaves_out_execute_bits_and_refuses_links_that_the_fetcher_does_not_take() {
    let sharer = Receiver::start(false).await;
    *sharer.host.metadata.lock().unwrap() = BOTH.to_vec();
    *sharer.host.extra.lock().unwrap() = vec![runnable("run"), known("plain", 3)];
    let into = tempfile::tempdir().unwrap();
    let (got, seen) = fetch(&sharer, &[], into.path()).await;
    let got = got.unwrap();
    assert!(got.arrived(), "{got:?}");
    assert!(seen.len() == 2 && seen.iter().all(|i| !i.exec));
    until("the share's own report", || {
        sharer.host.shared.lock().unwrap().len() == 1
    })
    .await;
    let report = sharer.host.shared.lock().unwrap().pop().unwrap();
    assert_eq!(report.exec_not_sent, 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(into.path().join("run")).unwrap();
        assert_eq!(mode.permissions().mode() & 0o111, 0);
    }

    *sharer.host.extra.lock().unwrap() = vec![link_to("d/l", "run"), known("plain", 3)];
    let (got, seen) = fetch(&sharer, &[], into.path()).await;
    assert!(
        matches!(got, Err(Error::Declined(DeclineReason::Unsupported))),
        "{got:?}"
    );
    assert!(seen.is_empty());
}

/// Who fetches decides. The token of the share names nothing here.
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_applies_execute_bits_where_its_app_says_so() {
    let sharer = Receiver::start(false).await;
    *sharer.host.metadata.lock().unwrap() = vec![X_EXEC_MODE];
    *sharer.host.extra.lock().unwrap() = vec![runnable("run"), known("plain", 3)];
    let into = tempfile::tempdir().unwrap();
    let (got, seen) = fetch(&sharer, &[X_EXEC_MODE], into.path()).await;
    let got = got.unwrap();
    assert!(got.arrived(), "{got:?}");
    assert_eq!((got.executables, got.exec_dropped), (1, 0));
    let runs: Vec<_> = seen.iter().filter(|i| i.exec).collect();
    assert!(runs.len() == 1 && runs[0].id == "run", "{seen:?}");
    #[cfg(unix)]
    for (name, bits) in [("run", true), ("plain", false)] {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(into.path().join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o111 != 0, bits, "{name}");
    }
}

/// Who asks sees every execute bit before the answer, also one on a later page
/// (§6.5), and only what was seen gets one.
#[tokio::test(flavor = "multi_thread")]
async fn a_bit_on_a_later_page_is_seen_before_the_answer() {
    let receiver = Receiver::start(true).await;
    *receiver.host.metadata.lock().unwrap() = vec![X_EXEC_MODE];
    *receiver.host.takes.lock().unwrap() = Some(vec!["f10000".into(), "f00001".into()]);
    // One more than a page holds.
    let mut items: Vec<_> = (0..10_001).map(|i| known(&format!("f{i:05}"), 1)).collect();
    items[10_000].item.exec = true;
    let report = send(&receiver, None, &BOTH, items).await.unwrap();
    assert_eq!(end(&report, "f10000"), SendEnd::Saved);
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    let runs: Vec<_> = offered.items.iter().filter(|i| i.exec).collect();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "f10000");
    #[cfg(unix)]
    for (name, bits) in [("f10000", true), ("f00001", false)] {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(receiver.host.inbox.join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o111 != 0, bits, "{name}");
    }
}

/// A token that names the experiment does not turn it on.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_gives_no_execute_bit_where_the_receiver_did_not_turn_it_on() {
    let receiver = Receiver::start(false).await;
    let mut token = Token::new(Grant::Push("in".into()), Policy::AutoAccept);
    token.experiments = vec![X_EXEC_MODE.into()];
    receiver.host.state.issue(&token).unwrap();
    let report = send(&receiver, Some(&token), &BOTH, vec![runnable("run")]);
    let report = report.await.unwrap();
    assert!(report.arrived() && report.exec_not_sent == 1, "{report:?}");
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    assert!(!offered.items[0].exec);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_applies_only_the_experiments_it_names() {
    let mut receiver = Receiver::start(false).await;
    *receiver.host.metadata.lock().unwrap() = BOTH.to_vec();
    let plain = receiver.token(Grant::Push("in".into()), None);
    let mut granted = Token::new(Grant::Push("in".into()), plain.policy);
    granted.experiments = vec![X_SYMLINK.into(), X_EXEC_MODE.into()];
    receiver.host.state.issue(&granted).unwrap();
    // In a folder: a link at the top is refused whatever its target.
    let items = || {
        vec![
            link_to("d/l", "run"),
            link_to("d/up", "../x"),
            runnable("d/run"),
        ]
    };

    let report = send(&receiver, Some(&plain), &BOTH, items()).await.unwrap();
    let here = receiver.report().await;
    assert_eq!((here.executables, here.exec_dropped), (0, 1));
    assert_eq!(end(&report, "l"), SendEnd::Skipped, "not permitted");
    assert_eq!(end(&report, "up"), SendEnd::Skipped, "outside");
    assert_eq!(end(&report, "run"), SendEnd::Saved);
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    let run = offered.items.iter().find(|i| i.id == "run").unwrap();
    assert!(!run.exec, "not permitted");
    assert!(offered.items.iter().all(|i| i.kind != ItemKind::Link));

    let report = send(&receiver, Some(&granted), &BOTH, items())
        .await
        .unwrap();
    assert_eq!(end(&report, "up"), SendEnd::Skipped, "outside");
    let here = receiver.report().await;
    assert_eq!((here.executables, here.exec_dropped), (1, 0));
    let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
    let run = offered.items.iter().find(|i| i.id == "run").unwrap();
    assert!(run.exec);
    let made = end(&report, "l");
    let inbox = receiver.host.inbox.join("in");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(made, SendEnd::Saved);
        let target = std::fs::read_link(inbox.join("d/l")).unwrap();
        assert_eq!(target, std::path::Path::new("run"));
        let mode = std::fs::metadata(inbox.join("d/run (2)"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o100, 0);
    }
    // Windows makes links by path alone, so a folder makes none.
    #[cfg(windows)]
    {
        let not_saved = SendEnd::Failed(peerdrop::wire::FailReason::NotSaved);
        assert_eq!(made, not_saved);
        assert!(std::fs::symlink_metadata(inbox.join("d/l")).is_err());
    }
}

/// A sender's experiments are not its host's: a kept session applies to what
/// it receives only what its host lists.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_session_applies_only_what_its_host_lists() {
    let (here, there) = (Receiver::start(true).await, Receiver::start(true).await);
    *there.host.metadata.lock().unwrap() = BOTH.to_vec();
    let link = on_the_lan(there.link(Mode::Push, None).await);
    let sender = node(None).await;
    let me = profile();
    let session = sender.connect_v2_with(&link, SOON, Some(&me), &BOTH);
    let ours = session.await.unwrap().keep(here.host.clone()).unwrap();
    until("the session on the other side", || {
        there.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let theirs = there.host.sessions.lock().unwrap().pop().unwrap();
    let items = vec![link_to("d/l", "run"), runnable("d/run")];
    let report = theirs.send(items, None, SendOptions::default()).await;
    let report = report.unwrap();
    assert_eq!(end(&report, "l"), SendEnd::Skipped);
    let offered = here.host.offers.lock().unwrap().pop().unwrap();
    let run = offered.items.iter().find(|i| i.id == "run").unwrap();
    assert!(!run.exec);
    assert!(offered.items.iter().all(|i| i.kind != ItemKind::Link));

    // The side that was connected to fetches over it, as its own host lists.
    *here.host.extra.lock().unwrap() = vec![runnable("run")];
    let token = here.token(Grant::Pull("album".into()), None);
    let into = tempfile::tempdir().unwrap();
    let folder = Folder::open(into.path(), FolderOptions::default()).unwrap();
    let choose = move |offer: Incoming| -> BoxFuture<Chosen> {
        let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
        Box::pin(async move { Ok((offer.items, to as _)) })
    };
    let (state, options) = (&there.host.state, FetchOptions::default());
    let got = theirs.fetch(state, Some(&token.secret), options, choose);
    assert_eq!(got.await.unwrap().executables, 1);
    drop(ours);
}

/// A hint never stops a text: without the experiment on both sides, or with a
/// token that does not name it, the same file arrives without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_keeps_its_hint_only_where_both_peers_and_the_token_allow_it() {
    let receiver = Receiver::start(true).await;
    let plain = receiver.token(Grant::Push("in".into()), None);
    let mut granted = Token::new(Grant::Push("in".into()), plain.policy);
    granted.experiments = vec![X_TEXT_INTENT.into()];
    receiver.host.state.issue(&granted).unwrap();
    let url = "https://example.invalid/notes";
    let ours: &[&str] = &[X_TEXT_INTENT];
    let there = ours.to_vec();
    for (experiments, theirs, token, kept) in [
        (ours, vec![], None, false),
        (&[], there.clone(), None, false),
        (ours, there.clone(), None, true),
        (ours, there.clone(), Some(&plain), false),
        (ours, there, Some(&granted), true),
    ] {
        *receiver.host.metadata.lock().unwrap() = theirs;
        let items = vec![from_text_as(url, TextIntent::Url)];
        let report = send(&receiver, token, experiments, items).await.unwrap();
        assert_eq!(report.items[0].end, SendEnd::Saved);
        let offered = receiver.host.offers.lock().unwrap().pop().unwrap();
        let action = offered.items[0].text_action(url.as_bytes());
        assert_eq!(action, kept.then_some(TextIntent::Url));
    }
    let unfit = from_text_as("http://example.invalid", TextIntent::Url);
    assert_eq!(unfit.item.text_intent, None);
}
