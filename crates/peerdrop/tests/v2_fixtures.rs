//! The v2 vectors of `docs/protocol/fixtures`, against the wire rules of
//! `peerdrop::v2`. They were made without this library.
#![allow(clippy::unwrap_used)]

use peerdrop::v2::{
    DataHeader, FrameLimits, Frames, GREETING, Item, Limits, Message, Mode, RoutePolicy,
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

/// What the baseline does not have (§4.3).
fn needs_a_capability(message: &Value) -> bool {
    const TYPES: [&str; 7] = [
        "profile",
        "manifest_ack",
        "fetch",
        "range_request",
        "pause",
        "delivery_check",
        "delivery_status",
    ];
    const FIELDS: [&str; 6] = [
        "manifest",
        "page_index",
        "first_item",
        "snapshot_blake3",
        "total_pages",
        "item_ids",
    ];
    let ranges = |items: &Value| {
        let mut items = items.as_array().into_iter().flatten();
        items.any(|i| !i["ranges"].is_null())
    };
    TYPES.contains(&text(message, "type"))
        || FIELDS.iter().any(|field| !message[field].is_null())
        || ranges(&message["items"])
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

#[test]
fn control_messages() {
    let all = load("control-v2");
    let mut written = 0;
    for case in list(&all, "valid") {
        let (name, message) = (text(case, "name"), &case["message"]);
        let read = read(&hex(case, "frame_hex"));
        if needs_a_capability(message) {
            assert_eq!(read, Err(WireError::Malformed), "{name}");
            continue;
        }
        let read = read.unwrap_or_else(|e| panic!("{name}: {e}"));
        let again = read.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        let again: Value = serde_json::from_slice(&again[4..]).unwrap();
        // Codes and kinds of a later version read as their fallback.
        let later = message.to_string().contains("later") || name.contains("unknown item kind");
        if !later && !name.contains("paused") && !name.contains("unknown fields") {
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
            Ok(Message::Offer(offer)) => {
                assert_eq!(case["result"], "token_invalid");
                assert!(offer.auth.is_some());
            }
            // A `fetch` has no answer either, as nothing can be fetched.
            read => assert_eq!(read, Err(WireError::Malformed), "{message}"),
        }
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
}

#[test]
fn data_headers() {
    let all = load("data-v2");
    let header = DataHeader {
        mode: Mode::Whole,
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
    assert!(both(("file", "a"), ("file", "a")));
    assert!(both(("file", "a"), ("file", "a/b")));
    assert!(both(("dir", "x/a/b"), ("file", "x/a")));
    assert!(!both(("dir", "a"), ("file", "a/b")));
    assert!(!both(("file", "a"), ("file", "A")));
    assert!(!both(("file", "a"), ("file", "ab/c")));
}

#[test]
fn only_a_policy_this_peer_can_keep_is_honoured() {
    assert!(RoutePolicy::Auto.honoured());
    assert!(RoutePolicy::DirectOnly.honoured());
    assert!(RoutePolicy::LocalOnly.honoured());
    assert!(!RoutePolicy::PrivateOnly.honoured());
}
