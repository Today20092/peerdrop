//! An offer that nobody answers (v2 §3.4, §6.4): the sender hears that, and not
//! that somebody said no.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::*;
use peerdrop::link::Mode;
use peerdrop::wire::DeclineReason;
use peerdrop::{SendEnd, SendOptions, from_paths};

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_that_nobody_answers_was_not_declined() {
    let receiver = Receiver::start(true).await;
    let host = &receiver.host;
    *host.answer_within.lock().unwrap() = Duration::from_millis(200);
    host.answer.send_replace(None);
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let (sender, dir) = (node(None).await, tempfile::tempdir().unwrap());
    let path = dir.path().join("a");
    std::fs::write(&path, "hello").unwrap();
    let push = async || {
        let session = sender.connect_v2(&link, SOON, Some(&profile())).await;
        let options = SendOptions {
            delivery_id: Some("d".into()),
            ..SendOptions::default()
        };
        let items = from_paths(std::slice::from_ref(&path)).unwrap().items;
        session.unwrap().send(items, None, options).await.unwrap()
    };
    assert_eq!(push().await.declined, Some(DeclineReason::NoAnswer));
    // v1 is frozen, and its peers know only this word for it.
    let over_v1 = send(&sender, &link, &[&path], "v1").await;
    assert_eq!(over_v1.declined, Some(DeclineReason::UserDeclined));
    assert!(receiver.files().is_empty());
    // The same delivery may come again, once somebody is there.
    *host.answer_within.lock().unwrap() = SOON;
    host.answer.send_replace(Some(Ok(())));
    assert_eq!(push().await.items[0].end, SendEnd::Saved);
    assert_eq!(host.offers.lock().unwrap().len(), 3);
}
