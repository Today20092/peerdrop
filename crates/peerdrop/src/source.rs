//! Turns files on this device into items to send.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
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
#[non_exhaustive]
pub struct LeftOut {
    pub path: PathBuf,
    pub why: Why,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
        keep: Keep::default(),
    };
    collect(paths, rules)
}

/// The metadata of v2 §11.4 that a person chose to send. Both off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keep {
    /// Files that may be run say so (`x-exec-mode`). Unix only: elsewhere no
    /// file says that it may be run.
    pub exec: bool,
    /// Links inside a chosen folder go as links (`x-symlink`), where their
    /// target, as text, passes the receiver's rules of §11.4: relative, `..`
    /// only first and no higher than the receiver's destination, never into
    /// its partial files. Such a target may still lead outside what is sent,
    /// or to nothing. Others are left out as before.
    pub links: bool,
}

/// What an item is called, from its name on this device.
type Naming = fn(&str) -> io::Result<String>;

/// How names travel, and how many items one offer can have.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub(crate) naming: Naming,
    pub(crate) most: usize,
    pub(crate) keep: Keep,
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
    // One handle (and bounded subdirectory cache) for files chosen from one folder.
    let mut folders: HashMap<PathBuf, Arc<DirCache>> = HashMap::new();
    for (root, name) in roots.iter().zip(&names) {
        // Followed here, as the person named it; not inside a folder.
        let meta = std::fs::metadata(&root.real)?;
        let (cache, below) = if meta.is_dir() {
            (
                Arc::new(DirCache::new(Arc::new(Dir::open(&root.real)?))),
                PathBuf::new(),
            )
        } else {
            let folder = root.real.parent().unwrap_or(&root.real);
            let cache = match folders.get(folder) {
                Some(cache) => Arc::clone(cache),
                None => {
                    let cache = Arc::new(DirCache::new(Arc::new(Dir::open(folder)?)));
                    folders.insert(folder.to_owned(), cache.clone());
                    cache
                }
            };
            (cache, PathBuf::from(&root.name))
        };
        let here = Here {
            path: root.path.to_owned(),
            below,
            name: name.clone(),
        };
        walk(&here, &cache, &meta, rules, &mut found)?;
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

/// Bounded LRU cache of open subdirectory handles under one chosen root `Dir`.
/// Populated lazily when files are opened so folders stay unheld while waiting
/// for consent, and bounded so 250k-file trees never exhaust file descriptors.
const DIR_CACHE_CAP: usize = 64;

struct DirCache {
    base: Arc<Dir>,
    /// Most-recently-used at the back so consecutive files in one folder hit first.
    entries: Mutex<Vec<(PathBuf, Arc<Dir>)>>,
}

impl DirCache {
    fn new(base: Arc<Dir>) -> Self {
        Self {
            base,
            entries: Mutex::new(Vec::new()),
        }
    }

    fn get(&self, key: &Path) -> Option<Arc<Dir>> {
        let mut entries = lock(&self.entries);
        let pos = entries.iter().rposition(|(path, _)| path == key)?;
        let last = entries.len() - 1;
        if pos != last {
            let entry = entries.remove(pos);
            entries.push(entry);
        }
        Some(Arc::clone(&entries[last].1))
    }

    fn insert(&self, key: PathBuf, dir: Arc<Dir>) {
        let mut entries = lock(&self.entries);
        if let Some(pos) = entries.iter().rposition(|(path, _)| path == &key) {
            entries.remove(pos);
        } else if entries.len() >= DIR_CACHE_CAP {
            entries.remove(0);
        }
        entries.push((key, dir));
    }

    fn evict(&self, key: &Path) {
        let mut entries = lock(&self.entries);
        if let Some(pos) = entries.iter().rposition(|(path, _)| path == key) {
            entries.remove(pos);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.entries).len()
    }

    /// Opens `below` under `self.base` without following any link, caching
    /// traversed parent folders in the bounded LRU.
    fn read_below(&self, below: &Path) -> io::Result<std::fs::File> {
        let mut parts = Vec::new();
        for component in below.components() {
            match component {
                Component::Normal(name) => {
                    parts.push(
                        name.to_str()
                            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
                    );
                }
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        let Some((&file_name, parents)) = parts.split_last() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        if parents.is_empty() {
            return self.base.read(file_name);
        }
        let parent_path = below.parent().unwrap_or_else(|| Path::new(""));
        if let Some(dir) = self.get(parent_path) {
            match dir.read(file_name) {
                Ok(file) => return Ok(file),
                Err(_) => self.evict(parent_path),
            }
        }
        // Start from the deepest cached ancestor prefix, or `self.base`.
        let mut prefix = parent_path;
        let mut start_depth = parents.len();
        let mut current = None;
        while start_depth > 0 {
            if let Some(dir) = self.get(prefix) {
                current = Some(dir);
                break;
            }
            prefix = prefix.parent().unwrap_or_else(|| Path::new(""));
            start_depth -= 1;
        }
        let mut dir = current.unwrap_or_else(|| Arc::clone(&self.base));
        let mut built = PathBuf::new();
        for part in &parents[..start_depth] {
            built.push(part);
        }
        for part in &parents[start_depth..] {
            dir = Arc::new(dir.enter(part, false)?);
            built.push(part);
            self.insert(built.clone(), Arc::clone(&dir));
        }
        dir.read(file_name)
    }
}

fn walk(
    here: &Here,
    cache: &Arc<DirCache>,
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
        let mut file = file(here, cache, meta);
        file.item.exec = rules.keep.exec && may_run(meta);
        found.items.push(file);
        return Ok(());
    }
    let mut leave_out = |path, why| found.skipped.push(LeftOut { path, why });
    if !meta.is_dir() {
        leave_out(here.path.clone(), Why::Special);
        return Ok(());
    }
    let (mut entries, mut links) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(&here.path)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        match path.file_name().and_then(|name| name.to_str()) {
            Some(name) if meta.is_symlink() && rules.keep.links => {
                let name = format!("{}/{}", here.name, (rules.naming)(name)?);
                match link(&path, name) {
                    Some(item) => links.push(item),
                    None => leave_out(path, Why::Link),
                }
            }
            // Never followed, so a link that loops cannot hold the walk.
            _ if meta.is_symlink() => leave_out(path, Why::Link),
            None => leave_out(path, Why::NotUnicode),
            Some(name) => entries.push((name.to_owned(), path, meta)),
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let raw: Vec<_> = entries.iter().map(|(name, ..)| name.as_str()).collect();
    let names = distinct(&raw, rules.naming)?;
    let before = found.items.len();
    found.items.extend(links);
    for ((raw, path, meta), name) in entries.into_iter().zip(names) {
        let inside = Here {
            path,
            below: here.below.join(raw),
            name: format!("{}/{name}", here.name),
        };
        walk(&inside, cache, &meta, rules, found)?;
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

/// Whether a file may be run here: any execute bit on Unix.
fn may_run(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// The link at `path` as the item `name`, if its target passes every rule a
/// receiver checks (v2 §11.4), so it lands inside the chosen folder that holds
/// it. Only the text is checked: a target may name something that is not sent.
fn link(path: &Path, name: String) -> Option<Outgoing> {
    let target = std::fs::read_link(path).ok()?;
    let target = target.to_str()?;
    crate::path::link_target(&name, target, crate::path::MAX_PATH as u64).then(|| {
        let item = Item {
            id: id_of(&name),
            kind: ItemKind::Link,
            path: Some(name),
            link: Some(target.to_owned()),
            ..Item::default()
        };
        Outgoing { item, source: None }
    })
}

fn id_of(name: &str) -> String {
    blake3::hash(name.as_bytes()).to_hex()[..16].to_owned()
}

/// When a file last changed, as an item says it.
pub(crate) fn modified_ms(meta: &std::fs::Metadata) -> Option<u64> {
    let elapsed = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    bounded_ms(elapsed.as_millis())
}

fn bounded_ms(ms: u128) -> Option<u64> {
    u64::try_from(ms).ok().filter(|ms| *ms <= MAX_INTEGER)
}

fn file(here: &Here, cache: &Arc<DirCache>, meta: &std::fs::Metadata) -> Outgoing {
    let size = meta.len();
    let item = Item {
        id: id_of(&here.name),
        kind: ItemKind::File,
        path: Some(here.name.clone()),
        size: Some(size),
        modified_ms: modified_ms(meta),
        ..Item::default()
    };
    let (cache, below) = (Arc::clone(cache), here.below.clone());
    // Through no link: what became one since is not what was chosen.
    let open = Arc::new(move || cache.read_below(&below));
    let on_disk = OnDisk {
        path: std::path::absolute(&here.path).unwrap_or_else(|_| here.path.clone()),
        open: open.clone(),
    };
    let mut source = Source::new(move || {
        let open = open.clone();
        Box::pin(async move {
            let opened = tokio::task::spawn_blocking(move || open_reader(&*open, size));
            opened.await.map_err(io::Error::other)?
        })
    });
    source.on_disk = Some(on_disk);
    Outgoing {
        item,
        source: Some(source),
    }
}

/// Opens a file and, when smaller than one chunk, reads its bytes and confirms
/// EOF in the same blocking hop so small files avoid extra thread-pool roundtrips.
fn open_reader(
    open: &(dyn Fn() -> io::Result<std::fs::File> + Send + Sync),
    size: u64,
) -> io::Result<SourceReader> {
    let mut file = open()?;
    if size < crate::send::CHUNK as u64 {
        use std::io::Read;
        let limit = size as usize + 1;
        let mut buf = Vec::with_capacity(limit);
        file.by_ref().take(limit as u64).read_to_end(&mut buf)?;
        if buf.len() < limit {
            return Ok(Box::pin(io::Cursor::new(buf)));
        }
        let rest = tokio::fs::File::from_std(file);
        return Ok(Box::pin(tokio::io::AsyncReadExt::chain(
            io::Cursor::new(buf),
            rest,
        )));
    }
    Ok(Box::pin(tokio::fs::File::from_std(file)))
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

    fn left_out(found: &Paths) -> Vec<(String, Why)> {
        let name = |l: &LeftOut| l.path.file_name().unwrap().to_string_lossy().into_owned();
        let mut all: Vec<_> = found.skipped.iter().map(|l| (name(l), l.why)).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// A folder whose link leads back into it, as Windows makes one without
    /// any right: the walk ends, and the link is not offered.
    #[cfg(windows)]
    #[test]
    fn a_folder_that_leads_back_into_itself_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("trip");
        std::fs::create_dir(&trip).unwrap();
        std::fs::write(trip.join("a"), "x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([trip.join("loop"), trip.clone()])
            .output()
            .unwrap();
        assert!(made.status.success());
        for links in [false, true] {
            let keep = Keep { links, exec: true };
            let found = crate::v2::from_paths_keeping(std::slice::from_ref(&trip), keep).unwrap();
            assert_eq!(found.items.len(), 1);
            assert!(!found.items[0].item.exec);
            assert_eq!(left_out(&found), [("loop".to_owned(), Why::Link)]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_go_as_links_only_when_chosen_and_inside() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("trip");
        std::fs::create_dir(&trip).unwrap();
        std::fs::write(trip.join("a"), "x").unwrap();
        for (name, target) in [
            ("same", "a"),
            ("back", ".."),
            ("self", "."),
            ("up", "../../x"),
            ("abs", "/etc"),
            ("chain", "back/../x"),
        ] {
            symlink(target, trip.join(name)).unwrap();
        }
        let chosen = std::slice::from_ref(&trip);
        let off = crate::v2::from_paths(chosen).unwrap();
        assert_eq!(off.items.len(), 1);
        assert!(left_out(&off).iter().all(|(_, why)| *why == Why::Link));
        assert_eq!(left_out(&off).len(), 6);
        let keep = Keep {
            links: true,
            exec: false,
        };
        let on = crate::v2::from_paths_keeping(chosen, keep).unwrap();
        let links = on.items.iter().filter(|o| o.item.kind == ItemKind::Link);
        let link = |o: &Outgoing| (o.item.path.clone().unwrap(), o.item.link.clone().unwrap());
        let mut links: Vec<_> = links.map(link).collect();
        links.sort();
        // `..` would lead out of `trip`, to what the person did not choose.
        let want = [("trip/same", "a")];
        assert_eq!(links, want.map(|(p, t)| (p.to_owned(), t.to_owned())));
        let names: Vec<_> = left_out(&on).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["abs", "back", "chain", "self", "up"]);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_sockets_and_devices_are_reported_and_never_read() {
        let dir = tempfile::tempdir().unwrap();
        let trip = dir.path().join("trip");
        std::fs::create_dir(&trip).unwrap();
        std::fs::write(trip.join("a"), "x").unwrap();
        let fifo = std::ffi::CString::new(trip.join("fifo").to_str().unwrap()).unwrap();
        // SAFETY: a C string.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let _socket = std::os::unix::net::UnixListener::bind(trip.join("socket")).unwrap();
        // Making a device needs root: a link to one is left out as a link.
        std::os::unix::fs::symlink("/dev/null", trip.join("device")).unwrap();
        let keep = Keep {
            links: true,
            exec: true,
        };
        let found = crate::v2::from_paths_keeping(std::slice::from_ref(&trip), keep).unwrap();
        assert_eq!(found.items.len(), 1);
        let want = [
            ("device", Why::Link),
            ("fifo", Why::Special),
            ("socket", Why::Special),
        ];
        assert_eq!(left_out(&found), want.map(|(n, w)| (n.to_owned(), w)));
        // Chosen by name, a device is followed and still not read.
        let chosen = crate::v2::from_paths(&[PathBuf::from("/dev/null")]);
        assert!(chosen.is_err(), "there is nothing to send");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_says_it_may_run_only_when_chosen() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run.sh");
        std::fs::write(&run, "x").unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plain = dir.path().join("plain.sh");
        std::fs::write(&plain, "x").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        let chosen = [run, plain];
        let exec = |keep| {
            let found = crate::v2::from_paths_keeping(&chosen, keep).unwrap();
            found.items.iter().map(|o| o.item.exec).collect::<Vec<_>>()
        };
        assert_eq!(exec(Keep::default()), [false, false]);
        assert_eq!(
            exec(Keep {
                exec: true,
                links: false
            }),
            [true, false]
        );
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

    #[test]
    fn dir_cache_opens_nested_trees_within_bound_and_rejects_links() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "nope").unwrap();

        // More nested folders than DIR_CACHE_CAP to exercise LRU eviction and hits.
        let folders = DIR_CACHE_CAP + 16;
        for i in 0..folders {
            let sub = root.join(format!("d{i:03}")).join("leaf");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("a.txt"), format!("a-{i}")).unwrap();
            std::fs::write(sub.join("b.txt"), format!("b-{i}")).unwrap();
        }
        let cache = DirCache::new(Arc::new(Dir::open(&root).unwrap()));
        assert_eq!(cache.len(), 0);
        for i in 0..folders {
            for name in ["a.txt", "b.txt"] {
                let rel = PathBuf::from(format!("d{i:03}")).join("leaf").join(name);
                let mut f = cache.read_below(&rel).unwrap();
                let mut text = String::new();
                f.read_to_string(&mut text).unwrap();
                let prefix = &name[..1];
                assert_eq!(text, format!("{prefix}-{i}"));
                assert!(cache.len() <= DIR_CACHE_CAP);
            }
        }
        assert_eq!(cache.len(), DIR_CACHE_CAP);

        // A folder swapped for a link before caching is rejected.
        let link_dir = root.join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &link_dir).unwrap();
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&link_dir, outside.path()])
                .output()
                .unwrap();
            assert!(made.status.success());
        }
        assert!(cache.read_below(Path::new("linked/secret")).is_err());

        // A file symlink inside an already-cached folder is also rejected.
        #[cfg(unix)]
        {
            let cached_leaf = root.join(format!("d{:03}", folders - 1)).join("leaf");
            std::os::unix::fs::symlink(outside.path().join("secret"), cached_leaf.join("escape"))
                .unwrap();
            let rel = PathBuf::from(format!("d{:03}", folders - 1))
                .join("leaf")
                .join("escape");
            assert!(cache.read_below(&rel).is_err());
        }
    }

    #[tokio::test]
    async fn small_file_reader_catches_growth_after_collection() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.txt");
        std::fs::write(&path, b"hello").unwrap();
        let items = from_paths(std::slice::from_ref(&path)).unwrap().items;
        assert_eq!(items[0].item.size, Some(5));
        let source = items[0].source.as_ref().unwrap();

        // Unchanged small file reads in full.
        let mut reader = source.open().await.unwrap();
        let mut got = Vec::new();
        reader.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"hello");

        // File grows after collection: all bytes are still surfaced so sender catches growth.
        std::fs::write(&path, b"hello world!").unwrap();
        let mut reader = source.open().await.unwrap();
        let mut grown = Vec::new();
        reader.read_to_end(&mut grown).await.unwrap();
        assert_eq!(grown, b"hello world!");
    }

    #[test]
    fn modified_ms_omits_pre_1970_and_out_of_range_times() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.txt");
        let file = std::fs::File::create(&path).unwrap();

        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(modified_ms(&file.metadata().unwrap()), Some(0));

        let pre_1970 = SystemTime::UNIX_EPOCH - Duration::from_secs(1);
        file.set_modified(pre_1970).unwrap();
        assert_eq!(modified_ms(&file.metadata().unwrap()), None);

        // A filesystem may silently clamp dates long before the wire limit.
        let last = u128::from(MAX_INTEGER);
        assert_eq!(bounded_ms(last), Some(MAX_INTEGER));
        assert_eq!(bounded_ms(last + 1), None);
        assert_eq!(bounded_ms(u128::MAX), None);
    }
}
