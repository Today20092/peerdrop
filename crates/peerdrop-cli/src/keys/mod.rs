//! The one owner of this home's secrets: the identity key, and the files that
//! hold the secrets of tokens and transfers.
//!
//! By default they are files as they always were. If the user chose so with
//! `keys move`, the identity key is in the system's store ([`system`]), and
//! those files are sealed with a key made from it. The file `key` then holds a
//! [`Marker`] in place of the key.
//!
//! An experiment: nobody outside the project has reviewed the sealing.

mod system;

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use data_encoding::BASE64;
use peerdrop::state::{Files, StateError, Storage};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, Salt};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use system::Refused;

use crate::home::{new_key, parse_key, write_key, write_new};
use crate::reply::{APPROVAL, Exit, Reply, Result};

/// The identity key, or a [`Marker`].
const KEY: &str = "key";
/// Held shared by every command, and alone by a move.
const LOCK: &str = "keys.lock";
/// There while a move is not finished: a [`Moving`].
const MOVING: &str = "keys.moving";

/// How long the store may take, and how long a person may.
const PATIENCE: Duration = Duration::from_secs(10);
const PATIENCE_WITH_A_PERSON: Duration = Duration::from_secs(120);

/// How long another command may take to write a new [`KEY`].
const WRITING: Duration = Duration::from_millis(500);

#[derive(Debug, clap::Subcommand)]
pub enum KeysCommand {
    /// Show where the identity key is
    ///
    /// Example: peerdrop keys status
    Status,
    /// Move the identity key into the system's store, or back
    ///
    /// An experiment: nobody outside the project has reviewed it. With `system`,
    /// the key goes to Windows Credential Manager, macOS Keychain or the Linux
    /// Secret Service, and the files with the secrets of tokens and transfers are
    /// sealed with it. Stop `serve` and every transfer first. After a crash,
    /// run it again.
    ///
    /// Example: peerdrop keys move --to files
    Move {
        /// Where the key goes
        #[arg(long, value_name = "PLACE")]
        to: Place,
        /// With `--to system`: go on, though a copy of this home will not hold
        /// the identity any more
        #[arg(long)]
        accept_no_backup: bool,
    },
    /// Let the system ask you to open its store
    ///
    /// Or to let this program in, after an update. No other command makes it ask. On macOS, choose "Always Allow".
    ///
    /// Example: peerdrop keys unlock
    Unlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Files,
    System,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::System => "system",
        }
    }
}

/// What the file `key` holds while the key itself is in the store. An older
/// version takes it for a damaged key and stops.
#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    store: Place,
    /// The name of the entry. Random, so that it tells nothing.
    entry: String,
    /// The id that belongs to the key.
    peer: String,
    /// The home that the entry was made for. A copy of it is somewhere else.
    folder: PathBuf,
}

/// A move that is on its way.
#[derive(Debug, Serialize, Deserialize)]
struct Moving {
    to: Place,
    entry: String,
    folder: PathBuf,
}

/// The system's store, or one in memory that a test breaks as it likes.
#[derive(Clone)]
pub enum Store {
    System,
    #[cfg(test)]
    Fake(Arc<std::sync::Mutex<tests::Fake>>),
}

impl Store {
    fn read(&self, entry: &str, ask: bool) -> system::Result<Option<Vec<u8>>> {
        let most = if ask {
            PATIENCE_WITH_A_PERSON
        } else {
            PATIENCE
        };
        self.within(most, entry, move |store, entry| match store {
            Self::System => system::read(entry, ask),
            #[cfg(test)]
            Self::Fake(fake) => tests::Fake::read(fake, entry),
        })
    }

    fn write(&self, entry: &str, key: &str) -> system::Result<()> {
        let key = key.to_owned();
        self.within(PATIENCE, entry, move |store, entry| match store {
            Self::System => system::write(entry, key.as_bytes()),
            #[cfg(test)]
            Self::Fake(fake) => tests::Fake::write(fake, entry, key.as_bytes()),
        })
    }

    fn delete(&self, entry: &str) -> system::Result<()> {
        self.within(PATIENCE, entry, |store, entry| match store {
            Self::System => system::delete(entry),
            #[cfg(test)]
            Self::Fake(fake) => tests::Fake::delete(fake, entry),
        })
    }

    /// `entry` is what has to open, or empty before there is one.
    fn unlock(&self, entry: &str) -> system::Result<()> {
        self.within(PATIENCE_WITH_A_PERSON, entry, |store, entry| match store {
            Self::System => system::unlock(entry),
            #[cfg(test)]
            Self::Fake(fake) => tests::Fake::unlock(fake, entry),
        })
    }

    /// On a thread of its own, which is left behind if the store never answers.
    fn within<T: Send + 'static>(
        &self,
        most: Duration,
        entry: &str,
        work: impl FnOnce(&Self, &str) -> system::Result<T> + Send + 'static,
    ) -> system::Result<T> {
        let (store, entry) = (self.clone(), entry.to_owned());
        // A tenth of it is enough for one in memory.
        #[cfg(test)]
        let most = match self {
            Self::System => most,
            Self::Fake(_) => most / 10,
        };
        let (tell, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || tell.send(work(&store, &entry)));
        heard.recv_timeout(most).unwrap_or(Err(Refused::Silent))
    }
}

impl From<Refused> for Reply {
    fn from(refused: Refused) -> Self {
        let why = match refused {
            Refused::Locked => {
                let message = "the system's store is locked, or does not let this program in. \
                               Nothing was changed. A person has to unlock it";
                return Self::fail(Exit::Failed, "key_store_locked", message)
                    .next_with("peerdrop keys unlock", &[APPROVAL]);
            }
            Refused::Unavailable(why) => why,
            Refused::Silent => "it did not answer".to_owned(),
        };
        let message = format!(
            "the system's store cannot be used here: {why}. It needs a session that this user \
             signed in to on this computer; one over SSH or a service may have none"
        );
        Self::fail(Exit::Failed, "key_store_unavailable", message).next("peerdrop keys status")
    }
}

/// The identity key while it is in the store, with what it seals.
struct Held {
    key: [u8; 32],
    cipher: LessSafeKey,
}

/// A sealed file. The bytes are a nonce, then the ciphertext and its tag.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    sealed: String,
}

impl Held {
    fn new(key: [u8; 32]) -> Self {
        // A key of its own, so that the identity key signs and nothing else.
        let base = Salt::new(HKDF_SHA256, b"peerdrop/home-seal/v1").extract(&key);
        let what = [b"files".as_slice()];
        let seals = base.expand(&what, &CHACHA20_POLY1305);
        let seals = seals.expect("the key of a cipher is short enough");
        let cipher = LessSafeKey::new(UnboundKey::from(seals));
        Self { key, cipher }
    }

    /// `name` is that of the file, with its folder. No other file opens as it.
    fn seal(&self, name: &str, plain: &[u8]) -> Vec<u8> {
        // Random and new for each write. After 2^32 of them two could be the
        // same, which no home gets to.
        let mut nonce = [0; NONCE_LEN];
        getrandom::fill(&mut nonce).expect("the system has randomness");
        let (mut text, whole) = (plain.to_vec(), Nonce::assume_unique_for_key(nonce));
        let done = self
            .cipher
            .seal_in_place_append_tag(whole, Aad::from(name), &mut text);
        done.expect("the file is not that large");
        let sealed = BASE64.encode(&[&nonce[..], &text].concat());
        serde_json::to_vec(&Sealed { sealed }).expect("it is a string")
    }

    fn open(&self, name: &str, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let wrong = || io::Error::new(io::ErrorKind::InvalidData, "not sealed by this home");
        let Sealed { sealed } = serde_json::from_slice(sealed).map_err(|_| wrong())?;
        let sealed = BASE64.decode(sealed.as_bytes()).map_err(|_| wrong())?;
        let (nonce, text) = sealed.split_at_checked(NONCE_LEN).ok_or_else(wrong)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| wrong())?;
        let mut text = text.to_vec();
        let plain = self.cipher.open_in_place(nonce, Aad::from(name), &mut text);
        Ok(plain.map_err(|_| wrong())?.to_vec())
    }
}

fn is_sealed(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Sealed>(bytes).is_ok()
}

/// The secrets of one home, for as long as a command uses them.
pub struct Keys {
    dir: PathBuf,
    /// `None`: the key is in its file, and nothing is sealed.
    held: Option<Held>,
    /// Keeps a move out. `None` on a disk that has no locks or cannot be written.
    _lock: Option<File>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keys")
    }
}

impl Keys {
    /// Gets the key from the store, if it is there. An error is final: it never
    /// falls back to a file, and never makes another identity.
    pub fn open(dir: &Path, store: &Store) -> Result<Self> {
        let lock = match lock_file(dir).map(|file| (file.try_lock_shared(), file)) {
            Ok((Err(TryLockError::WouldBlock), _)) => return Err(in_use("a `keys move`")),
            Ok((Ok(()), file)) => Some(file),
            // What worked before there was a lock still works.
            Ok((Err(TryLockError::Error(_)), _)) | Err(_) => None,
        };
        let marker = marker(dir)?;
        if let Some(moving) = read_json::<Moving>(&dir.join(MOVING))? {
            return Err(unfinished(moving.to));
        }
        let held = match marker {
            Some(marker) => Some(Held::new(fetch(store, &marker, false)?)),
            None => None,
        };
        Ok(Self {
            dir: dir.to_owned(),
            held,
            _lock: lock,
        })
    }

    /// Whether the key is in the system's store.
    pub fn in_store(&self) -> bool {
        self.held.is_some()
    }

    /// This machine's lasting identity, made on first use.
    pub fn identity(&self) -> Result<[u8; 32]> {
        match &self.held {
            Some(held) => Ok(held.key),
            None => key_file(&self.dir),
        }
    }

    /// What the file `path` of this home holds, or `None` if it is not there.
    pub fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(bytes) => self.opened(path, bytes).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn opened(&self, path: &Path, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        match &self.held {
            Some(held) => held.open(&name(path), &bytes),
            None => Ok(bytes),
        }
    }

    /// `bytes` as the file `path` has to hold them.
    pub fn sealed(&self, path: &Path, bytes: Vec<u8>) -> Vec<u8> {
        match &self.held {
            Some(held) => held.seal(&name(path), &bytes),
            None => bytes,
        }
    }
}

/// A home with its key in the system store uses [`Files`] with sealed tokens.
pub struct SealedState {
    pub files: Files,
    pub folder: PathBuf,
    pub keys: Arc<Keys>,
}

impl SealedState {
    fn secret(&self, key: &str) -> Option<PathBuf> {
        let secret = key.starts_with(TOKEN);
        secret.then(|| self.folder.join(format!("{key}.json")))
    }
}

impl Storage for SealedState {
    fn exclusive(&self) -> peerdrop::state::Result<Box<dyn std::any::Any>> {
        self.files.exclusive()
    }

    fn run(&self, key: &str) -> peerdrop::state::Result<Option<peerdrop::state::Running>> {
        self.files.run(key)
    }

    fn is_running(&self, key: &str) -> peerdrop::state::Result<bool> {
        self.files.is_running(key)
    }

    fn directory(&self) -> Option<PathBuf> {
        self.files.directory()
    }

    fn load(&self, key: &str) -> std::result::Result<Option<String>, StateError> {
        let value = self.files.load(key)?;
        let (Some(path), Some(value)) = (self.secret(key), &value) else {
            return Ok(value);
        };
        let plain = self.keys.opened(&path, value.clone().into_bytes());
        let plain = plain.map_err(StateError::new)?;
        String::from_utf8(plain).map(Some).map_err(StateError::new)
    }

    fn save(&self, key: &str, value: &str) -> std::result::Result<(), StateError> {
        let Some(path) = self.secret(key) else {
            return self.files.save(key, value);
        };
        let sealed = self.keys.sealed(&path, value.into());
        self.files.save(key, &String::from_utf8_lossy(&sealed))
    }

    // Nothing is ever added to a token.
    fn append(&self, key: &str, line: &str) -> std::result::Result<(), StateError> {
        self.files.append(key, line)
    }

    fn append_or_create(&self, key: &str, line: &str) -> std::result::Result<(), StateError> {
        self.files.append_or_create(key, line)
    }

    fn remove(&self, key: &str) -> std::result::Result<(), StateError> {
        self.files.remove(key)
    }

    fn list(&self, prefix: &str) -> std::result::Result<Vec<String>, StateError> {
        self.files.list(prefix)
    }
}

/// The files with secrets that are sealed, by folder and the start of their
/// name.
const TOKEN: &str = "token-";
const SECRETS: &[(&str, &str)] = &[("state", TOKEN), ("transfers", "t-")];

/// The files in these places that end with `end`.
fn files_in(dir: &Path, places: &[(&str, &str)], end: &str) -> io::Result<Vec<PathBuf>> {
    let mut all = Vec::new();
    for (folder, start) in places {
        let entries = match std::fs::read_dir(dir.join(folder)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(start) && name.ends_with(end) {
                all.push(entry.path());
            }
        }
    }
    Ok(all)
}

/// A file by its folder and name. In small letters, as some disks do not tell
/// `A` from `a`.
fn name(path: &Path) -> String {
    let part = |path: Option<&Path>| {
        let name = path.and_then(Path::file_name).unwrap_or_default();
        name.to_string_lossy().to_ascii_lowercase()
    };
    format!("{}/{}", part(path.parent()), part(Some(path)))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// What the file [`KEY`] holds.
enum KeyFile {
    Key([u8; 32]),
    Marker(Marker),
}

/// `None` if the file is not there. Another command may have made it and not
/// written it yet, so it is damaged only if it stays so.
fn read_key(dir: &Path) -> Result<Option<KeyFile>> {
    let since = Instant::now();
    loop {
        let bytes = match std::fs::read(dir.join(KEY)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            bytes => bytes?,
        };
        if let Ok(key) = parse_key(&String::from_utf8_lossy(&bytes)) {
            return Ok(Some(KeyFile::Key(key)));
        }
        if let Ok(marker) = serde_json::from_slice(&bytes) {
            return Ok(Some(KeyFile::Marker(marker)));
        }
        if since.elapsed() >= WRITING {
            return Err(damaged());
        }
        std::thread::sleep(WRITING / 20);
    }
}

/// `doctor` shows this too, so it does not say where the home is.
fn damaged() -> Reply {
    let message = "the file `key` in the PeerDrop home is damaged. It held the identity key or \
                   pointed to it in the system's store. Restore it from a backup of this home \
                   only if the key has not moved since that backup. Otherwise keep this home intact \
                   and restore a full backup in a separate folder, or start in a new home and \
                   pair again";
    Reply::fail(Exit::Failed, "io", message)
}

/// `None` if the file holds the key itself, or is not there in a home that may
/// get a new one. Sealed files or an unfinished move need the original key.
fn marker(dir: &Path) -> Result<Option<Marker>> {
    match read_key(dir)? {
        Some(KeyFile::Marker(marker)) => return Ok(Some(marker)),
        Some(KeyFile::Key(_)) => return Ok(None),
        None if dir.join(MOVING).try_exists()? => {
            let message = "the file `key` is missing after an interrupted move. Restore it before \
                           retrying the move. No new identity is made";
            return Err(Reply::fail(Exit::Failed, "key_missing", message));
        }
        None => {}
    }
    for path in files_in(dir, SECRETS, ".json")? {
        if is_sealed(&std::fs::read(path)?) {
            let message = "the file `key` is gone from this home, and files here are sealed with \
                           the key that it held or pointed to. No new identity is made: put that \
                           file back, or start again in a new home and pair again";
            return Err(Reply::fail(Exit::Failed, "key_missing", message));
        }
    }
    Ok(None)
}

/// The key in its file, made on first use.
fn key_file(dir: &Path) -> Result<[u8; 32]> {
    let path = dir.join(KEY);
    if !path.exists() {
        match write_new(&path, new_key().as_bytes()) {
            // Another process made it first.
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
    }
    match read_key(dir)? {
        Some(KeyFile::Key(key)) => Ok(key),
        _ => Err(damaged()),
    }
}

/// The key that the store has for `marker`, if it is the right one.
fn fetch(store: &Store, marker: &Marker, ask: bool) -> Result<[u8; 32]> {
    let key = store.read(&marker.entry, ask)?;
    let key = key.and_then(|key| parse_key(std::str::from_utf8(&key).ok()?).ok());
    key.filter(|key| crate::peer_id(key) == marker.peer)
        .ok_or_else(|| {
            let message = "the system's store does not have the identity key of this home. It was \
                           deleted, or this home is a copy from another computer, or of a home \
                           that took its key back. No new identity is made: put the key back, or \
                           start again in a new home and pair again";
            Reply::fail(Exit::Failed, "key_missing", message)
        })
}

/// The command that finishes a move.
fn finish(to: Place) -> String {
    format!("peerdrop keys move --to {}", to.name())
}

fn unfinished(to: Place) -> Reply {
    let message = "a `keys move` of this home did not finish. Nothing is lost: run it again, in \
                   either direction";
    Reply::fail(Exit::Failed, "key_move_unfinished", message).next(finish(to))
}

fn in_use(by: &str) -> Reply {
    let message = format!("{by} uses this home now");
    Reply::fail(Exit::Failed, "home_in_use", message)
}

fn lock_file(dir: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    options.open(dir.join(LOCK))
}

/// Keeps every other command out of this home, also one of an older version,
/// which does not know [`LOCK`].
fn alone(dir: &Path) -> Result<[File; 2]> {
    let all = lock_file(dir)?;
    match all.try_lock() {
        Err(TryLockError::WouldBlock) => {
            return Err(in_use("another command, such as `serve` or a transfer,"));
        }
        locked => locked.map_err(io::Error::from)?,
    }
    let serving = File::create(dir.join("serve.lock"))?;
    let old = |file: &File| file.try_lock().map_err(|_| in_use("an older peerdrop"));
    old(&serving)?;
    for transfer in files_in(dir, &[("transfers", "t-")], ".lock")? {
        // Only looked at: there can be too many to keep open.
        old(&File::open(transfer)?)?;
    }
    Ok([all, serving])
}

/// Puts `bytes` in place of the file `path` in one step, and only once they
/// were read back.
fn swap(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", peerdrop::token::new_id()));
    // It can hold the key in plain text.
    let discard = |_: &io::Error| {
        let _ = std::fs::remove_file(&temporary);
    };
    let written = write_new(&temporary, bytes).and_then(|()| {
        if std::fs::read(&temporary)? != bytes {
            let differs = "a file did not read back as it was written";
            return Err(io::Error::other(differs));
        }
        Ok(())
    });
    written.inspect_err(discard)?;
    step()?;
    std::fs::rename(&temporary, path).inspect_err(discard)?;
    // The new name has to last too: what comes next may delete another copy.
    #[cfg(windows)]
    File::options().write(true).open(path)?.sync_all()?;
    #[cfg(unix)]
    File::open(path.parent().unwrap_or(path))?.sync_all()?;
    step()
}

/// Where a test ends a move as a crash would.
fn step() -> Result<()> {
    #[cfg(test)]
    tests::step()?;
    Ok(())
}

struct Moved {
    files: usize,
    /// An entry that stays in the store, as another home may need it.
    kept: Option<String>,
}

/// Moves the key, and seals or opens the files that depend on it. `entry` is
/// the name of a new entry. It can stop anywhere: the key is whole in one of
/// its places then, each file is sealed or plain, and [`MOVING`] is there.
fn relocate(dir: &Path, store: &Store, to: Place, entry: String) -> Result<Moved> {
    let _alone = alone(dir)?;
    let before = read_json::<Moving>(&dir.join(MOVING))?;
    let marker = marker(dir)?;
    if before.is_none() && marker.is_some() == (to == Place::System) {
        if let Some(marker) = &marker {
            fetch(store, marker, false)?;
        }
        let (files, kept) = (0, None);
        return Ok(Moved { files, kept });
    }
    let held = Held::new(match &marker {
        Some(marker) => fetch(store, marker, false)?,
        None => key_file(dir)?,
    });
    // Found out before anything changes.
    let files = files_in(dir, SECRETS, ".json")?;
    for path in &files {
        let bytes = std::fs::read(path)?;
        if is_sealed(&bytes) {
            held.open(&name(path), &bytes).map_err(|_| {
                let message = "a file here is sealed for another home or name; move it away first";
                let reply = Reply::fail(Exit::Failed, "io", message);
                reply.with("file", path.display().to_string())
            })?;
        }
    }

    let here = std::fs::canonicalize(dir)?;
    let known = marker.as_ref().map(|m| (&m.entry, &m.folder));
    let known = known.or(before.as_ref().map(|m| (&m.entry, &m.folder)));
    let (entry, folder) = match known {
        Some((entry, folder)) if to == Place::Files || marker.is_some() => {
            (entry.clone(), folder.clone())
        }
        // A new one: that of `before` belongs to the home this is a copy of, or
        // the store may still delete it, if it did not answer in time.
        _ => (entry, here.clone()),
    };
    if let (None, Some(old), Place::System) = (&marker, &before, to)
        && old.folder == here
    {
        // Keep the old entry in the recovery note until its deletion succeeds.
        store.delete(&old.entry)?;
    }
    let note = Moving {
        to,
        entry: entry.clone(),
        folder: folder.clone(),
    };
    swap(&dir.join(MOVING), &json_bytes(&note)?)?;

    let done = || -> Result<Moved> {
        let mut kept = None;
        if to == Place::System && marker.is_none() {
            if let Err((error, left)) = put(store, &entry, &held.key) {
                // Nothing was moved, so this home goes on as it was. Not after
                // silence, when the entry may still come.
                if before.is_none() && error != Refused::Silent {
                    std::fs::remove_file(dir.join(MOVING))?;
                }
                let reply = Reply::from(error);
                return Err(match left {
                    true => reply.warn("entry_kept", json!({ "entry": entry })),
                    false => reply,
                });
            }
            step()?;
            let peer = crate::peer_id(&held.key);
            let marker = Marker {
                store: to,
                entry: entry.clone(),
                peer,
                folder: folder.clone(),
            };
            swap(&dir.join(KEY), &json_bytes(&marker)?)?;
        }
        if to == Place::Files && marker.is_some() {
            swap(&dir.join(KEY), write_key(&held.key).as_bytes())?;
        }
        let mut changed = 0;
        for path in &files {
            let bytes = std::fs::read(path)?;
            let bytes = match (to, is_sealed(&bytes)) {
                (Place::System, false) => held.seal(&name(path), &bytes),
                (Place::Files, true) => held.open(&name(path), &bytes)?,
                _ => continue,
            };
            swap(path, &bytes)?;
            changed += 1;
        }
        // What a crash left half-written can hold a secret in plain text.
        for places in [SECRETS, &[("", "key."), ("", "keys.")]] {
            for path in files_in(dir, places, ".tmp")? {
                // The user may keep files of their own here.
                if has_new_id(&path) {
                    std::fs::remove_file(path)?;
                }
            }
        }
        if to == Place::Files {
            // A copy of a home names the entry of the first one.
            if folder != here || store.delete(&entry).is_err() {
                kept = Some(entry.clone());
            }
            step()?;
        }
        std::fs::remove_file(dir.join(MOVING))?;
        let files = changed;
        Ok(Moved { files, kept })
    };
    done().map_err(|error| match dir.join(MOVING).exists() {
        true => error.next(finish(to)),
        false => error,
    })
}

/// Whether a temporary file is one that this program named: `NAME.ID.tmp`.
fn has_new_id(path: &Path) -> bool {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let id = stem.rsplit_once('.').map_or("", |(_, id)| id);
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn json_bytes(value: &impl Serialize) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}

/// Writes the key to the store and compares what comes back. An error also says
/// whether the entry was written and could not be deleted again.
fn put(store: &Store, entry: &str, key: &[u8; 32]) -> std::result::Result<(), (Refused, bool)> {
    let key = write_key(key);
    store.write(entry, &key).map_err(|error| (error, false))?;
    let back = store.read(entry, false);
    if matches!(&back, Ok(Some(back)) if back == key.as_bytes()) {
        return Ok(());
    }
    let left = store.delete(entry).is_err();
    let differs = || Refused::Unavailable("it did not give back what was written".into());
    Err((back.err().unwrap_or_else(differs), left))
}

/// `dir` is the folder of a home that this command did not open: it has to work
/// when nothing else does.
pub fn run(dir: &Path, command: KeysCommand) -> Result<Reply> {
    let store = Store::System;
    match command {
        KeysCommand::Status => status(dir, &store),
        KeysCommand::Move {
            to,
            accept_no_backup,
        } => {
            let entry = peerdrop::token::new_id();
            start(dir, &store, to, accept_no_backup, entry)
        }
        KeysCommand::Unlock => unlock(dir, &store),
    }
}

/// The place, and the entry if there is one.
fn placed(marker: Option<&Marker>) -> Reply {
    match marker {
        Some(marker) => Reply::ok(json!({ "store": "system", "entry": marker.entry })),
        None => Reply::ok(json!({ "store": "files" })),
    }
}

fn status(dir: &Path, store: &Store) -> Result<Reply> {
    let marker = marker(dir)?;
    match Keys::open(dir, store) {
        Ok(_) => Ok(placed(marker.as_ref())),
        // Also where the key should be.
        Err(error) => Err(match marker {
            Some(marker) => error.with("store", "system").with("entry", marker.entry),
            None => error.with("store", "files"),
        }),
    }
}

fn start(dir: &Path, store: &Store, to: Place, accepted: bool, entry: String) -> Result<Reply> {
    let fresh = marker(dir)?.is_none() && !dir.join(MOVING).exists();
    if to == Place::System && fresh && !accepted {
        let message = "after this, a copy of this home does not hold the identity key, and \
                       nothing can export it from the store: if the store is lost, so is the \
                       identity, and others have to pair with this device again. Nothing was \
                       changed. Copy the home to a safe place first, or accept that";
        return Err(
            Reply::fail(Exit::Failed, "backup_first", message).next_with(
                "peerdrop keys move --to system --accept-no-backup",
                &[APPROVAL],
            ),
        );
    }
    let moved = relocate(dir, store, to, entry)?;
    let mut reply = placed(marker(dir)?.as_ref()).with("moved", moved.files);
    if to == Place::System && fresh {
        let message = "the plain files are deleted, but the disk and backups can still hold them. \
                       If somebody else may have one, only new tokens, and a new identity in a \
                       new home, keep them out";
        reply = reply.with("message", message);
    }
    if let Some(entry) = moved.kept {
        reply = reply.warn("entry_kept", json!({ "entry": entry }));
    }
    Ok(reply)
}

fn unlock(dir: &Path, store: &Store) -> Result<Reply> {
    let marker = marker(dir)?;
    // Until a move has made the marker, only its note names the entry.
    let moving = read_json::<Moving>(&dir.join(MOVING))?;
    let entry = marker.as_ref().map(|marker| &marker.entry);
    let entry = entry.or(moving.as_ref().map(|moving| &moving.entry));
    store.unlock(entry.map_or("", String::as_str))?;
    if let Some(marker) = &marker {
        // The Keychain asks for each program too.
        fetch(store, marker, true)?;
    }
    let reply = placed(marker.as_ref());
    Ok(match moving {
        Some(moving) => reply.next(finish(moving.to)),
        None => reply,
    })
}

#[cfg(test)]
mod tests;
