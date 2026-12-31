//! Proptest state-machine models for the holder and sender of §11.11.
//!
//! The written rules are in `docs/agents/hold-model-rules.md`; the Python model
//! test in `interop/python/tests/test_v2_hold_model.py` checks the same names.

use super::*;
use crate::link::{Link, Mode};
use crate::state::Files;
use crate::v2::hold::Snapshot;
use crate::v2::hold::seal::{self, Evidence, Item, Sealer};
use iroh::SecretKey;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

const NOW: u64 = 1_800_000_000_000;
const DAY: u64 = 86_400_000;
const FREE: Option<u64> = Some(1 << 40);
const ORIGINAL: [u8; 300] = [37; 300];

fn key(seed: u8) -> SecretKey {
    SecretKey::from_bytes(&[seed; 32])
}

fn identity(seed: u8) -> String {
    key(seed).public().to_string()
}

fn statement(
    recipient: &SecretKey,
    sender: &str,
    holder: &str,
    id: &str,
    signed_ms: u64,
    expires_at_ms: u64,
) -> Statement {
    let (_, seal_key) = seal::new_key();
    Permission {
        permission_id: id.into(),
        recipient: recipient.public().to_string(),
        sender: sender.into(),
        holder: Holder::Named(holder.into()),
        max_sealed_bytes: 1 << 20,
        signed_ms,
        expires_at_ms,
        seal_key: Some(seal_key),
    }
    .sign(recipient)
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
    }
}

#[derive(Clone, Debug)]
struct PlacedModel {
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
}

struct HolderModel {
    _root: tempfile::TempDir,
    _sources: tempfile::TempDir,
    dir: PathBuf,
    state: Arc<State>,
    holder: String,
    recipient: String,
    keys: HashMap<String, SecretKey>,
    statements: HashMap<String, Statement>,
    sender_known: String,
    sender_stranger: String,
    clock_ms: u64,
    next_id: u32,
    placements: Vec<PlacedModel>,
    held_history: Vec<(String, String, u64, PathBuf)>,
    max_charge: HashMap<(String, String), u64>,
    blocked: Vec<PathBuf>,
    holding_on: bool,
    allowed: HashSet<&'static str>,
    action: &'static str,
    item: Item,
}

impl HolderModel {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let holder = identity(4);
        let recipient = identity(1);
        let known = identity(2);
        let stranger = identity(10);
        let signed = NOW - 60_000;
        let st_known = statement(
            &key(1),
            &known,
            &holder,
            "p-known",
            signed,
            signed + 90 * DAY,
        );
        let st_stranger = statement(
            &key(1),
            &stranger,
            &holder,
            "p-stranger",
            signed,
            signed + 90 * DAY,
        );
        let state = Arc::new(State::new(Files::open(root.path()).unwrap()));
        state.open_hold_room(Some(room())).unwrap();
        state
            .import_paired(
                Link::new(key(2).public().to_string(), Mode::Push),
                "known",
                NOW,
            )
            .unwrap();
        let mut keys = HashMap::new();
        keys.insert(known.clone(), key(2));
        keys.insert(stranger.clone(), key(10));
        let mut statements = HashMap::new();
        statements.insert(known.clone(), st_known);
        statements.insert(stranger.clone(), st_stranger);
        Self {
            dir: root.path().to_path_buf(),
            _root: root,
            _sources: sources,
            state,
            holder,
            recipient,
            keys,
            statements,
            sender_known: known,
            sender_stranger: stranger,
            clock_ms: NOW,
            next_id: 0,
            placements: Vec::new(),
            held_history: Vec::new(),
            max_charge: HashMap::new(),
            blocked: Vec::new(),
            holding_on: true,
            allowed: HashSet::new(),
            action: "init",
            item: item(),
        }
    }

    fn answer(
        &self,
        message: &HoldMessage,
        sender: &str,
        reply: HoldAnswer,
    ) -> std::result::Result<Option<HoldMessage>, String> {
        self.state
            .answer_hold_at(message, &self.holder, sender, (reply, FREE), self.clock_ms)
            .map_err(|e| format!("stuck-isolated: holder answer failed: {e:?}"))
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

    fn upload_path(&self, sender: &str, hold_id: &str) -> Option<PathBuf> {
        let p = self.stored(sender, hold_id)?;
        let u = p.upload?;
        self.state.upload_path(u.file).ok()
    }

    fn present(&self, sender: &str, hold_id: &str) -> bool {
        let shelf = self.shelf();
        shelf
            .placed
            .iter()
            .chain(&shelf.removing)
            .any(|p| p.is(sender, hold_id))
    }

    fn uploadable(&self) -> Vec<usize> {
        self.placements
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                self.clock_ms < p.expires_at_ms
                    && self
                        .stored(&p.sender, &p.hold_id)
                        .is_some_and(|s| s.upload.is_none_or(|u| u.committed.is_none()))
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn uploaded_ready(&self) -> Vec<usize> {
        self.placements
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.uploaded
                    && self.stored(&p.sender, &p.hold_id).is_some_and(|s| {
                        s.upload
                            .as_ref()
                            .is_some_and(|u| u.committed.is_none() && u.digest.is_some())
                    })
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn present_indices(&self, held_first: bool) -> Vec<usize> {
        let mut all: Vec<usize> = self
            .placements
            .iter()
            .enumerate()
            .filter(|(_, p)| self.present(&p.sender, &p.hold_id))
            .map(|(i, _)| i)
            .collect();
        if held_first {
            all.sort_by_key(|i| !self.placements[*i].seen_held);
        }
        all
    }

    fn check_held_complete(
        &self,
        p: &PlacedModel,
        reply: &HoldMessage,
    ) -> std::result::Result<(), String> {
        if reply.state.as_deref() != Some("held") {
            return Err("held-complete: reply is not held".into());
        }
        let digest = p.digest.to_hex().to_string();
        if reply.sealed_blake3.as_deref() != Some(digest.as_str()) {
            return Err(format!(
                "held-complete: sealed_blake3 differs for {}",
                p.hold_id
            ));
        }
        let stored = self
            .stored(&p.sender, &p.hold_id)
            .ok_or_else(|| format!("held-complete: no stored placement {}", p.hold_id))?;
        let upload = stored
            .upload
            .ok_or_else(|| format!("held-complete: no upload record {}", p.hold_id))?;
        if upload.committed.is_none() || upload.digest.as_deref() != Some(digest.as_str()) {
            return Err(format!(
                "held-complete: missing committed copy or digest {}",
                p.hold_id
            ));
        }
        let path = self
            .state
            .upload_path(upload.file)
            .map_err(|e| format!("held-complete: no path: {e:?}"))?;
        let bytes = fs::read(&path).map_err(|e| format!("held-complete: file unreadable: {e}"))?;
        if bytes != p.raw {
            return Err(format!(
                "held-complete: file on disk differs for {}",
                p.hold_id
            ));
        }
        Ok(())
    }

    fn check_held_removed(&mut self) -> std::result::Result<(), String> {
        let now = self.clock_ms;
        let shelf = self.shelf();
        let mut kept = Vec::new();
        for held in &self.held_history {
            let (sender, hold_id, expires, path) = held;
            if self.present(sender, hold_id) {
                kept.push(held.clone());
                continue;
            }
            let allowed = self.allowed.contains(self.action);
            let deadline = now >= *expires;
            let lost = !path.is_file();
            if allowed || deadline || lost {
                continue;
            }
            return Err(format!(
                "held-removed: {} removed held placement {hold_id} before its deadline",
                self.action
            ));
        }
        let _ = shelf;
        self.held_history = kept;
        Ok(())
    }

    fn check_budget(&mut self) -> std::result::Result<(), String> {
        let shelf = self.shelf();
        for p in shelf.charged() {
            let Some(upload) = &p.upload else { continue };
            let key = (p.sender.clone(), p.hold_id.clone());
            let before = self.max_charge.get(&key).copied().unwrap_or(0);
            if upload.received < before {
                return Err(format!(
                    "budget-kept: charged bytes fell from {before} to {} for {}",
                    upload.received, p.hold_id
                ));
            }
            self.max_charge.insert(key, upload.received);
        }
        Ok(())
    }

    fn check_lists(&self) -> std::result::Result<(), String> {
        let shelf = self.shelf();
        let Some(room) = shelf.room else {
            return Ok(());
        };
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
                "lists-bounded: ended history exceeds limit {limit}: known {known:?}, strangers {strangers}"
            ));
        }
        Ok(())
    }

    fn after(
        &mut self,
        action: &'static str,
        allowed: &[&'static str],
    ) -> std::result::Result<(), String> {
        self.action = action;
        self.allowed = allowed.iter().copied().collect();
        self.check_held_removed()?;
        self.check_budget()?;
        self.check_lists()?;
        Ok(())
    }

    fn reserve(&mut self, sender: &str, decided: HoldAnswer) -> std::result::Result<(), String> {
        self.next_id += 1;
        let hold_id = format!("h{}", self.next_id);
        let upload_id = format!("u{}", self.next_id);
        let stmt = self.statements[sender].clone();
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
        let reply = self.answer(&request, sender, decided)?;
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
            .map_err(|_| "reserve generated invalid sealed bytes".to_string())?
            .ok_or_else(|| "reserve generated no evidence".to_string())?;
            let digest = blake3::hash(&raw);
            self.placements.push(PlacedModel {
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
            });
            self.max_charge.insert(
                (
                    self.placements.last().unwrap().sender.clone(),
                    self.placements.last().unwrap().hold_id.clone(),
                ),
                0,
            );
        }
        self.after("reserve", &[])
    }

    fn pick(&self, candidates: &[usize], slot: u8) -> Option<usize> {
        if candidates.is_empty() {
            None
        } else {
            Some(candidates[slot as usize % candidates.len()])
        }
    }

    fn upload_partial(&mut self, slot: u8, amount: u8) -> std::result::Result<(), String> {
        let candidates = self.uploadable();
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("upload", &[]);
        };
        let p = self.placements[index].clone();
        let Ok(stage) = self
            .state
            .stage_upload(&p.request, &self.holder, &p.sender, FREE, || self.clock_ms)
        else {
            return self.after("upload", &[]);
        };
        let n = usize::from(1 + amount % 50).min(p.raw.len());
        stage.start(0, self.clock_ms).unwrap();
        stage.append(&p.raw[..n], self.clock_ms).unwrap();
        stage.sync(self.clock_ms, true, None).unwrap();
        drop(stage);
        self.after("upload", &[])
    }

    fn upload_complete(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.uploadable();
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("upload", &[]);
        };
        let p = self.placements[index].clone();
        let offset = self
            .stored(&p.sender, &p.hold_id)
            .and_then(|s| s.upload)
            .map_or(0, |u| u.prefix);
        let Ok(stage) = self
            .state
            .stage_upload(&p.request, &self.holder, &p.sender, FREE, || self.clock_ms)
        else {
            return self.after("upload", &[]);
        };
        if stage.start(offset, self.clock_ms).is_err() {
            return self.after("upload", &[]);
        }
        if offset < p.raw.len() as u64 {
            stage
                .append(&p.raw[offset as usize..], self.clock_ms)
                .unwrap();
        }
        stage.sync(self.clock_ms, true, Some(p.digest)).unwrap();
        drop(stage);
        self.placements[index].uploaded = true;
        self.after("upload", &[])
    }

    fn idle_tick(&mut self) {
        let mut shelf = self.shelf();
        self.state
            .count_idle(&mut shelf, Instant::now() + Duration::from_secs(60));
        self.state.save_shelf(&mut shelf).unwrap();
    }

    fn slow_upload(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates: Vec<usize> = self
            .uploadable()
            .into_iter()
            .filter(|i| {
                let p = &self.placements[*i];
                !p.uploaded
                    && self
                        .stored(&p.sender, &p.hold_id)
                        .and_then(|s| s.upload)
                        .is_none_or(|u| u.prefix == 0)
            })
            .collect();
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("slow_upload", &[]);
        };
        let p = self.placements[index].clone();
        let Ok(stage) = self
            .state
            .stage_upload(&p.request, &self.holder, &p.sender, FREE, || self.clock_ms)
        else {
            return self.after("slow_upload", &[]);
        };
        stage
            .start(0, self.clock_ms)
            .map_err(|e| format!("slow-upload-kept: start failed: {e:?}"))?;
        for chunk in p.raw.chunks(16) {
            self.idle_tick();
            stage
                .append(chunk, self.clock_ms)
                .map_err(|e| format!("slow-upload-kept: append failed: {e:?}"))?;
            stage
                .sync(self.clock_ms, false, None)
                .map_err(|e| format!("slow-upload-kept: sync failed: {e:?}"))?;
        }
        stage
            .sync(self.clock_ms, true, Some(p.digest))
            .map_err(|e| format!("slow-upload-kept: slow upload failed: {e:?}"))?;
        drop(stage);
        let stored = self.stored(&p.sender, &p.hold_id);
        let kept = stored.is_some_and(|s| {
            s.upload
                .as_ref()
                .is_some_and(|u| u.idle_ms < RESERVE_MS && u.digest.is_some())
        });
        if !kept {
            return Err(format!(
                "slow-upload-kept: steady upload {} was deleted or lost",
                p.hold_id
            ));
        }
        self.placements[index].uploaded = true;
        self.after("slow_upload", &[])
    }

    fn commit(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.uploaded_ready();
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("commit", &[]);
        };
        let p = self.placements[index].clone();
        let commit = HoldMessage {
            upload_id: Some(p.upload_id.clone()),
            sealed_blake3: Some(p.digest.to_hex().to_string()),
            envelope: Some(p.evidence.envelope.clone()),
            proof: Some(p.evidence.proof.clone()),
            standby: Some(false),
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
            && reply.state.as_deref() == Some("held")
        {
            self.check_held_complete(&p, &reply)?;
            self.placements[index].seen_held = true;
            let path = self
                .upload_path(&p.sender, &p.hold_id)
                .unwrap_or_else(|| self.dir.join("missing"));
            if !self
                .held_history
                .iter()
                .any(|h| h.0 == p.sender && h.1 == p.hold_id)
            {
                self.held_history.push((
                    p.sender.clone(),
                    p.hold_id.clone(),
                    p.expires_at_ms,
                    path,
                ));
            }
        }
        self.after("commit", &[])
    }

    fn stop(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.present_indices(true);
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("stop", &["stop"]);
        };
        let p = self.placements[index].clone();
        let request = HoldMessage::ask(STOP, &p.hold_id, &p.sender);
        self.answer(
            &request,
            &p.sender,
            HoldAnswer::Allow {
                expires_at_ms: None,
            },
        )?;
        self.after("stop", &["stop"])
    }

    fn drop_hold(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.present_indices(true);
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("drop", &["drop"]);
        };
        let p = self.placements[index].clone();
        self.state
            .drop_hold(&p.sender, &p.hold_id)
            .map_err(|e| format!("stuck-isolated: drop failed: {e:?}"))?;
        self.after("drop", &["drop"])
    }

    fn unpair_known(&mut self) -> std::result::Result<(), String> {
        self.state
            .free_holding(&self.sender_known)
            .map_err(|e| format!("stuck-isolated: unpair failed: {e:?}"))?;
        self.after("unpair", &["unpair"])
    }

    fn switch_holding(&mut self) -> std::result::Result<(), String> {
        self.holding_on = !self.holding_on;
        let room = self.holding_on.then(room);
        self.state
            .open_hold_room(room)
            .map_err(|e| format!("stuck-isolated: holding switch failed: {e:?}"))?;
        self.after("holding", &["holding"])
    }

    fn restart(&mut self) -> std::result::Result<(), String> {
        self.state = Arc::new(State::new(
            Files::open(&self.dir).map_err(|e| format!("restart failed: {e:?}"))?,
        ));
        self.after("restart", &[])
    }

    fn advance_time(&mut self, ms: u64) -> std::result::Result<(), String> {
        self.clock_ms = self.clock_ms.saturating_add(ms);
        self.state
            .live_shelf(self.clock_ms)
            .map_err(|e| format!("stuck-isolated: live shelf failed: {e:?}"))?;
        self.after("time", &[])
    }

    fn set_clock(&mut self, offset: i64) -> std::result::Result<(), String> {
        self.clock_ms = NOW.saturating_add_signed(offset);
        self.state
            .live_shelf(self.clock_ms)
            .map_err(|e| format!("stuck-isolated: live shelf failed: {e:?}"))?;
        self.after("set_clock", &[])
    }

    fn lose_file(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.present_indices(false);
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("lose_file", &["lose_file"]);
        };
        let p = self.placements[index].clone();
        if let Some(path) = self.upload_path(&p.sender, &p.hold_id)
            && path.is_file()
        {
            let _ = fs::remove_file(path);
        }
        self.after("lose_file", &["lose_file"])
    }

    fn make_undeletable(&mut self, slot: u8) -> std::result::Result<(), String> {
        let candidates = self.present_indices(false);
        let Some(index) = self.pick(&candidates, slot) else {
            return self.after("undeletable", &[]);
        };
        let p = self.placements[index].clone();
        if let Some(path) = self.upload_path(&p.sender, &p.hold_id)
            && path.is_file()
        {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            self.blocked.push(path);
        }
        self.after("undeletable", &[])
    }

    fn unblock(&mut self) -> std::result::Result<(), String> {
        for path in self.blocked.drain(..) {
            if path.is_dir() {
                let _ = fs::remove_dir(path);
            }
        }
        self.state
            .live_shelf(self.clock_ms)
            .map_err(|e| format!("stuck-isolated: cleanup failed: {e:?}"))?;
        self.after("unblock", &["unblock"])
    }
}

#[derive(Clone, Debug)]
enum Step {
    ReserveKnown(HoldAnswer),
    ReserveStranger(HoldAnswer),
    UploadPartial { slot: u8, amount: u8 },
    UploadComplete { slot: u8 },
    SlowUpload { slot: u8 },
    Commit { slot: u8 },
    Stop { slot: u8 },
    Drop { slot: u8 },
    Unpair,
    SwitchHolding,
    Restart,
    AdvanceTime(u64),
    SetClock(i64),
    LoseFile { slot: u8 },
    MakeUndeletable { slot: u8 },
    Unblock,
}

fn answer_strategy() -> impl Strategy<Value = HoldAnswer> {
    prop_oneof![
        3 => Just(HoldAnswer::Allow { expires_at_ms: None }),
        1 => Just(HoldAnswer::Full),
        1 => Just(HoldAnswer::Denied),
    ]
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => answer_strategy().prop_map(Step::ReserveKnown),
        2 => answer_strategy().prop_map(Step::ReserveStranger),
        2 => (0u8..4, 0u8..50).prop_map(|(slot, amount)| Step::UploadPartial { slot, amount }),
        6 => (0u8..4).prop_map(|slot| Step::UploadComplete { slot }),
        1 => (0u8..4).prop_map(|slot| Step::SlowUpload { slot }),
        6 => (0u8..4).prop_map(|slot| Step::Commit { slot }),
        6 => (0u8..4).prop_map(|slot| Step::Stop { slot }),
        1 => (0u8..4).prop_map(|slot| Step::Drop { slot }),
        1 => Just(Step::Unpair),
        1 => Just(Step::SwitchHolding),
        1 => Just(Step::Restart),
        1 => prop_oneof![
            Just(1_000u64),
            Just(30_000),
            Just(900_000),
            Just(DAY),
            Just(3 * DAY),
        ]
        .prop_map(Step::AdvanceTime),
        1 => (-300_000i64..=2 * DAY as i64).prop_map(Step::SetClock),
        1 => (0u8..4).prop_map(|slot| Step::LoseFile { slot }),
        2 => (0u8..4).prop_map(|slot| Step::MakeUndeletable { slot }),
        1 => Just(Step::Unblock),
    ]
}

fn run_holder(steps: &[Step]) -> std::result::Result<(), String> {
    let mut model = HolderModel::new();
    for step in steps {
        match step {
            Step::ReserveKnown(answer) => model.reserve(&model.sender_known.clone(), *answer)?,
            Step::ReserveStranger(answer) => {
                model.reserve(&model.sender_stranger.clone(), *answer)?
            }
            Step::UploadPartial { slot, amount } => model.upload_partial(*slot, *amount)?,
            Step::UploadComplete { slot } => model.upload_complete(*slot)?,
            Step::SlowUpload { slot } => model.slow_upload(*slot)?,
            Step::Commit { slot } => model.commit(*slot)?,
            Step::Stop { slot } => model.stop(*slot)?,
            Step::Drop { slot } => model.drop_hold(*slot)?,
            Step::Unpair => model.unpair_known()?,
            Step::SwitchHolding => model.switch_holding()?,
            Step::Restart => model.restart()?,
            Step::AdvanceTime(ms) => model.advance_time(*ms)?,
            Step::SetClock(offset) => model.set_clock(*offset)?,
            Step::LoseFile { slot } => model.lose_file(*slot)?,
            Step::MakeUndeletable { slot } => model.make_undeletable(*slot)?,
            Step::Unblock => model.unblock()?,
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        rng_seed: RngSeed::Fixed(418),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]
    #[test]
    fn holder_state_machine(steps in prop::collection::vec(step_strategy(), 1..60)) {
        if let Err(error) = run_holder(&steps) {
            return Err(TestCaseError::fail(error));
        }
    }
}

// ---- sender side: rule 7 and rule 6 for sealing one placement ----

struct SenderModel {
    _root: tempfile::TempDir,
    _sources: tempfile::TempDir,
    dir: PathBuf,
    state: Arc<State>,
    source_path: PathBuf,
    me: String,
    holder: String,
    recipient: String,
    key: SecretKey,
    item: Item,
    base: u64,
    ids: Vec<String>,
    reserved: HashSet<String>,
    possible_commit: HashSet<String>,
    now: u64,
}

impl SenderModel {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let base = crate::now_ms();
        let recipient_key = key(1);
        let me_key = key(2);
        let me = me_key.public().to_string();
        let holder = identity(4);
        let recipient = recipient_key.public().to_string();
        let source_path = sources.path().join("source.bin");
        fs::write(&source_path, ORIGINAL).unwrap();
        let state = Arc::new(State::new(Files::open(root.path()).unwrap()));
        state
            .import_paired(
                Link::new(recipient_key.public().to_string(), Mode::Push),
                "recipient",
                base,
            )
            .unwrap();
        let signed = base.saturating_sub(60_000);
        let stmt = statement(
            &recipient_key,
            &me,
            &holder,
            "p-sender",
            signed,
            signed + 90 * DAY,
        );
        let allow = HoldMessage {
            op: "allow".into(),
            permission: Some(stmt),
            ..HoldMessage::default()
        };
        let answer = state
            .answer_holding(&allow, &me, &recipient)
            .unwrap()
            .unwrap();
        assert_eq!(answer.0.state.as_deref(), Some("stored"));
        let dir = root.path().to_path_buf();
        Self {
            _root: root,
            _sources: sources,
            dir,
            state,
            source_path,
            me,
            holder,
            recipient,
            key: me_key,
            item: item(),
            base,
            ids: Vec::new(),
            reserved: HashSet::new(),
            possible_commit: HashSet::new(),
            now: base,
        }
    }

    fn place(&mut self) -> std::result::Result<(), String> {
        let mut file = File::open(&self.source_path).unwrap();
        let snapshot = Snapshot {
            version: "v1",
            item: &self.item,
            file: &mut file,
        };
        let placed = self
            .state
            .place_hold_file(
                &self.me,
                &self.holder,
                &self.recipient,
                &snapshot,
                self.base + DAY,
            )
            .map_err(|e| format!("place failed: {e:?}"))?
            .ok_or_else(|| "no permission covered the placement".to_string())?;
        self.ids.push(placed.hold_id);
        Ok(())
    }

    fn reserve_reply(&mut self, slot: u8) -> std::result::Result<(), String> {
        let Some(id) = self.pick(slot) else {
            return Ok(());
        };
        if self.reserved.contains(&id) {
            return Ok(());
        }
        let due = self
            .state
            .hold_due(&self.me, &id, self.now)
            .map_err(|e| format!("due failed: {e:?}"))?;
        let Some((_, Some(ask))) = due else {
            return Ok(());
        };
        if ask.op != RESERVE {
            return Ok(());
        }
        let expires = ask.expires_at_ms.unwrap_or(self.now + DAY);
        let mut reply = HoldMessage::about(RESERVE, &id, &self.me, "reserved");
        reply.reserve_until_ms = Some(expires.min(self.now + RESERVE_MS));
        reply.expires_at_ms = Some(expires);
        self.state
            .hold_heard(&ask, &reply, self.now)
            .map_err(|e| format!("heard failed: {e:?}"))?;
        self.reserved.insert(id);
        Ok(())
    }

    fn seal(&mut self, slot: u8) -> std::result::Result<(), String> {
        let Some(id) = self.pick(slot) else {
            return Ok(());
        };
        if !self.reserved.contains(&id) {
            return Ok(());
        }
        let mut file = File::open(&self.source_path).unwrap();
        let mut snapshot = Snapshot {
            version: "v1",
            item: &self.item,
            file: &mut file,
        };
        let mut out = Vec::new();
        let evidence = self
            .state
            .seal_hold_file(&id, &self.key, &mut snapshot, &mut out, None);
        if evidence.is_err() {
            return Ok(());
        }
        Ok(())
    }

    fn commit(&mut self, slot: u8) -> std::result::Result<(), String> {
        let Some(id) = self.pick(slot) else {
            return Ok(());
        };
        let commit = self
            .state
            .hold_commit(&self.me, &id, self.now)
            .map_err(|e| format!("commit failed: {e:?}"))?;
        if commit.is_some() {
            self.possible_commit.insert(id);
        }
        self.check_due()
    }

    fn stop(&mut self, slot: u8) -> std::result::Result<(), String> {
        let Some(id) = self.pick(slot) else {
            return Ok(());
        };
        self.state
            .stop_hold(&id)
            .map_err(|e| format!("stop failed: {e:?}"))?;
        self.check_due()
    }

    fn restart(&mut self) -> std::result::Result<(), String> {
        self.state = Arc::new(State::new(
            Files::open(&self.dir).map_err(|e| format!("restart failed: {e:?}"))?,
        ));
        self.check_due()
    }

    fn shift_now(&mut self, delta: i64) -> std::result::Result<(), String> {
        self.now = self.base.saturating_add_signed(delta);
        self.check_due()
    }

    fn pick(&self, slot: u8) -> Option<String> {
        if self.ids.is_empty() {
            None
        } else {
            Some(self.ids[slot as usize % self.ids.len()].clone())
        }
    }

    fn check_due(&self) -> std::result::Result<(), String> {
        for id in &self.possible_commit {
            let due = self
                .state
                .hold_due(&self.me, id, self.now)
                .map_err(|e| format!("due failed: {e:?}"))?;
            if let Some((_, Some(message))) = due
                && message.op == RESERVE
            {
                return Err(format!(
                    "no-reserve-after-commit: sender sends reserve for {id}"
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
enum SenderStep {
    Place,
    ReserveReply(u8),
    Seal(u8),
    Commit(u8),
    Stop(u8),
    Restart,
    ShiftNow(i64),
}

fn sender_step_strategy() -> impl Strategy<Value = SenderStep> {
    prop_oneof![
        4 => Just(SenderStep::Place),
        4 => (0u8..6).prop_map(SenderStep::ReserveReply),
        5 => (0u8..6).prop_map(SenderStep::Seal),
        6 => (0u8..6).prop_map(SenderStep::Commit),
        2 => (0u8..6).prop_map(SenderStep::Stop),
        1 => Just(SenderStep::Restart),
        1 => (-600_000i64..=600_000i64).prop_map(SenderStep::ShiftNow),
    ]
}

fn run_sender(steps: &[SenderStep]) -> std::result::Result<(), String> {
    let mut model = SenderModel::new();
    for step in steps {
        match step {
            SenderStep::Place => model.place()?,
            SenderStep::ReserveReply(slot) => model.reserve_reply(*slot)?,
            SenderStep::Seal(slot) => model.seal(*slot)?,
            SenderStep::Commit(slot) => model.commit(*slot)?,
            SenderStep::Stop(slot) => model.stop(*slot)?,
            SenderStep::Restart => model.restart()?,
            SenderStep::ShiftNow(delta) => model.shift_now(*delta)?,
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 48,
        rng_seed: RngSeed::Fixed(418),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]
    #[test]
    fn sender_state_machine(steps in prop::collection::vec(sender_step_strategy(), 1..50)) {
        if let Err(error) = run_sender(&steps) {
            return Err(TestCaseError::fail(error));
        }
    }
}

/// A write sink that blocks the first seal while another placement seals.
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
    let mut model = SenderModel::new();
    model.place().unwrap();
    model.place().unwrap();
    model.reserve_reply(0).unwrap();
    model.reserve_reply(1).unwrap();
    assert_eq!(model.reserved.len(), 2);
    let first_id = model.ids[0].clone();
    let second_id = model.ids[1].clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (first, second) = std::thread::scope(|scope| {
        let state = model.state.clone();
        let key = model.key.clone();
        let path = model.source_path.clone();
        let item = model.item.clone();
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
            let first = handle.join().unwrap();
            panic!("the first seal did not reach its writer: {first:?}");
        }
        let mut file = File::open(&model.source_path).unwrap();
        let mut snapshot = Snapshot {
            version: "v1",
            item: &model.item,
            file: &mut file,
        };
        let mut out = Vec::new();
        let second =
            model
                .state
                .seal_hold_file(&second_id, &model.key, &mut snapshot, &mut out, None);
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
