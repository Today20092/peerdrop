//! Saves what arrives into a folder (spec §3.5, §3.6): inside it always, never
//! over a file that is there, and never past the room that is left.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_DELETE_PENDING, ERROR_SHARING_VIOLATION};

use crate::delivery::Intent;
use crate::dir::{Dir, Unpublished, taken};
use crate::parts::{Opened, PartReader, PartWriter, Stored, read_at, write_at, write_pairs};
use crate::path::{fit, fold, local_parts, numbered};
use crate::receive::{Destination, ItemWriter};
use crate::send::SourceReader;
use crate::state::lock;
use crate::v2::ranges::GROUP;
use crate::v2::tree::{Pair, outboard_len};
use crate::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};

/// Holds unfinished files until a retry: a folder per delivery.
pub(crate) const PARTIALS: &str = ".peerdrop-partial";
/// With [`FolderOptions::reuse`], what each peer saved here: a file for each
/// peer and path, named by their hash under the folder's key, that holds the
/// digest, length and time of that file. Only this user can read it: the
/// key lives beside the notes, as they are of no use without each other.
const REUSE: &str = ".peerdrop-reuse";
/// How long such a note is kept after it was written.
const REUSE_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The folder's own key there, which names the notes.
const REUSE_KEY: &str = "key";
/// Ends the name of a note of where the copy of its file is.
const COPY: &str = ".copy";
/// How often an offer prunes the folder.
const PRUNE_EVERY: Duration = Duration::from_secs(60);
/// How many deliveries' unfinished files are kept, and how long (§3.6).
const KEEP: usize = 32;
const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Ends the name of an unfinished file of unknown length.
const PIPE: &str = ".pipe";
/// How long one stays after its last byte. Nobody can go on
/// with it, but another process may still be writing it.
const PIPE_FOR: Duration = Duration::from_secs(60 * 60);
/// How much room a file of unknown length takes at a time.
const STEP: u64 = 8 << 20;

/// A folder to receive into.
#[derive(Debug, Clone)]
pub struct Folder {
    root: PathBuf,
    dir: Arc<Dir>,
    options: FolderOptions,
    /// When an offer last pruned it.
    pruned: Arc<Mutex<Option<Instant>>>,
    /// A receive grant counts what comes into it.
    granted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FolderOptions {
    /// The most one transfer may bring, in bytes.
    pub max_bytes: Option<u64>,
    /// `None` shares the process's one budget. Tests bring their own.
    pub budget: Option<Arc<Budget>>,
    /// A file takes the place of one that was here, in one step. Only for a
    /// person who chose it. Without it, the new file gets another name. Two
    /// files of one delivery never replace each other.
    pub replace: bool,
    /// A file that a peer sent here before, and that is still as it was, is
    /// the start of the next file that this peer sends to the same path: only
    /// what changed crosses the network (v2 §9.6). No other file here is
    /// read for it. Off unless a person turns it on.
    pub reuse: bool,
}

impl Folder {
    /// Makes the folder if it isn't there, and clears old unfinished files.
    pub fn open(root: impl AsRef<Path>, options: FolderOptions) -> io::Result<Self> {
        // Rebuilt without `.` segments: Unix cannot create "inbox/.".
        let root: PathBuf = root.as_ref().components().collect();
        fs::create_dir_all(&root)?;
        // Resolved once: what is inside is judged against the real folder.
        let root = root.canonicalize()?;
        let dir = Arc::new(Dir::open(&root)?);
        prune(&dir, &root);
        Ok(Self {
            root,
            dir,
            options,
            pruned: Arc::new(Mutex::new(Some(Instant::now()))),
            granted: false,
        })
    }

    /// A folder that is open already, and that a receive grant reaches.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    pub(crate) fn of_grant(dir: Arc<Dir>, root: PathBuf) -> Self {
        Self {
            root,
            dir,
            options: FolderOptions::default(),
            pruned: Arc::default(),
            granted: true,
        }
    }

    /// The experiments of v2 §11.4 that a folder can apply: execute bits and
    /// links on Unix, none elsewhere. Offer them in
    /// [`Host::metadata`](crate::Host::metadata) only once a person turned
    /// them on.
    #[must_use]
    pub fn metadata() -> Vec<&'static str> {
        use crate::v2::capability::{X_EXEC_MODE, X_SYMLINK};
        if cfg!(unix) {
            vec![X_EXEC_MODE, X_SYMLINK]
        } else {
            Vec::new()
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The destination of one delivery from `peer`. Attempts at the same one
    /// find each other's unfinished files; nobody else's.
    #[must_use]
    pub fn delivery(&self, peer: &str, delivery_id: &str) -> FolderDelivery {
        let name = blake3::hash(format!("{peer}\0{delivery_id}").as_bytes());
        let shared = LazyLock::force(&SHARED).clone();
        let budget = self.options.budget.clone().unwrap_or(shared);
        let key = name.to_hex()[..32].to_owned();
        let peer = self.options.reuse.then(|| peer.to_owned());
        *lock(&LIVE)
            .entry((self.root.clone(), key.clone()))
            .or_default() += 1;
        FolderDelivery(Arc::new(Delivery {
            key,
            room: Room {
                drive: drive_of(&self.root),
                at: self.root.clone(),
                budget,
                held: Mutex::new(0),
                granted: self.granted,
            },
            allowance: self.options.max_bytes.map(Mutex::new),
            taken: Mutex::default(),
            saved: Mutex::default(),
            replaced: Mutex::default(),
            unmarked: AtomicBool::new(false),
            replace: self.options.replace,
            peer,
            root: self.root.clone(),
            dir: self.dir.clone(),
            pruned: self.pruned.clone(),
            named: Mutex::default(),
            synced: Mutex::new(0),
            #[cfg(test)]
            watch: std::sync::OnceLock::new(),
            #[cfg(test)]
            on_disk_calls: AtomicU64::new(0),
        }))
    }
}

/// The running deliveries, by root and key, and how many attempts each has:
/// `prune` leaves them alone.
static LIVE: LazyLock<Mutex<HashMap<(PathBuf, String), usize>>> = LazyLock::new(Mutex::default);

static SHARED: LazyLock<Arc<Budget>> = LazyLock::new(Arc::default);

/// Says how much room a drive has left; `None` when the system can't.
type FreeSpace = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// The room promised to running transfers, per drive, so two that fit only
/// alone don't both start (§3.6).
pub struct Budget {
    free: FreeSpace,
    promised: Mutex<HashMap<String, Promised>>,
}

#[derive(Default)]
struct Promised {
    all: u64,
    /// The part of it that receive grants count themselves.
    granted: u64,
}

impl Promised {
    fn add(&mut self, bytes: u64, granted: bool) {
        self.all = self.all.saturating_add(bytes);
        if granted {
            self.granted = self.granted.saturating_add(bytes);
        }
    }
}

/// What deliveries of this process that no grant accepted may still write on
/// the drive of `path`, which is resolved as that of a [`Folder`] is. One with a
/// budget of its own is not in it.
#[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
pub(crate) fn still_to_write(path: &Path) -> u64 {
    SHARED.not_granted(path)
}

impl Default for Budget {
    fn default() -> Self {
        Self::with_free_space(free_space)
    }
}

impl Budget {
    pub fn with_free_space(free: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static) -> Self {
        Self {
            free: Box::new(free),
            promised: Mutex::default(),
        }
    }

    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    fn not_granted(&self, path: &Path) -> u64 {
        let promised = lock(&self.promised);
        let of_drive = promised.get(&drive_of(path));
        of_drive.map_or(0, |sum| sum.all.saturating_sub(sum.granted))
    }
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Budget")
    }
}

/// One delivery's share of the budget: room promised but not yet written.
struct Room {
    budget: Arc<Budget>,
    drive: String,
    at: PathBuf,
    held: Mutex<u64>,
    granted: bool,
}

impl Room {
    fn take(&self, bytes: u64) -> bool {
        let mut promised = lock(&self.budget.promised);
        let of_drive = promised.entry(self.drive.clone()).or_default();
        // A system that can't say is no reason to refuse: a failed write is.
        let fits = bytes == 0
            || (self.budget.free)(&self.at).is_none_or(|free| {
                of_drive
                    .all
                    .checked_add(bytes)
                    .is_some_and(|wanted| wanted <= free)
            });
        if fits {
            of_drive.add(bytes, self.granted);
            *lock(&self.held) += bytes;
        }
        fits
    }

    /// Holds the room of bytes that were just deleted, to write them again.
    fn take_back(&self, bytes: u64) {
        let mut promised = lock(&self.budget.promised);
        let of_drive = promised.entry(self.drive.clone()).or_default();
        of_drive.add(bytes, self.granted);
        *lock(&self.held) += bytes;
    }

    /// These bytes are on the drive now, or no longer wanted.
    fn give_back(&self, bytes: u64) {
        let mut promised = lock(&self.budget.promised);
        let mut held = lock(&self.held);
        let bytes = bytes.min(*held);
        *held -= bytes;
        if let Some(of_drive) = promised.get_mut(&self.drive) {
            of_drive.all -= bytes;
            if self.granted {
                of_drive.granted -= bytes;
            }
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.give_back(u64::MAX);
    }
}

/// See [`Folder::delivery`].
#[derive(Clone)]
pub struct FolderDelivery(Arc<Delivery>);

struct Delivery {
    root: PathBuf,
    /// Every write goes through it, name by name.
    dir: Arc<Dir>,
    /// This delivery's folder in [`PARTIALS`].
    key: String,
    room: Room,
    /// What is left of `max_bytes` for files of unknown length.
    allowance: Option<Mutex<u64>>,
    replace: bool,
    /// The sender, when what it saved here may be reused.
    peer: Option<String>,
    pruned: Arc<Mutex<Option<Instant>>>,
    /// Final paths this delivery used, folded: two items that some system
    /// takes for one must not meet (§3.5).
    taken: Mutex<HashSet<String>>,
    saved: Mutex<HashMap<String, PathBuf>>,
    /// Those of them that took the place of a file.
    replaced: Mutex<Vec<PathBuf>>,
    unmarked: AtomicBool,
    /// Files with their final name, whose name may not be on disk yet.
    named: Mutex<Named>,
    /// Up to which ticket the names are on disk. Held while they are synced,
    /// so files that finish together share one sync.
    synced: Mutex<u64>,
    /// Hears each step of a file, and can fail it.
    #[cfg(test)]
    watch: std::sync::OnceLock<Hook>,
    /// Counts `on_disk` fallback calls from `PartsOf::wrote`.
    #[cfg(test)]
    on_disk_calls: AtomicU64,
}

#[cfg(test)]
type Hook = Box<dyn Fn(&str) -> io::Result<()> + Send + Sync>;

/// Renames in the order they happened, each with a ticket.
#[derive(Default)]
struct Named {
    last: u64,
    waiting: Vec<Waiting>,
}

struct Waiting {
    ticket: u64,
    /// For the test that the steps are in order.
    #[cfg_attr(not(test), allow(dead_code))]
    id: String,
    /// Its folder, below the root, and that folder open: `None` is the root.
    #[cfg_attr(windows, allow(dead_code))]
    below: PathBuf,
    #[cfg_attr(windows, allow(dead_code))]
    folder: Option<Dir>,
    #[cfg_attr(unix, allow(dead_code))]
    file: fs::File,
}

impl FolderDelivery {
    /// The folder that it saves into.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.0.root
    }

    /// Where the items this attempt saved are, by item id. A name that was
    /// taken got a number. For the person here only: told to the sender, it
    /// would say which names exist.
    #[must_use]
    pub fn saved(&self) -> HashMap<String, PathBuf> {
        lock(&self.0.saved).clone()
    }

    /// The files that were here and are gone, as [`FolderOptions::replace`]
    /// allowed. For the person here only, like [`Self::saved`].
    #[must_use]
    pub fn replaced(&self) -> Vec<PathBuf> {
        lock(&self.0.replaced).clone()
    }

    /// Whether a saved file has no mark as a download, because this disk has
    /// no place for one, such as FAT. Windows and macOS have such a mark.
    #[must_use]
    pub fn unmarked(&self) -> bool {
        self.0.unmarked.load(Ordering::Relaxed)
    }
}

/// An unfinished file's name.
fn partial_name(item: &Item) -> String {
    let name = &blake3::hash(item.identity().as_bytes()).to_hex()[..32];
    let end = if item.size.is_some() { "" } else { PIPE };
    format!("{name}{end}")
}

/// How much of a file is on the disk. Holes are no bytes, and the rest of its
/// last block is none either.
fn on_disk(file: &fs::File) -> io::Result<u64> {
    Ok(file.metadata()?.len().min(taken(file)?))
}

/// What a note holds of a file besides its digest: a file changed since has
/// another length or time, and is not even read.
fn stamp(file: &fs::File) -> io::Result<String> {
    let meta = file.metadata()?;
    let at = meta.modified()?.duration_since(SystemTime::UNIX_EPOCH);
    let at = at.map_err(io::Error::other)?.as_nanos();
    Ok(format!("{} {at}", meta.len()))
}

/// The name of its outboard, beside it.
fn outboard_name(item: &Item) -> String {
    partial_name(item) + ".tree"
}

/// The room for the outboard of a file that may come in ranges.
fn outboard_room(item: &Item) -> u64 {
    let size = item
        .size
        .filter(|size| *size > GROUP && item.blake3.is_some());
    size.map_or(0, outboard_len)
}

/// The room for `item` when nothing of it is here.
fn full_room(item: &Item) -> u64 {
    item.size.unwrap_or(0).saturating_add(outboard_room(item))
}

/// How much of that room what an earlier attempt left has already.
fn kept(partials: &Dir, item: &Item) -> u64 {
    let here = |name: &str| partials.read(name).and_then(|file| on_disk(&file));
    let file = here(&partial_name(item)).unwrap_or(0);
    let outboard = here(&outboard_name(item)).unwrap_or(0);
    file.min(item.size.unwrap_or(0)) + outboard.min(outboard_room(item))
}

impl Drop for Delivery {
    fn drop(&mut self) {
        let mut live = lock(&LIVE);
        let this = (self.root.clone(), self.key.clone());
        if let Some(users) = live.get_mut(&this) {
            *users -= 1;
            if *users == 0 {
                live.remove(&this);
            }
        }
    }
}

impl Delivery {
    /// This delivery's unfinished files. Only while [`FOLDERS`] is held.
    fn partials(&self, make: bool) -> io::Result<Dir> {
        let enter = || {
            self.dir
                .enter_temp(PARTIALS, make)?
                .enter_temp(&self.key, make)
        };
        // Another process that saves here too may be in its `tidy`, which
        // takes the outer folder away, or on Windows holds it for a moment.
        let mut retries = 0;
        loop {
            match enter() {
                Err(e) if make || e.kind() != io::ErrorKind::NotFound => {
                    let retry = retries < 20;
                    // A Windows remover can be descheduled while it holds
                    // DELETE access, before or after it marks the folder
                    // deleted. Only these two errors get extra time.
                    #[cfg(windows)]
                    let retry = retry
                        || (retries < 100
                            && matches!(
                                e.raw_os_error().map(|code| code as u32),
                                Some(ERROR_SHARING_VIOLATION | ERROR_DELETE_PENDING)
                            ));
                    if !retry {
                        return Err(e);
                    }
                    retries += 1;
                    self.step(|| "retry folder".into())?;
                    std::thread::sleep(Duration::from_millis(1));
                }
                entered => return entered,
            }
        }
    }

    /// The names of `path` on this system, short enough for this place.
    fn names(&self, path: &str, file: bool) -> io::Result<Vec<String>> {
        let parts = local_parts(path).map_err(io::Error::other)?;
        if parts
            .first()
            .is_some_and(|part| [PARTIALS, REUSE].contains(&&*fold(part)))
        {
            return Err(io::Error::other("the folder of unfinished files"));
        }
        fit(&self.root.to_string_lossy(), parts, file)
            .ok_or_else(|| io::ErrorKind::InvalidFilename.into())
    }

    /// Enters the folders `parts` names, and makes those that are missing.
    /// Where something else has the name, also a link, the folder gets a
    /// number, as a file would: a failure would tell the sender what is here.
    fn folders(&self, parts: &[String]) -> io::Result<(Option<Dir>, PathBuf)> {
        let mut at: Option<Dir> = None;
        let mut path = PathBuf::new();
        for part in parts {
            let above = at.as_ref().unwrap_or(&self.dir);
            let mut tries = (1..=MOST_FOLDERS).map(|n| {
                let name = numbered(part, n);
                above.enter(&name, true).map(|dir| (dir, name))
            });
            let found = tries.find_map(Result::ok);
            let (dir, name) = match found {
                Some(found) => found,
                None => above.enter(part, true).map(|dir| (dir, part.clone()))?,
            };
            path.push(name);
            at = Some(dir);
        }
        Ok((at, path))
    }

    /// Gives a finished file its name, or "name (2)" when that is taken, and
    /// returns its ticket for [`Self::names_on_disk`].
    fn publish(
        &self,
        from: &Unpublished,
        item: &Item,
        path: &str,
        intent: &Intent,
    ) -> io::Result<u64> {
        let mut parts = self.names(path, true)?;
        let name = parts.pop().ok_or_else(|| io::Error::other("no name"))?;
        let (opened, below) = self.folders(&parts)?;
        let folder = opened.as_ref().unwrap_or(&self.dir);
        // A `~` can be the short name of some other file on Windows.
        let replace = self.replace && !name.contains('~');
        for n in 1..10_000 {
            let name = numbered(&name, n);
            let to = below.join(&name);
            if !lock(&self.taken).insert(fold(&to.to_string_lossy())) {
                continue;
            }
            let target = self.root.join(to);
            let replace = n == 1 && replace && !intent.saved_before(&target);
            // Only saves a write for each name that is taken: publishing tells.
            if !replace && fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            intent.publish_as(&target).map_err(io::Error::other)?;
            // Before the rename: an error after it would delete the named file.
            let file = from.file.try_clone()?;
            // Renames in ticket order, so the sync of the last covers the others.
            let mut named = lock(&self.named);
            self.step(|| format!("publish {}", item.id))?;
            // Fails where a folder has the name.
            let was_there = replace && fs::symlink_metadata(&target).is_ok();
            let replaced = replace && from.publish(folder, &name, true).is_ok();
            if replaced && was_there {
                lock(&self.replaced).push(target.clone());
            }
            if !replaced {
                match from.publish(folder, &name, false) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    done => done?,
                }
            }
            named.last += 1;
            let ticket = named.last;
            named.waiting.push(Waiting {
                ticket,
                id: item.id.clone(),
                below,
                folder: opened,
                file,
            });
            drop(named);
            lock(&self.saved).insert(item.id.clone(), target);
            if n == 1 {
                self.note_saved(path, intent, &from.file);
            }
            return Ok(ticket);
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Returns once the name with `ticket` lasts through a power cut. The
    /// first file to get here syncs every name that waits, so files that
    /// finish together share it (#35).
    fn names_on_disk(&self, ticket: u64) {
        let mut synced = lock(&self.synced);
        if *synced >= ticket {
            return;
        }
        let _ = self.step(|| "lead".into());
        let waiting = std::mem::take(&mut lock(&self.named).waiting);
        let _ = self.step(|| {
            let ids: Vec<&str> = waiting.iter().map(|w| w.id.as_str()).collect();
            format!("names {}", ids.join(" "))
        });
        // The file has its name now: an error would make the next attempt
        // save it a second time. Without the sync, only a power cut may undo it.
        #[cfg(windows)]
        match waiting.last() {
            // NTFS and ReFS write their log in order: flushing it up to the
            // last rename keeps every earlier one too. An assumption from how
            // they work; Microsoft promises it for one file only.
            Some(last) if logged(&last.file) => drop(last.file.sync_all()),
            // FAT and exFAT keep no log: each name is kept on its own.
            _ => waiting.iter().for_each(|one| drop(one.file.sync_all())),
        }
        #[cfg(unix)]
        {
            // Each folder once, through the handle it was named in. A new one
            // was synced into the one above as it was made.
            let mut folders = std::collections::BTreeMap::new();
            for one in &waiting {
                let folder = one.folder.as_ref().unwrap_or(&self.dir);
                folders.entry(&one.below).or_insert(folder);
            }
            for folder in folders.into_values() {
                let _ = folder.sync();
            }
        }
        *synced = waiting.last().map_or(ticket, |w| w.ticket);
    }

    /// Tells the test hook of a step; its error stands in for the step's own.
    #[cfg(test)]
    fn step(&self, what: impl FnOnce() -> String) -> io::Result<()> {
        self.watch.get().map_or(Ok(()), |hook| hook(&what()))
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn step(&self, _: impl FnOnce() -> String) -> io::Result<()> {
        Ok(())
    }

    /// Everything from the last byte to the final name.
    fn finish(
        &self,
        file: &Unpublished,
        item: &Item,
        path: &str,
        intent: &Intent,
    ) -> io::Result<()> {
        // First, as it changes the time. Nobody sees the file without it.
        if !file.mark()? {
            self.unmarked.store(true, Ordering::Relaxed);
        }
        #[cfg(unix)]
        if item.exec {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.file.metadata()?.permissions().mode();
            let mode = fs::Permissions::from_mode(executable(mode));
            file.file.set_permissions(mode)?;
        }
        // A time this system cannot hold is left out.
        let ms = item.modified_ms.map(Duration::from_millis);
        if let Some(at) = ms.and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(ms)) {
            let _ = file.file.set_modified(at);
        }
        // "Saved" lets the sender delete its copy: it must be on disk.
        self.step(|| format!("data {}", item.id))?;
        #[cfg(target_os = "linux")]
        if !item.exec && item.modified_ms.is_none() {
            // POSIX `fdatasync` flushes both file data and size; when neither
            // execute bits nor an explicit mtime were set, no extra inode
            // metadata needs syncing.
            file.file.sync_data()?;
        } else {
            file.file.sync_all()?;
        }
        #[cfg(not(target_os = "linux"))]
        file.file.sync_all()?;
        let ticket = self.publish(file, item, path, intent)?;
        self.names_on_disk(ticket);
        Ok(())
    }

    /// Makes the link of `item` under its name, or "name (2)" when that is
    /// taken, in folders entered through no link. Its target was checked.
    fn link(&self, item: &Item) -> io::Result<()> {
        let target = item
            .link
            .as_deref()
            .ok_or_else(|| io::Error::other("no target"))?;
        let mut parts = self.names(item.path.as_deref().unwrap_or_default(), true)?;
        let name = parts.pop().ok_or_else(|| io::Error::other("no name"))?;
        let (folder, below) = self.folders(&parts)?;
        let folder = folder.as_ref().unwrap_or(&self.dir);
        for n in 1..10_000 {
            let name = numbered(&name, n);
            let to = below.join(&name);
            if !lock(&self.taken).insert(fold(&to.to_string_lossy())) {
                continue;
            }
            match folder.link(&name, target) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                done => done?,
            }
            // Windows made no link above.
            #[cfg(unix)]
            folder.sync()?;
            lock(&self.saved).insert(item.id.clone(), self.root.join(to));
            return Ok(());
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// shortcut: a crash in here leaves the text unknown; give it an
    /// [`Intent`] if v1 texts, the only ones, still matter then.
    fn save_text(&self, item: &Item) -> io::Result<()> {
        let file = self.open_partial(item, 0)?;
        let text = item.text.as_deref().unwrap_or_default();
        let done = (&file.file)
            .write_all(text.as_bytes())
            .and_then(|()| self.finish(&file, item, "message.txt", &Intent::default()));
        if done.is_err() {
            let _ = file.remove();
        }
        drop(file);
        self.tidy();
        done
    }

    /// The unfinished file of `item`, cut to `offset` and ready to go on.
    fn open_partial(&self, item: &Item, offset: u64) -> io::Result<Unpublished> {
        let name = partial_name(item);
        let _folders = lock(&FOLDERS);
        let partials = self.partials(true)?;
        let deleted = kept(&partials, item);
        // It stops short of what is written from here on.
        let _ = partials.remove_file(&outboard_name(item));
        if offset == 0 {
            // Never cut in place: after a crash between the two steps of a
            // rename by hard link, the saved file has this name too.
            match partials.remove_file(&name) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => self.room.take_back(deleted),
            }
            return partials.write(&name, true);
        }
        let partial = partials.write(&name, false)?;
        partial.file.set_len(offset)?;
        (&partial.file).seek(SeekFrom::Start(offset))?;
        Ok(partial)
    }

    /// The folder of notes, which `make` makes and keeps private, and the name
    /// of the note of what `peer` saved at `path`.
    fn note(&self, peer: &str, path: &str, make: bool) -> io::Result<(Dir, String)> {
        let notes = self.dir.enter(REUSE, make)?;
        if make {
            // Entered first, so it is no link.
            crate::owner_only::protect(&self.root.join(REUSE))?;
        }
        let key = match notes.read(REUSE_KEY) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && make => {
                let mut key = [0; 32];
                getrandom::fill(&mut key).map_err(|e| io::Error::other(e.to_string()))?;
                let at = self.root.join(REUSE).join(REUSE_KEY);
                let mut file = crate::owner_only::create_file(&at)?;
                file.write_all(blake3::Hash::from_bytes(key).to_hex().as_bytes())?;
                key
            }
            file => {
                let mut hex = String::new();
                file?.read_to_string(&mut hex)?;
                let key = blake3::Hash::from_hex(hex.trim()).map_err(io::Error::other)?;
                *key.as_bytes()
            }
        };
        let name = blake3::keyed_hash(&key, format!("{peer}\0{path}").as_bytes());
        Ok((notes, name.to_hex()[..32].to_owned()))
    }

    /// Notes that this peer saved `base` at `path`, which is its own name.
    fn note_saved(&self, path: &str, intent: &Intent, base: &fs::File) {
        let (Some(peer), Some(digest)) = (&self.peer, intent.digest()) else {
            return;
        };
        let note = self.note(peer, path, true).and_then(|(notes, name)| {
            // A new file: a copy of the old one does not hold back the next.
            for name in [format!("{name}{COPY}"), name.clone()] {
                match notes.remove_file(&name) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
            let text = format!("{} {}", digest.to_hex(), stamp(base)?);
            let at = self.root.join(REUSE).join(&name);
            crate::owner_only::create_file(&at)?.write_all(text.as_bytes())
        });
        // Without it, the next file is sent whole.
        drop(note);
    }

    /// Whether the copy that `copy` names is still an unfinished file.
    fn copy_waits(&self, notes: &Dir, copy: &str) -> bool {
        let mut at = String::new();
        let read = notes.read(copy).and_then(|mut f| f.read_to_string(&mut at));
        let Some((key, name)) = at.split_once('/').filter(|_| read.is_ok()) else {
            return false;
        };
        let partials = self
            .dir
            .enter(PARTIALS, false)
            .and_then(|p| p.enter(key, false));
        partials.is_ok_and(|p| p.read(name).is_ok() || p.read(&format!("{name}{COPY}")).is_ok())
    }

    /// Puts the file that this peer saved at the path of `item` where the
    /// item's unfinished file goes, if it is still what the peer saved. Only
    /// a file with a note of this peer is opened, and only while its length
    /// and time are those noted: any other would tell this peer what is here
    /// (§9.6). One copy of it waits at a time, so a peer that offers it again
    /// and again, and goes no further, fills no disk.
    fn reuse(&self, item: &Item) -> io::Result<bool> {
        let (Some(peer), Some(size), Some(path)) = (&self.peer, item.size, item.path.as_deref())
        else {
            return Ok(false);
        };
        if item.kind != ItemKind::File || size == 0 {
            return Ok(false);
        }
        // Before anything is made: a path that is refused leaves nothing.
        let below: PathBuf = self.names(path, true)?.into_iter().collect();
        let (notes, note) = self.note(peer, path, false)?;
        let mut noted = String::new();
        notes.read(&note)?.read_to_string(&mut noted)?;
        let Some((want, noted)) = noted.split_once(' ') else {
            return Ok(false);
        };
        let mut base = self.dir.read_below(&below)?;
        if stamp(&base)? != noted {
            return Ok(false);
        }
        let (name, copy) = (partial_name(item), format!("{note}{COPY}"));
        let partial = {
            let _folders = lock(&FOLDERS);
            let partials = self.partials(true)?;
            // What an earlier attempt left is used as it is.
            if partials.read(&name).is_ok() || self.copy_waits(&notes, &copy) {
                return Ok(false);
            }
            match notes.remove_file(&copy) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let at = self.root.join(REUSE).join(&copy);
            let mut mark = crate::owner_only::create_file(&at)?;
            mark.write_all(format!("{}/{name}", self.key).as_bytes())?;
            // A crash while hashing must never leave unverified local bytes
            // under a name that a retry could offer as a partial file.
            partials.write(&format!("{name}{COPY}"), true)?
        };
        let copied = (|| {
            let (mut buf, mut hasher, mut at) = (vec![0; 1 << 20], blake3::Hasher::new(), 0);
            loop {
                let len = base.read(&mut buf)?;
                if len == 0 {
                    break;
                }
                hasher.update(&buf[..len]);
                let keep = (len as u64).min(size.saturating_sub(at)) as usize;
                (&partial.file).write_all(&buf[..keep])?;
                at += len as u64;
            }
            // Hashed as it was copied: a change meanwhile shows.
            if hasher.finalize().to_hex().as_str() != want {
                return Ok(false);
            }
            let _folders = lock(&FOLDERS);
            partial.publish(&self.partials(false)?, &name, false)?;
            Ok(true)
        })();
        if !matches!(copied, Ok(true)) {
            let _ = partial.remove();
        }
        copied
    }

    /// Removes the partial folders once they are empty.
    fn tidy(&self) {
        let _folders = lock(&FOLDERS);
        if let Ok(partials) = self.dir.enter(PARTIALS, false) {
            let _ = partials.remove_dir(&self.key);
            drop(partials);
            let _ = self.dir.remove_dir(PARTIALS);
        }
    }
}

/// A file's mode with execute bits where it has read bits, and never with
/// set-user-ID or set-group-ID (v2 §11.4).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn executable(mode: u32) -> u32 {
    let mode = mode & 0o666;
    mode | (mode & 0o444) >> 2
}

/// How many names are tried for a folder.
const MOST_FOLDERS: usize = 100;

/// Held while partial folders come and go, and while one is entered: another
/// file's `tidy` must not take the folder a new partial was about to use.
static FOLDERS: Mutex<()> = Mutex::new(());

/// How many files of this process may be between their first byte and their
/// name at once. Small files end faster than the disk keeps them, and those
/// that wait share its syncs, but each holds its file and its folder open: a
/// transfer of thousands went past 1024 open files, the usual limit, and lost
/// those over it. A stream whose file waits here is not read, which holds the
/// sender back.
static IN_FLIGHT: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MOST_IN_FLIGHT as usize);
const MOST_IN_FLIGHT: u32 = 128;

/// Runs file work off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn reason(error: &io::Error) -> FailReason {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => FailReason::StorageFull,
        _ => FailReason::NotSaved,
    }
}

fn result(item: &Item, done: io::Result<()>) -> ItemResult {
    match done {
        Ok(()) => ItemResult::new(&item.id, Status::Saved),
        Err(e) => ItemResult::failed(&item.id, reason(&e)),
    }
}

impl Destination for FolderDelivery {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        let (delivery, items) = (self.0.clone(), items.to_vec());
        Box::pin(blocking(move || {
            // Here too: a peer that runs for months opens its folder once. Not
            // at every offer, though: it reads every note and partial folder.
            let now = Instant::now();
            let due = {
                let mut last = lock(&delivery.pruned);
                let due = last.is_none_or(|at| now.duration_since(at) >= PRUNE_EVERY);
                if due {
                    *last = Some(now);
                }
                due
            };
            if due {
                prune(&delivery.dir, &delivery.root);
            }
            let files = items.iter().filter(|i| i.kind == ItemKind::File);
            let _folders = lock(&FOLDERS);
            let partials = delivery.partials(false).ok();
            let (mut total, mut needed) = (0u64, 0u64);
            for item in files {
                let size = item.size.unwrap_or(0);
                total = total.checked_add(size).ok_or(DeclineReason::TooLarge)?;
                let kept = partials.as_ref().map_or(0, |dir| kept(dir, item));
                needed = needed.saturating_add(full_room(item) - kept);
            }
            if let Some(allowance) = &delivery.allowance {
                let mut left = lock(allowance);
                *left = left.checked_sub(total).ok_or(DeclineReason::TooLarge)?;
            }
            let fits = delivery.room.take(needed);
            fits.then_some(()).ok_or(DeclineReason::StorageFull)
        }))
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        let (delivery, name) = (self.0.clone(), partial_name(item));
        Box::pin(blocking(move || {
            let _folders = lock(&FOLDERS);
            let file = delivery.partials(false).ok()?.read(&name).ok()?;
            let len = file.metadata().ok()?.len();
            let reader: SourceReader = Box::pin(tokio::fs::File::from_std(file));
            Some((len, reader))
        }))
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(async move {
            // Never closed, so there is always one in the end.
            let slot = IN_FLIGHT.acquire().await.ok();
            let open = move || {
                let file = delivery.open_partial(&item, offset);
                let file = file.map_err(|e| reason(&e))?;
                let writer: Box<dyn ItemWriter> = Box::new(Writer {
                    file: Arc::new(file),
                    known: item.size.is_some(),
                    held: Arc::new(full_room(&item).saturating_sub(offset).into()),
                    delivery: delivery.clone(),
                    item,
                    _slot: slot,
                });
                Ok(writer)
            };
            blocking(open).await
        })
    }

    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(async move {
            // Never closed, so there is always one in the end.
            let slot = IN_FLIGHT.acquire().await.ok();
            blocking(move || {
                let name = partial_name(&item);
                let here = |file: &Unpublished| on_disk(&file.file).unwrap_or(0);
                let old = {
                    let _folders = lock(&FOLDERS);
                    let partials = || delivery.partials(false).ok().filter(|_| keep);
                    let file = partials().and_then(|dir| dir.write(&name, false).ok());
                    let outboard = partials()
                        .filter(|_| file.is_some())
                        .and_then(|dir| dir.write(&outboard_name(&item), false).ok());
                    file.map(|file| (file, outboard))
                };
                let (file, outboard, len, disk, sequential_end) = match old {
                    Some((file, outboard)) => {
                        let len = file.file.metadata().ok()?.len();
                        let disk = here(&file);
                        (file, outboard, len, disk, None)
                    }
                    None => (delivery.open_partial(&item, 0).ok()?, None, 0, 0, Some(0)),
                };
                file.sparse(true);
                let has_outboard = outboard.is_some();
                let pairs = outboard.as_ref().map_or(0, here);
                let held = Held {
                    file: item.size.unwrap_or(0).saturating_sub(disk),
                    pairs: outboard_room(&item).saturating_sub(pairs),
                    sequential_end,
                };
                Some(Opened {
                    len,
                    outboard: has_outboard,
                    file: Arc::new(Parts(Arc::new(PartsOf {
                        file,
                        outboard: Mutex::new(outboard),
                        held: Mutex::new(held),
                        delivery,
                        item,
                        _slot: slot,
                    }))),
                })
            })
            .await
        })
    }

    fn reuse(&self, item: &Item) -> BoxFuture<bool> {
        // The default takes no trip to the blocking pool per offered file.
        if self.0.peer.is_none() || !matches!(item.size, Some(1..)) {
            return Box::pin(async { false });
        }
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || delivery.reuse(&item).unwrap_or(false)))
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || {
            let made = delivery
                .names(item.path.as_deref().unwrap_or_default(), false)
                .and_then(|parts| delivery.folders(&parts));
            if let Ok((_, below)) = &made {
                lock(&delivery.saved).insert(item.id.clone(), delivery.root.join(below));
            }
            result(&item, made.map(drop))
        }))
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || result(&item, delivery.save_text(&item))))
    }

    fn link(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || result(&item, delivery.link(&item))))
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        let delivery = self.0.clone();
        Box::pin(blocking(move || {
            {
                let _folders = lock(&FOLDERS);
                clear(&delivery.dir, &delivery.root, &delivery.key, |_| true);
            }
            delivery.tidy();
        }))
    }

    fn finish(&self, _: bool) -> BoxFuture<Result<(), FailReason>> {
        // Whoever asks what was saved may keep this for long.
        self.0.room.give_back(u64::MAX);
        Box::pin(async { Ok(()) })
    }
}

struct Writer {
    file: Arc<Unpublished>,
    item: Item,
    known: bool,
    /// The file's part of the delivery's room. One that is kept for later
    /// leaves it there, as it may go on.
    held: Arc<AtomicU64>,
    delivery: Arc<Delivery>,
    /// Given back when the file has its name, or is given up.
    _slot: Option<tokio::sync::SemaphorePermit<'static>>,
}

impl Writer {
    /// Room for `len` more bytes of a file whose length nobody knows.
    fn grow(delivery: &Delivery, held: &AtomicU64, len: u64) -> Result<(), FailReason> {
        if let Some(allowance) = &delivery.allowance {
            let mut left = lock(allowance);
            *left = left.checked_sub(len).ok_or(FailReason::TooLarge)?;
        }
        let missing = len.saturating_sub(held.load(Ordering::Relaxed));
        if missing > 0 {
            let step = missing.max(STEP);
            // Near the end of the drive, only what is needed.
            let got = [step, missing]
                .into_iter()
                .find(|n| delivery.room.take(*n))
                .ok_or(FailReason::StorageFull)?;
            held.fetch_add(got, Ordering::Relaxed);
        }
        Ok(())
    }

    /// The file needs no more room.
    fn release(&self) {
        let held = self.held.swap(0, Ordering::Relaxed);
        self.delivery.room.give_back(held);
    }
}

impl ItemWriter for Writer {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let (file, delivery) = (self.file.clone(), self.delivery.clone());
        let (known, held) = (self.known, self.held.clone());
        Box::pin(blocking(move || {
            let len = bytes.len() as u64;
            if !known {
                Self::grow(&delivery, &held, len)?;
            }
            (&file.file).write_all(&bytes).map_err(|e| reason(&e))?;
            held.fetch_sub(len, Ordering::Relaxed);
            delivery.room.give_back(len);
            Ok(())
        }))
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        Box::pin(blocking(move || {
            let Self { file, item, .. } = &*self;
            let path = item.path.as_deref().unwrap_or_default();
            let done = self.delivery.finish(file, item, path, &intent);
            if done.is_err() {
                let _ = file.remove();
            }
            self.release();
            let (result, delivery) = (result(item, done), self.delivery.clone());
            // Closed before the sender hears of it.
            drop(self);
            delivery.tidy();
            result
        }))
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(blocking(move || drop(self)))
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(blocking(move || {
            let _ = self.file.file.set_len(0);
            let _ = self.file.remove();
            self.release();
            self.delivery.tidy();
        }))
    }
}

/// An unfinished file that is written in any order, and its outboard.
struct Parts(Arc<PartsOf>);

struct PartsOf {
    file: Unpublished,
    /// Made with the first pair.
    outboard: Mutex<Option<Unpublished>>,
    held: Mutex<Held>,
    item: Item,
    delivery: Arc<Delivery>,
    /// Given back when the file has its name, or is given up.
    _slot: Option<tokio::sync::SemaphorePermit<'static>>,
}

/// Their part of the delivery's room. Without a digest there is none for pairs.
#[derive(Default)]
struct Held {
    file: u64,
    pairs: u64,
    /// End offset of contiguous sequential writes from byte 0 on a fresh file.
    /// `None` once out-of-order, overlapping, or resumed writes occur.
    sequential_end: Option<u64>,
}

impl PartsOf {
    /// Bytes were written at `at..at + len`. Contiguous sequential writes from
    /// 0 on a fresh file update `Room` in O(1) without calling `on_disk`;
    /// sparse, overlapping, or resumed writes ask the disk.
    fn wrote(&self, at: u64, len: u64) {
        {
            let mut held = lock(&self.held);
            if let Some(end) = held.sequential_end {
                if at == end {
                    let new_end = end.saturating_add(len);
                    held.sequential_end = Some(new_end);
                    let missing = self.item.size.unwrap_or(0).saturating_sub(new_end);
                    let done = held.file.saturating_sub(missing);
                    held.file -= done;
                    if done > 0 {
                        self.delivery.room.give_back(done);
                    }
                    return;
                }
                held.sequential_end = None;
            }
        }
        #[cfg(test)]
        self.delivery.on_disk_calls.fetch_add(1, Ordering::Relaxed);
        let here = on_disk(&self.file.file).unwrap_or(0);
        let missing = self.item.size.unwrap_or(0).saturating_sub(here);
        let mut held = lock(&self.held);
        let done = held.file.saturating_sub(missing);
        held.file -= done;
        self.delivery.room.give_back(done);
    }

    /// The file needs no more room.
    fn release(&self) {
        let held = std::mem::take(&mut *lock(&self.held));
        self.delivery.room.give_back(held.file + held.pairs);
    }

    fn write_pairs(&self, pairs: &[Pair]) -> io::Result<()> {
        let bytes: u64 = pairs.iter().map(|(_, pair)| pair.len() as u64).sum();
        let room = &self.delivery.room;
        // Without a digest nobody needs the outboard yet, and `prepare` did
        // not count it. The file goes first.
        let total = outboard_room(&self.item);
        let extra = total == 0;
        if pairs.is_empty() || extra && !room.take(bytes) {
            return Ok(());
        }
        let mut outboard = lock(&self.outboard);
        let mut write = || -> io::Result<()> {
            if outboard.is_none() {
                let _folders = lock(&FOLDERS);
                let partials = self.delivery.partials(true)?;
                *outboard = Some(partials.write(&outboard_name(&self.item), true)?);
            }
            if let Some(outboard) = &*outboard {
                write_pairs(&outboard.file, 0, pairs)?;
            }
            Ok(())
        };
        if let Err(error) = write() {
            if extra {
                room.give_back(bytes);
            }
            return Err(error);
        }
        if extra {
            room.give_back(bytes);
        } else if let Some(outboard) = &*outboard {
            // Ranges can repeat proof pairs. Only newly occupied space counts.
            let missing = total.saturating_sub(on_disk(&outboard.file).unwrap_or(0));
            let mut held = lock(&self.held);
            let done = held.pairs.saturating_sub(missing);
            held.pairs -= done;
            room.give_back(done);
        }
        Ok(())
    }

    fn clean(&self) {
        if let Some(outboard) = lock(&self.outboard).take() {
            let _ = outboard.remove();
        }
    }
}

impl PartReader for Parts {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<io::Result<Bytes>> {
        let this = self.0.clone();
        Box::pin(blocking(move || match from {
            Stored::File => read_at(&this.file.file, at, len),
            Stored::Outboard => match &*lock(&this.outboard) {
                Some(outboard) => read_at(&outboard.file, at, len),
                None => Ok(Bytes::new()),
            },
        }))
    }
}

impl PartWriter for Parts {
    fn write(&self, at: u64, bytes: Bytes, pairs: Vec<Pair>) -> BoxFuture<Result<(), FailReason>> {
        let this = self.0.clone();
        Box::pin(blocking(move || {
            let len = bytes.len() as u64;
            write_at(&this.file.file, at, &bytes).map_err(|e| reason(&e))?;
            this.wrote(at, len);
            this.write_pairs(&pairs).map_err(|e| reason(&e))
        }))
    }

    fn commit(self: Arc<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let this = self.0.clone();
        // Closed before the sender hears of it.
        drop(self);
        Box::pin(blocking(move || {
            let PartsOf { file, item, .. } = &*this;
            file.sparse(false);
            let path = item.path.as_deref().unwrap_or_default();
            let done = this.delivery.finish(file, item, path, &intent);
            if done.is_err() {
                let _ = file.remove();
            }
            this.clean();
            this.release();
            let (result, delivery) = (result(item, done), this.delivery.clone());
            drop(this);
            delivery.tidy();
            result
        }))
    }

    fn discard(self: Arc<Self>) -> BoxFuture<()> {
        let this = self.0.clone();
        drop(self);
        Box::pin(blocking(move || {
            let _ = this.file.file.set_len(0);
            let _ = this.file.remove();
            this.clean();
            this.release();
            let delivery = this.delivery.clone();
            drop(this);
            delivery.tidy();
        }))
    }
}

/// Deletes unfinished files nobody came back for.
fn prune(dir: &Dir, root: &Path) {
    let _folders = lock(&FOLDERS);
    let now = SystemTime::now();
    if let Ok(notes) = dir.enter(REUSE, false) {
        let names = fs::read_dir(root.join(REUSE))
            .into_iter()
            .flatten()
            .flatten();
        for note in names {
            let age = fs::metadata(note.path()).and_then(|m| m.modified()).ok();
            let old = age.and_then(|at| now.duration_since(at).ok()) > Some(REUSE_FOR);
            let name = note.file_name().into_string().ok();
            if let (true, Some(name)) = (old, name.filter(|name| name != REUSE_KEY)) {
                let _ = notes.remove_file(&name);
            }
        }
    }
    prune_partials(dir, root, now);
}

fn prune_partials(dir: &Dir, root: &Path, now: SystemTime) {
    let live = lock(&LIVE);
    // Listed by path, and only for names: `clear` goes by handle.
    let Ok(entries) = fs::read_dir(root.join(PARTIALS)) else {
        return;
    };
    // A time still to come is from before the clock was set back: older than all
    // others. File times are rounded, so a new one can seem to be ahead.
    let soon = now + Duration::from_secs(2);
    let mut deliveries: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let key = e.file_name().into_string().ok()?;
            Some((newest_in(&e.path(), soon), key))
        })
        .collect();
    deliveries.sort_unstable_by(|a, b| b.cmp(a));
    for (n, ((_, at), key)) in deliveries.into_iter().enumerate() {
        let old = now.duration_since(at).is_ok_and(|age| age > KEEP_FOR);
        let this = (root.to_owned(), key);
        if live.contains_key(&this) {
            continue;
        }
        let all = n >= KEEP || old;
        let mut files = fs::read_dir(root.join(PARTIALS).join(&this.1))
            .into_iter()
            .flatten()
            .flatten();
        // Left alone otherwise: another process may be about to use the folder.
        if all || files.any(|file| abandoned(&file.path(), now)) {
            clear(dir, root, &this.1, |file| all || abandoned(file, now));
        }
    }
}

fn abandoned(file: &Path, now: SystemTime) -> bool {
    let modified = || fs::metadata(file).and_then(|m| m.modified()).ok();
    let age = || now.duration_since(modified()?).ok();
    file.extension()
        .is_some_and(|end| end == &PIPE[1..] || end == &COPY[1..])
        && age().is_some_and(|age| age > PIPE_FOR)
}

/// Deletes those unfinished files of one delivery that `goes` says.
fn clear(dir: &Dir, root: &Path, key: &str, goes: impl Fn(&Path) -> bool) {
    let Ok(partials) = dir.enter(PARTIALS, false) else {
        return;
    };
    if let Ok(folder) = partials.enter(key, false) {
        let names = fs::read_dir(root.join(PARTIALS).join(key));
        for entry in names.into_iter().flatten().flatten() {
            if !goes(&entry.path()) {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                let _ = folder.remove_file(name);
            }
        }
    }
    let _ = partials.remove_dir(key);
}

fn newest_in(folder: &Path, soon: SystemTime) -> (bool, SystemTime) {
    let modified = |path: &Path| fs::metadata(path).and_then(|m| m.modified()).ok();
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .filter_map(|f| modified(&f.path()))
        .chain(modified(folder))
        .map(|at| (at <= soon, at))
        .max()
        .unwrap_or((false, SystemTime::UNIX_EPOCH))
}

/// Names the drive a folder is on.
#[cfg(unix)]
fn drive_of(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map_or_else(|_| String::new(), |m| m.dev().to_string())
}

#[cfg(not(unix))]
fn drive_of(path: &Path) -> String {
    let prefix = path.components().next();
    prefix.map_or_else(String::new, |p| {
        p.as_os_str().to_string_lossy().to_lowercase()
    })
}

#[cfg(unix)]
// statvfs field widths differ by target.
#[allow(clippy::useless_conversion)]
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: every bit pattern is a valid statvfs.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid C string and `stat` a writable statvfs.
    (unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0)
        .then(|| u64::from(stat.f_bavail) * u64::from(stat.f_frsize))
}

#[cfg(windows)]
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: `path` ends in NUL and `free` is a writable u64.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn free_space(_: &Path) -> Option<u64> {
    None
}

/// Whether `file` is on a volume that logs its changes in order, as NTFS and
/// ReFS do. `false` if that cannot be told.
#[cfg(windows)]
fn logged(file: &fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    let mut kind = [0u16; 64];
    let none = std::ptr::null_mut();
    // SAFETY: the handle is open, and the one buffer is as long as it says.
    let told = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            none,
            0,
            none.cast(),
            none.cast(),
            none.cast(),
            kind.as_mut_ptr(),
            kind.len() as u32,
        )
    };
    let len = kind.iter().position(|&c| c == 0).unwrap_or(kind.len());
    told != 0
        && matches!(
            String::from_utf16_lossy(&kind[..len]).as_str(),
            "NTFS" | "ReFS"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::{Key, Side};
    use crate::state::State;

    fn file(id: &str, path: &str, size: Option<u64>) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::File,
            path: Some(path.into()),
            size,
            ..Item::default()
        }
    }

    /// A grant counts its own deliveries, so here it asks for the others.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    #[tokio::test]
    async fn what_grants_accepted_is_told_from_the_rest() {
        let budget = Arc::new(Budget::with_free_space(|_| Some(1_000_000)));
        let options = FolderOptions {
            budget: Some(budget.clone()),
            ..FolderOptions::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = Folder::open(dir.path(), options).unwrap();
        let by_grant = Folder {
            granted: true,
            ..folder.clone()
        };
        let (asked, granted) = (folder.delivery("p", "a"), by_grant.delivery("p", "b"));
        granted
            .prepare(&[file("1", "b", Some(5_000))])
            .await
            .unwrap();
        assert_eq!(budget.not_granted(folder.root()), 0);
        asked.prepare(&[file("1", "a", Some(3_000))]).await.unwrap();
        let rest = budget.not_granted(folder.root());
        assert!((3_000..5_000).contains(&rest), "{rest}");
        drop(granted);
        assert_eq!(budget.not_granted(folder.root()), rest);
        drop(asked);
        assert_eq!(budget.not_granted(folder.root()), 0);
    }

    fn folder(free: u64, max_bytes: Option<u64>) -> (tempfile::TempDir, Folder) {
        let dir = tempfile::tempdir().unwrap();
        let options = FolderOptions {
            max_bytes,
            budget: Some(Arc::new(Budget::with_free_space(move |_| Some(free)))),
            ..FolderOptions::default()
        };
        let folder = Folder::open(dir.path(), options).unwrap();
        (dir, folder)
    }

    /// A folder that leads elsewhere. A junction needs no rights, unlike a
    /// symlink.
    fn lead(at: &Path, to: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([at, to])
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    async fn save(to: &FolderDelivery, item: &Item, bytes: &[u8]) -> ItemResult {
        let mut writer = match to.open(item, 0).await {
            Ok(writer) => writer,
            Err(reason) => return ItemResult::failed(&item.id, reason),
        };
        match writer.write(Bytes::copy_from_slice(bytes)).await {
            Ok(()) => writer.commit(Intent::default()).await,
            Err(reason) => {
                writer.discard().await;
                ItemResult::failed(&item.id, reason)
            }
        }
    }

    /// Logs every step of `to` that a file goes through, failing those in `fail`.
    /// `lead` waits until `wait` files have their names.
    fn watch(to: &FolderDelivery, fail: &[&str], wait: usize) -> Arc<Mutex<Vec<String>>> {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let (seen, fail) = (
            log.clone(),
            fail.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
        );
        let hook = move |step: &str| {
            if step == "lead" {
                let named = || {
                    seen.lock()
                        .unwrap()
                        .iter()
                        .filter(|s| s.starts_with("publish"))
                        .count()
                };
                let until = std::time::Instant::now() + Duration::from_secs(10);
                while named() < wait && std::time::Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Ok(());
            }
            if fail.iter().any(|f| f == step) {
                return Err(io::Error::other("injected"));
            }
            seen.lock().unwrap().push(step.to_owned());
            Ok(())
        };
        assert!(to.0.watch.set(Box::new(hook)).is_ok());
        log
    }

    /// Saves `ids` at once below `sub/`, logging each answer.
    async fn save_all(to: &FolderDelivery, ids: &[usize], log: &Arc<Mutex<Vec<String>>>) {
        let _guard = IN_FLIGHT_TEST.lock().await;
        let running = ids.iter().map(|&n| {
            let (to, log) = (to.clone(), log.clone());
            tokio::spawn(async move {
                let item = file(&n.to_string(), &format!("sub/{n}"), Some(1));
                let saved = save(&to, &item, b"x").await;
                let word = if saved.status == Status::Saved {
                    "saved"
                } else {
                    "failed"
                };
                log.lock().unwrap().push(format!("{word} {n}"));
            })
        });
        for one in running.collect::<Vec<_>>() {
            one.await.unwrap();
        }
    }

    /// Where `step` of item `n` is in `log`; a `names` step lists many items.
    fn at(log: &[String], step: &str, n: usize) -> usize {
        log.iter()
            .position(|s| {
                let mut words = s.split(' ');
                words.next() == Some(step) && words.any(|w| w == n.to_string())
            })
            .unwrap_or_else(|| panic!("no {step} {n} in {log:?}"))
    }

    /// [`FOLDERS`] holds back this process alone.
    #[tokio::test]
    async fn another_program_that_tidies_the_same_folder_costs_no_file() {
        let (root, folder) = folder(u64::MAX, None);
        let to = folder.delivery("peer", "delivery");
        let partials = root.path().join(PARTIALS);
        let done = Arc::new(AtomicBool::new(false));
        let other = std::thread::spawn({
            let done = done.clone();
            move || {
                while !done.load(Ordering::Relaxed) {
                    // Still far more often than a real one, after each file.
                    if fs::remove_dir(&partials).is_ok() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        });
        let mut lost = Vec::new();
        for n in 0..500 {
            let item = file(&n.to_string(), &format!("{n}.txt"), Some(1));
            let saved = to.open(&item, 0).await;
            match saved {
                Ok(writer) => writer.discard().await,
                Err(reason) => lost.push((n, reason)),
            }
        }
        done.store(true, Ordering::Relaxed);
        other.join().unwrap();
        assert!(lost.is_empty(), "{} of 500: {lost:?}", lost.len());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_cleanup_that_holds_the_folder_open_does_not_lose_a_file() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE,
        };

        let (root, folder) = folder(u64::MAX, None);
        let to = folder.delivery("peer", "delivery");
        let parts = root.path().join(PARTIALS);
        fs::create_dir(&parts).unwrap();
        // A second program is partway through removing the empty folder.
        let open = move |flags| {
            fs::File::options()
                .access_mode(DELETE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
                .open(&parts)
                .unwrap()
        };
        let held = open(0);
        let error = to.0.dir.enter_temp(PARTIALS, true).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));

        // Mark it deleted after the usual 20 retries, and let it go 21 later,
        // independent of the scheduler.
        let held = Mutex::new(Some(held));
        let retries = AtomicU64::new(0);
        let release = move |step: &str| {
            if step == "retry folder" {
                match retries.fetch_add(1, Ordering::Relaxed) {
                    20 => drop(open(FILE_FLAG_DELETE_ON_CLOSE)),
                    41 => drop(lock(&held).take()),
                    _ => {}
                }
            }
            Ok(())
        };
        assert!(to.0.watch.set(Box::new(release)).is_ok());
        let saved = save(&to, &file("1", "x.txt", Some(1)), b"x").await;
        assert_eq!(saved.status, Status::Saved, "{saved:?}");
        assert_eq!(fs::read(root.path().join("x.txt")).unwrap(), b"x");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn saved_comes_after_the_name_is_on_disk_and_names_sync_together() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let ids: Vec<usize> = (0..16).collect();
        let log = watch(&to, &[], ids.len());
        save_all(&to, &ids, &log).await;
        let log = log.lock().unwrap().clone();
        for &n in &ids {
            let order = ["data", "publish", "names", "saved"].map(|step| at(&log, step, n));
            assert!(order.is_sorted(), "{n}: {order:?} in {log:?}");
            assert!(dir.path().join(format!("sub/{n}")).is_file());
        }
        // The first file to lead waited for all names: one sync made them last.
        assert_eq!(
            log.iter().filter(|s| s.starts_with("names")).count(),
            1,
            "{log:?}"
        );
    }

    /// Names sync together only where the volume logs them in order.
    #[cfg(windows)]
    #[test]
    fn an_ntfs_folder_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = fs::File::create(dir.path().join("a")).unwrap();
        assert!(
            logged(&file),
            "the temporary folder of CI and of this PC is on NTFS"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failure_in_a_batch_fails_only_its_own_file() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let ids: Vec<usize> = (0..8).collect();
        // Two cannot fail before they are named; the others wait for six names.
        let log = watch(&to, &["data 3", "publish 5"], ids.len() - 2);
        save_all(&to, &ids, &log).await;
        let log = log.lock().unwrap().clone();
        for &n in &ids {
            let named = dir.path().join(format!("sub/{n}")).is_file();
            if n == 3 || n == 5 {
                at(&log, "failed", n);
                assert!(!named, "{n}");
                assert!(
                    log.iter()
                        .all(|s| !(s.starts_with("names")
                            && s.split(' ').any(|w| w == n.to_string())))
                );
            } else {
                assert!(at(&log, "names", n) < at(&log, "saved", n), "{n}: {log:?}");
                assert!(named, "{n}");
            }
        }
    }

    /// Keeps the batch tests apart from tests that fill all the slots in `IN_FLIGHT`.
    static IN_FLIGHT_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test(flavor = "multi_thread")]
    async fn only_so_many_files_are_on_their_way_at_once() {
        let _guard = IN_FLIGHT_TEST.lock().await;
        let (_dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        // As if that many files were on their way, of this test or another.
        let all = IN_FLIGHT.acquire_many(MOST_IN_FLIGHT).await.unwrap();
        let one_more = file("more", "more", Some(1));
        let wait = Duration::from_millis(200);
        let waits = tokio::time::timeout(wait, to.open(&one_more, 0)).await;
        assert!(waits.is_err(), "one more than may be open was opened");
        drop(all);
        let first = to.open(&one_more, 0).await.unwrap();
        // One that is given up makes room, as one that is saved does.
        let left = IN_FLIGHT.acquire_many(MOST_IN_FLIGHT - 1).await.unwrap();
        let other = file("other", "other", Some(1));
        let waits = tokio::time::timeout(wait, to.open(&other, 0)).await;
        assert!(waits.is_err(), "a file on its way held no place");
        first.discard().await;
        assert!(to.open(&other, 0).await.is_ok());
        drop(left);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn parts_enforces_the_in_flight_limit() {
        let _guard = IN_FLIGHT_TEST.lock().await;
        let (_dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let wait = Duration::from_millis(200);

        let all = IN_FLIGHT.acquire_many(MOST_IN_FLIGHT).await.unwrap();
        let first_item = file("p1", "p1.bin", Some(GROUP * 2));
        let blocked = tokio::time::timeout(wait, to.parts(&first_item, false)).await;
        assert!(blocked.is_err(), "parts bypassed IN_FLIGHT");
        drop(all);

        let opened = to.parts(&first_item, false).await.unwrap();
        let left = IN_FLIGHT.acquire_many(MOST_IN_FLIGHT - 1).await.unwrap();
        let second_item = file("p2", "p2.bin", Some(GROUP * 2));
        let blocked = tokio::time::timeout(wait, to.parts(&second_item, false)).await;
        assert!(blocked.is_err(), "an open PartsOf did not hold a slot");

        // Dropping an uncommitted PartsOf releases its slot too.
        drop(opened);
        let second = to.parts(&second_item, false).await.unwrap();
        let third_item = file("p3", "p3.bin", Some(GROUP * 2));
        let blocked = tokio::time::timeout(wait, to.parts(&third_item, false)).await;
        assert!(blocked.is_err(), "second PartsOf did not hold a slot");

        assert_eq!(
            second.file.commit(Intent::default()).await.status,
            Status::Saved
        );
        assert!(to.parts(&third_item, false).await.is_some());
        drop(left);
    }

    #[tokio::test]
    async fn sequential_parts_skip_on_disk_and_sparse_writes_fall_back() {
        let size = GROUP * 4;
        let (_dir, folder, free) = changing(size * 2);
        let to = folder.delivery("p", "seq");
        let item = file("1", "small.bin", Some(size));
        to.prepare(std::slice::from_ref(&item)).await.unwrap();

        let opened = to.parts(&item, false).await.unwrap();
        let chunk = Bytes::from(vec![5u8; GROUP as usize]);
        let pair: Pair = (0, [9u8; 64]);
        let pair2: Pair = (64, [8u8; 64]);

        // Sequential writes from 0 skip on_disk and write pairs directly to .tree.
        opened
            .file
            .write(0, chunk.clone(), vec![pair])
            .await
            .unwrap();
        opened
            .file
            .write(GROUP, chunk.clone(), vec![pair2])
            .await
            .unwrap();
        assert_eq!(to.0.on_disk_calls.load(Ordering::Relaxed), 0);
        let tree_path = folder
            .root()
            .join(PARTIALS)
            .join(&to.0.key)
            .join(outboard_name(&item));
        assert!(tree_path.exists(), ".tree is written directly on disk");
        // Room was updated sequentially: 2 * GROUP written, 2 * GROUP still held.
        free.store(size * 2 - GROUP * 2, Ordering::Relaxed);
        assert!(fits(&folder, size * 2 - GROUP * 4).await);
        assert!(!fits(&folder, size * 2 - GROUP * 4 + 1).await);

        opened
            .file
            .write(GROUP * 2, chunk.clone(), vec![])
            .await
            .unwrap();
        opened.file.write(GROUP * 3, chunk, vec![]).await.unwrap();
        assert_eq!(to.0.on_disk_calls.load(Ordering::Relaxed), 0);

        assert_eq!(
            opened.file.commit(Intent::default()).await.status,
            Status::Saved
        );
        assert!(!tree_path.exists());
        assert_eq!(
            fs::read(folder.root().join("small.bin")).unwrap().len(),
            size as usize
        );

        // Out-of-order writes fall back to on_disk and persist .tree across reopen.
        let sparse_item = file("2", "sparse.bin", Some(size));
        let opened = to.parts(&sparse_item, false).await.unwrap();
        let pair3: Pair = (0, [0xcd; 64]);
        opened
            .file
            .write(
                GROUP * 2,
                Bytes::from(vec![2u8; GROUP as usize]),
                vec![pair3],
            )
            .await
            .unwrap();
        assert_eq!(
            to.0.on_disk_calls.load(Ordering::Relaxed),
            1,
            "out-of-order write must fall back to on_disk"
        );
        drop(opened);

        let reopened = to.parts(&sparse_item, true).await.unwrap();
        assert!(reopened.outboard);
        let read_back = reopened.file.read(Stored::Outboard, 0, 64).await.unwrap();
        assert_eq!(&read_back[..], &[0xcd; 64]);
        reopened.file.discard().await;
    }

    #[tokio::test]
    async fn a_peer_cannot_name_the_folder_of_unfinished_files() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        for path in [".peerdrop-partial/x/doc.txt", ".PeerDrop-Partial/doc.txt"] {
            let saved = save(&to, &file("1", path, Some(1)), b"x").await;
            assert_eq!(saved.status, Status::Failed, "{path}");
        }
        let mut inside = file("2", ".peerdrop-partial/mine", None);
        inside.kind = ItemKind::Dir;
        assert_eq!(to.dir(&inside).await.status, Status::Failed);
        assert!(!dir.path().join(PARTIALS).join("mine").exists());
    }

    #[test]
    fn an_execute_bit_follows_each_read_bit() {
        let all = include_str!("../../../docs/protocol/fixtures/metadata-v2.json");
        let all: serde_json::Value = serde_json::from_str(all).unwrap();
        for case in all["exec"].as_array().unwrap() {
            let octal = |at: usize| u32::from_str_radix(case[at].as_str().unwrap(), 8).unwrap();
            assert_eq!(executable(octal(0)), octal(1), "{case}");
        }
    }

    fn link(id: &str, path: &str, target: &str) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::Link,
            path: Some(path.into()),
            link: Some(target.into()),
            ..Item::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_is_made_and_replaces_nothing() {
        let (dir, folder) = folder(1 << 20, None);
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/l"), b"mine").unwrap();
        let to = folder.delivery("p", "d");
        assert_eq!(to.link(&link("1", "a/l", "b")).await.status, Status::Saved);
        assert_eq!(std::fs::read(dir.path().join("a/l")).unwrap(), b"mine");
        let made = std::fs::read_link(dir.path().join("a/l (2)")).unwrap();
        assert_eq!(made, Path::new("b"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_is_not_made_through_a_link() {
        let (dir, folder) = folder(1 << 20, None);
        let outside = tempfile::tempdir().unwrap();
        lead(&dir.path().join("a"), outside.path());
        let to = folder.delivery("p", "d");
        assert_eq!(to.link(&link("1", "a/l", "x")).await.status, Status::Saved);
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        assert!(std::fs::read_link(dir.path().join("a (2)/l")).is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_executable_file_gets_execute_bits_only_when_allowed() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let mut run = file("1", "run.sh", Some(1));
        run.exec = true;
        assert_eq!(save(&to, &run, b"x").await.status, Status::Saved);
        assert_eq!(
            save(&to, &file("2", "plain.sh", Some(1)), b"x")
                .await
                .status,
            Status::Saved
        );
        let mode = |name: &str| {
            std::fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode()
        };
        assert_eq!(mode("run.sh") & 0o111, (mode("run.sh") & 0o444) >> 2);
        assert_ne!(mode("run.sh") & 0o100, 0);
        assert_eq!(mode("plain.sh") & 0o111, 0);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_folder_makes_no_link_where_it_cannot_hold_the_way() {
        assert!(Folder::metadata().is_empty());
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let made = to.link(&link("1", "l", "b")).await;
        assert_eq!(made.status, Status::Failed);
        assert!(std::fs::symlink_metadata(dir.path().join("l")).is_err());
    }

    #[tokio::test]
    async fn a_time_no_system_holds_is_left_out() {
        let (_dir, folder) = folder(1 << 20, None);
        let mut item = file("1", "a", Some(1));
        item.modified_ms = Some(crate::wire::MAX_INTEGER);
        let saved = save(&folder.delivery("p", "d"), &item, b"x").await;
        assert_eq!(saved.status, Status::Saved);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn many_small_files_at_once_all_arrive() {
        let (_dir, folder) = folder(1 << 30, None);
        let mut running = Vec::new();
        for n in 0..8 {
            let to = folder.delivery("p", &format!("d{}", n % 2));
            running.push(tokio::spawn(async move {
                for k in 0..150 {
                    let name = format!("{n}-{k}");
                    let saved = save(&to, &file(&name, &name, Some(1)), b"x").await;
                    assert_eq!(saved.status, Status::Saved, "{name}");
                }
            }));
        }
        for one in running {
            one.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_crash_after_the_save_leaves_the_saved_file_alone() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let item = file("1", "a", Some(3));
        assert_eq!(save(&to, &item, b"one").await.status, Status::Saved);
        // As if the partial name had not been removed yet.
        let partial = dir.path().join(PARTIALS).join(&to.0.key);
        let partial = partial.join(partial_name(&item));
        fs::create_dir_all(partial.parent().unwrap()).unwrap();
        fs::hard_link(dir.path().join("a"), &partial).unwrap();
        let mut writer = to.open(&item, 0).await.unwrap();
        writer.write(Bytes::from_static(b"t")).await.unwrap();
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"one");
    }

    #[tokio::test]
    async fn a_taken_name_never_loses_its_file() {
        let (dir, folder) = folder(1 << 20, None);
        fs::write(dir.path().join("a.txt"), "before").unwrap();
        let to = folder.delivery("p", "d");
        for (id, path) in [("1", "a.txt"), ("2", "A.TXT"), ("3", ".env"), ("4", ".env")] {
            let saved = save(&to, &file(id, path, Some(3)), b"new").await;
            assert_eq!(saved.status, Status::Saved, "{path}");
        }
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"before");
        assert_eq!(fs::read(dir.path().join("a (2).txt")).unwrap(), b"new");
        assert!(dir.path().join(".env").exists());
        assert_eq!(to.saved().len(), 4);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5, "no partials");
    }

    #[tokio::test]
    async fn a_link_inside_the_folder_leads_nowhere() {
        let (dir, folder) = folder(1 << 20, None);
        let outside = tempfile::tempdir().unwrap();
        lead(&dir.path().join("out"), outside.path());
        let to = folder.delivery("p", "d");
        let saved = save(&to, &file("1", "out/x.txt", Some(1)), b"x").await;
        // Not a failure: that would tell the sender of the link.
        assert_eq!(saved.status, Status::Saved);
        assert!(dir.path().join("out (2)/x.txt").is_file());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn the_place_of_partial_files_cannot_lead_outside() {
        let (dir, folder) = folder(1 << 20, None);
        let outside = tempfile::tempdir().unwrap();
        // Old enough to be cleared, if anything went through the link.
        for n in 0..KEEP + 3 {
            let old = outside.path().join(n.to_string());
            fs::create_dir(&old).unwrap();
            fs::write(old.join("mine"), "x").unwrap();
        }
        let partials = dir.path().join(PARTIALS);
        lead(&partials, outside.path());
        let to = folder.delivery("p", "d");
        let item = file("1", "a", Some(1));
        assert_eq!(
            save(&to, &item, b"x").await.reason,
            Some(FailReason::NotSaved)
        );
        to.discard_partials().await;
        Folder::open(dir.path(), FolderOptions::default()).unwrap();
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), KEEP + 3);
        assert!(outside.path().join("0/mine").exists());

        // One level down: the delivery's own folder.
        fs::remove_dir(&partials)
            .or_else(|_| fs::remove_file(&partials))
            .unwrap();
        fs::create_dir(&partials).unwrap();
        let victim = outside.path().join("0");
        lead(&partials.join(&to.0.key), &victim);
        assert_eq!(
            save(&to, &item, b"x").await.reason,
            Some(FailReason::NotSaved)
        );
        to.discard_partials().await;
        assert_eq!(fs::read_dir(victim).unwrap().count(), 1);
    }

    /// What `complete` says is all that a sender learns.
    #[tokio::test]
    async fn the_results_do_not_tell_what_was_here() {
        let (_empty, nothing) = folder(1 << 20, None);
        let (dir, full) = folder(1 << 20, None);
        let outside = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("file"), "before").unwrap();
        fs::write(at("file (2)"), "before").unwrap();
        fs::create_dir_all(at("folder/sub")).unwrap();
        fs::write(at("folder/sub/x"), "before").unwrap();
        lead(&at("link"), outside.path());
        let long = "n".repeat(230);
        fs::write(at(&long[..60]), "before").unwrap();
        let paths = [
            "file",
            "folder",
            "folder/sub/x",
            "file/x",
            "link/x",
            "link",
            &long,
        ];
        let mut told = Vec::new();
        for folder in [nothing, full] {
            let to = folder.delivery("p", "d");
            let mut results = Vec::new();
            for (n, path) in paths.iter().enumerate() {
                results.push(save(&to, &file(&n.to_string(), path, Some(1)), b"x").await);
            }
            let mut made = file("dir", "file/empty", None);
            made.kind = ItemKind::Dir;
            results.push(to.dir(&made).await);
            told.push(results);
        }
        assert_eq!(told[0], told[1]);
        assert!(
            told[0].iter().all(|r| r.status == Status::Saved),
            "{told:?}"
        );
        for kept in ["file", "file (2)", "folder/sub/x"] {
            assert_eq!(fs::read(at(kept)).unwrap(), b"before");
        }
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    fn fixture() -> serde_json::Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/fixtures/paths-v2.json"
        );
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn two_names_for_one_place_make_two_files() {
        let all = fixture();
        let pairs = ["same_place", "file_and_folder"].map(|key| all[key].as_array().unwrap());
        for pair in pairs.into_iter().flatten() {
            let both = [0, 1].map(|n| pair[n].as_str().unwrap());
            for order in [[0, 1], [1, 0]] {
                let (_dir, folder) = folder(1 << 20, None);
                let to = folder.delivery("p", "d");
                for n in order {
                    let item = file(&n.to_string(), both[n], Some(1));
                    let saved = save(&to, &item, &[n as u8]).await;
                    assert_eq!(saved.status, Status::Saved, "{pair}");
                }
                let saved = to.saved();
                for n in order {
                    let path = &saved[&n.to_string()];
                    assert_eq!(fs::read(path).unwrap(), [n as u8], "{pair} {path:?}");
                }
                let names = order.map(|n| fold(&saved[&n.to_string()].to_string_lossy()));
                assert_ne!(names[0], names[1], "{pair}");
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_short_name_is_not_another_way_in() {
        let (dir, folder) = folder(1 << 20, None);
        let long = dir.path().join("a long folder name");
        fs::create_dir(&long).unwrap();
        // This drive may make no short names; then there is nothing to show.
        if !dir.path().join("ALONGF~1").exists() {
            return;
        }
        let to = folder.delivery("p", "d");
        let saved = save(&to, &file("1", "ALONGF~1/x", Some(1)), b"x").await;
        assert_eq!(saved.status, Status::Saved);
        assert_eq!(fs::read_dir(long).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_path_stays_short_enough_for_other_programs() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let path = format!("{}/{}.txt", "d".repeat(100), "f".repeat(200));
        // Twice: the number on the second one must fit too.
        for id in ["1", "2"] {
            let saved = save(&to, &file(id, &path, Some(1)), b"x").await;
            assert_eq!(saved.status, Status::Saved);
            let path = to.saved()[id].to_string_lossy().into_owned();
            let seen = path.strip_prefix(r"\\?\").unwrap();
            assert!(
                seen.encode_utf16().count() <= 259 && seen.ends_with(".txt"),
                "{seen}"
            );
        }
        let deep = format!("{}/{}/f", "d".repeat(120), "e".repeat(120));
        let saved = save(&to, &file("3", &deep, Some(1)), b"x").await;
        assert_eq!(saved.reason, Some(FailReason::NotSaved));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no half path");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn a_file_is_marked_before_it_has_its_name() {
        #[cfg(windows)]
        fn marked(path: &Path) -> bool {
            fs::read_to_string(format!("{}:Zone.Identifier", path.display()))
                .unwrap()
                .contains("ZoneId=3")
        }

        #[cfg(target_os = "macos")]
        fn marked(path: &Path) -> bool {
            let mark = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(path)
                .output()
                .unwrap();
            mark.status.success() && mark.stdout.starts_with(b"0081;")
        }

        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let item = file("1", "setup.exe", Some(1));
        let partial = dir
            .path()
            .join(PARTIALS)
            .join(&to.0.key)
            .join(partial_name(&item));
        let (before, check) = std::sync::mpsc::channel();
        let hook = move |step: &str| {
            if step == "publish 1" {
                before.send(marked(&partial)).unwrap();
            }
            Ok(())
        };
        assert!(to.0.watch.set(Box::new(hook)).is_ok());

        let saved = save(&to, &item, b"x").await;
        assert_eq!(saved.status, Status::Saved);
        assert!(check.try_recv().unwrap());
        assert!(marked(&dir.path().join("setup.exe")));
        assert!(!to.unmarked());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_file_that_cannot_be_marked_never_gets_a_name() {
        let (dir, folder) = folder(1 << 20, None);
        let to = folder.delivery("p", "d");
        let item = file("2", "two.exe", Some(1));
        let writer = to.open(&item, 0).await.unwrap();
        let partial = dir
            .path()
            .join(PARTIALS)
            .join(&to.0.key)
            .join(partial_name(&item));
        let stream = format!("{}:Zone.Identifier", partial.display());
        use std::os::windows::fs::OpenOptionsExt;
        let mut held = fs::File::options();
        let held = held.write(true).create(true).truncate(false).share_mode(4);
        let held = held.open(stream).unwrap();
        assert_eq!(
            writer.commit(Intent::default()).await.reason,
            Some(FailReason::NotSaved)
        );
        drop(held);
        assert!(!dir.path().join("two.exe").exists());
    }

    #[tokio::test]
    async fn a_time_comes_back_to_the_millisecond() {
        let (dir, folder) = folder(1 << 20, None);
        for (n, ms) in [1, 1_797_080_000_123, 4_102_444_800_999]
            .into_iter()
            .enumerate()
        {
            let mut item = file("1", &n.to_string(), Some(1));
            item.modified_ms = Some(ms);
            let to = folder.delivery("p", &n.to_string());
            assert_eq!(save(&to, &item, b"x").await.status, Status::Saved);
            let path = dir.path().join(n.to_string());
            let sent = crate::from_paths(&[path]).unwrap();
            assert_eq!(sent.items[0].item.modified_ms, Some(ms));
        }
    }

    #[tokio::test]
    async fn only_a_person_can_have_a_file_replaced() {
        let (dir, folder) = folder(1 << 20, None);
        let replace = FolderOptions {
            replace: true,
            ..folder.options.clone()
        };
        let folder = Folder::open(dir.path(), replace).unwrap();
        fs::write(dir.path().join("a"), "before").unwrap();
        fs::create_dir(dir.path().join("b")).unwrap();
        let to = folder.delivery("p", "d");
        for (id, path) in [("1", "a"), ("2", "A"), ("3", "b")] {
            let saved = save(&to, &file(id, path, Some(1)), id.as_bytes()).await;
            assert_eq!(saved.status, Status::Saved, "{path}");
        }
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"1");
        assert_eq!(fs::read(dir.path().join("A (2)")).unwrap(), b"2");
        assert_eq!(fs::read(dir.path().join("b (2)")).unwrap(), b"3");
        assert_eq!(to.replaced(), [folder.root().join("a")]);
    }

    /// Also when an earlier attempt brought the first one, in a process that
    /// ended since (§6.3).
    #[tokio::test]
    async fn a_replaced_file_is_never_one_of_the_same_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let replace = FolderOptions {
            replace: true,
            ..FolderOptions::default()
        };
        let state = Arc::new(State::new(crate::state::Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        let items = [file("1", "a.txt", Some(3)), file("2", "A.TXT", Some(3))];
        for (item, bytes) in items.iter().zip([b"one", b"two"]) {
            let folder = Folder::open(dir.path(), replace.clone()).unwrap();
            let mut journal = state.journal(&key, "p", "d", &items, None).unwrap();
            let to = folder.delivery("p", "d");
            let mut writer = to.open(item, 0).await.ok().unwrap();
            writer.write(Bytes::from_static(bytes)).await.unwrap();
            let digest = blake3::hash(bytes);
            let saved = writer.commit(journal.intents.of(&item.id, digest)).await;
            journal.note_file(&saved, &digest).unwrap();
            journal.finish().unwrap();
        }
        // Where case counts, such as on Linux, the second is `A.TXT`; else `A (2).TXT`.
        let mut kept: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| fs::read(e.path()).unwrap())
            .collect();
        kept.sort();
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"one");
        assert_eq!(kept, [b"one", b"two"]);
    }

    #[tokio::test]
    async fn two_transfers_that_fit_only_alone_do_not_both_start() {
        let (_dir, folder) = folder(100, None);
        let (first, second) = (folder.delivery("p", "1"), folder.delivery("p", "2"));
        let items = [file("1", "a", Some(60))];
        assert_eq!(first.prepare(&items).await, Ok(()));
        let full = Err(DeclineReason::StorageFull);
        assert_eq!(second.prepare(&items).await, full);
        drop(first);
        assert_eq!(second.prepare(&items).await, Ok(()), "room comes back");
    }

    /// A folder on a drive with as much room as the test says at the time.
    fn changing(free: u64) -> (tempfile::TempDir, Folder, Arc<AtomicU64>) {
        let dir = tempfile::tempdir().unwrap();
        let free = Arc::new(AtomicU64::new(free));
        let left = free.clone();
        let budget = Budget::with_free_space(move |_| Some(left.load(Ordering::Relaxed)));
        let options = FolderOptions {
            budget: Some(Arc::new(budget)),
            ..FolderOptions::default()
        };
        let folder = Folder::open(dir.path(), options).unwrap();
        (dir, folder, free)
    }

    /// What an attempt at `item` leaves when it is cut off after `bytes`.
    async fn cut_off(to: &FolderDelivery, item: &Item, bytes: &[u8]) {
        let mut writer = to.open(item, 0).await.unwrap();
        writer.write(Bytes::copy_from_slice(bytes)).await.unwrap();
        writer.keep().await;
    }

    async fn fits(folder: &Folder, size: u64) -> bool {
        let other = folder.delivery("p", "other");
        other
            .prepare(&[file("1", "other", Some(size))])
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn the_holes_of_a_sparse_file_still_need_room() {
        const SIZE: u64 = 50 << 30;
        let (dir, folder, free) = changing(0);
        let to = folder.delivery("p", "d");
        let item = file("1", "a", Some(SIZE));
        let part = dir.path().join(PARTIALS).join(&to.0.key);
        fs::create_dir_all(&part).unwrap();
        let part = part.join(partial_name(&item));
        let mut sparse = fs::File::create(&part).unwrap();
        // Before it grows: without the flag, NTFS would take all 50 GB.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("fsutil")
                .args(["sparse", "setflag"])
                .arg(&part)
                .output()
                .unwrap()
                .status
                .success()
        );
        sparse.seek(SeekFrom::Start(SIZE - 16_384)).unwrap();
        sparse.write_all(&[1; 16_384]).unwrap();
        sparse.sync_all().unwrap();
        drop(sparse);
        assert_eq!(fs::metadata(&part).unwrap().len(), SIZE);
        for (left, fits) in [
            (1 << 20, Err(DeclineReason::StorageFull)),
            // APFS can give out some MiB more than the 16 KiB.
            (SIZE - (64 << 20), Err(DeclineReason::StorageFull)),
            (SIZE - 16_384, Ok(())),
        ] {
            free.store(left, Ordering::Relaxed);
            let to = folder.delivery("p", "d");
            assert_eq!(to.prepare(std::slice::from_ref(&item)).await, fits);
        }
    }

    #[tokio::test]
    async fn a_file_that_starts_again_needs_all_its_room() {
        let (_dir, folder, free) = changing(100_000);
        let item = file("1", "a", Some(100_000));
        cut_off(&folder.delivery("p", "d"), &item, &[0; 60_000]).await;
        free.store(40_000, Ordering::Relaxed);
        let to = folder.delivery("p", "d");
        assert_eq!(to.prepare(std::slice::from_ref(&item)).await, Ok(()));
        // The sender doesn't have these bytes. The old ones go.
        let mut writer = to.open(&item, 0).await.unwrap();
        free.store(100_000, Ordering::Relaxed);
        assert!(!fits(&folder, 1).await);
        writer.write(Bytes::from(vec![0; 60_000])).await.unwrap();
        free.store(40_000, Ordering::Relaxed);
        assert!(!fits(&folder, 1).await);
        writer.discard().await;
        free.store(100_000, Ordering::Relaxed);
        assert!(fits(&folder, 100_000).await, "it failed, and needs none");
    }

    #[tokio::test]
    async fn every_end_gives_the_room_back() {
        let (_dir, folder, _) = changing(100);
        let to = folder.delivery("p", "d");
        let items = ["1", "2"].map(|id| file(id, id, Some(30)));
        to.prepare(&items).await.unwrap();
        assert!(!fits(&folder, 41).await);
        cut_off(&to, &items[0], b"on").await;
        assert!(!fits(&folder, 43).await, "it may go on");
        let writer = to.open(&items[1], 0).await.unwrap();
        writer.discard().await;
        assert!(fits(&folder, 72).await);
        assert!(!fits(&folder, 73).await);
        // Someone may still look at what it saved.
        to.finish(false).await.unwrap();
        assert!(fits(&folder, 100).await);
    }

    #[tokio::test]
    async fn a_stream_of_unknown_length_keeps_no_room_it_did_not_use() {
        let (_dir, folder, _) = changing(STEP + 1);
        let to = folder.delivery("p", "d");
        let item = file("1", "pipe", None);
        to.prepare(std::slice::from_ref(&item)).await.unwrap();
        let mut writer = to.open(&item, 0).await.unwrap();
        writer.write(Bytes::from_static(b"x")).await.unwrap();
        assert!(!fits(&folder, STEP).await, "it has taken a step");
        assert_eq!(writer.commit(Intent::default()).await.status, Status::Saved);
        assert!(fits(&folder, STEP + 1).await);
    }

    #[tokio::test]
    async fn empty_files_fit_on_a_full_drive() {
        let (_dir, folder, free) = changing(10);
        let first = folder.delivery("p", "first");
        first.prepare(&[file("1", "a", Some(10))]).await.unwrap();
        // Another program took what was promised.
        free.store(0, Ordering::Relaxed);
        assert!(fits(&folder, 0).await);
        assert!(!fits(&folder, 1).await);
    }

    #[tokio::test]
    async fn a_drive_that_cannot_say_what_is_left_refuses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let options = FolderOptions {
            budget: Some(Arc::new(Budget::with_free_space(|_| None))),
            ..FolderOptions::default()
        };
        let folder = Folder::open(dir.path(), options).unwrap();
        assert!(fits(&folder, 1 << 50).await);
        let to = folder.delivery("p", "d");
        let saved = save(&to, &file("1", "pipe", None), b"x").await;
        assert_eq!(saved.status, Status::Saved);
        // Then a failed write says it.
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
            assert_eq!(reason(&kind.into()), FailReason::StorageFull);
        }
    }

    #[tokio::test]
    async fn repeated_proof_pairs_do_not_free_room_for_another_transfer() {
        let size = 4 * GROUP;
        let mut item = file("1", "a", Some(size));
        item.blake3 = Some("ab".repeat(32));
        let (_dir, folder, free) = changing(size + 3 * 64);
        let to = folder.delivery("p", "d");
        to.prepare(std::slice::from_ref(&item)).await.unwrap();
        let parts = to.parts(&item, false).await.unwrap().file;
        // Separate ranges for groups 0 and 1 carry the same two proof pairs.
        for at in [0, GROUP] {
            let data = Bytes::from(vec![1; GROUP as usize]);
            parts
                .write(at, data, vec![(0, [1; 64]), (64, [2; 64])])
                .await
                .unwrap();
        }
        free.store(2 * GROUP + 64, Ordering::Relaxed);
        assert!(
            !fits(&folder, 1).await,
            "two groups and one pair still need room"
        );
        parts.discard().await;
    }

    #[tokio::test]
    async fn the_hash_pairs_of_a_file_need_room_too() {
        // 2,560 groups have 2,559 pairs of 64 bytes.
        let (size, pairs) = (40 << 20, 163_776);
        let mut item = file("1", "a", Some(size));
        let full = Err(DeclineReason::StorageFull);
        for (digest, free, fits) in [
            (None, size, Ok(())),
            (Some("ab".repeat(32)), size + pairs - 1, full),
            (Some("ab".repeat(32)), size + pairs, Ok(())),
        ] {
            item.blake3 = digest;
            let (_dir, folder) = folder(free, None);
            let to = folder.delivery("p", "d");
            assert_eq!(to.prepare(std::slice::from_ref(&item)).await, fits);
        }
    }

    #[tokio::test]
    async fn the_holes_of_an_unfinished_file_still_need_room() {
        // APFS fills a hole of less than 16 MiB when it writes the file back,
        // and then it needs no room.
        let size = 64 << 20;
        let item = file("1", "a", Some(size));
        let (dir, whole) = folder(size, None);
        let to = whole.delivery("p", "d");
        let part = to.parts(&item, false).await.unwrap();
        let end = Bytes::from(vec![1; GROUP as usize]);
        let written = part.file.write(size - GROUP, end, Vec::new()).await;
        assert_eq!(written, Ok(()));
        drop((part, to));
        let kept = whole.delivery("p", "d");
        assert_eq!(kept.partial(&item).await.unwrap().0, size);
        drop(kept);
        for (free, fits) in [
            (size / 2, Err(DeclineReason::StorageFull)),
            (size - GROUP, Ok(())),
        ] {
            let options = FolderOptions {
                budget: Some(Arc::new(Budget::with_free_space(move |_| Some(free)))),
                ..FolderOptions::default()
            };
            let folder = Folder::open(dir.path(), options).unwrap();
            let to = folder.delivery("p", "d");
            assert_eq!(to.prepare(std::slice::from_ref(&item)).await, fits);
        }
    }

    #[tokio::test]
    async fn mending_a_file_takes_no_room_of_others() {
        let size: u64 = 1 << 20;
        let (_dir, folder, free) = changing(2 * size);
        let item = file("1", "a", Some(size));
        cut_off(
            &folder.delivery("p", "d"),
            &item,
            &vec![0; size as usize / 2],
        )
        .await;
        // Half of it is here, and wrong.
        free.store(3 * size / 2, Ordering::Relaxed);
        let to = folder.delivery("p", "d");
        let items = [item.clone(), file("2", "b", Some(size))];
        assert_eq!(to.prepare(&items).await, Ok(()));
        let parts = to.parts(&item, true).await.unwrap().file;
        let half = || Bytes::from(vec![1; size as usize / 2]);
        parts.write(0, half(), Vec::new()).await.unwrap();
        assert!(!fits(&folder, 1).await, "the same bytes again");
        parts.write(size / 2, half(), Vec::new()).await.unwrap();
        free.store(size, Ordering::Relaxed);
        assert!(!fits(&folder, 1).await, "the other file still comes");
        parts.discard().await;
        free.store(2 * size, Ordering::Relaxed);
        assert!(fits(&folder, size).await);
        assert!(!fits(&folder, size + 1).await);
    }

    #[tokio::test]
    async fn the_limit_holds_to_the_byte() {
        for (size, known, unknown) in [
            (9, Ok(()), Status::Saved),
            (10, Ok(()), Status::Saved),
            (11, Err(DeclineReason::TooLarge), Status::Failed),
        ] {
            let (_dir, folder) = folder(1 << 20, Some(10));
            let to = folder.delivery("p", "known");
            assert_eq!(to.prepare(&[file("1", "a", Some(size))]).await, known);
            let to = folder.delivery("p", "unknown");
            let item = file("1", "b", None);
            assert_eq!(to.prepare(std::slice::from_ref(&item)).await, Ok(()));
            let saved = save(&to, &item, &vec![0; size as usize]).await;
            assert_eq!(saved.status, unknown, "{size} bytes");
        }
    }

    #[tokio::test]
    async fn a_stream_of_unknown_length_stops_when_the_drive_is_full() {
        for (size, status) in [(10, Status::Saved), (11, Status::Failed)] {
            let (dir, folder) = folder(10, None);
            let to = folder.delivery("p", "d");
            let item = file("1", "pipe", None);
            to.prepare(std::slice::from_ref(&item)).await.unwrap();
            let saved = save(&to, &item, &vec![0; size]).await;
            assert_eq!(saved.status, status, "{size} bytes");
            if status == Status::Failed {
                assert_eq!(saved.reason, Some(FailReason::StorageFull));
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            }
        }
    }

    #[test]
    fn unfinished_files_do_not_pile_up() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..KEEP + 3 {
            let delivery = dir.path().join(PARTIALS).join(n.to_string());
            fs::create_dir_all(&delivery).unwrap();
            let file = fs::File::create(delivery.join("x")).unwrap();
            if n == 0 {
                let long_ago = SystemTime::now() - KEEP_FOR - KEEP_FOR;
                file.set_modified(long_ago).unwrap();
            }
        }
        Folder::open(dir.path(), FolderOptions::default()).unwrap();
        let left = fs::read_dir(dir.path().join(PARTIALS)).unwrap().count();
        assert_eq!(left, KEEP);
    }

    #[test]
    fn a_clock_set_back_does_not_take_the_newest_unfinished_file() {
        let (_dir, folder) = folder(u64::MAX, None);
        let left = folder.root.join(PARTIALS);
        let now = SystemTime::now() - Duration::from_secs(3600);
        for n in 0..=KEEP {
            let delivery = left.join(n.to_string());
            fs::create_dir_all(&delivery).unwrap();
            let file = fs::File::create(delivery.join("x")).unwrap();
            file.set_modified(now + KEEP_FOR + Duration::from_secs(n as u64))
                .unwrap();
        }
        // Only one file of the first delivery made progress after the clock changed.
        fs::File::create(left.join("0/y"))
            .unwrap()
            .set_modified(now)
            .unwrap();
        prune_partials(&folder.dir, &folder.root, now);
        assert!(left.join("0/y").exists());
        assert!(!left.join("1").exists());
        assert_eq!(fs::read_dir(left).unwrap().count(), KEEP);
    }

    #[tokio::test]
    async fn a_crash_leaves_no_part_of_a_pipe() {
        let (dir, folder) = folder(1 << 20, None);
        let items = [file("1", "known", Some(3)), file("2", "pipe", None)];
        let parts = || all_parts(&dir.path().join(PARTIALS));
        let to = folder.delivery("p", "d");
        for item in &items {
            cut_off(&to, item, b"on").await;
        }
        let long_ago = SystemTime::now() - PIPE_FOR - PIPE_FOR;
        for part in parts() {
            let file = fs::File::options().write(true).open(part).unwrap();
            file.set_modified(long_ago).unwrap();
        }
        let reopen = || Folder::open(dir.path(), FolderOptions::default()).unwrap();
        reopen();
        assert_eq!(parts().len(), 2, "it runs");
        // As a crash does, as far as another process can see.
        drop(to);
        cut_off(&folder.delivery("p", "new"), &items[1], b"on").await;
        reopen();
        assert_eq!(
            parts().len(),
            2,
            "the known one, and one that may still run"
        );
        let to = folder.delivery("p", "d");
        assert!(to.partial(&items[0]).await.is_some());
    }

    /// A folder that reuses what peer `p` sent, and `bytes` that it saved at
    /// `path` (v2 §9.6).
    async fn reusing(path: &str, bytes: &[u8]) -> (tempfile::TempDir, Folder, Item) {
        let dir = tempfile::tempdir().unwrap();
        let options = FolderOptions {
            reuse: true,
            ..FolderOptions::default()
        };
        let folder = Folder::open(dir.path(), options).unwrap();
        let item = file("1", path, Some(bytes.len() as u64));
        let to = folder.delivery("p", "d");
        let mut writer = to.open(&item, 0).await.ok().unwrap();
        writer.write(Bytes::copy_from_slice(bytes)).await.unwrap();
        let intent = intents().of(&item.id, blake3::hash(bytes));
        assert_eq!(writer.commit(intent).await.status, Status::Saved);
        (dir, folder, item)
    }

    fn intents() -> Arc<crate::delivery::Intents> {
        let state = Arc::new(State::new(crate::state::Memory::default()));
        let key = Key::new(Side::Receiver, "p", "d");
        state.journal(&key, "p", "d", &[], None).unwrap().intents
    }

    /// The unfinished files in `dir`.
    fn parts_in(dir: &Path) -> Vec<PathBuf> {
        let partials = dir.join(PARTIALS);
        if partials.exists() {
            all_parts(&partials)
        } else {
            Vec::new()
        }
    }

    /// A peer that offers the file again and again, and never goes on, gets
    /// one copy, not one for each offer.
    #[tokio::test]
    async fn a_saved_file_is_copied_once_while_its_copy_waits() {
        let (dir, folder, item) = reusing("a.bin", &[7; 100_000]).await;
        for n in 0..4 {
            let to = folder.delivery("p", &format!("again-{n}"));
            let mut again = item.clone();
            again.id = format!("{n}");
            assert_eq!(to.reuse(&again).await, n == 0, "offer {n}");
        }
        assert_eq!(parts_in(dir.path()).len(), 1);
        // Once that copy is gone, the next offer may make one.
        for part in parts_in(dir.path()) {
            fs::remove_file(part).unwrap();
        }
        assert!(folder.delivery("p", "later").reuse(&item).await);
    }

    /// Not even hashed: how long that took would tell the sender its size.
    #[tokio::test]
    async fn a_saved_file_touched_since_is_not_read() {
        let (dir, folder, item) = reusing("a.bin", &[7; 100_000]).await;
        let saved = dir.path().join("a.bin");
        let saved = fs::File::options().write(true).open(saved).unwrap();
        saved
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        drop(saved);
        assert!(!folder.delivery("p", "next").reuse(&item).await);
        assert!(parts_in(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn reuse_checks_the_content_even_when_size_and_time_match() {
        let (dir, folder, item) = reusing("a.bin", &[7; 100_000]).await;
        let saved = dir.path().join("a.bin");
        let time = saved.metadata().unwrap().modified().unwrap();
        fs::write(&saved, [9; 100_000]).unwrap();
        fs::File::options()
            .write(true)
            .open(&saved)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let next = folder.delivery("p", "next");
        assert!(!next.reuse(&item).await);
        assert!(next.partial(&item).await.is_none());
        assert!(parts_in(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn an_interrupted_copy_is_never_a_resumable_prefix() {
        let (_dir, folder, item) = reusing("a.bin", b"original").await;
        let next = folder.delivery("p", "next");
        let name = format!("{}{COPY}", partial_name(&item));
        {
            let _folders = lock(&FOLDERS);
            let mut draft = next.0.partials(true).unwrap().write(&name, true).unwrap();
            draft.file.write_all(b"edited").unwrap();
        }
        assert!(next.partial(&item).await.is_none());
        assert!(!next.reuse(&item).await);
        assert!(next.partial(&item).await.is_none());
    }

    #[tokio::test]
    async fn an_offer_much_smaller_than_the_saved_file_copies_its_size() {
        let (dir, folder, item) = reusing("a.bin", &[7; 100_000]).await;
        let mut small = item.clone();
        small.size = Some(10);
        assert!(folder.delivery("p", "next").reuse(&small).await);
        let parts = parts_in(dir.path());
        assert_eq!(fs::read(&parts[0]).unwrap(), [7; 10]);
    }

    #[tokio::test]
    async fn the_notes_tell_nobody_else_what_was_saved() {
        let notes = |dir: &Path| -> Vec<String> {
            let notes = dir.join(REUSE);
            assert!(crate::owner_only::is_private(&notes).unwrap());
            let all = fs::read_dir(&notes).unwrap().flatten();
            let all = all.inspect(|note| {
                assert!(crate::owner_only::is_private(&note.path()).unwrap());
            });
            all.map(|note| note.file_name().into_string().unwrap())
                .collect()
        };
        let (one, ..) = reusing("a.bin", b"plans").await;
        let (two, ..) = reusing("a.bin", b"plans").await;
        let (one, two) = (notes(one.path()), notes(two.path()));
        // Named with a key of each folder: from the peer and path alone,
        // nobody finds which note is whose.
        let plain = blake3::hash(b"p\0a.bin").to_hex()[..32].to_owned();
        assert!(!one.contains(&plain), "{one:?}");
        assert!(
            one.iter()
                .all(|name| !two.contains(name) || name == REUSE_KEY)
        );
    }

    /// Also when there is a note for it: a partial file is never made.
    #[tokio::test]
    async fn a_path_among_the_notes_is_neither_saved_nor_reused() {
        let (dir, folder, _) = reusing("a.bin", b"x").await;
        let to = folder.delivery("p", "next");
        let inside = file("2", ".peerdrop-reuse/a.bin", Some(1));
        assert_eq!(save(&to, &inside, b"x").await.status, Status::Failed);
        let base = fs::File::open(dir.path().join("a.bin")).unwrap();
        let path = inside.path.as_deref().unwrap();
        to.0.note_saved(path, &intents().of("2", blake3::hash(b"x")), &base);
        assert!(!to.reuse(&inside).await);
        assert!(parts_in(dir.path()).is_empty());
    }

    /// A peer that runs for months prunes on its offers, but not each time.
    #[tokio::test]
    async fn offers_close_together_prune_once() {
        let (dir, folder) = folder(1 << 20, None);
        let item = file("1", "a", Some(3));
        let offer = |name: &str| folder.delivery("p", name);
        // Opening already pruned. The first offer must not repeat that work.
        let old = dir.path().join(PARTIALS).join("old");
        fs::create_dir_all(&old).unwrap();
        // A pipe that nobody wrote for long: a prune would delete it.
        let pipe = old.join("x.pipe");
        let part = fs::File::create(&pipe).unwrap();
        part.set_modified(SystemTime::now() - PIPE_FOR - PIPE_FOR)
            .unwrap();
        drop(part);
        offer("two")
            .prepare(std::slice::from_ref(&item))
            .await
            .unwrap();
        assert!(pipe.exists());
    }

    /// Every unfinished file in the folders of `partials`.
    fn all_parts(partials: &Path) -> Vec<PathBuf> {
        let deliveries = fs::read_dir(partials).unwrap().flatten();
        let files = deliveries.flat_map(|d| fs::read_dir(d.path()).unwrap().flatten());
        files.map(|f| f.path()).collect()
    }

    #[tokio::test]
    async fn an_open_folder_drops_old_parts_but_not_one_in_use() {
        let (dir, folder) = folder(1 << 20, None);
        let item = file("1", "a", Some(3));
        let mut old = Vec::new();
        for name in ["abandoned", "running"] {
            let to = folder.delivery("p", name);
            let mut writer = to.open(&item, 0).await.unwrap();
            writer.write(Bytes::from_static(b"on")).await.unwrap();
            writer.keep().await;
            let part = dir.path().join(PARTIALS).join(&to.0.key);
            old.push((part.join(partial_name(&item)), to));
        }
        // Windows can give the same time to all that is made in some 16 ms.
        tokio::time::sleep(Duration::from_millis(100)).await;
        for n in 0..KEEP {
            fs::create_dir(dir.path().join(PARTIALS).join(n.to_string())).unwrap();
        }
        let (abandoned, ended) = old.remove(0);
        drop(ended);
        // Exercise the next scheduled prune without waiting a minute.
        *lock(&folder.pruned) = None;
        let next = folder.delivery("p", "next");
        next.prepare(std::slice::from_ref(&item)).await.unwrap();
        assert!(old[0].0.exists(), "in use");
        assert!(!abandoned.exists());
    }
}
