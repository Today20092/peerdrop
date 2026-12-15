//! Digests and outboards of the files that this device sends, kept in a folder
//! so that a file is read once for them (§7.4). They cost 64 bytes for each
//! 16 KiB, 0.4% of the files, so the folder has a limit.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use bytes::Bytes;
use n0_future::boxed::BoxFuture;

use super::ranges::GROUP;
use super::tree::{Builder, outboard_len};
use crate::folder::free_space;
use crate::parts::{PartReader, Stored, read_at, write_at, write_pairs};
use crate::send::{OnDisk, Outgoing};
use crate::state::lock;
use crate::token::new_id;

/// The digest comes first in each file, and the pairs behind it.
const HEAD: u64 = 32;

/// A cache of outboards.
#[derive(Clone)]
pub struct Outboards(Arc<Cache>);

struct Cache {
    dir: PathBuf,
    max_bytes: u64,
    free: Box<Free>,
    /// One is made at a time, so that they fit together, and that ranges of
    /// one file do not each make it.
    making: Mutex<()>,
}

type Free = dyn Fn(&Path) -> Option<u64> + Send + Sync;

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
            making: Mutex::default(),
        })))
    }

    /// Lets the receiver fetch single ranges of a file from
    /// [`from_paths`](super::from_paths): gives it its `blake3`. Reads it from
    /// start to end, unless its outboard is here.
    ///
    /// Worth it for another attempt at a file that was sent to its end before:
    /// then only what is missing or damaged goes out again. Returns whether it
    /// was done. Not for anything else than a file, for one of up to 16 KiB,
    /// or without room for the outboard: those go as a whole.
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

    async fn parts(&self, on_disk: &OnDisk, size: u64) -> io::Result<Option<Parts>> {
        let (cache, on_disk) = (self.0.clone(), on_disk.clone());
        let open = move || cache.parts(&on_disk, size);
        let opened = tokio::task::spawn_blocking(open);
        opened.await.map_err(io::Error::other)?
    }
}

impl Cache {
    /// `None` without room for the outboard.
    fn parts(&self, on_disk: &OnDisk, size: u64) -> io::Result<Option<Parts>> {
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
        let _making = lock(&self.making);
        let outboard = match File::options().read(true).write(true).open(&path) {
            Ok(outboard) => outboard,
            Err(_) => match self.make(&file, size, &path)? {
                Some(outboard) => outboard,
                None => return Ok(None),
            },
        };
        // The one used longest ago goes first.
        let _ = outboard.set_modified(SystemTime::now());
        let root = read_at(&outboard, 0, HEAD as usize)?;
        let root = blake3::Hash::from_slice(&root).map_err(io::Error::other)?;
        let files = Arc::new((file, outboard));
        Ok(Some(Parts { root, files, path }))
    }

    fn make(&self, mut file: &File, size: u64, path: &Path) -> io::Result<Option<File>> {
        let len = HEAD + outboard_len(size);
        if !self.make_room(len)? {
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
        let made = made.and_then(|outboard| fs::rename(&draft, path).map(|()| outboard));
        if made.is_err() {
            let _ = fs::remove_file(&draft);
        }
        made.map(Some)
    }

    /// Drops outboards until `len` more bytes fit. Whoever reads one keeps it
    /// until that range is sent.
    fn make_room(&self, len: u64) -> io::Result<bool> {
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if let Ok(meta) = entry.metadata() {
                all.push((meta.modified().ok(), entry.path(), meta.len()));
            }
        }
        all.sort_unstable();
        let mut total: u64 = all.iter().map(|(_, _, len)| len).sum();
        let mut oldest = all.into_iter();
        loop {
            let free = (self.free)(&self.dir);
            if total.saturating_add(len) <= self.max_bytes && free.is_none_or(|free| len <= free) {
                return Ok(true);
            }
            // Dropping others would not help.
            if len > self.max_bytes {
                return Ok(false);
            }
            let Some((_, path, len)) = oldest.next() else {
                return Ok(false);
            };
            if fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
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
