//! Volunteer relays (v2 §11.8): the vectors of `relay-list-v2.json`, which the
//! Python peer takes too.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use iroh::SecretKey;
use peerdrop::v2::relays::{self, Body, Entry, Message, Seed};
use serde_json::Value;

fn all() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/relay-list-v2.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key].as_array().unwrap()
}

fn name(case: &Value) -> &str {
    case["name"].as_str().unwrap()
}

fn entries(value: &Value) -> Vec<Entry> {
    let all = value.as_array().unwrap().iter();
    all.filter_map(|e| serde_json::from_value(e.clone()).ok())
        .collect()
}

fn text_of(case: &Value) -> Vec<u8> {
    if let Some(text) = case["text"].as_str() {
        return text.into();
    }
    let repeat = &case["repeat"];
    let part = |key: &str| repeat[key].as_str().unwrap();
    let count = usize::try_from(repeat["count"].as_u64().unwrap()).unwrap();
    let items = vec![part("item"); count].join(",");
    format!("{}{items}{}", part("start"), part("end")).into()
}

/// Every order of `items`.
fn orders<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut all = Vec::new();
    for at in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(at);
        for mut order in orders(&rest) {
            order.insert(0, first.clone());
            all.push(order);
        }
    }
    all
}

#[test]
fn entries_to_take_and_to_refuse() {
    let all = all();
    let prefix = data_encoding::HEXLOWER.decode(all["prefix_hex"].as_str().unwrap().as_bytes());
    assert_eq!(prefix.unwrap(), relays::PREFIX);
    for case in list(&all, "entries") {
        let now = case["now"].as_u64().unwrap();
        let read = serde_json::from_value::<Entry>(case["entry"].clone())
            .map_err(|_| relays::Invalid)
            .and_then(|entry| entry.read(now));
        if !case["valid"].as_bool().unwrap() {
            assert_eq!(read, Err(relays::Invalid), "{}", name(case));
            continue;
        }
        let body = read.unwrap_or_else(|_| panic!("{}", name(case)));
        let wanted = &case["reads"];
        assert_eq!(body.key, wanted["key"], "{}", name(case));
        assert_eq!(body.url, wanted["url"], "{}", name(case));
        assert_eq!(body.signed, wanted["signed"], "{}", name(case));
        assert_eq!(body.expires, wanted["expires"], "{}", name(case));
        let limits = body.limits.unwrap_or_default();
        for (field, got) in [
            ("device_rate", limits.device_rate),
            ("total_rate", limits.total_rate),
            ("cap_left", limits.cap_left),
        ] {
            assert_eq!(got, wanted["limits"][field].as_u64(), "{}", name(case));
        }
    }
}

#[test]
fn roles_never_make_an_entry_invalid() {
    for case in list(&all(), "roles") {
        let entry = &entries(&serde_json::json!([case["entry"]]))[0];
        assert!(entry.read(case["now"].as_u64().unwrap()).is_ok());
        let roles: Vec<&str> = list(case, "roles")
            .iter()
            .map(|r| r.as_str().unwrap())
            .collect();
        for role in ["relay", "rendezvous", "later-role", "r0", "r8"] {
            assert_eq!(
                entry.has_role(role),
                roles.contains(&role),
                "{}",
                name(case)
            );
        }
    }
    let secret = SecretKey::from_bytes(&[7; 32]);
    let body = Body {
        key: secret.public().to_string(),
        url: "https://relay.example/".into(),
        signed: 100,
        expires: 200,
        limits: None,
    };
    let entry = Entry::sign_with_roles(&secret, &body, &["relay", "rendezvous"]);
    assert_eq!(entry.read(150), Ok(body));
    assert!(entry.has_role(relays::ROLE_RELAY) && entry.has_role(relays::ROLE_RENDEZVOUS));
}

#[test]
fn a_peer_signs_what_it_reads() {
    for held in list(&all(), "keys") {
        let seed = data_encoding::HEXLOWER.decode(held["secret_seed"].as_str().unwrap().as_bytes());
        let secret = SecretKey::from_bytes(&seed.unwrap().try_into().unwrap());
        let key = held["key"].as_str().unwrap().to_owned();
        assert_eq!(secret.public().to_string(), key);
        let body = Body {
            key,
            url: "https://relay.example/".into(),
            signed: 100,
            expires: 200,
            limits: None,
        };
        let entry = Entry::sign(&secret, &body);
        assert_eq!(entry.read(150), Ok(body));
        assert_eq!(entry.read(200), Err(relays::Invalid));
    }
}

#[test]
fn merges_in_every_order() {
    for case in list(&all(), "merges") {
        let now = case["now"].as_u64().unwrap();
        let copies: Vec<Vec<Entry>> = list(case, "copies").iter().map(entries).collect();
        let result = entries(&case["result"]);
        for order in orders(&copies) {
            let merged = relays::merge(order.into_iter().flatten(), now);
            assert_eq!(merged, result, "{}", name(case));
        }
        // Associative and idempotent: merged in two steps, and with itself.
        for cut in 0..=copies.len() {
            let first = relays::merge(copies[..cut].iter().flatten().cloned(), now);
            let rest = copies[cut..].iter().flatten().cloned();
            let both = relays::merge(first.into_iter().chain(rest), now);
            assert_eq!(both, result, "{}", name(case));
            let twice = both.iter().chain(&both).cloned();
            assert_eq!(relays::merge(twice, now), both, "{}", name(case));
        }
    }
}

#[test]
fn a_list_keeps_512_entries() {
    let entry = |n: usize| {
        let mut seed = [0; 32];
        seed[..2].copy_from_slice(&u16::try_from(n).unwrap().to_le_bytes());
        let secret = SecretKey::from_bytes(&seed);
        let body = Body {
            key: secret.public().to_string(),
            url: "https://relay.example/".into(),
            signed: 1000 + n as u64 / 2,
            expires: 5000,
            limits: None,
        };
        Entry::sign(&secret, &body)
    };
    let all: Vec<Entry> = (0..520).map(entry).collect();
    let whole = relays::merge(all.iter().cloned(), 2000);
    assert_eq!(whole.len(), relays::MAX_LIST);
    let read: Vec<Body> = whole.iter().map(|e| e.read(2000).unwrap()).collect();
    assert!(read.is_sorted_by(|a, b| a.key < b.key));
    assert_eq!(read.iter().map(|b| b.signed).min(), Some(1004));
    let overlap = all[..300].iter().chain(&all[200..]).cloned();
    assert_eq!(relays::merge(overlap, 2000), whole);
    let late = relays::merge(all[300..].iter().cloned(), 2000);
    let steps = late.into_iter().chain(all[..300].iter().cloned());
    assert_eq!(relays::merge(steps, 2000), whole);
}

#[test]
fn copies_to_take_and_to_refuse() {
    for case in list(&all(), "copies") {
        let read = relays::copy_entries(&text_of(case));
        if case["refused"].as_bool() == Some(true) {
            assert_eq!(read, Err(relays::Invalid), "{}", name(case));
            continue;
        }
        let entries = read.unwrap_or_else(|_| panic!("{}", name(case)));
        let valid = relays::merge(entries, case["now"].as_u64().unwrap());
        assert_eq!(valid.len() as u64, case["entries"], "{}", name(case));
        let again = relays::copy_entries(relays::write_copy(&valid).as_bytes());
        assert_eq!(again, Ok(valid), "{}", name(case));
    }
}

#[test]
fn what_a_relay_answers_to_a_summary() {
    let all = all();
    let now = all["merges"][0]["now"].as_u64().unwrap();
    for case in list(&all, "differences") {
        let have: BTreeMap<String, u64> = serde_json::from_value(case["have"].clone()).unwrap();
        let (got, want) = relays::difference(&entries(&case["held"]), &have, now);
        assert_eq!(got, entries(&case["entries"]), "{}", name(case));
        assert_eq!(serde_json::json!(want), case["want"], "{}", name(case));
    }
}

#[test]
fn seeds_to_take_and_to_refuse() {
    for case in list(&all(), "seeds") {
        let read = Seed::parse(case["seed"].to_string().as_bytes());
        if !case["valid"].as_bool().unwrap() {
            assert_eq!(read, Err(relays::Invalid), "{}", name(case));
            continue;
        }
        let seed = read.unwrap_or_else(|_| panic!("{}", name(case)));
        let used = seed.relays_at(case["now"].as_u64().unwrap()) == seed.relays;
        assert_eq!(used, case["relays_used"], "{}", name(case));
    }
}

#[test]
fn messages_of_the_list() {
    let all = all();
    let parse = |case: &Value| Message::parse(case["message"].to_string().as_bytes());
    for case in list(&all["messages"], "valid") {
        let message = parse(case).unwrap_or_else(|_| panic!("{}", name(case)));
        let again = serde_json::to_vec(&message).unwrap();
        assert_eq!(Message::parse(&again), Ok(message), "{}", name(case));
    }
    for case in list(&all["messages"], "malformed") {
        assert_eq!(parse(case), Err(relays::Invalid), "{}", name(case));
    }
}
