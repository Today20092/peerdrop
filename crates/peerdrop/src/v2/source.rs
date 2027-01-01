//! Turns files on this device into items to send over v2 (§6.1, §6.3): names
//! go as they are, and text goes as a small file.

use std::io;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;

#[cfg(not(target_family = "wasm"))]
use super::Limits;
use super::TextIntent;
use crate::send::{Outgoing, Source, SourceReader};
#[cfg(not(target_family = "wasm"))]
use crate::source::{self, Keep, Paths, Rules};
use crate::wire::{Item, ItemKind};

/// Files and folders, with everything inside a folder under its name. An
/// item's id comes from its path, so a retry gives the same ones.
///
/// The sender must not change a name to suit the receiver, which leaves out
/// one that no peer may write, such as `a\b` from Linux.
#[cfg(not(target_family = "wasm"))]
pub fn from_paths(paths: &[PathBuf]) -> io::Result<Paths> {
    from_paths_keeping(paths, Keep::default())
}

/// [`from_paths`], with the metadata of §11.4 that this peer's person chose to
/// send. They go only over a [`Session`](super::Session) that listed those
/// experiments, as [`Node::connect_v2_with`](crate::Node::connect_v2_with)
/// opens one, to a peer that lists them too. To another one a file goes without
/// its execute bit, and a link stops the send.
#[cfg(not(target_family = "wasm"))]
pub fn from_paths_keeping(paths: &[PathBuf], keep: Keep) -> io::Result<Paths> {
    let rules = Rules {
        naming: |name| Ok(name.to_owned()),
        most: Limits::OURS.max_total_items as usize,
        keep,
    };
    source::collect(paths, rules)
}

/// A stream nobody knows the length of, such as standard input. It can be
/// read once, so it can't be sent again.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn from_reader(name: &str, reader: SourceReader) -> Outgoing {
    source::once(name.to_owned(), reader)
}

/// A short text. v2 has no text item, so it is a file.
#[must_use]
pub fn from_text(text: &str) -> Outgoing {
    let bytes = bytes::Bytes::copy_from_slice(text.as_bytes());
    let item = Item {
        id: "text".into(),
        kind: ItemKind::File,
        path: Some("message.txt".into()),
        size: Some(bytes.len() as u64),
        mime: Some("text/plain".into()),
        ..Item::default()
    };
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(io::Cursor::new(bytes.clone()));
        Box::pin(async { Ok(reader) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// [`from_text`], with the button that this peer's person chose for the other
/// one (§11.10). A text that the button does not fit goes without the hint, and
/// so does every text to a peer that does not list the experiment.
#[must_use]
pub fn from_text_as(text: &str, intent: TextIntent) -> Outgoing {
    let mut outgoing = from_text(text);
    outgoing.item.text_intent = Some(intent);
    outgoing.item.text_intent = outgoing.item.text_action(text.as_bytes());
    outgoing
}
