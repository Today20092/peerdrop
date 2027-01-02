use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;

use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::capability::X_SHORT_CODE;

use super::*;
use crate::home::{Home, Record};

/// A store in memory.
#[derive(Default)]
pub struct Fake {
    entries: BTreeMap<String, Vec<u8>>,
    /// What it says to everything.
    refuses: Option<Refused>,
    /// It gives back something else than it got.
    lies: bool,
    /// It takes a key and refuses to show it.
    hides: bool,
    /// It takes reads, and nothing that changes it.
    read_only: bool,
    /// It locks itself once it took a key.
    locks: bool,
    hangs: bool,
}

type Shared = Arc<Mutex<Fake>>;

impl Fake {
    fn ready(fake: &Shared) -> system::Result<std::sync::MutexGuard<'_, Self>> {
        if fake.lock().unwrap().hangs {
            std::thread::sleep(PATIENCE / 2);
        }
        let fake = fake.lock().unwrap();
        fake.refuses.clone().map_or(Ok(fake), Err)
    }

    pub fn read(fake: &Shared, entry: &str) -> system::Result<Option<Vec<u8>>> {
        let fake = Self::ready(fake)?;
        if fake.hides {
            return Err(Refused::Locked);
        }
        let mut found = fake.entries.get(entry).cloned();
        if let Some(found) = found.as_mut().filter(|_| fake.lies) {
            found[0] ^= 1;
        }
        Ok(found)
    }

    pub fn write(fake: &Shared, entry: &str, secret: &[u8]) -> system::Result<()> {
        let mut fake = Self::ready(fake)?;
        if fake.read_only {
            return Err(Refused::Locked);
        }
        fake.entries.insert(entry.to_owned(), secret.to_vec());
        if fake.locks {
            fake.refuses = Some(Refused::Locked);
        }
        Ok(())
    }

    pub fn delete(fake: &Shared, entry: &str) -> system::Result<()> {
        let mut fake = Self::ready(fake)?;
        if fake.read_only {
            return Err(Refused::Locked);
        }
        fake.entries.remove(entry);
        Ok(())
    }

    /// Opens only where `entry` is, as a system can have several keyrings.
    pub fn unlock(fake: &Shared, entry: &str) -> system::Result<()> {
        let mut fake = fake.lock().unwrap();
        if fake.refuses == Some(Refused::Locked) && fake.entries.contains_key(entry) {
            fake.refuses = None;
        }
        Ok(())
    }
}

thread_local! {
    /// How many steps a move still gets before it ends as in a crash.
    static STEPS: Cell<Option<u32>> = const { Cell::new(None) };
}

pub fn step() -> Result<()> {
    STEPS.with(|left| match left.get() {
        Some(0) => Err(Reply::fail(Exit::Failed, "failed", "crashed here")),
        some => {
            left.set(some.map(|n| n - 1));
            Ok(())
        }
    })
}

/// A home with an identity, a token and a transfer.
struct Setup {
    root: tempfile::TempDir,
    fake: Shared,
    store: Store,
    id: [u8; 32],
    token: Token,
}

const LINK: &str = "peerdrop:a-link-with-a-secret";

fn setup() -> Setup {
    let root = tempfile::tempdir().unwrap();
    let fake = Shared::default();
    let store = Store::Fake(fake.clone());
    let dir = Home::prepare(Some(root.path().join("home"))).unwrap();
    let home = Home::with(dir, &store).unwrap();
    let token = Token::new(Grant::Push("inbox".into()), Policy::Ask);
    home.state().unwrap().issue(&token).unwrap();
    home.save(&record("one")).unwrap();
    let id = home.key().unwrap();
    Setup {
        root,
        fake,
        store,
        id,
        token,
    }
}

fn record(id: &str) -> Record {
    let record = json!({
        "id": id, "kind": "send", "link": LINK, "key": "5".repeat(64), "created_ms": 1,
        "local": true,
    });
    serde_json::from_value(record).unwrap()
}

impl Setup {
    fn dir(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn move_to(&self, to: Place) -> Result<Moved> {
        relocate(&self.dir(), &self.store, to, "entry-1".into())
    }

    fn open(&self) -> Result<Home> {
        Home::with(self.dir(), &self.store)
    }

    /// Everything is there and works, and is where it should be.
    fn whole(&self, place: Place) {
        let home = self.open().unwrap();
        assert_eq!(home.key().unwrap(), self.id);
        let tokens = home.state().unwrap().tokens().unwrap();
        assert_eq!(tokens, std::slice::from_ref(&self.token));
        assert_eq!(home.find("one").unwrap().link, LINK);
        let stored = !self.fake.lock().unwrap().entries.is_empty();
        assert_eq!(home.key_in_store(), place == Place::System);
        assert_eq!(stored, place == Place::System);
        assert_eq!(self.plain().is_empty(), place == Place::System);
        for path in everything(&self.dir()) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp") && name != MOVING, "left: {name}");
        }
    }

    /// The files with a secret that anybody can read who has a copy.
    fn plain(&self) -> Vec<PathBuf> {
        let secrets = [
            write_key(&self.id),
            self.token.secret.expose(),
            LINK.to_owned(),
            "5".repeat(64),
        ];
        let mut all = everything(&self.dir());
        all.retain(|path| {
            let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
            secrets.iter().any(|secret| text.contains(secret))
        });
        all
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }

    fn token_file(&self) -> PathBuf {
        self.file(&format!("state/token-{}.json", self.token.id()))
    }
}

fn everything(folder: &Path) -> Vec<PathBuf> {
    let paths = std::fs::read_dir(folder).unwrap().flatten();
    let inside = |path: PathBuf| match path.is_dir() {
        true => everything(&path),
        false => vec![path],
    };
    paths.flat_map(|entry| inside(entry.path())).collect()
}

fn refused<T>(result: Result<T>) -> String {
    let error = result.err().expect("it is refused");
    error.reason().unwrap().to_owned()
}

#[test]
fn a_home_moves_there_and_back() {
    let a = setup();
    let before = std::fs::read(a.token_file()).unwrap();
    a.whole(Place::Files);
    assert_eq!(a.move_to(Place::System).unwrap().files, 2);
    a.whole(Place::System);
    // What is new is sealed too.
    a.open().unwrap().save(&record("two")).unwrap();
    assert!(a.plain().is_empty());
    assert_eq!(a.move_to(Place::System).unwrap().files, 0);
    assert_eq!(a.move_to(Place::Files).unwrap().files, 3);
    a.whole(Place::Files);
    assert_eq!(std::fs::read(a.token_file()).unwrap(), before);
}

/// Ends a move after each of its steps, and finishes it in each direction.
#[test]
fn a_move_that_crashes_anywhere_loses_nothing() {
    for to in [Place::System, Place::Files] {
        for finish in [Place::System, Place::Files] {
            let mut crashes = 0;
            loop {
                let a = setup();
                if to == Place::Files {
                    a.move_to(Place::System).unwrap();
                }
                STEPS.set(Some(crashes));
                let moved = a.move_to(to);
                STEPS.set(None);
                if moved.is_ok() {
                    a.whole(to);
                    break;
                }
                if a.file(MOVING).exists() {
                    let error = a.open().unwrap_err();
                    assert_eq!(error.reason(), Some("key_move_unfinished"));
                    let next = error.get("next_steps").unwrap()[0]["args"].clone();
                    assert_eq!(next[4], to.name());
                    a.move_to(finish).unwrap();
                    a.whole(finish);
                } else {
                    // Before anything changed. The note itself is half-written.
                    assert_eq!(crashes, 0);
                    a.open().unwrap();
                }
                crashes += 1;
            }
            // Three for the note and the key, two for each file.
            assert!(crashes >= 8, "{crashes}");
        }
    }
}

/// A store that did not answer in time may still delete what the first try wrote.
#[test]
fn a_late_delete_of_a_broken_move_does_not_reach_the_next_one() {
    let a = setup();
    // The entry is written, and the key is still in its file.
    STEPS.set(Some(2));
    let broken = a.move_to(Place::System);
    STEPS.set(None);
    assert!(broken.is_err() && a.fake.lock().unwrap().entries.contains_key("entry-1"));
    a.fake.lock().unwrap().read_only = true;
    let retry = relocate(&a.dir(), &a.store, Place::System, "entry-2".into());
    assert_eq!(refused(retry), "key_store_locked");
    let note = read_json::<Moving>(&a.file(MOVING)).unwrap().unwrap();
    assert_eq!(note.entry, "entry-1");
    a.fake.lock().unwrap().read_only = false;
    relocate(&a.dir(), &a.store, Place::System, "entry-2".into()).unwrap();
    assert_eq!(a.fake.lock().unwrap().entries.len(), 1, "the first is gone");
    a.store.delete("entry-1").unwrap();
    a.whole(Place::System);
}

#[test]
fn a_store_that_refuses_changes_nothing_and_is_never_gone_around() {
    let unavailable = || Refused::Unavailable("none".into());
    for (refuses, reason) in [
        (Refused::Locked, "key_store_locked"),
        (unavailable(), "key_store_unavailable"),
    ] {
        let a = setup();
        a.fake.lock().unwrap().refuses = Some(refuses.clone());
        assert_eq!(refused(a.move_to(Place::System)), reason);
        a.fake.lock().unwrap().refuses = None;
        a.whole(Place::Files);

        a.move_to(Place::System).unwrap();
        let before = std::fs::read(a.file(KEY)).unwrap();
        a.fake.lock().unwrap().refuses = Some(refuses);
        assert_eq!(refused(a.open()), reason);
        assert_eq!(refused(a.move_to(Place::Files)), reason);
        let said = status(&a.dir(), &a.store).unwrap_err();
        assert_eq!(said.get("store").unwrap(), "system");
        assert_eq!(std::fs::read(a.file(KEY)).unwrap(), before);
        a.fake.lock().unwrap().refuses = None;
        a.whole(Place::System);
    }
}

#[test]
fn unlocking_is_what_makes_a_locked_store_work() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    a.fake.lock().unwrap().refuses = Some(Refused::Locked);
    assert_eq!(refused(a.open()), "key_store_locked");
    unlock(&a.dir(), &a.store).unwrap();
    a.whole(Place::System);
}

/// The key is still in its file, so only the note names the entry.
#[test]
fn unlocking_after_a_broken_move_opens_its_entry_and_names_the_move() {
    let a = setup();
    // The entry is written, and the key is still in its file.
    STEPS.set(Some(2));
    let broken = a.move_to(Place::System);
    STEPS.set(None);
    assert!(broken.is_err() && marker(&a.dir()).unwrap().is_none());
    a.fake.lock().unwrap().refuses = Some(Refused::Locked);
    assert_eq!(refused(a.move_to(Place::System)), "key_store_locked");
    let reply = unlock(&a.dir(), &a.store).unwrap();
    assert_eq!(reply.get("store").unwrap(), "files");
    let next = &reply.get("next_steps").unwrap()[0]["args"];
    assert_eq!(next[4], Place::System.name());
    a.move_to(Place::System).unwrap();
    a.whole(Place::System);
    let reply = unlock(&a.dir(), &a.store).unwrap();
    assert!(reply.get("next_steps").is_none());
}

#[test]
fn a_store_that_does_not_give_the_key_back_keeps_no_entry() {
    for (lies, reason) in [(true, "key_store_unavailable"), (false, "key_store_locked")] {
        let a = setup();
        {
            let mut fake = a.fake.lock().unwrap();
            (fake.lies, fake.hides) = (lies, !lies);
        }
        assert_eq!(refused(a.move_to(Place::System)), reason);
        assert!(a.fake.lock().unwrap().entries.is_empty());
        a.whole(Place::Files);
    }
}

#[test]
fn an_entry_that_a_failed_move_leaves_behind_is_named() {
    let a = setup();
    a.fake.lock().unwrap().locks = true;
    let error = a.move_to(Place::System).err().unwrap();
    assert_eq!(error.reason(), Some("key_store_locked"));
    assert_eq!(error.get("warnings").unwrap()[0]["entry"], "entry-1");
    assert!(a.fake.lock().unwrap().entries.contains_key("entry-1"));
    assert_eq!(a.open().unwrap().key().unwrap(), a.id);
}

/// It may have been a marker, so nothing goes on as if the key were in files.
#[test]
fn a_damaged_key_file_is_an_error_everywhere() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    let marker = std::fs::read(a.file(KEY)).unwrap();
    for damaged in [&marker[..marker.len() / 2], b""] {
        std::fs::write(a.file(KEY), damaged).unwrap();
        assert_eq!(refused(a.open()), "io");
        assert_eq!(refused(status(&a.dir(), &a.store)), "io");
        for to in [Place::Files, Place::System] {
            assert_eq!(refused(a.move_to(to)), "io");
        }
        assert_eq!(std::fs::read(a.file(KEY)).unwrap(), damaged);
    }
    std::fs::write(a.file(KEY), marker).unwrap();
    a.whole(Place::System);
}

/// Two commands can be the first ones of a home at the same time.
#[test]
fn a_key_that_another_command_still_writes_is_waited_for() {
    let a = setup();
    let key = std::fs::read(a.file(KEY)).unwrap();
    for by_opening in [true, false] {
        std::fs::write(a.file(KEY), "").unwrap();
        let (path, key) = (a.file(KEY), key.clone());
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(path, key).unwrap();
        });
        let read = match by_opening {
            true => a.open().unwrap().key(),
            false => key_file(&a.dir()),
        };
        assert_eq!(read.unwrap(), a.id);
        writer.join().unwrap();
    }
}

#[test]
fn a_move_clears_its_own_temporary_files_and_no_others() {
    let a = setup();
    let ours = a.file(&format!("key.{}.tmp", peerdrop::token::new_id()));
    let theirs = ["keyboard.tmp", "key.old.tmp", "keys.tmp"].map(|name| a.file(name));
    for path in theirs.iter().chain([&ours]) {
        std::fs::write(path, "x").unwrap();
    }
    a.move_to(Place::System).unwrap();
    assert!(!ours.exists());
    assert!(theirs.iter().all(|path| path.exists()));
}

#[test]
fn a_store_that_hangs_is_given_up_after_a_while() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    a.fake.lock().unwrap().hangs = true;
    assert_eq!(PATIENCE, Duration::from_secs(10));
    let since = std::time::Instant::now();
    assert_eq!(refused(a.open()), "key_store_unavailable");
    assert!(since.elapsed() < PATIENCE / 2);
}

#[test]
fn a_missing_or_other_key_is_an_error_and_never_a_new_identity() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    let before = std::fs::read(a.file(KEY)).unwrap();
    let key = a.fake.lock().unwrap().entries.remove("entry-1").unwrap();
    for wrong in [None, Some(new_key().into_bytes()), Some(b"no key".to_vec())] {
        let mut fake = a.fake.lock().unwrap();
        fake.entries.clear();
        fake.entries.extend(wrong.map(|w| ("entry-1".into(), w)));
        drop(fake);
        assert_eq!(refused(a.open()), "key_missing");
        for to in [Place::Files, Place::System] {
            assert_eq!(refused(a.move_to(to)), "key_missing");
        }
        assert_eq!(std::fs::read(a.file(KEY)).unwrap(), before);
    }
    let mut fake = a.fake.lock().unwrap();
    fake.entries.insert("entry-1".into(), key);
    drop(fake);
    a.whole(Place::System);
}

#[test]
fn a_broken_move_without_its_key_file_keeps_the_stored_identity() {
    let a = setup();
    // The store has the key, but no file has been sealed yet.
    STEPS.set(Some(2));
    let broken = a.move_to(Place::System);
    STEPS.set(None);
    assert!(broken.is_err());
    std::fs::remove_file(a.file(KEY)).unwrap();
    for to in [Place::Files, Place::System] {
        assert_eq!(refused(a.move_to(to)), "key_missing");
    }
    assert_eq!(refused(a.open()), "key_missing");
    assert_eq!(refused(unlock(&a.dir(), &a.store)), "key_missing");
    assert!(!a.file(KEY).exists() && a.file(MOVING).exists());
    let stored = a.store.read("entry-1", false).unwrap().unwrap();
    assert!(stored == write_key(&a.id).as_bytes());
}

#[test]
fn a_sealed_home_without_its_key_file_never_gets_a_new_identity() {
    let transfer = |a: &Setup| a.file("transfers/t-one.json");
    for left_out in [None, Some(Setup::token_file as fn(&_) -> _), Some(transfer)] {
        let a = setup();
        a.move_to(Place::System).unwrap();
        // One sealed file of either kind is enough.
        if let Some(path) = left_out {
            std::fs::remove_file(path(&a)).unwrap();
        }
        let key = std::fs::read(a.file(KEY)).unwrap();
        std::fs::remove_file(a.file(KEY)).unwrap();
        let before = everything(&a.dir());
        assert_eq!(refused(a.open()), "key_missing");
        assert_eq!(refused(status(&a.dir(), &a.store)), "key_missing");
        assert_eq!(refused(unlock(&a.dir(), &a.store)), "key_missing");
        for to in [Place::Files, Place::System] {
            assert_eq!(refused(a.move_to(to)), "key_missing");
            let started = start(&a.dir(), &a.store, to, false, "entry-2".into());
            assert_eq!(refused(started), "key_missing");
        }
        assert_eq!(everything(&a.dir()), before);
        std::fs::write(a.file(KEY), key).unwrap();
        assert_eq!(a.open().unwrap().key().unwrap(), a.id);
    }
}

/// The temporary file can hold the key in plain text.
#[test]
fn a_swap_that_fails_leaves_no_temporary_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(KEY);
    // A file cannot replace a folder.
    std::fs::create_dir(&path).unwrap();
    assert!(swap(&path, b"a key").is_err());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn a_swapped_cut_or_plain_file_does_not_open() {
    let a = setup();
    let plain = std::fs::read(a.token_file()).unwrap();
    a.open().unwrap().save(&record("two")).unwrap();
    let plain_record = std::fs::read(a.file("transfers/t-one.json")).unwrap();
    a.move_to(Place::System).unwrap();
    let [one, two] = ["transfers/t-one.json", "transfers/t-two.json"].map(|f| a.file(f));
    let sealed = std::fs::read(&one).unwrap();
    let cut = sealed[..sealed.len() - 9].to_vec();
    let mut flipped = sealed.clone();
    flipped[40] ^= 1;
    for wrong in [std::fs::read(&two).unwrap(), cut, flipped, plain_record] {
        std::fs::write(&one, wrong).unwrap();
        let home = a.open().unwrap();
        assert_eq!(refused(home.find("one")), "io");
        let (known, unreadable) = home.records().unwrap();
        assert_eq!((known.len(), unreadable), (1, vec!["one".to_owned()]));
    }
    std::fs::write(&one, &sealed).unwrap();
    // A record as a token, and the token as anybody could write it.
    let token = std::fs::read(a.token_file()).unwrap();
    for wrong in [&sealed, &plain] {
        std::fs::write(a.token_file(), wrong).unwrap();
        let state = a.open().unwrap().state().unwrap();
        assert!(state.token(&a.token.id()).is_err());
        assert!(state.tokens().is_err());
    }
    std::fs::write(a.token_file(), token).unwrap();
    a.whole(Place::System);
}

#[test]
fn no_file_is_sealed_the_same_way_twice() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    let home = a.open().unwrap();
    let write = || {
        home.save(&record("one")).unwrap();
        std::fs::read(a.file("transfers/t-one.json")).unwrap()
    };
    assert_ne!(write(), write());
}

/// The form of what is sealed: a home has to open with later versions too. The
/// file comes from the crypto module of Node.js: HKDF-SHA256 and
/// ChaCha20-Poly1305, with the salt, purpose and name that `Held` uses.
#[test]
fn what_was_sealed_once_opens_for_good() {
    let held = Held::new([7; 32]);
    let sealed = include_bytes!("sealed-v1.json");
    let plain = held.open("transfers/t-one.json", sealed).unwrap();
    assert_eq!(plain, b"a record");
}

/// Two homes with one entry: the copy does not take the key of the first.
#[test]
fn a_copied_home_leaves_the_entry_to_the_first_one() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    let copy = Home::prepare(Some(a.root.path().join("copy"))).unwrap();
    for path in everything(&a.dir()) {
        let to = copy.join(path.strip_prefix(a.dir()).unwrap());
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(&path, to).unwrap();
    }
    let moved = relocate(&copy, &a.store, Place::Files, "entry-2".into()).unwrap();
    assert_eq!(moved.kept.as_deref(), Some("entry-1"));
    assert_eq!(Home::with(copy, &a.store).unwrap().key().unwrap(), a.id);
    a.whole(Place::System);
}

#[test]
fn an_entry_that_the_store_keeps_is_named() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    a.fake.lock().unwrap().read_only = true;
    let reply = start(&a.dir(), &a.store, Place::Files, false, "entry-2".into()).unwrap();
    let warning = &reply.get("warnings").unwrap()[0];
    assert_eq!(warning["reason"], "entry_kept");
    assert_eq!(warning["entry"], "entry-1");
    assert_eq!(a.open().unwrap().key().unwrap(), a.id);
}

#[test]
fn the_first_move_into_the_store_waits_for_a_yes() {
    let a = setup();
    let go = |to, yes| start(&a.dir(), &a.store, to, yes, "entry-1".into());
    let first = go(Place::System, false).unwrap_err();
    assert_eq!(first.reason(), Some("backup_first"));
    assert_eq!(first.get("next_steps").unwrap()[0]["ready"], false);
    a.whole(Place::Files);
    let moved = go(Place::System, true).unwrap();
    assert_eq!(moved.get("entry").unwrap(), "entry-1");
    // Nothing is left to accept.
    assert_eq!(go(Place::System, false).unwrap().get("moved").unwrap(), 0);
    go(Place::Files, false).unwrap();
    a.whole(Place::Files);
}

#[test]
fn commands_share_a_home_and_a_move_has_it_alone() {
    let a = setup();
    let (one, two) = (a.open().unwrap(), a.open().unwrap());
    assert_eq!(refused(a.move_to(Place::System)), "home_in_use");
    drop((one, two));
    let moving = alone(&a.dir()).unwrap();
    assert_eq!(refused(a.open()), "home_in_use");
    drop(moving);
    // The file stays, and means nothing without its lock, as after a crash.
    assert!(a.file(LOCK).exists());
    a.move_to(Place::System).unwrap();
    a.whole(Place::System);
}

#[test]
fn a_sealed_home_requires_the_state_lock_for_spoken_codes() {
    let a = setup();
    a.move_to(Place::System).unwrap();
    let home = a.open().unwrap();
    let state = home.state().unwrap();
    std::fs::create_dir(a.file("state/lock")).unwrap();
    assert!(state.close_codes(X_SHORT_CODE).is_err());
    std::fs::remove_dir(a.file("state/lock")).unwrap();
    state.close_codes(X_SHORT_CODE).unwrap();
}

#[test]
fn a_running_peerdrop_of_an_older_version_keeps_a_move_out() {
    let a = setup();
    for lock in ["serve.lock", "transfers/t-one.lock"] {
        let old = File::create(a.file(lock)).unwrap();
        old.lock().unwrap();
        assert_eq!(refused(a.move_to(Place::System)), "home_in_use", "{lock}");
    }
    a.whole(Place::Files);
}

#[test]
fn a_home_without_a_lock_works_as_before_but_cannot_move() {
    let a = setup();
    std::fs::remove_file(a.file(LOCK)).unwrap();
    // As good as a disk that refuses it.
    std::fs::create_dir(a.file(LOCK)).unwrap();
    assert_eq!(a.open().unwrap().key().unwrap(), a.id);
    assert_eq!(refused(a.move_to(Place::System)), "io");
    assert_eq!(a.open().unwrap().key().unwrap(), a.id);
}

/// The store of this system. Run it by name, where a store is open: it makes
/// one entry of its own, and deletes it also when it fails.
#[test]
#[ignore = "writes to the system's store"]
fn the_store_of_this_system_keeps_a_key() {
    struct Entry(String);
    impl Drop for Entry {
        fn drop(&mut self) {
            let gone = Store::System.delete(&self.0);
            assert!(gone.is_ok() || std::thread::panicking(), "{gone:?}");
        }
    }
    let entry = Entry(format!("test-{}", peerdrop::token::new_id()));
    let mut a = setup();
    a.store = Store::System;
    assert_eq!(a.store.read(&entry.0, false), Ok(None));
    let moved = relocate(&a.dir(), &a.store, Place::System, entry.0.clone()).unwrap();
    assert_eq!(moved.files, 2);
    assert!(a.plain().is_empty());
    let home = a.open().unwrap();
    assert_eq!(home.key().unwrap(), a.id);
    assert_eq!(home.find("one").unwrap().link, LINK);
    drop(home);
    // Another value takes the place of the first.
    put(&a.store, &entry.0, &[9; 32]).unwrap();
    assert_eq!(refused(a.open()), "key_missing");
    put(&a.store, &entry.0, &a.id).unwrap();
    let moved = relocate(&a.dir(), &a.store, Place::Files, String::new()).unwrap();
    assert_eq!(moved.kept, None);
    assert_eq!(a.store.read(&entry.0, false), Ok(None));
    assert_eq!(a.open().unwrap().key().unwrap(), a.id);
}

/// The library makes no grant in a store that says no folder for its locks.
#[cfg(debug_assertions)]
#[test]
fn a_grant_works_where_the_key_is_in_the_store() {
    use peerdrop::link::{Link, Mode};
    use peerdrop::v2::grants::{NewGrant, ReceiveLimits, Until, see_home_as};

    let a = setup();
    a.move_to(Place::System).unwrap();
    let [inbox, user] = ["inbox", "user"].map(|name| a.root.path().join(name));
    for folder in [&inbox, &user] {
        std::fs::create_dir(folder).unwrap();
    }
    see_home_as(user);
    let (one, other) = (a.open().unwrap(), a.open().unwrap());
    assert!(one.key_in_store());
    let (state, other) = (one.state().unwrap(), other.state().unwrap());
    let peer = iroh::SecretKey::generate().public().to_string();
    let link = Link::new(peer.clone(), Mode::Push);
    state.import_paired(link, "Phone", 1).unwrap();
    let new = NewGrant {
        peer: peer.clone(),
        folder: inbox,
        until: Until::TURNED_OFF,
        limits: ReceiveLimits::default(),
    };
    state.grant_receiving(&new).unwrap();
    assert!(other.receive_grants().unwrap()[0].not_now.is_none());

    // Both take the same lock.
    let held = std::fs::File::options()
        .write(true)
        .open(a.file("state/lock"));
    let held = held.unwrap();
    held.lock().unwrap();
    assert!(state.revoke_receiving(&peer).unwrap_err().is_locked());
    drop(held);
    assert!(other.revoke_receiving(&peer).unwrap());
    assert!(!state.revoke_receiving(&peer).unwrap());
}
