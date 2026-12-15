//! Turns files on this device into items to send.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::dir::Dir;
use crate::path::{local_parts, numbered};
use crate::send::{OnDisk, Outgoing, Source, SourceReader};
use crate::state::lock;
use crate::wire::{Item, ItemKind, MAX_INTEGER, MAX_ITEMS, MAX_TEXT};

/// What to send, and what was left out of it.
#[derive(Default)]
pub struct Paths {
    pub items: Vec<Outgoing>,
    pub skipped: Vec<LeftOut>,
}

/// Something inside a chosen folder that is not offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub path: PathBuf,
    pub why: Why,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Link,
    /// The name has no form that could travel, and is not guessed at.
    NotUnicode,
    /// Neither a file nor a folder.
    Special,
}

impl std::fmt::Display for LeftOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.path.display();
        match self.why {
            Why::Link => write!(f, "{path} (a link)"),
            Why::NotUnicode => write!(f, "{:?} (the name is not Unicode)", self.path),
            Why::Special => write!(f, "{path} (not a file or folder)"),
        }
    }
}

/// Files and folders, with everything inside a folder under its name.
///
/// Two that have one name get different ones, the same on a retry whatever the
/// order. An item's id comes from its path in the offer, which is thus its
/// own, so a retry gives the same ids too.
pub fn from_paths(paths: &[PathBuf]) -> io::Result<Paths> {
    let rules = Rules {
        naming: portable,
        most: MAX_ITEMS,
    };
    collect(paths, rules)
}

/// What an item is called, from its name on this device.
type Naming = fn(&str) -> io::Result<String>;

/// How names travel, and how many items one offer can have.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) naming: Naming,
    pub(crate) most: usize,
}

/// A file or folder that a person chose.
struct Root<'a> {
    path: &'a Path,
    /// Without links.
    real: PathBuf,
    name: String,
}

pub(crate) fn collect(paths: &[PathBuf], rules: Rules) -> io::Result<Paths> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for path in paths {
        // "." and ".." have a name only once resolved.
        let real = path.canonicalize()?;
        let no_name = || io::Error::other(format!("{} has no name", path.display()));
        let name = real.file_name().ok_or_else(no_name)?.to_str();
        let not_text = || io::Error::other(format!("the name of {path:?} is not Unicode"));
        let name = name.ok_or_else(not_text)?.to_owned();
        if seen.insert(real.clone()) {
            roots.push(Root { path, real, name });
        }
    }
    let mut order: Vec<_> = roots.iter().enumerate().collect();
    order.sort_by_key(|(_, root)| &root.real);
    let raw: Vec<_> = order.iter().map(|(_, root)| root.name.as_str()).collect();
    let mut names = vec![String::new(); roots.len()];
    for ((at, _), name) in order.iter().zip(distinct(&raw, rules.naming)?) {
        names[*at] = name;
    }

    let mut found = Paths::default();
    // One handle for the files that were chosen from one folder.
    let mut folders = HashMap::new();
    for (root, name) in roots.iter().zip(&names) {
        // Followed here, as the person named it; not inside a folder.
        let meta = std::fs::metadata(&root.real)?;
        let (base, below) = if meta.is_dir() {
            (Arc::new(Dir::open(&root.real)?), PathBuf::new())
        } else {
            let folder = root.real.parent().unwrap_or(&root.real);
            let base = match folders.get(folder) {
                Some(base) => Arc::clone(base),
                None => {
                    let base = Arc::new(Dir::open(folder)?);
                    folders.insert(folder.to_owned(), base.clone());
                    base
                }
            };
            (base, PathBuf::from(&root.name))
        };
        let here = Here {
            path: root.path.to_owned(),
            below,
            name: name.clone(),
        };
        walk(&here, &base, &meta, rules, &mut found)?;
    }
    if found.items.is_empty() {
        return Err(io::Error::other("there is nothing to send"));
    }
    Ok(found)
}

/// A name of its own for each of `raw`. One that travels unchanged keeps its
/// name; the others, and repeated ones, get a number.
fn distinct(raw: &[&str], naming: Naming) -> io::Result<Vec<String>> {
    let wished = raw.iter().map(|name| naming(name));
    let wished = wished.collect::<io::Result<Vec<_>>>()?;
    let wanted: HashSet<_> = wished.iter().collect();
    let mut order: Vec<_> = (0..raw.len()).collect();
    order.sort_by_key(|&at| wished[at] != raw[at]);
    let mut next = HashMap::new();
    let mut taken = HashSet::new();
    let mut names = wished.clone();
    for at in order {
        let n = next.entry(&wished[at]).or_insert(0);
        loop {
            *n += 1;
            let name = numbered(&wished[at], *n);
            if (*n == 1 || !wanted.contains(&name)) && taken.insert(name.clone()) {
                names[at] = name;
                break;
            }
        }
    }
    Ok(names)
}

/// A name other systems can hold.
fn portable(name: &str) -> io::Result<String> {
    // Part of a name on Unix. To the receiver `\` is a separator, and `a:b`
    // starts with a drive.
    let parts = local_parts(&name.replace(['\\', ':'], "_")).map_err(io::Error::other)?;
    Ok(parts.join("_"))
}

/// Where a walk is.
struct Here {
    /// On this device, as the person wrote it.
    path: PathBuf,
    /// The same, from the folder that is held open.
    below: PathBuf,
    /// In the offer.
    name: String,
}

fn walk(
    here: &Here,
    base: &Arc<Dir>,
    meta: &std::fs::Metadata,
    rules: Rules,
    found: &mut Paths,
) -> io::Result<()> {
    if found.items.len() >= rules.most {
        return Err(io::Error::other(format!(
            "more than {} files and folders: send them in parts, or as one archive",
            rules.most
        )));
    }
    if meta.is_file() {
        found.items.push(file(here, base, meta));
        return Ok(());
    }
    let mut leave_out = |path, why| found.skipped.push(LeftOut { path, why });
    if !meta.is_dir() {
        leave_out(here.path.clone(), Why::Special);
        return Ok(());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&here.path)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        match path.file_name().and_then(|name| name.to_str()) {
            _ if meta.is_symlink() => leave_out(path, Why::Link),
            None => leave_out(path, Why::NotUnicode),
            Some(name) => entries.push((name.to_owned(), path, meta)),
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let raw: Vec<_> = entries.iter().map(|(name, ..)| name.as_str()).collect();
    let names = distinct(&raw, rules.naming)?;
    let before = found.items.len();
    for ((raw, path, meta), name) in entries.into_iter().zip(names) {
        let inside = Here {
            path,
            below: here.below.join(raw),
            name: format!("{}/{name}", here.name),
        };
        walk(&inside, base, &meta, rules, found)?;
    }
    if found.items.len() == before {
        let item = Item {
            id: id_of(&here.name),
            kind: ItemKind::Dir,
            path: Some(here.name.clone()),
            ..Item::default()
        };
        found.items.push(Outgoing { item, source: None });
    }
    Ok(())
}

fn id_of(name: &str) -> String {
    blake3::hash(name.as_bytes()).to_hex()[..16].to_owned()
}

/// When a file last changed, as an item says it.
pub(crate) fn modified_ms(meta: &std::fs::Metadata) -> Option<u64> {
    let modified = meta.modified().ok();
    let modified = modified.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
    modified
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .filter(|ms| *ms <= MAX_INTEGER)
}

fn file(here: &Here, base: &Arc<Dir>, meta: &std::fs::Metadata) -> Outgoing {
    let item = Item {
        id: id_of(&here.name),
        kind: ItemKind::File,
        path: Some(here.name.clone()),
        size: Some(meta.len()),
        modified_ms: modified_ms(meta),
        ..Item::default()
    };
    let (base, below) = (base.clone(), here.below.clone());
    // Through no link: what became one since is not what was chosen.
    let open = Arc::new(move || base.read_below(&below));
    let on_disk = OnDisk {
        path: std::path::absolute(&here.path).unwrap_or_else(|_| here.path.clone()),
        open: open.clone(),
    };
    let mut source = Source::new(move || {
        let open = open.clone();
        Box::pin(async move {
            let file = tokio::task::spawn_blocking(move || open());
            let file = file.await.map_err(io::Error::other)??;
            let reader: SourceReader = Box::pin(tokio::fs::File::from_std(file));
            Ok(reader)
        })
    });
    source.on_disk = Some(on_disk);
    Outgoing {
        item,
        source: Some(source),
    }
}

/// A stream nobody knows the length of, such as standard input. It can be
/// read once, so it can't be sent again.
pub fn from_reader(name: &str, reader: SourceReader) -> io::Result<Outgoing> {
    Ok(once(portable(name)?, reader))
}

pub(crate) fn once(name: String, reader: SourceReader) -> Outgoing {
    let item = Item {
        id: id_of(&name),
        kind: ItemKind::File,
        path: Some(name),
        ..Item::default()
    };
    let reader = Mutex::new(Some(reader));
    let source = Source::new(move || {
        let reader = lock(&reader).take();
        Box::pin(async { reader.ok_or_else(|| io::Error::other("already read")) })
    });
    Outgoing {
        item,
        source: Some(source),
    }
}

/// A short text, which travels inside the offer.
pub fn from_text(text: &str) -> io::Result<Outgoing> {
    if text.len() > MAX_TEXT {
        return Err(io::Error::other("a text over 64 KiB: send it as a file"));
    }
    let item = Item {
        id: "text".into(),
        kind: ItemKind::Text,
        text: Some(text.to_owned()),
        mime: Some("text/plain".into()),
        ..Item::default()
    };
    Ok(Outgoing { item, source: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_chosen_things_with_one_name_stay_apart() {
        let all = include_str!("../../../docs/protocol/fixtures/paths-v2.json");
        let all: serde_json::Value = serde_json::from_str(all).unwrap();
        for case in all["roots"].as_array().unwrap() {
            let dir = tempfile::tempdir().unwrap();
            let texts = |key: &str| {
                let list = case[key].as_array().unwrap().iter();
                list.map(|v| v.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            let mut chosen = Vec::new();
            for name in texts("chosen") {
                let path = dir.path().join(&name);
                if name.contains('.') {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, "x").unwrap();
                } else {
                    std::fs::create_dir_all(&path).unwrap();
                }
                chosen.push(path);
            }
            for found in [from_paths(&chosen), crate::v2::from_paths(&chosen)] {
                let items = found.unwrap().items;
                let paths = items.iter().map(|o| o.item.path.clone().unwrap());
                assert_eq!(paths.collect::<Vec<_>>(), texts("offered"));
                let ids: HashSet<_> = items.iter().map(|o| &o.item.id).collect();
                assert_eq!(ids.len(), items.len());
            }
        }
    }

    #[test]
    fn names_made_alike_stay_apart() {
        let names = distinct(&["a:b.txt", "a_b.txt", "a?b.txt"], portable).unwrap();
        assert_eq!(names, ["a_b (2).txt", "a_b.txt", "a_b (3).txt"]);
    }

    /// A name that has no Unicode form: bytes on Unix, half a surrogate pair
    /// on Windows. macOS refuses to make one.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_name_that_is_not_unicode_is_reported() {
        #[cfg(windows)]
        let names = {
            use std::os::windows::ffi::OsStringExt;
            [std::ffi::OsString::from_wide(&[0x61, 0xD800, 0x62])]
        };
        #[cfg(unix)]
        let names = {
            use std::os::unix::ffi::OsStringExt;
            let all = include_str!("../../../docs/protocol/fixtures/paths-v2.json");
            let all: serde_json::Value = serde_json::from_str(all).unwrap();
            let hex = all["not_unicode_hex"].as_array().unwrap().clone();
            hex.into_iter().map(|name| {
                let name = name.as_str().unwrap().as_bytes();
                let bytes = data_encoding::HEXLOWER.decode(name).unwrap();
                std::ffi::OsString::from_vec(bytes)
            })
        };
        for name in names {
            let dir = tempfile::tempdir().unwrap();
            let bad = dir.path().join(&name);
            std::fs::write(&bad, "x").unwrap();
            std::fs::write(dir.path().join("good"), "x").unwrap();
            let found = crate::v2::from_paths(&[dir.path().to_owned()]).unwrap();
            assert_eq!(found.items.len(), 1);
            let left_out = LeftOut {
                path: bad.clone(),
                why: Why::NotUnicode,
            };
            assert_eq!(found.skipped, [left_out]);
            let error = from_paths(&[bad]).err().unwrap().to_string();
            assert!(error.contains("not Unicode"), "{error}");
        }
    }

    #[test]
    fn a_folder_keeps_its_shape_and_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("trip");
        std::fs::create_dir_all(trip.join("day 1")).unwrap();
        std::fs::create_dir_all(trip.join("empty")).unwrap();
        std::fs::write(trip.join("day 1/a.jpg"), "x").unwrap();
        let sent = |found: &Paths| -> Vec<(String, String)> {
            found
                .items
                .iter()
                .map(|o| (o.item.id.clone(), o.item.path.clone().unwrap()))
                .collect()
        };
        let first = sent(&from_paths(std::slice::from_ref(&trip)).unwrap());
        let paths: Vec<_> = first.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, ["trip/day 1/a.jpg", "trip/empty"]);
        std::fs::write(trip.join("another"), "y").unwrap();
        let second = sent(&from_paths(&[trip]).unwrap());
        assert!(first.iter().all(|i| second.contains(i)));
    }
}
