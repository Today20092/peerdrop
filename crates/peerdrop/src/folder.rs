//! Saves what arrives into a folder (spec §3.5, §3.6): inside it always, never
//! over a file that is there, and never past the room that is left.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;

use crate::path::local_parts;
use crate::receive::{Destination, ItemWriter};
use crate::send::SourceReader;
use crate::state::lock;
use crate::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};

/// Holds unfinished files until a retry: a folder per delivery.
const PARTIALS: &str = ".peerdrop-partial";
/// How many deliveries' unfinished files are kept, and how long (§3.6).
const KEEP: usize = 32;
const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How much room a file of unknown length takes at a time.
const STEP: u64 = 8 << 20;

/// A folder to receive into.
#[derive(Debug, Clone)]
pub struct Folder {
    root: PathBuf,
    options: FolderOptions,
}

#[derive(Debug, Clone, Default)]
pub struct FolderOptions {
    /// The most one transfer may bring, in bytes.
    pub max_bytes: Option<u64>,
    /// `None` shares the process's one budget. Tests bring their own.
    pub budget: Option<Arc<Budget>>,
}

impl Folder {
    /// Makes the folder if it isn't there, and clears old unfinished files.
    pub fn open(root: impl AsRef<Path>, options: FolderOptions) -> io::Result<Self> {
        // Rebuilt without `.` segments: Unix cannot create "inbox/.".
        let root: PathBuf = root.as_ref().components().collect();
        fs::create_dir_all(&root)?;
        // Resolved once: what is inside is judged against the real folder.
        let root = root.canonicalize()?;
        prune(&root.join(PARTIALS));
        Ok(Self { root, options })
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
        let partials = self.root.join(PARTIALS).join(&name.to_hex()[..32]);
        *lock(&LIVE).entry(partials.clone()).or_default() += 1;
        FolderDelivery(Arc::new(Delivery {
            partials,
            room: Room {
                drive: drive_of(&self.root),
                at: self.root.clone(),
                budget,
                held: Mutex::new(0),
            },
            allowance: self.options.max_bytes.map(Mutex::new),
            taken: Mutex::default(),
            saved: Mutex::default(),
            root: self.root.clone(),
        }))
    }
}

/// The partial folders of running deliveries, and how many use each: `prune`
/// leaves them alone.
static LIVE: LazyLock<Mutex<HashMap<PathBuf, usize>>> = LazyLock::new(Mutex::default);

static SHARED: LazyLock<Arc<Budget>> = LazyLock::new(Arc::default);

/// Says how much room a drive has left; `None` when the system can't.
type FreeSpace = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// The room promised to running transfers, per drive, so two that fit only
/// alone don't both start (§3.6).
pub struct Budget {
    free: FreeSpace,
    promised: Mutex<HashMap<String, u64>>,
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
}

impl Room {
    fn take(&self, bytes: u64) -> bool {
        let mut promised = lock(&self.budget.promised);
        let of_drive = promised.entry(self.drive.clone()).or_default();
        // A system that can't say is no reason to refuse: a failed write is.
        let fits = (self.budget.free)(&self.at).is_none_or(|free| {
            of_drive
                .checked_add(bytes)
                .is_some_and(|wanted| wanted <= free)
        });
        if fits {
            *of_drive = of_drive.saturating_add(bytes);
            *lock(&self.held) += bytes;
        }
        fits
    }

    /// These bytes are on the drive now, or no longer wanted.
    fn give_back(&self, bytes: u64) {
        let mut promised = lock(&self.budget.promised);
        let mut held = lock(&self.held);
        let bytes = bytes.min(*held);
        *held -= bytes;
        if let Some(of_drive) = promised.get_mut(&self.drive) {
            *of_drive -= bytes;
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
    partials: PathBuf,
    room: Room,
    /// What is left of `max_bytes` for files of unknown length.
    allowance: Option<Mutex<u64>>,
    /// Final paths this delivery used, in lower case: two items whose names
    /// differ only in case must not meet (§3.5).
    taken: Mutex<HashSet<String>>,
    saved: Mutex<HashMap<String, PathBuf>>,
}

impl FolderDelivery {
    /// Where the items this attempt saved are, by item id.
    #[must_use]
    pub fn saved(&self) -> HashMap<String, PathBuf> {
        lock(&self.0.saved).clone()
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        let mut live = lock(&LIVE);
        if let Some(users) = live.get_mut(&self.partials) {
            *users -= 1;
            if *users == 0 {
                live.remove(&self.partials);
            }
        }
    }
}

impl Delivery {
    fn partial(&self, item: &Item) -> PathBuf {
        let name = blake3::hash(item.identity().as_bytes());
        self.partials.join(&name.to_hex()[..32])
    }

    /// Makes the folders `parts` names, refusing any that is a link out.
    fn folders(&self, parts: &[String]) -> io::Result<PathBuf> {
        let partials = || io::Error::other("the folder of unfinished files");
        if parts
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case(PARTIALS))
        {
            return Err(partials());
        }
        let mut at = self.root.clone();
        for part in parts {
            let above = at.clone();
            at.push(part);
            match fs::create_dir(&at) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                Ok(()) => sync_folder(&above)?,
                Err(_) => {}
            }
            // Also true for a Windows junction.
            let found = fs::symlink_metadata(&at)?;
            if found.is_symlink() || !found.is_dir() {
                return Err(io::Error::other("not a folder of this receive"));
            }
        }
        let real = at.canonicalize()?;
        // Under another name too, such as Windows' short one.
        let kept = self.root.join(PARTIALS).canonicalize();
        if kept.is_ok_and(|kept| real.starts_with(kept)) {
            return Err(partials());
        }
        if real.starts_with(&self.root) {
            Ok(at)
        } else {
            Err(io::Error::other("outside the folder"))
        }
    }

    /// Gives a finished file its name, or "name (2)" when that is taken.
    fn publish(&self, from: &Path, item: &Item, name: &str) -> io::Result<()> {
        let mut parts = local_parts(name).map_err(io::Error::other)?;
        let name = parts.pop().ok_or_else(|| io::Error::other("no name"))?;
        let folder = self.folders(&parts)?;
        let dot = name.rfind('.').filter(|dot| *dot > 0);
        let (stem, extension) = name.split_at(dot.unwrap_or(name.len()));
        for n in 1..10_000 {
            let to = folder.join(match n {
                1 => name.clone(),
                n => format!("{stem} ({n}){extension}"),
            });
            let folded = to.to_string_lossy().to_lowercase();
            if !lock(&self.taken).insert(folded) {
                continue;
            }
            match rename_new(from, &to) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
                Ok(()) => {
                    sync_folder(&folder)?;
                    lock(&self.saved).insert(item.id.clone(), to);
                    return Ok(());
                }
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn save_text(&self, item: &Item) -> io::Result<()> {
        let temporary = self.partial(item);
        let mut file = self.open_partial(&temporary, 0)?;
        file.write_all(item.text.as_deref().unwrap_or_default().as_bytes())?;
        file.sync_all()?;
        drop(file);
        self.publish(&temporary, item, "message.txt")?;
        self.tidy();
        Ok(())
    }

    /// The unfinished file at `path`, cut to `offset` and ready to go on.
    fn open_partial(&self, path: &Path, offset: u64) -> io::Result<File> {
        let _folders = lock(&FOLDERS);
        fs::create_dir_all(&self.partials)?;
        if offset == 0 {
            // Never cut in place: after a crash between its two steps,
            // `rename_new` leaves the saved file under this name too.
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            return File::create_new(path);
        }
        let mut file = File::options().write(true).open(path)?;
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(file)
    }

    /// Removes the partial folders once they are empty.
    fn tidy(&self) {
        let _folders = lock(&FOLDERS);
        let _ = fs::remove_dir(&self.partials);
        let _ = fs::remove_dir(self.root.join(PARTIALS));
    }
}

/// Held while partial folders come and go: another file's `tidy` must not
/// take the folder a new partial was about to use.
static FOLDERS: Mutex<()> = Mutex::new(());

/// Makes a new name in `folder` last through a power cut.
fn sync_folder(folder: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// Moves `from` to `to` unless something is there.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // A hard link fails on a taken name, which a rename would replace.
    match fs::hard_link(from, to) {
        Ok(()) => {
            let _ = fs::remove_file(from);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // This filesystem has no hard links (FAT, some network drives): hold
        // the name with an empty file, then replace that.
        Err(_) => {
            File::create_new(to)?;
            fs::rename(from, to).inspect_err(|_| {
                let _ = fs::remove_file(to);
            })
        }
    }
}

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
            // Here too: a peer that runs for months opens its folder once.
            prune(&delivery.root.join(PARTIALS));
            let files = items.iter().filter(|i| i.kind == ItemKind::File);
            let (mut total, mut needed) = (0u64, 0u64);
            for item in files {
                let size = item.size.unwrap_or(0);
                let kept = fs::metadata(delivery.partial(item)).map_or(0, |m| m.len());
                total = total.checked_add(size).ok_or(DeclineReason::TooLarge)?;
                needed += size.saturating_sub(kept);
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
        let path = self.0.partial(item);
        Box::pin(async move {
            let file = tokio::fs::File::open(path).await.ok()?;
            let len = file.metadata().await.ok()?.len();
            let reader: SourceReader = Box::pin(file);
            Some((len, reader))
        })
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || {
            let path = delivery.partial(&item);
            let file = delivery.open_partial(&path, offset);
            let file = file.map_err(|e| reason(&e))?;
            let writer: Box<dyn ItemWriter> = Box::new(Writer {
                file: Arc::new(file),
                known: item.size.is_some(),
                held: Arc::default(),
                delivery: delivery.clone(),
                item,
                path,
            });
            Ok(writer)
        }))
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || {
            let made = local_parts(item.path.as_deref().unwrap_or_default())
                .map_err(io::Error::other)
                .and_then(|parts| delivery.folders(&parts));
            if let Ok(path) = &made {
                lock(&delivery.saved).insert(item.id.clone(), path.clone());
            }
            result(&item, made.map(drop))
        }))
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (delivery, item) = (self.0.clone(), item.clone());
        Box::pin(blocking(move || result(&item, delivery.save_text(&item))))
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        let delivery = self.0.clone();
        Box::pin(blocking(move || {
            let _ = fs::remove_dir_all(&delivery.partials);
            delivery.tidy();
        }))
    }
}

struct Writer {
    file: Arc<File>,
    path: PathBuf,
    item: Item,
    known: bool,
    /// Room taken for an unknown length and not yet written.
    held: Arc<AtomicU64>,
    delivery: Arc<Delivery>,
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
        held.fetch_sub(len, Ordering::Relaxed);
        Ok(())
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
            (&*file).write_all(&bytes).map_err(|e| reason(&e))?;
            delivery.room.give_back(len);
            Ok(())
        }))
    }

    fn commit(self: Box<Self>) -> BoxFuture<ItemResult> {
        Box::pin(blocking(move || {
            let finish = || {
                // A time this system cannot hold is left out.
                let ms = self.item.modified_ms.map(Duration::from_millis);
                if let Some(at) = ms.and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(ms)) {
                    let _ = self.file.set_modified(at);
                }
                // "Saved" lets the sender delete its copy: it must be on disk.
                self.file.sync_all()?;
                let name = self.item.path.as_deref().unwrap_or_default();
                self.delivery.publish(&self.path, &self.item, name)
            };
            let done = finish();
            if done.is_err() {
                let _ = fs::remove_file(&self.path);
            }
            self.delivery.tidy();
            result(&self.item, done)
        }))
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(blocking(move || drop(self)))
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(blocking(move || {
            let Self { file, path, .. } = &*self;
            let _ = file.set_len(0);
            let _ = fs::remove_file(path);
            self.delivery.tidy();
        }))
    }
}

/// Deletes unfinished files nobody came back for.
fn prune(partials: &Path) {
    let _folders = lock(&FOLDERS);
    let live = lock(&LIVE);
    let Ok(entries) = fs::read_dir(partials) else {
        return;
    };
    let mut deliveries: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| (newest_in(&e.path()), e.path()))
        .collect();
    deliveries.sort_unstable_by(|a, b| b.cmp(a));
    let now = SystemTime::now();
    for (n, (at, path)) in deliveries.into_iter().enumerate() {
        let old = now.duration_since(at).is_ok_and(|age| age > KEEP_FOR);
        if (n >= KEEP || old) && !live.contains_key(&path) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn newest_in(folder: &Path) -> SystemTime {
    let modified = |path: &Path| fs::metadata(path).and_then(|m| m.modified()).ok();
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .filter_map(|f| modified(&f.path()))
        .chain(modified(folder))
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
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
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: every bit pattern is a valid statvfs.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid C string and `stat` a writable statvfs.
    (unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0)
        .then(|| u64::from(stat.f_bavail) * u64::from(stat.f_frsize))
}

#[cfg(windows)]
fn free_space(path: &Path) -> Option<u64> {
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
fn free_space(_: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str, path: &str, size: Option<u64>) -> Item {
        Item {
            id: id.into(),
            kind: ItemKind::File,
            path: Some(path.into()),
            size,
            ..Item::default()
        }
    }

    fn folder(free: u64, max_bytes: Option<u64>) -> (tempfile::TempDir, Folder) {
        let dir = tempfile::tempdir().unwrap();
        let options = FolderOptions {
            max_bytes,
            budget: Some(Arc::new(Budget::with_free_space(move |_| Some(free)))),
        };
        let folder = Folder::open(dir.path(), options).unwrap();
        (dir, folder)
    }

    async fn save(to: &FolderDelivery, item: &Item, bytes: &[u8]) -> ItemResult {
        let mut writer = match to.open(item, 0).await {
            Ok(writer) => writer,
            Err(reason) => return ItemResult::failed(&item.id, reason),
        };
        match writer.write(Bytes::copy_from_slice(bytes)).await {
            Ok(()) => writer.commit().await,
            Err(reason) => {
                writer.discard().await;
                ItemResult::failed(&item.id, reason)
            }
        }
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
        let partial = to.0.partial(&item);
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
        let link = dir.path().join("out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        // A junction needs no rights, unlike a symlink.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&link, outside.path()])
                .output()
                .unwrap()
                .status
                .success()
        );
        let to = folder.delivery("p", "d");
        let saved = save(&to, &file("1", "out/x.txt", Some(1)), b"x").await;
        assert_eq!(saved.reason, Some(FailReason::NotSaved));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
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
            let file = File::create(delivery.join("x")).unwrap();
            if n == 0 {
                let long_ago = SystemTime::now() - KEEP_FOR - KEEP_FOR;
                file.set_modified(long_ago).unwrap();
            }
        }
        Folder::open(dir.path(), FolderOptions::default()).unwrap();
        let left = fs::read_dir(dir.path().join(PARTIALS)).unwrap().count();
        assert_eq!(left, KEEP);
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
            old.push((to.0.partial(&item), to));
        }
        for n in 0..KEEP {
            fs::create_dir(dir.path().join(PARTIALS).join(n.to_string())).unwrap();
        }
        let (abandoned, ended) = old.remove(0);
        drop(ended);
        let next = folder.delivery("p", "next");
        next.prepare(std::slice::from_ref(&item)).await.unwrap();
        assert!(old[0].0.exists(), "in use");
        assert!(!abandoned.exists());
    }
}
