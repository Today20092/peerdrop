//! Alone in its file: the timers belong to the process, and other tests send too.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

mod common;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use common::{Flow, Generated, Receiver, SOON, node, on_the_lan, profile, until};
use peerdrop::link::Mode;
use peerdrop::{Canceller, SendOptions};

/// Late timers make QUIC send ever less on a long path (#488).
#[tokio::test(flavor = "multi_thread")]
async fn windows_wakes_a_sender_on_time_and_only_while_it_sends() {
    // The middle one: on a busy computer a few take long with any timer.
    async fn late() -> Duration {
        let mut took = [Duration::ZERO; 21];
        for took in &mut took {
            let start = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(2)).await;
            *took = start.elapsed();
        }
        took.sort_unstable();
        took[10]
    }
    let coarse = Duration::from_millis(8);
    let (receiver, sender) = (Receiver::start(true).await, node(None).await);
    let link = on_the_lan(receiver.link(Mode::Push, None).await);
    let session = sender
        .connect_v2(&link, SOON, Some(&profile()))
        .await
        .unwrap();
    // GitHub's Windows Server is on time already, so only Windows 11 shows the difference.
    let late_before = late().await > coarse;
    let (canceller, flow) = (Canceller::default(), Arc::<Flow>::default());
    let options = SendOptions {
        max_rate: NonZeroU64::new(64 << 10),
        cancel: canceller.token(),
        ..SendOptions::default()
    };
    let file = Generated::file("big", 8 << 20, &flow);
    let (_, during) = tokio::join!(session.send(vec![file], None, options), async {
        until("it is under way", || flow.opened.load(Relaxed) == 1).await;
        let during = late().await;
        canceller.cancel();
        during
    });
    assert!(during < coarse, "{during:?}");
    if late_before {
        assert!(late().await > coarse, "fine after it sent");
    }
    sender.close().await;
    receiver.node.close().await;
}
