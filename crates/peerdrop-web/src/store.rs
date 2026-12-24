//! Where a page keeps what arrives. One that has storage of its own keeps every
//! part of a file, checks it again after a reload, and calls a file `saved`.
//! One without hands each file to the browser's downloads, remembers nothing,
//! and only calls it `received` (v2 §6.8).

use std::collections::BTreeMap;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use n0_future::boxed::BoxFuture;
use peerdrop::path::visible;
use peerdrop::state::{self, StateError, Storage};
use peerdrop::v2::tree::{PAIR, Pair, outboard_len};
use peerdrop::wire::{DeclineReason, FailReason, Item, ItemKind, ItemResult, Status};
use peerdrop::{
    Destination, Intent, ItemWriter, Opened, PartReader, PartWriter, SourceReader, Stored,
};
use send_wrapper::SendWrapper;
use serde_json::json;
use tokio::io::{AsyncRead, ReadBuf};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    /// `Opfs` in `opfs.js`, or `Downloads` in `downloads.js`.
    pub type Store;
    #[wasm_bindgen(method, getter)]
    fn durable(this: &Store) -> bool;

    #[wasm_bindgen(method, catch)]
    fn load(this: &Store, key: &str) -> Result<Option<String>, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn save(this: &Store, key: &str, value: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn append(this: &Store, key: &str, line: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn remove(this: &Store, key: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn list(this: &Store, prefix: &str) -> Result<Vec<String>, JsValue>;

    #[wasm_bindgen(method, catch)]
    async fn room(this: &Store) -> Result<JsValue, JsValue>;
    /// The length of an unfinished file, if there is one.
    #[wasm_bindgen(method, catch)]
    async fn size(this: &Store, name: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn exact(this: &Store, name: &str) -> Result<String, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn published(this: &Store, name: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn open(this: &Store, name: &str, make: bool) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn keep(this: &Store, name: &str, about: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn clear(this: &Store, prefix: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn download(this: &Store, about: &str) -> Result<JsValue, JsValue>;

    /// A file of the store. Closed when nobody has it open any more.
    type Part;
    #[wasm_bindgen(method, catch)]
    fn size(this: &Part) -> Result<f64, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn read(this: &Part, at: f64, len: usize) -> Result<Vec<u8>, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn write(this: &Part, at: f64, bytes: &[u8]) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn truncate(this: &Part, len: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn flush(this: &Part) -> Result<(), JsValue>;
    #[wasm_bindgen(method)]
    fn close(this: &Part);

    /// A file on its way into the browser's downloads.
    type Download;
    #[wasm_bindgen(method, catch)]
    async fn write(this: &Download, bytes: Vec<u8>) -> Result<(), JsValue>;
    /// Resolves once the browser took all of it.
    #[wasm_bindgen(method, catch)]
    async fn close(this: &Download) -> Result<(), JsValue>;
    #[wasm_bindgen(method)]
    fn abort(this: &Download);
}

/// Why the browser did not write something.
fn reason(error: &JsValue) -> FailReason {
    let error = error.dyn_ref::<js_sys::Error>();
    match error.is_some_and(|e| e.name() == "QuotaExceededError") {
        true => FailReason::StorageFull,
        false => FailReason::NotSaved,
    }
}

fn text(error: &JsValue) -> String {
    format!("{error:?}")
}

/// The page's one store, for the state of its peer and for its files.
#[derive(Clone)]
pub struct Shared {
    store: Arc<SendWrapper<Store>>,
    /// Room that was promised to transfers, and not written yet.
    promised: Arc<AtomicU64>,
    /// For a store that keeps nothing.
    memory: Arc<state::Memory>,
}

impl Shared {
    pub fn new(store: Store) -> Self {
        Self {
            store: Arc::new(SendWrapper::new(store)),
            promised: Arc::default(),
            memory: Arc::default(),
        }
    }

    pub fn durable(&self) -> bool {
        self.store.durable()
    }

    /// The page's state: in the store if that keeps it, or else in memory.
    fn kept<T>(
        &self,
        memory: impl FnOnce(&state::Memory) -> state::Result<T>,
        store: impl FnOnce(&Store) -> Result<T, JsValue>,
    ) -> state::Result<T> {
        if !self.durable() {
            return memory(&self.memory);
        }
        store(&self.store).map_err(|e| StateError(text(&e)))
    }

    /// Where the items of one delivery go. `cap`: the most bytes it may bring.
    pub fn delivery(&self, peer: &str, delivery: &str, cap: Option<u64>) -> Box<dyn Destination> {
        let left = Arc::new(Mutex::new(cap));
        if !self.durable() {
            let store = self.store.clone();
            return Box::new(HandedOn { store, left });
        }
        let key = blake3::hash(format!("{peer}\0{delivery}").as_bytes());
        Box::new(Kept(Arc::new(Delivery {
            shared: self.clone(),
            key: key.to_hex()[..32].to_owned(),
            peer: peer.to_owned(),
            left,
            promised: AtomicU64::new(0),
        })))
    }
}

impl Storage for Shared {
    #[cfg(target_family = "wasm")]
    fn published_digest(&self, name: String) -> BoxFuture<Option<blake3::Hash>> {
        let store = self.store.clone();
        Box::pin(async move {
            let value = store.published(&name).await.ok()?;
            if value.is_undefined() {
                return None;
            }
            let part = Lease(SendWrapper::new(value.unchecked_into()));
            let size = part.size().ok()? as u64;
            let mut hash = blake3::Hasher::new();
            let mut at = 0;
            while at < size {
                let bytes = part.read(at as f64, 256 * 1024).ok()?;
                if bytes.is_empty() {
                    return None;
                }
                hash.update(&bytes);
                at += bytes.len() as u64;
            }
            Some(hash.finalize())
        })
    }

    fn load(&self, key: &str) -> state::Result<Option<String>> {
        self.kept(|memory| memory.load(key), |store| store.load(key))
    }

    fn save(&self, key: &str, value: &str) -> state::Result<()> {
        self.kept(
            |memory| memory.save(key, value),
            |store| store.save(key, value),
        )
    }

    fn append(&self, key: &str, line: &str) -> state::Result<()> {
        self.kept(
            |memory| memory.append(key, line),
            |store| store.append(key, line),
        )
    }

    fn remove(&self, key: &str) -> state::Result<()> {
        self.kept(|memory| memory.remove(key), |store| store.remove(key))
    }

    fn list(&self, prefix: &str) -> state::Result<Vec<String>> {
        self.kept(|memory| memory.list(prefix), |store| store.list(prefix))
    }
}

/// Takes `bytes` from what a transfer may still bring.
fn spend(left: &Mutex<Option<u64>>, bytes: u64) -> Option<()> {
    let mut left = left.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(left) = &mut *left {
        *left = left.checked_sub(bytes)?;
    }
    Some(())
}

/// Takes the known sizes of `items` from what the transfer may bring.
fn admit(items: &[Item], left: &Mutex<Option<u64>>) -> Result<(), DeclineReason> {
    let sizes = items.iter().map(|item| item.size.unwrap_or(0));
    let total = sizes.fold(0u64, u64::saturating_add);
    spend(left, total).ok_or(DeclineReason::TooLarge)
}

// --- Storage of the page's own ---

struct Lease(SendWrapper<Part>);

impl Deref for Lease {
    type Target = Part;

    fn deref(&self) -> &Part {
        &self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct Kept(Arc<Delivery>);

struct Delivery {
    shared: Shared,
    key: String,
    peer: String,
    left: Arc<Mutex<Option<u64>>>,
    /// This delivery's part of what is promised.
    promised: AtomicU64,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.wrote(u64::MAX);
    }
}

impl Delivery {
    fn name(&self, item: &Item) -> String {
        let item = blake3::hash(item.identity().as_bytes());
        format!("{}-{}", self.key, &item.to_hex()[..32])
    }

    async fn open(&self, name: &str, make: bool) -> Result<Option<Lease>, JsValue> {
        let part = self.shared.store.open(name, make).await?;
        let there = !part.is_undefined();
        Ok(there.then(|| Lease(SendWrapper::new(part.unchecked_into()))))
    }

    /// Opens the unfinished file of `item`, or makes it.
    async fn part(&self, item: &Item) -> Result<Lease, JsValue> {
        let part = self.open(&self.name(item), true).await?;
        part.ok_or_else(|| JsValue::from_str("it was not made"))
    }

    /// The files grew by these bytes, so they are no longer only promised.
    fn wrote(&self, bytes: u64) {
        let mine = self.promised.load(Relaxed).min(bytes);
        self.promised.fetch_sub(mine, Relaxed);
        self.shared.promised.fetch_sub(mine, Relaxed);
    }

    /// Browsers count a file's length as used, holes too (Chromium and Firefox
    /// were measured), so what is already there needs no more room, verified
    /// or not: bytes that are missing or damaged are written into its holes.
    /// A part that is thrown away gives its room back first.
    async fn has_room(&self, items: &[Item]) -> Result<bool, JsValue> {
        let store = &self.shared.store;
        let there = |name: String| async move {
            let len = store.size(&name).await?;
            Ok::<_, JsValue>(len.as_f64().unwrap_or(0.0) as u64)
        };
        let mut needed = 0u64;
        for item in items.iter().filter(|item| item.kind == ItemKind::File) {
            let (size, name) = (item.size.unwrap_or(0), self.name(item));
            let tree = outboard_len(size).saturating_sub(there(format!("{name}.tree")).await?);
            let file = size.saturating_sub(there(name).await?);
            needed = needed.saturating_add(file).saturating_add(tree);
        }
        // A browser that can't tell is no reason to decline (v2 §9.2).
        let free = store.room().await?.as_f64().map_or(u64::MAX, |n| n as u64);
        let others = self.shared.promised.load(Relaxed);
        if needed > free.saturating_sub(others) {
            return Ok(false);
        }
        self.promised.fetch_add(needed, Relaxed);
        self.shared.promised.fetch_add(needed, Relaxed);
        Ok(true)
    }

    /// Gives a file that is whole its place among the finished ones.
    async fn save(&self, item: &Item, part: Option<&Part>) -> Result<(), JsValue> {
        // Only this makes the browser write what it still holds back.
        if let Some(part) = part {
            part.flush()?;
        }
        let about = json!({
            "path": item.path.as_deref().map(visible),
            "size": item.size,
            "type": item.mime,
            "modified": item.modified_ms,
            "folder": item.kind == ItemKind::Dir,
            "peer": self.peer,
        });
        let name = self.name(item);
        self.shared.store.keep(&name, &about.to_string()).await
    }

    async fn forget(&self, item: &Item) {
        let _ = self.shared.store.clear(&self.name(item)).await;
    }

    /// Saves a file, or forgets it.
    async fn finish(&self, item: &Item, part: &Batched, intent: Intent) -> ItemResult {
        if let Err(error) = part.flush() {
            self.forget(item).await;
            return result(item, Err(error));
        }
        let exact = self.shared.store.exact(&self.name(item));
        let recorded = exact.and_then(|name| {
            intent
                .publish_as(std::path::Path::new(&name))
                .map_err(|e| JsValue::from_str(&e.to_string()))
        });
        if let Err(error) = recorded {
            return result(item, Err(error));
        }
        let result = result(item, self.save(item, Some(&part.part)).await);
        if !result.arrived() {
            self.forget(item).await;
        }
        result
    }
}

fn result(item: &Item, done: Result<(), JsValue>) -> ItemResult {
    match done {
        Ok(()) => ItemResult::new(&item.id, Status::Saved),
        Err(error) => ItemResult::failed(&item.id, reason(&error)),
    }
}

impl Destination for Kept {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        let (this, items) = (self.0.clone(), items.to_vec());
        Box::pin(async move {
            admit(&items, &this.left)?;
            match this.has_room(&items).await {
                Ok(true) => Ok(()),
                Ok(false) => Err(DeclineReason::StorageFull),
                Err(_) => Err(DeclineReason::Internal),
            }
        })
    }

    fn partial(&self, item: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        let (this, name) = (self.0.clone(), self.0.name(item));
        Box::pin(async move {
            let part = this.open(&name, false).await.ok()??;
            let len = part.size().ok()? as u64;
            let reader: SourceReader = Box::pin(Reading { part, at: 0 });
            Some((len, reader))
        })
    }

    fn open(&self, item: &Item, offset: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (this, item) = (self.0.clone(), item.clone());
        Box::pin(async move {
            let opening = async {
                let part = this.part(&item).await?;
                part.truncate(offset as f64)?;
                // It stops short of what is written from here on.
                let tree = format!("{}.tree", this.name(&item));
                this.shared.store.clear(&tree).await?;
                Ok(part)
            };
            let part = opening.await.map_err(|e: JsValue| reason(&e))?;
            let writer: Box<dyn ItemWriter> = Box::new(Writing {
                part: Batched::new(part, offset, this.clone()),
                at: offset,
                item,
                to: this,
            });
            Ok(writer)
        })
    }

    fn parts(&self, item: &Item, keep: bool) -> BoxFuture<Option<Opened>> {
        let (this, item) = (self.0.clone(), item.clone());
        Box::pin(async move {
            let opening = async {
                let file = this.part(&item).await?;
                let tree = format!("{}.tree", this.name(&item));
                if !keep {
                    file.truncate(0.0)?;
                    this.shared.store.clear(&tree).await?;
                }
                let tree = this.open(&tree, false).await?;
                let tree_len = match &tree {
                    Some(tree) => tree.size()? as u64,
                    None => 0,
                };
                Ok::<_, JsValue>((file.size()? as u64, file, tree, tree_len))
            };
            let (len, file, tree, tree_len) = opening.await.ok()?;
            Some(Opened {
                len,
                outboard: tree.is_some(),
                file: Arc::new(Parts(Arc::new(PartsOf {
                    file: Batched::new(file, len, this.clone()),
                    tree: tokio::sync::Mutex::new(TreeState::new(tree, tree_len)),
                    item,
                    to: this,
                }))),
            })
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        let (this, item) = (self.0.clone(), item.clone());
        Box::pin(async move { result(&item, this.save(&item, None).await) })
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        // v2 has none (§6.1).
        let result = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { result })
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        let this = self.0.clone();
        Box::pin(async move {
            let _ = this.shared.store.clear(&this.key).await;
        })
    }

    fn finish(&self, _: bool) -> BoxFuture<Result<(), FailReason>> {
        // Whoever asks what was saved may keep this for long.
        self.0.wrote(u64::MAX);
        Box::pin(async { Ok(()) })
    }
}

/// An unfinished file from its start.
struct Reading {
    part: Lease,
    at: u64,
}

impl AsyncRead for Reading {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = self.part.read(self.at as f64, buf.remaining());
        let bytes = read.map_err(|e| std::io::Error::other(text(&e)))?;
        buf.put_slice(&bytes);
        self.at += bytes.len() as u64;
        Poll::Ready(Ok(()))
    }
}

/// Pieces arrive about as large as a packet, and each write is a call into the
/// browser (51 200 of them for 64 MiB, measured), so neighbours go in together.
const BATCH: usize = 256 * 1024;
/// Request a write after this delay. A suspended worker can run the timer later.
const BATCH_WAIT: Duration = Duration::from_millis(100);

/// An unfinished file whose writes wait in memory until they make one long
/// write. What waits is written before the file is read, saved or let go.
struct Batched {
    part: Lease,
    to: Arc<Delivery>,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    /// Where `bytes` go.
    at: u64,
    /// Known length of `part` on disk, to avoid per-write `getSize` calls.
    len: u64,
    bytes: Vec<u8>,
    /// A timer will write them.
    due: bool,
}

impl Batched {
    fn new(part: Lease, len: u64, to: Arc<Delivery>) -> Arc<Self> {
        let held = Mutex::new(Held {
            len,
            ..Held::default()
        });
        Arc::new(Self { part, to, held })
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(self: &Arc<Self>, at: u64, bytes: &[u8]) -> Result<(), JsValue> {
        let mut held = self.held();
        if held.at + held.bytes.len() as u64 != at || held.bytes.len() + bytes.len() > BATCH {
            self.out(&mut held)?;
            held.at = at;
        }
        held.bytes.extend_from_slice(bytes);
        if held.bytes.len() >= BATCH {
            return self.out(&mut held);
        }
        if !held.due {
            held.due = true;
            let this = Arc::downgrade(self);
            wasm_bindgen_futures::spawn_local(async move {
                n0_future::time::sleep(BATCH_WAIT).await;
                if let Some(this) = this.upgrade() {
                    let mut held = this.held();
                    held.due = false;
                    // What fails stays, and the next write or flush says so.
                    let _ = this.out(&mut held);
                }
            });
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), JsValue> {
        self.out(&mut self.held())
    }

    /// For a file that is thrown away.
    fn drop_held(&self) {
        self.held().bytes.clear();
    }

    fn out(&self, held: &mut Held) -> Result<(), JsValue> {
        if held.bytes.is_empty() {
            return Ok(());
        }
        write_run(&self.part, &mut held.len, &self.to, held.at, &held.bytes)?;
        held.at += held.bytes.len() as u64;
        held.bytes.clear();
        Ok(())
    }
}

impl Drop for Batched {
    fn drop(&mut self) {
        // Kept for a resume. A browser that refuses it now loses only that.
        let _ = self.flush();
    }
}

/// A file that is written in order.
struct Writing {
    part: Arc<Batched>,
    at: u64,
    item: Item,
    to: Arc<Delivery>,
}

impl ItemWriter for Writing {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let (part, to, at) = (self.part.clone(), self.to.clone(), self.at);
        let known = self.item.size.is_some();
        self.at += bytes.len() as u64;
        Box::pin(async move {
            let len = bytes.len() as u64;
            if !known {
                spend(&to.left, len).ok_or(FailReason::TooLarge)?;
            }
            part.write(at, &bytes).map_err(|e| reason(&e))
        })
    }

    fn commit(self: Box<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        Box::pin(async move { self.to.finish(&self.item, &self.part, intent).await })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move { drop(self) })
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        self.part.drop_held();
        Box::pin(async move { self.to.forget(&self.item).await })
    }
}

/// Outboard pairs wait in memory until this many accumulate (64 KiB, ~16 MiB of file).
const TREE_BATCH: usize = 1024;
/// Flush buffered outboard pairs once no new pairs arrive for this long, so a
/// reload or crash during a stalled transfer keeps them for resume.
const TREE_WAIT: Duration = Duration::from_millis(150);

/// A file whose parts come in any order, and its outboard.
struct Parts(Arc<PartsOf>);

struct TreeState {
    /// Opened `.tree` file in OPFS, created lazily only when pairs are flushed.
    part: Option<Lease>,
    /// Known length of the `.tree` file on disk.
    len: u64,
    /// Buffered outboard pairs sorted by byte offset so flushes coalesce runs.
    pending: BTreeMap<u64, [u8; PAIR]>,
    /// Incremented on each batch of pairs added, for idle-flush debouncing.
    generation: u64,
    /// An idle flush task is already scheduled.
    due: bool,
    /// Set on commit or discard so `Drop` never flushes unneeded pairs.
    closed: bool,
}

impl TreeState {
    fn new(part: Option<Lease>, len: u64) -> Self {
        Self {
            part,
            len,
            pending: BTreeMap::new(),
            generation: 0,
            due: false,
            closed: false,
        }
    }
}

struct PartsOf {
    file: Arc<Batched>,
    tree: tokio::sync::Mutex<TreeState>,
    item: Item,
    to: Arc<Delivery>,
}

/// Writes `bytes` at `at`, tracking `len` in memory so `getSize` is not called
/// on every write: a write into a hole takes no more room.
fn write_run(
    part: &Part,
    len: &mut u64,
    to: &Delivery,
    at: u64,
    bytes: &[u8],
) -> Result<(), JsValue> {
    part.write(at as f64, bytes)?;
    let end = at + bytes.len() as u64;
    let grew = end.saturating_sub(*len);
    *len = (*len).max(end);
    to.wrote(grew);
    Ok(())
}

/// Writes every buffered pair in `pending` to `part` in sorted contiguous runs.
/// On error, any runs already written are removed from `pending`.
fn flush_pairs(
    part: &Part,
    len: &mut u64,
    to: &Delivery,
    pending: &mut BTreeMap<u64, [u8; PAIR]>,
) -> Result<(), JsValue> {
    if pending.is_empty() {
        return Ok(());
    }
    let mut buf = Vec::new();
    let mut run_start = 0u64;
    let mut run_end = 0u64;
    let mut flushed_to = None;
    let mut result = Ok(());
    for (&at, pair) in pending.iter() {
        if !buf.is_empty() && at != run_end {
            if let Err(error) = write_run(part, len, to, run_start, &buf) {
                result = Err(error);
                break;
            }
            flushed_to = Some(run_end);
            buf.clear();
        }
        if buf.is_empty() {
            run_start = at;
        }
        buf.extend_from_slice(pair);
        run_end = at + PAIR as u64;
    }
    if result.is_ok() && !buf.is_empty() {
        result = write_run(part, len, to, run_start, &buf);
        if result.is_ok() {
            pending.clear();
            return Ok(());
        }
    }
    if let Some(end) = flushed_to {
        pending.retain(|&at, _| at >= end);
    }
    result
}

impl PartsOf {
    async fn flush_tree_locked(&self, state: &mut TreeState) -> Result<(), JsValue> {
        if state.pending.is_empty() {
            return Ok(());
        }
        if state.part.is_none() {
            let name = format!("{}.tree", self.to.name(&self.item));
            state.part = self.to.open(&name, true).await?;
            if let Some(part) = &state.part {
                state.len = part.size()? as u64;
            }
        }
        let part = state.part.as_ref().ok_or("it was not made")?;
        flush_pairs(part, &mut state.len, &self.to, &mut state.pending)
    }

    async fn discard_tree(&self) {
        let mut state = self.tree.lock().await;
        state.closed = true;
        state.pending.clear();
        state.part = None;
    }

    async fn write(self: &Arc<Self>, at: u64, bytes: &[u8], pairs: &[Pair]) -> Result<(), JsValue> {
        self.file.write(at, bytes)?;
        if pairs.is_empty() {
            return Ok(());
        }
        let mut state = self.tree.lock().await;
        for &(offset, pair) in pairs {
            state.pending.insert(offset, pair);
        }
        state.generation = state.generation.wrapping_add(1);
        if state.pending.len() >= TREE_BATCH {
            return self.flush_tree_locked(&mut state).await;
        }
        if !state.due {
            state.due = true;
            let expected = state.generation;
            let this = Arc::downgrade(self);
            wasm_bindgen_futures::spawn_local(async move {
                let mut expected = expected;
                loop {
                    n0_future::time::sleep(TREE_WAIT).await;
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    let mut state = this.tree.lock().await;
                    if state.closed || state.pending.is_empty() {
                        state.due = false;
                        return;
                    }
                    if state.generation != expected {
                        expected = state.generation;
                        continue;
                    }
                    state.due = false;
                    let _ = this.flush_tree_locked(&mut state).await;
                    return;
                }
            });
        }
        Ok(())
    }
}

impl Drop for PartsOf {
    fn drop(&mut self) {
        let state = self.tree.get_mut();
        if state.closed || state.pending.is_empty() {
            return;
        }
        if let Some(part) = &state.part {
            let _ = flush_pairs(part, &mut state.len, &self.to, &mut state.pending);
            return;
        }
        let mut pending = std::mem::take(&mut state.pending);
        let to = self.to.clone();
        let name = format!("{}.tree", to.name(&self.item));
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(Some(part)) = to.open(&name, true).await {
                let mut len = part.size().map_or(0, |s| s as u64);
                let _ = flush_pairs(&part, &mut len, &to, &mut pending);
            }
        });
    }
}

impl PartReader for Parts {
    fn read(&self, from: Stored, at: u64, len: usize) -> BoxFuture<std::io::Result<Bytes>> {
        let this = self.0.clone();
        Box::pin(async move {
            let read = match from {
                Stored::File => this
                    .file
                    .flush()
                    .and_then(|()| this.file.part.read(at as f64, len)),
                Stored::Outboard => {
                    let mut state = this.tree.lock().await;
                    match this.flush_tree_locked(&mut state).await {
                        Ok(()) => match &state.part {
                            Some(tree) => tree.read(at as f64, len),
                            None => Ok(Vec::new()),
                        },
                        Err(error) => Err(error),
                    }
                }
            };
            let read = read.map_err(|e| std::io::Error::other(text(&e)))?;
            Ok(read.into())
        })
    }
}

impl PartWriter for Parts {
    fn write(&self, at: u64, bytes: Bytes, pairs: Vec<Pair>) -> BoxFuture<Result<(), FailReason>> {
        let this = self.0.clone();
        Box::pin(async move {
            let written = this.write(at, &bytes, &pairs).await;
            written.map_err(|e| reason(&e))
        })
    }

    fn commit(self: Arc<Self>, intent: Intent) -> BoxFuture<ItemResult> {
        let this = self.0.clone();
        Box::pin(async move {
            this.discard_tree().await;
            this.to.finish(&this.item, &this.file, intent).await
        })
    }

    fn discard(self: Arc<Self>) -> BoxFuture<()> {
        let this = self.0.clone();
        this.file.drop_held();
        Box::pin(async move {
            this.discard_tree().await;
            this.to.forget(&this.item).await
        })
    }
}

// --- The browser's downloads ---

struct HandedOn {
    store: Arc<SendWrapper<Store>>,
    left: Arc<Mutex<Option<u64>>>,
}

impl Destination for HandedOn {
    fn prepare(&self, items: &[Item]) -> BoxFuture<Result<(), DeclineReason>> {
        let fits = admit(items, &self.left);
        Box::pin(async move { fits })
    }

    fn partial(&self, _: &Item) -> BoxFuture<Option<(u64, SourceReader)>> {
        Box::pin(async { None })
    }

    fn open(&self, item: &Item, _: u64) -> BoxFuture<Result<Box<dyn ItemWriter>, FailReason>> {
        let (store, left, item) = (self.store.clone(), self.left.clone(), item.clone());
        Box::pin(async move {
            let about = json!({ "path": item.path.as_deref().map(visible), "size": item.size, "type": item.mime });
            let download = store.download(&about.to_string()).await;
            let download = download.map_err(|e| reason(&e))?.unchecked_into();
            let writer: Box<dyn ItemWriter> = Box::new(HandingOn {
                download: Arc::new(Ongoing(SendWrapper::new(download))),
                held: None,
                left,
                item,
            });
            Ok(writer)
        })
    }

    fn dir(&self, item: &Item) -> BoxFuture<ItemResult> {
        // There are no downloads of empty folders.
        let result = ItemResult::new(&item.id, Status::Skipped);
        Box::pin(async { result })
    }

    fn text(&self, item: &Item) -> BoxFuture<ItemResult> {
        let result = ItemResult::failed(&item.id, FailReason::NotSaved);
        Box::pin(async { result })
    }

    fn discard_partials(&self) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

/// A download that is not whole fails as soon as nobody feeds it any more.
struct Ongoing(SendWrapper<Download>);

impl Drop for Ongoing {
    fn drop(&mut self) {
        // Does nothing to one that was closed.
        self.0.abort();
    }
}

struct HandingOn {
    download: Arc<Ongoing>,
    /// The last bytes wait until the file was checked: a download that has them
    /// all looks whole.
    held: Option<Bytes>,
    left: Arc<Mutex<Option<u64>>>,
    item: Item,
}

impl ItemWriter for HandingOn {
    fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
        let known = self.item.size.is_some();
        let fits = known || spend(&self.left, bytes.len() as u64).is_some();
        let (download, ready) = (self.download.clone(), self.held.replace(bytes));
        Box::pin(async move {
            if !fits {
                return Err(FailReason::TooLarge);
            }
            if let Some(ready) = ready {
                let written = download.0.write(ready.into()).await;
                written.map_err(|e| reason(&e))?;
            }
            Ok(())
        })
    }

    fn commit(mut self: Box<Self>, _: Intent) -> BoxFuture<ItemResult> {
        Box::pin(async move {
            let last = async {
                if let Some(last) = self.held.take() {
                    self.download.0.write(last.into()).await?;
                }
                self.download.0.close().await
            };
            match last.await {
                Ok(()) => ItemResult::new(&self.item.id, Status::Received),
                Err(error) => ItemResult::failed(&self.item.id, reason(&error)),
            }
        })
    }

    fn keep(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move { drop(self) })
    }

    fn discard(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move { drop(self) })
    }
}
