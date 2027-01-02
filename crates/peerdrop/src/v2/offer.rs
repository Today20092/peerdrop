//! What the file sender has (§6.1), and where it may go (§6.3).

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::Limits;
use super::frame::{code_text, objects, optional_object};
use super::manifest::Manifest;
use crate::wire::{self, MAX_INTEGER, valid_digest, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Offer {
    pub transfer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// A private upload, never an ordinary delivery (§11.11).
    #[serde(
        default,
        rename = "x-peerdrop-hold",
        skip_serializing_if = "Option::is_none"
    )]
    pub hold_id: Option<String>,
    /// Never read as an offer without a proof (§4.3).
    #[serde(
        default,
        deserialize_with = "optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth: Option<Auth>,
    #[serde(deserialize_with = "objects")]
    pub items: Vec<Item>,
    /// Of an offer in pages, which needs `paged_manifest` (§6.5).
    #[serde(
        default,
        deserialize_with = "optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub manifest: Option<Manifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_item: Option<u64>,
}

/// A token's proof (§8.3).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Auth {
    pub token_id: String,
    pub mac: String,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Auth({})", self.token_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Item {
    pub id: String,
    pub kind: ItemKind,
    pub path: String,
    /// `None`: nobody knows the length yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seekable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    /// The file may be run, with `x-exec-mode` (§11.4).
    #[serde(default, rename = "x-exec", skip_serializing_if = "Option::is_none")]
    pub exec: Option<bool>,
    /// Follows the item through page sorting, for the sender's report only.
    #[serde(skip)]
    pub(super) exec_omitted: bool,
    /// The text of a link, with `x-symlink` (§11.4).
    #[serde(default, rename = "x-target", skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// What to do with a text, with `x-text-intent` (§11.10).
    #[serde(
        default,
        rename = "x-text-intent",
        deserialize_with = "super::text_intent::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub text_intent: Option<super::TextIntent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ItemKind {
    File,
    Dir,
    /// A link, with `x-symlink` (§11.4).
    Symlink,
    /// A kind this version does not know: the receiver leaves it out. Its name
    /// is part of a manifest's digest.
    Other(String),
}

impl ItemKind {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Symlink => "x-symlink",
            Self::Other(name) => name,
        }
    }
}

impl Serialize for ItemKind {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for ItemKind {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let name = code_text(from)?;
        Ok(match name.as_str() {
            "file" => Self::File,
            "dir" => Self::Dir,
            "x-symlink" => Self::Symlink,
            _ => Self::Other(name),
        })
    }
}

impl Offer {
    #[must_use]
    pub fn new(transfer_id: String, delivery_id: Option<String>, items: Vec<Item>) -> Self {
        Self {
            transfer_id,
            delivery_id,
            hold_id: None,
            auth: None,
            items,
            manifest: None,
            page_index: None,
            first_item: None,
        }
    }

    /// Without the hints of §11.10 and the execute bits of §11.4 if the other
    /// peer does not list them: the files are the same.
    pub(crate) fn leave_out(&mut self, negotiated: &super::Negotiated) {
        if !negotiated.has(super::capability::X_TEXT_INTENT) {
            self.items.iter_mut().for_each(|i| i.text_intent = None);
        }
        if !negotiated.has(super::capability::X_EXEC_MODE) {
            for item in &mut self.items {
                if item.kind == ItemKind::File {
                    item.exec_omitted = item.exec.take() == Some(true);
                }
            }
        }
    }

    /// The delivery this attempt is for: its own id when it names none.
    #[must_use]
    pub fn delivery(&self) -> &str {
        self.delivery_id.as_deref().unwrap_or(&self.transfer_id)
    }

    /// The digest of its items, if it came in pages.
    pub(crate) fn snapshot(&self) -> Option<&str> {
        let manifest = self.manifest.as_ref();
        manifest.map(|manifest| manifest.snapshot_blake3.as_str())
    }

    pub(crate) fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        // Not paged, page 0, or a later page.
        let paged = match (&self.manifest, self.page_index, self.first_item) {
            (None, None, None) => true,
            (Some(manifest), Some(0), Some(0)) => manifest.valid(),
            (None, Some(1..=MAX_INTEGER), Some(1..=MAX_INTEGER)) => {
                self.auth.is_none() && self.delivery_id.is_none()
            }
            _ => false,
        };
        paged
            && valid_id(&self.transfer_id)
            && valid_id(self.delivery())
            && self.hold_id.as_ref().is_none_or(|id| {
                let [item] = self.items.as_slice() else {
                    return false;
                };
                valid_id(id)
                    && self.delivery_id.is_some()
                    && self.auth.is_none()
                    && self.page_index.is_none()
                    && item.id == "0"
                    && item.path == "0"
                    && item.seekable()
                    // From an empty segment to 2^32 full ones.
                    && item.size.is_some_and(|z| (16..=((1 << 20) + 16) << 32).contains(&z))
                    && item.modified_ms.is_none()
                    && item.mime.is_none()
                    && item.blake3.is_none()
                    && item.exec.is_none()
                    && item.target.is_none()
                    && item.text_intent.is_none()
            })
            && !self.items.is_empty()
            && self.items.iter().all(|i| i.valid() && ids.insert(&i.id))
    }

    /// Whether two items have one path, or a file is also a folder: the
    /// sender's mistake (§6.3).
    #[must_use]
    pub fn contradicts_itself(&self) -> bool {
        // With `/` before every other byte, all that is in a folder comes
        // right behind the path of the folder.
        fn bytes(item: &Item) -> impl Iterator<Item = u16> {
            let path = item.path.bytes();
            path.map(|b| if b == b'/' { 0 } else { u16::from(b) + 1 })
        }
        let mut items: Vec<_> = self.items.iter().collect();
        items.sort_unstable_by(|a, b| bytes(a).cmp(bytes(b)));
        items.windows(2).any(|pair| {
            let rest = pair[1].path.strip_prefix(pair[0].path.as_str());
            let leaf = matches!(pair[0].kind, ItemKind::File | ItemKind::Symlink);
            rest.is_some_and(|rest| rest.is_empty() || (rest.starts_with('/') && leaf))
        })
    }

    /// Whether a file, or all of them, is over a cap that a peer named (§4.5).
    #[must_use]
    pub fn over_a_cap(&self, limits: &Limits) -> bool {
        let over = |size: u64, cap: Option<u64>| cap.is_some_and(|cap| size > cap);
        let files = self.items.iter().filter(|i| i.kind == ItemKind::File);
        let mut total = 0u64;
        for size in files.filter_map(|i| i.size) {
            if over(size, limits.max_file_bytes) {
                return true;
            }
            total = total.saturating_add(size);
        }
        over(total, limits.max_transfer_bytes)
    }
}

impl Item {
    fn valid(&self) -> bool {
        let number = |n: Option<u64>| n.is_none_or(|n| n <= MAX_INTEGER);
        let mime = self.mime.as_ref();
        valid_id(&self.id)
            && number(self.size)
            && number(self.modified_ms)
            && mime.is_none_or(|mime| mime.chars().count() <= 256)
            && self.blake3.as_deref().is_none_or(valid_digest)
            && (self.exec.is_none() || self.kind == ItemKind::File)
            && (self.text_intent.is_none() || self.kind == ItemKind::File)
            && self.target.is_some() == (self.kind == ItemKind::Symlink)
            && self
                .target
                .as_ref()
                .is_none_or(|t| (1..=4096).contains(&t.chars().count()))
    }

    /// The experiments of §11.4 and §11.10 that it needs.
    pub(crate) fn needs(&self) -> impl Iterator<Item = &'static str> {
        let exec = self
            .exec
            .is_some()
            .then_some(super::capability::X_EXEC_MODE);
        let link = (self.kind == ItemKind::Symlink).then_some(super::capability::X_SYMLINK);
        let intent = self.text_intent.map(|_| super::capability::X_TEXT_INTENT);
        exec.into_iter().chain(link).chain(intent)
    }

    /// Whether this peer can take it: a kind it knows, at a path it may write.
    #[must_use]
    pub fn acceptable(&self, limits: &Limits) -> bool {
        let target = self.target.as_deref().unwrap_or_default();
        !matches!(self.kind, ItemKind::Other(_))
            && self.path.len() as u64 <= limits.max_path_bytes
            && crate::path::check(&self.path).is_ok()
            && (self.kind != ItemKind::Symlink || link_target(&self.path, target, limits))
    }

    /// The size of a file.
    pub(crate) fn bytes(&self) -> Option<u64> {
        self.size.filter(|_| self.kind == ItemKind::File)
    }

    /// Whether it is a file whose length nobody knows.
    pub(crate) fn is_endless(&self) -> bool {
        self.kind == ItemKind::File && self.size.is_none()
    }

    /// Whether the sender can start from inside the file (§7.2).
    pub(crate) fn seekable(&self) -> bool {
        self.kind == ItemKind::File && self.size.is_some() && self.seekable != Some(false)
    }
}

#[cfg(not(target_family = "wasm"))]
fn link_target(path: &str, target: &str, limits: &Limits) -> bool {
    crate::path::link_target(path, target, limits.max_path_bytes)
}

/// A page makes no links (§11.4), and never lists `x-symlink`.
#[cfg(target_family = "wasm")]
fn link_target(_: &str, _: &str, _: &Limits) -> bool {
    false
}

/// The form a [`Destination`](crate::Destination) and a [`Host`](crate::Host)
/// take, which both versions share.
impl From<&Item> for wire::Item {
    fn from(item: &Item) -> Self {
        // Fields of files mean nothing on a folder (§6.1).
        let file = item.kind == ItemKind::File;
        Self {
            id: item.id.clone(),
            kind: match item.kind {
                ItemKind::File => wire::ItemKind::File,
                ItemKind::Dir => wire::ItemKind::Dir,
                ItemKind::Symlink => wire::ItemKind::Link,
                ItemKind::Other(_) => wire::ItemKind::Unknown,
            },
            path: Some(item.path.clone()),
            size: item.size.filter(|_| file),
            mime: item.mime.clone(),
            modified_ms: item.modified_ms,
            blake3: item.blake3.clone().filter(|_| file),
            text: None,
            // Set only once a receiver may apply it (§11.4).
            exec: false,
            link: item
                .target
                .clone()
                .filter(|_| item.kind == ItemKind::Symlink),
            // As `exec` (§11.10).
            text_intent: None,
        }
    }
}

impl TryFrom<&wire::Item> for Item {
    /// v2 has no text item, and no item without a path.
    type Error = ();

    fn try_from(item: &wire::Item) -> Result<Self, ()> {
        Ok(Self {
            id: item.id.clone(),
            kind: match item.kind {
                wire::ItemKind::File => ItemKind::File,
                wire::ItemKind::Dir => ItemKind::Dir,
                wire::ItemKind::Link => ItemKind::Symlink,
                wire::ItemKind::Text | wire::ItemKind::Unknown => return Err(()),
            },
            path: item.path.clone().ok_or(())?,
            size: item.size,
            seekable: None,
            modified_ms: item.modified_ms,
            mime: item.mime.clone(),
            blake3: item.blake3.clone(),
            exec: item.exec.then_some(true),
            exec_omitted: false,
            target: item.link.clone(),
            text_intent: item.text_intent,
        })
    }
}
