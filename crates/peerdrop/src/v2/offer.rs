//! What the file sender has (§6.1), and where it may go (§6.3).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::Limits;
use super::frame::{Never, code, objects, optional_object};
use crate::wire::{self, MAX_INTEGER, valid_digest, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub transfer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    /// Never read as an offer without a proof (§4.3).
    #[serde(
        default,
        deserialize_with = "optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth: Option<Auth>,
    #[serde(deserialize_with = "objects")]
    pub items: Vec<Item>,
    /// These three need `paged_manifest`.
    #[serde(default, skip_serializing)]
    manifest: Option<Never>,
    #[serde(default, skip_serializing)]
    page_index: Option<Never>,
    #[serde(default, skip_serializing)]
    first_item: Option<Never>,
}

/// A token's proof (§8.3).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
pub struct Item {
    pub id: String,
    #[serde(deserialize_with = "code")]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    File,
    Dir,
    /// A kind this version does not know: the receiver leaves it out.
    #[serde(other)]
    Unknown,
}

impl Offer {
    #[must_use]
    pub fn new(transfer_id: String, delivery_id: Option<String>, items: Vec<Item>) -> Self {
        Self {
            transfer_id,
            delivery_id,
            auth: None,
            items,
            manifest: None,
            page_index: None,
            first_item: None,
        }
    }

    /// The delivery this attempt is for: its own id when it names none.
    #[must_use]
    pub fn delivery(&self) -> &str {
        self.delivery_id.as_deref().unwrap_or(&self.transfer_id)
    }

    pub(crate) fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        valid_id(&self.transfer_id)
            && valid_id(self.delivery())
            && !self.items.is_empty()
            && self.items.iter().all(|i| i.valid() && ids.insert(&i.id))
    }

    /// Whether two items have one path, or a file is also a folder: the
    /// sender's mistake (§6.3).
    #[must_use]
    pub fn contradicts_itself(&self) -> bool {
        let mut paths = HashSet::new();
        let mut folders = HashSet::new();
        for item in &self.items {
            if !paths.insert(item.path.as_str()) {
                return true;
            }
            let slashes = item.path.match_indices('/');
            folders.extend(slashes.map(|(at, _)| &item.path[..at]));
        }
        let mut files = self.items.iter().filter(|i| i.kind == ItemKind::File);
        files.any(|i| folders.contains(i.path.as_str()))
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
    }

    /// Whether this peer can take it: a kind it knows, at a path it may write.
    #[must_use]
    pub fn acceptable(&self, limits: &Limits) -> bool {
        self.kind != ItemKind::Unknown
            && self.path.len() as u64 <= limits.max_path_bytes
            && crate::path::check(&self.path).is_ok()
    }

    /// Whether the sender can start from inside the file (§7.2).
    pub(crate) fn seekable(&self) -> bool {
        self.kind == ItemKind::File && self.size.is_some() && self.seekable != Some(false)
    }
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
                ItemKind::Unknown => wire::ItemKind::Unknown,
            },
            path: Some(item.path.clone()),
            size: item.size.filter(|_| file),
            mime: item.mime.clone(),
            modified_ms: item.modified_ms,
            blake3: item.blake3.clone().filter(|_| file),
            text: None,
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
                wire::ItemKind::Text | wire::ItemKind::Unknown => return Err(()),
            },
            path: item.path.clone().ok_or(())?,
            size: item.size,
            seekable: None,
            modified_ms: item.modified_ms,
            mime: item.mime.clone(),
            blake3: item.blake3.clone(),
        })
    }
}
