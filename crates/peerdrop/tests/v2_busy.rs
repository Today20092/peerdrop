//! A busy receiver stays within its limits, and takes a normal transfer again
//! once its capacity returns: the room it reserves on a drive (§9.2), the
//! questions strangers may have open (§8.5), and the transfers one peer may
//! run at once (§4.2). Each limit is reached and exceeded alone, then freed by
//! an end, a cancel and a lost connection.
#![allow(clippy::unwrap_used)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use common::*;
use peerdrop::wire::{DeclineReason, FailReason};
use peerdrop::{Canceller, Outgoing, SendEnd, SendOptions, Source, SourceReader};
use tokio::io::{AsyncWriteExt, DuplexStream};

/// Bytes allocated now, by this test's process.
static NOW: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: it hands every call on to `System` as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        NOW.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The handles, or file descriptors, this process has open.
fn handles() -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut count = 0;
        // SAFETY: the pseudo handle of this process, and a place for the count.
        assert_ne!(unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) }, 0);
        count as usize
    }
    #[cfg(unix)]
    std::fs::read_dir("/dev/fd").unwrap().count()
}

/// How often a full receiver is asked again while it is full.
const REFUSALS: usize = 20;

/// Refusals hold nothing: the memory and handles of `REFUSALS` of them stay
/// below what they would take if each kept its connection (about 80 KB).
async fn refusals_hold_nothing(refuse: impl AsyncFn()) {
    refuse().await;
    let (memory, open) = (NOW.load(Relaxed), handles());
    for _ in 0..REFUSALS {
        refuse().await;
    }
    let grown = NOW.load(Relaxed).saturating_sub(memory);
    assert!(grown < 1 << 20, "{grown} bytes more after {REFUSALS} refusals");
    let more = handles().saturating_sub(open);
    assert!(more < REFUSALS / 4, "{more} handles more after {REFUSALS} refusals");
}

/// What the test host keeps of each connection, which an app need not.
fn forget(receiver: &Receiver) {
    receiver.host.offers.lock().unwrap().clear();
    receiver.host.sessions.lock().unwrap().clear();
}

/// How long a fresh transfer may take once the receiver has room again.
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
enum Release {
    Completion,
    Cancel,
    Disconnect,
}

/// A file of `size` whose bytes come only as the test writes them.
fn held(name: &str, size: usize) -> (Outgoing, DuplexStream) {
    let (writer, reader) = tokio::io::duplex(1 << 16);
    let reader = Mutex::new(Some(reader));
    let mut outgoing = known(name, size);
    outgoing.source = Some(Source::new(move || {
        let reader: SourceReader = Box::pin(reader.lock().unwrap().take().expect("read once"));
        Box::pin(async { Ok(reader) })
    }));
    (outgoing, writer)
}

/// The sender sends no less than half of its 256 KiB chunks at once.
const LIMIT: usize = 1 << 20;

#[tokio::test(flavor = "multi_thread")]
async fn a_full_drive_takes_a_whole_transfer_again_once_its_room_is_free() {
    let drive = Drive::with(LIMIT as u64, None).await;
    let inbox = drive.receiver.host.inbox.clone();
    let mut saved = Vec::new();
    for release in [Release::Completion, Release::Cancel, Release::Disconnect] {
        let name = format!("{release:?}");
        let (item, mut writer) = held(&name, LIMIT);
        let holder = node(None).await;
        let canceller = Canceller::default();
        let options = SendOptions {
            cancel: canceller.token(),
            ..SendOptions::default()
        };
        let sending = tokio::spawn({
            let (holder, link) = (holder.clone(), drive.link.clone());
            async move {
                let session = holder.connect_v2(&link, SOON, Some(&profile())).await;
                session.unwrap().send(vec![item], None, options).await
            }
        });
        // The transfer that holds all the room goes on.
        let half = noise(LIMIT);
        writer.write_all(&half[..LIMIT / 2]).await.unwrap();
        let written = || partials(&inbox).iter().map(|p| p.metadata().unwrap().len()).sum::<u64>();
        until("a part of it is on the drive", || written() > 0).await;

        refusals_hold_nothing(async || {
            // The test host keeps every offer and session, with its connection.
            forget(&drive.receiver);
            let report = drive.send(vec![known("small", 1)]).await;
            assert_eq!(report.declined, Some(DeclineReason::StorageFull));
        })
        .await;
        let report = drive.send(vec![pipe("pipe", 1)]).await;
        assert_eq!(report.items[0].end, SendEnd::Failed(FailReason::StorageFull));

        match release {
            Release::Completion => {
                writer.write_all(&half[LIMIT / 2..]).await.unwrap();
                drop(writer);
            }
            Release::Cancel => canceller.cancel(),
            Release::Disconnect => holder.close().await,
        }
        let report = tokio::time::timeout(SOON, sending).await.unwrap().unwrap();
        match release {
            Release::Completion => {
                assert!(report.unwrap().arrived());
                saved.push(name.clone());
            }
            Release::Cancel => assert!(report.unwrap().cancelled),
            Release::Disconnect => assert!(report.is_err() || report.unwrap().error.is_some()),
        }
        holder.close().await;

        // Every reservation is back: what is left of the drive fits to the
        // byte, and one byte more does not.
        let room = LIMIT - written() as usize;
        let over = drive.send(vec![known("over", room + 1)]).await;
        assert_eq!(over.declined, Some(DeclineReason::StorageFull), "{release:?}");
        let fresh = format!("after-{name}");
        let sent = tokio::time::timeout(DEADLINE, drive.send(vec![known(&fresh, room)]));
        assert!(sent.await.unwrap().arrived(), "{release:?}");
        let files = drive.receiver.files();
        let (_, bytes) = files.iter().find(|(n, _)| *n == fresh).unwrap();
        assert_eq!(blake3::hash(bytes), blake3::hash(&noise(room)));
        saved.push(fresh);
    }
    // Nothing that was stopped has a name.
    saved.sort();
    assert_eq!(drive.receiver.names(), saved);
}

