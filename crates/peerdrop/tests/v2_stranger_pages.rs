//! The pages that strangers' offers hold share one budget of bytes (v2 §9.1).
//! Alone in its binary: it shrinks that budget for the whole process.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;

use common::{Receiver, SOON, node, profile, until};
use peerdrop::link::Mode;
use peerdrop::state::{Files, Storage};
use peerdrop::wire::{DeclineReason, ItemKind};
use peerdrop::{Node, Outgoing, SendOptions, v2};

/// What strangers' pages may take together here, in place of 128 MiB.
const BUDGET: usize = 4 << 20;

/// A list whose pages take nearly the whole budget: the largest offer that a
/// stranger can make.
fn largest_list() -> Vec<Outgoing> {
    let folder = |n| {
        let mut folder = v2::from_text("");
        folder.item.id = format!("{n}");
        folder.item.kind = ItemKind::Dir;
        folder.item.path = Some(format!("{n:05}{}", "d".repeat(200)));
        (folder.item.size, folder.item.mime) = (None, None);
        folder
    };
    (0..15_000).map(folder).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn four_strangers_with_the_largest_lists_stay_in_the_budget() {
    // SAFETY: the only test of this binary sets it, before any thread reads it.
    unsafe { std::env::set_var("PEERDROP_TEST_STRANGER_PAGES", BUDGET.to_string()) };
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let offer = async |node: &Node| {
        let options = SendOptions {
            delivery_id: Some("large".into()),
            ..SendOptions::default()
        };
        let session = node.connect_v2(&link, SOON, Some(&profile())).await;
        session
            .unwrap()
            .send(largest_list(), None, options)
            .await
            .unwrap()
    };
    // Nobody answers, so an offer that came whole keeps its pages.
    receiver.host.answer.send_replace(None);
    let asked = || receiver.host.offers.lock().unwrap().len();

    let answers = std::sync::Mutex::new(Vec::new());
    let strangers = n0_future::join_all((0..4).map(|_| async {
        let report = offer(&node(None).await).await;
        answers.lock().unwrap().push(report.declined);
    }));
    let paired = node(None).await;
    let record = serde_json::json!({
        "peer": paired.id(), "label": "paired", "trust": "paired",
        "paired_ms": 0, "revoked_ms": null, "link": v2::link::expose(&link),
    });
    let files = Files::open(receiver.home().join("state")).unwrap();
    files
        .save(&format!("paired-{}", paired.id()), &record.to_string())
        .unwrap();

    let others = async {
        let answered = || answers.lock().unwrap().len();
        until("one stranger is asked", || asked() == 1 && answered() == 3).await;
        let busy = Some(DeclineReason::Busy);
        assert!(
            answers.lock().unwrap().iter().all(|r| *r == busy),
            "{answers:?}"
        );
        let peak = receiver.host.pages_peak.load(Ordering::SeqCst);
        assert!(
            peak > BUDGET / 2,
            "the list is too short to fill it: {peak}"
        );
        assert!(peak <= BUDGET, "strangers held {peak} bytes");
        // Its pages are not the strangers'.
        let asked = until("the paired peer is asked about", || asked() == 2);
        tokio::select! {
            () = asked => {}
            report = offer(&paired) => panic!("nobody answered: {report:?}"),
        }
    };
    tokio::select! {
        _ = strangers => panic!("the stranger that was asked gave up: {answers:?}"),
        () = others => {}
    }
}
