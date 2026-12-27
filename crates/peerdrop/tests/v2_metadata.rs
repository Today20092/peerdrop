//! Execute bits and links (§11.4), and hints for texts (§11.10): off unless both people turn them on, and
//! a token permits them.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use peerdrop::link::Mode;
use peerdrop::token::{Grant, Token};
use peerdrop::v2::capability::{X_EXEC_MODE, X_SYMLINK, X_TEXT_INTENT};
use peerdrop::v2::{TextIntent, from_text_as};
use peerdrop::wire::{Item, ItemKind};
use peerdrop::{Error, Outgoing, SendEnd, SendOptions, SendReport};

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
async fn a_sender_stops_before_its_offer_when_the_receiver_did_not_turn_them_on() {
    let receiver = Receiver::start(true).await;
    for (item, experiment) in [
        (link_to("d/l", "a"), X_SYMLINK),
        (runnable("run"), X_EXEC_MODE),
    ] {
        let sent = send(&receiver, None, &BOTH, vec![item]).await;
        assert!(
            matches!(sent, Err(Error::Unsupported(e)) if e == experiment),
            "{sent:?}"
        );
    }
    assert!(receiver.host.offers.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_applies_only_the_experiments_it_names() {
    let receiver = Receiver::start(false).await;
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
