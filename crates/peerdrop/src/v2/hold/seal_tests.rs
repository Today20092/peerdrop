//! Local peers only. No endpoint or network.
#![allow(clippy::unwrap_used)]
use super::{
    seal::{BLOCK, Item, original_bytes, sealed_bytes},
    *,
};
use crate::{
    link::{Link, Mode},
    now_ms,
    state::{self, Files, Memory, State, StateError, Storage},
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
    for size in [
        0,
        1,
        2,
        3,
        4,
        5,
        BLOCK - 1,
        BLOCK,
        BLOCK + 1,
        BLOCK + 2,
        BLOCK + 3,
        BLOCK + 4,
        2 * BLOCK,
        4 * BLOCK + 73,
    ] {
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
    let named = tempfile::NamedTempFile::new().unwrap();
    let mut source = named.reopen().unwrap();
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
    // The holder’s reservation timer has already passed on S’s clock.
    reply.reserve_until_ms = Some(now - 1);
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
    if size == 1 {
        receiver.invalidate_restored_holds().unwrap();
        assert!(receiver.holder_choice(&s).unwrap().is_none());
    } else {
        receiver.choose_holders(&r, &s, None).unwrap();
    }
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
        assert!(matches!(
            sender.hold_placement(id).unwrap().unwrap().state,
            HoldState::Reserved { .. }
        ));
    } else if size == 1 {
        sender.invalidate_restored_holds().unwrap();
        assert_eq!(
            sender.hold_placement(id).unwrap().unwrap().state,
            HoldState::Stopping
        );
    } else if (2..=4).contains(&size) {
        // Nothing was uploaded yet.
        assert!(sender.hold_commit(&s, id, now, false).unwrap().is_none());
        sender.hold_uploaded(id).unwrap();
        // This holder did not say that it knows standby.
        assert!(sender.hold_commit(&s, id, now, true).unwrap().is_none());
        let commit = sender.hold_commit(&s, id, now, false).unwrap().unwrap();
        let past = now - 2 * 365 * 86_400_000;
        let again = reopen("s");
        let status = again.hold_due(&s, id, past).unwrap().unwrap().1.unwrap();
        assert_eq!(status.op, "status");
        assert_eq!(
            again.hold_commit(&s, id, past, false).unwrap(),
            Some(commit.clone())
        );
        reply.op = "status".into();
        reply.expires_at_ms = Some(wanted - 100);
        if size == 4 {
            let lost = again.hold_heard(&status, &reply, now).unwrap().unwrap();
            assert_eq!(lost.state, HoldState::Unconfirmed);
            assert_eq!(
                again.hold_due(&s, id, now).unwrap().unwrap().1.unwrap().op,
                "status"
            );
            return;
        }
        reply.state = Some("held".into());
        reply.upload_id = commit.upload_id;
        reply.sealed_blake3 = Some("00".repeat(32));
        assert!(again.hold_heard(&status, &reply, now).unwrap().is_none());
        reply.sealed_blake3 = commit.sealed_blake3;
        assert_eq!(
            again
                .hold_heard(&status, &reply, now)
                .unwrap()
                .unwrap()
                .state,
            HoldState::Held
        );
        let other = again
            .place_hold(&s, &h, &r, 1, now + 60 * 86_400_000)
            .unwrap()
            .unwrap();
        again
            .hold_due(&s, &other.hold_id, now + 40 * 86_400_000)
            .unwrap();
        let after = reopen("s");
        assert_eq!(
            after.hold_placement(id).unwrap().unwrap().state,
            HoldState::Held
        );
        assert_eq!(
            after.hold_due(&s, id, past).unwrap().unwrap().1.unwrap().op,
            "status"
        );
        if size == 2 {
            after.stop_hold(id).unwrap();
        } else {
            let p = Permission::read(ask.permission.as_ref().unwrap(), &r).unwrap();
            let revoke = HoldMessage {
                op: "revoke".into(),
                permission_id: Some(p.permission_id),
                ..HoldMessage::default()
            };
            after.answer_holding(&revoke, &s, &r).unwrap();
        }
        assert_eq!(
            after.hold_due(&s, id, past).unwrap().unwrap().1.unwrap().op,
            "stop"
        );
    } else if size == 5 {
        // The answer to a commit comes after the person stopped the file.
        sender.hold_uploaded(id).unwrap();
        let commit = sender.hold_commit(&s, id, now, false).unwrap().unwrap();
        assert!(sender.stop_hold(id).unwrap());
        assert!(sender.hold_commit(&s, id, now, false).unwrap().is_none());
        let mut held = HoldMessage::about("commit", id, &s, "held");
        held.expires_at_ms = Some(wanted - 100);
        held.upload_id = commit.upload_id.clone();
        held.sealed_blake3 = commit.sealed_blake3.clone();
        let late = sender.hold_heard(&commit, &held, now).unwrap().unwrap();
        assert_eq!(late.state, HoldState::Stopping);
        let stop = sender.hold_due(&s, id, now).unwrap().unwrap().1.unwrap();
        let stopped = HoldMessage::about("stop", id, &s, "stopped");
        let gone = sender.hold_heard(&stop, &stopped, now).unwrap().unwrap();
        assert_eq!(gone.state, HoldState::Gone);
        assert!(sender.hold_heard(&commit, &held, now).unwrap().is_none());
        let after = sender.hold_placement(id).unwrap().unwrap();
        assert_eq!(after.state, HoldState::Gone);
    } else if size == 2 * BLOCK {
        use tokio::io::AsyncReadExt;
        let state = std::sync::Arc::new(sender);
        let placed = state.hold_placement(id).unwrap().unwrap();
        let file = placed.outgoing(&state, &sk, &snapshot).unwrap();
        let source = file.source.unwrap();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let mut reader = source.open().await.unwrap();
                reader.read_exact(&mut [0; 1024]).await.unwrap();
                // The first producer is blocked on its bounded pipe.
                assert!(state.confirm_hold_sealed(id).is_err());
                assert!(
                    state
                        .seal_hold_file(id, &sk, &mut snapshot, &mut Vec::new(), None)
                        .is_err()
                );
                let mut other_file = tempfile::tempfile().unwrap();
                let mut other = Snapshot {
                    version: "v2",
                    item: &item,
                    file: &mut other_file,
                };
                let p = state
                    .place_hold_file(&s, &h, &r, &other, wanted)
                    .unwrap()
                    .unwrap();
                let mut reserved = HoldMessage::about("reserve", &p.hold_id, &s, "reserved");
                reserved.reserve_until_ms = Some(now + 60_000);
                reserved.expires_at_ms = Some(wanted);
                state
                    .hold_heard(&p.reserve(&s), &reserved, now)
                    .unwrap()
                    .unwrap();
                state
                    .seal_hold_file(&p.hold_id, &sk, &mut other, &mut Vec::new(), None)
                    .unwrap()
                    .unwrap();
                state.confirm_hold_sealed(&p.hold_id).unwrap();
                drop(reader);
                let mut resumed = Vec::new();
                source
                    .open()
                    .await
                    .unwrap()
                    .read_to_end(&mut resumed)
                    .await
                    .unwrap();
                assert_eq!(resumed, bytes);
            });
        state.hold_uploaded(id).unwrap();
        assert!(state.hold_commit(&s, id, now, false).unwrap().is_some());
    } else if size == BLOCK {
        sender.hold_due(&s, id, wanted).unwrap();
        assert_eq!(
            sender.hold_placement(id).unwrap().unwrap().state,
            HoldState::Expired
        );
    } else if (BLOCK + 1..=BLOCK + 4).contains(&size) {
        use std::io::{Seek as _, SeekFrom};
        let made = snapshot.file.metadata().unwrap().modified().unwrap();
        let mut no_reader = std::fs::File::options();
        let mut no_reader = no_reader.write(true).open(named.path()).unwrap();
        match size - BLOCK {
            1 => snapshot.version = "changed",
            // Other bytes, with the same size and time.
            2 => {
                no_reader.seek(SeekFrom::End(-1)).unwrap();
                no_reader.write_all(&[78]).unwrap();
                no_reader.set_modified(made).unwrap();
            }
            3 => {
                let later = made + std::time::Duration::from_secs(1);
                no_reader.set_modified(later).unwrap();
            }
            _ => snapshot.file = &mut no_reader,
        }
        assert!(
            sender
                .seal_hold_file(id, &sk, &mut snapshot, &mut Vec::new(), None)
                .is_err()
        );
        assert_eq!(
            sender.hold_placement(id).unwrap().unwrap().state,
            HoldState::Stopping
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

#[test]
fn results_are_bound_to_one_sender_and_one_envelope() {
    let receiver = State::new(Memory::default());
    let rk = SecretKey::generate();
    let r = rk.public().to_string();
    let h = SecretKey::generate().public().to_string();
    let now = now_ms();
    let mut saved = Vec::new();
    for _ in 0..2 {
        let sk = SecretKey::generate();
        let s = sk.public().to_string();
        let permission = Permission {
            permission_id: crate::token::new_id(),
            recipient: r.clone(),
            sender: s.clone(),
            holder: Holder::Named(h.clone()),
            max_sealed_bytes: 16,
            signed_ms: now,
            expires_at_ms: now + 86_400_000,
            seal_key: Some(seal::new_key().1),
        };
        let ctx = seal::Context {
            holder: h.clone(),
            hold_id: "same".into(),
            upload_id: "upload".into(),
            sealed_bytes: 16,
            expires_at_ms: permission.expires_at_ms,
            permission: permission.sign(&rk).unwrap(),
        };
        let item = Item {
            delivery_id: "d".into(),
            item_id: "i".into(),
            name: "empty".into(),
            modified_ms: None,
        };
        let sealer = seal::Sealer {
            ctx: &ctx,
            permission: &permission,
            secret: rand::random(),
            item: &item,
            previous: None,
        };
        let make = || {
            sealer
                .write(&sk, &mut Cursor::new([]), &mut Vec::new(), None)
                .unwrap()
                .unwrap()
        };
        let first = make();
        let shown = Presented {
            sender: &s,
            holder: &h,
            hold_id: &ctx.hold_id,
            permission: &ctx.permission,
            evidence: &first,
        };
        let open = |state: &State, input: &Presented<'_>| {
            state.open_hold_file(
                &rk,
                input,
                |_| true,
                false,
                &mut std::io::empty(),
                &mut std::io::sink(),
            )
        };
        let failing = State::new(RejectResult);
        assert!(
            matches!(open(&failing, &shown), Err(StateError(message)) if message == "result write failed")
        );
        assert_eq!(failing.stored_hold_result(&r, &shown).unwrap(), None);

        // The signed permission is no longer in the recipient's book.
        let Opening::Result(result) = open(&receiver, &shown).unwrap() else {
            panic!("expected withdrawal")
        };
        let second = make();
        assert_ne!(first.envelope, second.envelope);
        let conflict = Presented {
            evidence: &second,
            ..shown
        };
        assert!(open(&receiver, &conflict).is_err());
        saved.push((s, ctx, first, result));
    }
    assert_ne!(saved[0].3, saved[1].3);
    for (sender, ctx, evidence, result) in &saved {
        let shown = Presented {
            sender,
            holder: &h,
            hold_id: &ctx.hold_id,
            permission: &ctx.permission,
            evidence,
        };
        assert_eq!(
            receiver.stored_hold_result(&r, &shown).unwrap().as_ref(),
            Some(result)
        );
    }
}

struct RejectResult;
impl Storage for RejectResult {
    fn load(&self, _: &str) -> state::Result<Option<String>> {
        Ok(None)
    }
    fn save(&self, key: &str, value: &str) -> state::Result<()> {
        assert!(key.starts_with("hold-accepted-"));
        assert!(serde_json::from_str::<serde_json::Value>(value).unwrap()["result"].is_object());
        Err(StateError::new("result write failed"))
    }
    fn remove(&self, _: &str) -> state::Result<()> {
        unreachable!()
    }
    fn list(&self, _: &str) -> state::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

// Fixture-only entropy for the RFC 9180 DeriveKeyPair input. Never compiled into a peer.
struct TestIkm;

impl hpke::rand_core::TryRng for TestIkm {
    type Error = std::convert::Infallible;
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        unreachable!()
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        unreachable!()
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        assert_eq!(dst.len(), 32);
        dst.fill(0x42);
        Ok(())
    }
}
impl hpke::rand_core::TryCryptoRng for TestIkm {}

fn fixed_envelope(pk: &[u8], info: &[u8], record: &[u8]) -> Vec<u8> {
    use hpke::{Deserializable, Kem, Serializable, kem::X25519HkdfSha256 as X};
    let public = <X as Kem>::PublicKey::from_bytes(pk).unwrap();
    let (private, ephemeral) = X::derive_keypair(&[0x42; 32]);
    let (enc, ct) =
        hpke::single_shot_seal_with_rng::<hpke::aead::ChaCha20Poly1305, hpke::kdf::HkdfSha256, X>(
            &hpke::OpModeS::Base,
            &public,
            info,
            record,
            &[],
            &mut TestIkm,
        )
        .unwrap();
    assert_eq!(ephemeral.to_bytes(), enc.to_bytes());
    let mut bytes = private.to_bytes().to_vec();
    bytes.extend(enc.to_bytes());
    bytes.extend(ct);
    bytes
}

#[test]
fn shared_sealing_vector() {
    check_vector(false);
}

#[test]
#[ignore = "requires the Python peer's frozen uv environment"]
fn exchange_fresh_files() {
    check_vector(true);
}

fn check_vector(exchange: bool) {
    use data_encoding::HEXLOWER;
    let all: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/protocol/fixtures/hold-v2.json"
    ))
    .unwrap();
    let v = &all["sealing"];
    let bytes = |name: &str| {
        HEXLOWER
            .decode(v[name].as_str().unwrap().as_bytes())
            .unwrap()
    };
    let key = |name: &str| all["keys"][name]["peer_id"].as_str().unwrap();
    let (r, h, s) = (key("recipient"), key("holder"), key("sender"));
    let id = v["hold_id"].as_str().unwrap();
    let evidence: seal::Evidence = serde_json::from_value(v.clone()).unwrap();
    let permit = serde_json::from_value(v["permission"].clone()).unwrap();
    let verified = evidence.verify(r, h, id, s, &permit).unwrap();
    let mut unusable = verified.p.clone();
    unusable.seal_key = Some("00".repeat(32));
    assert!(!unusable.can_seal());
    assert!(
        evidence
            .verify(
                r,
                &SecretKey::generate().public().to_string(),
                id,
                s,
                &permit
            )
            .is_err()
    );
    let pk = HEXLOWER
        .decode(verified.p.seal_key.as_ref().unwrap().as_bytes())
        .unwrap();
    let fixed = fixed_envelope(&pk, &bytes("info_hex"), &bytes("record_hex"));
    assert_eq!(&fixed[..32], bytes("ephemeral_private"));
    assert_eq!(&fixed[32..], verified.e);
    assert_eq!(verified.c.as_slice(), bytes("context_blake3"));
    let original = vec![77; v["size"].as_u64().unwrap() as usize];
    let item = Item {
        delivery_id: "d".into(),
        item_id: "i".into(),
        name: "résumé".into(),
        modified_ms: Some(0),
    };
    let seed = HEXLOWER
        .decode(
            all["keys"]["sender"]["secret_seed"]
                .as_str()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    let mut sealed = vec![];
    let sealer = seal::Sealer {
        ctx: &verified.ctx,
        permission: &verified.p,
        secret: if exchange {
            rand::random()
        } else {
            bytes("file_secret").try_into().unwrap()
        },
        item: &item,
        previous: (!exchange).then_some(&evidence),
    };
    let made = sealer
        .write(
            &SecretKey::from_bytes(&seed.try_into().unwrap()),
            &mut Cursor::new(&original),
            &mut sealed,
            None,
        )
        .unwrap();
    if exchange {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        std::fs::write(folder.join("rust.bin"), sealed).unwrap();
        std::fs::write(
            folder.join("rust.json"),
            serde_json::to_vec(&made.unwrap()).unwrap(),
        )
        .unwrap();
        let ok = std::process::Command::new("uv")
            .env("PYTHONPATH", "../../interop/python")
            .args([
                "run",
                "--frozen",
                "--project",
                "../../interop/python",
                "python",
                "../../interop/python/tests/test_v2_seal.py",
            ])
            .arg(folder)
            .status()
            .unwrap();
        assert!(ok.success());
        let fresh: seal::Evidence =
            serde_json::from_slice(&std::fs::read(folder.join("python.json")).unwrap()).unwrap();
        let mut recovered = Vec::new();
        let opened = fresh
            .verify(r, h, id, s, &permit)
            .unwrap()
            .open(
                &bytes("recipient_private").try_into().unwrap(),
                &mut std::fs::File::open(folder.join("python.bin")).unwrap(),
                &mut recovered,
            )
            .unwrap();
        assert!(opened == item);
        assert_eq!(recovered, original);
        return;
    }
    let stride = (BLOCK + 16) as usize;
    let private = bytes("recipient_private").try_into().unwrap();
    assert!(
        verified
            .open(&[19; 32], &mut Cursor::new(&sealed), &mut Vec::new())
            .is_err()
    );
    let (first, more) = sealed.split_at_mut(stride);
    first.swap_with_slice(&mut more[..stride]);
    assert!(
        verified
            .open(&private, &mut Cursor::new(&sealed), &mut Vec::new())
            .is_err()
    );
    let (first, more) = sealed.split_at_mut(stride);
    first.swap_with_slice(&mut more[..stride]);
    for (i, segment) in sealed.chunks((BLOCK + 16) as usize).enumerate() {
        assert_eq!(
            blake3::hash(segment).to_hex().as_str(),
            v["segment_blake3"][i]
        );
    }
    let mut recovered = Vec::new();
    assert!(
        verified
            .open(&private, &mut Cursor::new(sealed), &mut recovered)
            .unwrap()
            == item
    );
    assert_eq!(recovered, original);
    let held = Held {
        hold_id: id,
        recipient: r,
        sender: s,
        sealed_blake3: v["sealed_blake3"].as_str().unwrap(),
    };
    assert_eq!(
        Outcome::read(&serde_json::from_value(v["result"].clone()).unwrap(), &held),
        Ok(Outcome::Saved)
    );
}
