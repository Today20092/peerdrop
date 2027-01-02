#![allow(clippy::unwrap_used)]

use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::delivery::{Key, Side};
use crate::link::{Link, Mode};
use crate::state::{Files, Storage};
use crate::v2::limits::Limits;
use crate::v2::serve::Applies;
use crate::wire::{ItemResult, Status};

const NOW: u64 = 1_798_700_000_000;
const PAIRED: u64 = 1_798_000_000_000;

/// A store in a folder that can say it has none, as on a drive without locks.
struct Store(Files, bool);

impl Storage for Store {
    fn load(&self, key: &str) -> Result<Option<String>> {
        self.0.load(key)
    }
    fn save(&self, key: &str, value: &str) -> Result<()> {
        self.0.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<()> {
        self.0.remove(key)
    }
    fn exclusive(&self) -> Result<Box<dyn std::any::Any>> {
        self.0.exclusive()
    }
    fn run(&self, key: &str) -> Result<Option<crate::state::Running>> {
        self.0.run(key)
    }

    fn is_running(&self, key: &str) -> Result<bool> {
        self.0.is_running(key)
    }
    fn directory(&self) -> Option<PathBuf> {
        self.0.directory().filter(|_| self.1)
    }
    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.0.list(prefix)
    }
}

/// A computer with one paired phone.
struct Place {
    dir: tempfile::TempDir,
    state: Arc<State>,
    peer: String,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("me/inbox")).unwrap();
        let state = open(dir.path(), true);
        let peer = iroh::SecretKey::generate().public().to_string();
        let place = Self { dir, state, peer };
        place.pair(PAIRED);
        place
    }

    fn pair(&self, at: u64) {
        let link = Link::new(self.peer.clone(), Mode::Push);
        self.state.import_paired(link, "Phone", at).unwrap();
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn new_grant(&self, folder: &str, limits: ReceiveLimits) -> NewGrant {
        NewGrant {
            peer: self.peer.clone(),
            folder: self.at(folder),
            until: Until::TURNED_OFF,
            limits,
        }
    }

    fn grant(&self, limits: ReceiveLimits) {
        let new = self.new_grant("me/inbox", limits);
        self.state
            .grant_at(&new, Routes::Local, || self.around(NOW))
            .unwrap();
    }

    fn around(&self, now_ms: u64) -> Around<'static> {
        around(self.dir.path(), now_ms)
    }

    fn offer(&self, now_ms: u64, delivery: &str, items: &[Item]) -> Decision {
        offer(
            &self.state,
            self.dir.path(),
            &self.peer,
            now_ms,
            delivery,
            items,
        )
    }
}

fn open(dir: &Path, locks: bool) -> Arc<State> {
    let files = Files::open(dir.join("state")).unwrap();
    Arc::new(State::new(Store(files, locks)))
}

fn around(dir: &Path, now_ms: u64) -> Around<'static> {
    Around {
        now_ms,
        homes: vec![dir.join("me")],
        free: &|_| Some(u64::MAX),
    }
}

fn offer(
    state: &State,
    dir: &Path,
    peer: &str,
    now_ms: u64,
    delivery: &str,
    items: &[Item],
) -> Decision {
    let paired = state.peer(peer).unwrap();
    let offered = Offered {
        by_pairing: true,
        paired: paired.as_ref(),
        delivery,
        items,
        record: None,
        still_to_write: &|_| 0,
        local: true,
    };
    state.charge_at(&offered, || around(dir, now_ms))
}

fn file(size: u64) -> Item {
    Item {
        id: "1".into(),
        kind: ItemKind::File,
        path: Some("a.jpg".into()),
        size: Some(size),
        ..Item::default()
    }
}

fn why(decision: &Decision) -> Option<WhyAsked> {
    match decision {
        Decision::Without => panic!("nobody looked"),
        Decision::Ask(why) => Some(*why),
        Decision::Cover(_) => None,
    }
}

fn covered(decision: Decision) -> Covered {
    match decision {
        Decision::Cover(covered) => *covered,
        other => panic!("{:?}", why(&other)),
    }
}

// --- The cases of docs/protocol/extensions/receive-grants.json ---

/// RFC 7396.
fn merge(base: &mut Value, change: &Value) {
    let Value::Object(change) = change else {
        *base = change.clone();
        return;
    };
    if !base.is_object() {
        *base = json!({});
    }
    let base = base.as_object_mut().unwrap();
    for (key, value) in change {
        if value.is_null() {
            base.remove(key);
        } else {
            merge(base.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// As the receiver sees them, with everything that it could apply.
fn items(of: &Value) -> Vec<Item> {
    let offered: Vec<super::super::offer::Item> = serde_json::from_value(of.clone()).unwrap();
    let applies = Applies {
        exec: true,
        text_intent: true,
    };
    serve::whole(&offered, &Limits::OURS, applies)
}

/// Puts what the case says on the disk of a new computer, and asks.
fn decide(case: &Value) -> (Value, u64, u64, bool, bool) {
    let locks = case["store"] != "no_lock";
    let mut place = Place::new();
    place.state = open(place.dir.path(), locks);
    let peer = place.peer.clone();
    let (state, n) = (&place.state, |key: &str| case[key].as_u64());
    state.unpair(&peer).unwrap();
    if let Some(at) = n("paired_ms") {
        place.pair(at);
    }

    let inbox = place.at("me/inbox");
    let is = Dir::open(&inbox).unwrap().identity().unwrap();
    if let Some(grant) = case.get("grant") {
        let mut grant = grant.clone();
        let folder = inbox.canonicalize().unwrap();
        let more = json!({
            "id": "g", "folder": folder, "folder_number": is.number, "folder_made_ns": is.made_ns,
        });
        merge(&mut grant, &more);
        state.put(&grant_key(&peer), &grant).unwrap();
    }
    let mut uses = json!({"last_ms": case["last_use_ms"], "uses": case["uses"]});
    for one in uses["uses"].as_array_mut().unwrap() {
        let one = one.as_object_mut().unwrap();
        one.entry("every").or_insert(true.into());
    }
    state.put(&uses_key(&peer), &uses).unwrap();
    let settings = GrantSettings {
        paused: case["paused"] == true,
        stay_free: n("must_stay_free").unwrap(),
        avoid: Vec::new(),
    };
    state.put(SETTINGS, &settings).unwrap();
    match case["store"].as_str().unwrap() {
        // Not JSON, so that it can be found but not read.
        "failed" => state.storage().save(&uses_key(&peer), "{").unwrap(),
        "no_uses" => state.storage().remove(&uses_key(&peer)).unwrap(),
        "no_settings" => state.storage().remove(SETTINGS).unwrap(),
        "ok" | "no_lock" => {}
        other => panic!("{other}"),
    }

    let mut home = place.at("me");
    match case["folder"].as_str().unwrap() {
        "same" => {}
        "missing" => std::fs::remove_dir(&inbox).unwrap(),
        "replaced" => {
            std::fs::rename(&inbox, place.at("me/old")).unwrap();
            std::fs::create_dir(&inbox).unwrap();
        }
        "link" => {
            std::fs::rename(&inbox, place.at("me/old")).unwrap();
            if !link(&place.at("me/old"), &inbox) {
                return (Value::Null, 0, 0, true, false);
            }
        }
        "refused" => home = inbox.clone(),
        other => panic!("{other}"),
    }

    let own = state.storage().directory();
    let running = case["running"].as_array().unwrap().iter().map(|delivery| {
        let running = Running {
            peer: peer.clone(),
            delivery: delivery.as_str().unwrap().into(),
            bytes: 0,
            drive: is.drive,
        };
        state.take_slot(own.as_ref().unwrap(), &running).unwrap()
    });
    let running: Vec<_> = running.collect();

    let delivery = case["offer"]["delivery"].as_str().unwrap();
    let known = match case["record"]["by"].as_str().unwrap() {
        "nobody" => None,
        by => {
            let key = Key::new(Side::Receiver, &peer, delivery);
            let items = items(&case["record"]["items"]);
            let mut journal = state.journal(&key, &peer, delivery, &items, None).unwrap();
            for id in case["record"]["saved"].as_array().into_iter().flatten() {
                let saved = ItemResult::new(id.as_str().unwrap(), Status::Saved);
                journal.note(&saved).unwrap();
            }
            drop(journal);
            let mut known = state.record(&key).unwrap().unwrap();
            known.by_grant = by == "grant";
            Some(known)
        }
    };

    let paired = state.peer(&peer).unwrap();
    let paired = paired.filter(|peer| peer.trust == crate::v2::Trust::Paired);
    let still = n("still_to_write").unwrap();
    let offered = Offered {
        by_pairing: case["on"] == true && case["offer"]["by"] == "pairing",
        paired: paired.as_ref(),
        delivery,
        items: &items(&case["offer"]["items"]),
        record: known.as_ref(),
        still_to_write: &|_| still,
        local: case["local_path"] == "now",
    };
    let free = n("free_bytes");
    let around = Around {
        now_ms: n("now_ms").unwrap(),
        homes: vec![home],
        free: &|_| free,
    };
    let uses = || state.get::<Uses>(&uses_key(&peer)).ok().flatten();
    let before = uses();
    // Read before the lock, it could be older than the last use of a delivery that
    // got the lock first, and look like a clock that was set back.
    let mut decision = state.charge_at(&offered, || {
        assert!(state.peers.try_lock().is_err());
        Around {
            homes: around.homes.clone(),
            ..around
        }
    });
    // Just before `accept`.
    if let Some(then) = case.get("then") {
        let first = covered(decision);
        let mut later = case.clone();
        merge(&mut later, then);
        if later["grant"]["revoked"] == true {
            state.revoke_receiving(&peer).unwrap();
        }
        state
            .change_grant_settings(|all| all.paused = later["paused"] == true)
            .unwrap();
        if later["folder"] == "missing" {
            std::fs::remove_dir(&inbox).unwrap();
        }
        let free = later["free_bytes"].as_u64();
        let around = Around {
            now_ms: later["now_ms"].as_u64().unwrap(),
            homes: around.homes.clone(),
            free: &|_| free,
        };
        let still = later["still_to_write"].as_u64().unwrap();
        let local = || later["local_path"] == "now";
        let why = state.again_at(&first, &|_| still, local, || around);
        decision = match why.unwrap() {
            Some(why) => {
                state.give_back(&first).unwrap();
                assert_eq!(uses().unwrap().uses, before.as_ref().unwrap().uses);
                Decision::Ask(why)
            }
            None => Decision::Cover(Box::new(first)),
        };
    }
    drop(running);
    // What is 24 hours old goes with the next write, so count what is new.
    let (deliveries, bytes, every) = match &decision {
        Decision::Cover(covered) if covered.used.is_some() => {
            let used = covered.used.as_ref().unwrap();
            let stored: Uses = state.get(&uses_key(&peer)).unwrap().unwrap();
            assert_eq!(stored.uses.last(), Some(used));
            (1, used.bytes, used.every)
        }
        _ => {
            // Neither the uses nor the time of the last one, unless it was
            // counted and given back.
            assert!(uses() == before || case.get("then").is_some());
            (0, 0, true)
        }
    };
    let said = match decision {
        Decision::Without => json!("without"),
        Decision::Ask(why) => json!({ "ask": why }),
        Decision::Cover(_) => json!("accept"),
    };
    let grant = state.get::<Value>(&grant_key(&peer)).unwrap();
    let ended = grant.is_some_and(|grant| grant["ended"] == true);
    (said, deliveries, bytes, every, ended)
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) -> bool {
    std::os::unix::fs::symlink(to, at).unwrap();
    true
}

/// An account on Windows may not be allowed to.
#[cfg(windows)]
fn link(to: &Path, at: &Path) -> bool {
    std::os::windows::fs::symlink_dir(to, at).is_ok()
}

fn table() -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let table = root.join("docs/protocol/extensions/receive-grants.json");
    serde_json::from_str(&std::fs::read_to_string(table).unwrap()).unwrap()
}

#[test]
fn every_case_of_the_rules_is_decided_as_they_say() {
    let table = table();
    let mut wrong = Vec::new();
    for case in table["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut all = table["base"].clone();
        merge(&mut all, &case["change"]);
        if let Some(then) = case.get("then") {
            all["then"] = then.clone();
        }
        let wanted = match case["result"].as_str().unwrap() {
            "ask" => json!({"ask": case["why"]}),
            other => json!(other),
        };
        let costs = |key: &str| case["costs"][key].as_u64();
        let wanted = (
            wanted,
            costs("deliveries").unwrap_or(0),
            costs("bytes").unwrap_or(0),
            case["costs"]["every"] != false,
            case["why"] == "ended" || case["notes_end"] == true,
        );
        let said = decide(&all);
        if said != wanted && !(cfg!(windows) && said.0.is_null()) {
            wrong.push(format!("{name}: {said:?}, not {wanted:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_folder_of_the_rules_is_refused_or_not_as_they_say() {
    let table = &table()["folders"];
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &Value| dir.path().join(name.as_str().unwrap());
    let links = table["links"].as_object().unwrap();
    let cases = table["cases"].as_array().unwrap();
    let named = cases.iter().map(|case| &case["folder"]);
    for folder in named.chain([&table["home"], &table["account_home"], &table["state"]]) {
        if folder != "/" && !links.contains_key(folder.as_str().unwrap()) {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
    }
    for (name, to) in links {
        if !link(&at(to), &dir.path().join(name)) {
            return;
        }
    }
    for case in cases {
        let folder = at(&case["folder"]).canonicalize().unwrap();
        let said = refused(
            &folder,
            &[at(&table["home"]), at(&table["account_home"])],
            &at(&table["state"]),
            &[],
        );
        assert_eq!(said.unwrap().is_some(), case["refused"] == true, "{case}");
    }
}

#[test]
fn every_act_of_the_person_does_what_the_rules_say() {
    for case in table()["acts"].as_array().unwrap() {
        let place = Place::new();
        let (state, store) = (&place.state, place.state.storage());
        if case["grants"] == 1 {
            place.grant(ReceiveLimits::default());
        }
        match case["settings"].as_str().unwrap() {
            "missing" => store.remove(SETTINGS).unwrap(),
            "failed" => store.save(SETTINGS, "{").unwrap(),
            "paused" => drop(state.pause_grants(true).unwrap()),
            other => panic!("{other}"),
        }
        let all = || -> Vec<_> {
            let keys = store.list("grant").unwrap().into_iter();
            keys.map(|key| store.load(&key).unwrap()).collect()
        };
        let before = all();
        let new = place.new_grant("me/inbox", ReceiveLimits::default());
        let lost = case["settings"] != "paused";
        let done = match case["act"].as_str().unwrap() {
            "grant" => state
                .grant_at(&new, Routes::Local, || place.around(NOW))
                .is_ok(),
            "set" => state.change_grant_settings(|all| all.stay_free = 1).is_ok(),
            "revoke" => state.revoke_receiving(&place.peer).unwrap(),
            "pause" => state.pause_grants(true).unwrap() == lost,
            "turn_on" => state.pause_grants(false).unwrap() == lost,
            other => panic!("{other}"),
        };
        assert_eq!(done, case["result"] == "done", "{case}");
        assert_eq!(all() == before, !done, "{case}");
        let after = match state.get::<GrantSettings>(SETTINGS) {
            Ok(None) => "missing",
            Ok(Some(all)) if all.paused => "paused",
            Ok(Some(_)) => "on",
            Err(_) => "failed",
        };
        assert_eq!(after, case["after"], "{case}");
    }
}

// --- What the table does not hold ---

#[test]
fn a_grant_is_made_only_where_the_rules_allow_one() {
    let place = Place::new();
    let make = |new: &NewGrant| {
        place
            .state
            .grant_at(new, Routes::Local, || place.around(NOW))
    };
    let to = |folder: &str| place.new_grant(folder, ReceiveLimits::default());

    let missing = make(&to("me/new"));
    assert!(matches!(missing, Err(GrantError::Folder(_))));
    assert!(!place.at("me/new").exists());
    let home = make(&to("me"));
    assert!(matches!(home, Err(GrantError::Refused(Refusal::Home))));
    let over = make(&NewGrant {
        until: Until::Ms(NOW),
        ..to("me/inbox")
    });
    assert!(matches!(over, Err(GrantError::Over)));
    let stranger = make(&NewGrant {
        peer: iroh::SecretKey::generate().public().to_string(),
        ..to("me/inbox")
    });
    assert!(matches!(stranger, Err(GrantError::NotPaired)));
    let nowhere = Around {
        homes: Vec::new(),
        ..place.around(NOW)
    };
    let nowhere = place
        .state
        .grant_at(&to("me/inbox"), Routes::Local, || nowhere);
    assert!(matches!(nowhere, Err(GrantError::Refused(Refusal::NoHome))));
    let unlocked = open(place.dir.path(), false);
    let unlocked = unlocked.grant_at(&to("me/inbox"), Routes::Local, || place.around(NOW));
    assert!(matches!(unlocked, Err(GrantError::State(_))));
    assert!(place.state.receive_grants().unwrap().is_empty());

    std::fs::create_dir_all(place.at("me/app/files")).unwrap();
    make(&to("me/app/files")).unwrap();
    let avoid = |s: &mut GrantSettings| s.avoid.push(place.at("me/app"));
    place.state.change_grant_settings(avoid).unwrap();
    let app = make(&to("me/app/files"));
    assert!(matches!(app, Err(GrantError::Refused(Refusal::State))));
    // Also the one that was made before.
    let late = place.offer(NOW, "d1", &[file(1)]);
    assert_eq!(why(&late), Some(WhyAsked::Folder));
    make(&to("me/inbox")).unwrap();
}

#[test]
fn a_grant_is_found_by_either_spelling_of_the_id() {
    let place = Place::new();
    let state = &place.state;
    let id: iroh::EndpointId = place.peer.parse().unwrap();
    let base32 = data_encoding::BASE32_NOPAD.encode(id.as_bytes());
    let spelled = |peer: &str| NewGrant {
        peer: peer.to_owned(),
        ..place.new_grant("me/inbox", ReceiveLimits::default())
    };
    for (made, revoked) in [(&base32, &place.peer), (&place.peer, &base32)] {
        state
            .grant_at(&spelled(made), Routes::Local, || place.around(NOW))
            .unwrap();
        let listed = state.receive_grants().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].peer, place.peer);
        covered(place.offer(NOW, made, &[file(1)]));
        assert!(state.revoke_receiving(revoked).unwrap());
        assert_eq!(
            why(&place.offer(NOW, "later", &[file(1)])),
            Some(WhyAsked::Revoked)
        );
        assert!(!state.revoke_receiving(made).unwrap());
    }
    let no_id = state.grant_at(&spelled("x"), Routes::Local, || place.around(NOW));
    assert!(matches!(no_id, Err(GrantError::NotPaired)));
    assert!(!state.revoke_receiving("x").unwrap());
}

#[test]
fn uses_stay_with_the_device_and_a_clock_that_was_ahead_is_cured() {
    let place = Place::new();
    let limits = ReceiveLimits {
        daily_deliveries: 2,
        ..ReceiveLimits::default()
    };
    place.grant(limits.clone());
    drop(covered(place.offer(NOW, "d1", &[file(1)])));
    drop(covered(place.offer(NOW + 9 * DAY_MS, "d2", &[file(1)])));
    // Back to the right time: the last use lies ahead, until a new grant.
    let back = place.offer(NOW + 1, "d3", &[file(1)]);
    assert_eq!(why(&back), Some(WhyAsked::Clock));
    place.state.unpair(&place.peer).unwrap();
    place.pair(PAIRED + 1);
    place.grant(limits);
    drop(covered(place.offer(NOW, "d3", &[file(1)])));
    let full = place.offer(NOW, "d4", &[file(1)]);
    assert_eq!(why(&full), Some(WhyAsked::DailyDeliveries));
}

#[test]
fn a_write_that_leaves_the_budget_still_takes_space_on_disk() {
    let place = Place::new();
    place.grant(ReceiveLimits::default());
    let first = covered(place.offer(NOW, "d", &[file(1)]));
    let reserve = GrantSettings::default().stay_free;
    let free = std::cell::Cell::new(reserve + 1);
    let around = Around {
        free: &|_| Some(free.get()),
        ..place.around(NOW)
    };
    let still = |_: &Path| {
        free.set(reserve);
        0
    };
    let again = place.state.again_at(&first, &still, || true, || around);
    assert_eq!(again.unwrap(), Some(WhyAsked::FreeSpace));
}

#[test]
fn what_runs_keeps_its_room_from_the_next_delivery() {
    let place = Place::new();
    place.grant(ReceiveLimits::default());
    let next = |over: u64| {
        let room = |_: &Path| Some(GrantSettings::default().stay_free + over);
        let paired = place.state.peer(&place.peer).unwrap();
        let offered = Offered {
            by_pairing: true,
            paired: paired.as_ref(),
            delivery: "d2",
            items: &[file(40)],
            record: None,
            still_to_write: &|_| 0,
            local: true,
        };
        place.state.charge_at(&offered, || Around {
            free: &room,
            ..place.around(NOW)
        })
    };
    let running = covered(place.offer(NOW, "d1", &[file(60)]));
    assert_eq!(why(&next(99)), Some(WhyAsked::FreeSpace));
    drop(covered(next(100)));
    drop(running);
    covered(next(40));
}

#[test]
fn what_ended_stays_ended_and_counting_brings_nothing_back() {
    let place = Place::new();
    place.grant(ReceiveLimits::default());
    let running = covered(place.offer(NOW, "d1", &[file(5)]));
    assert_eq!(place.state.gone_at(&running, || NOW), None);
    // A clock that is set back stops nothing that runs.
    assert_eq!(place.state.gone_at(&running, || NOW - 1), None);

    let pause = |on| move |s: &mut GrantSettings| s.paused = on;
    place.state.change_grant_settings(pause(true)).unwrap();
    assert_eq!(
        place.state.gone_at(&running, || NOW),
        Some(WhyAsked::Paused)
    );
    place.state.change_grant_settings(pause(false)).unwrap();
    assert_eq!(place.state.gone_at(&running, || NOW), None);

    place.grant(ReceiveLimits::default());
    assert_eq!(
        place.state.gone_at(&running, || NOW),
        Some(WhyAsked::Revoked)
    );

    assert!(place.state.revoke_receiving(&place.peer).unwrap());
    assert!(!place.state.revoke_receiving(&place.peer).unwrap());
    place.state.give_back(&running).unwrap();
    let list = place.state.grants_at(|| place.around(NOW)).unwrap();
    assert_eq!(list[0].not_now, Some(WhyAsked::Revoked));
    let details = list[0].details.as_ref().unwrap();
    // The use went, but not its time.
    assert_eq!((details.deliveries, details.last_use_ms), (0, Some(NOW)));

    // An end that was seen once holds also when the clock goes back.
    let until = NewGrant {
        until: Until::Ms(NOW + 10),
        ..place.new_grant("me/inbox", ReceiveLimits::default())
    };
    let clock = |time| {
        assert!(place.state.peers.try_lock().is_err());
        let lock = lock_file_in(&place.at("state"), "grants.lock").unwrap();
        assert!(matches!(
            lock.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        place.around(time)
    };
    place
        .state
        .grant_at(&until, Routes::Local, || clock(NOW))
        .unwrap();
    let running = covered(place.offer(NOW + 9, "d2", &[file(1)]));
    let list = place.state.grants_at(|| clock(NOW + 9)).unwrap();
    assert_eq!(list[0].not_now, None);
    // The grant ends while the final check waits for the store.
    let again = place
        .state
        .again_at(&running, &|_| 0, || true, || clock(NOW + 10));
    assert_eq!(again.unwrap(), Some(WhyAsked::Ended));
    let gone = place.state.gone_at(&running, || clock(NOW + 10).now_ms);
    assert_eq!(gone, Some(WhyAsked::Ended));
    let back = place.offer(NOW + 9, "d3", &[file(1)]);
    assert_eq!(why(&back), Some(WhyAsked::Ended));
}

/// A grant that a program from before "from anywhere" stored never gets wider,
/// and one that does not say where covers nothing.
#[test]
fn a_stored_local_grant_stays_local() {
    let place = Place::new();
    place.grant(ReceiveLimits::default());
    let storage = place.state.storage();
    let key = grant_key(&place.peer);
    let before = storage.load(&key).unwrap().unwrap();
    let says = r#""routes":"local""#;
    assert!(before.contains(says), "{before}");

    let away = |delivery: &str| {
        let paired = place.state.peer(&place.peer).unwrap();
        let offered = Offered {
            by_pairing: true,
            paired: paired.as_ref(),
            delivery,
            items: &[file(1)],
            record: None,
            still_to_write: &|_| 0,
            local: false,
        };
        why(&place.state.charge_at(&offered, || place.around(NOW)))
    };
    assert_eq!(away("d1"), Some(WhyAsked::NotLocal));
    drop(covered(place.offer(NOW, "d1", &[file(1)])));
    place.state.pause_grants(true).unwrap();
    place.state.pause_grants(false).unwrap();
    assert_eq!(storage.load(&key).unwrap().unwrap(), before);
    assert_eq!(away("d2"), Some(WhyAsked::NotLocal));

    let silent = before.replace(&format!("{says},"), "");
    assert_ne!(silent, before);
    storage.save(&key, &silent).unwrap();
    assert_eq!(away("d2"), Some(WhyAsked::Unreadable));
    let near = place.offer(NOW, "d2", &[file(1)]);
    assert_eq!(why(&near), Some(WhyAsked::Unreadable));

    // One from anywhere works away, and ends with its pairing like any other.
    let new = place.new_grant("me/inbox", ReceiveLimits::default());
    let anywhere = place
        .state
        .grant_at(&new, Routes::Anywhere, || place.around(NOW));
    anywhere.unwrap();
    assert_eq!(away("d2"), None);
    place.state.unpair(&place.peer).unwrap();
    place.pair(PAIRED);
    assert_eq!(away("d3"), Some(WhyAsked::Revoked));
}

#[test]
fn the_list_shows_what_was_used_and_what_runs() {
    let place = Place::new();
    place.grant(ReceiveLimits::default());
    let running = covered(place.offer(NOW + 5, "d1", &[file(7)]));
    let look = || {
        let mut list = place.state.grants_at(|| place.around(NOW + 5)).unwrap();
        (list[0].not_now, list.remove(0).details.unwrap())
    };
    let (not_now, details) = look();
    assert_eq!(not_now, None);
    assert_eq!((details.deliveries, details.bytes), (1, 7));
    assert_eq!((details.last_use_ms, details.running), (Some(NOW + 5), 1));
    drop(running);
    assert_eq!(look().1.running, 0);

    // A pause does not hide that one is revoked.
    place.state.pause_grants(true).unwrap();
    assert_eq!(look().0, Some(WhyAsked::Paused));
    place.state.revoke_receiving(&place.peer).unwrap();
    assert_eq!(look().0, Some(WhyAsked::Revoked));

    // One pairing that cannot be read does not hide the list.
    let key = format!("paired-{}", place.peer);
    place.state.storage().save(&key, "{}").unwrap();
    let list = place.state.grants_at(|| place.around(NOW)).unwrap();
    assert_eq!(list[0].not_now, Some(WhyAsked::Unreadable));
    place.state.storage().remove(&key).unwrap();
    place.pair(PAIRED);

    let key = grant_key(&place.peer);
    place.state.storage().save(&key, "{}").unwrap();
    let list = place.state.grants_at(|| place.around(NOW)).unwrap();
    assert_eq!(list[0].not_now, Some(WhyAsked::Unreadable));
}

/// A folder above it is moved, and a link leads to it from the old place.
#[cfg(unix)]
#[test]
fn a_link_above_the_folder_cannot_hide_where_it_is() {
    let place = Place::new();
    std::fs::create_dir_all(place.at("me/a/box")).unwrap();
    let new = place.new_grant("me/a/box", ReceiveLimits::default());
    place
        .state
        .grant_at(&new, Routes::Local, || place.around(NOW))
        .unwrap();
    std::fs::create_dir(place.at("me/.config")).unwrap();
    std::fs::rename(place.at("me/a"), place.at("me/.config/a")).unwrap();
    assert!(link(&place.at("me/.config/a"), &place.at("me/a")));
    let moved = place.offer(NOW, "d1", &[file(1)]);
    assert_eq!(why(&moved), Some(WhyAsked::Folder));
}

// --- Two programs on one store ---

const ROLE: &str = "PEERDROP_TEST_GRANT_ROLE";

/// Runs [`another_process`] as its own program.
fn start(place: &Place, role: &str) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["v2::grants::tests::another_process", "--exact", "--ignored"]);
    child.env(ROLE, role);
    child.env("PEERDROP_TEST_GRANT_DIR", place.dir.path());
    child.env("PEERDROP_TEST_GRANT_PEER", &place.peer);
    child.spawn().unwrap()
}

fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < Duration::from_secs(30), "{path:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "the tests below start it"]
fn another_process() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let dir = PathBuf::from(std::env::var("PEERDROP_TEST_GRANT_DIR").unwrap());
    let peer = std::env::var("PEERDROP_TEST_GRANT_PEER").unwrap();
    let state = open(&dir, true);
    let ask = |id: &str| offer(&state, &dir, &peer, NOW, id, &[file(1)]);
    if role == "hold" {
        let _held = covered(ask("held"));
        std::fs::write(dir.join("holds"), "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    std::fs::write(dir.join(format!("{role}-ready")), "").unwrap();
    wait_for(&dir.join("go"));
    let took = (0..40).filter(|n| why(&ask(&format!("{role}-{n}"))).is_none());
    std::fs::write(dir.join(&role), took.count().to_string()).unwrap();
}

#[test]
fn two_programs_never_pass_a_limit_together() {
    let place = Place::new();
    place.grant(ReceiveLimits {
        daily_deliveries: 30,
        at_once: 9,
        ..ReceiveLimits::default()
    });
    let programs = ["one", "two"];
    let children = programs.map(|role| start(&place, role));
    for role in programs {
        wait_for(&place.at(&format!("{role}-ready")));
    }
    std::fs::write(place.at("go"), "").unwrap();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let took = programs.map(|role| {
        let took = std::fs::read_to_string(place.at(role)).unwrap();
        took.parse::<usize>().unwrap()
    });
    let uses: Uses = place.state.get(&uses_key(&place.peer)).unwrap().unwrap();
    assert_eq!((took[0] + took[1], uses.uses.len()), (30, 30), "{took:?}");
}

#[test]
fn a_program_that_crashes_keeps_its_use_and_frees_its_place() {
    let place = Place::new();
    place.grant(ReceiveLimits {
        at_once: 1,
        daily_deliveries: 2,
        ..ReceiveLimits::default()
    });
    let mut child = start(&place, "hold");
    wait_for(&place.at("holds"));
    let busy = place.offer(NOW, "d1", &[file(1)]);
    assert_eq!(why(&busy), Some(WhyAsked::AtOnce));
    child.kill().unwrap();
    child.wait().unwrap();
    drop(covered(place.offer(NOW, "d1", &[file(1)])));
    let full = place.offer(NOW, "d2", &[file(1)]);
    assert_eq!(why(&full), Some(WhyAsked::DailyDeliveries));
}
