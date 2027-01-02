//! Codes that people say to each other (§11.2), and what both sides keep so
//! that nobody can try many of them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};

use super::pake::Password;
use crate::now_ms;
use crate::state::{Result, State, StateError, Storage, lock};
use crate::token::random;

/// The words of a code, the same for every peer: `code-words-v2.txt`.
static WORDS: LazyLock<Vec<&str>> = LazyLock::new(|| include_str!("words.txt").lines().collect());
const SLOTS: std::ops::RangeInclusive<u16> = 1..=999;
/// How often one code can be tried, whoever does it.
const GUESSES: u8 = 3;
/// The longest that a code works.
pub(super) const LONGEST: Duration = Duration::from_secs(60 * 60);
/// How long a joiner remembers what it tried: longer than any code works.
const REMEMBER_MS: u64 = 24 * 60 * 60 * 1000;

/// A code such as `417-abandon-zebra-useful`. The number is its slot, which
/// everybody may see. The words are secret, and never show up in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    slot: u16,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a code: it is a number and three words of the list, such as 1-able-able-able")]
pub struct BadCode;

impl Code {
    /// Reads what a person typed: in capitals, with spaces, or both. A word
    /// that is not in the list costs no guess.
    pub fn parse(typed: &str) -> std::result::Result<Self, BadCode> {
        Self::read(typed, 1)
    }

    /// Reads a code of `x-rendezvous` (§11.12), which has three numbers and
    /// also works across networks. Only where a person turned that on.
    #[cfg(all(feature = "unstable-rendezvous", not(target_family = "wasm")))]
    pub fn parse_ring(typed: &str) -> std::result::Result<Self, super::rendezvous::MeetError> {
        Self::read(typed, 3).map_err(|_| super::rendezvous::MeetError::BadCode)
    }

    /// The numbers of a code for other networks, which volunteers see: all
    /// three, as the last one is the [`slot`](Self::slot).
    #[cfg(all(feature = "unstable-rendezvous", not(target_family = "wasm")))]
    #[must_use]
    pub fn locator(&self) -> Option<&str> {
        let numbers = self.text.rsplitn(4, '-').last()?;
        numbers.contains('-').then_some(numbers)
    }

    fn read(typed: &str, numbers: usize) -> std::result::Result<Self, BadCode> {
        let typed = typed.to_ascii_lowercase();
        let parts = typed.split(|c: char| c.is_ascii_whitespace() || c == '-');
        let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
        let (numbers, words) = parts.split_at_checked(numbers).ok_or(BadCode)?;
        let mut slot = 0;
        for number in numbers {
            slot = number.parse().map_err(|_| BadCode)?;
            // As it is written, so without zeros in front or a `+`.
            if u16::to_string(&slot) != *number || !SLOTS.contains(&slot) {
                return Err(BadCode);
            }
        }
        let known = |word: &&str| WORDS.binary_search(word).is_ok();
        if words.len() != 3 || !words.iter().all(known) {
            return Err(BadCode);
        }
        Ok(Self {
            slot,
            text: parts.join("-"),
        })
    }

    fn generate(slot: u16, ring: bool) -> Self {
        // 65536 is a whole number of rounds of 2048, so every word is as likely.
        let word = || WORDS[usize::from(u16::from_le_bytes(random())) % WORDS.len()];
        let number = || u32::from_le_bytes(random()) % u32::from(*SLOTS.end()) + 1;
        let before = match ring {
            true => format!("{}-{}-", number(), number()),
            false => String::new(),
        };
        Self {
            slot,
            text: format!("{before}{slot}-{}-{}-{}", word(), word(), word()),
        }
    }

    /// The part that everybody may see.
    #[must_use]
    pub fn slot(&self) -> u16 {
        self.slot
    }

    /// The whole code, for the one person who has to hear it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.text
    }

    /// Takes 32 MiB and about a tenth of a second.
    pub(crate) fn password(&self, extension: &str) -> Password {
        Password::derive(extension, &self.text)
    }
}

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Code({}-***)", self.slot)
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum CodeError {
    #[error("every slot for a code is taken; wait until one runs out")]
    NoSlot,
    #[error(transparent)]
    State(#[from] StateError),
}

/// What the listener keeps of a code. It stays until the code's time is over,
/// also when the code is used up, so that nobody who still has the old code
/// meets a new one in its slot.
#[derive(Serialize, Deserialize)]
struct Slot {
    extension: String,
    /// `w`, as hex. Gone once nobody may start another exchange.
    password: Option<String>,
    expires_ms: u64,
    guesses: u8,
    redeemed: bool,
}

/// A code whose `w` is on its way. Making `w` takes a tenth of a second and
/// more on a small device, and the person who asked for the code should not
/// wait for it: nobody can have typed the code by then.
pub(crate) struct Pending {
    code: Code,
    extension: String,
    expires_ms: u64,
    password: OnceLock<Password>,
}

impl Pending {
    /// Waits if another thread makes it at the moment.
    fn password(&self) -> &Password {
        let make = || self.code.password(&self.extension);
        self.password.get_or_init(make)
    }
}

/// The codes whose `w` is on its way, by slot. Only this process knows them:
/// one that starts in that tenth of a second finds a code that never worked.
pub(crate) type Making = HashMap<u16, Arc<Pending>>;

/// Makes `w` and keeps it, unless the code ended or was tried meanwhile.
fn make(storage: &dyn Storage, codes: &Mutex<Making>, slot: u16, pending: &Arc<Pending>) {
    let password = HEXLOWER.encode(&*pending.password().to_bytes());
    let mut codes = lock(codes);
    // Without the lock the code works on as before, until this process ends.
    let Ok(_alone) = storage.exclusive() else {
        return;
    };
    if !codes
        .get(&slot)
        .is_some_and(|now| Arc::ptr_eq(now, pending))
    {
        return;
    }
    codes.remove(&slot);
    let key = slot_key(slot);
    let kept = storage.load(&key).ok().flatten();
    let kept = kept.and_then(|json| serde_json::from_str::<Slot>(&json).ok());
    // Another process may have closed it meanwhile.
    let works = |kept: &Slot| {
        kept.expires_ms == pending.expires_ms && !kept.redeemed && kept.expires_ms > now_ms()
    };
    let Some(mut record) = kept.filter(works) else {
        return;
    };
    record.password = Some(password);
    if let Ok(json) = serde_json::to_string(&record) {
        // Without it, the code ends with this process.
        let _ = storage.save(&key, &json);
    }
}

/// What a joiner keeps of a code it tried.
#[derive(Serialize, Deserialize)]
struct Tried {
    since_ms: u64,
    guesses: u8,
}

/// The right to run one exchange for a code. The guess is counted already.
pub(crate) struct Admitted {
    slot: u16,
    expires_ms: u64,
    pub(crate) extension: String,
    pub(crate) password: Password,
}

fn slot_key(slot: u16) -> String {
    format!("code-{slot}")
}

fn tried_key(password: &Password) -> String {
    let digest = blake3::hash(&*password.to_bytes());
    format!("tried-{}", HEXLOWER.encode(&digest.as_bytes()[..16]))
}

/// Codes are counted under [`Storage::exclusive`], so processes that share a
/// store count together. Of a store that locks nothing, one `State` must answer.
impl State {
    /// Holds off every other task and process that counts guesses. Give it back
    /// before [`make`], which takes it too.
    fn counting(&self) -> Result<(MutexGuard<'_, Making>, Box<dyn std::any::Any>)> {
        let codes = lock(&self.codes);
        Ok((codes, self.storage().exclusive()?))
    }

    /// Whether the time of `record` is over. Its `w` goes then (rule 5).
    fn is_over(&self, slot: u16, record: &mut Slot) -> Result<bool> {
        let over = record.expires_ms <= now_ms();
        if over && record.password.take().is_some() {
            self.put(&slot_key(slot), record)?;
        }
        Ok(over)
    }

    /// Makes a code for one meeting, that works for `lifetime` but at most an
    /// hour. `taken` are the slots that others show on this network.
    ///
    /// It comes back at once. What this side keeps of it (`w`, v2 §11.2) is
    /// made on a thread of its own meanwhile, and whoever tries the code
    /// before that waits for it. In a browser, which has no threads, it is
    /// made here: that takes 32 MiB and a tenth of a second or more.
    ///
    /// Experimental: the cryptography has had no outside review.
    pub fn open_code(
        &self,
        extension: &str,
        lifetime: Duration,
        taken: &HashSet<u16>,
    ) -> std::result::Result<Code, CodeError> {
        let (code, _) = self.open(extension, lifetime, taken, false)?;
        Ok(code)
    }

    /// Also gives the time when the code ends. With `ring` it has the numbers
    /// of §11.12.
    pub(crate) fn open(
        &self,
        extension: &str,
        lifetime: Duration,
        taken: &HashSet<u16>,
        ring: bool,
    ) -> std::result::Result<(Code, u64), CodeError> {
        let (mut codes, alone) = self.counting()?;
        // Only the slots that hold something are read: there are 999.
        let mut held: HashSet<u16> = HashSet::new();
        for key in self.storage().list("code-")? {
            let old: Option<Slot> = self.get(&key)?;
            let slot = key.strip_prefix("code-").and_then(|slot| slot.parse().ok());
            if let (Some(mut old), Some(slot)) = (old, slot)
                && !self.is_over(slot, &mut old)?
            {
                held.insert(slot);
            }
        }
        let free: Vec<u16> = SLOTS
            .filter(|slot| !taken.contains(slot) && !held.contains(slot))
            .collect();
        if free.is_empty() {
            return Err(CodeError::NoSlot);
        }
        let pick = u32::from_le_bytes(random()) as usize % free.len();
        let code = Code::generate(free[pick], ring);
        let slot = Slot {
            extension: extension.to_owned(),
            // Until it is made. A crash meanwhile leaves a code that is over.
            password: None,
            expires_ms: now_ms() + lifetime.min(LONGEST).as_millis() as u64,
            guesses: 0,
            redeemed: false,
        };
        self.put(&slot_key(code.slot), &slot)?;
        let pending = Arc::new(Pending {
            code: code.clone(),
            extension: slot.extension,
            expires_ms: slot.expires_ms,
            password: OnceLock::new(),
        });
        codes.insert(code.slot, pending.clone());
        drop((codes, alone));
        let slot = code.slot;
        #[cfg(not(target_family = "wasm"))]
        let on_its_way = {
            let (storage, codes) = (self.shared_storage(), self.codes.clone());
            let making = pending.clone();
            let work = move || make(&*storage, &codes, slot, &making);
            let thread = std::thread::Builder::new().name("peerdrop-code".into());
            thread.spawn(work).is_ok()
        };
        // A browser has no threads.
        #[cfg(target_family = "wasm")]
        let on_its_way = false;
        if !on_its_way {
            // As slow as it once was, and as good.
            make(self.storage(), &self.codes, slot, &pending);
        }
        Ok((code, pending.expires_ms))
    }

    /// Why the code in `slot` that ends at `expires_ms` no longer works.
    #[cfg(all(feature = "unstable-rendezvous", not(target_family = "wasm")))]
    pub(crate) fn code_end(
        &self,
        slot: u16,
        expires_ms: u64,
    ) -> Result<Option<super::rendezvous::CodeEnd>> {
        use super::rendezvous::CodeEnd;

        let kept: Option<Slot> = self.get(&slot_key(slot))?;
        Ok(match kept.filter(|kept| kept.expires_ms == expires_ms) {
            Some(kept) if kept.redeemed => Some(CodeEnd::Used),
            Some(kept) if kept.guesses >= GUESSES => Some(CodeEnd::Guessed),
            Some(kept) if kept.expires_ms > now_ms() => None,
            _ => Some(CodeEnd::RanOut),
        })
    }

    /// Let a background renewal withdraw only the code it was started for.
    #[cfg(all(feature = "unstable-rendezvous", not(target_family = "wasm")))]
    pub(super) fn withdrawal(
        &self,
        slot: u16,
        expires_ms: u64,
    ) -> impl FnOnce() -> Result<bool> + use<> {
        let (storage, codes) = (self.shared_storage(), self.codes.clone());
        move || {
            let mut codes = lock(&codes);
            let _alone = storage.exclusive()?;
            let key = slot_key(slot);
            let Some(json) = storage.load(&key)? else {
                return Ok(false);
            };
            let mut record: Slot = serde_json::from_str(&json).map_err(StateError::new)?;
            if record.expires_ms != expires_ms || record.redeemed || expires_ms <= now_ms() {
                return Ok(false);
            }
            record.redeemed = true;
            record.password = None;
            storage.save(
                &key,
                &serde_json::to_string(&record).map_err(StateError::new)?,
            )?;
            codes.remove(&slot);
            Ok(true)
        }
    }

    /// Ends every code of `extension` that still works.
    pub fn close_codes(&self, extension: &str) -> Result<()> {
        let (mut codes, _alone) = self.counting()?;
        codes.retain(|_, pending| pending.extension != extension);
        for key in self.storage().list("code-")? {
            let Some(mut slot) = self.get::<Slot>(&key)? else {
                continue;
            };
            if slot.expires_ms <= now_ms() {
                self.storage().remove(&key)?;
            } else if slot.extension == extension {
                slot.password = None;
                slot.guesses = GUESSES;
                // An exchange that runs now comes too late.
                slot.redeemed = true;
                self.put(&key, &slot)?;
            }
        }
        Ok(())
    }

    /// Counts a guess, durably, before anything of the exchange happens.
    /// `None` if this slot has no code that may be tried.
    pub(crate) fn admit(&self, slot: u16) -> Result<Option<Admitted>> {
        // Waits for a password on its way before it holds off other processes.
        let making = lock(&self.codes).get(&slot).cloned();
        if let Some(making) = making {
            making.password();
        }
        let (mut codes, _alone) = self.counting()?;
        let Some(mut record) = self.get::<Slot>(&slot_key(slot))? else {
            return Ok(None);
        };
        if self.is_over(slot, &mut record)? || record.redeemed || record.guesses >= GUESSES {
            return Ok(None);
        }
        let pending = codes.remove(&slot);
        let pending = pending.filter(|pending| pending.expires_ms == record.expires_ms);
        let password = if let Some(pending) = pending {
            // Somebody was faster than the thread that makes it. It finds the
            // code gone from `codes`, and leaves the record to this guess.
            let password = pending.password().clone();
            record.password = Some(HEXLOWER.encode(&*password.to_bytes()));
            password
        } else {
            let Some(password) = &record.password else {
                return Ok(None);
            };
            let password = HEXLOWER.decode(password.as_bytes()).ok();
            let password = password.and_then(|bytes| Password::from_bytes(bytes.try_into().ok()?));
            password.ok_or_else(|| StateError::new("a damaged code"))?
        };
        record.guesses += 1;
        if record.guesses == GUESSES {
            record.password = None;
        }
        self.put(&slot_key(slot), &record)?;
        Ok(Some(Admitted {
            slot,
            expires_ms: record.expires_ms,
            extension: record.extension,
            password,
        }))
    }

    /// Uses the code up, durably. False if its time is over, or if another
    /// peer was faster.
    pub(crate) fn redeem(&self, admitted: &Admitted) -> Result<bool> {
        let _alone = self.counting()?;
        let Some(mut record) = self.get::<Slot>(&slot_key(admitted.slot))? else {
            return Ok(false);
        };
        let same = record.expires_ms == admitted.expires_ms;
        if self.is_over(admitted.slot, &mut record)? || !same || record.redeemed {
            return Ok(false);
        }
        record.redeemed = true;
        record.password = None;
        self.put(&slot_key(admitted.slot), &record)?;
        Ok(true)
    }

    /// The joiner's side: counts a guess with this code, durably, before its
    /// share is sent. Each exchange gives whoever answers one guess at the
    /// code, so this is limited too. False if there were enough.
    pub(crate) fn may_try(&self, password: &Password) -> Result<bool> {
        let _alone = self.counting()?;
        let now = now_ms();
        for key in self.storage().list("tried-")? {
            let old: Option<Tried> = self.get(&key)?;
            if old.is_some_and(|old| old.since_ms + REMEMBER_MS <= now) {
                self.storage().remove(&key)?;
            }
        }
        let key = tried_key(password);
        let mut tried = self.get(&key)?.unwrap_or(Tried {
            since_ms: now,
            guesses: 0,
        });
        if tried.guesses >= GUESSES {
            return Ok(false);
        }
        tried.guesses += 1;
        self.put(&key, &tried)?;
        Ok(true)
    }

    /// The code did its work, and is never tried again.
    pub(crate) fn tried_enough(&self, password: &Password) -> Result<()> {
        let _alone = self.counting()?;
        let tried = Tried {
            since_ms: now_ms(),
            guesses: GUESSES,
        };
        self.put(&tried_key(password), &tried)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::state::{Files, Memory};

    const FOR: &str = "x-test";
    const MINUTE: Duration = Duration::from_secs(60);

    fn open(state: &State, lifetime: Duration) -> Code {
        state.open_code(FOR, lifetime, &HashSet::new()).unwrap()
    }

    /// Waits until the password of every code of `state` is made and kept.
    fn made(state: &State) {
        let start = std::time::Instant::now();
        while !lock(&state.codes).is_empty() {
            assert!(start.elapsed() < MINUTE, "a password is never made");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn kept(state: &State, slot: u16) -> Slot {
        state.get(&slot_key(slot)).unwrap().unwrap()
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_code_is_there_before_its_password_and_works_at_once() {
        use crate::v2::pake::DERIVED;
        let state = State::new(Memory::default());
        let before = DERIVED.get();
        let code = open(&state, MINUTE);
        // A tenth of a second that the person who asked for it does not wait.
        assert_eq!(DERIVED.get(), before, "the password is made elsewhere");
        // Who is faster than the password waits for it, and gets the right one.
        let admitted = state.admit(code.slot()).unwrap().unwrap();
        assert!(admitted.password == code.password(FOR));
        let record = kept(&state, code.slot());
        assert_eq!(record.guesses, 1);
        assert!(record.password.is_some(), "kept with the guess");
        made(&state);
        assert_eq!(kept(&state, code.slot()).guesses, 1, "the guess stays");
    }

    #[test]
    fn a_password_is_kept_once_made_and_never_for_a_closed_code() {
        let dir = tempfile::tempdir().unwrap();
        let start = || State::new(Files::open(dir.path()).unwrap());
        let state = start();
        let code = open(&state, MINUTE);
        made(&state);
        assert!(kept(&state, code.slot()).password.is_some());
        let admitted = start().admit(code.slot()).unwrap().unwrap();
        assert!(
            admitted.password == code.password(FOR),
            "also after a restart"
        );

        let closed = open(&state, MINUTE);
        let making = lock(&state.codes).get(&closed.slot()).cloned();
        state.close_codes(FOR).unwrap();
        assert!(state.admit(closed.slot()).unwrap().is_none());
        // Until the thread that makes the password let go of the code: it
        // must not bring the password back.
        let making = making.expect("closed before its password was made");
        let start = std::time::Instant::now();
        while Arc::strong_count(&making) > 1 {
            assert!(start.elapsed() < MINUTE, "a password is never made");
            std::thread::sleep(Duration::from_millis(5));
        }
        let record = kept(&state, closed.slot());
        assert!(record.password.is_none() && record.redeemed);
        assert!(state.admit(closed.slot()).unwrap().is_none());
    }

    #[test]
    fn codes_are_read_as_people_type_them() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/fixtures/spake2-v2.json"
        );
        let all: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let all = &all["codes"];
        let digest = blake3::hash(WORDS.join("\n").as_bytes()).to_hex();
        assert_eq!(all["words_blake3"], digest.as_str());
        for case in all["good"].as_array().unwrap() {
            let code = Code::parse(case["typed"].as_str().unwrap()).unwrap();
            assert_eq!(code.expose(), case["code"]);
            assert_eq!(code.slot(), case["slot"]);
        }
        for typed in all["bad"].as_array().unwrap() {
            let typed = typed.as_str().unwrap();
            assert_eq!(Code::parse(typed), Err(BadCode), "{typed:?}");
        }
        let code = Code::generate(5, false);
        assert_eq!(Code::parse(code.expose()), Ok(code.clone()));
        assert_eq!(format!("{code:?}"), "Code(5-***)");
    }

    #[test]
    fn many_guesses_at_once_get_three_exchanges() {
        let state = Arc::new(State::new(Memory::default()));
        let slot = open(&state, MINUTE).slot();
        let all: Vec<_> = (0..32)
            .map(|_| {
                let state = state.clone();
                std::thread::spawn(move || state.admit(slot).unwrap())
            })
            .collect();
        let admitted: Vec<_> = all.into_iter().filter_map(|t| t.join().unwrap()).collect();
        assert_eq!(admitted.len(), 3);
        // All three may know the code. One gets in.
        let redeemed = admitted.iter().map(|a| state.redeem(a).unwrap());
        assert_eq!(redeemed.filter(|won| *won).count(), 1);
        assert!(state.admit(slot).unwrap().is_none());
    }

    #[test]
    fn a_restart_gives_no_guess_back_and_no_second_use() {
        let dir = tempfile::tempdir().unwrap();
        let start = || State::new(Files::open(dir.path()).unwrap());
        // A process that ends before the password is made leaves a code that
        // is over, so each one here lives until that.
        let open = |lifetime| {
            let state = start();
            let code = open(&state, lifetime);
            made(&state);
            code
        };
        let burnt = open(MINUTE).slot();
        for _ in 0..3 {
            assert!(start().admit(burnt).unwrap().is_some());
        }
        assert!(start().admit(burnt).unwrap().is_none());
        let used = open(MINUTE);
        assert_ne!(used.slot(), burnt, "a burnt code keeps its slot");
        let admitted = start().admit(used.slot()).unwrap().unwrap();
        assert!(admitted.password == used.password(FOR));
        assert!(start().redeem(&admitted).unwrap());
        assert!(start().admit(used.slot()).unwrap().is_none());
        assert!(!start().redeem(&admitted).unwrap());
        for key in start().storage().list("code-").unwrap() {
            let kept = start().storage().load(&key).unwrap().unwrap();
            assert!(kept.contains("\"password\":null"), "{key} keeps w");
        }
    }

    #[test]
    fn a_code_ends_with_its_time_also_during_an_exchange() {
        let state = State::new(Memory::default());
        let slot = open(&state, Duration::ZERO).slot();
        assert!(state.admit(slot).unwrap().is_none());
        let slot = open(&state, MINUTE).slot();
        let mut admitted = state.admit(slot).unwrap().unwrap();
        // Its time ends now. In both, so that it is still the same code.
        let mut expired = kept(&state, slot);
        (expired.expires_ms, admitted.expires_ms) = (0, 0);
        state.put(&slot_key(slot), &expired).unwrap();
        assert!(!state.redeem(&admitted).unwrap());
        assert!(state.admit(slot).unwrap().is_none());
    }

    /// Review for #169: `w` goes once no further exchange may start (§11.2,
    /// rule 5), also when nobody used the code or burnt its guesses.
    #[test]
    fn a_code_that_ran_out_unused_keeps_no_password() {
        let state = State::new(Memory::default());
        let slot = open(&state, MINUTE).slot();
        made(&state);
        let mut expired = kept(&state, slot);
        assert!(expired.password.is_some());
        expired.expires_ms = 0;
        state.put(&slot_key(slot), &expired).unwrap();
        assert!(state.admit(slot).unwrap().is_none(), "it is over");
        assert!(kept(&state, slot).password.is_none(), "w outlives its code");

        // Also if nobody tries it, once this side makes another.
        state.put(&slot_key(slot), &expired).unwrap();
        state
            .open_code(FOR, MINUTE, &HashSet::from([slot]))
            .unwrap();
        assert!(kept(&state, slot).password.is_none(), "w outlives its code");
    }

    /// The thread that makes `w` comes late to a code that another process
    /// closed, which knows nothing of that thread.
    #[test]
    fn a_password_never_comes_back_to_a_code_that_another_process_closed() {
        let dir = tempfile::tempdir().unwrap();
        let start = || State::new(Files::open(dir.path()).unwrap());
        let state = start();
        let code = open(&state, MINUTE);
        start().close_codes(FOR).unwrap();
        made(&state);
        assert!(kept(&state, code.slot()).password.is_none());
    }

    /// Review for #169: a code has three guesses over all connections (§11.2,
    /// rule 1). Each `State` here stands for a process on the same home. They
    /// start together, so that each reads the count before another wrote it.
    #[test]
    fn processes_that_share_a_home_share_the_three_guesses() {
        let dir = tempfile::tempdir().unwrap();
        let start = || Arc::new(State::new(Files::open(dir.path()).unwrap()));
        let first = start();
        let slot = open(&first, MINUTE).slot();
        made(&first);
        let together = Arc::new(std::sync::Barrier::new(8));
        let all: Vec<_> = (0..8)
            .map(|_| {
                let (state, together) = (start(), together.clone());
                std::thread::spawn(move || {
                    together.wait();
                    state.admit(slot).unwrap()
                })
            })
            .collect();
        let admitted = all.into_iter().filter_map(|t| t.join().unwrap()).count();
        assert_eq!(admitted, 3, "a guess that two processes count at once");
    }

    #[test]
    fn slots_are_shared_out_and_run_out() {
        let state = State::new(Memory::default());
        let mut taken: HashSet<u16> = SLOTS.filter(|slot| *slot != 7).collect();
        let code = state.open_code(FOR, MINUTE, &taken).unwrap();
        assert_eq!(code.slot(), 7);
        let full = state.open_code(FOR, MINUTE, &taken);
        assert!(matches!(full, Err(CodeError::NoSlot)), "its own code");
        taken.remove(&8);
        assert_eq!(state.open_code(FOR, MINUTE, &taken).unwrap().slot(), 8);
        assert!(state.admit(9).unwrap().is_none(), "no code here");
        let running = state.admit(7).unwrap().unwrap();
        state.close_codes(FOR).unwrap();
        assert!(!state.redeem(&running).unwrap());
        assert!(state.admit(7).unwrap().is_none());
        let full = state.open_code(FOR, MINUTE, &taken);
        assert!(matches!(full, Err(CodeError::NoSlot)), "closed, not free");
    }

    #[test]
    fn a_joiner_stops_after_three_tries_or_one_success() {
        let dir = tempfile::tempdir().unwrap();
        let start = || State::new(Files::open(dir.path()).unwrap());
        let password = |code: &str| Code::parse(code).unwrap().password(FOR);
        let one = password("1-able-able-able");
        for _ in 0..3 {
            assert!(start().may_try(&one).unwrap());
        }
        assert!(!start().may_try(&one).unwrap());
        let other = password("1-able-able-zoo");
        assert!(start().may_try(&other).unwrap());
        start().tried_enough(&other).unwrap();
        assert!(!start().may_try(&other).unwrap());
    }
}
