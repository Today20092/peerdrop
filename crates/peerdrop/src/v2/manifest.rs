//! Offers over several frames (§6.5): how a sender cuts one, and how a
//! receiver checks the pages and keeps them until the offer is whole.

use std::ops::Range;
use std::sync::Arc;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::{Item, Limits, Offer};
use crate::control::Error;
use crate::state::{Result as Stored, State, StateError, lock};
use crate::wire::{DeclineReason, MAX_INTEGER, valid_digest};

/// The whole of a paged offer, in its first page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Manifest {
    pub pages: u64,
    pub total_items: u64,
    /// Of all files.
    pub total_bytes: u64,
    /// Names the items, however they are cut into pages.
    pub snapshot_blake3: String,
}

impl Manifest {
    /// Of items in canonical order, to be sent in so many pages.
    #[must_use]
    pub fn of(items: &[Item], pages: u64) -> Self {
        let mut snapshot = Snapshot::new(items.len() as u64);
        items.iter().for_each(|item| snapshot.add(item));
        Self {
            pages,
            total_items: items.len() as u64,
            total_bytes: items.iter().filter_map(Item::bytes).sum(),
            snapshot_blake3: snapshot.digest(),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        (1..=MAX_INTEGER).contains(&self.pages)
            && (1..=250_000).contains(&self.total_items)
            && self.total_bytes <= MAX_INTEGER
            && valid_digest(&self.snapshot_blake3)
    }

    pub(crate) fn over_a_cap(&self, limits: &Limits) -> bool {
        self.total_items > limits.max_total_items
            || limits
                .max_transfer_bytes
                .is_some_and(|cap| self.total_bytes > cap)
    }
}

/// A longer one has no place in the digest, and nobody takes it either.
const LONGEST_PATH: usize = u16::MAX as usize;

/// The digest of a set of items, fed in canonical order.
struct Snapshot(blake3::Hasher);

impl Snapshot {
    fn new(total: u64) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"peerdrop/snapshot/v2\0");
        hasher.update(&total.to_be_bytes());
        Self(hasher)
    }

    fn add(&mut self, item: &Item) {
        for text in [&item.id, item.kind.name(), &item.path] {
            self.0.update(&(text.len() as u16).to_be_bytes());
            self.0.update(text.as_bytes());
        }
        for number in [item.size, item.modified_ms] {
            self.0.update(&[u8::from(number.is_some())]);
            if let Some(number) = number {
                self.0.update(&number.to_be_bytes());
            }
        }
    }

    fn digest(&self) -> String {
        self.0.finalize().to_hex().to_string()
    }
}

/// No page of this peer is longer, so that one takes no long time on a slow
/// connection.
const PAGE_BYTES: usize = 512 * 1024;
/// How many unacknowledged pages after page 0 a sender keeps in flight (§6.5).
pub(crate) const PIPELINE_WINDOW: usize = 8;
/// For all that is beside the items in a frame.
const HEAD: usize = 2048;

/// Cuts `items` into pages that each fit one frame. `None`: one of them fits
/// none.
pub(crate) fn cut<T: Serialize>(items: &[T], limits: &Limits) -> Option<Vec<Range<usize>>> {
    let most = limits.max_items_per_page as usize;
    let room = PAGE_BYTES.min(limits.max_list_bytes as usize) - HEAD;
    let mut pages = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    let mut len = Length(0);
    for (at, item) in items.iter().enumerate() {
        len.0 = 1;
        serde_json::to_writer(&mut len, item).ok()?;
        if len.0 > room {
            return None;
        }
        if bytes + len.0 > room || at - start == most {
            pages.push(start..at);
            (start, bytes) = (at, 0);
        }
        bytes += len.0;
    }
    pages.push(start..items.len());
    Some(pages)
}

/// Counts what is written.
pub(super) struct Length(pub(super) usize);

impl std::io::Write for Length {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Makes a paged offer of one that is too long for a frame, and says where its
/// pages are.
pub(crate) fn paged(offer: &mut Offer, limits: &Limits) -> Result<Vec<Range<usize>>, Error> {
    let cannot = |why: String| Err(Error::Invalid(why));
    let most = limits.max_total_items;
    if offer.items.len() as u64 > most {
        return cannot(format!(
            "more files than one transfer can list ({most}): send them in parts, or as one archive"
        ));
    }
    if offer.items.iter().any(Item::is_endless) {
        return cannot("a stream of unknown length can't go with so many files".into());
    }
    offer.items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    let short = offer.items.iter().all(|i| i.path.len() <= LONGEST_PATH);
    let Some(pages) = cut(&offer.items, limits).filter(|_| short) else {
        return cannot("a file name that is too long for the other peer".into());
    };
    // Every page of an answer names it.
    offer
        .delivery_id
        .get_or_insert_with(|| offer.transfer_id.clone());
    offer.manifest = Some(Manifest::of(&offer.items, pages.len() as u64));
    Ok(pages)
}

/// The pages break a rule: `decline` with `manifest_invalid`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Invalid;

/// The checks of a paged offer that need no other page at hand.
pub(crate) struct Intake {
    manifest: Manifest,
    /// How many items are held, and the sum of their sizes.
    pub(crate) held: u64,
    bytes: u64,
    last: String,
    snapshot: Snapshot,
    page: Option<u64>,
    /// What an earlier attempt left was taken in: the page after the first one
    /// can be any.
    resumed: bool,
}

impl Intake {
    pub(crate) fn new(manifest: Manifest) -> Self {
        Self {
            snapshot: Snapshot::new(manifest.total_items),
            manifest,
            held: 0,
            bytes: 0,
            last: String::new(),
            page: None,
            resumed: false,
        }
    }

    pub(crate) fn whole(&self) -> bool {
        self.held == self.manifest.total_items
    }

    fn add(&mut self, item: &Item) -> Result<(), Invalid> {
        self.bytes = self.bytes.saturating_add(item.bytes().unwrap_or(0));
        let good = item.id > self.last
            && item.path.len() <= LONGEST_PATH
            && !item.is_endless()
            && !self.whole()
            && self.bytes <= self.manifest.total_bytes;
        if !good {
            return Err(Invalid);
        }
        self.snapshot.add(item);
        self.last.clone_from(&item.id);
        self.held += 1;
        Ok(())
    }

    /// Takes a page of an earlier attempt.
    fn kept(&mut self, page: &Kept) -> Result<(), Invalid> {
        self.resumed = true;
        if page.first != self.held {
            return Err(Invalid);
        }
        page.items.iter().try_for_each(|item| self.add(item))
    }

    /// Checks a page, and returns its items that are new.
    pub(crate) fn page<'a>(&mut self, offer: &'a Offer) -> Result<&'a [Item], Invalid> {
        let (index, first) = (offer.page_index.unwrap_or(0), offer.first_item.unwrap_or(0));
        let in_turn = match self.page {
            None => index == 0,
            Some(0) if self.resumed => index > 0,
            Some(last) => index == last + 1,
        };
        let overlaps = self.resumed && self.page.is_none_or(|page| page == 0);
        let adjoins = first == self.held || (overlaps && first < self.held);
        if !in_turn || index >= self.manifest.pages || !adjoins {
            return Err(Invalid);
        }
        let known = (self.held - first).min(offer.items.len() as u64);
        let new = &offer.items[known as usize..];
        if new.is_empty() && index > 0 {
            return Err(Invalid);
        }
        new.iter().try_for_each(|item| self.add(item))?;
        self.page = Some(index);
        let last = index + 1 == self.manifest.pages;
        // What was here before can make the first page the last one.
        let all_here = self.resumed && index == 0 && self.whole();
        (self.whole() == last || all_here)
            .then_some(new)
            .ok_or(Invalid)
    }

    /// After the last page: whether these are the items of the digest.
    pub(crate) fn finish(&self) -> Result<(), Invalid> {
        let good = self.whole()
            && self.bytes == self.manifest.total_bytes
            && self.snapshot.digest() == self.manifest.snapshot_blake3;
        good.then_some(()).ok_or(Invalid)
    }
}

/// How many paged offers that broke off are kept, and for how long. They hold
/// names, so not for longer than a retry may take.
const KEEP: usize = 4;
const KEEP_MS: u64 = 24 * 60 * 60 * 1000;
/// The most that one of them may take on the disk. 250,000 items with paths of
/// 350 bytes fit.
const MOST_BYTES: usize = 128 << 20;

/// Items of one page: a line of a value in the store.
#[derive(Serialize, Deserialize)]
struct Kept {
    first: u64,
    items: Vec<Item>,
}

/// Borrowed form of [`Kept`] for writing without cloning the page's items.
#[derive(Serialize)]
struct KeptRef<'a> {
    first: u64,
    items: &'a [Item],
}

/// Deserializes one [`Kept`] line directly into an existing `Vec<Item>`.
struct AppendKept<'a>(&'a mut Vec<Item>);

impl<'de> DeserializeSeed<'de> for AppendKept<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct KeptVisitor<'a>(&'a mut Vec<Item>);

        impl<'de> Visitor<'de> for KeptVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a kept page object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                let (mut saw_first, mut saw_items) = (false, false);
                while let Some(key) = map.next_key::<&str>()? {
                    match key {
                        "first" => {
                            let _: u64 = map.next_value()?;
                            saw_first = true;
                        }
                        "items" => {
                            map.next_value_seed(AppendItems(self.0))?;
                            saw_items = true;
                        }
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                if saw_first && saw_items {
                    Ok(())
                } else {
                    Err(de::Error::missing_field(if !saw_first {
                        "first"
                    } else {
                        "items"
                    }))
                }
            }
        }

        deserializer.deserialize_map(KeptVisitor(self.0))
    }
}

struct AppendItems<'a>(&'a mut Vec<Item>);

impl<'de> DeserializeSeed<'de> for AppendItems<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct ItemsVisitor<'a>(&'a mut Vec<Item>);

        impl<'de> Visitor<'de> for ItemsVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a sequence of items")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                while let Some(item) = seq.next_element::<Item>()? {
                    self.0.push(item);
                }
                Ok(())
            }
        }

        deserializer.deserialize_seq(ItemsVisitor(self.0))
    }
}

/// The pages of one offer in the store: a retry finds what came before it.
pub(crate) struct Pages {
    state: Arc<State>,
    key: String,
    bytes: usize,
    /// Of a stranger: its bytes count in the budget of all strangers (§9.1).
    stranger: bool,
}

impl Pages {
    /// The name of an offer's pages, the same for each attempt. The key in the
    /// store has the time after it.
    pub(crate) fn name(peer: &str, offer: &Offer, manifest: &Manifest) -> String {
        let of = format!(
            "{peer}\0{}\0{}\0{}",
            offer.delivery(),
            manifest.snapshot_blake3,
            manifest.total_items
        );
        format!("page-{}", &blake3::hash(of.as_bytes()).to_hex()[..32])
    }

    /// Takes in what an earlier attempt left. Only one runs at a time.
    pub(crate) fn open(
        state: &Arc<State>,
        name: &str,
        manifest: &Manifest,
    ) -> Stored<(Self, Intake)> {
        prune(state, KEEP)?;
        let store = state.storage();
        let mut intake = Intake::new(manifest.clone());
        for key in store.list(&format!("{name}-"))? {
            let text = store.load(&key)?.unwrap_or_default();
            if lines(&text).all(|page| intake.kept(&page).is_ok()) {
                let (state, bytes) = (state.clone(), text.len());
                return Ok((Self::new(state, key, bytes), intake));
            }
            store.remove(&key)?;
            intake = Intake::new(manifest.clone());
        }
        let key = format!("{name}-{}", crate::now_ms());
        store.save(&key, "")?;
        Ok((Self::new(state.clone(), key, 0), intake))
    }

    fn new(state: Arc<State>, key: String, bytes: usize) -> Self {
        let stranger = false;
        Self {
            state,
            key,
            bytes,
            stranger,
        }
    }

    /// Counts its bytes, from now on, in the budget of all strangers. `busy`
    /// if they do not fit beside the others.
    pub(crate) fn of_a_stranger(&mut self) -> Result<(), DeclineReason> {
        self.stranger = true;
        let here = std::mem::take(&mut self.bytes);
        self.count(here)
    }

    /// Takes `bytes` more. A stranger's that do not fit are `busy`, and its
    /// pages go.
    fn count(&mut self, bytes: usize) -> Result<(), DeclineReason> {
        if self.stranger {
            let mut shared = lock(&self.state.pages_of_strangers);
            if shared.saturating_add(bytes) > self.state.most_pages_of_strangers {
                // Before another one asks: else several refuse each other, and
                // none is left. The pages go first, then their bytes.
                let _ = self.state.storage().remove(&self.key);
                *shared -= std::mem::take(&mut self.bytes);
                return Err(DeclineReason::Busy);
            }
            *shared += bytes;
        }
        self.bytes += bytes;
        Ok(())
    }

    /// On disk before the sender hears that it is held.
    pub(crate) fn add(&mut self, first: u64, items: &[Item]) -> Result<(), DeclineReason> {
        if items.is_empty() {
            return Ok(());
        }
        let internal = |_| DeclineReason::Internal;
        let page = KeptRef { first, items };
        let line = serde_json::to_string(&page).map_err(|_| DeclineReason::Internal)?;
        if self.bytes + line.len() > MOST_BYTES {
            return Err(DeclineReason::TooLarge);
        }
        self.count(line.len())?;
        let store = self.state.storage();
        store.append(&self.key, &line).map_err(internal)
    }

    /// Every item, once all of them are here.
    pub(crate) fn items(&self, total: u64) -> Stored<Vec<Item>> {
        let cap = usize::try_from(total).map_err(|_| StateError::new("too many items"))?;
        let mut items = Vec::with_capacity(cap);
        {
            let text = self.state.storage().load(&self.key)?.unwrap_or_default();
            for line in text.split('\n').filter(|line| !line.is_empty()) {
                let before = items.len();
                let mut de = serde_json::Deserializer::from_str(line);
                if AppendKept(&mut items).deserialize(&mut de).is_err() || de.end().is_err() {
                    items.truncate(before);
                }
            }
        }
        let whole = items.len() as u64 == total;
        whole
            .then_some(items)
            .ok_or_else(|| StateError::new("a page is gone"))
    }

    /// The offer has its answer, so nobody comes back for its pages.
    pub(crate) fn forget(self) {
        let _ = self.state.storage().remove(&self.key);
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        if self.stranger {
            *lock(&self.state.pages_of_strangers) -= self.bytes;
        }
    }
}

/// The pages in a value. A line that a crash cut short is passed over: its
/// page was not acknowledged.
fn lines(text: &str) -> impl Iterator<Item = Kept> {
    text.split('\n')
        .filter(|line| !line.is_empty())
        .flat_map(serde_json::from_str)
}

/// Forgets paged offers that nobody came back for.
pub(crate) fn prune_manifests(state: &State) -> Stored<()> {
    prune(state, KEEP)
}

fn prune(state: &State, keep: usize) -> Stored<()> {
    let mut old = Vec::new();
    for key in state.storage().list("page-")? {
        let (name, at) = key.rsplit_once('-').unwrap_or_default();
        if !crate::state::lock(&state.running).contains_key(name) {
            old.push((at.parse().unwrap_or(0), key));
        }
    }
    let now = crate::now_ms();
    // A time still to come is from before the clock was set back: older than all others.
    old.sort_unstable_by(|a, b| (b.0 <= now, b).cmp(&(a.0 <= now, a)));
    let limit = now.saturating_sub(KEEP_MS);
    for (n, (at, key)) in old.into_iter().enumerate() {
        if n >= keep || at < limit {
            let (name, _) = key.rsplit_once('-').unwrap_or_default();
            let Some(_turn) = state.storage().run(name)? else {
                continue;
            };
            state.storage().remove(&key)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::state::{Files, Memory};
    use serde_json::Value;

    fn fixtures() -> Value {
        let path = "/../../docs/protocol/fixtures/manifests-v2.json";
        let text = std::fs::read_to_string([env!("CARGO_MANIFEST_DIR"), path].concat());
        serde_json::from_str(&text.unwrap()).unwrap()
    }

    fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
        serde_json::from_value(value.clone()).unwrap()
    }

    /// What a receiver does with the pages of an offer.
    fn take(offers: &[Offer]) -> Result<(), Invalid> {
        let mut whole = Offer::new("t".into(), None, vec![]);
        if let Some(manifest) = offers[0].manifest.clone() {
            let mut intake = Intake::new(manifest);
            for page in offers {
                whole.items.extend(intake.page(page)?.to_vec());
            }
            intake.finish()?;
        } else {
            whole.items = offers[0].items.clone();
        }
        (!whole.contradicts_itself()).then_some(()).ok_or(Invalid)
    }

    #[test]
    fn the_fixtures_are_taken_as_written() {
        let all = fixtures();
        for case in all["valid"].as_array().unwrap() {
            let items: Vec<Item> = read(&case["items"]);
            let manifest = Manifest::of(&items, 1);
            assert_eq!(manifest.snapshot_blake3, case["snapshot_blake3"]);
            for offers in case["offers"].as_object().unwrap().values() {
                assert_eq!(take(&read::<Vec<_>>(offers)), Ok(()), "{}", case["name"]);
            }
        }
        let digest = |items: &Value| Manifest::of(&read::<Vec<_>>(items), 1).snapshot_blake3;
        assert_eq!(digest(&all["same"]), digest(&all["valid"][0]["items"]));
        for case in all["invalid"].as_array().unwrap() {
            let offers: Vec<Offer> = read(&case["offers"]);
            assert_eq!(take(&offers), Err(Invalid), "{}", case["name"]);
        }
    }

    fn dirs(count: usize) -> Vec<Item> {
        let item = |n| serde_json::json!({"id": format!("{n:06}"), "kind": "dir", "path": format!("ordner-\u{e4}/{n}")});
        (0..count).map(|n| read(&item(n))).collect()
    }

    fn in_pages(items: &[Item], size: u64) -> Vec<Offer> {
        let mut offer = Offer::new("t".into(), Some("d".into()), items.to_vec());
        let limits = Limits {
            max_items_per_page: size,
            ..Limits::OURS
        };
        let pages = paged(&mut offer, &limits).unwrap();
        let page = |(index, range): (u64, Range<usize>)| Offer {
            manifest: offer.manifest.clone().filter(|_| index == 0),
            delivery_id: offer.delivery_id.clone().filter(|_| index == 0),
            page_index: Some(index),
            first_item: Some(range.start as u64),
            items: offer.items[range].to_vec(),
            ..offer.clone()
        };
        (0..).zip(pages).map(page).collect()
    }

    /// Pages of another size go on from what is here, also after a crash cut
    /// a line short within a letter.
    #[test]
    fn a_retry_goes_on_after_what_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let items = dirs(10);
        let first = in_pages(&items, 3);
        let manifest = first[0].manifest.clone().unwrap();
        let name = Pages::name("p", &first[0], &manifest);
        {
            let state = Arc::new(State::new(Files::open(dir.path()).unwrap()));
            let (mut pages, mut intake) = Pages::open(&state, &name, &manifest).unwrap();
            for page in &first[..2] {
                let held = intake.held;
                pages.add(held, intake.page(page).unwrap()).unwrap();
            }
            let path = dir.path().join(format!("{}.json", pages.key));
            let mut text = std::fs::read(&path).unwrap();
            text.extend(b"\n{\"first\":6,\"items\":[{\"id\":\"x\xc3");
            std::fs::write(&path, text).unwrap();
        }
        let again = in_pages(&items, 4);
        let manifest = again[0].manifest.clone().unwrap();
        assert_eq!(Pages::name("p", &again[0], &manifest), name);
        assert_ne!(Pages::name("q", &again[0], &manifest), name);
        let state = Arc::new(State::new(Files::open(dir.path()).unwrap()));
        let (mut pages, mut intake) = Pages::open(&state, &name, &manifest).unwrap();
        assert_eq!(intake.page(&again[0]), Ok(&[][..]));
        assert_eq!(intake.held, 6);
        // The page with item 6 has also two that are here.
        for page in &again[1..] {
            let held = intake.held;
            pages.add(held, intake.page(page).unwrap()).unwrap();
        }
        assert_eq!(intake.finish(), Ok(()));
        assert_eq!(pages.items(10).unwrap(), items);
        pages.forget();
        assert!(state.storage().list("page-").unwrap().is_empty());
    }

    #[test]
    fn strangers_share_one_budget_and_get_it_back() {
        let items = dirs(10);
        let line = serde_json::to_string(&Kept {
            first: 0,
            items: items.clone(),
        });
        // One page fits, but not two.
        let mut state = State::new(Memory::default());
        state.most_pages_of_strangers = line.unwrap().len() * 3 / 2;
        let state = Arc::new(state);
        let first = in_pages(&items, 10);
        let manifest = first[0].manifest.clone().unwrap();
        let open = |peer, stranger| {
            let name = Pages::name(peer, &first[0], &manifest);
            let (mut pages, _) = Pages::open(&state, &name, &manifest).unwrap();
            if stranger {
                pages.of_a_stranger().unwrap();
            }
            pages
        };
        let mut one = open("p", true);
        one.add(0, &items).unwrap();
        let mut other = open("q", true);
        assert_eq!(other.add(0, &items), Err(DeclineReason::Busy));
        // What it was refused is not given back as well.
        drop(other);
        assert_eq!(*lock(&state.pages_of_strangers), one.bytes);
        drop(one);
        let mut other = open("q", true);
        other.add(0, &items).unwrap();
        open("r", false).add(0, &items).unwrap();
        drop(other);
        assert_eq!(*lock(&state.pages_of_strangers), 0);
    }

    /// All of them ask for more before one that was refused is gone.
    #[test]
    fn of_strangers_that_do_not_fit_together_one_is_left() {
        let items = dirs(10);
        let line = serde_json::to_string(&KeptRef {
            first: 0,
            items: &items,
        });
        let page = line.unwrap().len();
        // The largest offer has four pages, and nothing fits beside it.
        let mut state = State::new(Memory::default());
        state.most_pages_of_strangers = 4 * page;
        let state = Arc::new(state);
        let mut strangers: Vec<_> = (0..4)
            .map(|n| Pages::new(state.clone(), format!("page-{n}"), 0))
            .collect();
        for pages in &mut strangers {
            pages.of_a_stranger().unwrap();
        }
        let mut busy = [false; 4];
        for _ in 0..4 {
            for (pages, busy) in strangers.iter_mut().zip(&mut busy) {
                *busy = *busy || pages.add(0, &items) == Err(DeclineReason::Busy);
                let keys = state.storage().list("page-").unwrap();
                let held = keys.iter().map(|key| state.storage().load(key).unwrap());
                // A line of the store has its end as well.
                let held: usize = held
                    .flatten()
                    .map(|text| text.replace('\n', "").len())
                    .sum();
                assert!(held <= 4 * page, "{held}");
                assert_eq!(held, *lock(&state.pages_of_strangers));
            }
        }
        assert_eq!(busy.iter().filter(|busy| !**busy).count(), 1, "{busy:?}");
        drop(strangers);
        assert_eq!(*lock(&state.pages_of_strangers), 0);
    }

    #[test]
    fn a_stranger_whose_offer_is_too_large_gives_back_only_what_it_counted() {
        let state = Arc::new(State::new(Memory::default()));
        let mut pages = Pages::new(state.clone(), "page-x".into(), MOST_BYTES - 10);
        pages.of_a_stranger().unwrap();
        assert_eq!(pages.add(0, &dirs(10)), Err(DeclineReason::TooLarge));
        drop(pages);
        assert_eq!(*lock(&state.pages_of_strangers), 0);
    }

    #[test]
    fn only_a_few_broken_offers_are_kept() {
        let state = State::new(Memory::default());
        let now = crate::now_ms();
        let store = |n: u64, at: u64| {
            let key = format!("page-{n:032x}-{at}");
            state.storage().save(&key, "").unwrap();
            key
        };
        let old = store(0, now - KEEP_MS - 1);
        let keys: Vec<_> = (1..=KEEP as u64 + 1)
            .map(|n| store(n, now - 100 + n))
            .collect();
        prune_manifests(&state).unwrap();
        let left = state.storage().list("page-").unwrap();
        assert_eq!(left.len(), KEEP);
        assert!(!left.contains(&old) && !left.contains(&keys[0]));
    }

    #[test]
    fn opening_a_store_keeps_pages_in_use_by_another_process() {
        let dir = tempfile::tempdir().unwrap();
        let open = || State::new(Files::open(dir.path()).unwrap());
        let first = open();
        let turn = first.storage().run("page-a").unwrap().unwrap();
        first.storage().save("page-a-1", "first page").unwrap();
        assert!(open().storage().load("page-a-1").unwrap().is_some());
        drop(turn);
        assert!(open().storage().load("page-a-1").unwrap().is_none());
    }

    #[test]
    fn a_clock_set_back_does_not_take_the_newest_broken_offer() {
        let state = State::new(Memory::default());
        let now = crate::now_ms();
        for n in 0..=KEEP as u64 {
            let at = if n == 0 { now } else { now + KEEP_MS + n };
            let key = format!("page-{n:032x}-{at}");
            state.storage().save(&key, "").unwrap();
        }
        prune_manifests(&state).unwrap();
        let left = state.storage().list("page-").unwrap();
        assert_eq!(left.len(), KEEP);
        assert!(left.contains(&format!("page-{:032x}-{now}", 0)));
    }
}
