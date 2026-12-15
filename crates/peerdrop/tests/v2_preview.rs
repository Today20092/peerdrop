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
use peerdrop::v2::preview::{Format, Picture, Shown, Wanted};
use peerdrop::v2::{Chosen, capability};
use peerdrop::wire::{DeclineReason, Item, ItemKind};
use peerdrop::{FetchOptions, Folder, FolderOptions, Incoming, Outgoing, Source, SourceReader};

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
    to: tempfile::TempDir,
    state: Arc<State>,
    token: Token,
}

impl Share {
    async fn new(previews: bool, more: Vec<Outgoing>) -> Self {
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
            to: tempfile::tempdir().unwrap(),
            state: Arc::new(State::new(Memory::default())),
            token,
        }
    }

    /// Fetches with `x-preview` turned on here, previews of `wanted`, and
    /// takes the items that `takes` names by path.
    async fn fetch(
        &self,
        wanted: Vec<String>,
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
            previews: Some(Wanted(Arc::new(move |_: &[Item]| wanted.clone()))),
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
    let pictures = vec![
        shared("p1", "pics/cat.png", cat.clone()),
        // A pixel bomb: a few bytes that declare 10 billion pixels.
        shared("p2", "pics/bomb.png", png(100_000, 100_000, false)),
        shared("p3", "pics/moving.png", png(8, 8, true)),
        shared(
            "p4",
            "pics/a.svg",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>".into(),
        ),
        shared(
            "p5",
            "pics/page.html",
            b"<!DOCTYPE html><script>1</script>".into(),
        ),
        shared(
            "p6",
            "pics/big.png",
            [png(2, 2, false), vec![0; 50_000]].concat(),
        ),
    ];
    let share = Share::new(true, pictures).await;
    // Ten, so in two requests; the last two the share does not hold.
    let mut wanted: Vec<String> = (1..=6).map(|i| format!("p{i}")).collect();
    wanted.extend([
        "n00000".into(),
        "p1".into(),
        "elsewhere".into(),
        "../x".into(),
    ]);
    let (previews, offered) = share.fetch(wanted, &["pics/cat.png", "notes/7.txt"]).await;
    assert_eq!(offered, NOTES + 6, "the whole share came, in pages");
    let picture = |width, height| {
        Ok(Picture {
            format: Format::Png,
            width,
            height,
        })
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
            ("n00000", Err(DeclineReason::Unsupported)),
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
    let share = Share::new(false, vec![shared("p1", "pics/cat.png", png(2, 2, false))]).await;
    let (previews, _) = share.fetch(vec!["p1".into()], &["pics/cat.png"]).await;
    assert!(previews.is_empty(), "{previews:?}");
    assert_eq!(files_in(share.to.path()).len(), 1);
}
