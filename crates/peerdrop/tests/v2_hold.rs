//! What a recipient signs for a holder (v2 §11.11): the vectors of
//! `hold-v2.json`, which the Python peer takes too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use iroh::SecretKey;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::v2::Message;
use peerdrop::v2::hold::{
    Held, HoldAnswer, HoldRoom, Holder, Invalid, Outcome, Permission, Placement, Statement, Taken,
};
use serde_json::{Value, json};

fn all() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/hold-v2.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}

fn number(value: &Value, key: &str) -> u64 {
    value[key].as_u64().unwrap()
}

fn permission(case: &Value) -> Result<Permission, Invalid> {
    let statement = serde_json::from_value::<Statement>(case["statement"].clone());
    Permission::read(&statement.map_err(|_| Invalid)?, text(case, "recipient"))
}

fn held(value: &Value) -> Held<'_> {
    Held {
        hold_id: text(value, "hold_id"),
        recipient: text(value, "recipient"),
        sender: text(value, "sender"),
        sealed_blake3: text(value, "sealed_blake3"),
    }
}

fn recipient(all: &Value) -> SecretKey {
    let seed = text(&all["keys"]["recipient"], "secret_seed");
    let seed = data_encoding::HEXLOWER.decode(seed.as_bytes()).unwrap();
    SecretKey::from_bytes(&seed.try_into().unwrap())
}

#[test]
fn permissions_to_take_and_to_refuse() {
    for case in all()["permissions"].as_array().unwrap() {
        let read = permission(case);
        if case["valid"] == json!(false) {
            assert_eq!(read, Err(Invalid), "{}", case["name"]);
            continue;
        }
        let read = serde_json::to_value(read.unwrap()).unwrap();
        for (name, value) in read.as_object().unwrap() {
            assert_eq!(value, &case["reads"][name], "{}: {name}", case["name"]);
        }
    }
}

#[test]
fn a_permission_covers_only_what_it_names() {
    for case in all()["placements"].as_array().unwrap() {
        let asked = &case["placement"];
        let allows = permission(case).unwrap().allows(&Placement {
            sender: text(asked, "sender"),
            holder: text(asked, "holder"),
            sealed_bytes: number(asked, "sealed_bytes"),
            now_ms: number(asked, "now_ms"),
        });
        assert_eq!(json!(allows), case["allows"], "{}", case["name"]);
    }
}

#[test]
fn only_the_recipient_ends_a_send() {
    for case in all()["results"].as_array().unwrap() {
        let statement = serde_json::from_value(case["statement"].clone()).unwrap();
        let read = Outcome::read(&statement, &held(&case["held"])).ok();
        assert_eq!(json!(read), case["outcome"], "{}", case["name"]);
    }
}

/// The vectors are signed by PyNaCl, and the Python peer signs the same ones.
#[test]
fn it_signs_what_the_python_peer_signs() {
    let all = all();
    let secret = recipient(&all);
    for case in all["signs"]["permissions"].as_array().unwrap() {
        let body = &case["body"];
        let holder = match text(body, "holder") {
            "any" => Holder::Any,
            id => Holder::Named(id.into()),
        };
        let permission = Permission {
            seal_key: None,
            permission_id: text(body, "permission_id").into(),
            recipient: text(body, "recipient").into(),
            sender: text(body, "sender").into(),
            holder,
            max_sealed_bytes: number(body, "max_sealed_bytes"),
            signed_ms: number(body, "signed_ms"),
            expires_at_ms: number(body, "expires_at_ms"),
        };
        let signed = permission.sign(&secret).unwrap();
        assert_eq!(json!(signed), case["statement"]);
        assert_eq!(permission.sign(&SecretKey::generate()), Err(Invalid));
        let unclear = Permission {
            holder: Holder::Named("any".into()),
            ..permission.clone()
        };
        assert_eq!(unclear.sign(&secret), Err(Invalid));
        let endless = Permission {
            expires_at_ms: permission.signed_ms,
            ..permission
        };
        assert_eq!(endless.sign(&secret), Err(Invalid));
    }
    for case in all["signs"]["results"].as_array().unwrap() {
        let body = &case["body"];
        let outcome = match text(body, "outcome") {
            "saved" => Outcome::Saved,
            "declined" => Outcome::Declined,
            _ => Outcome::Withdrawn,
        };
        let now = number(body, "signed_ms");
        let signed = outcome.sign(&secret, &held(body), now).unwrap();
        assert_eq!(json!(signed), case["statement"]);
        let other = outcome.sign(&SecretKey::generate(), &held(body), now);
        assert_eq!(other, Err(Invalid));
    }
}

#[test]
fn a_holder_replies_to_each_request() {
    let all = all();
    let [known, me] = ["sender", "holder"].map(|name| text(&all["keys"][name], "peer_id"));
    for case in all["rooms"].as_array().unwrap() {
        let state = State::new(Memory::default());
        let link = Link::new(known.to_owned(), Mode::Push);
        state.import_paired(link, "a phone", 1).unwrap();
        let totals = &case["totals"];
        let room = totals["bytes"].as_u64().map(|max_bytes| HoldRoom {
            max_bytes,
            max_placements: totals["placements"].as_u64().unwrap() as usize,
            strangers_max_bytes: totals["strangers_bytes"].as_u64(),
            strangers: serde_json::from_value(totals["strangers"].clone()).unwrap_or_default(),
        });
        state.open_hold_room(room).unwrap();
        for step in case["steps"].as_array().unwrap() {
            let app = match text(&step["app"], "word") {
                "yes" => HoldAnswer::Allow {
                    expires_at_ms: step["app"]["expires_at_ms"].as_u64(),
                },
                "full" => HoldAnswer::Full,
                _ => HoldAnswer::Denied,
            };
            let (from, now) = (text(step, "from"), number(step, "now_ms"));
            let app = (app, step["free"].as_u64());
            let address = step["address"].as_str().map(|ip| ip.parse().unwrap());
            let reply = match Message::parse(step["message"].to_string().as_bytes()) {
                Ok(Message::Hold(asked)) => state
                    .answer_hold_at(&asked, me, (from, address), app, now)
                    .ok(),
                _ => None,
            };
            let reply = match reply {
                Some(reply) => json!(reply.map(|reply| Message::Hold(Box::new(reply)))),
                None => json!("malformed"),
            };
            assert_eq!(reply, step["reply"], "{}: {step}", case["name"]);
        }
    }
}

/// As the kit asks it, so that both read a case in the same way.
#[allow(dead_code)]
#[path = "../../peerdrop-cli/examples/kit_vectors.rs"]
mod kit_vectors;

#[test]
fn a_holder_takes_an_upload() {
    let all = all();
    for case in all["uploads"].as_array().unwrap() {
        let mut asked = case.clone();
        asked["holder"] = all["keys"]["holder"]["peer_id"].clone();
        asked["known"] = all["keys"]["sender"]["peer_id"].clone();
        asked["sealed_hex"] = all["upload_sealed_hex"].clone();
        let answer = kit_vectors::answer("hold_upload", &asked).unwrap();
        let steps = case["steps"].as_array().unwrap();
        assert_eq!(answer["replies"].as_array().unwrap().len(), steps.len());
        for (step, reply) in steps.iter().zip(answer["replies"].as_array().unwrap()) {
            assert_eq!(*reply, step["reply"], "{}: {step}", case["name"]);
        }
    }
}

/// Before any offer: whether the file may come, and what is signed instead.
#[tokio::test]
async fn a_recipient_replies_to_each_holder() {
    let all = all();
    let me = recipient(&all);
    let private = text(&all["sealing"], "recipient_private").as_bytes();
    let private = data_encoding::HEXLOWER.decode(private).unwrap();
    let private: [u8; 32] = private.try_into().unwrap();
    for case in all["pickups"].as_array().unwrap() {
        let state = Arc::new(State::new(Memory::default()));
        let steps = case["steps"].as_array().unwrap();
        let start = number(&steps[0], "now_ms");
        let ids = |name: &str| {
            let ids = case[name].as_array().unwrap().iter();
            ids.map(|id| id.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        for id in ids("known").into_iter().chain(ids("blocked")) {
            let link = Link::new(id.clone(), Mode::Push);
            state.import_paired(link, &id, 1).unwrap();
        }
        for id in ids("blocked") {
            state.unpair(&id).unwrap();
        }
        for live in case["live"].as_array().unwrap() {
            let live = serde_json::from_value(live.clone()).unwrap();
            let id = me.public().to_string();
            state.give_as_vector(&id, &live, private, start).unwrap();
        }
        let auto = case["auto"].as_bool().unwrap();
        for step in steps {
            let (from, now) = (text(step, "from"), number(step, "now_ms"));
            let reply = match Message::parse(step["message"].to_string().as_bytes()) {
                Ok(Message::Hold(asked)) => {
                    let reply = state.answer_pickup_at(&me, auto, &asked, from, now);
                    match reply.await.ok() {
                        // With nothing of its own, it answers as a holder.
                        Some(None) if asked.op == "status" => {
                            let app = (HoldAnswer::Denied, None);
                            let me = me.public().to_string();
                            state
                                .answer_hold_at(&asked, &me, (from, None), app, now)
                                .ok()
                        }
                        reply => reply,
                    }
                }
                _ => None,
            };
            let reply = match reply {
                Some(reply) => json!(reply.map(|reply| Message::Hold(Box::new(reply)))),
                None => json!("malformed"),
            };
            assert_eq!(reply, step["reply"], "{}: {step}", case["name"]);
        }
    }
}

#[test]
fn a_sender_replies_to_each_request() {
    let all = all();
    let [from, me] = ["recipient", "sender"].map(|name| text(&all["keys"][name], "peer_id"));
    for case in all["conversations"].as_array().unwrap() {
        let (mut taken, mut now) = (Taken::default(), 0);
        for step in case["steps"].as_array().unwrap() {
            now = number(step, "now_ms");
            let reply = match Message::parse(step["message"].to_string().as_bytes()) {
                Ok(Message::Hold(asked)) => taken.answer(&asked, me, from, now),
                _ => Err(Invalid),
            };
            let reply = match reply {
                Ok(reply) => json!(reply.map(|reply| Message::Hold(Box::new(reply)))),
                Err(Invalid) => json!("malformed"),
            };
            assert_eq!(reply, step["reply"], "{}: {step}", case["name"]);
        }
        let usable = taken.usable(from, now).into_iter();
        let usable: Vec<_> = usable.map(|(_, p)| p.permission_id).collect();
        assert_eq!(json!(usable), case["usable"], "{}", case["name"]);
    }
    // A field given twice, which no JSON value can show.
    let twice = br#"{"type":"x-peerdrop-hold","op":"allow","permission":{"body":"a","body":"a","sig":"b"}}"#;
    assert!(Message::parse(twice).is_err());
}

#[test]
fn upload_frames() {
    let all = all();
    for (kind, cases) in all["upload_frames"].as_object().unwrap() {
        for case in cases.as_array().unwrap() {
            let parsed = Message::parse(case.to_string().as_bytes());
            if kind == "malformed" {
                assert!(parsed.is_err());
            } else {
                assert_eq!(json!(parsed.unwrap()), *case);
            }
        }
    }
}
