//! Proptest state-machine models for the holder and sender of ┬º11.11.
//! The written rules are in `docs/agents/hold-model-rules.md`; the Python test
//! in `interop/python/tests/test_v2_hold_model.py` checks the same names.

use super::super::tests::{id, pair};
use super::*;
use crate::link::{Link, Mode};
use crate::state::Files;
use crate::v2::hold::Snapshot;
use crate::v2::hold::seal::{self, Evidence, Item, Sealer};
use iroh::SecretKey;
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

type R = std::result::Result<(), String>;

const NOW: u64 = 1_800_000_000_000;
const DAY: u64 = 86_400_000;
const FREE: Option<u64> = Some(1 << 40);
const ORIGINAL: [u8; 300] = [37; 300];
const A: u8 = 2;
const B: u8 = 3;
const C: u8 = 10;

fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

fn statement(sender: u8, name: &str) -> Statement {
    let recipient = key(1);
    let (_, seal_key) = seal::new_key();
    let signed = NOW - 60_000;
    Permission {
        permission_id: format!("p-{name}"),
        recipient: recipient.public().to_string(),
        sender: id(sender),
        holder: Holder::Named(id(4)),
        max_sealed_bytes: 1 << 20,
        signed_ms: signed,
        expires_at_ms: signed + 90 * DAY,
        seal_key: Some(seal_key),
    }
    .sign(&recipient)
    .expect("valid permission")
}

fn item() -> Item {
    Item {
        delivery_id: "delivery".into(),
        item_id: "item".into(),
        name: "generated.bin".into(),
        modified_ms: None,
    }
}

fn room() -> HoldRoom {
    HoldRoom {
        max_bytes: 4 << 20,
        max_placements: 2,
        strangers_max_bytes: Some(1 << 20),
        strangers: StrangerLimits::default(),
    }
}

#[derive(Clone)]
struct P {
    sender: String,
    hold_id: String,
    upload_id: String,
    request: HoldMessage,
    expires_at_ms: u64,
    raw: Vec<u8>,
    evidence: Evidence,
    digest: blake3::Hash,
    uploaded: bool,
    seen_held: bool,
    lost: bool,
}

#[derive(Clone, Copy)]
struct Held {
    expires_at_ms: u64,
    lost: bool,
}

/// An upload that goes on while other things happen, here and in the other process.
struct Attempt {
    stage: Stage,
    p: P,
    offset: usize,
}

struct HolderModel {
    _root: tempfile::TempDir,
    dir: PathBuf,
    /// The process that acts now.
    state: Arc<State>,
    /// A second process on the same store, once it was started.
    other: Option<Arc<State>>,
    attempt: Option<Attempt>,
    holder: String,
    recipient: String,
    keys: HashMap<String, SecretKey>,
    perms: HashMap<String, Statement>,
    a: String,
    b: String,
    c: String,
    clock_ms: u64,
    next_id: u32,
    placements: Vec<P>,
    held: HashMap<(String, String), Held>,
    max_charge: HashMap<(String, String), u64>,
    blocked: Vec<PathBuf>,
    holding_on: bool,
    trace: Vec<&'static str>,
    item: Item,
}

impl HolderModel {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let holder = id(4);
        let recipient = id(1);
        let state = Arc::new(State::new(Files::open(root.path()).unwrap()));
        state.open_hold_room(Some(room())).unwrap();
        pair(&state, A);
        pair(&state, B);
        let mut keys = HashMap::new();
        let mut perms = HashMap::new();
        for (seed, name) in [(A, "a"), (B, "b"), (C, "c")] {
            let who = id(seed);
            keys.insert(who.clone(), key(seed));
            perms.insert(who, statement(seed, name));
        }
        Self {
            dir: root.path().to_path_buf(),
            _root: root,
            state,
            other: None,
            attempt: None,
            holder,
            recipient,
            keys,
            perms,
            a: id(A),
            b: id(B),
            c: id(C),
            clock_ms: NOW,
            next_id: 0,
            placements: Vec::new(),
            held: HashMap::new(),
            max_charge: HashMap::new(),
            blocked: Vec::new(),
            holding_on: true,
            trace: Vec::new(),
            item: item(),
        }
    }

    fn shelf(&self) -> Shelf {
        self.state.shelf().unwrap_or_default()
    }

    fn stored(&self, sender: &str, hold_id: &str) -> Option<Placed> {
        self.shelf()
            .placed
            .into_iter()
            .find(|p| p.is(sender, hold_id))
    }

    fn path_of(&self, sender: &str, hold_id: &str) -> Option<PathBuf> {
        let upload = self.stored(sender, hold_id)?.upload?;
        self.state.upload_path(upload.file).ok()
    }

    fn answer(
        &self,
        message: &HoldMessage,
        sender: &str,
        reply: HoldAnswer,
    ) -> std::result::Result<Option<HoldMessage>, String> {
        self.state
            .answer_hold_at(
                message,
                &self.holder,
                (sender, None),
                (reply, FREE),
                self.clock_ms,
            )
            .map_err(|e| format!("stuck-isolated: holder answer failed: {e:?}"))
    }

    fn a_statuses(&self) -> std::result::Result<HashMap<String, (u64, HoldMessage)>, String> {
        let shelf = self.shelf();
        let skip = |id: &str| {
            self.placements
                .iter()
                .any(|p| p.sender == self.a && p.hold_id == id && p.lost)
                || shelf
                    .removing
                    .iter()
                    .any(|p| p.sender == self.a && p.hold_id == id)
        };
        let mut keys: HashMap<String, u64> = HashMap::new();
        for p in &shelf.placed {
            if p.sender == self.a && self.clock_ms < p.expires_at_ms && !skip(&p.hold_id) {
                keys.insert(p.hold_id.clone(), p.expires_at_ms);
            }
        }
        for e in &shelf.ended {
            if e.sender == self.a && self.clock_ms < e.expires_at_ms && !skip(&e.hold_id) {
                keys.insert(e.hold_id.clone(), e.expires_at_ms);
            }
        }
        let mut out = HashMap::new();
        for (hold_id, expires) in keys {
            let request = HoldMessage::ask(STATUS, &hold_id, &self.a);
            let reply = self.answer(
                &request,
                &self.a,
                HoldAnswer::Allow {
                    expires_at_ms: None,
                },
            )?;
            if let Some(reply) = reply {
                out.insert(hold_id, (expires, reply));
            } else {
                out.insert(hold_id, (expires, HoldMessage::default()));
            }
        }
        Ok(out)
    }

    fn check_a_same(&self, before: &HashMap<String, (u64, HoldMessage)>) -> R {
        let after = self.a_statuses()?;
        for (id, (expires, was)) in before {
            if self.clock_ms >= *expires {
                continue;
            }
            let unknown = HoldMessage::about(STATUS, id, &self.a, "unknown");
            let now = after.get(id).map(|(_, reply)| reply).unwrap_or(&unknown);
            if now != was {
                return Err(format!(
                    "other-isolated: {} changed {id}; trace={:?}",
                    self.trace.last().copied().unwrap_or(""),
                    self.trace
                ));
            }
        }
        Ok(())
    }

    fn hold_ids(&self) -> HashSet<(String, String)> {
        let shelf = self.shelf();
        shelf
            .placed
            .iter()
            .chain(&shelf.removing)
            .map(|p| (p.sender.clone(), p.hold_id.clone()))
            .collect()
    }

    fn after(&mut self, target: Option<&str>, allowed: &'static str) -> R {
        let now = self.clock_ms;
        let present = self.hold_ids();
        for (key, held) in self.held.clone() {
            if present.contains(&key) {
                continue;
            }
            let own = matches!(allowed, "stop" | "drop" | "unpair" | "lose_file")
                && target == Some(key.0.as_str());
            if !(held.lost
                || now >= held.expires_at_ms
                || matches!(allowed, "holding" | "unblock")
                || own)
            {
                return Err(format!(
                    "held-removed: {:?} removed held {}; trace={:?}",
                    self.trace.last(),
                    key.1,
                    self.trace
                ));
            }
            self.held.remove(&key);
        }
        let shelf = self.shelf();
        for p in shelf.charged() {
            if let Some(upload) = &p.upload {
                if self.runs(&p.sender, &p.hold_id) {
                    continue; // It gets back what it does not use.
                }
                let key = (p.sender.clone(), p.hold_id.clone());
                let before = self.max_charge.get(&key).copied().unwrap_or(0);
                if upload.received < before {
                    return Err(format!(
                        "budget-kept: charged bytes fell for {}; trace={:?}",
                        p.hold_id, self.trace
                    ));
                }
                self.max_charge.insert(key, upload.received);
            }
        }
        let placed: HashSet<(String, String)> = shelf
            .placed
            .iter()
            .map(|p| (p.sender.clone(), p.hold_id.clone()))
            .collect();
        self.placements
            .retain(|p| placed.contains(&(p.sender.clone(), p.hold_id.clone())));
        if let Some(room) = shelf.room {
            let limit = room.max_placements;
            let mut known: HashMap<String, usize> = HashMap::new();
            let mut strangers = 0;
            for e in &shelf.ended {
                if self.state.paired(&e.sender).unwrap_or(None).is_some() {
                    *known.entry(e.sender.clone()).or_default() += 1;
                } else {
                    strangers += 1;
                }
            }
            if strangers > limit || known.values().any(|&n| n > limit) {
                return Err(format!(
                    "lists-bounded: ended history exceeds {limit}; trace={:?}",
                    self.trace
                ));
            }
        }
        Ok(())
    }

    fn weight(name: &str) -> usize {
        match name {
            "reserve_a" | "reserve_b" => 8,
            "reserve_c" | "restart" | "time_day" | "clock_back" | "lose_file" | "block_delete"
            | "unblock" | "holding" => 1,
            "upload_partial" => 3,
            "slow_upload" | "crash" | "stranger_probe" => 2,
            "upload_complete" => 16,
            "commit" | "unpair" => 20,
            "stop" => 12,
            "drop" => 8,
            "pair" => 8,
            "other_process" => 12,
            "begin" => 12,
            "go_on" | "finish" => 6,
            "die" => 3,
            _ => 0,
        }
    }

    fn choices(&self) -> Vec<&'static str> {
        let shelf = self.shelf();
        let mut names: Vec<&'static str> = vec![
            "restart",
            "time_day",
            "clock_back",
            "holding",
            "other_process",
        ];
        if self.attempt.is_some() {
            names.extend(["go_on", "finish", "die"]);
        }
        if self.holding_on && shelf.placed.len() < room().max_placements {
            names.extend(["reserve_a", "reserve_b", "reserve_c"]);
        }
        if self.placements.iter().any(|p| {
            !p.lost
                && self
                    .stored(&p.sender, &p.hold_id)
                    .is_some_and(|s| s.upload.as_ref().is_some_and(|u| u.committed.is_none()))
        }) {
            names.push("commit");
        }
        if self
            .placements
            .iter()
            .any(|p| !p.uploaded && self.can_upload(p))
        {
            names.extend(["upload_partial", "slow_upload", "upload_complete"]);
            if self.attempt.is_none() {
                names.push("begin");
            }
        }
        if self.placements.iter().any(|p| {
            !p.lost
                && self
                    .stored(&p.sender, &p.hold_id)
                    .is_some_and(|s| s.upload.is_none())
        }) {
            names.push("crash");
        }
        if self
            .placements
            .iter()
            .any(|p| self.stored(&p.sender, &p.hold_id).is_some())
        {
            names.extend(["stop", "drop"]);
        }
        if self.placements.iter().any(|p| self.can_lose(p)) {
            names.extend(["lose_file", "block_delete"]);
        }
        if !self.blocked.is_empty() {
            names.push("unblock");
        }
        if shelf.placed.iter().any(|p| p.sender != self.c)
            || shelf.ended.iter().any(|e| e.sender != self.c)
        {
            names.push("stranger_probe");
        }
        let mut weighted: Vec<&'static str> = Vec::new();
        for name in names {
            weighted.extend(std::iter::repeat_n(name, Self::weight(name)));
        }
        // So that the two processes meet.
        if let Some(a) = &self.attempt
            && weighted.contains(&"upload_partial")
        {
            let meet: &[_] = match Arc::ptr_eq(&a.stage.state, &self.state) {
                true => &["other_process"],
                false => &["upload_partial", "upload_complete"],
            };
            weighted.extend(meet.repeat(20));
        }
        if self.state.paired(&self.b).unwrap_or(None).is_none() {
            weighted.extend(std::iter::repeat_n("pair", Self::weight("pair")));
        } else {
            let b_placed: Vec<Placed> = shelf
                .placed
                .iter()
                .filter(|p| p.sender == self.b)
                .cloned()
                .collect();
            if b_placed
                .iter()
                .any(|p| p.upload.as_ref().is_some_and(|u| u.committed.is_some()))
            {
                weighted.extend(std::iter::repeat_n("unpair", Self::weight("unpair")));
            } else if !b_placed.is_empty() {
                weighted.push("unpair");
            }
        }
        weighted
    }

    fn reserve(&mut self, sender: &str) -> R {
        self.next_id += 1;
        let hold_id = format!("h{}", self.next_id);
        let upload_id = format!("u{}", self.next_id);
        let stmt = self.perms[sender].clone();
        let sealed_bytes = seal::sealed_bytes(ORIGINAL.len() as u64).unwrap();
        let expires = self.clock_ms + DAY;
        let request = HoldMessage {
            recipient: Some(self.recipient.clone()),
            upload_id: Some(upload_id.clone()),
            sealed_bytes: Some(sealed_bytes),
            expires_at_ms: Some(expires),
            permission: Some(stmt.clone()),
            ..HoldMessage::ask(RESERVE, &hold_id, sender)
        };
        let before = (sender != self.a).then(|| self.a_statuses()).transpose()?;
        let reply = self.answer(
            &request,
            sender,
            HoldAnswer::Allow {
                expires_at_ms: None,
            },
        )?;
        if let Some(reply) = reply
            && reply.state.as_deref() == Some("reserved")
        {
            let expires_at_ms = reply.expires_at_ms.unwrap_or(expires);
            let permission = Permission::read(&stmt, &self.recipient).unwrap();
            let ctx = seal::Context {
                holder: self.holder.clone(),
                hold_id: hold_id.clone(),
                upload_id: upload_id.clone(),
                sealed_bytes,
                expires_at_ms,
                permission: stmt.clone(),
            };
            let mut raw = Vec::new();
            let evidence = Sealer {
                ctx: &ctx,
                permission: &permission,
                secret: rand::random(),
                item: &self.item,
                previous: None,
            }
            .write(
                &self.keys[sender],
                &mut Cursor::new(&ORIGINAL[..]),
                &mut raw,
                None,
            )
            .map_err(|_| "reserve produced invalid sealed bytes".to_string())?
            .ok_or_else(|| "reserve produced no evidence".to_string())?;
            let digest = blake3::hash(&raw);
            self.placements.push(P {
                sender: sender.into(),
                hold_id,
                upload_id,
                request,
                expires_at_ms,
                raw,
                evidence,
                digest,
                uploaded: false,
                seen_held: false,
                lost: false,
            });
        }
        self.after(Some(sender), "reserve")?;
        if let Some(before) = before {
            self.check_a_same(&before)?;
        }
        Ok(())
    }

    fn pick_by(&self, byte: u8, keep: impl Fn(&P) -> bool) -> Option<usize> {
        let indices: Vec<usize> = self
            .placements
            .iter()
            .enumerate()
            .filter(|(_, p)| keep(p))
            .map(|(i, _)| i)
            .collect();
        (!indices.is_empty()).then(|| indices[usize::from(byte) % indices.len()])
    }

    fn commit_target(&self) -> Option<usize> {
        let ready: Vec<usize> = self
            .placements
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                !p.lost
                    && self.stored(&p.sender, &p.hold_id).is_some_and(|s| {
                        s.upload.as_ref().is_some_and(|u| {
                            u.committed.is_none() && (p.uploaded || u.digest.is_some())
                        })
                    })
            })
            .map(|(i, _)| i)
            .collect();
        if let Some(i) = ready.first() {
            return Some(*i);
        }
        self.placements.iter().enumerate().find_map(|(i, p)| {
            (!p.lost
                && self
                    .stored(&p.sender, &p.hold_id)
                    .is_some_and(|s| s.upload.as_ref().is_some_and(|u| u.committed.is_none())))
            .then_some(i)
        })
    }

    fn check_held(&self, p: &P, reply: &HoldMessage) -> R {
        let digest = p.digest.to_hex().to_string();
        let stored = self.stored(&p.sender, &p.hold_id);
        let upload = stored.as_ref().and_then(|s| s.upload.clone());
        let path = self.path_of(&p.sender, &p.hold_id);
        let ok = matches!(reply.state.as_deref(), Some("held" | "standby"))
            && reply.sealed_blake3.as_deref() == Some(digest.as_str())
            && upload.is_some_and(|u| {
                u.committed.is_some() && u.digest.as_deref() == Some(digest.as_str())
            })
            && path.is_some_and(|path| fs::read(&path).is_ok_and(|bytes| bytes == p.raw));
        if !ok {
            return Err(format!(
                "held-complete: {} is not the complete stored file; trace={:?}",
                p.hold_id, self.trace
            ));
        }
        Ok(())
    }

    fn runs(&self, sender: &str, hold_id: &str) -> bool {
        let p = self.attempt.as_ref().map(|a| &a.p);
        p.is_some_and(|p| p.sender == sender && p.hold_id == hold_id)
    }

    /// An attempt at this upload, or `None` if it is refused.
    fn stage(&self, p: &P) -> std::result::Result<Option<Stage>, String> {
        let runs = self.runs(&p.sender, &p.hold_id);
        let stored = self.stored(&p.sender, &p.hold_id);
        let staged = self
            .state
            .stage_upload(&p.request, &self.holder, &p.sender, FREE, || self.clock_ms);
        match staged {
            Ok(_) if runs => Err(format!(
                "one-writer: a second attempt writes {}; trace={:?}",
                p.hold_id, self.trace
            )),
            Ok(stage) => Ok(Some(stage)),
            Err(Error::Declined(crate::wire::DeclineReason::Busy)) => {
                if runs || stored.is_some_and(|s| s.uncertain(NOW - 60_000, self.clock_ms)) {
                    return Ok(None);
                }
                Err(format!(
                    "one-writer: {} is busy, but nobody writes it; trace={:?}",
                    p.hold_id, self.trace
                ))
            }
            Err(Error::Declined(_)) if !runs => Ok(None),
            Err(e) => Err(format!("one-writer: staging {} failed: {e:?}", p.hold_id)),
        }
    }

    fn begin(&mut self, index: usize, byte: u8) -> R {
        let p = self.placements[index].clone();
        if let Some(stage) = self.stage(&p)? {
            let upload = self.stored(&p.sender, &p.hold_id).and_then(|s| s.upload);
            let offset = upload.map_or(0, |u| u.prefix) * u64::from(byte >> 7);
            stage
                .start(offset, self.clock_ms)
                .map_err(|e| format!("stuck-isolated: upload start: {e:?}"))?;
            let offset = offset as usize;
            self.attempt = Some(Attempt { stage, p, offset });
            self.go_on(byte, false)?;
        }
        self.after(None, "begin")
    }

    /// The attempt gets its next bytes. It may fail only if its placement ended.
    fn go_on(&mut self, byte: u8, finish: bool) -> R {
        let Some(mut a) = self.attempt.take() else {
            return Ok(());
        };
        let end = match finish {
            true => a.p.raw.len(),
            false => (a.offset + 1 + usize::from(byte % 50)).min(a.p.raw.len()),
        };
        let mut went = a.stage.append(&a.p.raw[a.offset..end], self.clock_ms);
        if finish {
            went = went.and_then(|()| a.stage.sync(self.clock_ms, true, Some(a.p.digest)));
        } else if byte & 64 != 0 {
            went = went.and_then(|()| a.stage.tick(self.clock_ms));
        }
        let there = self.clock_ms < a.p.expires_at_ms
            && self
                .stored(&a.p.sender, &a.p.hold_id)
                .is_some_and(|s| s.upload.is_some_and(|u| u.committed.is_none()));
        match went {
            Err(e) if there => {
                return Err(format!(
                    "one-writer: the attempt at {} broke: {e:?}; trace={:?}",
                    a.p.hold_id, self.trace
                ));
            }
            Ok(()) if finish => {
                let same = |p: &&mut P| p.sender == a.p.sender && p.hold_id == a.p.hold_id;
                if let Some(p) = self.placements.iter_mut().find(same) {
                    p.uploaded = true;
                }
            }
            Ok(()) => {
                a.offset = end;
                self.attempt = Some(a);
            }
            Err(_) => {}
        }
        self.after(None, "go_on")
    }

    /// The file of the attempt has its bytes and no others, whatever somebody else did.
    fn check_attempt(&self) -> R {
        let Some(a) = &self.attempt else {
            return Ok(());
        };
        if let Some(path) = self.path_of(&a.p.sender, &a.p.hold_id)
            && fs::read(path).ok().as_deref() != Some(&a.p.raw[..a.offset])
        {
            return Err(format!(
                "one-writer: somebody else changed {}; trace={:?}",
                a.p.hold_id, self.trace
            ));
        }
        Ok(())
    }

    fn start_process(&self) -> Arc<State> {
        Arc::new(State::new(Files::open(&self.dir).unwrap()))
    }

    fn upload_partial(&mut self, index: usize, amount: u8) -> R {
        let p = self.placements[index].clone();
        let Some(stage) = self.stage(&p)? else {
            return self.after(Some(&p.sender), "upload");
        };
        let n = usize::from(1 + amount % 50).min(p.raw.len());
        stage
            .start(0, self.clock_ms)
            .map_err(|e| format!("stuck-isolated: upload start: {e:?}"))?;
        stage
            .append(&p.raw[..n], self.clock_ms)
            .map_err(|e| format!("stuck-isolated: upload append: {e:?}"))?;
        stage
            .sync(self.clock_ms, true, None)
            .map_err(|e| format!("stuck-isolated: upload sync: {e:?}"))?;
        drop(stage);
        self.after(Some(&p.sender), "upload")
    }

    fn upload_complete(&mut self, index: usize) -> R {
        let p = self.placements[index].clone();
        let offset = self
            .stored(&p.sender, &p.hold_id)
            .and_then(|s| s.upload)
            .map_or(0, |u| u.prefix);
        let Some(stage) = self.stage(&p)? else {
            return self.after(Some(&p.sender), "upload");
        };
        stage
            .start(offset, self.clock_ms)
            .map_err(|e| format!("stuck-isolated: upload start: {e:?}"))?;
        if offset < p.raw.len() as u64 {
            stage
                .append(&p.raw[offset as usize..], self.clock_ms)
                .map_err(|e| format!("stuck-isolated: upload append: {e:?}"))?;
        }
        stage
            .sync(self.clock_ms, true, Some(p.digest))
            .map_err(|e| format!("stuck-isolated: upload sync: {e:?}"))?;
        drop(stage);
        self.placements[index].uploaded = true;
        self.after(Some(&p.sender), "upload")
    }

    fn idle_tick(&mut self, seconds: u64) {
        let now = Instant::now();
        for at in (0..=seconds).step_by(50) {
            let mut shelf = self.shelf();
            self.state
                .count_idle(&mut shelf, now + Duration::from_secs(at));
            self.state.save_shelf(&mut shelf).unwrap();
        }
    }

    fn slow_upload(&mut self, index: usize) -> R {
        let p = self.placements[index].clone();
        let Some(stage) = self.stage(&p)? else {
            return self.after(Some(&p.sender), "slow_upload");
        };
        stage
            .start(0, self.clock_ms)
            .map_err(|e| format!("slow-upload-kept: {e:?}"))?;
        for chunk in p.raw.chunks(32) {
            self.idle_tick(100);
            stage
                .append(chunk, self.clock_ms)
                .map_err(|e| format!("slow-upload-kept: append: {e:?}"))?;
            stage
                .sync(self.clock_ms, false, None)
                .map_err(|e| format!("slow-upload-kept: sync: {e:?}"))?;
        }
        stage
            .sync(self.clock_ms, true, Some(p.digest))
            .map_err(|e| format!("slow-upload-kept: finish: {e:?}"))?;
        drop(stage);
        let kept = self.stored(&p.sender, &p.hold_id).is_some_and(|s| {
            s.upload
                .is_some_and(|u| u.idle_ms < RESERVE_MS && u.digest.is_some())
        });
        if !kept {
            return Err(format!(
                "slow-upload-kept: steady upload {} was deleted; trace={:?}",
                p.hold_id, self.trace
            ));
        }
        self.placements[index].uploaded = true;
        self.after(Some(&p.sender), "slow_upload")
    }

    fn crash(&mut self, index: usize) -> R {
        let p = self.placements[index].clone();
        let Some(stage) = self.stage(&p)? else {
            return self.after(Some(&p.sender), "crash");
        };
        stage
            .start(0, self.clock_ms)
            .map_err(|e| format!("crash: {e:?}"))?;
        stage
            .append(&p.raw[..32], self.clock_ms)
            .map_err(|e| format!("crash: {e:?}"))?;
        drop(stage);
        self.after(Some(&p.sender), "crash")
    }

    fn commit(&mut self, index: usize) -> R {
        let p = self.placements[index].clone();
        let before = (p.sender != self.a)
            .then(|| self.a_statuses())
            .transpose()?;
        let commit = HoldMessage {
            upload_id: Some(p.upload_id.clone()),
            sealed_blake3: Some(p.digest.to_hex().to_string()),
            envelope: Some(p.evidence.envelope.clone()),
            proof: Some(p.evidence.proof.clone()),
            standby: Some(index % 2 == 1),
            ..HoldMessage::ask("commit", &p.hold_id, &p.sender)
        };
        let reply = self.answer(
            &commit,
            &p.sender,
            HoldAnswer::Allow {
                expires_at_ms: None,
            },
        )?;
        if let Some(reply) = reply
            && matches!(reply.state.as_deref(), Some("held" | "standby"))
        {
            if self.runs(&p.sender, &p.hold_id) {
                return Err(format!(
                    "one-writer: {} is held while an attempt writes it; trace={:?}",
                    p.hold_id, self.trace
                ));
            }
            self.check_held(&p, &reply)?;
            self.placements[index].seen_held = true;
            self.held.insert(
                (p.sender.clone(), p.hold_id.clone()),
                Held {
                    expires_at_ms: p.expires_at_ms,
                    lost: p.lost,
                },
            );
        }
        self.after(Some(&p.sender), "commit")?;
        if let Some(before) = before {
            self.check_a_same(&before)?;
        }
        Ok(())
    }

    fn stop_or_drop(&mut self, index: usize, drop_it: bool) -> R {
        let p = self.placements[index].clone();
        let before = (p.sender != self.a)
            .then(|| self.a_statuses())
            .transpose()?;
        let action = if drop_it { "drop" } else { "stop" };
        if drop_it {
            self.state
                .drop_hold(&p.sender, &p.hold_id)
                .map_err(|e| format!("stuck-isolated: drop failed: {e:?}"))?;
        } else {
            let request = HoldMessage::ask(STOP, &p.hold_id, &p.sender);
            self.answer(
                &request,
                &p.sender,
                HoldAnswer::Allow {
                    expires_at_ms: None,
                },
            )?;
        }
        self.after(Some(&p.sender), action)?;
        if let Some(before) = before {
            self.check_a_same(&before)?;
        }
        Ok(())
    }

    fn lose_or_block(&mut self, index: usize, block: bool) -> R {
        let p = self.placements[index].clone();
        let before = (p.sender != self.a)
            .then(|| self.a_statuses())
            .transpose()?;
        let Some(path) = self.path_of(&p.sender, &p.hold_id) else {
            return Ok(());
        };
        if !path.is_file() {
            return Ok(());
        }
        let action = if block { "block_delete" } else { "lose_file" };
        if block {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            self.blocked.push(path);
        } else if fs::remove_file(&path).is_err() {
            return Ok(());
        }
        self.placements[index].lost = true;
        if let Some(held) = self.held.get_mut(&(p.sender.clone(), p.hold_id.clone())) {
            held.lost = true;
        }
        self.after(Some(&p.sender), action)?;
        if let Some(before) = before {
            self.check_a_same(&before)?;
        }
        Ok(())
    }

    fn apply(&mut self, name: &'static str, byte: u8) -> R {
        self.trace.push(name);
        let b = self.b.clone();
        match name {
            "reserve_a" => self.reserve(&self.a.clone()),
            "reserve_b" => self.reserve(&b),
            "reserve_c" => self.reserve(&self.c.clone()),
            "upload_partial" => match self.pick_by(byte, |p| !p.uploaded && self.can_upload(p)) {
                Some(i) => self.upload_partial(i, byte),
                None => Ok(()),
            },
            "upload_complete" => match self.pick_by(byte, |p| !p.uploaded && self.can_upload(p)) {
                Some(i) => self.upload_complete(i),
                None => Ok(()),
            },
            "slow_upload" => {
                let i = self.pick_by(byte, |p| {
                    !p.uploaded
                        && self.can_upload(p)
                        && self
                            .stored(&p.sender, &p.hold_id)
                            .is_some_and(|s| s.upload.is_none_or(|u| u.prefix == 0))
                });
                match i {
                    Some(i) => self.slow_upload(i),
                    None => Ok(()),
                }
            }
            "crash" => {
                let i = self.pick_by(byte, |p| {
                    !p.lost
                        && self
                            .stored(&p.sender, &p.hold_id)
                            .is_some_and(|s| s.upload.is_none())
                });
                match i {
                    Some(i) => self.crash(i),
                    None => Ok(()),
                }
            }
            "commit" => match self.commit_target() {
                Some(i) => self.commit(i),
                None => Ok(()),
            },
            "stop" | "drop" => {
                let mut i = self.pick_by(byte, |p| {
                    p.seen_held && self.stored(&p.sender, &p.hold_id).is_some()
                });
                if i.is_none() {
                    i = self.pick_by(byte, |p| self.stored(&p.sender, &p.hold_id).is_some());
                }
                match i {
                    Some(i) => self.stop_or_drop(i, name == "drop"),
                    None => Ok(()),
                }
            }
            "lose_file" | "block_delete" => {
                let i = self.pick_by(byte, |p| self.can_lose(p));
                match i {
                    Some(i) => self.lose_or_block(i, name == "block_delete"),
                    None => Ok(()),
                }
            }
            "unblock" => {
                for path in self.blocked.drain(..) {
                    if path.is_dir() {
                        let _ = fs::remove_dir(path);
                    }
                }
                self.shelf_fixup("unblock")
            }
            "holding" => {
                self.holding_on = !self.holding_on;
                let result = self.state.open_hold_room(self.holding_on.then(room));
                self.check(result, "stuck-isolated: holding")?;
                self.after(None, "holding")
            }
            "restart" => {
                self.attempt
                    .take_if(|a| Arc::ptr_eq(&a.stage.state, &self.state));
                self.state = self.start_process();
                self.after(None, "restart")
            }
            "other_process" => {
                let other = match self.other.take() {
                    Some(other) => other,
                    None => {
                        let started = self.start_process();
                        let result = started.open_hold_room(self.holding_on.then(room));
                        self.check(result, "stuck-isolated: start")?;
                        started
                    }
                };
                self.other = Some(std::mem::replace(&mut self.state, other));
                self.after(None, "other_process")
            }
            "begin" => match self.pick_by(byte, |p| !p.uploaded && self.can_upload(p)) {
                Some(i) if self.attempt.is_none() => self.begin(i, byte),
                _ => Ok(()),
            },
            "go_on" | "finish" => self.go_on(byte, name == "finish"),
            // The process that uploads, with all that it did not save.
            "die" => {
                if let Some(a) = self.attempt.take() {
                    if Arc::ptr_eq(&a.stage.state, &self.state) {
                        self.state = self.start_process();
                    } else {
                        self.other = None;
                    }
                }
                self.after(None, "die")
            }
            "time_day" => {
                self.clock_ms = self.clock_ms.saturating_add(DAY);
                self.shelf_fixup("time")
            }
            "clock_back" => {
                self.clock_ms = NOW - 120_000;
                self.shelf_fixup("clock")
            }
            "pair" => {
                let before = self.a_statuses()?;
                if self.state.paired(&b).unwrap_or(None).is_none() {
                    let result = self.state.import_paired(
                        Link::new(b.clone(), Mode::Push),
                        "device 3",
                        self.clock_ms,
                    );
                    self.check(result, "pair")?;
                }
                self.after(Some(&b), "pair")?;
                self.check_a_same(&before)
            }
            "unpair" => {
                let before = self.a_statuses()?;
                let result = self.state.unpair(&b);
                self.check(result, "stuck-isolated: unpair")?;
                self.after(Some(&b), "unpair")?;
                self.check_a_same(&before)
            }
            "stranger_probe" => self.stranger_probe(),
            _ => Ok(()),
        }
    }

    fn stranger_probe(&mut self) -> R {
        let shelf = self.shelf();
        let existing = shelf
            .placed
            .iter()
            .find(|p| p.sender != self.c)
            .map(|p| (p.sender.clone(), p.hold_id.clone()))
            .or_else(|| {
                shelf
                    .ended
                    .iter()
                    .find(|e| e.sender != self.c)
                    .map(|e| (e.sender.clone(), e.hold_id.clone()))
            });
        let Some((owner, existing)) = existing else {
            return Ok(());
        };
        let missing = format!("absent{}", self.next_id);
        let c = self.c.clone();
        // The stranger names itself, then the owner.
        for (op, named) in [(STATUS, &c), (STATUS, &owner), (STOP, &c), (STOP, &owner)] {
            let ask = |hold_id: &str| {
                self.answer(
                    &HoldMessage::ask(op, hold_id, named),
                    &c,
                    HoldAnswer::Allow {
                        expires_at_ms: None,
                    },
                )
                .map(Option::unwrap_or_default)
            };
            let mut same = ask(&existing)?;
            let mut none = ask(&missing)?;
            same.hold_id = None;
            none.hold_id = None;
            if same != none {
                return Err(format!(
                    "stranger-isolated: {op} on {existing} differed from missing; trace={:?}",
                    self.trace
                ));
            }
        }
        self.after(Some(&c), "stranger")
    }

    /// Not under an attempt: whether an open file can go depends on the system.
    fn can_lose(&self, p: &P) -> bool {
        !self.runs(&p.sender, &p.hold_id)
            && self
                .path_of(&p.sender, &p.hold_id)
                .is_some_and(|path| path.is_file())
    }

    fn can_upload(&self, p: &P) -> bool {
        !p.lost
            && self.clock_ms < p.expires_at_ms
            && self.stored(&p.sender, &p.hold_id).is_some_and(|s| {
                // A competing attempt must get busy even on the last charged window.
                s.upload.is_none_or(|u| {
                    u.committed.is_none()
                        && (self.runs(&p.sender, &p.hold_id) || u.received <= 2 * s.sealed_bytes)
                })
            })
    }

    fn shelf_fixup(&mut self, action: &'static str) -> R {
        let result = self.state.live_shelf(self.clock_ms);
        self.check(result, "stuck-isolated: cleanup")?;
        self.after(None, action)
    }

    fn check<T, E: std::fmt::Debug>(&self, result: std::result::Result<T, E>, label: &str) -> R {
        result
            .map(|_| ())
            .map_err(|e| format!("{label} failed: {e:?}"))
    }
}

fn run_holder(picks: &[u8]) -> R {
    let mut model = HolderModel::new();
    for byte in picks {
        let choices = model.choices();
        if choices.is_empty() {
            break;
        }
        let name = choices[usize::from(*byte) % choices.len()];
        let byte = byte.wrapping_mul(31).wrapping_add(*byte);
        let result = model.apply(name, byte);
        if let Err(error) = result.and_then(|()| model.check_attempt()) {
            return Err(format!("{error}; trace={:?}", model.trace));
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        rng_seed: RngSeed::Fixed(418),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]
    #[test]
    fn holder_state_machine(picks in prop::collection::vec(any::<u8>(), 1..50)) {
        if let Err(error) = run_holder(&picks) {
            return Err(TestCaseError::fail(error));
        }
    }
}

/// Rounds with the seeds from `HOLD_MODEL_SEED` up, for `HOLD_MODEL_SECONDS`
/// (one round without it). It ends by itself, so that a timeout is a failure.
#[test]
#[ignore = "nightly long random search"]
fn holder_state_machine_long() {
    let number = |name| std::env::var(name).map_or(0, |v| v.parse::<u64>().expect(name));
    let end = Instant::now() + Duration::from_secs(number("HOLD_MODEL_SECONDS"));
    for seed in number("HOLD_MODEL_SEED").. {
        eprintln!("HOLD_MODEL_SEED={seed}");
        let config = ProptestConfig {
            cases: 24,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..ProptestConfig::default()
        };
        let picks = prop::collection::vec(any::<u8>(), 1..180);
        TestRunner::new(config)
            .run(&picks, |picks| {
                run_holder(&picks).map_err(TestCaseError::fail)
            })
            .unwrap_or_else(|error| panic!("HOLD_MODEL_SEED={seed}: {error}"));
        if Instant::now() >= end {
            break;
        }
    }
}

#[test]
fn stranger_does_not_learn_another_senders_hold_id() {
    let mut model = HolderModel::new();
    model.apply("reserve_a", 0).unwrap();
    model.apply("stranger_probe", 0).unwrap();
}

#[test]
fn the_last_window_still_has_one_writer() {
    let mut model = HolderModel::new();
    for step in [
        "reserve_a",
        "begin",
        "die",
        "begin",
        "die",
        "begin",
        "other_process",
        "upload_complete",
        "finish",
        "commit",
    ] {
        assert!(model.choices().contains(&step), "missing {step}");
        model.apply(step, 0).unwrap();
        model.check_attempt().unwrap();
    }
    assert_eq!(model.held.len(), 1);
}

#[test]
fn a_restart_keeps_the_idle_time() {
    let mut model = HolderModel::new();
    model.apply("reserve_a", 0).unwrap();
    model.apply("upload_partial", 0).unwrap();
    model.idle_tick(600);
    model.apply("restart", 0).unwrap();
    // The same bytes again are no progress.
    model.apply("upload_partial", 0).unwrap();
    model.idle_tick(600);
    let shelf = model.state.live_shelf(model.clock_ms).unwrap();
    assert!(
        shelf.placed.is_empty(),
        "budget-kept: a restart gave back idle time"
    );
}

// ---- sender side: rule 7 and sealing isolation ----

struct SenderFixture {
    root: tempfile::TempDir,
    state: Arc<State>,
    source: PathBuf,
    me: String,
    holder: String,
    recipient: String,
    key: SecretKey,
    base: u64,
    item: Item,
}

impl SenderFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = crate::now_ms();
        let recipient_key = key(1);
        let me_key = key(2);
        let me = me_key.public().to_string();
        let holder = id(4);
        let recipient = recipient_key.public().to_string();
        let source = root.path().join("source.bin");
        fs::write(&source, ORIGINAL).unwrap();
        let state = Arc::new(State::new(Files::open(root.path()).unwrap()));
        state
            .import_paired(Link::new(recipient.clone(), Mode::Push), "recipient", base)
            .unwrap();
        let signed = base.saturating_sub(60_000);
        let (_, seal_key) = seal::new_key();
        let stmt = Permission {
            permission_id: "p-sender".into(),
            recipient: recipient.clone(),
            sender: me.clone(),
            holder: Holder::Named(holder.clone()),
            max_sealed_bytes: 1 << 20,
            signed_ms: signed,
            expires_at_ms: signed + 90 * DAY,
            seal_key: Some(seal_key),
        }
        .sign(&recipient_key)
        .unwrap();
        let allow = HoldMessage {
            op: "allow".into(),
            permission: Some(stmt),
            ..HoldMessage::default()
        };
        assert_eq!(
            state
                .answer_holding(&allow, &me, &recipient)
                .unwrap()
                .unwrap()
                .0
                .state
                .as_deref(),
            Some("stored")
        );
        Self {
            root,
            state,
            source,
            me,
            holder,
            recipient,
            key: me_key,
            base,
            item: item(),
        }
    }

    fn place(&self) -> String {
        let mut file = File::open(&self.source).unwrap();
        let snapshot = Snapshot {
            version: "v1",
            item: &self.item,
            file: &mut file,
        };
        self.state
            .place_hold_file(
                &self.me,
                &self.holder,
                &self.recipient,
                &snapshot,
                self.base + DAY,
            )
            .unwrap()
            .unwrap()
            .hold_id
    }

    fn reserve(&self, id: &str) {
        let due = self.state.hold_due(&self.me, id, self.base).unwrap();
        let Some((_, Some(ask))) = due else {
            panic!("no reserve request")
        };
        let expires = ask.expires_at_ms.unwrap_or(self.base + DAY);
        let mut reply = HoldMessage::about(RESERVE, id, &self.me, "reserved");
        reply.reserve_until_ms = Some(expires.min(self.base + RESERVE_MS));
        reply.expires_at_ms = Some(expires);
        self.state.hold_heard(&ask, &reply, self.base).unwrap();
    }

    fn check_due(&self, state: &State, id: &str, now: u64) {
        if let Ok(Some((_, Some(message)))) = state.hold_due(&self.me, id, now)
            && message.op == RESERVE
        {
            panic!("no-reserve-after-commit: sender sends reserve for {id}");
        }
    }
}

#[test]
fn sender_never_reserves_after_commit() {
    let f = SenderFixture::new();
    let id = f.place();
    f.reserve(&id);
    let mut file = File::open(&f.source).unwrap();
    let mut snapshot = Snapshot {
        version: "v1",
        item: &f.item,
        file: &mut file,
    };
    let mut out = Vec::new();
    assert!(
        f.state
            .seal_hold_file(&id, &f.key, &mut snapshot, &mut out, None)
            .unwrap()
            .is_some()
    );
    f.state.hold_uploaded(&id).unwrap();
    assert!(
        f.state
            .hold_commit(&f.me, &id, f.base, false)
            .unwrap()
            .is_some()
    );
    f.check_due(&f.state, &id, f.base);
    let reopened = Arc::new(State::new(Files::open(f.root.path()).unwrap()));
    for now in [f.base, f.base + 60_000, f.base - 60_000] {
        f.check_due(&reopened, &id, now);
    }
    assert!(reopened.stop_hold(&id).unwrap());
    f.check_due(&reopened, &id, f.base);
}

struct BlockingWriter {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    blocked: bool,
}

impl Write for BlockingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.blocked {
            self.blocked = true;
            let _ = self.entered.send(());
            let _ = self.release.recv();
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn sealing_one_placement_does_not_block_another() {
    let f = SenderFixture::new();
    let first_id = f.place();
    let second_id = f.place();
    f.reserve(&first_id);
    f.reserve(&second_id);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (first, second) = std::thread::scope(|scope| {
        let state = f.state.clone();
        let key = f.key.clone();
        let path = f.source.clone();
        let item = f.item.clone();
        let handle = scope.spawn(move || {
            let mut file = File::open(path).unwrap();
            let mut snapshot = Snapshot {
                version: "v1",
                item: &item,
                file: &mut file,
            };
            let mut out = BlockingWriter {
                entered: entered_tx,
                release: release_rx,
                blocked: false,
            };
            state.seal_hold_file(&first_id, &key, &mut snapshot, &mut out, None)
        });
        if entered_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            let _ = release_tx.send(());
            panic!(
                "first seal did not reach its writer: {:?}",
                handle.join().unwrap()
            );
        }
        let mut file = File::open(&f.source).unwrap();
        let mut snapshot = Snapshot {
            version: "v1",
            item: &f.item,
            file: &mut file,
        };
        let mut out = Vec::new();
        let second = f
            .state
            .seal_hold_file(&second_id, &f.key, &mut snapshot, &mut out, None);
        let _ = release_tx.send(());
        let first = handle.join().unwrap();
        (first, second)
    });
    assert!(
        first.as_ref().is_ok_and(|e| e.is_some()),
        "first seal did not finish: {first:?}"
    );
    assert!(
        second.as_ref().is_ok_and(|e| e.is_some()),
        "stuck-isolated: second placement's seal failed while another sealed: {second:?}"
    );
}
