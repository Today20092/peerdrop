//! The sender's side of asking for room (§11.11): what it asked of which
//! holder, on disk before it is sent.
//!
//! The app makes a placement with [`State::place_hold`], and calls
//! [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) for it
//! whenever it meets that holder or wants to know more.

use super::Permission;
use super::seal::{Context, Evidence, Item, Sealer, sealed_bytes};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;

use super::give::{DENIED, ENDED, HoldMessage, RESERVE, RESERVED, STATUS, STOP};
use super::{Held, Invalid, MAX_INT, Outcome, Placement, Statement};
use crate::now_ms;
use crate::state::{Result, State, StateError, lock};

const SENT: &str = "hold-sent";
/// How long a placement is remembered after its deadline: 30 days.
const REMEMBERED_MS: u64 = 2_592_000_000;

/// What a sender knows of a placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HoldState {
    /// Asked, or not even that. The holder has not answered.
    Reserving,
    /// Room is kept. Both times are by the holder's clock: ask again before
    /// something depends on them.
    Reserved {
        reserve_until_ms: u64,
        expires_at_ms: u64,
    },
    /// As `Held`, but the holder does not bring it to the recipient while this
    /// peer renews that with
    /// [`Persistent::commit_hold`](crate::v2::Persistent::commit_hold).
    Standby,
    /// The holder confirmed this sealed copy, not a recipient save.
    Held,
    /// A commit may have reached the holder, but the file cannot be confirmed.
    Unconfirmed,
    /// No room now. The same request may work later.
    Full,
    /// The holder does not take this request.
    Denied,
    /// This peer wants it stopped, and the holder has not confirmed.
    Stopping,
    /// The holder confirmed that it has nothing of it.
    Gone,
    /// The deadline is over.
    Expired,
    /// The recipient signed that it verified and saved the file.
    Saved,
    /// The recipient signed that its person does not want this file.
    Declined,
    /// The recipient signed that it takes no copies under this permission any
    /// more. It says nothing about the file, so the send stays open.
    Withdrawn,
}

/// A sealed file that this sender wants a holder to keep for a recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HoldPlacement {
    pub hold_id: String,
    pub holder: String,
    pub recipient: String,
    pub sealed_bytes: u64,
    /// The deadline that this sender asked for.
    pub expires_at_ms: u64,
    pub state: HoldState,
    /// When the holder last said something about it.
    pub confirmed_ms: Option<u64>,
    /// What the recipient signed, for `Saved`, `Declined` and `Withdrawn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Statement>,
    pub(crate) upload_id: String,
    permission: Statement,
    // Digest and effective deadline. Store this before the first commit attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) commit: Option<(String, u64)>,
    /// The holder said that it can keep a copy on standby.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    knows_standby: bool,
    /// The holder has every byte, though it was not told yet that they are all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) uploaded: bool,
}

impl HoldPlacement {
    fn is_over(&self) -> bool {
        use HoldState::{Denied, Expired, Gone};
        matches!(self.state, Denied | Expired | Gone) || self.result.is_some()
    }

    /// Takes a result of the recipient, whoever brings it. `me` is the sender.
    /// False if it is none for this file.
    fn end(&mut self, me: &str, result: &Statement) -> bool {
        let Some((sealed_blake3, _)) = &self.commit else {
            return false;
        };
        let held = Held {
            hold_id: &self.hold_id,
            recipient: &self.recipient,
            sender: me,
            sealed_blake3,
        };
        let Ok(outcome) = Outcome::read(result, &held) else {
            return false;
        };
        // `saved` wins over whatever came before, and nothing wins over it.
        if self.result.is_none() || (outcome == Outcome::Saved && self.state != HoldState::Saved) {
            self.state = match outcome {
                Outcome::Saved => HoldState::Saved,
                Outcome::Declined => HoldState::Declined,
                Outcome::Withdrawn => HoldState::Withdrawn,
            };
            self.result = Some(result.clone());
        }
        true
    }

    /// Always the same bytes, so that a holder knows a repeat.
    pub(crate) fn reserve(&self, me: &str) -> HoldMessage {
        HoldMessage {
            recipient: Some(self.recipient.clone()),
            upload_id: Some(self.upload_id.clone()),
            sealed_bytes: Some(self.sealed_bytes),
            expires_at_ms: Some(self.expires_at_ms),
            permission: Some(self.permission.clone()),
            ..HoldMessage::ask(RESERVE, &self.hold_id, me)
        }
    }

    /// Takes the holder's `reply` to `op`. False if it counts as none.
    fn hear(&mut self, op: &str, reply: &HoldMessage, now_ms: u64) -> bool {
        use HoldState::{Denied, Expired, Full, Gone, Reserved, Reserving, Stopping};
        if reply.state.as_deref() == Some(ENDED) || self.result.is_some() {
            let said = reply.sender.as_deref().zip(reply.result.as_ref());
            let ended = said.is_some_and(|(me, result)| self.end(me, result));
            if ended {
                self.confirmed_ms = Some(now_ms);
            }
            return ended;
        }
        let state = reply.state.as_deref().unwrap_or_default();
        let next = match (op, state) {
            (RESERVE | STATUS | "commit", "partial" | "held" | "standby") => {
                if self.is_over() || reply.upload_id.as_ref() != Some(&self.upload_id) {
                    return false;
                }
                let end = match self.state {
                    Reserved { expires_at_ms, .. } => Some(expires_at_ms),
                    _ => self.commit.as_ref().map(|(_, end)| *end),
                };
                if end.is_none() || reply.expires_at_ms != end {
                    return false;
                }
                if self.state == Stopping {
                    Stopping
                } else if state != "partial" {
                    if self.commit.is_none()
                        || reply.sealed_blake3.as_ref()
                            != self.commit.as_ref().map(|(digest, _)| digest)
                    {
                        return false;
                    }
                    match (state, self.state) {
                        ("held", _) => HoldState::Held,
                        // There is no way back.
                        (_, HoldState::Held) => return false,
                        _ => HoldState::Standby,
                    }
                } else if matches!(self.state, HoldState::Held | HoldState::Standby) {
                    HoldState::Unconfirmed
                } else {
                    self.knows_standby = reply.standby == Some(true);
                    self.state
                }
            }
            ("commit", DENIED) if self.commit.is_some() && !self.is_over() => Stopping,
            (RESERVE | STATUS | "commit" | STOP, "stopped" | "dropped") => Gone,
            (STATUS | "commit", "unknown")
                if self.commit.is_some() && !self.is_over() && self.state != Stopping =>
            {
                HoldState::Unconfirmed
            }
            (RESERVE | STATUS, RESERVED) => {
                let times = reply.reserve_until_ms.zip(reply.expires_at_ms);
                let Some((reserve_until_ms, expires_at_ms)) =
                    times.filter(|(_, ends)| *ends <= self.expires_at_ms)
                else {
                    return false;
                };
                match self.state {
                    // It came late: a stop or another answer overtook it.
                    Stopping | Gone | Denied => Stopping,
                    Expired => Expired,
                    _ if self.commit.is_some() && op == STATUS => HoldState::Unconfirmed,
                    _ if self.commit.is_some() => self.state,
                    _ => {
                        self.knows_standby = reply.standby == Some(true);
                        Reserved {
                            reserve_until_ms,
                            expires_at_ms,
                        }
                    }
                }
            }
            (RESERVE, "full" | DENIED) => match self.state {
                Reserving | Full if state == DENIED => Denied,
                Reserving | Full => Full,
                now => now,
            },
            (STATUS, "unknown") => match self.state {
                Reserved { .. } => Gone,
                now => now,
            },
            (STOP, "unknown") => Gone,
            _ => return false,
        };
        self.state = next;
        self.confirmed_ms = Some(now_ms);
        true
    }
}

/// The caller guarantees these bytes cannot change, including across restarts.
/// Reopen the same immutable version on retry. Metadata checks alone cannot prove immutability.
pub struct Snapshot<'a> {
    pub version: &'a str,
    pub item: &'a Item,
    pub file: &'a mut File,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Source {
    version: String,
    item: Item,
    size: u64,
    modified: Option<std::time::SystemTime>,
    identity: Option<(u64, u64)>,
}

impl Snapshot<'_> {
    fn describe(&self) -> Result<Source> {
        self.item.encode().map_err(StateError::new)?;
        let meta = self.file.metadata().map_err(StateError::new)?;
        if self.version.is_empty() || !meta.is_file() {
            return Err(StateError::new(Invalid));
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(windows)]
        let identity = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the handle stays open and info is writable for the call.
            if unsafe { GetFileInformationByHandle(self.file.as_raw_handle(), &mut info) } == 0 {
                return Err(StateError::new(std::io::Error::last_os_error()));
            }
            Some((
                u64::from(info.dwVolumeSerialNumber),
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            ))
        };
        #[cfg(not(any(unix, windows)))]
        let identity = None;
        Ok(Source {
            version: self.version.into(),
            item: self.item.clone(),
            size: meta.len(),
            modified: meta.modified().ok(),
            identity,
        })
    }
}

// Keep secret state out of the placement returned to an app.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sent {
    #[serde(flatten)]
    placement: HoldPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<Sealing>,
}

impl Sent {
    fn is_copy_of(&self, recipient: &str, delivery_id: &str, item_id: &str) -> bool {
        let item = self.file.as_ref().map(|file| &file.source.item);
        self.placement.recipient == recipient
            && item.is_some_and(|i| i.delivery_id == delivery_id && i.item_id == item_id)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sealing {
    source: Source,
    context: Option<[u8; 32]>,
    secret: Option<[u8; 32]>,
    evidence: Option<Evidence>,
    #[serde(default)]
    confirmed: bool,
}

struct SealGuard<'a>(&'a State, &'a str);

impl Drop for SealGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.sealing).remove(self.1);
    }
}

/// For the sender.
impl State {
    fn claim_sealing<'a>(&'a self, id: &'a str) -> Result<SealGuard<'a>> {
        if !lock(&self.sealing).insert(id.to_owned()) {
            return Err(StateError::new(Invalid));
        }
        Ok(SealGuard(self, id))
    }

    /// Writes down that this peer, `me`, wants `holder` to keep a sealed file of
    /// `sealed_bytes` for `recipient` until `expires_at_ms`. Then
    /// [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) asks for
    /// it. `None`: no permission of the recipient fits, so nobody is asked.
    pub fn place_hold(
        &self,
        me: &str,
        holder: &str,
        recipient: &str,
        sealed_bytes: u64,
        expires_at_ms: u64,
    ) -> Result<Option<HoldPlacement>> {
        self.place(me, holder, recipient, sealed_bytes, expires_at_ms, None)
    }

    /// Only ask for space for this file if a permission has a usable recipient key.
    pub fn place_hold_file(
        &self,
        me: &str,
        holder: &str,
        recipient: &str,
        snapshot: &Snapshot<'_>,
        expires_at_ms: u64,
    ) -> Result<Option<HoldPlacement>> {
        let source = snapshot.describe()?;
        self.place(
            me,
            holder,
            recipient,
            sealed_bytes(source.size).map_err(StateError::new)?,
            expires_at_ms,
            Some(source),
        )
    }

    fn place(
        &self,
        me: &str,
        holder: &str,
        recipient: &str,
        sealed_bytes: u64,
        expires_at_ms: u64,
        source: Option<Source>,
    ) -> Result<Option<HoldPlacement>> {
        let now = now_ms();
        if !(1..=MAX_INT).contains(&sealed_bytes) || !(now + 1..=MAX_INT).contains(&expires_at_ms) {
            return Err(StateError::new(Invalid));
        }
        let _peers = self.alone()?;
        let placement = Placement {
            sender: me,
            holder,
            sealed_bytes,
            now_ms: now,
        };
        let all = self.hold_permissions(recipient)?.into_iter();
        let fits = all.filter(|(_, permission)| {
            permission.allows(&placement) && (source.is_none() || permission.can_seal())
        });
        let Some((permission, _)) = fits.max_by_key(|(_, p)| p.expires_at_ms) else {
            return Ok(None);
        };
        let new = HoldPlacement {
            hold_id: crate::token::new_id(),
            holder: holder.into(),
            recipient: recipient.into(),
            sealed_bytes,
            expires_at_ms,
            state: HoldState::Reserving,
            confirmed_ms: None,
            result: None,
            upload_id: crate::token::new_id(),
            commit: None,
            knows_standby: false,
            uploaded: false,
            permission,
        };
        let mut sent = self.holds_sent(now)?;
        sent.push(Sent {
            placement: new.clone(),
            file: source.map(|source| Sealing {
                source,
                context: None,
                secret: None,
                evidence: None,
                confirmed: false,
            }),
        });
        self.put(SENT, &sent)?;
        Ok(Some(new))
    }

    fn holds_sent(&self, now_ms: u64) -> Result<Vec<Sent>> {
        let mut sent: Vec<Sent> = self.get(SENT)?.unwrap_or_default();
        let count = sent.len();
        let pending = |entry: &Sent| {
            !entry.placement.is_over()
                && (entry.placement.commit.is_some()
                    || entry.file.as_ref().is_some_and(|f| f.confirmed))
        };
        sent.retain(|old| {
            pending(old) || now_ms < old.placement.expires_at_ms.saturating_add(REMEMBERED_MS)
        });
        let mut changed = sent.len() != count;
        for entry in &mut sent {
            if pending(entry) {
                continue;
            }
            let p = &mut entry.placement;
            let deadline = match p.state {
                HoldState::Reserved { expires_at_ms, .. } => expires_at_ms,
                _ => p.expires_at_ms,
            };
            if !p.is_over() && deadline <= now_ms {
                p.state = HoldState::Expired;
                if let Some(file) = &mut entry.file {
                    file.secret = None;
                }
                changed = true;
            }
        }
        if changed {
            self.put(SENT, &sent)?;
        }
        Ok(sent)
    }

    /// Call before using a restored store. Retry on error before resuming any holding.
    /// Restored permissions need fresh consent. Unfinished copies need a stop, never a retry.
    pub fn invalidate_restored_holds(&self) -> Result<()> {
        let _peers = self.alone()?;
        self.invalidate_restored_permissions()?;
        let mut sent = self.holds_sent(now_ms())?;
        for entry in &mut sent {
            if !entry.placement.is_over() && !entry.file.as_ref().is_some_and(|f| f.confirmed) {
                entry.placement.state = HoldState::Stopping;
                entry.file = None;
            }
        }
        self.put(SENT, &sent)
    }

    /// Forget only the local record. This cannot recall a copy at a holder.
    pub fn forget_hold(&self, id: &str) -> Result<bool> {
        let _peers = self.alone()?;
        let mut sent = self.holds_sent(now_ms())?;
        let Some(at) = sent.iter().position(|s| s.placement.hold_id == id) else {
            return Ok(false);
        };
        sent.remove(at);
        self.put(SENT, &sent)?;
        Ok(true)
    }

    /// Unresolved commits stay until a final answer or an explicit forget.
    pub fn hold_placements(&self) -> Result<Vec<HoldPlacement>> {
        self.placements_that(|_| true)
    }

    /// The copies of one file, oldest first: each placement of
    /// [`place_hold_file`](Self::place_hold_file) for this recipient with this
    /// [`Item`]. [`HoldState::Held`] and [`HoldState::Standby`] are the ones that a
    /// holder keeps, so an app can say "kept by 2 of 3". Count different
    /// [`holder`](HoldPlacement::holder) values: two copies at one holder are no
    /// second safety. One that ended stays in the list for a while.
    pub fn hold_copies(
        &self,
        recipient: &str,
        delivery_id: &str,
        item_id: &str,
    ) -> Result<Vec<HoldPlacement>> {
        self.placements_that(|sent| sent.is_copy_of(recipient, delivery_id, item_id))
    }

    /// Wants every copy of one file stopped, in one step that is on disk when it
    /// returns: after a direct delivery, after the recipient's `Saved` or
    /// `Declined` for one of them, or because the person says so. Then
    /// [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) tells each
    /// holder. Returns how many still have to hear it. A holder that is gone for
    /// good can keep counting: after the deadline, use
    /// [`forget_hold`](Self::forget_hold) for its copy.
    pub fn stop_hold_copies(
        &self,
        recipient: &str,
        delivery_id: &str,
        item_id: &str,
    ) -> Result<usize> {
        let _peers = self.alone()?;
        let mut sent = self.holds_sent(now_ms())?;
        let mut stopping = 0;
        for entry in &mut sent {
            if entry.is_copy_of(recipient, delivery_id, item_id) && !entry.placement.is_over() {
                entry.placement.state = HoldState::Stopping;
                if let Some(file) = &mut entry.file {
                    file.secret = None;
                }
                stopping += 1;
            }
        }
        if stopping > 0 {
            self.put(SENT, &sent)?;
        }
        Ok(stopping)
    }

    fn placements_that(&self, wanted: impl Fn(&Sent) -> bool) -> Result<Vec<HoldPlacement>> {
        let _peers = self.alone()?;
        let now = now_ms();
        Ok(self
            .holds_sent(now)?
            .into_iter()
            .filter(wanted)
            .map(|mut s| {
                let p = &mut s.placement;
                if !p.is_over() && p.commit.as_ref().is_some_and(|(_, end)| now >= *end) {
                    p.state = HoldState::Unconfirmed
                }
                s.placement
            })
            .collect())
    }

    /// Write to a private staging sink. Discard its bytes on any error. With an index,
    /// seek to just that segment and return no proof. A full retry repeats the evidence.
    pub fn seal_hold_file(
        &self,
        id: &str,
        key: &SecretKey,
        snapshot: &mut Snapshot<'_>,
        out: &mut impl Write,
        at: Option<u64>,
    ) -> Result<Option<Evidence>> {
        self.seal_to(id, key, snapshot, out, at, |_| false)
    }

    fn seal_to<W: Write>(
        &self,
        id: &str,
        key: &SecretKey,
        snapshot: &mut Snapshot<'_>,
        out: &mut W,
        at: Option<u64>,
        disconnected: impl FnOnce(&W) -> bool,
    ) -> Result<Option<Evidence>> {
        // Exclude only a second writer for this placement across user I/O.
        let _writer = self.claim_sealing(id)?;
        self.edit_file(id, |place, file| {
            if file.confirmed
                || place.commit.is_some()
                || !matches!(place.state, HoldState::Reserved { .. })
            {
                return Err(StateError::new(Invalid));
            }
            Ok(())
        })?;
        let mut attempt = || {
            let (ctx, p, file) = self.begin_sealing(id, key, snapshot)?;
            let secret = file.secret.ok_or_else(|| StateError::new(Invalid))?;
            let seal = Sealer {
                ctx: &ctx,
                permission: &p,
                secret,
                item: &file.source.item,
                previous: file.evidence.as_ref(),
            };
            #[cfg(not(target_family = "wasm"))]
            let mut source = At(snapshot.file, 0);
            #[cfg(target_family = "wasm")]
            let mut source = &mut *snapshot.file;
            let evidence = seal
                .write(key, &mut source, out, at)
                .map_err(StateError::new)?;
            let (_, _, current) = self.begin_sealing(id, key, snapshot)?;
            if current != file {
                return Err(StateError::new(Invalid));
            }
            if let Some(proof) = &evidence {
                self.edit_file(id, |_, stored| {
                    if *stored != file {
                        return Err(StateError::new(Invalid));
                    }
                    stored.evidence = Some(proof.clone());
                    Ok(())
                })?;
            }
            Ok(evidence)
        };
        let result = attempt();
        if result.is_err() && !disconnected(out) {
            self.stop_hold(id)?;
        }
        result
    }

    fn edit_file<T>(
        &self,
        id: &str,
        change: impl FnOnce(&HoldPlacement, &mut Sealing) -> Result<T>,
    ) -> Result<T> {
        let _peers = self.alone()?;
        let now = now_ms();
        let mut sent = self.holds_sent(now)?;
        let entry = sent
            .iter_mut()
            .find(|p| p.placement.hold_id == id)
            .ok_or_else(|| StateError::new(Invalid))?;
        let file = entry
            .file
            .as_mut()
            .ok_or_else(|| StateError::new(Invalid))?;
        let old = file.clone();
        let result = change(&entry.placement, file)?;
        if *file != old {
            self.put(SENT, &sent)?;
        }
        Ok(result)
    }

    fn begin_sealing(
        &self,
        id: &str,
        key: &SecretKey,
        snapshot: &Snapshot<'_>,
    ) -> Result<(Context, Permission, Sealing)> {
        let source = snapshot.describe()?;
        self.edit_file(id, |place, file| {
            let now = now_ms();
            // Only H knows whether the reservation lapsed. S learns that from status.
            let HoldState::Reserved { expires_at_ms, .. } = place.state else {
                return Err(StateError::new(Invalid));
            };
            if source != file.source
                || now >= expires_at_ms
                || sealed_bytes(source.size).map_err(StateError::new)? != place.sealed_bytes
            {
                return Err(StateError::new(Invalid));
            }
            let sender = key.public().to_string();
            let live = Placement {
                sender: &sender,
                holder: &place.holder,
                sealed_bytes: place.sealed_bytes,
                now_ms: now,
            };
            let (_, p) = self
                .hold_permissions(&place.recipient)?
                .into_iter()
                .find(|(s, p)| *s == place.permission && p.allows(&live))
                .ok_or_else(|| StateError::new(Invalid))?;
            let ctx = Context {
                holder: place.holder.clone(),
                hold_id: id.into(),
                upload_id: place.upload_id.clone(),
                sealed_bytes: place.sealed_bytes,
                expires_at_ms,
                permission: place.permission.clone(),
            };
            let c = ctx.digest(&p).map_err(StateError::new)?;
            if file.context.is_none() && file.evidence.is_none() && file.secret.is_none() {
                file.context = Some(c);
                file.secret = Some(rand::random());
            }
            if file.context != Some(c) || file.secret.is_none() {
                return Err(StateError::new(Invalid));
            }
            Ok((ctx, p, file.clone()))
        })
    }

    /// The holder confirmed the transport of the whole sealed file.
    pub(crate) fn hold_uploaded(&self, id: &str) -> Result<()> {
        let _peers = self.alone()?;
        self.change_sent(id, now_ms(), |placement| placement.uploaded = true)?;
        Ok(())
    }

    /// `None`: not now. Never before the whole upload, which could not go on
    /// after a commit. Nor on standby at a holder that did not say that it knows
    /// that.
    pub(crate) fn hold_commit(
        &self,
        me: &str,
        id: &str,
        now: u64,
        standby: bool,
    ) -> Result<Option<HoldMessage>> {
        let _peers = self.alone()?;
        let mut sent = self.holds_sent(now)?;
        let Some(entry) = sent.iter_mut().find(|s| s.placement.hold_id == id) else {
            return Ok(None);
        };
        let p = &mut entry.placement;
        let waits = p.state == HoldState::Standby;
        let expires_at_ms = match (p.state, &p.commit) {
            (HoldState::Reserved { expires_at_ms, .. }, _) => expires_at_ms,
            (HoldState::Standby, Some((_, end))) => *end,
            _ => return Ok(None),
        };
        let whole = p.uploaded || p.commit.is_some();
        if !whole || (standby && !waits && !p.knows_standby) {
            return Ok(None);
        }
        if self.withdrawn(&p.recipient, &p.permission)? {
            return Ok(None);
        }
        let Some(file) = entry.file.as_ref().filter(|f| waits || !f.confirmed) else {
            return Ok(None);
        };
        let Some(e) = &file.evidence else {
            return Ok(None);
        };
        let v = e
            .verify(&p.recipient, &p.holder, id, me, &p.permission)
            .map_err(StateError::new)?;
        let t = data_encoding::HEXLOWER.encode(&v.t);
        let asked = HoldMessage {
            upload_id: Some(p.upload_id.clone()),
            sealed_blake3: Some(t.clone()),
            proof: Some(e.proof.clone()),
            envelope: Some(e.envelope.clone()),
            standby: Some(standby),
            ..HoldMessage::ask("commit", id, me)
        };
        if p.commit.is_none() {
            p.commit = Some((t, expires_at_ms));
            self.put(SENT, &sent)?;
        }
        Ok(Some(asked))
    }

    /// Only after H confirms held or standby. A lost answer is not confirmation.
    pub fn confirm_hold_sealed(&self, id: &str) -> Result<()> {
        let _writer = self.claim_sealing(id)?;
        self.edit_file(id, |place, file| {
            if file.evidence.is_none() || !matches!(place.state, HoldState::Reserved { .. }) {
                return Err(StateError::new(Invalid));
            }
            file.secret = None;
            file.confirmed = true;
            Ok(())
        })
    }

    /// Wants this placement stopped, on disk when it returns. Then
    /// [`Persistent::settle_hold`](crate::v2::Persistent::settle_hold) tells the
    /// holder. False if it is over already, or not here.
    pub fn stop_hold(&self, hold_id: &str) -> Result<bool> {
        let _peers = self.alone()?;
        let stop = |placement: &mut HoldPlacement| {
            let on = !placement.is_over();
            if on {
                placement.state = HoldState::Stopping;
            }
            on
        };
        Ok(self.change_sent(hold_id, now_ms(), stop)?.unwrap_or(false))
    }

    /// Changes one placement if `change` does, on disk before it returns. Hold
    /// `peers`.
    fn change_sent<T>(
        &self,
        hold_id: &str,
        now_ms: u64,
        change: impl FnOnce(&mut HoldPlacement) -> T,
    ) -> Result<Option<T>> {
        let mut sent = self.holds_sent(now_ms)?;
        let Some(at) = sent.iter().position(|p| p.placement.hold_id == hold_id) else {
            return Ok(None);
        };
        let old = sent[at].clone();
        let mut placement = old.placement.clone();
        let changed = change(&mut placement);
        if placement != old.placement {
            if let Some(file) = &mut sent[at].file {
                if file.context.is_some()
                    && matches!((old.placement.state,placement.state),
                    (HoldState::Reserved{expires_at_ms:a,..},HoldState::Reserved{expires_at_ms:b,..}) if a!=b)
                {
                    placement.state = HoldState::Stopping;
                }
                if matches!(placement.state, HoldState::Held | HoldState::Standby) {
                    file.confirmed = true;
                }
                if !matches!(
                    placement.state,
                    HoldState::Reserved { .. } | HoldState::Unconfirmed
                ) {
                    file.secret = None;
                }
            }
            sent[at].placement = placement;
            self.put(SENT, &sent)?;
        }
        Ok(Some(changed))
    }

    /// What `me` has to say to the holder of this placement, and who that is.
    /// `None`: there is no such placement.
    pub(crate) fn hold_due(
        &self,
        me: &str,
        hold_id: &str,
        now_ms: u64,
    ) -> Result<Option<(String, Option<HoldMessage>)>> {
        let _peers = self.alone()?;
        let sent = self.holds_sent(now_ms)?;
        let Some(entry) = sent.iter().find(|s| s.placement.hold_id == hold_id) else {
            return Ok(None);
        };
        let placement = &entry.placement;
        let proposed = Placement {
            sender: me,
            holder: &placement.holder,
            sealed_bytes: placement.sealed_bytes,
            now_ms,
        };
        let usable =
            if placement.commit.is_some() || entry.file.as_ref().is_some_and(|f| f.confirmed) {
                !self.withdrawn(&placement.recipient, &placement.permission)?
            } else {
                self.hold_permissions(&placement.recipient)?
                    .iter()
                    .any(|(s, p)| *s == placement.permission && p.allows(&proposed))
            };
        self.change_sent(hold_id, now_ms, |placement| {
            if !placement.is_over() && !usable {
                placement.state = HoldState::Stopping;
            }
            let due = match placement.state {
                HoldState::Reserving | HoldState::Full => Some(placement.reserve(me)),
                HoldState::Reserved { .. }
                | HoldState::Standby
                | HoldState::Held
                | HoldState::Unconfirmed => Some(HoldMessage::ask(STATUS, hold_id, me)),
                HoldState::Stopping => Some(HoldMessage::ask(STOP, hold_id, me)),
                HoldState::Denied
                | HoldState::Gone
                | HoldState::Expired
                | HoldState::Saved
                | HoldState::Declined
                | HoldState::Withdrawn => None,
            };
            (placement.holder.clone(), due)
        })
    }

    /// Takes the holder's reply. `None`: it counts as no reply.
    pub(crate) fn hold_heard(
        &self,
        asked: &HoldMessage,
        reply: &HoldMessage,
        now_ms: u64,
    ) -> Result<Option<HoldPlacement>> {
        let _peers = self.alone()?;
        let same = |m: &HoldMessage| (m.op.clone(), m.hold_id.clone(), m.sender.clone());
        let Some(hold_id) = asked
            .hold_id
            .as_ref()
            .filter(|_| same(asked) == same(reply))
        else {
            return Ok(None);
        };
        let heard = self.change_sent(hold_id, now_ms, |placement| {
            let heard = placement.hear(&asked.op, reply, now_ms);
            heard.then_some(())
        });
        if heard?.flatten().is_some() {
            Ok(self
                .holds_sent(now_ms)?
                .into_iter()
                .map(|p| p.placement)
                .find(|p| p.hold_id == *hold_id))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn hold_placement(&self, hold_id: &str) -> Result<Option<HoldPlacement>> {
        let mut all = self.hold_placements()?.into_iter();
        Ok(all.find(|placement| placement.hold_id == hold_id))
    }
}

/// A file that is read by offset: several uploads share one handle, and with it
/// one position.
#[cfg(not(target_family = "wasm"))]
struct At<'a>(&'a File, u64);

#[cfg(not(target_family = "wasm"))]
impl std::io::Read for At<'_> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let bytes = crate::parts::read_at(self.0, self.1, into.len())?;
        into[..bytes.len()].copy_from_slice(&bytes);
        self.1 += bytes.len() as u64;
        Ok(bytes.len())
    }
}

#[cfg(not(target_family = "wasm"))]
impl std::io::Seek for At<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let std::io::SeekFrom::Start(at) = to else {
            return Err(std::io::ErrorKind::Unsupported.into());
        };
        self.1 = at;
        Ok(at)
    }
}

struct Pipe {
    writer: tokio::io::DuplexStream,
    closed: bool,
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        use tokio::io::AsyncWriteExt;
        let result = tokio::runtime::Handle::current().block_on(self.writer.write(bytes));
        self.closed = result.is_err();
        result
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl HoldPlacement {
    pub(crate) fn outgoing(
        &self,
        state: &std::sync::Arc<State>,
        key: &SecretKey,
        snapshot: &Snapshot<'_>,
    ) -> Result<crate::Outgoing> {
        use std::sync::{Arc, Mutex};
        // Reopening after a prefix mismatch must wait for the old producer to exit.
        let file = snapshot.file.try_clone().map_err(StateError::new)?;
        let job = Arc::new((
            Arc::clone(state),
            self.hold_id.clone(),
            key.clone(),
            snapshot.version.to_owned(),
            snapshot.item.clone(),
            Mutex::new(file),
        ));
        let source = crate::Source::new(move || {
            let job = Arc::clone(&job);
            Box::pin(async move {
                let (writer, reader) = tokio::io::duplex(crate::send::CHUNK);
                tokio::task::spawn_blocking(move || {
                    let (state, id, key, version, item, file) = job.as_ref();
                    let mut pipe = Pipe {
                        writer,
                        closed: false,
                    };
                    let mut file = lock(file);
                    let mut snapshot = Snapshot {
                        version,
                        item,
                        file: &mut file,
                    };
                    // A paused upload may still seal the rest of its segment.
                    for _ in 0..200 {
                        if !lock(&state.sealing).contains(id) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    // EOF without evidence can never lead to commit.
                    let _ = state.seal_to(id, key, &mut snapshot, &mut pipe, None, |p| p.closed);
                });
                Ok(Box::pin(reader) as crate::SourceReader)
            })
        });
        Ok(crate::Outgoing {
            item: crate::wire::Item {
                id: "0".into(),
                path: Some("0".into()),
                kind: crate::wire::ItemKind::File,
                size: Some(self.sealed_bytes),
                mime: None,
                modified_ms: None,
                blake3: None,
                text: None,
                exec: false,
                link: None,
                text_intent: None,
            },
            source: Some(source),
        })
    }
}
