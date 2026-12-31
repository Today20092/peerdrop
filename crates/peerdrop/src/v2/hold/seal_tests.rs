//! Local peers only. No endpoint or network.
#![allow(clippy::unwrap_used)]
use super::{
    seal::{BLOCK, Item, original_bytes, sealed_bytes},
    *,
};
use crate::{
    link::{Link, Mode},
    now_ms,
    state::{Files, State},
};
use iroh::SecretKey;
use std::io::{Cursor, Write};

#[test]
fn lengths_are_bounded_both_ways() {
    let max = (BLOCK + 16) << 32;
    assert_eq!(original_bytes(max), Ok(BLOCK << 32));
    for bad in [0, 15, BLOCK + 17, max + 17, MAX_INT, u64::MAX] {
        assert!(original_bytes(bad).is_err());
    }
    assert!(sealed_bytes((BLOCK << 32) + 1).is_err());
}

#[test]
fn local_files() {
    for size in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK, 4 * BLOCK + 73] {
        roundtrip(size);
    }
}

fn roundtrip(size: u64) {
    let home = tempfile::tempdir().unwrap();
    let reopen = |name: &str| State::new(Files::open(home.path().join(name)).unwrap());
    let sk = SecretKey::generate();
    let rk = SecretKey::generate();
    let (s, r, h) = (
        sk.public().to_string(),
        rk.public().to_string(),
        SecretKey::generate().public().to_string(),
    );
    let sender = reopen("s");
    let receiver = reopen("r");
    let now = now_ms();
    sender
        .import_paired(Link::new(r.clone(), Mode::Push), "test", now)
        .unwrap();
    let choice = HolderChoice {
        holders: vec![h.clone()],
        any: false,
        max_sealed_bytes: 20_000_000,
        ends_ms: None,
    };
    receiver.choose_holders(&r, &s, Some(choice)).unwrap();
    let give = receiver
        .holding_due(&rk, &s, true, &[], now)
        .unwrap()
        .unwrap()
        .message;
    sender.answer_holding(&give, &s, &r).unwrap();
    let mut source = tempfile::tempfile().unwrap();
    let original = vec![77; size as usize];
    source.write_all(&original).unwrap();
    let item = Item {
        delivery_id: "d".into(),
        item_id: "i".into(),
        name: "résumé".into(),
        modified_ms: Some(0),
    };
    let mut snapshot = Snapshot {
        version: "v1",
        item: &item,
        file: &mut source,
    };
    let wanted = now + 86_400_000;
    let placed = sender
        .place_hold_file(&s, &h, &r, &snapshot, wanted)
        .unwrap()
        .unwrap();
    let id = &placed.hold_id;
    let ask = sender.hold_due(&s, id, now).unwrap().unwrap().1.unwrap();
    let mut reply = HoldMessage::about("reserve", id, &s, "reserved");
    reply.expires_at_ms = Some(wanted - 100);
    reply.reserve_until_ms = Some(now + 600_000);
    sender.hold_heard(&ask, &reply, now).unwrap().unwrap();
    let mut bytes = Vec::new();
    let evidence = sender
        .seal_hold_file(id, &sk, &mut snapshot, &mut bytes, None)
        .unwrap()
        .unwrap();
    drop(sender);
    let sender = reopen("s");
    let mut retry = Vec::new();
    let repeated = sender
        .seal_hold_file(id, &sk, &mut snapshot, &mut retry, None)
        .unwrap()
        .unwrap();
    assert_eq!(bytes, retry);
    assert_eq!(repeated, evidence);
    let last = size.saturating_sub(1) / BLOCK;
    let mut tail = Vec::new();
    assert!(
        sender
            .seal_hold_file(id, &sk, &mut snapshot, &mut tail, Some(last))
            .unwrap()
            .is_none()
    );
    assert_eq!(tail, &bytes[(last * (BLOCK + 16)) as usize..]);
    let shown = Presented {
        sender: &s,
        holder: &h,
        hold_id: id,
        permission: ask.permission.as_ref().unwrap(),
        evidence: &evidence,
    };
    let open = |raw: &[u8], out: &mut Vec<u8>| {
        receiver.open_hold_file(&rk, &shown, |_| true, false, &mut Cursor::new(raw), out)
    };
    assert!(open(&bytes[..bytes.len() - 1], &mut Vec::new()).is_err());
    let mut recovered = Vec::new();
    assert!(matches!(open(&bytes,&mut recovered).unwrap(),Opening::Verified(got) if got==item));
    assert_eq!(original, recovered);
    receiver.choose_holders(&r, &s, None).unwrap();
    let Opening::Result(result) = open(&[], &mut Vec::new()).unwrap() else {
        panic!("no withdrawal")
    };
    assert_eq!(
        reopen("r").stored_hold_result(&r, &shown).unwrap(),
        Some(result)
    );
    reply.expires_at_ms = Some(wanted + 1);
    assert!(sender.hold_heard(&ask, &reply, now).unwrap().is_none());
    if size == 0 {
        sender.confirm_hold_sealed(id).unwrap();
        assert!(
            sender
                .seal_hold_file(id, &sk, &mut snapshot, &mut Vec::new(), None)
                .is_err()
        );
    } else {
        reply.expires_at_ms = Some(if size % 2 == 0 {
            wanted - 101
        } else {
            wanted - 99
        });
        let after = sender.hold_heard(&ask, &reply, now).unwrap().unwrap();
        assert_eq!(after.state, HoldState::Stopping);
    }
}
