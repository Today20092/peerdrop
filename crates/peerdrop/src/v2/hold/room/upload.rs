//! The private file belongs to one incarnation of a reservation. Never use a
//! peer's name or id as a path, even after the person cancels and starts again.
use super::*;
use crate::state::StateError;
#[cfg(not(target_family = "wasm"))]
use crate::v2::hold::seal::original_bytes;
use crate::v2::hold::{
    hex,
    seal::{Context, Evidence},
};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::{
    fs::OpenOptions,
    io::{Seek, SeekFrom, Write},
};

type FileId = [u8; 16];

#[derive(Default)]
pub(crate) struct Uploads {
    pub(super) writing: HashSet<FileId>,
    /// The files that are on their way to their recipients.
    pub(super) sending: HashMap<FileId, crate::control::Canceller>,
    counted: HashMap<FileId, Instant>,
    /// When each standby was renewed, or this process first saw it.
    renewed: HashMap<FileId, Instant>,
    running: bool,
    total: Option<crate::control::Pace>,
    rates: HashMap<(String, String), crate::control::Pace>,
}

impl State {
    /// Limit incoming hold bytes per second until changed or restarted. Use
    /// `None` for the whole room, or name a live (sender, hold_id) pair.
    /// Passing no rate lifts that limit.
    pub fn set_hold_rate(
        &self,
        placement: Option<(&str, &str)>,
        bytes_per_second: Option<u64>,
    ) -> Result<()> {
        if bytes_per_second.is_some_and(|rate| !(16_384..=super::super::MAX_INT).contains(&rate)) {
            return Err(StateError::new("invalid hold rate"));
        }
        let pace = bytes_per_second
            .and_then(std::num::NonZeroU64::new)
            .map(crate::control::Pace::new);
        let _peers = self.alone()?;
        if let Some((sender, id)) = placement {
            if !self.shelf()?.placed.iter().any(|p| p.is(sender, id)) {
                return Err(StateError::new("unknown placement"));
            }
            let key = (sender.to_owned(), id.to_owned());
            let mut uploads = lock(&self.uploads);
            uploads.rates.remove(&key);
            if let Some(pace) = pace {
                uploads.rates.insert(key, pace);
            }
        } else {
            lock(&self.uploads).total = pace;
        }
        Ok(())
    }

    /// Actual sealed bytes through the last durable checkpoint, including retries.
    /// This excludes unused credit and bytes lost in a crash.
    pub fn hold_received(&self, sender: &str, id: &str) -> Result<Option<u64>> {
        let _peers = self.alone()?;
        Ok(self
            .shelf()?
            .placed
            .iter()
            .find(|p| p.is(sender, id))
            .map(|p| p.upload.as_ref().map_or(0, |u| u.synced_bytes)))
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn hold_rate(&self, sender: &str, id: &str) -> Option<u64> {
        let uploads = lock(&self.uploads);
        uploads
            .total
            .iter()
            .chain(uploads.rates.get(&(sender.into(), id.into())))
            .map(crate::control::Pace::rate)
            .min()
    }

    pub(super) fn retire_rates(&self, shelf: &Shelf) {
        lock(&self.uploads)
            .rates
            .retain(|(s, id), _| shelf.placed.iter().any(|p| p.is(s, id)));
    }
    pub(super) fn upload_path(&self, file: FileId) -> Result<PathBuf> {
        let dir = self
            .storage()
            .hold_directory()
            .ok_or_else(|| StateError::new("no upload directory"))?;
        Ok(dir.join(data_encoding::HEXLOWER.encode(&file)))
    }

    pub(super) fn finish_removal(&self, shelf: &mut Shelf) -> Result<()> {
        let before = shelf.removing.len();
        shelf.removing.retain(|p| {
            let Some(u) = &p.upload else { return false };
            let mut uploads = lock(&self.uploads);
            uploads.writing.remove(&u.file);
            if let Some(delivery) = uploads.sending.get(&u.file) {
                delivery.cancel();
            }
            drop(uploads);
            let Ok(path) = self.upload_path(u.file) else {
                return true;
            };
            if let Err(e) = fs::remove_file(path)
                && e.kind() != io::ErrorKind::NotFound
            {
                return true;
            }
            let mut uploads = lock(&self.uploads);
            uploads.counted.remove(&u.file);
            uploads.renewed.remove(&u.file);
            false
        });
        if shelf.removing.len() != before {
            self.put(ROOM, shelf)?;
        }
        Ok(())
    }

    pub(super) fn remove_orphans(&self, shelf: &Shelf) -> Result<()> {
        let Some(dir) = self.storage().hold_directory() else {
            return Ok(());
        };
        let entries = match fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other.map_err(StateError::new)?,
        };
        let kept: HashSet<_> = shelf
            .charged()
            .filter_map(|p| p.upload.as_ref().map(|u| u.file))
            .collect();
        for entry in entries {
            let entry = entry.map_err(StateError::new)?;
            if let Ok(file) = hex::<16>(&entry.file_name().to_string_lossy())
                && !kept.contains(&file)
            {
                fs::remove_file(entry.path()).map_err(StateError::new)?;
            }
        }
        Ok(())
    }

    pub(super) fn check_files(&self, shelf: &mut Shelf) -> Result<()> {
        for at in (0..shelf.placed.len()).rev() {
            let Some(u) = &shelf.placed[at].upload else {
                continue;
            };
            let missing = match fs::metadata(self.upload_path(u.file)?) {
                Ok(meta) => {
                    meta.len() < u.prefix || (u.committed.is_some() && meta.len() != u.prefix)
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Err(e) => return Err(StateError::new(e)),
            };
            if missing {
                // No terminal acknowledgement for an accidental loss.
                shelf.removing.push(shelf.placed.remove(at));
            }
        }
        Ok(())
    }

    pub(super) fn count_idle(&self, shelf: &mut Shelf, now: Instant) -> bool {
        let mut uploads = lock(&self.uploads);
        let mut changed = false;
        for u in shelf
            .placed
            .iter_mut()
            .filter_map(|p| p.upload.as_mut())
            .filter(|u| u.committed.is_none())
        {
            let last = uploads.counted.entry(u.file).or_insert(now);
            let elapsed = now.saturating_duration_since(*last).as_millis() as u64;
            if elapsed >= 30_000 || elapsed.saturating_add(u.idle_ms) >= RESERVE_MS {
                u.idle_ms = u.idle_ms.saturating_add(elapsed);
                *last = now;
                changed = true;
            }
        }
        changed
    }

    /// A copy whose sender went silent is held from now on, for good.
    pub(super) fn end_standby(&self, shelf: &mut Shelf, now: Instant) -> bool {
        let mut uploads = lock(&self.uploads);
        let mut changed = false;
        for u in shelf.placed.iter_mut().filter_map(|p| p.upload.as_mut()) {
            if u.standby {
                let last = *uploads.renewed.entry(u.file).or_insert(now);
                u.standby = now.saturating_duration_since(last) < STANDBY;
                changed |= !u.standby;
            }
        }
        changed
    }

    pub(crate) fn recover_uploads(self: &Arc<Self>) {
        if std::mem::replace(&mut lock(&self.uploads).running, true) {
            return;
        }
        {
            let alone = self.alone();
            if alone.is_ok()
                && let Ok(shelf) = self.live_shelf(crate::now_ms())
            {
                let _ = self.remove_orphans(&shelf);
            }
            if alone.is_ok() {
                let _ = self.forget_accepted(crate::now_ms());
            }
        }
        let state = Arc::downgrade(self);
        n0_future::task::spawn(async move {
            loop {
                n0_future::time::sleep(std::time::Duration::from_secs(30)).await;
                let Some(state) = state.upgrade() else { break };
                let _ = state.hold_usage();
            }
        });
    }

    pub(super) fn commit_upload(
        &self,
        m: &HoldMessage,
        me: &str,
        from: &str,
        clock: impl Fn() -> u64,
    ) -> std::result::Result<HoldMessage, Error> {
        let (
            Some(id),
            Some(sender),
            Some(upload),
            Some(t),
            Some(proof),
            Some(envelope),
            Some(standby),
        ) = (
            &m.hold_id,
            &m.sender,
            &m.upload_id,
            &m.sealed_blake3,
            &m.proof,
            &m.envelope,
            m.standby,
        )
        else {
            return Err(Error::Unexpected);
        };
        let say = |state| HoldMessage::about("commit", id, sender, state);
        if from != sender {
            return Ok(say(UNKNOWN));
        }
        let _peers = self.alone()?;
        let now = clock();
        let mut shelf = self.live_shelf(now)?;
        if shelf.pending(from, id) {
            return Err(StateError::new("deletion pending").into());
        }
        let Some(p) = shelf.placed.iter_mut().find(|p| p.is(from, id)) else {
            let over = shelf.terminal("commit", from, id);
            return Ok(over.unwrap_or_else(|| say(UNKNOWN)));
        };
        if *upload != p.upload_id {
            return Ok(say(DENIED));
        }
        let Some(u) = &p.upload else {
            return Ok(say(UNKNOWN));
        };
        let evidence = Evidence {
            envelope: envelope.clone(),
            proof: proof.clone(),
        };
        if let Some(saved) = &u.committed {
            if saved != &evidence || u.digest.as_ref() != Some(t) {
                return Ok(say(DENIED));
            }
            let ends = u.standby && !standby;
            if u.standby && standby {
                lock(&self.uploads).renewed.insert(u.file, Instant::now());
            }
            if ends && let Some(u) = &mut p.upload {
                u.standby = false;
            }
            let reply = p.reply("commit");
            if ends {
                self.save_shelf(&mut shelf)?;
            }
            return Ok(reply);
        }
        let Ok(permission) = Permission::read(&p.permission, &p.recipient) else {
            return Ok(say(DENIED));
        };
        if p.uncertain(permission.signed_ms, now)
            || u.digest.is_none()
            || lock(&self.uploads).writing.contains(&u.file)
        {
            return Ok(p.reply("commit"));
        }
        let Ok(digest) = hex::<32>(t) else {
            return Ok(say(DENIED));
        };
        let ctx = Context {
            holder: me.into(),
            hold_id: id.clone(),
            upload_id: upload.clone(),
            sealed_bytes: p.sealed_bytes,
            expires_at_ms: p.expires_at_ms,
            permission: p.permission.clone(),
        };
        if fs::metadata(self.upload_path(u.file)?)
            .map_err(StateError::new)?
            .len()
            != u.prefix
            || u.digest.as_ref() != Some(t)
            || u.prefix != p.sealed_bytes
            || evidence
                .check(&p.recipient, from, &ctx, u.prefix, &digest)
                .is_err()
        {
            return Ok(say(DENIED));
        }
        // The receiver hashed the resumed prefix and every new byte before sync.
        let u = p.upload.as_mut().ok_or(Error::Unexpected)?;
        u.committed = Some(evidence);
        u.standby = standby;
        if standby {
            lock(&self.uploads).renewed.insert(u.file, Instant::now());
        }
        let reply = p.reply("commit");
        self.save_shelf(&mut shelf)?;
        Ok(reply)
    }
}

/// Only this attempt may extend the private file. A stopped writer can never
/// address a replacement reservation, even with all the same wire fields.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct Stage {
    state: Arc<State>,
    placement: (String, String),
    file: FileId,
    batch: std::sync::Mutex<Option<Batch>>,
}

#[cfg(not(target_family = "wasm"))]
const WINDOW: u64 = 8 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
struct Batch {
    output: fs::File,
    offset: u64,
    credit: u64,
    dirty: bool,
    /// The disk refused a sync. A second one may say yes, with those bytes gone.
    refused: bool,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Stage {
    fn drop(&mut self) {
        lock(&self.state.uploads).writing.remove(&self.file);
    }
}

#[cfg(not(target_family = "wasm"))]
impl State {
    pub(crate) fn stage_upload(
        self: &Arc<Self>,
        reservation: &HoldMessage,
        me: &str,
        from: &str,
        free: Option<u64>,
        clock: impl FnOnce() -> u64,
    ) -> std::result::Result<Stage, Error> {
        use crate::wire::DeclineReason::{Busy, StorageFull, Unauthorized};
        let _peers = self.alone()?;
        let now = clock();
        let mut shelf = self.live_shelf(now)?;
        let asked = Asked::of(reservation).ok_or(Error::Unexpected)?;
        let needed = shelf
            .placed
            .iter()
            .map(Placed::unwritten)
            .fold(0, u64::saturating_add);
        let p = shelf
            .placed
            .iter_mut()
            .find(|p| p.is(from, asked.hold_id) && asked.sender == from && asked.is_that_of(p))
            .ok_or(Error::Declined(Unauthorized))?;
        let permission = Permission::read(&p.permission, &p.recipient)
            .map_err(|_| Error::Declined(Unauthorized))?;
        if p.uncertain(permission.signed_ms, now) {
            return Err(Error::Declined(Busy));
        }
        if !permission.allows(&Placement {
            sender: from,
            holder: me,
            sealed_bytes: p.sealed_bytes,
            now_ms: now,
        }) || !permission.can_seal()
            || original_bytes(p.sealed_bytes).is_err()
            || p.upload.as_ref().is_some_and(|u| u.committed.is_some())
        {
            return Err(Error::Declined(Unauthorized));
        }
        if free.is_none_or(|bytes| bytes < needed) {
            return Err(Error::Declined(StorageFull));
        }
        let u = p.upload.get_or_insert_with(|| Upload {
            file: rand::random(),
            ..Upload::default()
        });
        let file = u.file;
        if !lock(&self.uploads).writing.insert(file) {
            return Err(Error::Declined(Busy));
        }
        let stage = Stage {
            state: self.clone(),
            placement: (from.into(), p.hold_id.clone()),
            batch: Default::default(),
            file,
        };
        let path = self.upload_path(file)?;
        let dir = path.parent().ok_or(Error::Unexpected)?;
        crate::owner_only::create_dir(dir).map_err(StateError::new)?;
        match fs::metadata(&path) {
            Ok(meta) if meta.len() >= u.prefix => {
                if meta.len() > u.prefix {
                    OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .and_then(|f| f.set_len(u.prefix))
                        .map_err(StateError::new)?;
                }
            }
            Ok(_) => return Err(Error::Declined(Busy)),
            Err(e) if e.kind() == io::ErrorKind::NotFound && u.prefix == 0 => {
                crate::owner_only::create_file(&path).map_err(StateError::new)?;
                #[cfg(unix)]
                fs::File::open(dir)
                    .and_then(|d| d.sync_all())
                    .map_err(StateError::new)?;
            }
            Err(e) => return Err(StateError::new(e).into()),
        }
        lock(&self.uploads)
            .counted
            .entry(file)
            .or_insert_with(Instant::now);
        self.save_shelf(&mut shelf)?;
        Ok(stage)
    }
}

#[cfg(not(target_family = "wasm"))]
impl State {
    /// What one offer leaves at `now_ms`, with the `free` bytes of the disk given:
    /// the offset that it starts from, and the bytes on disk once those that
    /// `arrive` from there are, or `None` if it is declined. For test vectors.
    #[doc(hidden)]
    pub fn upload_hold_at(
        self: &Arc<Self>,
        offer: &crate::v2::Offer,
        reservation: &HoldMessage,
        (me, from): (&str, &str),
        free: Option<u64>,
        arrive: impl FnOnce(u64) -> Vec<u8>,
        now_ms: u64,
    ) -> std::result::Result<Option<(u64, u64)>, Error> {
        if !receive::is_reserved(offer, reservation) {
            return Ok(None);
        }
        let stage = match self.stage_upload(reservation, me, from, free, || now_ms) {
            Err(Error::Declined(_)) => return Ok(None),
            other => other?,
        };
        let path = stage.path()?;
        let mut whole = fs::read(&path).map_err(StateError::new)?;
        let at = whole.len() as u64;
        let bytes = arrive(at);
        whole.extend(&bytes);
        stage.start(at, now_ms)?;
        stage.append(&bytes, now_ms)?;
        let ended = reservation.sealed_bytes == Some(whole.len() as u64);
        stage.sync(now_ms, true, ended.then(|| blake3::hash(&whole)))?;
        let kept = fs::metadata(path).map_err(StateError::new)?.len();
        Ok(Some((at, kept)))
    }
}

#[cfg(not(target_family = "wasm"))]
impl Stage {
    fn path(&self) -> Result<PathBuf> {
        self.state.upload_path(self.file)
    }

    fn update(&self, now: u64, change: impl FnOnce(&mut Upload, u64) -> Result<()>) -> Result<()> {
        let _peers = self.state.alone()?;
        let mut shelf = self.state.shelf()?;
        self.state.count_idle(&mut shelf, Instant::now());
        let (u, size) = shelf
            .placed
            .iter_mut()
            .filter(|p| now < p.expires_at_ms)
            .filter_map(|p| Some((p.upload.as_mut()?, p.sealed_bytes)))
            .find(|(u, _)| u.file == self.file && u.idle_ms < RESERVE_MS && u.committed.is_none())
            .ok_or_else(|| StateError::new("upload ended"))?;
        change(u, size)?;
        self.state.save_shelf(&mut shelf)
    }

    fn start(&self, offset: u64, now: u64) -> Result<()> {
        let mut batch = lock(&self.batch);
        self.update(now, |u, _| {
            if offset != 0 && offset != u.prefix {
                return Err(StateError::new("different upload offset"));
            }
            u.prefix = offset;
            u.digest = None;
            Ok(())
        })?;
        let mut output = OpenOptions::new()
            .write(true)
            .open(self.path()?)
            .map_err(StateError::new)?;
        output.set_len(offset).map_err(StateError::new)?;
        output
            .seek(SeekFrom::Start(offset))
            .map_err(StateError::new)?;
        *batch = Some(Batch {
            output,
            offset,
            credit: 0,
            dirty: false,
            refused: false,
        });
        Ok(())
    }

    // Charge ahead. A crash may waste the rest of one window but never
    // restores spent credit. Only a synced prefix is safe to advertise.
    fn checkpoint(
        &self,
        b: &mut Batch,
        now: u64,
        more: bool,
        digest: Option<blake3::Hash>,
    ) -> Result<()> {
        if b.refused {
            return Err(StateError::new("upload not saved"));
        }
        if b.dirty || digest.is_some() {
            b.output.sync_all().map_err(|e| {
                b.refused = true;
                StateError::new(e)
            })?;
        }
        let mut credit = 0;
        self.update(now, |u, size| {
            if b.offset > size || digest.is_some() && b.offset != size {
                return Err(StateError::new("wrong upload length"));
            }
            u.received -= b.credit;
            if more {
                credit = WINDOW.min(size - b.offset).min(3 * size - u.received);
                u.received += credit;
            }
            u.synced_bytes += b.offset - u.prefix;
            u.progress(b.offset);
            u.digest = digest.map(|t| t.to_hex().to_string());
            if b.dirty {
                lock(&self.state.uploads)
                    .counted
                    .insert(self.file, Instant::now());
            }
            Ok(())
        })?;
        b.dirty = false;
        b.credit = credit;
        Ok(())
    }

    fn append(&self, mut bytes: &[u8], now: u64) -> Result<()> {
        let mut batch = lock(&self.batch);
        let b = batch
            .as_mut()
            .ok_or_else(|| StateError::new("upload not started"))?;
        while !bytes.is_empty() {
            if !lock(&self.state.uploads).writing.contains(&self.file) {
                return Err(StateError::new("upload ended"));
            }
            if b.credit == 0 {
                self.checkpoint(b, now, true, None)?;
            }
            let n = bytes.len().min(b.credit as usize);
            if n == 0 {
                return Err(StateError::new("upload limit"));
            }
            b.output.write_all(&bytes[..n]).map_err(StateError::new)?;
            b.offset += n as u64;
            b.credit -= n as u64;
            b.dirty = true;
            bytes = &bytes[n..];
            if b.credit == 0 {
                self.checkpoint(b, now, false, None)?;
            }
        }
        Ok(())
    }

    fn sync(&self, now: u64, end: bool, digest: Option<blake3::Hash>) -> Result<()> {
        let mut batch = lock(&self.batch);
        if let Some(b) = batch.as_mut() {
            if b.dirty || digest.is_some() || end && b.credit != 0 {
                self.checkpoint(b, now, false, digest)?;
            }
            if end {
                *batch = None
            }
        } else if digest.is_some() {
            return Err(StateError::new("upload not started"));
        }
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
mod receive;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod model;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::v2::hold::seal::{self, Item, Sealer};
    use iroh::SecretKey;
    use std::io::Cursor;

    #[test]
    fn resume_commit_and_stop_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let reopen = || Arc::new(State::new(crate::state::Files::open(dir.path()).unwrap()));
        let now = 1_800_000_000_000;
        let earlier = now - 100_000_000_000;
        let s = SecretKey::generate();
        let r = SecretKey::generate();
        let h = SecretKey::generate().public().to_string();
        let sender = s.public().to_string();
        let p = Permission {
            sender: sender.clone(),
            recipient: r.public().to_string(),
            holder: Holder::Named(h.clone()),
            signed_ms: now,
            expires_at_ms: now + 86_400_000,
            permission_id: "permission".into(),
            max_sealed_bytes: 1000,
            seal_key: Some(seal::new_key().1),
        };
        let ctx = Context {
            holder: h.clone(),
            hold_id: "a".into(),
            upload_id: "up".into(),
            sealed_bytes: 100,
            expires_at_ms: p.expires_at_ms,
            permission: p.sign(&r).unwrap(),
        };
        let item = Item {
            delivery_id: "d".into(),
            item_id: "i".into(),
            name: "test".into(),
            modified_ms: None,
        };
        let mut bytes = Vec::new();
        let ev = Sealer {
            ctx: &ctx,
            permission: &p,
            secret: rand::random(),
            item: &item,
            previous: None,
        }
        .write(&s, &mut Cursor::new([42u8; 84]), &mut bytes, None)
        .unwrap()
        .unwrap();
        let t = blake3::hash(&bytes);
        let msg = |op| HoldMessage::ask(op, "a", &sender);
        let reserve = HoldMessage {
            permission: Some(ctx.permission),
            recipient: Some(p.recipient),
            upload_id: Some(ctx.upload_id.clone()),
            sealed_bytes: Some(100),
            expires_at_ms: Some(ctx.expires_at_ms),
            ..msg(RESERVE)
        };
        let mut commit = HoldMessage {
            upload_id: Some(ctx.upload_id),
            sealed_blake3: Some(t.to_hex().to_string()),
            envelope: Some(ev.envelope),
            proof: Some(ev.proof),
            standby: Some(false),
            ..msg("commit")
        };
        let answer = |state: &State, m: &HoldMessage, time| {
            state
                .answer_hold_at(
                    m,
                    &h,
                    &sender,
                    (
                        HoldAnswer::Allow {
                            expires_at_ms: None,
                        },
                        Some(1000),
                    ),
                    time,
                )
                .unwrap()
                .unwrap()
                .state
                .unwrap()
        };
        let start = |state: &Arc<State>, time| {
            state.stage_upload(&reserve, &h, &sender, Some(1000), || time)
        };
        let state = reopen();
        state
            .open_hold_room(Some(HoldRoom {
                max_bytes: 1000,
                max_placements: 4,
                strangers_max_bytes: Some(500),
            }))
            .unwrap();
        assert_eq!(answer(&state, &commit, now), UNKNOWN);
        assert_eq!(answer(&state, &reserve, now), RESERVED);
        let key = Some((sender.as_str(), "a"));
        assert!(state.set_hold_rate(key, Some(16383)).is_err());
        state.set_hold_rate(key, Some(20000)).unwrap();
        state.set_hold_rate(None, Some(16384)).unwrap();
        assert_eq!(state.hold_rate(&sender, "a"), Some(16384));
        state.set_hold_rate(None, None).unwrap();
        assert_eq!(state.hold_rate(&sender, "a"), Some(20000));
        // A crash loses the unsynced suffix but cannot refund the window.
        let stage = start(&state, now).unwrap();
        stage.start(0, now).unwrap();
        stage.append(&bytes[..7], now).unwrap();
        drop(stage);
        let restarted = reopen();
        let stage = start(&restarted, now).unwrap();
        assert_eq!(fs::metadata(stage.path().unwrap()).unwrap().len(), 0);
        assert_eq!(restarted.hold_received(&sender, "a").unwrap(), Some(0));
        let shelf = restarted.shelf().unwrap();
        assert_eq!(shelf.placed[0].upload.as_ref().unwrap().received, 100);
        drop(stage);
        assert_eq!(answer(&state, &msg(STOP), now), STOPPED);
        assert_eq!(answer(&state, &reserve, now), RESERVED);
        // The stop overtakes the first commit of a whole upload.
        let stage = start(&state, now).unwrap();
        stage.start(0, now).unwrap();
        stage.append(&bytes, now).unwrap();
        stage.sync(now, true, Some(t)).unwrap();
        let path = stage.path().unwrap();
        drop(stage);
        assert_eq!(answer(&state, &msg(STOP), now), STOPPED);
        assert_eq!(answer(&state, &commit, now), UNKNOWN);
        assert!(!path.exists() && state.shelf().unwrap().placed.is_empty());
        assert_eq!(answer(&state, &reserve, now), RESERVED);
        // Keep restarting at zero and reconnect between attempts.
        for i in 1..=6 {
            let state = reopen();
            let stage = start(&state, now).unwrap();
            stage.start(0, now).unwrap();
            stage.append(&bytes[..50], now).unwrap();
            stage.sync(now, true, None).unwrap();
            assert_eq!(state.hold_received(&sender, "a").unwrap(), Some(i * 50));
        }
        assert_eq!(answer(&state, &msg(STATUS), now), UNKNOWN);
        assert_eq!(answer(&state, &reserve, now), RESERVED);
        let stage = start(&state, now).unwrap();
        assert!(start(&state, now).is_err());
        let path = stage.path().unwrap();
        stage.start(0, now).unwrap();
        stage.append(&bytes[..50], now).unwrap();
        stage.sync(now, true, None).unwrap();
        drop(stage);
        drop(state);
        for time in [now - 1, earlier] {
            let state = reopen();
            assert_eq!(answer(&state, &msg(STATUS), time), "partial");
            assert_eq!(answer(&state, &commit, time), "partial");
            assert_eq!(fs::read(&path).unwrap(), bytes[..50]);
            assert_eq!(start(&state, time).is_ok(), time == now - 1);
        }
        // The disk may say yes the second time, and the bytes are gone all the same.
        let state = reopen();
        let stage = start(&state, now).unwrap();
        stage.start(50, now).unwrap();
        stage.append(&bytes[50..60], now).unwrap();
        let swap = |output| {
            let mut batch = lock(&stage.batch);
            std::mem::replace(&mut batch.as_mut().unwrap().output, output)
        };
        // Neither of these can be synced: a file open only for reading on Windows, and a device.
        let refuses = if cfg!(windows) {
            path.as_path()
        } else {
            "/dev/null".as_ref()
        };
        let output = swap(fs::File::open(refuses).unwrap());
        assert!(stage.sync(now, false, None).is_err());
        swap(output);
        assert!(stage.sync(now, true, None).is_err());
        drop(stage);
        let shelf = state.shelf().unwrap();
        assert_eq!(shelf.placed[0].upload.as_ref().unwrap().prefix, 50);
        drop(shelf);
        drop(state);
        assert_eq!(fs::metadata(&path).unwrap().len(), 60);
        let state = reopen();
        let stage = start(&state, now).unwrap();
        // So what was refused is written again, not read back.
        assert_eq!(fs::metadata(&path).unwrap().len(), 50);
        stage.start(50, now).unwrap();
        stage.append(&bytes[50..], now).unwrap();
        stage.sync(now, true, Some(t)).unwrap();
        drop(stage);
        assert_eq!(answer(&state, &commit, earlier), "partial");
        fs::write(&path, [0; 101]).unwrap();
        assert_eq!(answer(&state, &commit, now), DENIED);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(answer(&state, &commit, now), "held");
        drop(state);
        for time in [now - 1, earlier, now + RESERVE_MS] {
            let state = reopen();
            assert_eq!(answer(&state, &msg(STATUS), time), "held");
            assert_eq!(answer(&state, &commit, time), "held");
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        // At the deadline the file goes, also if nobody was there to see it pass.
        let over = tempfile::tempdir().unwrap();
        let copy = over.path().join("uploads");
        fs::create_dir(&copy).unwrap();
        fs::copy(&path, copy.join(path.file_name().unwrap())).unwrap();
        let moved = State::new(crate::state::Files::open(over.path()).unwrap());
        moved.put(ROOM, &reopen().shelf().unwrap()).unwrap();
        let moved = Arc::new(moved);
        assert_eq!(answer(&moved, &msg(STATUS), ctx.expires_at_ms - 1), "held");
        assert_eq!(answer(&moved, &msg(STATUS), ctx.expires_at_ms), UNKNOWN);
        assert_eq!(fs::read_dir(&copy).unwrap().count(), 0);
        let envelope = commit.envelope.replace("wrong".into());
        assert_eq!(answer(&reopen(), &commit, now), DENIED);
        commit.envelope = envelope;
        // Simulate a crash after blocking access. A directory at the file
        // name makes unlink fail on every platform.
        let state = reopen();
        let mut shelf = state.shelf().unwrap();
        assert_eq!(usage(shelf.charged()).held, 1);
        shelf.remove(0, true);
        state.put(ROOM, &shelf).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(answer(&reopen(), &msg(STOP), earlier), "pending");
        assert_eq!(usage(state.shelf().unwrap().charged()).bytes, 100);
        let mut other = reserve.clone();
        other.hold_id = Some("other".into());
        state
            .import_paired(
                crate::link::Link::new(sender.clone(), crate::link::Mode::Push),
                "test",
                now,
            )
            .unwrap();
        assert_eq!(answer(&state, &other, now), RESERVED);
        assert!(state.drop_hold(&sender, "other").unwrap());
        fs::remove_dir(&path).unwrap();
        assert_eq!(answer(&reopen(), &msg(STOP), earlier), STOPPED);
        assert!(!path.exists());
        assert_eq!(answer(&reopen(), &msg(STOP), now), STOPPED);
        assert_eq!(answer(&reopen(), &reserve, now), STOPPED);
        // The stop overtook a repeat of the commit.
        assert_eq!(answer(&reopen(), &commit, now), STOPPED);
        assert!(reopen().shelf().unwrap().placed.is_empty());
        assert_eq!(answer(&reopen(), &commit, ctx.expires_at_ms), UNKNOWN);
    }

    /// One holder store that two processes have open. All that a process knows
    /// of an upload beside the store is in its `State`.
    struct Two {
        a: Arc<State>,
        b: Arc<State>,
        h: String,
        sender: String,
        reserve: HoldMessage,
        commit: HoldMessage,
        bytes: Vec<u8>,
        t: blake3::Hash,
        now: u64,
        _dir: tempfile::TempDir,
    }

    impl Two {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let open = || Arc::new(State::new(crate::state::Files::open(dir.path()).unwrap()));
            let (a, b) = (open(), open());
            let now = 1_800_000_000_000;
            let s = SecretKey::generate();
            let r = SecretKey::generate();
            let h = SecretKey::generate().public().to_string();
            let sender = s.public().to_string();
            let p = Permission {
                sender: sender.clone(),
                recipient: r.public().to_string(),
                holder: Holder::Named(h.clone()),
                signed_ms: now,
                expires_at_ms: now + 86_400_000,
                permission_id: "permission".into(),
                max_sealed_bytes: 1000,
                seal_key: Some(seal::new_key().1),
            };
            let ctx = Context {
                holder: h.clone(),
                hold_id: "a".into(),
                upload_id: "up".into(),
                sealed_bytes: 100,
                expires_at_ms: p.expires_at_ms,
                permission: p.sign(&r).unwrap(),
            };
            let item = Item {
                delivery_id: "d".into(),
                item_id: "i".into(),
                name: "test".into(),
                modified_ms: None,
            };
            let mut bytes = Vec::new();
            let ev = Sealer {
                ctx: &ctx,
                permission: &p,
                secret: rand::random(),
                item: &item,
                previous: None,
            }
            .write(&s, &mut Cursor::new([42u8; 84]), &mut bytes, None)
            .unwrap()
            .unwrap();
            let t = blake3::hash(&bytes);
            let msg = |op| HoldMessage::ask(op, "a", &sender);
            let reserve = HoldMessage {
                permission: Some(ctx.permission),
                recipient: Some(p.recipient),
                upload_id: Some(ctx.upload_id.clone()),
                sealed_bytes: Some(100),
                expires_at_ms: Some(ctx.expires_at_ms),
                ..msg(RESERVE)
            };
            let commit = HoldMessage {
                upload_id: Some(ctx.upload_id),
                sealed_blake3: Some(t.to_hex().to_string()),
                envelope: Some(ev.envelope),
                proof: Some(ev.proof),
                standby: Some(false),
                ..msg("commit")
            };
            a.open_hold_room(Some(HoldRoom {
                max_bytes: 1000,
                max_placements: 4,
                strangers_max_bytes: Some(500),
            }))
            .unwrap();
            let two = Self {
                a,
                b,
                h,
                sender,
                reserve,
                commit,
                bytes,
                t,
                now,
                _dir: dir,
            };
            assert_eq!(two.answer(&two.a, &two.reserve), RESERVED);
            assert_eq!(two.answer(&two.b, &two.reserve), RESERVED);
            let shelf = two.b.shelf().unwrap();
            assert_eq!(usage(shelf.charged()).bytes, 100, "one place, not two");
            two
        }
        fn answer(&self, state: &State, m: &HoldMessage) -> String {
            let yes = HoldAnswer::Allow {
                expires_at_ms: None,
            };
            let reply = state.answer_hold_at(m, &self.h, &self.sender, (yes, Some(1000)), self.now);
            reply.unwrap().unwrap().state.unwrap()
        }
        fn stage(&self, state: &Arc<State>) -> std::result::Result<Stage, Error> {
            state.stage_upload(&self.reserve, &self.h, &self.sender, Some(1000), || {
                self.now
            })
        }
        /// `held` lets the sender delete its file, so then the copy has to be right.
        fn is_right(&self, state: &State, path: &std::path::Path, said: &str) {
            let now = self.answer(state, &HoldMessage::ask(STATUS, "a", &self.sender));
            let right = fs::read(path).is_ok_and(|b| b == self.bytes);
            assert!(
                said != "held" || right,
                "commit said {said}, now {now}, and the copy is wrong"
            );
        }
    }

    #[test]
    fn a_second_process_that_begins_and_dies_leaves_no_hole() {
        let two = Two::new();
        let first = two.stage(&two.a).unwrap();
        first.start(0, two.now).unwrap();
        first.append(&two.bytes[..50], two.now).unwrap();
        let path = first.path().unwrap();
        // The sender reconnects and reaches the other process, which dies at once.
        let second = two.stage(&two.b);
        drop(second);
        // It may fail now, and then no `held` follows.
        let _ = first
            .append(&two.bytes[50..], two.now)
            .and_then(|()| first.sync(two.now, true, Some(two.t)));
        drop(first);
        two.is_right(&two.a, &path, &two.answer(&two.a, &two.commit));
    }

    #[test]
    fn a_second_process_changes_no_byte_of_a_held_file() {
        let two = Two::new();
        let first = two.stage(&two.a).unwrap();
        first.start(0, two.now).unwrap();
        let path = first.path().unwrap();
        let second = two.stage(&two.b);
        if let Ok(second) = &second {
            second.start(0, two.now).unwrap();
            second.append(&[7], two.now).unwrap();
        }
        first.append(&two.bytes, two.now).unwrap();
        first.sync(two.now, true, Some(two.t)).unwrap();
        drop(first);
        let said = two.answer(&two.a, &two.commit);
        if let Ok(second) = second {
            // Its window was charged before, so it asks nobody.
            let _ = second.append(&[7; 60], two.now);
        }
        two.is_right(&two.a, &path, &said);
    }

    #[test]
    fn a_slower_process_counts_right_after_the_faster_one_is_done() {
        let two = Two::new();
        let first = two.stage(&two.a).unwrap();
        first.start(0, two.now).unwrap();
        let Ok(second) = two.stage(&two.b) else {
            return;
        };
        second.start(0, two.now).unwrap();
        second.append(&two.bytes[..50], two.now).unwrap();
        first.append(&two.bytes, two.now).unwrap();
        first.sync(two.now, true, Some(two.t)).unwrap();
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            second.sync(two.now, true, None)
        }));
        assert!(end.is_ok(), "the slower process panicked");
        drop((first, second));
        let u = two.a.shelf().unwrap().placed[0].upload.clone().unwrap();
        let said = two.answer(&two.a, &two.commit);
        two.is_right(&two.a, &two.a.upload_path(u.file).unwrap(), &said);
    }
}
