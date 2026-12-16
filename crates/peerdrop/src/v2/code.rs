//! Codes that people say to each other (§11.2), and what both sides keep so
//! that nobody can try many of them.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};

use super::pake::Password;
use crate::now_ms;
use crate::state::{Result, State, StateError, lock};
use crate::token::random;

/// The words of a code, the same for every peer: `code-words-v2.txt`.
static WORDS: LazyLock<Vec<&str>> = LazyLock::new(|| include_str!("words.txt").lines().collect());
const SLOTS: std::ops::RangeInclusive<u16> = 1..=999;
/// How often one code can be tried, whoever does it.
const GUESSES: u8 = 3;
/// The longest that a code works.
const LONGEST: Duration = Duration::from_secs(60 * 60);
/// How long a joiner remembers what it tried: longer than any code works.
#[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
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
        let typed = typed.to_ascii_lowercase();
        let parts = typed.split(|c: char| c.is_ascii_whitespace() || c == '-');
        let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
        let [number, words @ ..] = &parts[..] else {
            return Err(BadCode);
        };
        let slot = number.parse().map_err(|_| BadCode)?;
        // As it is written, so without zeros in front or a `+`.
        let written = u16::to_string(&slot) == *number && SLOTS.contains(&slot);
        let known = |word: &&str| WORDS.binary_search(word).is_ok();
        if !written || words.len() != 3 || !words.iter().all(known) {
            return Err(BadCode);
        }
        Ok(Self {
            slot,
            text: parts.join("-"),
        })
    }

    fn generate(slot: u16) -> Self {
        // 65536 is a whole number of rounds of 2048, so every word is as likely.
        let word = || WORDS[usize::from(u16::from_le_bytes(random())) % WORDS.len()];
        Self {
            slot,
            text: format!("{slot}-{}-{}-{}", word(), word(), word()),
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

/// What a joiner keeps of a code it tried.
#[derive(Serialize, Deserialize)]
#[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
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

#[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
fn tried_key(password: &Password) -> String {
    let digest = blake3::hash(&*password.to_bytes());
    format!("tried-{}", HEXLOWER.encode(&digest.as_bytes()[..16]))
}

/// Codes are counted under one lock, so one `State` must answer for a
/// `Storage` at a time.
impl State {
    /// Makes a code for one meeting, that works for `lifetime` but at most an
    /// hour. `taken` are the slots that others show on this network.
    ///
    /// Experimental: the cryptography has had no outside review.
    pub fn open_code(
        &self,
        extension: &str,
        lifetime: Duration,
        taken: &HashSet<u16>,
    ) -> std::result::Result<Code, CodeError> {
        let _codes = lock(&self.codes);
        let now = now_ms();
        let mut free = Vec::new();
        for slot in SLOTS.filter(|slot| !taken.contains(slot)) {
            let old: Option<Slot> = self.get(&slot_key(slot))?;
            if old.is_none_or(|old| old.expires_ms <= now) {
                free.push(slot);
            }
        }
        if free.is_empty() {
            return Err(CodeError::NoSlot);
        }
        let pick = u32::from_le_bytes(random()) as usize % free.len();
        let code = Code::generate(free[pick]);
        let password = code.password(extension).to_bytes();
        let slot = Slot {
            extension: extension.to_owned(),
            password: Some(HEXLOWER.encode(&*password)),
            // From here on: making the password took its time.
            expires_ms: now_ms() + lifetime.min(LONGEST).as_millis() as u64,
            guesses: 0,
            redeemed: false,
        };
        self.put(&slot_key(code.slot), &slot)?;
        Ok(code)
    }

    /// Ends every code of `extension` that still works.
    pub fn close_codes(&self, extension: &str) -> Result<()> {
        let _codes = lock(&self.codes);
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
        let _codes = lock(&self.codes);
        let Some(mut record) = self.get::<Slot>(&slot_key(slot))? else {
            return Ok(None);
        };
        if record.redeemed || record.guesses >= GUESSES || record.expires_ms <= now_ms() {
            return Ok(None);
        }
        let Some(password) = &record.password else {
            return Ok(None);
        };
        let password = HEXLOWER.decode(password.as_bytes()).ok();
        let password = password.and_then(|bytes| Password::from_bytes(bytes.try_into().ok()?));
        let password = password.ok_or_else(|| StateError::new("a damaged code"))?;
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
        let _codes = lock(&self.codes);
        let Some(mut record) = self.get::<Slot>(&slot_key(admitted.slot))? else {
            return Ok(false);
        };
        let same = record.expires_ms == admitted.expires_ms;
        if !same || record.redeemed || record.expires_ms <= now_ms() {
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
    #[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
    pub(crate) fn may_try(&self, password: &Password) -> Result<bool> {
        let _codes = lock(&self.codes);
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
    #[cfg_attr(target_family = "wasm", expect(dead_code))] // Only a `Node` starts this.
    pub(crate) fn tried_enough(&self, password: &Password) -> Result<()> {
        let _codes = lock(&self.codes);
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
        let code = Code::generate(5);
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
        let burnt = open(&start(), MINUTE).slot();
        for _ in 0..3 {
            assert!(start().admit(burnt).unwrap().is_some());
        }
        assert!(start().admit(burnt).unwrap().is_none());
        let used = open(&start(), MINUTE);
        assert_ne!(used.slot(), burnt, "a burnt code keeps its slot");
        let admitted = start().admit(used.slot()).unwrap().unwrap();
        assert!(admitted.password == used.password(FOR));
        assert!(start().redeem(&admitted).unwrap());
        assert!(start().admit(used.slot()).unwrap().is_none());
        assert!(!start().redeem(&admitted).unwrap());
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let kept = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(kept.contains("\"password\":null"), "{kept}");
        }
    }

    #[test]
    fn a_code_ends_with_its_time_also_during_an_exchange() {
        let state = State::new(Memory::default());
        let slot = open(&state, Duration::ZERO).slot();
        assert!(state.admit(slot).unwrap().is_none());
        let slot = open(&state, Duration::from_millis(300)).slot();
        let admitted = state.admit(slot).unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert!(!state.redeem(&admitted).unwrap());
        assert!(state.admit(slot).unwrap().is_none());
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
