//! The language-neutral test vectors of `docs/protocol/fixtures`. They were
//! made without this library.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use peerdrop::link::{Link, Mode};
use peerdrop::token::{Operation, Secret};
use peerdrop::wire::{
    DataHeader, Frames, MAX_CONTROL_MESSAGE, MAX_LIST_MESSAGE, Message, Status, capability,
};
use serde_json::Value;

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

fn read(frame: &[u8]) -> Result<Message, peerdrop::wire::WireError> {
    let mut frames = Frames::default();
    frames.push(frame);
    let message = frames.next(MAX_LIST_MESSAGE)?.expect("a whole frame");
    if let Message::Offer(offer) = &message {
        offer.check()?;
    }
    Ok(message)
}

#[test]
fn control_frames() {
    let all = load("control");
    for case in list(&all, "valid").iter().chain(list(&all, "same_as")) {
        let name = text(case, "name");
        let message = read(&hex(case, "frame_hex")).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = serde_json::to_vec(&case["message"]).unwrap();
        assert_eq!(message, Message::parse(&expected).unwrap(), "{name}");
        // Written again, it says the same and nothing else.
        let again: Value = serde_json::from_slice(&message.frame().unwrap()[4..]).unwrap();
        assert_eq!(again, case["message"], "{name}");
    }
    for case in list(&all, "malformed") {
        let read = read(&hex(case, "frame_hex"));
        assert!(read.is_err(), "{}: {read:?}", text(case, "name"));
    }
    assert_eq!(all["largest_text"], peerdrop::wire::MAX_TEXT);
    let largest: Vec<_> = list(&all, "limits")
        .iter()
        .map(|l| l["largest_length"].as_u64().unwrap() as usize)
        .collect();
    assert_eq!(largest, [MAX_LIST_MESSAGE, MAX_CONTROL_MESSAGE]);
    for limit in largest {
        let mut frames = Frames::default();
        frames.push(&(limit as u32).to_be_bytes());
        assert_eq!(frames.next(limit), Ok(None), "it waits for the payload");
        let mut frames = Frames::default();
        frames.push(&(limit as u32 + 1).to_be_bytes());
        assert!(frames.next(limit).is_err(), "it does not");
    }
}

/// Every stream, sent as it is to a real receiver.
#[tokio::test]
async fn data_streams() {
    let all = load("data");
    let sender = node(None).await;
    for (n, case) in list(&all, "cases").iter().enumerate() {
        let name = text(case, "name");
        let (stream, whole) = (hex(case, "stream_hex"), hex(case, "whole_hex"));
        let digest = blake3::hash(&whole).to_hex().to_string();
        assert_eq!(digest, text(case, "blake3"), "{name}");
        let offset = case["offset"].as_u64().unwrap() as usize;
        let mut receiver = Receiver::start(true).await;
        let link = receiver.link(Mode::Push, None).await;
        let item = file("1", "f", case["offered_size"].as_u64());
        if offset > 0 {
            // A first attempt leaves the part this case goes on from.
            let first = format!("first-{n}");
            let header = DataHeader {
                transfer_id: first.clone(),
                item_id: "1".into(),
                offset: 0,
                body_len: Some(whole.len() as u64),
            };
            let mut raw = Raw::dial(&sender, &link).await;
            raw.greet(&capability::ALL).await;
            raw.say(Message::Offer(offer(&first, "d", vec![item.clone()])))
                .await;
            raw.hear().await;
            let mut out = raw.conn.open_uni().await.unwrap();
            let part = [&header.encode()[..], &whole[..offset]].concat();
            out.write_all(&part).await.unwrap();
            out.finish().unwrap();
            // Its result is `not_received`, and the part stays, less what the
            // receiver held back as a trailer. This case needs all of it.
            raw.hear().await;
            let part = partials(&receiver.host.inbox).remove(0);
            std::fs::write(part, &whole[..offset]).unwrap();
            receiver.report().await;
        }
        let mut raw = Raw::dial(&sender, &link).await;
        raw.greet(&capability::ALL).await;
        let transfer = text(&all, "transfer_id");
        raw.say(Message::Offer(offer(transfer, "d", vec![item])))
            .await;
        let Some(Message::Accept { items, .. }) = raw.hear().await else {
            panic!("{name}: not accepted");
        };
        assert_eq!(items[0].offset.unwrap_or(0) as usize, offset, "{name}");
        let mut out = raw.conn.open_uni().await.unwrap();
        // The receiver may stop a bad stream before its end.
        let _ = out.write_all(&stream).await;
        let _ = out.finish();
        let Some(Message::Complete { items, .. }) = raw.hear().await else {
            panic!("{name}: no result");
        };
        let result = match items[0].status {
            Status::Saved => "saved".into(),
            _ => serde_json::to_value(items[0].reason).unwrap(),
        };
        assert_eq!(result, case["result"], "{name}");
        let saved = receiver.files();
        if result == "saved" {
            assert_eq!(saved, [("f".to_owned(), whole)], "{name}");
        } else {
            assert!(saved.is_empty(), "{name}");
        }
    }
    let resume = &all["resume"];
    let number = |key: &str| resume[key].as_u64().unwrap() as usize;
    let mut whole = noise(number("size"));
    let digest = |bytes: &[u8]| blake3::hash(bytes).to_hex().to_string();
    assert_eq!(digest(&whole), text(resume, "blake3"));
    let offset = number("offset");
    assert_eq!(digest(&whole[..offset]), text(resume, "prefix_blake3"));
    whole[number("flip")] ^= 1;
    assert_eq!(digest(&whole[..offset]), text(resume, "damaged"));
}

#[test]
fn token_proofs() {
    let all = load("tokens");
    for case in list(&all, "proofs") {
        let secret = Secret::parse(text(case, "token")).unwrap();
        assert_eq!(secret.id(), text(case, "token_id"));
        assert_eq!(secret.expose(), text(case, "token"));
        let operation = match text(case, "operation") {
            "offer" => Operation::Offer,
            _ => Operation::Fetch,
        };
        let challenge = hex(case, "challenge").try_into().unwrap();
        let (issuer, holder) = (text(case, "issuer_peer_id"), text(case, "holder_peer_id"));
        let auth = secret.prove(&challenge, issuer, holder, operation);
        let auth = serde_json::to_value(auth).unwrap();
        assert_eq!(auth["mac"], case["mac"]);
        assert_eq!(auth["token_id"], case["token_id"]);
    }
    for text in list(&all, "not_tokens") {
        assert!(Secret::parse(text.as_str().unwrap()).is_err(), "{text}");
    }
}

#[test]
fn links() {
    let all = load("links");
    for case in list(&all, "valid") {
        let link = Link::parse(text(case, "link")).unwrap();
        assert_eq!(link.peer, text(case, "peer"));
        let mode = if link.mode == Mode::Pull {
            "pull"
        } else {
            "push"
        };
        assert_eq!(mode, text(case, "mode"));
        assert_eq!(serde_json::json!(link.relays), case["relays"]);
        let addrs: Vec<_> = link.addrs.iter().map(ToString::to_string).collect();
        assert_eq!(serde_json::json!(addrs), case["addrs"]);
        let token = link.token.as_ref().map(Secret::expose);
        assert_eq!(serde_json::json!(token), case["token"]);
        // Written again, it is the same link.
        let again = Link::parse(&link.expose()).unwrap();
        assert_eq!(again.expose(), link.expose());
        assert_eq!((again.relays, again.addrs), (link.relays, link.addrs));
    }
    for case in list(&all, "invalid") {
        let link = Link::parse(text(case, "link"));
        assert!(link.is_err(), "{}", text(case, "name"));
    }
}

#[test]
fn paths() {
    let all = load("paths");
    for path in list(&all, "fine") {
        let path = path.as_str().unwrap();
        assert!(peerdrop::path::check(path).is_ok(), "{path:?}");
    }
    for path in list(&all, "refused") {
        let path = path.as_str().unwrap();
        assert!(peerdrop::path::check(path).is_err(), "{path:?}");
    }
}
