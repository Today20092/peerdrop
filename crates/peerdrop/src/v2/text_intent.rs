//! The hint `x-text-intent` (§11.10): what a person may want to do with a
//! short text file once it is saved. It never does anything by itself.

use serde::{Deserialize, Deserializer, Serialize};

use super::frame::code;
use crate::wire::{Item, ItemKind};

const MAX_BYTES: usize = 65_536;
const MAX_URL_BYTES: usize = 2_048;

/// The button to offer beside a saved text, never pressed for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TextIntent {
    /// Show it as plain text.
    Text,
    /// Copy it.
    Clipboard,
    /// Open it as a link, once the person saw the whole address.
    Url,
    /// A later code, for which there is no button.
    #[serde(other)]
    Unknown,
}

pub(super) fn optional<'de, D>(from: D) -> Result<Option<TextIntent>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Hint(#[serde(deserialize_with = "code")] TextIntent);

    Ok(Option::<Hint>::deserialize(from)?.map(|hint| hint.0))
}

impl Item {
    /// The button to offer for this item once it is saved, if any. `saved` are
    /// the checked bytes, never those of a new file at its path. A hint alone
    /// allows nothing: act only when the person presses the button (v2 §11.10).
    #[must_use]
    pub fn text_action(&self, saved: &[u8]) -> Option<TextIntent> {
        let is_text = self.kind == ItemKind::File
            && self.mime.as_deref() == Some("text/plain")
            && self.size == Some(saved.len() as u64)
            && (1..=MAX_BYTES).contains(&saved.len())
            && !saved.contains(&0);
        let text = std::str::from_utf8(saved).ok().filter(|_| is_text)?;
        self.text_intent.filter(|intent| match intent {
            TextIntent::Text | TextIntent::Clipboard => true,
            TextIntent::Url => is_plain_url(text),
            TextIntent::Unknown => false,
        })
    }
}

/// Only `https://`, a plain name and a plain path, so that what a person reads
/// is where it goes.
fn is_plain_url(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("https://") else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let Some((labels, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    let label = |label: &str| {
        label.len() <= 63
            && label.starts_with(|c: char| c.is_ascii_lowercase())
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    text.len() <= MAX_URL_BYTES
        && labels.split('.').all(label)
        && (2..=63).contains(&suffix.len())
        && suffix.bytes().all(|b| b.is_ascii_lowercase())
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-'))
}
