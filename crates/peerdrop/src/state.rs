//! What a peer keeps between connections: the tokens it issued (`token.rs`)
//! and how deliveries ended (`delivery.rs`), in a small key-value store.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::delivery::Held;

#[derive(Debug, Clone, thiserror::Error)]
#[error("the saved state could not be read or written: {0}")]
pub struct StateError(pub String);

impl StateError {
    pub fn new(error: impl std::fmt::Display) -> Self {
        Self(error.to_string())
    }

    /// Whether another process held the store for longer than
    /// [`Files::wait_at_most`] allows. Nothing was changed.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.0 == LOCKED
    }
}

const LOCKED: &str = "another program holds the lock of this store";

pub type Result<T> = std::result::Result<T, StateError>;

/// The turn at one delivery, until it is dropped. See [`Storage::run`].
pub type Running = Box<dyn std::any::Any + Send + Sync>;

/// Where state lives. A `save` must be on disk before it returns: the
/// protocol answers peers on the strength of it. Keys are letters, digits and
/// `-`. Values hold token secrets, so keep them where only their user can read.
pub trait Storage: Send + Sync + 'static {
    /// Private directory for sealed uploads, exclusively owned by this store.
    /// Without one the peer may reserve room but never accepts an upload.
    #[cfg(feature = "unstable-hold")]
    fn hold_directory(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// Recheck the contents of an already published browser file after restart.
    #[cfg(target_family = "wasm")]
    fn published_digest(&self, _name: String) -> n0_future::boxed::BoxFuture<Option<blake3::Hash>> {
        Box::pin(async { None })
    }
    fn load(&self, key: &str) -> Result<Option<String>>;
    fn save(&self, key: &str, value: &str) -> Result<()>;
    /// Adds a line break and `line` to a value, on disk like a `save`. A crash
    /// may leave a part of the line. Give it an own way that does not write
    /// the whole value again: a large delivery adds a line every second.
    fn append(&self, key: &str, line: &str) -> Result<()> {
        let mut value = self.load(key)?.unwrap_or_default();
        value.push('\n');
        value.push_str(line);
        self.save(key, &value)
    }
    /// Adds `line` as a new line to a value, creating it if it does not exist,
    /// on disk like a `save`. A crash may leave a part of the line.
    fn append_or_create(&self, key: &str, line: &str) -> Result<()> {
        self.append(key, line)
            .or_else(|error| match self.load(key)? {
                None => self.save(key, line),
                Some(_) => Err(error),
            })
    }
    fn remove(&self, key: &str) -> Result<()>;
    /// Keeps every other process that uses this store out, until what it
    /// returns is dropped. Held for a moment, while a record is read, changed
    /// and written. A store that several processes open has to do this, or one
    /// change can undo another, a spoken code gets more than its three guesses
    /// (v2 §11.2), and two devices get paired under one name (v2 §11.3).
    /// By default nothing is locked, so use just one [`State`] for that store.
    /// A store that wraps another one has to pass this on, or it gets that
    /// default. Called again before the first is dropped, it may wait for ever.
    fn exclusive(&self) -> Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }
    /// Takes the turn at one delivery from every process that uses this store,
    /// until what it returns is dropped, or the process dies. `None`: another
    /// one has it now, so ask again a little later. It must not wait. `key` is
    /// one that [`save`](Self::save) takes. A store that several processes open
    /// has to do this, or a retry that reaches a second one writes to the same
    /// files as the attempt that still runs in the first (v2 §9.4).
    /// By default nothing is locked, so use just one [`State`] for that store.
    /// A store that wraps another one has to pass this on, and
    /// [`is_running`](Self::is_running) too, or it gets that default.
    fn run(&self, _key: &str) -> Result<Option<Running>> {
        Ok(Some(Box::new(())))
    }
    /// Whether anybody has the turn that [`run`](Self::run) gives. A look, which
    /// leaves nothing behind.
    fn is_running(&self, _key: &str) -> Result<bool> {
        Ok(false)
    }
    /// The folder on a local drive that holds this store. Receive grants keep
    /// their locks between processes there, and never save a file into it. A
    /// store with one has to lock in [`exclusive`](Self::exclusive) too.
    /// Without one there are no grants.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    fn directory(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// Every key that starts with `prefix`.
    fn list(&self, prefix: &str) -> Result<Vec<String>>;
}

/// State that ends with the process: tests, and apps that remember nothing.
#[derive(Debug, Default)]
pub struct Memory(Mutex<BTreeMap<String, String>>);

impl Storage for Memory {
    fn load(&self, key: &str) -> Result<Option<String>> {
        Ok(lock(&self.0).get(key).cloned())
    }

    fn save(&self, key: &str, value: &str) -> Result<()> {
        lock(&self.0).insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn append(&self, key: &str, line: &str) -> Result<()> {
        let mut values = lock(&self.0);
        let value = values.entry(key.to_owned()).or_default();
        value.push('\n');
        value.push_str(line);
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<()> {
        lock(&self.0).remove(key);
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let keys = lock(&self.0);
        Ok(keys
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}

/// One file per key, in a folder only this user can read.
///
/// Several processes may open one folder, on a drive that has file locks. Some
/// network drives have none. There every lock seems free, so one process has to
/// answer for the store.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
pub struct Files(std::path::PathBuf, Option<std::time::Duration>);

/// How old a half-written value is when no process can still be writing it.
#[cfg(not(target_family = "wasm"))]
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(60 * 60);

#[cfg(not(target_family = "wasm"))]
impl Files {
    /// Makes the folder if it isn't there, and clears what a crash left
    /// half-written.
    pub fn open(dir: impl Into<std::path::PathBuf>) -> Result<Self> {
        let files = Self(dir.into(), None);
        crate::owner_only::create_dir(&files.0).map_err(StateError::new)?;
        let entries = std::fs::read_dir(&files.0).map_err(StateError::new)?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let turn = name.strip_prefix("turn-");
            let turn = turn.and_then(|name| name.strip_suffix(".lock"));
            if turn.is_none() && !name.ends_with(".tmp") {
                continue;
            }
            let written = entry.metadata().and_then(|m| m.modified());
            let age = written.ok().and_then(|at| at.elapsed().ok());
            if !age.is_some_and(|age| age > ABANDONED) {
                continue;
            }
            match turn {
                // A long transfer has an old one too. Only a free one goes.
                Some(key) => drop(files.run(key)),
                None => drop(std::fs::remove_file(entry.path())),
            }
        }
        Ok(files)
    }

    /// Gives up on the lock of this store after `time`, with an error that
    /// [`StateError::is_locked`] tells. Another program can hold it for as long
    /// as it likes, such as one that is suspended. Without this, a change waits
    /// for ever.
    #[must_use]
    pub fn wait_at_most(self, time: std::time::Duration) -> Self {
        Self(self.0, Some(time))
    }

    fn path(&self, key: &str) -> Result<std::path::PathBuf> {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if key.is_empty() || !key.bytes().all(plain) {
            return Err(StateError(format!("bad key {key:?}")));
        }
        Ok(self.0.join(format!("{key}.json")))
    }

    /// The lock of a delivery. `None`: it is about to be deleted.
    fn open_turn(path: &std::path::Path, create: bool) -> std::io::Result<Option<std::fs::File>> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(create).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ and FILE_SHARE_WRITE: nobody can delete it while
            // somebody has it open.
            options.share_mode(1 | 2);
        }
        match options.open(path) {
            // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
            #[cfg(windows)]
            Err(error) if matches!(error.raw_os_error(), Some(5 | 32)) => Ok(None),
            file => file.map(Some),
        }
    }
}

/// The locked file of a delivery that runs. It goes with its lock, or offers
/// with ever new ids would fill the folder.
#[cfg(not(target_family = "wasm"))]
struct Turn {
    path: std::path::PathBuf,
    file: Option<std::fs::File>,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Turn {
    fn drop(&mut self) {
        // Windows deletes it only if nobody has it open, so nobody has its lock.
        #[cfg(windows)]
        self.file.take();
        // Elsewhere that works always, so only while it is still locked: who
        // opened it before finds that it has no name any more.
        let _ = std::fs::remove_file(&self.path);
        self.file.take();
    }
}

/// Whether `path` still leads to `file`.
#[cfg(unix)]
fn has_its_name(file: &std::fs::File, path: &std::path::Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let ours = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(there) => Ok((there.dev(), there.ino()) == (ours.dev(), ours.ino())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// False if somebody else holds it, which can be only without `wait`.
#[cfg(windows)]
fn lock_file(file: &std::fs::File, wait: bool) -> std::io::Result<bool> {
    let locked = match wait {
        true => file.lock(),
        false => match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
            Ok(()) => Ok(()),
        },
    };
    match locked {
        // shortcut: some network drives have no locks, so there one process
        // has to answer for a store; refuse them if that ever hurts.
        // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_CALL_NOT_IMPLEMENTED
        Err(error) if matches!(error.raw_os_error(), Some(1 | 50 | 120)) => Ok(true),
        locked => locked.map(|()| true),
    }
}

/// `File::lock` does not know every Unix, such as Android. False if somebody
/// else holds it, which can be only without `wait`.
#[cfg(unix)]
fn lock_file(file: &std::fs::File, wait: bool) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    let how = match wait {
        true => libc::LOCK_EX,
        false => libc::LOCK_EX | libc::LOCK_NB,
    };
    loop {
        // SAFETY: the descriptor stays open for the call.
        if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::EWOULDBLOCK) => return Ok(false),
            // shortcut: some network drives have no locks, so there one process
            // has to answer for a store; refuse them if that ever hurts.
            Some(libc::ENOLCK | libc::ENOSYS | libc::EOPNOTSUPP) => return Ok(true),
            _ => return Err(error),
        }
    }
}

#[cfg(all(
    any(feature = "unstable-hold", feature = "unstable-receive-grants"),
    not(target_family = "wasm")
))]
pub(crate) fn lock_file_in(dir: &std::path::Path, name: &str) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    let file = options.write(true).create(true).truncate(false);
    file.open(dir.join(name)).map_err(StateError::new)
}

/// The lock of one thing that runs, in any process, or `None` if somebody holds
/// it. An error on a drive without locks. The system lets go of it after a
/// crash. Its file may go only once nobody opens that name again: one that is
/// removed and made anew locks nobody out.
#[cfg(all(
    any(feature = "unstable-hold", feature = "unstable-receive-grants"),
    not(target_family = "wasm")
))]
pub(crate) fn slot(dir: &std::path::Path, key: &str) -> Result<Option<std::fs::File>> {
    let file = lock_file_in(dir, &format!("{key}.lock"))?;
    #[cfg(windows)]
    let locked = match file.try_lock() {
        Ok(()) => true,
        Err(std::fs::TryLockError::WouldBlock) => false,
        Err(std::fs::TryLockError::Error(error)) => return Err(StateError::new(error)),
    };
    // `File::try_lock` is this, but does not know every Unix, such as Android.
    #[cfg(unix)]
    let locked = {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor stays open for the call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break true;
            }
            let error = std::io::Error::last_os_error();
            match error.kind() {
                std::io::ErrorKind::Interrupted => {}
                std::io::ErrorKind::WouldBlock => break false,
                _ => return Err(StateError::new(error)),
            }
        }
    };
    Ok(locked.then_some(file))
}

#[cfg(not(target_family = "wasm"))]
impl Storage for Files {
    #[cfg(feature = "unstable-hold")]
    fn hold_directory(&self) -> Option<std::path::PathBuf> {
        Some(self.0.join("uploads"))
    }

    #[cfg(feature = "unstable-receive-grants")]
    fn directory(&self) -> Option<std::path::PathBuf> {
        Some(self.0.clone())
    }

    fn exclusive(&self) -> Result<Box<dyn std::any::Any>> {
        let mut options = std::fs::OpenOptions::new();
        // Always this one file: one that is replaced locks nobody out.
        let file = options.write(true).create(true).truncate(false);
        let file = file.open(self.0.join("lock")).map_err(StateError::new)?;
        // The system lets go of it when the file is closed, also after a crash.
        let start = std::time::Instant::now();
        while !lock_file(&file, self.1.is_none()).map_err(StateError::new)? {
            if self.1.is_some_and(|most| start.elapsed() >= most) {
                return Err(StateError::new(LOCKED));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(Box::new(file))
    }

    fn run(&self, key: &str) -> Result<Option<Running>> {
        let path = self.path(&format!("turn-{key}"))?.with_extension("lock");
        let take = || {
            let Some(file) = Self::open_turn(&path, true)? else {
                return Ok(None);
            };
            if !lock_file(&file, false)? {
                return Ok(None);
            }
            #[cfg(unix)]
            if !has_its_name(&file, &path)? {
                return Ok(None);
            }
            Ok(Some(file))
        };
        let file = take().map_err(|e: std::io::Error| StateError::new(e))?;
        Ok(file.map(|file| {
            let file = Some(file);
            Box::new(Turn { path, file }) as Running
        }))
    }

    fn is_running(&self, key: &str) -> Result<bool> {
        let path = self.path(&format!("turn-{key}"))?.with_extension("lock");
        match Self::open_turn(&path, false) {
            Ok(Some(file)) => lock_file(&file, false)
                .map(|free| !free)
                .map_err(StateError::new),
            Ok(None) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(StateError::new(error)),
        }
    }

    fn load(&self, key: &str) -> Result<Option<String>> {
        match std::fs::read(self.path(key)?) {
            // A crash can cut an appended line within a letter.
            Ok(value) => Ok(Some(String::from_utf8_lossy(&value).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StateError::new(e)),
        }
    }

    fn save(&self, key: &str, value: &str) -> Result<()> {
        let path = self.path(key)?;
        // Another process may save the same key: each writes its own file.
        let name = format!("{key}.{}.tmp", crate::token::new_id());
        let temporary = self.0.join(name);
        let write = || {
            use std::io::Write;
            let mut file = crate::owner_only::create_file(&temporary)?;
            file.write_all(value.as_bytes())?;
            // On disk before the rename, or a power cut can leave it empty.
            file.sync_all()?;
            std::fs::rename(&temporary, &path)?;
            // And the new name too.
            #[cfg(unix)]
            std::fs::File::open(&self.0)?.sync_all()?;
            Ok(())
        };
        write().map_err(|e: std::io::Error| {
            let _ = std::fs::remove_file(&temporary);
            StateError::new(e)
        })
    }

    fn append(&self, key: &str, line: &str) -> Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new();
        let file = file.append(true).open(self.path(key)?);
        let mut file = file.map_err(StateError::new)?;
        let written = file.write_all(format!("\n{line}").as_bytes());
        written
            .and_then(|()| file.sync_data())
            .map_err(StateError::new)
    }

    fn append_or_create(&self, key: &str, line: &str) -> Result<()> {
        use std::io::Write;
        let path = self.path(key)?;
        let append = || -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
            file.write_all(format!("\n{line}").as_bytes())?;
            file.sync_data()
        };
        match append() {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match crate::owner_only::create_file(&path) {
                    Ok(mut file) => {
                        let mut write = || -> std::io::Result<()> {
                            file.write_all(line.as_bytes())?;
                            file.sync_data()?;
                            #[cfg(unix)]
                            std::fs::File::open(&self.0)?.sync_all()?;
                            Ok(())
                        };
                        write().map_err(StateError::new)
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        append().map_err(StateError::new)
                    }
                    Err(e) => Err(StateError::new(e)),
                }
            }
            Err(e) => Err(StateError::new(e)),
        }
    }

    fn remove(&self, key: &str) -> Result<()> {
        match std::fs::remove_file(self.path(key)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(StateError::new(e)),
            _ => Ok(()),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut keys = Vec::new();
        for entry in std::fs::read_dir(&self.0).map_err(StateError::new)? {
            let name = entry.map_err(StateError::new)?.file_name();
            let key = name.to_str().and_then(|n| n.strip_suffix(".json"));
            keys.extend(key.filter(|k| k.starts_with(prefix)).map(str::to_owned));
        }
        Ok(keys)
    }
}

/// A peer's memory, shared by all its connections.
///
/// Other processes may open the same [`Files`], for example to pair or revoke a
/// token. Use one `State` to accept offers and fetches with limited tokens or
/// tokens bound to their first peer. Two can exceed a limit or admit different
/// first peers if they accept at the same time.
/// One attempt at a delivery runs at a time in all of them ([`Storage::run`]):
/// a retry that reaches another process waits, or is told `busy`.
///
/// [`unpair`](Self::unpair), [`import_paired`](Self::import_paired),
/// [`open_code`](Self::open_code) and [`close_codes`](Self::close_codes) take
/// the store lock ([`Storage::exclusive`]). [`Node::pair`](crate::Node::pair)
/// takes it when using a code. [`Pairing::confirm`](crate::v2::Pairing::confirm)
/// and the answering [`Server`](crate::Server) take it when saving a pairing.
/// Keep these calls off the user interface thread. Without [`Files::wait_at_most`]
/// they can block until the other process releases the lock.
pub struct State {
    storage: Arc<dyn Storage>,
    /// The deliveries an attempt is running for (§3.7).
    pub(crate) running: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The attempt that has each turn, which its files on their way keep.
    pub(crate) attempts: Mutex<HashMap<String, std::sync::Weak<crate::delivery::Attempt>>>,
    /// What is promised of each token to deliveries that are not accepted yet
    /// (§3.4). Whoever counts or binds a token holds this meanwhile.
    ///
    /// shortcut: it holds off this process only, so one process answers for a
    /// store; lock the store itself if several ever have to.
    pub(crate) reserved: Mutex<HashMap<String, Vec<Held>>>,
    /// Held by each paged offer, which can be large (v2 §6.5).
    pub(crate) manifests: Arc<tokio::sync::Semaphore>,
    /// Held as well by those of strangers, so that some places stay free.
    pub(crate) manifests_of_strangers: tokio::sync::Semaphore,
    /// Bytes of pages that strangers' offers keep together, and the most they
    /// may.
    pub(crate) pages_of_strangers: Mutex<usize>,
    pub(crate) most_pages_of_strangers: usize,
    /// Held while a guess at a spoken code is counted (v2 §11.2). In it are
    /// the codes whose password is not made yet, by slot.
    pub(crate) codes: Arc<Mutex<crate::v2::Making>>,
    /// Held while it changes who is paired (v2 §11.3), or what depends on that
    /// (v2 §11.11). Take it with [`alone`](State::alone).
    pub(crate) peers: Mutex<()>,
    /// One look at a receive grant at a time. They take turns at the lock anyway,
    /// and each that waits for it holds a thread.
    #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
    pub(crate) grant_looks: Arc<tokio::sync::Semaphore>,
    #[cfg(feature = "unstable-hold")]
    pub(crate) sealing: Mutex<std::collections::HashSet<String>>,
    /// Senders that this holder's person does not know (v2 §11.11).
    #[cfg(feature = "unstable-hold")]
    pub(crate) strangers: Mutex<crate::v2::hold::Strangers>,
    #[cfg(feature = "unstable-hold")]
    pub(crate) uploads: Mutex<crate::v2::hold::Uploads>,
    /// When it last looked for placements to forget.
    #[cfg(feature = "unstable-hold")]
    pub(crate) forgot_ms: Mutex<u64>,
    #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
    pub(crate) pickups: Mutex<crate::v2::hold::Pickups>,
}

/// How many paged offers may run at once, and how many of them for strangers.
const MANIFESTS: usize = 8;
const MANIFESTS_OF_STRANGERS: usize = 4;
/// The largest offer of one stranger fits, but not those of several.
const PAGES_OF_STRANGERS: usize = 128 << 20;

fn most_pages_of_strangers() -> usize {
    // Only debug builds listen, so that a test needs no such offers.
    #[cfg(debug_assertions)]
    if let Ok(bytes) = std::env::var("PEERDROP_TEST_STRANGER_PAGES") {
        return bytes
            .parse()
            .expect("PEERDROP_TEST_STRANGER_PAGES is in bytes");
    }
    PAGES_OF_STRANGERS
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("State")
    }
}

impl State {
    pub fn new(storage: impl Storage) -> Self {
        let state = Self {
            storage: Arc::new(storage),
            running: Mutex::default(),
            attempts: Mutex::default(),
            reserved: Mutex::default(),
            manifests: Arc::new(tokio::sync::Semaphore::new(MANIFESTS)),
            manifests_of_strangers: tokio::sync::Semaphore::new(MANIFESTS_OF_STRANGERS),
            pages_of_strangers: Mutex::default(),
            most_pages_of_strangers: most_pages_of_strangers(),
            codes: Arc::default(),
            peers: Mutex::default(),
            #[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
            grant_looks: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(feature = "unstable-hold")]
            sealing: Mutex::default(),
            #[cfg(feature = "unstable-hold")]
            strangers: Mutex::default(),
            #[cfg(feature = "unstable-hold")]
            uploads: Mutex::default(),
            #[cfg(feature = "unstable-hold")]
            forgot_ms: Mutex::default(),
            #[cfg(all(feature = "unstable-hold", not(target_family = "wasm")))]
            pickups: Mutex::default(),
        };
        // They hold names, so they go also if no large offer ever comes again.
        let _ = crate::v2::prune_manifests(&state);
        state
    }

    pub(crate) fn storage(&self) -> &dyn Storage {
        &*self.storage
    }

    /// Holds off every other task and process that changes who is paired or what
    /// depends on that. Never across an `await` or a question to the app.
    pub(crate) fn alone(&self) -> Result<(Box<dyn std::any::Any>, MutexGuard<'_, ()>)> {
        let ours = lock(&self.peers);
        Ok((self.storage.exclusive()?, ours))
    }

    /// The same store, for work that outlives a borrow of this state.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn shared_storage(&self) -> Arc<dyn Storage> {
        self.storage.clone()
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(json) = self.storage.load(key)? else {
            return Ok(None);
        };
        serde_json::from_str(&json)
            .map(Some)
            .map_err(StateError::new)
    }

    pub(crate) fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value).map_err(StateError::new)?;
        self.storage.save(key, &json)
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn a_change_gives_up_on_a_lock_that_somebody_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let other = Files::open(dir.path()).unwrap();
        let held = other.exclusive().unwrap();
        let time = std::time::Duration::from_millis(50);
        let files = Files::open(dir.path()).unwrap().wait_at_most(time);
        let start = std::time::Instant::now();
        assert!(files.exclusive().unwrap_err().is_locked());
        assert!(start.elapsed() >= time);
        drop(held);
        files.exclusive().unwrap();
    }

    /// Only the system's own view counts: each look is an open file of its own,
    /// as another process has it.
    #[test]
    fn a_delivery_runs_once_among_all_who_open_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (
            Files::open(dir.path()).unwrap(),
            Files::open(dir.path()).unwrap(),
        );
        let path = dir.path().join("turn-got-a.lock");
        assert!(!one.is_running("got-a").unwrap());
        assert!(!path.exists(), "a look makes nothing");
        let turn = one.run("got-a").unwrap().unwrap();
        assert!(two.run("got-a").unwrap().is_none());
        assert!(two.is_running("got-a").unwrap() && one.is_running("got-a").unwrap());
        drop(two.run("got-b").unwrap().unwrap());
        drop(turn);
        assert!(!path.exists() && !two.is_running("got-a").unwrap());
        // What a crash leaves is free, and a look lets it be.
        std::fs::write(&path, "").unwrap();
        assert!(!two.is_running("got-a").unwrap() && path.exists());
        drop(two.run("got-a").unwrap().unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn an_old_lock_file_goes_unless_its_delivery_runs() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path()).unwrap();
        let [free, held, new] =
            ["free", "held", "new"].map(|key| dir.path().join(format!("turn-{key}.lock")));
        std::fs::write(&free, "").unwrap();
        std::fs::write(&new, "").unwrap();
        let turn = files.run("held").unwrap().unwrap();
        let old = std::time::SystemTime::now() - 2 * ABANDONED;
        for path in [&free, &held] {
            let file = Files::open_turn(path, false).unwrap().unwrap();
            file.set_modified(old).unwrap();
        }
        let again = Files::open(dir.path()).unwrap();
        assert!(!free.exists() && held.exists() && new.exists());
        assert!(again.run("held").unwrap().is_none());
        drop(turn);
        assert!(!held.exists());
    }

    /// One that ended deletes its file late, while the next one has the lock.
    #[cfg(windows)]
    #[test]
    fn nobody_deletes_the_lock_of_another() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path()).unwrap();
        let path = dir.path().join("turn-got-a.lock");
        let turn = files.run("got-a").unwrap().unwrap();
        std::fs::remove_file(&path).unwrap_err();
        drop(Turn {
            path: path.clone(),
            file: None,
        });
        assert!(files.run("got-a").unwrap().is_none());
        drop(turn);
        assert!(!path.exists());
    }

    /// Whoever opened the file before it was deleted locks one without a name.
    #[cfg(unix)]
    #[test]
    fn the_lock_of_a_deleted_file_is_no_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("turn-got-a.lock");
        let files = Files::open(dir.path()).unwrap();
        let turn = files.run("got-a").unwrap().unwrap();
        let early = Files::open_turn(&path, true).unwrap().unwrap();
        drop(turn);
        assert!(lock_file(&early, false).unwrap());
        assert!(!has_its_name(&early, &path).unwrap());
        let _next = files.run("got-a").unwrap().unwrap();
        assert!(!has_its_name(&early, &path).unwrap());
    }

    #[test]
    fn many_who_take_turns_are_never_two() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let dir = tempfile::tempdir().unwrap();
        let (inside, turns) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let files = Files::open(dir.path()).unwrap();
                    while turns.load(SeqCst) < 2000 {
                        let Some(turn) = files.run("got-a").unwrap() else {
                            continue;
                        };
                        assert_eq!(inside.fetch_add(1, SeqCst), 0);
                        turns.fetch_add(1, SeqCst);
                        std::thread::yield_now();
                        inside.fetch_sub(1, SeqCst);
                        drop(turn);
                    }
                });
            }
        });
    }

    #[test]
    fn what_a_crash_left_half_written_goes_once_it_is_old() {
        let dir = tempfile::tempdir().unwrap();
        Files::open(dir.path()).unwrap().save("kept", "1").unwrap();
        let [old, new] = ["got-1.a.tmp", "got-1.b.tmp"].map(|name| dir.path().join(name));
        for half in [&old, &new] {
            std::fs::write(half, "{").unwrap();
        }
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        let long_ago = std::time::SystemTime::now() - ABANDONED - ABANDONED;
        file.set_modified(long_ago).unwrap();
        drop(file);
        let files = Files::open(dir.path()).unwrap();
        assert!(!old.exists() && new.exists());
        assert_eq!(files.load("kept").unwrap().as_deref(), Some("1"));
    }

    #[test]
    fn append_or_create_makes_private_file_and_appends() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path()).unwrap();
        files.append_or_create("will-test", "first").unwrap();
        let path = dir.path().join("will-test.json");
        assert!(crate::owner_only::is_private(&path).unwrap());
        files.append_or_create("will-test", "second").unwrap();
        assert_eq!(
            files.load("will-test").unwrap().as_deref(),
            Some("first\nsecond")
        );
    }
}
