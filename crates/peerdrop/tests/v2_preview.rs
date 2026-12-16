//! Previews of a share that is fetched, before the receiver chooses what to
//! take (§11.5). The header rules themselves are in `preview-v2.json`.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::*;
use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Memory, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::preview::{Picture, Shown, Wanted};
use peerdrop::v2::{Chosen, capability};
use peerdrop::wire::{DeclineReason, Item, ItemKind};
use peerdrop::{
    FetchOptions, Folder, FolderOptions, Incoming, Outgoing, Source, SourceReader, from_paths,
};

fn shared(id: &str, path: &str, bytes: Vec<u8>) -> Outgoing {
    let item = Item {
        id: id.into(),
        kind: ItemKind::File,
        path: Some(path.into()),
        size: Some(bytes.len() as u64),
        ..Item::default()
    };
    let bytes = bytes::Bytes::from(bytes);
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(std::io::Cursor::new(bytes.clone()));
        Box::pin(async { Ok(reader) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// A file on the sharer's disk, offered as `id` at `path`.
fn on_disk(dir: &std::path::Path, id: &str, path: &str, bytes: &[u8]) -> Outgoing {
    let file = dir.join(id);
    std::fs::write(&file, bytes).unwrap();
    let mut one = from_paths(&[file]).unwrap().items.remove(0);
    one.item.id = id.into();
    one.item.path = Some(path.into());
    one
}

fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
    let mut chunk = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    chunk.extend([0; 4]); // Nobody checks the CRC.
    chunk
}

/// The header of a PNG, which is all that is read of it.
fn png(width: u32, height: u32, animated: bool) -> Vec<u8> {
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(chunk(b"IHDR", &ihdr));
    if animated {
        png.extend(chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
    }
    png.extend(chunk(b"IDAT", &[]));
    png.extend(chunk(b"IEND", &[]));
    png
}

/// More notes than one page holds, so the offer comes in pages (§6.5).
const NOTES: usize = 10_001;

struct Share {
    sharer: Receiver,
    /// What it shares from its disk.
    files: tempfile::TempDir,
    to: tempfile::TempDir,
    state: Arc<State>,
    token: Token,
}

impl Share {
    /// `more`: what it shares besides its notes, of files in `files`.
    async fn new(previews: bool, more: impl FnOnce(&std::path::Path) -> Vec<Outgoing>) -> Self {
        let files = tempfile::tempdir().unwrap();
        let more = more(files.path());
        let sharer = Receiver::start(false).await;
        sharer.host.previews.store(previews, Ordering::Relaxed);
        let mut extra = more;
        let note = |i| {
            shared(
                &format!("n{i:05}"),
                &format!("notes/{i}.txt"),
                b"note".into(),
            )
        };
        extra.extend((0..NOTES).map(note));
        *sharer.host.extra.lock().unwrap() = extra;
        let token = Token::new(Grant::Pull("album".into()), Policy::AutoAccept);
        sharer.host.state.issue(&token).unwrap();
        Self {
            sharer,
            files,
            to: tempfile::tempdir().unwrap(),
            state: Arc::new(State::new(Memory::default())),
            token,
        }
    }

    /// Fetches with `x-preview` turned on here, previews of `wanted`, and
    /// takes the items that `takes` names by path.
    async fn fetch(
        &self,
        wanted: impl Fn(&[Item]) -> Vec<String> + Send + Sync + 'static,
        takes: &'static [&'static str],
    ) -> (Vec<(String, Shown)>, usize) {
        let me = node(None).await;
        let link = self.sharer.link(Mode::Pull, Some(&self.token)).await;
        let experiments = [capability::X_PREVIEW];
        let session = me.connect_v2_with(&link, SOON, None, &experiments).await;
        let seen = Arc::new(Mutex::new(None));
        let folder = Folder::open(self.to.path(), FolderOptions::default()).unwrap();
        let choose = {
            let seen = seen.clone();
            move |offer: Incoming| -> BoxFuture<Chosen> {
                let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
                *seen.lock().unwrap() = Some((offer.previews, offer.items.len()));
                let mut items = offer.items;
                items.retain(|i| takes.contains(&i.path.as_deref().unwrap()));
                Box::pin(async move { Ok((items, to as _)) })
            }
        };
        let options = FetchOptions {
            previews: Some(Wanted(Arc::new(wanted))),
            ..FetchOptions::default()
        };
        let secret = link.token.as_ref();
        let fetched = session.unwrap().fetch(&self.state, secret, options, choose);
        let report = fetched.await.unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        seen.lock().unwrap().take().unwrap()
    }
}

fn shown(previews: &[(String, Shown)]) -> Vec<(&str, Result<Picture, DeclineReason>)> {
    let shown = previews.iter();
    let shown = shown.map(|(id, s)| (id.as_str(), s.as_ref().map(|(p, _)| *p).map_err(|r| *r)));
    shown.collect()
}

#[tokio::test]
async fn a_receiver_sees_previews_and_takes_only_what_it_chose() {
    let cat = png(2, 2, false);
    let pictures = |dir: &std::path::Path| {
        vec![
            on_disk(dir, "p1", "pics/cat.png", &cat),
            // A pixel bomb: a few bytes that declare 10 billion pixels.
            on_disk(dir, "p2", "pics/bomb.png", &png(100_000, 100_000, false)),
            on_disk(dir, "p3", "pics/moving.png", &png(8, 8, true)),
            on_disk(
                dir,
                "p4",
                "pics/a.svg",
                b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            ),
            on_disk(
                dir,
                "p5",
                "pics/page.html",
                b"<!DOCTYPE html><script>1</script>",
            ),
            on_disk(
                dir,
                "p6",
                "pics/big.png",
                &[png(2, 2, false), vec![0; 50_000]].concat(),
            ),
            // Its bytes are only in memory.
            shared("p7", "pics/kept.png", png(2, 2, false)),
        ]
    };
    let share = Share::new(true, pictures).await;
    // Ten, so in two requests; the last two the share does not hold.
    let mut wanted: Vec<String> = (1..=7).map(|i| format!("p{i}")).collect();
    wanted.extend(["p1".into(), "elsewhere".into(), "../x".into()]);
    let wanted = move |_: &[Item]| wanted.clone();
    let (previews, offered) = share.fetch(wanted, &["pics/cat.png", "notes/7.txt"]).await;
    assert_eq!(offered, NOTES + 7, "the whole share came, in pages");
    let picture = |width: u64, height: u64| {
        let header = serde_json::json!({ "format": "png", "width": width, "height": height });
        Ok::<Picture, DeclineReason>(serde_json::from_value(header).unwrap())
    };
    assert_eq!(
        shown(&previews),
        [
            ("p1", picture(2, 2)),
            ("p2", Err(DeclineReason::TooLarge)),
            ("p3", Err(DeclineReason::TooLarge)),
            ("p4", Err(DeclineReason::Unsupported)),
            ("p5", Err(DeclineReason::Unsupported)),
            ("p6", Err(DeclineReason::TooLarge)),
            ("p7", Err(DeclineReason::Unsupported)),
            ("elsewhere", Err(DeclineReason::Unauthorized)),
        ],
        "an id twice is asked once, and one that is no id never"
    );
    assert_eq!(previews[0].1.as_ref().unwrap().1, cat, "the file itself");
    let got = files_in(share.to.path());
    let got: Vec<_> = got.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(got, ["notes/7.txt", "pics/cat.png"]);
}

#[tokio::test]
async fn previews_need_both_peers_to_turn_them_on() {
    let cat = |dir: &std::path::Path| vec![on_disk(dir, "p1", "pics/cat.png", &png(2, 2, false))];
    let share = Share::new(false, cat).await;
    let (previews, _) = share.fetch(|_| vec!["p1".into()], &["pics/cat.png"]).await;
    assert!(previews.is_empty(), "{previews:?}");
    assert_eq!(files_in(share.to.path()).len(), 1);
}

/// A stream can be read once: a preview never takes it from the transfer, nor
/// counts its bytes against the token (§11.5).
#[tokio::test]
async fn a_stream_is_never_read_for_a_preview() {
    let cat = png(2, 2, false);
    let mut share = Share::new(true, |_| Vec::new()).await;
    // The stream alone, and room for it once.
    share.sharer.host.extra.lock().unwrap().clear();
    share.token.max_total_bytes = Some(cat.len() as u64);
    share.sharer.host.state.issue(&share.token).unwrap();
    *share.sharer.host.pipe.lock().unwrap() = Some(cat.clone());
    let pipe = |items: &[Item]| {
        let pipe = items.iter().find(|i| i.path.as_deref() == Some("pipe"));
        vec![pipe.unwrap().id.clone()]
    };
    let (previews, _) = share.fetch(pipe, &["pipe"]).await;
    assert_eq!(shown(&previews)[0].1, Err(DeclineReason::Unsupported));
    assert_eq!(files_in(share.to.path()), [("pipe".to_owned(), cat)]);
}

/// The file is read again for its preview: one that is not what was offered
/// has none.
#[tokio::test]
async fn a_file_that_changed_since_the_offer_has_no_preview() {
    let cat = |dir: &std::path::Path| vec![on_disk(dir, "p1", "pics/cat.png", &png(2, 2, false))];
    let share = Share::new(true, cat).await;
    let file = share.files.path().join("p1");
    let changed = move |_: &[Item]| {
        std::fs::write(&file, [png(3, 3, false), vec![0; 8]].concat()).unwrap();
        vec!["p1".into()]
    };
    let (previews, _) = share.fetch(changed, &["notes/7.txt"]).await;
    assert_eq!(shown(&previews), [("p1", Err(DeclineReason::Internal))]);
}

/// Only a `file` has a preview, whatever is behind another kind.
#[tokio::test]
async fn an_item_that_is_no_file_has_no_preview() {
    let folder = |dir: &std::path::Path| {
        let mut folder = on_disk(dir, "d1", "pics", &png(2, 2, false));
        folder.item.kind = ItemKind::Dir;
        (folder.item.size, folder.item.modified_ms) = (None, None);
        vec![folder]
    };
    let share = Share::new(true, folder).await;
    let (previews, _) = share.fetch(|_| vec!["d1".into()], &["notes/7.txt"]).await;
    assert_eq!(shown(&previews), [("d1", Err(DeclineReason::Unauthorized))]);
}
