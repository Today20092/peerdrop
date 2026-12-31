//! Digests and outboards for sending ranges (§7.4). Each offer checks the
//! current bytes, but can reuse an index with the same root. Outboards cost
//! 64 bytes per 16 KiB, about 0.4% of the files, so the folder has a limit.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use tokio::time::Instant;

use super::client::Session;
use super::persistent::{DIGESTS, fills_a_window, is_large};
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
/// How many 64-byte hash pairs to buffer before sorting and flushing to disk:
/// 4096 pairs = 256 KiB on disk, covering 64 MiB of input.
const PAIR_BATCH: usize = 4096;

/// A cache of outboards.
#[derive(Clone)]
pub struct Outboards(Arc<Cache>);

struct Cache {
    dir: PathBuf,
    max_bytes: u64,
    free: Box<Free>,
    /// Guards the folder's size ledger and publication. Never held while
    /// reading and hashing a file, so cache hits and other files do not stall.
    making: Mutex<Ledger>,
    /// Paths currently being built by this handle, so concurrent requests for
    /// the same file share one build instead of hashing it twice.
    inflight: Mutex<HashMap<PathBuf, Arc<Inflight>>>,
    /// Bytes of files read for outboards so far, to tell the pace.
    read: AtomicU64,
}

#[derive(Default)]
struct Inflight {
    done: Mutex<bool>,
    ready: Condvar,
}

/// Removes an in-flight entry and wakes waiters when its build ends or unwinds.
struct InflightGuard<'a> {
    cache: &'a Cache,
    path: PathBuf,
    state: Arc<Inflight>,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        lock(&self.cache.inflight).remove(&self.path);
        *lock(&self.state.done) = true;
        self.state.ready.notify_all();
    }
}

/// Unregisters a draft path from `ledger.drafts` when the build ends.
struct DraftGuard<'a> {
    cache: &'a Cache,
    draft: PathBuf,
}

impl Drop for DraftGuard<'_> {
    fn drop(&mut self) {
        lock(&self.cache.making).drafts.remove(&self.draft);
    }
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
    /// Draft files currently being written by this handle.
    drafts: HashSet<PathBuf>,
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
            inflight: Mutex::default(),
            read: AtomicU64::new(0),
        })))
    }

    /// Lets the receiver fetch single ranges of a file from
    /// [`from_paths`](super::from_paths): gives it its `blake3`. Reads it from
    /// start to end. An existing outboard saves building the range index.
    ///
    /// Worth it for another attempt at a file that was sent to its end before:
    /// then only what is missing or damaged goes out again. Returns whether it
    /// was done. Not for anything else than a file, for one of up to 16 KiB,
    /// or without room for the outboard: those go as a whole. Dropped before
    /// it ends, it stops reading at the next block and leaves the offer unchanged.
    pub async fn digest(&self, outgoing: &mut Outgoing) -> io::Result<bool> {
        self.prepare(outgoing, false).await
    }

    async fn prepare(&self, outgoing: &mut Outgoing, saved: bool) -> io::Result<bool> {
        let size = outgoing.item.size.filter(|size| *size > GROUP);
        let on_disk = outgoing.source.as_ref().and_then(|s| s.on_disk.clone());
        let (Some(size), Some(on_disk)) = (size, on_disk) else {
            return Ok(false);
        };
        let root = if saved {
            // Prove this file still matches without writing a tree the
            // receiver won't need. A request for ranges can still build it.
            current_digest(on_disk.clone(), size).await?
        } else if let Some(opened) = self.parts(&on_disk, size, None).await? {
            opened.root
        } else {
            return Ok(false);
        };
        outgoing.item.blake3 = Some(root.to_hex().to_string());
        let cache = self.clone();
        let source = outgoing.source.take();
        outgoing.source = source.map(|source| {
            source.with_parts(move || {
                let (cache, on_disk) = (cache.clone(), on_disk.clone());
                Box::pin(async move {
                    // Made again if it was dropped meanwhile.
                    let parts = cache.parts(&on_disk, size, Some(root)).await?;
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
        self.digest_retry_until(items, &HashSet::new(), until, stop)
            .await
    }

    /// [`digest`](Self::digest) for each large file of `items` that has none yet,
    /// for at most `within`: what `Session::digests_pay` or
    /// `Host::digest_far_offer` allows. The others go as a whole. Returns how
    /// many it did.
    pub async fn digest_large(
        &self,
        items: &mut [Outgoing],
        within: Duration,
        stop: impl Fn() -> bool,
    ) -> usize {
        let large = items.iter_mut().filter(|item| is_large(item));
        let until = Instant::now() + within;
        self.digest_each(large, false, until, &stop).await.0
    }

    /// The ids of the large `items` that have a digest. Keep them with the
    /// delivery when you offer `items`, for [`digest_far`](Self::digest_far) in
    /// its next attempt.
    #[must_use]
    pub fn offered(items: &[Outgoing]) -> HashSet<String> {
        let ranged = items
            .iter()
            .filter(|i| i.item.blake3.is_some() && fills_a_window(i));
        ranged.map(|i| i.item.id.clone()).collect()
    }

    /// [`digest_large`](Self::digest_large) for a first offer on `session`, as
    /// long as that pays. `None` if it took longer than the other peer waits for
    /// an offer: then this closed the session and read on. Connect again and
    /// send `items`, unless `stop` ended the read.
    ///
    /// `offered` has the ids of the unfinished files that went with a digest in
    /// an earlier attempt of the delivery, see [`offered`](Self::offered). The
    /// receiver may hold them in ranges, which count for nothing without the
    /// digest. So these are read to the end, however long that takes and however
    /// near the peer is, and no others.
    ///
    /// Not for a session that cannot be opened twice, such as one of a spoken
    /// code: use [`Session::digests_pay`] and `digest_large` there.
    pub async fn digest_far(
        &self,
        session: Session,
        items: &mut [Outgoing],
        offered: &HashSet<String>,
        stop: impl Fn() -> bool,
    ) -> Option<Session> {
        if items.iter().any(|item| lacks(item, offered)) {
            let mut session = Some(session);
            let close = || session.take().map_or((), Session::close);
            self.read_again(items, offered, DIGESTS, close, stop).await;
            return session;
        }
        let (Some(waits), Some(worth)) = (session.digests_pay(items), session.digests_worth(items))
        else {
            return Some(session);
        };
        let mut session = Some(session);
        let close = || session.take().map_or((), Session::close);
        self.read_on(items, waits, worth, close, stop).await;
        session
    }

    /// Reads those of `offered` that lack a digest, after `waits` without the
    /// session.
    async fn read_again(
        &self,
        items: &mut [Outgoing],
        offered: &HashSet<String>,
        waits: Duration,
        close: impl FnOnce(),
        stop: impl Fn() -> bool,
    ) {
        let again = items.iter_mut().filter(|item| lacks(item, offered));
        // `stop` ends it earlier.
        let until = Instant::now() + Duration::from_secs(365 * 24 * 60 * 60);
        let mut reading = pin!(self.digest_each(again, false, until, &stop));
        if tokio::time::timeout(waits, &mut reading).await.is_err() {
            close();
            reading.await;
        }
    }

    /// Reads for `waits`, and then until `worth` after `close`, if that will do
    /// at the pace so far.
    async fn read_on(
        &self,
        items: &mut [Outgoing],
        waits: Duration,
        worth: Duration,
        close: impl FnOnce(),
        stop: impl Fn() -> bool,
    ) {
        let large = items.iter().filter(|item| is_large(item));
        let size: u64 = large.filter_map(|item| item.item.size).sum();
        // shortcut: another transfer's reads count too. Then this may read on in
        // vain, for `worth` at most. Count for each call if apps run many at once.
        let before = self.0.read.load(Relaxed);
        let mut reading = pin!(self.digest_large(items, worth, stop));
        if tokio::time::timeout(waits, &mut reading).await.is_ok() {
            return;
        }
        let read = self.0.read.load(Relaxed) - before;
        if read > 0 && waits.mul_f64(size as f64 / read as f64) <= worth {
            close();
            reading.await;
        }
    }

    /// Spend one digest budget on the unfinished files first. `saved` holds
    /// item IDs that the same peer reported as saved for this delivery. They
    /// still need proof of the current content (§9.4), but usually no ranges.
    /// The offer keeps all its items in their original order.
    pub async fn digest_retry_until(
        &self,
        items: &mut [Outgoing],
        saved: &HashSet<String>,
        until: Instant,
        stop: impl Fn() -> bool,
    ) -> usize {
        let mut done = 0;
        for already in [false, true] {
            if already && saved.is_empty() {
                break;
            }
            let of = items.iter_mut();
            let of = of.filter(|i| saved.contains(&i.item.id) == already);
            let (more, over) = self.digest_each(of, already, until, &stop).await;
            done += more;
            if over {
                break;
            }
        }
        done
    }

    /// How many it did, and whether `until` or `stop` ended it.
    async fn digest_each<'a>(
        &self,
        items: impl Iterator<Item = &'a mut Outgoing>,
        already: bool,
        until: Instant,
        stop: &impl Fn() -> bool,
    ) -> (usize, bool) {
        let stopped = async || {
            while !stop() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let mut done = 0;
        for item in items {
            // A digest that is begun starts reading at once, even past its time.
            if stop() || Instant::now() >= until {
                return (done, true);
            }
            tokio::select! {
                digest = tokio::time::timeout_at(until, self.prepare(item, already)) => match digest {
                    Ok(Ok(true)) => done += 1,
                    Ok(_) => {}
                    Err(_) => return (done, true),
                },
                () = stopped() => return (done, true),
            }
        }
        (done, false)
    }

    async fn parts(
        &self,
        on_disk: &OnDisk,
        size: u64,
        offered: Option<blake3::Hash>,
    ) -> io::Result<Option<Parts>> {
        let (cache, on_disk) = (self.0.clone(), on_disk.clone());
        let gone = Gone(Arc::default());
        let flag = gone.0.clone();
        let open = move || {
            let Some((parts, built)) = cache.parts(&on_disk, size, &flag)? else {
                return Ok(None);
            };
            // One current root per offer. The receiver can reuse every group
            // except the last, so verifying only requested ranges misses edits.
            let root = match offered {
                Some(root) => root,
                None if built => parts.root,
                None => hash_file(&parts.files.0, size, &flag, &cache.read)?,
            };
            if parts.root == root {
                return Ok(Some(parts));
            }
            if built {
                return Err(io::Error::other("the file changed"));
            }
            // A stale index. Rebuild at most once, and reject a concurrent
            // change instead of offering one root and serving another.
            parts.differs();
            drop(parts);
            match cache.parts(&on_disk, size, &flag)? {
                Some((new, _)) if new.root == root => Ok(Some(new)),
                Some(_) => Err(io::Error::other("the file changed")),
                None => Ok(None),
            }
        };
        let opened = tokio::task::spawn_blocking(open);
        opened.await.map_err(io::Error::other)?
    }
}

/// Whether it is one of `offered`, and has no digest this time.
fn lacks(outgoing: &Outgoing, offered: &HashSet<String>) -> bool {
    outgoing.item.blake3.is_none() && offered.contains(&outgoing.item.id)
}

/// Check the actual file again, even if its name, time and length still
/// match a cached digest. Bound both the read and cancellation latency.
async fn current_digest(on_disk: OnDisk, size: u64) -> io::Result<blake3::Hash> {
    let gone = Gone(Arc::default());
    let flag = gone.0.clone();
    tokio::task::spawn_blocking(move || {
        hash_file(&(on_disk.open)()?, size, &flag, &AtomicU64::new(0))
    })
    .await
    .map_err(io::Error::other)?
}

fn hash_file(
    mut file: &File,
    size: u64,
    gone: &AtomicBool,
    read: &AtomicU64,
) -> io::Result<blake3::Hash> {
    let mut hash = blake3::Hasher::new();
    let mut buf = vec![0; size.saturating_add(1).min(256 * 1024) as usize];
    let mut left = size;
    loop {
        abandoned(gone)?;
        let want = left.saturating_add(1).min(buf.len() as u64) as usize;
        let n = match file.read(&mut buf[..want]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if n == 0 && left == 0 {
            return Ok(hash.finalize());
        }
        if n == 0 || n as u64 > left {
            return Err(io::Error::other("the file changed"));
        }
        hash.update(&buf[..n]);
        read.fetch_add(n as u64, Relaxed);
        left -= n as u64;
    }
}

impl Cache {
    /// Whether this call built the outboard by reading this very file.
    /// `None` without room for the outboard.
    fn parts(
        &self,
        on_disk: &OnDisk,
        size: u64,
        gone: &AtomicBool,
    ) -> io::Result<Option<(Parts, bool)>> {
        abandoned(gone)?;
        let file = (on_disk.open)()?;
        let meta = file.metadata()?;
        if meta.len() != size {
            return Err(io::Error::other("the file changed"));
        }
        let modified = meta.modified().ok();
        let modified = modified.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        // These fields identify a candidate index. They do not prove its root.
        let key = format!("{:?}\0{size}\0{modified:?}", on_disk.path);
        let path = self.dir.join(&blake3::hash(key.as_bytes()).to_hex()[..32]);
        let (outboard, built) = loop {
            abandoned(gone)?;
            // Fast path: cache hits never wait behind another file's hashing.
            if let Some(outboard) = whole(&path, size) {
                break (outboard, false);
            }
            let claim = {
                let mut inflight = lock(&self.inflight);
                if let Some(outboard) = whole(&path, size) {
                    break (outboard, false);
                }
                if let Some(waiter) = inflight.get(&path) {
                    Err(waiter.clone())
                } else {
                    let state = Arc::new(Inflight::default());
                    inflight.insert(path.clone(), state.clone());
                    Ok(InflightGuard {
                        cache: self,
                        path: path.clone(),
                        state,
                    })
                }
            };
            match claim {
                Ok(_guard) => match self.make(&file, size, &path, gone)? {
                    Some(outboard) => break outboard,
                    None => return Ok(None),
                },
                Err(waiter) => {
                    let mut done = lock(&waiter.done);
                    while !*done {
                        abandoned(gone)?;
                        let (guard, _) = waiter
                            .ready
                            .wait_timeout(done, Duration::from_millis(10))
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        done = guard;
                    }
                }
            }
        };
        // The one used longest ago goes first.
        let _ = outboard.set_modified(SystemTime::now());
        let root = read_at(&outboard, 0, HEAD as usize)?;
        let root = blake3::Hash::from_slice(&root).map_err(io::Error::other)?;
        let files = Arc::new((file, outboard));
        Ok(Some((Parts { root, files, path }, built)))
    }

    /// Acquires the inter-process `.writer` file lock and reconciles `ledger`
    /// if a different handle wrote since our last turn.
    fn lock_writer(&self, ledger: &mut Ledger, gone: &AtomicBool) -> io::Result<File> {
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
        Ok(writer)
    }

    fn make(
        &self,
        file: &File,
        size: u64,
        path: &Path,
        gone: &AtomicBool,
    ) -> io::Result<Option<(File, bool)>> {
        abandoned(gone)?;
        let len = HEAD + outboard_len(size);
        if len > self.max_bytes {
            return Ok(None);
        }
        // Phase 1 (brief lock): check room and create a locked draft before
        // releasing `making` and `WRITER` for the slow file hashing pass.
        let draft = path.with_extension(new_id());
        let (outboard, _draft_guard) = {
            let mut ledger = lock(&self.making);
            let _writer = self.lock_writer(&mut ledger, gone)?;
            // A concurrent writer may have just finished this very file.
            if let Some(existing) = whole(path, size) {
                return Ok(Some((existing, false)));
            }
            if !self.make_room(&mut ledger, len)? {
                return Ok(None);
            }
            let outboard = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&draft)?;
            // Hold a file lock on the draft while hashing so another handle's
            // `make_room` recognizes it as live and does not evict it.
            if let Err(error) = outboard.try_lock() {
                drop(outboard);
                let _ = fs::remove_file(&draft);
                return Err(io::Error::other(error));
            }
            ledger.drafts.insert(draft.clone());
            (
                outboard,
                DraftGuard {
                    cache: self,
                    draft: draft.clone(),
                },
            )
        };

        // Phase 2 (unlocked): stream the file and write batched hash pairs.
        let built = write_outboard(file, &outboard, size, PAIR_BATCH, gone, &self.read);
        if let Err(error) = built {
            drop(outboard);
            if fs::remove_file(&draft).is_err() {
                lock(&self.making).used = None;
            }
            return Err(error);
        }

        // Phase 3 (brief lock): enforce budget and publish the draft atomically.
        let mut ledger = lock(&self.making);
        let published = (|| -> io::Result<Option<(File, bool)>> {
            let _writer = self.lock_writer(&mut ledger, gone)?;
            if let Some(existing) = whole(path, size) {
                drop(outboard);
                if fs::remove_file(&draft).is_err() {
                    ledger.used = None;
                }
                return Ok(Some((existing, false)));
            }
            if !self.make_room(&mut ledger, len)? {
                drop(outboard);
                if fs::remove_file(&draft).is_err() {
                    ledger.used = None;
                }
                return Ok(None);
            }
            abandoned(gone)?;
            outboard.unlock()?;
            fs::rename(&draft, path)?;
            // Only what was made counts.
            ledger.used = ledger.used.map(|used| used.saturating_add(len));
            Ok(Some((outboard, true)))
        })();
        if published.is_err() && fs::remove_file(&draft).is_err() {
            ledger.used = None;
        }
        published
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
            let entry_path = entry.path();
            if entry_path.extension().is_some() {
                if ledger.drafts.contains(&entry_path) || is_live_draft(&entry_path) {
                    continue;
                }
                // Orphan draft from a crashed writer: drop it now.
                let _ = fs::remove_file(&entry_path);
                continue;
            }
            let meta = match entry.metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            all.push((meta.modified().ok(), entry_path, meta.len()));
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

/// The outboard at `path`, if it is as long as one of a file of `size` bytes.
/// One that a crash or a full disk cut short goes away, and is made again.
fn whole(path: &Path, size: u64) -> Option<File> {
    let outboard = File::options().read(true).write(true).open(path).ok()?;
    if outboard.metadata().ok()?.len() == HEAD + outboard_len(size) {
        return Some(outboard);
    }
    drop(outboard);
    let _ = fs::remove_file(path);
    None
}

/// Streams `file` into `outboard`, buffering up to `batch` hash pairs before
/// sorting and flushing them to disk.
fn write_outboard(
    mut file: &File,
    outboard: &File,
    size: u64,
    batch: usize,
    gone: &AtomicBool,
    read: &AtomicU64,
) -> io::Result<()> {
    let mut tree = Builder::new(size);
    let mut buf = vec![0; 256 * 1024];
    let cap = (outboard_len(size) as usize / 64).min(batch);
    let mut pairs = Vec::with_capacity(cap);
    let grew = |_| io::Error::other("the file changed");
    loop {
        abandoned(gone)?;
        let n = file.read(&mut buf)?;
        read.fetch_add(n as u64, Relaxed);
        tree.push(&buf[..n], &mut pairs).map_err(grew)?;
        // Tree order is not disk order. Batching 4096 pairs (256 KiB on disk)
        // covers ~64 MiB of input and writes mostly contiguous runs.
        if pairs.len() >= batch || (n == 0 && !pairs.is_empty()) {
            pairs.sort_unstable_by_key(|p| p.0);
            write_pairs(outboard, HEAD, &pairs)?;
            pairs.clear();
        }
        if n == 0 {
            break;
        }
    }
    let root = tree.finish();
    let root = root.ok_or_else(|| io::Error::other("the file changed"))?;
    write_at(outboard, 0, root.as_bytes())?;
    Ok(())
}

/// Whether a draft file in the cache directory is held locked by an active
/// writer (in another handle or process).
fn is_live_draft(path: &Path) -> bool {
    let file = match File::options().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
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

    /// How a first read ends that has `read` bytes when the other peer has
    /// waited long enough: whether it closed the session, and has the digest.
    async fn first_read(read: u64) -> (bool, bool) {
        let dir = tempfile::tempdir().unwrap();
        let outboards = Outboards::open(dir.path().join("cache"), 1 << 20).unwrap();
        let path = dir.path().join("large");
        File::create(&path).unwrap().set_len(8 << 20).unwrap();
        let mut items = from_paths(&[path]).unwrap().items;
        let closed = Arc::new(AtomicBool::new(false));
        let go_on = Arc::new(AtomicBool::new(false));
        let (cache, go, original) = (
            outboards.clone(),
            go_on.clone(),
            open_of(&mut items[0]).clone(),
        );
        *open_of(&mut items[0]) = Arc::new(move || {
            cache.0.read.fetch_add(read, Relaxed);
            while !go.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            original()
        });
        let close = || {
            closed.store(true, Relaxed);
            go_on.store(true, Relaxed);
        };
        let (waits, worth) = (Duration::from_millis(100), Duration::from_secs(60));
        outboards
            .read_on(&mut items, waits, worth, close, || false)
            .await;
        go_on.store(true, Relaxed);
        (closed.load(Relaxed), items[0].item.blake3.is_some())
    }

    /// The other peer waits 30 s for an offer. A longer first read used to stop
    /// at 15 s, and the file then had one stream (#291).
    #[tokio::test]
    async fn a_long_first_read_goes_on_without_the_session() {
        assert_eq!(first_read(1 << 20).await, (true, true));
    }

    /// The receiver may hold these in ranges, which are lost without the digest.
    #[tokio::test]
    async fn a_file_that_went_with_a_digest_is_read_however_long_it_takes() {
        let dir = tempfile::tempdir().unwrap();
        let outboards = Outboards::open(dir.path().join("cache"), 1 << 20).unwrap();
        let paths = ["again", "whole"].map(|name| dir.path().join(name));
        for path in &paths {
            File::create(path).unwrap().set_len(8 << 20).unwrap();
        }
        let mut first = from_paths(&paths).unwrap().items;
        assert!(Outboards::offered(&first).is_empty());
        assert!(outboards.digest(&mut first[0]).await.unwrap());
        let offered = Outboards::offered(&first);
        assert_eq!(offered, HashSet::from([first[0].item.id.clone()]));

        for stops in [false, true] {
            let mut items = from_paths(&paths).unwrap().items;
            let closed = AtomicBool::new(false);
            let go_on = Arc::new(AtomicBool::new(false));
            let (go, original) = (go_on.clone(), open_of(&mut items[0]).clone());
            *open_of(&mut items[0]) = Arc::new(move || {
                while !go.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                original()
            });
            let close = || {
                closed.store(true, Relaxed);
                go_on.store(!stops, Relaxed);
            };
            let stop = || stops && closed.load(Relaxed);
            let waits = Duration::from_millis(100);
            outboards
                .read_again(&mut items, &offered, waits, close, stop)
                .await;
            go_on.store(true, Relaxed);
            assert!(closed.load(Relaxed), "it reads on without the session");
            let digest = first[0].item.blake3.clone().filter(|_| !stops);
            assert_eq!(items[0].item.blake3, digest);
            assert!(items[1].item.blake3.is_none(), "its start needs no digest");
        }
    }

    /// A file with an index is read again in full, so its pace counts too.
    #[tokio::test]
    async fn reading_a_file_that_has_an_index_counts_for_the_pace() {
        let dir = tempfile::tempdir().unwrap();
        let outboards = Outboards::open(dir.path().join("cache"), 1 << 20).unwrap();
        let paths = write(dir.path(), 1, 100_000);
        for sent in 1..=2 {
            let mut items = from_paths(&paths).unwrap().items;
            assert!(outboards.digest(&mut items[0]).await.unwrap());
            assert_eq!(outboards.0.read.load(Relaxed), sent * 100_000);
        }
    }

    #[tokio::test]
    async fn a_first_read_that_would_take_too_long_stops_as_before() {
        assert_eq!(first_read(1 << 10).await, (false, false), "too slow");
        assert_eq!(first_read(0).await, (false, false), "nothing yet");
    }

    #[tokio::test]
    async fn a_retry_prepares_the_unfinished_file_first_without_reordering_the_offer() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let outboards = Outboards::open(&cache, 1 << 20).unwrap();
        let mut items = files(dir.path(), 3, 100_000);
        let ids: Vec<_> = items.iter().map(|i| i.item.id.clone()).collect();
        let saved = HashSet::from([ids[0].clone(), ids[1].clone()]);
        let opened = Arc::new(Mutex::new(Vec::new()));
        for (n, item) in items.iter_mut().enumerate() {
            let log = opened.clone();
            let original = open_of(item).clone();
            *open_of(item) = Arc::new(move || {
                lock(&log).push(n);
                original()
            });
        }
        let until = Instant::now() + Duration::from_secs(10);
        let done = outboards
            .digest_retry_until(&mut items, &saved, until, || false)
            .await;
        assert_eq!(done, 3);
        assert_eq!(*lock(&opened), [2, 0, 1]);
        assert_eq!(kept(&cache), HEAD + outboard_len(100_000));
        for (item, id) in items.iter().zip(ids) {
            assert_eq!(item.item.id, id);
            let path = dir.path().join(item.item.path.as_ref().unwrap());
            let hash = blake3::hash(&fs::read(path).unwrap());
            assert_eq!(item.item.blake3.as_deref(), Some(hash.to_hex().as_str()));
        }
        // Even a peer that reported "saved" can subsequently ask for ranges.
        items[0].source.as_ref().unwrap().parts().await.unwrap();
        assert_eq!(kept(&cache), 2 * (HEAD + outboard_len(100_000)));
    }

    #[tokio::test]
    async fn a_saved_file_is_checked_again_even_when_its_stamp_matches_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Outboards::open(dir.path().join("cache"), 1 << 20).unwrap();
        let paths = write(dir.path(), 1, 100_000);
        let mut first = from_paths(&paths).unwrap().items;
        assert!(cache.digest(&mut first[0]).await.unwrap());
        let path = &paths[0];
        let stamp = path.metadata().unwrap().modified().unwrap();
        let changed = vec![0xa5; 100_000];
        fs::write(path, &changed).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let mut items = from_paths(&paths).unwrap().items;
        let saved = HashSet::from([items[0].item.id.clone()]);
        let until = Instant::now() + Duration::from_secs(10);
        assert_eq!(
            cache
                .digest_retry_until(&mut items, &saved, until, || false)
                .await,
            1
        );
        assert_ne!(items[0].item.blake3, first[0].item.blake3);
        assert_eq!(
            items[0].item.blake3.as_deref(),
            Some(blake3::hash(&changed).to_hex().as_str())
        );
    }

    #[tokio::test]
    async fn an_outboard_that_was_cut_short_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let outboards = Outboards::open(&cache, 1 << 20).unwrap();
        let paths = write(dir.path(), 1, 100_000);
        let mut first = from_paths(&paths).unwrap().items;
        assert!(outboards.digest(&mut first[0]).await.unwrap());
        let whole = kept(&cache);
        for entry in fs::read_dir(&cache).unwrap().flatten() {
            if entry.file_name() != WRITER {
                fs::write(entry.path(), b"").unwrap();
            }
        }
        let mut again = from_paths(&paths).unwrap().items;
        assert!(outboards.digest(&mut again[0]).await.unwrap());
        assert_eq!(again[0].item.blake3, first[0].item.blake3);
        assert_eq!(kept(&cache), whole);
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
        let parts = reader.parts(&on_disk, size, None).await.unwrap().unwrap();
        let before = parts.read(Stored::Outboard, 0, 64).await.unwrap();

        let other = Outboards::open(&cache, len).unwrap();
        let made = other.digest(&mut items[1]).await.unwrap();
        assert!(kept(&cache) <= len);
        // Where the disk lets a file in use go, the second one was made.
        assert_eq!(made, kept(&cache) == len && !parts.path.exists());
        assert_eq!(parts.read(Stored::Outboard, 0, 64).await.unwrap(), before);
    }

    #[tokio::test]
    async fn batched_pair_writing_matches_reference_outboard() {
        let dir = tempfile::tempdir().unwrap();
        let len = 5 * (1 << 20) + 123;
        let mut data = vec![0u8; len];
        blake3::Hasher::new().finalize_xof().fill(&mut data);
        let src_path = dir.path().join("input.bin");
        fs::write(&src_path, &data).unwrap();

        // Build reference outboard in memory.
        let (mut builder, mut ref_pairs) = (Builder::new(len as u64), Vec::new());
        builder.push(&data, &mut ref_pairs).unwrap();
        let ref_root = builder.finish().unwrap();
        let mut expected = vec![0u8; (HEAD + outboard_len(len as u64)) as usize];
        expected[..HEAD as usize].copy_from_slice(ref_root.as_bytes());
        for (at, pair) in ref_pairs {
            expected[HEAD as usize + at as usize..][..64].copy_from_slice(&pair);
        }

        // Test multi-batch flushing (small batch) and production PAIR_BATCH.
        let gone = AtomicBool::new(false);
        for batch in [16, PAIR_BATCH] {
            let out_path = dir.path().join(format!("out-{batch}"));
            let src = File::open(&src_path).unwrap();
            let dst = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&out_path)
                .unwrap();
            write_outboard(&src, &dst, len as u64, batch, &gone, &AtomicU64::new(0)).unwrap();
            drop(dst);
            assert_eq!(fs::read(&out_path).unwrap(), expected, "batch {batch}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_lookups_and_singleflight_do_not_stall_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let outboards = Outboards::open(&cache, 1 << 30).unwrap();
        let mut items = files(dir.path(), 3, 256 << 10);

        // Pre-cache item 0.
        assert!(outboards.digest(&mut items[0]).await.unwrap());

        // Simulate item 1 being mid-build in `inflight` without holding `making`.
        let on_disk_1 = items[1].source.as_ref().unwrap().on_disk.clone().unwrap();
        let meta_1 = fs::metadata(&on_disk_1.path).unwrap();
        let modified_1 = meta_1
            .modified()
            .ok()
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        let key_1 = format!("{:?}\0{}\0{modified_1:?}", on_disk_1.path, meta_1.len());
        let path_1 = cache.join(&blake3::hash(key_1.as_bytes()).to_hex()[..32]);
        let inflight_1 = Arc::new(Inflight::default());
        lock(&outboards.0.inflight).insert(path_1.clone(), inflight_1.clone());

        // Cached lookup for item 0 AND fresh build for item 2 both complete
        // immediately while item 1 is in flight.
        let on_disk_0 = items[0].source.as_ref().unwrap().on_disk.clone().unwrap();
        let cached = tokio::time::timeout(
            Duration::from_secs(2),
            outboards.parts(&on_disk_0, meta_1.len(), None),
        )
        .await
        .expect("cached lookup must not block")
        .unwrap();
        assert!(cached.is_some());

        let built_2 = tokio::time::timeout(Duration::from_secs(2), outboards.digest(&mut items[2]))
            .await
            .expect("unrelated file build must not block")
            .unwrap();
        assert!(built_2);

        // Meanwhile, a request for item 1 itself waits on singleflight until
        // item 1's inflight guard releases, then builds/opens cleanly.
        let outboards_wait = outboards.clone();
        let waiting =
            tokio::spawn(async move { outboards_wait.parts(&on_disk_1, meta_1.len(), None).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "same-path request should wait");
        lock(&outboards.0.inflight).remove(&path_1);
        *lock(&inflight_1.done) = true;
        inflight_1.ready.notify_all();
        let got = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("waiter should wake up")
            .unwrap()
            .unwrap();
        assert!(got.is_some());
    }
}
