//! §11.8 volunteer relays, `x-relay-list`: entries that relays sign, and the
//! merge of copies. An experiment, off unless a person turns it on. Nothing
//! here opens a connection.

use std::collections::BTreeMap;
use std::fmt;

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Deserializer, Serialize};

use super::frame::{object, optional_object};

/// What a relay signs before the bytes of a body.
pub const PREFIX: &[u8] = b"peerdrop x-relay-list entry v1\0";
/// The most bytes of a decoded body.
pub const MAX_BODY: usize = 1024;
/// The most seconds between `signed` and `expires`.
pub const MAX_LIFE: u64 = 21_600;
/// How far after this peer's clock `signed` may be, in seconds.
pub const MAX_AHEAD: u64 = 600;
/// The most entries of a merged list, of a `have` and of a message.
pub const MAX_LIST: usize = 512;
/// The most bytes of a copy, and of the body of a `POST`.
pub const MAX_COPY_BYTES: usize = 1_048_576;
/// The most entries of one copy.
pub const MAX_COPY_ENTRIES: usize = 2048;
/// The most files, and the most relays, of a seed.
pub const MAX_SEED_URLS: usize = 16;
/// How long the relays of a seed are asked, in seconds: 180 days.
pub const SEED_RELAYS_FOR: u64 = 15_552_000;
/// Where a relay serves its merged list.
pub const LIST_PATH: &str = "/.well-known/peerdrop/relays";
/// Where a relay serves its own entry.
pub const ENTRY_PATH: &str = "/.well-known/peerdrop/relay";
/// The role of an entry whose relay carries traffic.
pub const ROLE_RELAY: &str = "relay";
/// The role of an entry whose relay holds hints for spoken codes (§11.12).
pub const ROLE_RENDEZVOUS: &str = "rendezvous";

const MAX_INT: u64 = (1 << 53) - 1;

/// An entry, a copy, a seed or a message that this peer does not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not valid by §11.8")
    }
}

impl std::error::Error for Invalid {}

/// An entry as it travels. A peer keeps both fields as they came, which keeps
/// the fields of the body that it does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub body: String,
    pub sig: String,
}

/// By hand, because the derived one also reads a list of the two values.
impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Both {
            body: String,
            sig: String,
        }
        let Both { body, sig } = object(from)?;
        Ok(Self { body, sig })
    }
}

/// What a relay claims to carry. A field that is `None` says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_left: Option<u64>,
}

/// The object that a body decodes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Body {
    pub key: String,
    pub url: String,
    pub signed: u64,
    pub expires: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_object"
    )]
    pub limits: Option<Limits>,
}

#[derive(Deserialize)]
struct Strict(#[serde(deserialize_with = "object")] Body);

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let lower = text
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let bytes = HEXLOWER.decode(text.as_bytes()).ok()?;
    lower.then(|| bytes.try_into().ok())?
}

/// 1 to 65535, as a number is written.
fn port(text: &str) -> bool {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    plain && !text.starts_with('0') && text.parse::<u16>().is_ok()
}

/// A host name in lowercase, with an optional port: the middle of a URL.
fn host(value: &str) -> bool {
    let (name, number) = match value.split_once(':') {
        Some((name, number)) => (name, Some(number)),
        None => (value, None),
    };
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    // A last label that starts with a digit may be a number, so an address.
    let last = name.rsplit('.').next().unwrap_or("");
    number.is_none_or(port)
        && name.len() <= 253
        && name.split('.').all(label)
        && last.starts_with(|c: char| c.is_ascii_lowercase())
}

/// Whether `value` may be the `url` of an entry: `https`, a name, the path `/`.
pub fn relay_url(value: &str) -> bool {
    let middle = value
        .strip_prefix("https://")
        .and_then(|rest| rest.strip_suffix('/'));
    value.len() <= 255 && middle.is_some_and(host)
}

/// Whether `value` may be a published file of a seed: as a relay, with any path.
pub fn file_url(value: &str) -> bool {
    let Some((middle, path)) = value
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    value.len() <= 255 && host(middle) && path.bytes().all(|b| b.is_ascii_graphic())
}

impl Limits {
    fn fits(&self) -> bool {
        [self.device_rate, self.total_rate, self.cap_left]
            .iter()
            .all(|limit| limit.is_none_or(|n| n <= MAX_INT))
    }
}

impl Entry {
    /// The decoded body, if `body` is base64url in its one form and short enough.
    fn raw(&self) -> Result<Vec<u8>, Invalid> {
        // `decode` refuses padding, another alphabet, and bits after the bytes.
        let raw = BASE64URL_NOPAD.decode(self.body.as_bytes());
        raw.ok()
            .filter(|raw| !raw.is_empty() && raw.len() <= MAX_BODY)
            .ok_or(Invalid)
    }

    /// What the entry says, if it is valid at `now`, in seconds since 1970.
    pub fn read(&self, now: u64) -> Result<Body, Invalid> {
        self.checked(now).map(|(body, _)| body)
    }

    fn checked(&self, now: u64) -> Result<(Body, Vec<u8>), Invalid> {
        let sig = hex::<64>(&self.sig).ok_or(Invalid)?;
        let raw = self.raw()?;
        let Strict(body) = serde_json::from_slice(&raw).map_err(|_| Invalid)?;
        let key = hex::<32>(&body.key).ok_or(Invalid)?;
        let times = body.signed < body.expires
            && body.expires - body.signed <= MAX_LIFE
            && body.expires <= MAX_INT
            && body.signed <= now.saturating_add(MAX_AHEAD)
            && now < body.expires;
        if !times || !relay_url(&body.url) || !body.limits.is_none_or(|l| l.fits()) {
            return Err(Invalid);
        }
        let key = PublicKey::from_bytes(&key).map_err(|_| Invalid)?;
        let signed = [PREFIX, &raw].concat();
        key.verify(&signed, &Signature::from_bytes(&sig))
            .map_err(|_| Invalid)?;
        Ok((body, raw))
    }

    /// An entry over `body`, signed by `secret`. `body` names that key itself.
    pub fn sign(secret: &SecretKey, body: &Body) -> Self {
        Self::over(secret, &serde_json::to_vec(body).unwrap_or_default())
    }

    /// As [`Entry::sign`], and says what the relay offers, such as
    /// [`ROLE_RELAY`]. An entry without roles is one of a relay.
    pub fn sign_with_roles(secret: &SecretKey, body: &Body, roles: &[&str]) -> Self {
        #[derive(Serialize)]
        struct WithRoles<'a> {
            #[serde(flatten)]
            body: &'a Body,
            roles: &'a [&'a str],
        }
        let raw = serde_json::to_vec(&WithRoles { body, roles });
        Self::over(secret, &raw.unwrap_or_default())
    }

    fn over(secret: &SecretKey, raw: &[u8]) -> Self {
        let sig = secret.sign(&[PREFIX, raw].concat());
        Self {
            body: BASE64URL_NOPAD.encode(raw),
            sig: HEXLOWER.encode(&sig.to_bytes()),
        }
    }

    /// Whether a valid entry offers `role`. `roles` that break their rule mean
    /// a relay, and never make the entry invalid.
    pub fn has_role(&self, role: &str) -> bool {
        #[derive(Deserialize)]
        struct Roles {
            roles: Option<Vec<String>>,
        }
        let read = self.raw().ok();
        let roles = read
            .and_then(|raw| serde_json::from_slice::<Roles>(&raw).ok()?.roles)
            .filter(|roles| (1..=8).contains(&roles.len()) && roles.iter().all(|role| code(role)));
        roles.map_or(role == ROLE_RELAY, |roles| roles.iter().any(|r| r == role))
    }
}

/// One list of the valid entries of `copies`, in the order of their keys. It
/// is the same for any order and any grouping of the copies.
pub fn merge(copies: impl IntoIterator<Item = Entry>, now: u64) -> Vec<Entry> {
    type Rank = (u64, u64, Vec<u8>);
    let mut best: BTreeMap<String, (Rank, Entry)> = BTreeMap::new();
    for entry in copies {
        let Ok((body, raw)) = entry.checked(now) else {
            continue;
        };
        let rank = (body.signed, body.expires, raw);
        match best.get(&body.key) {
            Some((held, _)) if *held >= rank => {}
            _ => {
                best.insert(body.key, (rank, entry));
            }
        }
    }
    if best.len() > MAX_LIST {
        let mut order: Vec<_> = best.iter().map(|(key, (rank, _))| (rank.0, key)).collect();
        // The latest first; of equal ones, the smallest key first.
        order.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let dropped: Vec<String> = order[MAX_LIST..].iter().map(|o| o.1.clone()).collect();
        for key in dropped {
            best.remove(&key);
        }
    }
    best.into_values().map(|(_, entry)| entry).collect()
}

#[derive(Deserialize)]
struct Copy {
    r#type: String,
    version: u64,
    entries: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct StrictCopy(#[serde(deserialize_with = "object")] Copy);

/// The entries of a copy, not yet checked: [`merge`] passes over those that are
/// not valid. Refuses the copy whole where §11.8 says so.
pub fn copy_entries(text: &[u8]) -> Result<Vec<Entry>, Invalid> {
    if text.len() > MAX_COPY_BYTES {
        return Err(Invalid);
    }
    let StrictCopy(copy) = serde_json::from_slice(text).map_err(|_| Invalid)?;
    if copy.r#type != "x-relay-list" || copy.version != 1 || copy.entries.len() > MAX_COPY_ENTRIES {
        return Err(Invalid);
    }
    let entries = copy.entries.into_iter();
    Ok(entries
        .filter_map(|e| serde_json::from_value(e).ok())
        .collect())
}

/// A copy of `entries`, as a file or a relay serves it.
pub fn write_copy(entries: &[Entry]) -> String {
    serde_json::json!({"type": "x-relay-list", "version": 1, "entries": entries}).to_string()
}

/// What a relay that holds `held` answers to a peer's `have`: the entries that
/// the peer lacks or holds older, and the keys that the relay wants.
pub fn difference(
    held: &[Entry],
    have: &BTreeMap<String, u64>,
    now: u64,
) -> (Vec<Entry>, Vec<String>) {
    let mine: BTreeMap<String, (u64, &Entry)> = held
        .iter()
        .filter_map(|entry| Some((entry.read(now).ok()?, entry)))
        .map(|(body, entry)| (body.key, (body.signed, entry)))
        .collect();
    let newer = |(key, (signed, _)): &(&String, &(u64, &Entry))| {
        have.get(*key).is_none_or(|theirs| signed > theirs)
    };
    let entries = mine.iter().filter(newer).map(|(_, (_, e))| (*e).clone());
    let want = have
        .iter()
        .filter(|(key, theirs)| mine.get(*key).is_none_or(|(signed, _)| signed < *theirs))
        .map(|(key, _)| key.clone());
    (entries.collect(), want.collect())
}

/// Where a new peer asks first. It holds no entry and no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seed {
    pub made: u64,
    pub files: Vec<String>,
    pub relays: Vec<String>,
}

#[derive(Deserialize)]
struct RawSeed {
    r#type: String,
    version: u64,
    made: u64,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    relays: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct StrictSeed(#[serde(deserialize_with = "object")] RawSeed);

impl Seed {
    pub fn parse(text: &[u8]) -> Result<Self, Invalid> {
        let StrictSeed(seed) = serde_json::from_slice(text).map_err(|_| Invalid)?;
        let (files, relays) = (
            seed.files.unwrap_or_default(),
            seed.relays.unwrap_or_default(),
        );
        let fine = seed.r#type == "x-relay-seed"
            && seed.version == 1
            && seed.made <= MAX_INT
            && files.len() <= MAX_SEED_URLS
            && relays.len() <= MAX_SEED_URLS
            && files.iter().all(|url| file_url(url))
            && relays.iter().all(|url| relay_url(url));
        fine.then_some(Self {
            made: seed.made,
            files,
            relays,
        })
        .ok_or(Invalid)
    }

    /// The relays to ask at `now`: none once the seed is 180 days old.
    pub fn relays_at(&self, now: u64) -> &[String] {
        if now < self.made.saturating_add(SEED_RELAYS_FOR) {
            &self.relays
        } else {
            &[]
        }
    }
}

/// The bodies of a `POST` to [`LIST_PATH`], and its answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum Message {
    /// What a peer holds: each key with the `signed` of its entry.
    #[serde(rename = "x-relay-list_have")]
    Have { have: BTreeMap<String, u64> },
    /// Entries, and the keys that the sender of this message wants.
    #[serde(rename = "x-relay-list_entries")]
    Entries {
        entries: Vec<Entry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        want: Option<Vec<String>>,
    },
    /// What a relay did with the entries of a `POST`.
    #[serde(rename = "x-relay-list_taken")]
    Taken {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        taken: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<BTreeMap<String, String>>,
    },
}

#[derive(Deserialize)]
struct StrictMessage(#[serde(deserialize_with = "object")] Message);

fn keys<'a>(mut all: impl Iterator<Item = &'a String>) -> bool {
    all.all(|key| hex::<32>(key).is_some())
}

/// Whether `text` has the form of a code (§3.2).
fn code(text: &str) -> bool {
    let part = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-';
    (1..=64).contains(&text.len()) && text.bytes().all(part)
}

fn once(all: &[String]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    all.iter().all(|key| seen.insert(key))
}

impl Message {
    /// A message in its form. Whether its entries are valid is for [`merge`].
    pub fn parse(text: &[u8]) -> Result<Self, Invalid> {
        if text.len() > MAX_COPY_BYTES {
            return Err(Invalid);
        }
        let StrictMessage(message) = serde_json::from_slice(text).map_err(|_| Invalid)?;
        let fine = match &message {
            Self::Have { have } => {
                have.len() <= MAX_LIST && keys(have.keys()) && have.values().all(|n| *n <= MAX_INT)
            }
            Self::Entries { entries, want } => {
                let want = want.as_deref().unwrap_or_default();
                let shaped = |e: &Entry| {
                    hex::<64>(&e.sig).is_some()
                        && !e.body.is_empty()
                        && e.body.len() <= 1366
                        && e.body
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                };
                entries.len() <= MAX_LIST
                    && entries.iter().all(shaped)
                    && want.len() <= MAX_LIST
                    && keys(want.iter())
                    && once(want)
            }
            Self::Taken { taken, refused } => {
                let taken = taken.as_deref().unwrap_or_default();
                let refused = refused.as_ref();
                taken.len() <= MAX_LIST
                    && keys(taken.iter())
                    && once(taken)
                    && refused.is_none_or(|r| {
                        r.len() <= MAX_LIST && keys(r.keys()) && r.values().all(|why| code(why))
                    })
            }
        };
        fine.then_some(message).ok_or(Invalid)
    }
}
