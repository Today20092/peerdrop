//! Digests and outboards of the files that this device sends, kept in a folder
//! so that a file is read once for them (§7.4). They cost 64 bytes for each
//! 16 KiB, 0.4% of the files, so the folder has a limit.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use tokio::time::Instant;

use super::ranges::GROUP;
use super::tree::{Builder, outboard_len};
use crate::folder::free_space;
use crate::parts::{PartReader, Stored, read_at, write_at, write_pairs};
use crate::send::{OnDisk, Outgoing};
use crate::state::lock;
use crate::token::new_id;

/// The digest comes first in each file, and the pairs behind it.
const HEAD: u64 = 32;
const WRITER: &str = ".writer";

/// A cache of outboards.
#[derive(Clone)]
pub struct Outboards(Arc<Cache>);

struct Cache {
    dir: PathBuf,
    max_bytes: u64,
    free: Box<Free>,
    /// One is made at a time, so that they fit together, and that ranges of
    /// one file do not each make it.
    making: Mutex<Ledger>,
}

/// What this handle knows of the folder, so that it does not count the whole
/// folder for each outboard.
#[derive(Default)]
struct Ledger {
    /// The bytes in the folder at the last count, and what was made since.
    /// `None` before the first count.
    used: Option<u64>,
    /// A fresh identity for this handle, never reused after a restart.
    writer: String,
    /// How often the folder was counted.
    counts: usize,
}

type Free = dyn Fn(&Path) -> Option<u64> + Send + Sync;

/// Set when the wait for a blocking job is dropped: then the job stops at its
/// next step, and makes nothing.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

fn abandoned(gone: &AtomicBool) -> io::Result<()> {
    if gone.load(Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

impl Outboards {
    /// Keeps them in `dir`, and drops those that were used longest ago before
    /// they take more than `max_bytes`, or more than the disk has left.
    pub fn open(dir: impl Into<PathBuf>, max_bytes: u64) -> io::Result<Self> {
        Self::with_free_space(dir, max_bytes, free_space)
    }

    /// `free` says how much room is left at a place, if it can.
    pub fn with_free_space(
        dir: impl Into<PathBuf>,
        max_bytes: u64,
        free: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let dir = dir.into();
        // They tell which files were sent (v2 §8.2).
        crate::owner_only::create_dir(&dir)?;
        Ok(Self(Arc::new(Cache {
            dir,
            max_bytes,
            free: Box::new(free),
            making: Mutex::new(Ledger {
                writer: new_id(),
                ..Ledger::default()
            }),
        })))
    }

    /// Lets the receiver fetch single ranges of a file from
    /// [`from_paths`](super::from_paths): gives it its `blake3`. Reads it from
    /// start to end, unless its outboard is here.
    ///
    /// Worth it for another attempt at a file that was sent to its end before:
    /// then only what is missing or damaged goes out again. Returns whether it
    /// was done. Not for anything else than a file, for one of up to 16 KiB,
    /// or without room for the outboard: those go as a whole. Dropped before
    /// it ends, it stops reading at the next block and leaves the offer unchanged.
    pub async fn digest(&self, outgoing: &mut Outgoing) -> io::Result<bool> {
        let size = outgoing.item.size.filter(|size| *size > GROUP);
        let source = outgoing.source.take();
        let on_disk = source.as_ref().and_then(|source| source.on_disk.clone());
        outgoing.source = source;
        let (Some(size), Some(on_disk)) = (size, on_disk) else {
            return Ok(false);
        };
        let Some(opened) = self.parts(&on_disk, size).await? else {
            return Ok(false);
        };
        outgoing.item.blake3 = Some(opened.root.to_hex().to_string());
        drop(opened);
        let cache = self.clone();
        let source = outgoing.source.take();
        outgoing.source = source.map(|source| {
            source.with_parts(move || {
                let (cache, on_disk) = (cache.clone(), on_disk.clone());
                Box::pin(async move {
                    // Made again if it was dropped meanwhile.
                    let parts = cache.parts(&on_disk, size).await?;
                    let parts = parts.ok_or(io::ErrorKind::StorageFull)?;
                    let parts: Arc<dyn PartReader> = Arc::new(parts);
                    Ok(parts)
                })
            })
        });
        Ok(true)
    }

    /// [`digest`](Self::digest) for each of `items` in turn, until `until`
    /// or until `stop` says so, which it asks between files and while one is
    /// read. What is left goes as a whole. Returns how many it did.
    pub async fn digest_until(
        &self,
        items: &mut [Outgoing],
        until: Instant,
        stop: impl Fn() -> bool,
    ) -> usize {
        let stopped = async || {
            while !stop() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let mut done = 0;
        for item in items {
            // A digest that is begun starts reading at once, even past its time.
            if stop() || Instant::now() >= until {
                break;
            }
            tokio::select! {
                digest = tokio::time::timeout_at(until, self.digest(item)) => match digest {
                    Ok(Ok(true)) => done += 1,
                    Ok(_) => {}
                    Err(_) => break,
                },
                () = stopped() => break,
            }
        }
        done
    }

    async fn parts(&self, on_disk: &OnDisk, size: u64) -> io::Result<Option<Parts>> {
        let (cache, on_disk) = (self.0.clone(), on_disk.clone());
        let gone = Gone(Arc::default());
        let flag = gone.0.clone();
        let open = move || cache.parts(&on_disk, size, &flag);
        let opened = tokio::task::spawn_blocking(open);
        opened.await.map_err(io::Error::other)?
    }
}

impl Cache {
    /// `None` without room for the outboard.
    fn parts(&self, on_disk: &OnDisk, size: u64, gone: &AtomicBool) -> io::Result<Option<Parts>> {
        abandoned(gone)?;
        let file = (on_disk.open)()?;
        let meta = file.metadata()?;
        if meta.len() != size {
            return Err(io::Error::other("the file changed"));
        }
        let modified = meta.modified().ok();
        let modified = modified.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        // An edit that keeps both is noticed when the file is read for a range.
        let key = format!("{:?}\0{size}\0{modified:?}", on_disk.path);
        let path = self.dir.join(&blake3::hash(key.as_bytes()).to_hex()[..32]);
        let mut ledger = lock(&self.making);
        let outboard = match File::options().read(true).write(true).open(&path) {
            Ok(outboard) => outboard,
            Err(_) => match self.make(&mut ledger, &file, size, &path, gone)? {
                Some(outboard) => outboard,
                None => return Ok(None),
            },
        };
        drop(ledger);
        // The one used longest ago goes first.
        let _ = outboard.set_modified(SystemTime::now());
        let root = read_at(&outboard, 0, HEAD as usize)?;
        let root = blake3::Hash::from_slice(&root).map_err(io::Error::other)?;
        let files = Arc::new((file, outboard));
        Ok(Some(Parts { root, files, path }))
    }

    fn make(
        &self,
        ledger: &mut Ledger,
        mut file: &File,
        size: u64,
        path: &Path,
        gone: &AtomicBool,
    ) -> io::Result<Option<File>> {
        abandoned(gone)?;
        let len = HEAD + outboard_len(size);
        // Hold the lock through publication. A different writer invalidates
        // our count, including when it died leaving a partial draft.
        let writer = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(WRITER))?;
        loop {
            abandoned(gone)?;
            match writer.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
        }
        abandoned(gone)?;
        let id = ledger.writer.as_bytes();
        if writer.metadata()?.len() != id.len() as u64 || read_at(&writer, 0, id.len())? != id {
            ledger.used = None;
            write_at(&writer, 0, id)?;
        }
        // A concurrent writer may have just finished this very file.
        if let Ok(existing) = File::options().read(true).write(true).open(path) {
            return Ok(Some(existing));
        }
        if !self.make_room(ledger, len)? {
            return Ok(None);
        }
        // Under another name until it is whole.
        let draft = path.with_extension(new_id());
        let made = (|| {
            let outboard = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&draft)?;
            let mut tree = Builder::new(size);
            let mut buf = vec![0; 256 * 1024];
            let mut pairs = Vec::new();
            let grew = |_| io::Error::other("the file changed");
            loop {
                abandoned(gone)?;
                let len = file.read(&mut buf)?;
                if len == 0 {
                    break;
                }
                tree.push(&buf[..len], &mut pairs).map_err(grew)?;
                write_pairs(&outboard, HEAD, &pairs)?;
                pairs.clear();
            }
            let root = tree.finish();
            let root = root.ok_or_else(|| io::Error::other("the file changed"))?;
            write_at(&outboard, 0, root.as_bytes())?;
            Ok(outboard)
        })();
        let made = made.and_then(|outboard| {
            abandoned(gone)?;
            fs::rename(&draft, path).map(|()| outboard)
        });
        if made.is_err() {
            if fs::remove_file(&draft).is_err() {
                ledger.used = None;
            }
            return made.map(Some);
        }
        // Only what was made counts.
        ledger.used = ledger.used.map(|used| used.saturating_add(len));
        made.map(Some)
    }

    /// Makes room for `len` more bytes. Counts the folder only the first time,
    /// when another handle wrote to it, or when it has to
    /// drop some: then it drops those used longest ago until another
    /// sixteenth fits. Whoever reads one keeps it until that range is sent.
    fn make_room(&self, ledger: &mut Ledger, len: u64) -> io::Result<bool> {
        // Dropping others would not help.
        if len > self.max_bytes {
            return Ok(false);
        }
        let slack = self.max_bytes / 16;
        let fits = |total: u64, free: Option<u64>| {
            total.saturating_add(len) <= self.max_bytes && free.is_none_or(|free| len <= free)
        };
        if let Some(used) = ledger.used
            && fits(used, (self.free)(&self.dir))
        {
            return Ok(true);
        }
        ledger.counts += 1;
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.file_name() == WRITER {
                continue;
            }
            let meta = match entry.metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            all.push((meta.modified().ok(), entry.path(), meta.len()));
        }
        let mut total: u64 = all.iter().map(|(_, _, len)| len).sum();
        if fits(total, (self.free)(&self.dir)) {
            ledger.used = Some(total);
            return Ok(true);
        }
        all.sort_unstable();
        let mut oldest = all.into_iter();
        let room = loop {
            let fit = fits(total, (self.free)(&self.dir));
            // Having dropped some, it drops a little more, so that the next
            // ones need no count.
            let low = total.saturating_add(len) <= self.max_bytes - slack;
            if fit && low {
                break true;
            }
            let Some((_, path, len)) = oldest.next() else {
                break fit;
            };
            match fs::remove_file(path) {
                // Gone either way.
                Err(e) if e.kind() != io::ErrorKind::NotFound => {}
                _ => total -= len,
            }
        };
        ledger.used = Some(total);
        Ok(room)
    }
}

/// A file, and its outboard from the cache.
struct Parts {
    root: blake3::Hash,
    files: Arc<(File, File)>,
    path: PathBuf,
}

impl PartReader for Parts {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<io::Result<Bytes>> {
        let files = self.files.clone();
        let read = move || match from {
            Stored::File => read_at(&files.0, at, len),
            Stored::Outboard => read_at(&files.1, HEAD + at, len),
        };
        Box::pin(async {
            let read = tokio::task::spawn_blocking(read);
            read.await.map_err(io::Error::other)?
        })
    }

    fn differs(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    use super::*;
    use crate::v2::from_paths;

    /// Files of `len` bytes in `dir`, named by number.
    fn write(dir: &Path, count: usize, len: usize) -> Vec<PathBuf> {
        let write = |n: usize| {
            let path = dir.join(format!("{n}"));
            let mut bytes = vec![0; len];
            bytes[..8].copy_from_slice(&(n as u64).to_le_bytes());
            fs::write(&path, bytes).unwrap();
            path
        };
        (0..count).map(write).collect()
    }

    fn files(dir: &Path, count: usize, len: usize) -> Vec<Outgoing> {
        from_paths(&write(dir, count, len)).unwrap().items
    }

    fn open_of(item: &mut Outgoing) -> &mut Arc<dyn Fn() -> io::Result<File> + Send + Sync> {
        let source = item.source.as_mut().unwrap();
        &mut source.on_disk.as_mut().unwrap().open
    }

    fn kept(dir: &Path) -> u64 {
        let all = fs::read_dir(dir).unwrap().flatten();
        all.filter(|entry| entry.file_name() != WRITER)
            .map(|entry| entry.metadata().unwrap().len())
            .sum()
    }

    fn counts(outboards: &Outboards) -> usize {
        lock(&outboards.0.making).counts
    }

    /// Audit ticket 1: a first file that blocks past the time starts no other,
    /// and the late job changes neither the offer nor the cache.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_digest_past_its_time_starts_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let mut items = files(dir.path(), 4, 4 << 20);
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let first = items[0].source.as_ref().unwrap().on_disk.clone().unwrap();
        *open_of(&mut items[0]) = Arc::new(move || {
            let _ = lock(&wait).recv();
            (first.open)()
        });
        let opened = Arc::new(AtomicUsize::new(0));
        for item in &mut items[1..] {
            let (open, opened) = (open_of(item).clone(), opened.clone());
            *open_of(item) = Arc::new(move || {
                opened.fetch_add(1, Relaxed);
                open()
            });
        }
        let cache = dir.path().join("cache");
        let outboards = Outboards::open(&cache, 1 << 30).unwrap();
        let until = Instant::now() + Duration::from_millis(200);
        let done = outboards.digest_until(&mut items, until, || false).await;
        assert_eq!(done, 0);
        assert_eq!(opened.load(Relaxed), 0, "a later job started");

        // The first one now reads, finds itself abandoned, and stops.
        release.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
        for item in &items {
            assert_eq!(item.item.blake3, None);
            // Still sent whole, from the file.
            assert!(item.source.as_ref().unwrap().rereads());
        }
        // And the next attempt digests them all.
        let mut again = files(dir.path(), 4, 4 << 20);
        let later = Instant::now() + Duration::from_secs(60);
        assert_eq!(outboards.digest_until(&mut again, later, || false).await, 4);
    }

    #[tokio::test]
    async fn a_stop_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut items = files(dir.path(), 3, 64 << 10);
        let outboards = Outboards::open(dir.path().join("cache"), 1 << 30).unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        assert_eq!(outboards.digest_until(&mut items, until, || true).await, 0);
        assert!(items.iter().all(|item| item.item.blake3.is_none()));
    }

    /// Audit ticket 3: with room to spare, the folder is counted once.
    #[tokio::test]
    async fn a_cache_with_room_is_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = write(dir.path(), 2000, (16 << 10) + 1);
        let mut items = from_paths(&paths).unwrap().items;
        let outboards = Outboards::open(dir.path().join("cache"), 1 << 30).unwrap();
        let until = Instant::now() + Duration::from_secs(600);
        assert_eq!(
            outboards.digest_until(&mut items, until, || false).await,
            2000
        );
        assert_eq!(counts(&outboards), 1);
        // Found again, they are not made, and nothing is counted.
        let again = Outboards::open(dir.path().join("cache"), 1 << 30).unwrap();
        let mut items = from_paths(&paths).unwrap().items;
        assert_eq!(again.digest_until(&mut items, until, || false).await, 2000);
        assert_eq!(counts(&again), 0);
    }

    /// Two handles of one folder, as two processes have, keep to its limit.
    #[tokio::test]
    async fn two_handles_keep_to_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let size = (64 << 10) as u64;
        let len = HEAD + outboard_len(size);
        // Room for 32, of which 2 are the slack.
        let limit = 32 * len;
        let (a, b) = (
            Outboards::open(&cache, limit).unwrap(),
            Outboards::open(&cache, limit).unwrap(),
        );
        let mut items = files(dir.path(), 60, size as usize);
        let until = Instant::now() + Duration::from_secs(60);
        for (n, item) in items.iter_mut().enumerate() {
            let handle = if n % 2 == 0 { &a } else { &b };
            assert!(handle.digest(item).await.unwrap());
            assert!(kept(&cache) <= limit, "{n}");
        }
        assert!(counts(&a) > 1 && counts(&b) > 1);
        fs::create_dir(dir.path().join("more")).unwrap();
        let mut more = files(&dir.path().join("more"), 1, size as usize);
        let c = Outboards::open(&cache, limit).unwrap();
        assert_eq!(c.digest_until(&mut more, until, || false).await, 1);
        assert!(kept(&cache) <= limit, "{}", kept(&cache));
    }

    #[tokio::test]
    async fn concurrent_writers_share_one_budget() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let size = 64 << 10;
        let limit = HEAD + outboard_len(size);
        let a = Outboards::open(&cache, limit).unwrap();
        let b = Outboards::open(&cache, limit).unwrap();
        let mut items = files(dir.path(), 2, size as usize);
        let (left, right) = items.split_at_mut(1);
        let (one, two) = tokio::join!(a.digest(&mut left[0]), b.digest(&mut right[0]));
        assert!(one.unwrap() && two.unwrap());
        assert_eq!(kept(&cache), limit);
    }

    /// The disk is asked for each outboard, also when the folder has room.
    #[tokio::test]
    async fn a_disk_that_fills_keeps_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let free = Arc::new(AtomicU64::new(u64::MAX));
        let room = free.clone();
        let outboards =
            Outboards::with_free_space(&cache, 1 << 30, move |_| Some(room.load(Relaxed))).unwrap();
        let mut items = files(dir.path(), 3, 64 << 10);
        assert!(outboards.digest(&mut items[0]).await.unwrap());
        free.store(10, Relaxed);
        // Dropping all it has frees too little here.
        assert!(!outboards.digest(&mut items[1]).await.unwrap());
        assert_eq!(items[1].item.blake3, None);
        free.store(u64::MAX, Relaxed);
        assert!(outboards.digest(&mut items[2]).await.unwrap());
    }

    /// One that is read while another handle drops it still reads.
    #[tokio::test]
    async fn an_outboard_in_use_can_be_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let size = (64 << 10) as u64;
        let len = HEAD + outboard_len(size);
        let mut items = files(dir.path(), 2, size as usize);
        let reader = Outboards::open(&cache, len).unwrap();
        let on_disk = items[0].source.as_ref().unwrap().on_disk.clone().unwrap();
        let parts = reader.parts(&on_disk, size).await.unwrap().unwrap();
        let before = parts.read(Stored::Outboard, 0, 64).await.unwrap();

        let other = Outboards::open(&cache, len).unwrap();
        let made = other.digest(&mut items[1]).await.unwrap();
        assert!(kept(&cache) <= len);
        // Where the disk lets a file in use go, the second one was made.
        assert_eq!(made, kept(&cache) == len && !parts.path.exists());
        assert_eq!(parts.read(Stored::Outboard, 0, 64).await.unwrap(), before);
    }
}
