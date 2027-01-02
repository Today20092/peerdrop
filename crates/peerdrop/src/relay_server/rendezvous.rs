//! §11.12 `x-rendezvous`: this relay holds hints for spoken codes, in memory
//! only, or those of one group that has its access token. Nothing here writes
//! a locator, a hint, a secret or an address down.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use blake3::Hash;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::v2::frame::object;
use crate::v2::link::is_hint;

pub(super) const PATH: &str = "/.well-known/peerdrop/rendezvous";
/// The most bytes of a request.
pub(super) const MAX_BYTES: usize = 1024;
/// The most seconds that a hint is held. For as long after a start none is
/// taken: this relay may have forgotten a locator that is still in use.
const LONGEST: u64 = 600;
const MAX_HELD: usize = 1024;
const A_MINUTE: u32 = 120;
const A_MINUTE_FROM_ONE_NETWORK: u32 = 6;

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Request {
    #[serde(rename = "x-rendezvous_register")]
    Register {
        locator: String,
        hint: String,
        owner: String,
        seconds: u64,
    },
    #[serde(rename = "x-rendezvous_lookup")]
    Lookup { locator: String, caller: String },
    #[serde(rename = "x-rendezvous_release")]
    Release { locator: String, owner: String },
}

#[derive(Deserialize)]
struct Strict(#[serde(deserialize_with = "object")] Request);

/// All that a directory looks at before it knows a member.
#[derive(Deserialize)]
struct Member {
    #[serde(default)]
    access: Value,
}

#[derive(Deserialize)]
struct StrictMember(#[serde(deserialize_with = "object")] Member);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type")]
pub(super) enum Answer {
    #[serde(rename = "x-rendezvous_held")]
    Held { seconds: u64 },
    #[serde(rename = "x-rendezvous_hint")]
    Hint { hint: String, seconds: u64 },
    #[serde(rename = "x-rendezvous_refused")]
    Refused { reason: &'static str },
}

fn refused(reason: &'static str) -> Answer {
    Answer::Refused { reason }
}

fn is_locator(text: &str) -> bool {
    let number = |n: &str| {
        (1..=3).contains(&n.len()) && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
    };
    text.split('-').count() == 3 && text.split('-').all(number)
}

/// The hash of an access token, or `None` if `text` is none.
pub(super) fn access(text: &str) -> Option<Hash> {
    is_secret(text).then(|| blake3::hash(text.as_bytes()))
}

fn is_secret(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Request {
    fn parse(text: &[u8]) -> Option<Self> {
        let Strict(request) = serde_json::from_slice(text).ok()?;
        let fine = match &request {
            Self::Register {
                locator,
                hint,
                owner,
                seconds,
            } => {
                is_locator(locator)
                    && is_hint(hint)
                    && is_secret(owner)
                    && (1..=LONGEST).contains(seconds)
            }
            Self::Lookup { locator, caller } => is_locator(locator) && is_secret(caller),
            Self::Release { locator, owner } => is_locator(locator) && is_secret(owner),
        };
        fine.then_some(request)
    }
}

/// Secrets as digests: comparing those takes the same time for any guess.
struct Held {
    /// `None` once released. The locator stays taken until its time is over.
    hint: Option<String>,
    owner: Hash,
    caller: Option<Hash>,
    until: u64,
}

#[derive(Default)]
struct State {
    held: HashMap<String, Held>,
    minute: u64,
    asked: u32,
    /// How often each network asked in this minute: at most as many as `asked`.
    from: HashMap<IpAddr, u32>,
}

pub(super) struct Rendezvous {
    started: Instant,
    quiet: u64,
    /// The token of the one group that it serves. `None` serves strangers.
    access: Option<Hash>,
    state: Mutex<State>,
}

/// The IPv4 /24 or IPv6 /48 of an address.
fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(ip) => IpAddr::V4((ip.to_bits() & !0xff).into()),
        IpAddr::V6(ip) => IpAddr::V6((ip.to_bits() >> 80 << 80).into()),
    }
}

impl State {
    /// Without an `ip`, only the limit for all counts.
    fn admits(&mut self, ip: Option<IpAddr>, now: u64) -> bool {
        if self.minute != now / 60 {
            (self.minute, self.asked) = (now / 60, 0);
            self.from.clear();
        }
        // A proxy on this computer brings everybody from here.
        let network = ip
            .filter(|ip| !ip.to_canonical().is_loopback())
            .map(network);
        let here = network
            .and_then(|n| self.from.get(&n))
            .copied()
            .unwrap_or(0);
        if self.asked >= A_MINUTE || here >= A_MINUTE_FROM_ONE_NETWORK {
            return false;
        }
        self.asked += 1;
        if let Some(network) = network {
            self.from.insert(network, here + 1);
        }
        true
    }

    fn answer(&mut self, request: Request, now: u64, quiet: u64) -> Answer {
        self.held.retain(|_, held| now < held.until);
        match request {
            Request::Register {
                locator,
                hint,
                owner,
                seconds,
            } => {
                if now < quiet {
                    return refused("busy");
                }
                let owner = blake3::hash(owner.as_bytes());
                if let Some(held) = self.held.get_mut(&locator) {
                    if held.owner != owner || held.hint.as_ref() != Some(&hint) {
                        return refused("taken");
                    }
                    held.until = held.until.max(now + seconds);
                    return Answer::Held {
                        seconds: held.until - now,
                    };
                }
                if self.held.len() >= MAX_HELD {
                    return refused("busy");
                }
                let held = Held {
                    hint: Some(hint),
                    owner,
                    caller: None,
                    until: now + seconds,
                };
                self.held.insert(locator, held);
                Answer::Held { seconds }
            }
            Request::Lookup { locator, caller } => {
                let Some(held) = self.held.get_mut(&locator) else {
                    return refused("unknown");
                };
                let Some(hint) = held.hint.clone() else {
                    return refused("unknown");
                };
                let caller = blake3::hash(caller.as_bytes());
                if *held.caller.get_or_insert(caller) != caller {
                    return refused("crowded");
                }
                Answer::Hint {
                    hint,
                    seconds: held.until - now,
                }
            }
            Request::Release { locator, owner } => {
                let owner = blake3::hash(owner.as_bytes());
                match self.held.get_mut(&locator) {
                    Some(held) if held.owner == owner && held.hint.is_some() => {
                        held.hint = None;
                        Answer::Held { seconds: 0 }
                    }
                    _ => refused("unknown"),
                }
            }
        }
    }
}

impl Rendezvous {
    pub(super) fn new(access: Option<Hash>) -> Self {
        let quiet = LONGEST;
        // Only debug builds listen: a test cannot wait ten minutes.
        #[cfg(debug_assertions)]
        let quiet = match std::env::var_os("PEERDROP_TEST_RENDEZVOUS_AT_ONCE") {
            Some(_) => 0,
            None => quiet,
        };
        Self {
            started: Instant::now(),
            quiet,
            access,
            state: Mutex::default(),
        }
    }

    /// The answer to a request from `ip`, or `None` if it is malformed.
    pub(super) fn answer(&self, ip: IpAddr, text: &[u8]) -> Option<Answer> {
        self.answer_at(self.started.elapsed().as_secs(), ip, text)
    }

    fn answer_at(&self, now: u64, ip: IpAddr, text: &[u8]) -> Option<Answer> {
        // Before the limit, so that strangers use up nothing of the group.
        if let Some(access) = &self.access {
            let StrictMember(member) = serde_json::from_slice(text).ok()?;
            let given = member.access.as_str().unwrap_or_default();
            // `Hash` compares in the same time whatever it holds.
            if blake3::hash(given.as_bytes()) != *access {
                return Some(refused("denied"));
            }
        }
        // A group often shares one network.
        let ip = self.access.is_none().then_some(ip);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.admits(ip, now) {
            return Some(refused("busy"));
        }
        Some(state.answer(Request::parse(text)?, now, self.quiet))
    }

    /// How many hints it holds now.
    pub(super) fn count(&self) -> usize {
        let now = self.started.elapsed().as_secs();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let held = state.held.values();
        held.filter(|held| held.hint.is_some() && now < held.until)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn vectors() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/fixtures/rendezvous-v2.json"
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn requests_to_take_and_to_refuse() {
        let all = vectors();
        for (kind, fine) in [("valid", true), ("malformed", false)] {
            for case in all["requests"][kind].as_array().unwrap() {
                let read = Request::parse(case["text"].as_str().unwrap().as_bytes());
                assert_eq!(read.is_some(), fine, "{}", case["name"]);
            }
        }
    }

    /// The text that a request is, and what a directory of one group answers.
    #[test]
    fn a_directory_looks_at_the_token_first() {
        let all = &vectors()["directory"];
        let token = access(all["access"].as_str().unwrap());
        assert!(token.is_some());
        for case in all["requests"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap().as_bytes();
            let answer = Rendezvous::new(token).answer_at(1000, [5, 6, 7, 8].into(), text);
            let answer = answer.map_or(json!(400), |answer| json!(answer));
            assert_eq!(answer, case["answer"], "{}", case["name"]);
        }
    }

    #[test]
    fn a_volunteer_and_a_directory_answer_as_the_vectors_say() {
        let all = vectors();
        let token = access(all["directory"]["access"].as_str().unwrap());
        let strangers = all["volunteer"].as_array().unwrap().iter();
        let group = all["directory"]["rows"].as_array().unwrap().iter();
        let rows = strangers.map(|row| (row, None));
        for (row, token) in rows.chain(group.map(|row| (row, token))) {
            let volunteer = Rendezvous::new(token);
            for step in row["steps"].as_array().unwrap() {
                let answer = volunteer.answer_at(
                    step["at"].as_u64().unwrap(),
                    step["from"].as_str().unwrap().parse().unwrap(),
                    step["send"].to_string().as_bytes(),
                );
                let answer = answer.map_or(json!(400), |answer| json!(answer));
                assert_eq!(answer, step["answer"], "{}: {step}", row["name"]);
            }
        }
    }

    #[test]
    fn it_holds_1024_locators() {
        let mut state = State::default();
        let mut register = |n: usize, now| {
            let request = Request::Register {
                locator: format!("1-{}-{}", n / 999 + 1, n % 999 + 1),
                hint: "peerdrop://v2/".into(),
                owner: String::new(),
                seconds: 600,
            };
            state.answer(request, now, 0)
        };
        for n in 0..MAX_HELD {
            assert_eq!(register(n, 0), Answer::Held { seconds: 600 });
        }
        assert_eq!(register(MAX_HELD, 599), refused("busy"));
        assert_eq!(register(MAX_HELD, 600), Answer::Held { seconds: 600 });
    }
}
