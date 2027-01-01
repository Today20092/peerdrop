//! The v2 vectors of `docs/protocol/fixtures`, against the wire rules of
//! `peerdrop::v2`. They were made without this library.
#![allow(clippy::unwrap_used)]

use peerdrop::link::{Link, Mode as LinkMode};
use peerdrop::token::{Operation, Secret};
use peerdrop::v2;
use peerdrop::v2::{
    BAO_CHUNK_LOG, DataHeader, Direct, Direction, FrameLimits, Frames, GREETING, Hello, Item,
    Limits, Message, Mode, Negotiated, PathKind, Proof, RoutePolicy, Services, capability,
    fingerprint, link, token_id,
};
use peerdrop::wire::{DeclineReason, WireError};
use serde_json::{Value, json};

fn load(name: &str) -> Value {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/protocol/fixtures/");
    let text = std::fs::read_to_string(format!("{dir}{name}.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a Vec<Value> {
    value[key].as_array().unwrap()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_else(|| panic!("{key}"))
}

fn hex(value: &Value, key: &str) -> Vec<u8> {
    let text = text(value, key).as_bytes();
    data_encoding::HEXLOWER.decode(text).unwrap()
}

fn read(frame: &[u8]) -> Result<Message, WireError> {
    let mut frames = Frames::default();
    frames.push(frame);
    let message = frames.next(FrameLimits::of(&Limits::OURS))?;
    Ok(message.expect("a whole frame"))
}

/// The capabilities that a message needs (§4.3), of those that are here.
fn needs(message: &Value) -> Vec<&'static str> {
    let kind = text(message, "type");
    let paged = kind == "manifest_ack" || !message["page_index"].is_null();
    let delivery = ["delivery_check", "delivery_status"].contains(&kind);
    let mut items = message["items"].as_array().into_iter().flatten();
    let ranges = kind == "range_request" || items.any(|item| !item["ranges"].is_null());
    let pause = kind == "pause" || !message["item_ids"].is_null();
    let needs = [
        ("fetch", kind == "fetch"),
        ("paged_manifest", paged),
        ("delivery", delivery),
        ("bao_ranges", ranges),
        ("pause", pause),
    ];
    let needs = needs.into_iter().filter(|(_, needed)| *needed);
    needs.map(|(name, _)| name).collect()
}

/// `message` as it is written again: without `null`s and unknown fields, and
/// with every later code as its fallback.
fn as_written(message: &Value) -> Value {
    fn clean(value: &Value) -> Value {
        match value {
            Value::Object(fields) => {
                let kept = fields
                    .iter()
                    .filter(|(name, value)| !value.is_null() && !name.contains("later"));
                kept.map(|(name, value)| (name.clone(), clean(value)))
                    .collect()
            }
            Value::Array(all) => all.iter().map(clean).collect(),
            other => other.clone(),
        }
    }
    clean(message)
}

/// `value` as a later version may send it: with one more field in every object (§3.2).
fn extended(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: serde_json::Map<_, _> = fields
                .iter()
                .map(|(name, value)| (name.clone(), extended(value)))
                .collect();
            fields.insert("x_later".into(), json!({"a": [1]}));
            Value::Object(fields)
        }
        Value::Array(items) => items.iter().map(extended).collect(),
        other => other.clone(),
    }
}

#[test]
fn unknown_fields_change_nothing() {
    for case in list(&load("control-v2"), "valid") {
        let parse = |message: &Value| Message::parse(message.to_string().as_bytes()).unwrap();
        let message = &case["message"];
        assert_eq!(
            parse(&extended(message)),
            parse(message),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn control_messages() {
    let all = load("control-v2");
    let mut written = 0;
    for case in list(&all, "valid") {
        let (name, message) = (text(case, "name"), &case["message"]);
        let read = read(&hex(case, "frame_hex"));
        let read = read.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read.needs(), needs(message), "{name}");
        let again = read.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        let again: Value = serde_json::from_slice(&again[4..]).unwrap();
        // Codes and kinds of a later version read as their fallback.
        let later = message.to_string().contains("later") || name.contains("unknown item kind");
        if !later && !name.contains("unknown fields") {
            assert_eq!(again, as_written(message), "{name}");
            written += 1;
        }
    }
    assert!(written > 30, "only {written} were compared");
    for key in ["malformed", "raw"] {
        for case in list(&all, key) {
            let read = read(&hex(case, "frame_hex"));
            assert!(read.is_err(), "{}: {read:?}", text(case, "name"));
        }
    }
    for case in list(&all, "semantic") {
        let read = Message::parse(case["message"].to_string().as_bytes());
        let good = match (read, &case["offer"]) {
            (Err(_), _) => false,
            (Ok(message), offer) => {
                let offer = Message::parse(offer.to_string().as_bytes()).unwrap();
                let Message::Offer(offer) = offer else {
                    panic!("no offer");
                };
                match message {
                    Message::Accept(accept) => accept.check(&offer).is_ok(),
                    Message::Complete(complete) => complete.check(&offer).is_ok(),
                    other => panic!("{other:?}"),
                }
            }
        };
        assert!(!good, "{}", text(case, "name"));
    }
    for case in list(&all, "not_negotiated") {
        let message = &case["message"];
        match Message::parse(message.to_string().as_bytes()) {
            // Known, so that it can be answered: never as an offer without it.
            Ok(Message::Offer(offer)) if case["capability"] == "token" => {
                assert_eq!(case["result"], "token_invalid");
                assert!(offer.auth.is_some());
            }
            Ok(Message::Fetch(fetch)) if case["capability"] == "token" => {
                assert_eq!(case["result"], "token_invalid");
                assert!(fetch.auth.is_some());
            }
            // This peer knows it, and `session` refuses it from one that does not.
            Ok(known) => assert!(known.needs().contains(&text(case, "capability"))),
            read => assert_eq!(read, Err(WireError::Malformed), "{message}"),
        }
    }
}

#[test]
fn messages_of_a_meeting_by_code() {
    let all = load("spake2-v2");
    let parse = |case: &Value| Message::parse(case["message"].to_string().as_bytes());
    for case in list(&all["messages"], "valid") {
        let read = parse(case).unwrap_or_else(|e| panic!("{}: {e}", text(case, "name")));
        let again = read.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        let again: Value = serde_json::from_slice(&again[4..]).unwrap();
        assert_eq!(
            again,
            as_written(&case["message"]),
            "{}",
            text(case, "name")
        );
    }
    for case in list(&all["messages"], "malformed") {
        assert_eq!(
            parse(case),
            Err(WireError::Malformed),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn later_codes_read_as_their_fallback() {
    let reason = |code: &str| {
        let message = json!({"type": "decline", "transfer_id": "t", "reason": code});
        match Message::parse(message.to_string().as_bytes()) {
            Ok(Message::Decline(decline)) => decline.reason,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(reason("later"), DeclineReason::Internal);
    assert_eq!(reason("route_policy"), DeclineReason::RoutePolicy);
    assert_eq!(reason("manifest_invalid"), DeclineReason::ManifestInvalid);
    assert_eq!(reason("no_answer"), DeclineReason::NoAnswer);
}

/// serde would also read a message, or an item, from a list of its fields.
#[test]
fn a_list_is_not_an_object() {
    for text in [
        r#"["probe"]"#,
        r#"{"type":"offer","transfer_id":"t","items":[["1","file","a"]]}"#,
        r#"{"type":"accept","transfer_id":"t","items":[["1"]]}"#,
        r#"{"type":"offer","transfer_id":"t","auth":["a","b"],"items":[{"id":"1","kind":"file","path":"a"}]}"#,
    ] {
        assert!(Message::parse(text.as_bytes()).is_err(), "{text}");
    }
}

/// A length over the limit fails before one byte of its payload came.
#[test]
fn long_frames_fail_on_their_length() {
    let all = load("control-v2");
    let first = |prefix: &[u8], limits| {
        let mut frames = Frames::default();
        frames.push(prefix);
        frames.next(limits)
    };
    for case in list(&all, "too_long") {
        let name = text(case, "name");
        let allowed = case["allowed"].as_u64().unwrap() as u32;
        let limits = FrameLimits {
            list: allowed as usize,
            control: 4096,
        };
        let over = first(&hex(case, "prefix_hex"), limits);
        assert_eq!(
            over,
            Err(WireError::TooLong(allowed as usize + 1)),
            "{name}"
        );
        assert_eq!(first(&allowed.to_be_bytes(), limits), Ok(None), "{name}");
    }
    assert_eq!(GREETING.list, 4096);
    // A message without a list has the lower limit, also where a list may come.
    let mut frames = Frames::default();
    let long = format!(r#"{{"type":"probe","later":"{}"}}"#, "x".repeat(5000));
    frames.push(&(long.len() as u32).to_be_bytes());
    frames.push(long.as_bytes());
    let limits = FrameLimits {
        list: 65536,
        control: 4096,
    };
    assert_eq!(frames.next(limits), Err(WireError::TooLong(long.len())));
}

#[test]
fn limits() {
    let all = load("limits-v2");
    for case in list(&all, "boundaries") {
        let hello = json!({
            "type": "hello",
            "protocol": 2,
            "capabilities": [],
            "limits": case["limits"],
            "route_policy": "auto",
        });
        let read = Message::parse(hello.to_string().as_bytes());
        assert_eq!(json!(read.is_ok()), case["valid"], "{}", text(case, "name"));
    }
    for case in list(&all, "effective") {
        let with = |value: &Value| -> Limits {
            let mut limits = serde_json::to_value(Limits::OURS).unwrap();
            limits[text(case, "limit")] = value.clone();
            serde_json::from_value(limits).unwrap()
        };
        let (one, other) = (with(&case["one"]), with(&case["other"]));
        for effective in [one.effective(&other), other.effective(&one)] {
            let effective = serde_json::to_value(effective).unwrap();
            let effective = effective.get(text(case, "limit")).unwrap_or(&Value::Null);
            assert_eq!(effective, &case["effective"], "{case}");
        }
    }
    assert!(Limits::OURS.valid());
    assert_eq!(all["bao_chunk_log"], BAO_CHUNK_LOG);
}

const PEER: &str = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";

/// A checked hello, with `fields` over the smallest one.
fn hello(fields: Value) -> Hello {
    let mut hello = json!({
        "type": "hello",
        "protocol": 2,
        "capabilities": [],
        "limits": Limits { max_concurrent_transfers: Some(4), ..Limits::OURS },
        "route_policy": "auto",
        "challenge": "5f".repeat(32),
    });
    for (name, value) in fields.as_object().unwrap() {
        hello[name] = value.clone();
    }
    match Message::parse(hello.to_string().as_bytes()) {
        Ok(Message::Hello(hello)) => hello,
        other => panic!("{other:?}"),
    }
}

fn negotiated(one: Value, other: Value) -> Negotiated {
    Negotiated::new(PEER.parse().unwrap(), hello(one), hello(other))
}

#[test]
fn reserved_names_cannot_be_app_messages() {
    let cases = load("experiments-v2");
    let ours = Hello::ours(None);
    for group in ["reserved", "invalid", "app"] {
        for value in list(&cases, group) {
            let name = value.as_str().unwrap();
            assert!(!ours.capabilities.iter().any(|c| c == name), "{name}");
            let message = json!({"type": name}).to_string();
            let read = Message::parse(message.as_bytes());
            assert_eq!(
                matches!(read, Ok(Message::Extension(_))),
                group == "app",
                "{name}"
            );
            if group != "invalid" {
                let theirs = hello(json!({"capabilities": ["multi_transfer", name]}));
                let session = Negotiated::new(PEER.parse().unwrap(), ours.clone(), theirs);
                assert!(session.has("multi_transfer"));
                assert!(!session.has(name), "{name}");
            }
        }
    }
}

#[test]
fn capabilities_that_both_have() {
    let all = load("hello-v2");
    let names = |value: &Value| -> Vec<&'static str> {
        // `require` names what is missing, in code.
        let names = value.as_array().unwrap().iter();
        names
            .map(|n| &*n.as_str().unwrap().to_owned().leak())
            .collect()
    };
    for case in list(&all, "capabilities") {
        let name = text(case, "name");
        let [one, other] = ["one", "other"].map(|k| json!({"capabilities": case[k]}));
        for both in [
            negotiated(one.clone(), other.clone()),
            negotiated(other, one),
        ] {
            for capability in names(&case["negotiated"]) {
                assert!(both.has(capability), "{name}: {capability}");
                assert!(both.require(capability).is_ok(), "{name}: {capability}");
            }
            for capability in names(&case["refused"]) {
                assert!(!both.has(capability), "{name}: {capability}");
                assert!(both.require(capability).is_err(), "{name}: {capability}");
            }
        }
    }
    // What this peer lists is in the registry of the spec, and valid.
    let ours = Hello::ours(None);
    let full = &list(&all, "capabilities")[1]["one"];
    let registry: Vec<_> = capability::REGISTRY.iter().map(|(name, _)| *name).collect();
    assert_eq!(&json!(registry), full);
    assert!(Message::Hello(ours.clone()).frame(GREETING).is_ok());
    assert!(Message::parse(&serde_json::to_vec(&Message::Hello(ours)).unwrap()).is_ok());
}

#[test]
fn labels_are_apart_from_who_the_peer_is() {
    for case in list(&load("hello-v2"), "labels") {
        let both = negotiated(json!({}), case["sent"].clone());
        let shown = serde_json::to_value(both.labels()).unwrap();
        assert_eq!(shown, case["show"], "{}", text(case, "name"));
        assert_eq!(both.peer().to_string(), PEER);
        assert_eq!(both.fingerprint(), "8949-4911-1055");
    }
}

#[test]
fn fingerprints() {
    for case in list(&load("fingerprints-v2"), "cases") {
        let peer = text(case, "peer_id").parse().unwrap();
        assert_eq!(fingerprint(&peer), text(case, "fingerprint"));
    }
}

#[test]
fn every_pair_of_route_policies() {
    let all = load("routes-v2");
    let services = |allowed: Services| match allowed {
        Services::None => json!([]),
        Services::Private => json!(["private"]),
        Services::All => json!(["public", "private"]),
    };
    let pairs = list(&all, "pairs");
    assert_eq!(pairs.len(), 16);
    for case in pairs {
        let [one, other] = ["one", "other"].map(|k| json!({"route_policy": case[k]}));
        let routes = negotiated(one, other).routes();
        let direct = match routes.direct_paths {
            Direct::Lan => "lan",
            Direct::Any => "any",
        };
        let permissions = json!({
            "public_lookup": services(routes.public_lookup),
            "signaling_relay": services(routes.signaling_relay),
            "direct_paths": direct,
            "payload_relay": services(routes.payload_relay),
        });
        assert_eq!(permissions, case["permissions"], "{case}");
        let on = |allowed: &dyn Fn(PathKind) -> bool| {
            json!({
                "lan_direct": allowed(PathKind::LanDirect),
                "other_direct": allowed(PathKind::OtherDirect),
                "private_relay": allowed(PathKind::PrivateRelay),
                "public_relay": allowed(PathKind::PublicRelay),
            })
        };
        assert_eq!(on(&|p| routes.control_on(p)), case["control_on"], "{case}");
        assert_eq!(on(&|p| routes.payload_on(p)), case["payload_on"], "{case}");
    }
}

#[test]
fn data_headers() {
    let all = load("data-v2");
    let header = DataHeader {
        mode: Mode::Whole,
        zstd: false,
        transfer_id: text(&all, "transfer_id").into(),
        item_id: text(&all, "item_id").into(),
        offset: 0,
        body_len: Some(5),
    };
    let bytes = hex(&all, "header_hex");
    assert_eq!(header.encode(), bytes);
    for end in 0..bytes.len() {
        assert_eq!(DataHeader::parse(&bytes[..end]), Ok(None), "{end} bytes");
    }
    assert_eq!(
        DataHeader::parse(&bytes),
        Ok(Some((header.clone(), bytes.len())))
    );
    let unknown = DataHeader {
        body_len: None,
        ..header
    };
    assert_eq!(unknown.encode()[bytes.len() - 8..], [0xFF; 8]);
    for case in list(&all, "bad_headers") {
        let name = text(case, "name");
        let read = DataHeader::parse(&hex(case, "stream_hex"));
        if name == "the stream ends inside the header" {
            assert_eq!(read, Ok(None), "{name}");
        } else if name == "a flag" {
            // Bad unless both peers list `x-compress-zstd` (§11.6), which a
            // receiver checks: `v2_compress.rs`.
            assert!(read.unwrap().unwrap().0.zstd, "{name}");
        } else {
            assert_eq!(read, Err(WireError::BadHeader), "{name}");
        }
    }
}

#[test]
fn paths_and_contradictions() {
    let all = load("paths-v2");
    let item = |id: &str, kind: &str, path: &str| -> Item {
        serde_json::from_value(json!({"id": id, "kind": kind, "path": path})).unwrap()
    };
    let acceptable = |path: &str| item("1", "file", path).acceptable(&Limits::OURS);
    for path in list(&all, "fine") {
        assert!(acceptable(path.as_str().unwrap()), "{path}");
    }
    for path in list(&all, "refused") {
        assert!(!acceptable(path.as_str().unwrap()), "{path}");
    }
    let short = Limits {
        max_path_bytes: 255,
        ..Limits::OURS
    };
    assert!(!item("1", "file", &"x".repeat(256)).acceptable(&short));
    assert!(!item("1", "later", "a").acceptable(&Limits::OURS));

    let offer = |items| peerdrop::v2::Offer::new("t".into(), None, items);
    let both = |one: (&str, &str), other: (&str, &str)| {
        let items = vec![item("1", one.0, one.1), item("2", other.0, other.1)];
        offer(items).contradicts_itself()
    };
    for (key, wrong) in [("contradictions", true), ("no_contradictions", false)] {
        for case in list(&all, key) {
            let of = |n: usize| [0, 1].map(|k| case[n][k].as_str().unwrap());
            let [one, other] = [of(0), of(1)];
            for (one, other) in [(one, other), (other, one)] {
                let got = both((one[0], one[1]), (other[0], other[1]));
                assert_eq!(got, wrong, "{case}");
            }
        }
    }
}

#[test]
fn token_proofs() {
    let all = load("tokens-v2");
    let secret = Secret::parse(text(&all, "token")).unwrap();
    assert_eq!(token_id(&secret), text(&all, "token_id"));
    let mac = |case: &Value| {
        let proof = Proof {
            challenge: text(case, "challenge"),
            issuer: text(case, "issuer"),
            holder: text(case, "holder"),
            direction: match text(case, "direction") {
                "initiator_to_acceptor" => Direction::InitiatorToAcceptor,
                _ => Direction::AcceptorToInitiator,
            },
            operation: match text(case, "operation") {
                "offer" => Operation::Offer,
                "x-pair" => Operation::Pair,
                _ => Operation::Fetch,
            },
            stream: case["stream_id"].as_u64().unwrap(),
            transfer_id: text(case, "transfer_id"),
        };
        proof.auth(&secret).unwrap().mac
    };
    for case in list(&all, "proofs") {
        assert_eq!(mac(case), text(case, "mac"));
    }
    for case in list(&all, "wrong") {
        assert_ne!(mac(case), text(case, "mac"), "{}", text(case, "name"));
    }
    for not_one in list(&all, "not_tokens") {
        assert!(Secret::parse(not_one.as_str().unwrap()).is_err());
    }
}

#[test]
fn links() {
    let all = load("links-v2");
    let as_json = |link: &Link| {
        let addrs: Vec<_> = link.addrs.iter().map(ToString::to_string).collect();
        json!({"relays": link.relays, "addrs": addrs, "hosts": link.hosts})
    };
    let hints = |case: &Value| json!({"relays": case["relays"], "addrs": case["addrs"], "hosts": case["hosts"]});
    for case in list(&all, "valid") {
        let read = link::parse(text(case, "link")).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(read.peer, text(case, "peer"));
        assert_eq!(read.mode == LinkMode::Pull, case["mode"] == "pull");
        assert_eq!(as_json(&read), hints(case));
        assert_eq!(
            json!(read.token.as_ref().map(Secret::expose)),
            case["token"]
        );
        assert_eq!(link::parse(&link::expose(&read)), Ok(read));
    }
    for case in list(&all, "invalid") {
        let read = link::parse(text(case, "link"));
        assert!(read.is_err(), "{}: {read:?}", text(case, "name"));
    }
    for case in list(&all, "qr") {
        let (name, full) = (text(case, "name"), text(case, "link"));
        let read = link::parse(full).unwrap();
        assert_eq!(link::expose(&read), full, "{name}");
        let short = link::qr(&read);
        assert_eq!(json!(short), case["qr"], "{name}");
        assert!(short.is_none_or(|s| s.len() <= link::QR_BYTES), "{name}");
    }
    for case in list(&all, "routes") {
        let policy: RoutePolicy = serde_json::from_value(case["policy"].clone()).unwrap();
        let read = link::parse(text(case, "link")).unwrap();
        let left = link::allowed(&read, policy.permissions());
        assert_eq!(as_json(&left), hints(case), "{policy:?}");
    }
}

/// What a peer knows of itself may be more than a link can say.
#[test]
fn a_link_leaves_out_what_no_reader_takes() {
    let mut mine = link::parse(&format!("peerdrop://v2/{PEER}")).unwrap();
    let bare = link::expose(&mine);
    mine.relays.push("http://relay.example/".into());
    mine.addrs.push("[fe80::1%3]:4000".parse().unwrap());
    mine.hosts.push("192.0.2.7:4000".into());
    assert_eq!(link::expose(&mine), bare);
    assert_eq!(link::qr(&mine), Some(bare));
}

#[test]
fn pictures_that_may_be_previews() {
    let preview = load("preview-v2");
    for case in list(&preview, "pictures") {
        let mut bytes = hex(case, "hex");
        if let Some(len) = case["pad_to"].as_u64() {
            bytes.resize(usize::try_from(len).unwrap(), 0);
        }
        let got = match v2::preview::check(&bytes) {
            Ok(picture) => serde_json::to_value(picture).unwrap(),
            Err(reason) => json!({"reason": reason}),
        };
        assert_eq!(got, case["expected"], "{}", text(case, "name"));
    }
}

#[test]
fn buttons_for_saved_texts() {
    for case in list(&load("text-intent-v2"), "texts") {
        let mut saved = hex(case, "hex");
        if let Some(len) = case["fill_to"].as_u64() {
            saved.resize(usize::try_from(len).unwrap(), b'x');
        }
        let read: v2::Item = serde_json::from_value(case["item"].clone()).unwrap();
        let mut item = peerdrop::wire::Item::from(&read);
        item.text_intent = read.text_intent;
        let got = json!(item.text_action(&saved));
        assert_eq!(got, case["action"], "{}", text(case, "name"));
    }
}

#[test]
fn messages_of_previews() {
    let preview = load("preview-v2");
    let parse = |case: &Value| Message::parse(case["message"].to_string().as_bytes());
    for case in list(&preview["messages"], "valid") {
        let message = parse(case).unwrap_or_else(|e| panic!("{}: {e}", text(case, "name")));
        assert_eq!(
            message.needs(),
            [capability::X_PREVIEW],
            "{}",
            text(case, "name")
        );
    }
    for case in list(&preview["messages"], "malformed") {
        assert!(parse(case).is_err(), "{}", text(case, "name"));
    }
}

#[test]
fn items_of_the_metadata_experiments() {
    let all = load("metadata-v2");
    let offer = |item: &Value| {
        let offer = json!({"type": "offer", "transfer_id": "t", "items": [item]});
        Message::parse(offer.to_string().as_bytes())
    };
    for case in list(&all, "malformed_items") {
        let read = offer(&case["item"]);
        assert_eq!(read, Err(WireError::Malformed), "{}", text(case, "name"));
    }
    for case in list(&all, "well_formed_items") {
        assert!(offer(&case["item"]).is_ok(), "{}", text(case, "name"));
    }
    let offers = &all["offers"];
    for case in list(offers, "malformed") {
        let read = Message::parse(case["offer"].to_string().as_bytes());
        assert_eq!(read, Err(WireError::Malformed), "{}", text(case, "name"));
    }
    for case in list(offers, "well_formed") {
        let Ok(Message::Offer(read)) = Message::parse(case["offer"].to_string().as_bytes()) else {
            panic!("{}", text(case, "name"));
        };
        let skipped: Vec<_> = read
            .items
            .iter()
            .filter(|item| !item.acceptable(&Limits::OURS))
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(json!(skipped), case["skipped"], "{}", text(case, "name"));
    }
    let hints = load("text-intent-v2");
    for case in list(&hints, "malformed_items") {
        let read = offer(&case["item"]);
        assert_eq!(read, Err(WireError::Malformed), "{}", text(case, "name"));
    }
    for case in list(&hints, "well_formed_items") {
        assert!(offer(&case["item"]).is_ok(), "{}", text(case, "name"));
    }
    let hint = json!({"id": "3", "kind": "file", "path": "a/t", "x-text-intent": "later"});
    let link = json!({"id": "1", "kind": "x-symlink", "path": "a/l", "x-target": "b"});
    let exec = json!({"id": "2", "kind": "file", "path": "a/f", "x-exec": true});
    for (item, capability) in [
        (link, capability::X_SYMLINK),
        (exec, capability::X_EXEC_MODE),
        (hint, capability::X_TEXT_INTENT),
    ] {
        assert_eq!(offer(&item).unwrap().needs(), [capability]);
    }
}
