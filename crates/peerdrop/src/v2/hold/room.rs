//! The holder's side of asking for room (§11.11): its switches and totals, what
//! it reserved, and how it answers `reserve`, `status` and `stop`.
//!
//! The person or the app opens the room with [`State::open_hold_room`]. The
//! library asks [`Host::hold`](crate::Host::hold) about each new request, and
//! keeps the totals and the limits for strangers itself.

use n0_future::time::Instant;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
#[cfg(not(target_family = "wasm"))]
mod deliver;
mod upload;
pub(crate) use upload::Uploads;

use serde::{Deserialize, Serialize};

use super::give::{DENIED, HoldMessage, RESERVE, RESERVED, STATUS, STOP};
use super::{Holder, Permission, Placement, Statement};
use crate::control::Error;
use crate::state::{Result, State, lock};
use crate::v2::Trust;

/// How long a reservation lasts without an upload: 15 minutes.
pub const RESERVE_MS: u64 = 900_000;
/// How long a copy on standby is not presented after its last renewal.
const STANDBY: std::time::Duration = std::time::Duration::from_secs(60);
/// The latest deadline of a placement from its reservation: 30 days.
const MAX_DEADLINE_MS: u64 = 2_592_000_000;

/// The most open questions to the app about strangers.
const QUESTIONS: usize = 8;
/// The most requests of strangers from one address in an hour.
const REQUESTS: u32 = 60;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;
/// The most addresses whose requests are counted.
const ADDRESSES: usize = 1024;

/// The room and every placement. One record, so that counting and reserving
/// are one stored step.
const ROOM: &str = "hold-room";

/// How much this peer holds for others, over all senders together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldRoom {
    pub max_bytes: u64,
    pub max_placements: usize,
    /// Also takes senders that the person does not know, whose files together
    /// have at most this many bytes of `max_bytes`. Keep it below `max_bytes` to
    /// leave room for the senders that the person knows. Ask for this with a
    /// switch of its own, that is off: one person can fill all of it.
    pub strangers_max_bytes: Option<u64>,
    /// How those senders share it.
    #[serde(default)]
    pub strangers: StrangerLimits,
}

/// What senders that the person does not know may keep here, besides
/// [`HoldRoom::strangers_max_bytes`]. All bytes are those of sealed files, which
/// are a little larger than the originals. `None` is no limit of its own.
///
/// An address is an IPv4 address, or the first 64 bits of an IPv6 one. All
/// senders over a relay, or without a known address, share the `unknown` limits.
///
/// Addresses are in memory only, and so are the bytes of a day: **both start
/// again with the process**, and each process on one store has its own. The
/// limits in all and for one sender hold over a restart.
///
/// The numbers of the trial in
/// [#637](https://github.com/Today20092/peerdrop/issues/637), for a computer that
/// holds only for others. The app itself refuses larger files and longer times:
///
/// ```
/// use peerdrop::v2::hold::{HoldAnswer, HoldRequest, HoldRoom, StrangerLimits, seal};
///
/// const MB: u64 = 1_000_000;
/// const HOURS_48: u64 = 48 * 3_600_000;
///
/// let mut strangers = StrangerLimits::default();
/// strangers.placements = 200;
/// strangers.sender_placements = 20;
/// // 51 and not 50, so that two sealed files of 25 MB fit.
/// strangers.sender_bytes = Some(51 * MB);
/// strangers.address_placements = 20;
/// strangers.address_bytes = Some(51 * MB);
/// strangers.address_bytes_per_day = Some(102 * MB);
/// strangers.unknown_placements = 40;
/// strangers.unknown_bytes = Some(200 * MB);
/// strangers.unknown_bytes_per_day = Some(400 * MB);
/// strangers.spread_when_half_full = true;
/// let room = HoldRoom {
///     max_bytes: 1000 * MB,
///     // Strangers get at most half of these.
///     max_placements: 400,
///     strangers_max_bytes: Some(1000 * MB),
///     strangers,
/// };
///
/// // What `Host::hold` answers, with the time now.
/// fn hold(request: &HoldRequest, now_ms: u64) -> HoldAnswer {
///     match seal::sealed_bytes(25 * MB) {
///         Ok(most) if request.sealed_bytes <= most => HoldAnswer::Allow {
///             expires_at_ms: Some(now_ms + HOURS_48),
///         },
///         _ => HoldAnswer::Denied,
///     }
/// }
/// # let _ = (room, hold);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct StrangerLimits {
    /// Placements of all of them together. Never more than half of
    /// [`HoldRoom::max_placements`]. 8 by default.
    pub placements: usize,
    /// Placements of one sender. 1 by default.
    pub sender_placements: usize,
    pub sender_bytes: Option<u64>,
    /// Placements from one address. 2 by default.
    pub address_placements: usize,
    pub address_bytes: Option<u64>,
    /// Bytes that one address may reserve in the 24 hours that start with the
    /// first. A stop or an unused reservation gives none back.
    pub address_bytes_per_day: Option<u64>,
    /// Placements of all without a known address together. 2 by default.
    pub unknown_placements: usize,
    pub unknown_bytes: Option<u64>,
    pub unknown_bytes_per_day: Option<u64>,
    /// While strangers have more than half of their bytes or placements, a
    /// sender that has a placement gets no other one, and the limits for an
    /// address hold for its whole network: IPv4 `/24`, IPv6 `/48`. Off by default.
    pub spread_when_half_full: bool,
}

impl Default for StrangerLimits {
    fn default() -> Self {
        Self {
            placements: 8,
            sender_placements: 1,
            sender_bytes: None,
            address_placements: 2,
            address_bytes: None,
            address_bytes_per_day: None,
            unknown_placements: 2,
            unknown_bytes: None,
            unknown_bytes_per_day: None,
            spread_when_half_full: false,
        }
    }
}

/// What some placements take.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoldUsage {
    pub placements: usize,
    /// Complete copies included in the total, also while deletion is pending.
    pub held: usize,
    pub bytes: u64,
}

/// A sender asks whether this peer will hold a sealed file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HoldRequest {
    /// The sender, as the connection proved it.
    pub sender: String,
    /// Whether the person knows the sender.
    pub known: bool,
    /// Who the file is for. It signed a permission for this sender.
    pub recipient: String,
    /// The recipient lets the sender pick any holder, and did not name this one.
    pub any_holder: bool,
    pub sealed_bytes: u64,
    /// Until when the sender wants the file held, in Unix milliseconds.
    pub expires_at_ms: u64,
    /// What this peer holds for everybody, and for this sender. Another request
    /// may take room meanwhile, so the library counts again after the answer.
    pub all: HoldUsage,
    pub of_sender: HoldUsage,
}

/// The app's answer to a [`HoldRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HoldAnswer {
    /// Until the deadline that the sender asked for, or an earlier one.
    Allow { expires_at_ms: Option<u64> },
    /// Not now, whatever the reason.
    Full,
    /// Not this request. Asking again does not help.
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Placed {
    hold_id: String,
    sender: String,
    recipient: String,
    upload_id: String,
    sealed_bytes: u64,
    asked_expires_at_ms: u64,
    permission: Statement,
    expires_at_ms: u64,
    reserve_until_ms: u64,
    #[serde(default)]
    made_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upload: Option<Upload>,
    /// The sender stopped it while the recipient was picking it up. It ends with
    /// that attempt, or with this process.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stopping: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Upload {
    file: [u8; 16],
    received: u64,
    #[serde(default)]
    synced_bytes: u64,
    prefix: u64,
    highest: u64,
    idle_ms: u64,
    digest: Option<String>,
    committed: Option<super::seal::Evidence>,
    /// The sender tries the recipient itself, so this complete copy waits.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    standby: bool,
}

impl Upload {
    #[cfg(not(target_family = "wasm"))]
    fn progress(&mut self, offset: u64) {
        self.prefix = offset;
        if offset > self.highest {
            self.highest = offset;
            self.idle_ms = 0;
        }
    }

    /// Changes with new bytes and with counted idle time, in any process.
    fn seen(&self) -> (u64, u64) {
        (self.idle_ms, self.synced_bytes)
    }
}

impl Placed {
    /// A reservation that would last longer than one can was made before the
    /// clock was set back.
    fn lasts(&self, now_ms: u64) -> bool {
        if let Some(u) = &self.upload {
            return now_ms < self.expires_at_ms
                && (u.committed.is_some()
                    || (u.idle_ms < RESERVE_MS
                        && (u.received < 3 * self.sealed_bytes || u.digest.is_some())));
        }
        now_ms < self.reserve_until_ms && self.reserve_until_ms <= now_ms.saturating_add(RESERVE_MS)
    }

    fn uncertain(&self, signed_ms: u64, now_ms: u64) -> bool {
        now_ms == 0 || self.made_ms.max(signed_ms) > now_ms.saturating_add(super::MAX_AHEAD_MS)
    }

    fn unwritten(&self) -> u64 {
        self.sealed_bytes
            .saturating_sub(self.upload.as_ref().map_or(0, |u| u.prefix))
    }

    fn is(&self, sender: &str, hold_id: &str) -> bool {
        self.sender == sender && self.hold_id == hold_id
    }

    fn reply(&self, op: &str) -> HoldMessage {
        let state = match &self.upload {
            None => RESERVED,
            Some(u) if u.standby => "standby",
            Some(u) if u.committed.is_some() => "held",
            Some(_) => "partial",
        };
        HoldMessage {
            // Says that this holder can keep a copy on standby.
            standby: matches!(state, RESERVED | "partial").then_some(true),
            reserve_until_ms: self.upload.is_none().then_some(self.reserve_until_ms),
            expires_at_ms: Some(self.expires_at_ms),
            upload_id: self.upload.as_ref().map(|_| self.upload_id.clone()),
            sealed_blake3: self
                .upload
                .as_ref()
                .filter(|u| u.committed.is_some())
                .and_then(|u| u.digest.clone()),
            ..HoldMessage::about(op, &self.hold_id, &self.sender, state)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Shelf {
    room: Option<HoldRoom>,
    placed: Vec<Placed>,
    #[serde(default)]
    ended: Vec<Ended>,
    #[serde(default)]
    removing: Vec<Placed>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ended {
    sender: String,
    hold_id: String,
    expires_at_ms: u64,
    stopped: bool,
    /// What the recipient signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Statement>,
}

impl Ended {
    /// A result outlives the deadline by 30 days: the sender may be away.
    fn lasts(&self, now_ms: u64) -> bool {
        let more = self.result.as_ref().map_or(0, |_| MAX_DEADLINE_MS);
        now_ms < self.expires_at_ms.saturating_add(more)
    }
}

impl Shelf {
    fn charged(&self) -> impl Iterator<Item = &Placed> {
        self.placed.iter().chain(&self.removing)
    }

    fn pending(&self, sender: &str, id: &str) -> bool {
        let stopping = self.placed.iter().filter(|p| p.stopping);
        self.removing
            .iter()
            .chain(stopping)
            .any(|p| p.is(sender, id))
    }

    /// The reply about one that is over.
    fn terminal(&self, op: &str, from: &str, id: &str) -> Option<HoldMessage> {
        let mut ended = self.ended.iter();
        let ended = ended.rfind(|e| e.sender == from && e.hold_id == id)?;
        let state = if ended.stopped { STOPPED } else { "dropped" };
        Some(match &ended.result {
            Some(result) => HoldMessage::ended(op, id, from, result.clone()),
            None => HoldMessage::about(op, id, from, state),
        })
    }

    fn remove(&mut self, at: usize, stopped: bool) {
        let p = self.placed.remove(at);
        if let Some(u) = &p.upload {
            if u.committed.is_some() {
                self.ended.push(Ended {
                    sender: p.sender.clone(),
                    hold_id: p.hold_id.clone(),
                    expires_at_ms: p.expires_at_ms,
                    stopped,
                    result: None,
                });
            }
            self.removing.push(p);
        }
    }

    fn retain(&mut self, keep: impl Fn(&Placed) -> bool) {
        for at in (0..self.placed.len()).rev() {
            if !keep(&self.placed[at]) {
                self.remove(at, false);
            }
        }
    }
}

fn usage<'a>(placed: impl Iterator<Item = &'a Placed>) -> HoldUsage {
    placed.fold(HoldUsage::default(), |all, one| HoldUsage {
        placements: all.placements + 1,
        held: all.held + usize::from(one.upload.as_ref().is_some_and(|u| u.committed.is_some())),
        bytes: all.bytes.saturating_add(one.sealed_bytes),
    })
}

/// What is known of strangers until this process ends. `None` stands for every
/// relayed or unknown address.
#[derive(Default)]
pub(crate) struct Strangers {
    /// Where each placement came from, by sender and `hold_id`.
    placed: HashMap<(String, String), Option<IpAddr>>,
    /// When the hour of each kind of request from each address started, and how
    /// many came since.
    asked: HashMap<(&'static str, Option<IpAddr>), (u64, u32)>,
    /// When the day of each address started, and the bytes reserved since.
    day: HashMap<Option<IpAddr>, (u64, u64)>,
    /// The senders about which the app is asked now.
    asking: HashSet<String>,
}

impl Strangers {
    /// Counts a request `op` from `address`. Whether it may go on.
    pub(super) fn count(&mut self, op: &'static str, address: Option<IpAddr>, now_ms: u64) -> bool {
        let address = (op, address);
        let over = |start: u64| start > now_ms || now_ms - start >= HOUR_MS;
        if !self.asked.contains_key(&address) && self.asked.len() >= ADDRESSES {
            let oldest = self.asked.iter().min_by_key(|(_, (start, _))| *start);
            if let Some(oldest) = oldest.map(|(address, _)| *address) {
                self.asked.remove(&oldest);
            }
        }
        let (start, requests) = self.asked.entry(address).or_insert((now_ms, 0));
        if over(*start) {
            (*start, *requests) = (now_ms, 0);
        }
        *requests = requests.saturating_add(1);
        *requests <= REQUESTS
    }

    /// Counts `bytes` that `address` reserved.
    fn charge(&mut self, address: Option<IpAddr>, bytes: u64, now_ms: u64) {
        if !self.day.contains_key(&address) && self.day.len() >= ADDRESSES {
            // One address must not clear what all unknown ones used.
            let least = self.day.iter().filter(|(address, _)| address.is_some());
            let least = least.min_by_key(|(_, (start, used))| (is_today(*start, now_ms), *used));
            if let Some(least) = least.map(|(address, _)| *address) {
                self.day.remove(&least);
            }
        }
        let (start, used) = self.day.entry(address).or_insert((now_ms, 0));
        if !is_today(*start, now_ms) {
            (*start, *used) = (now_ms, 0);
        }
        *used = used.saturating_add(bytes);
    }
}

/// Whether a day that began at `start` goes on. Not if the clock was set back.
fn is_today(start: u64, now_ms: u64) -> bool {
    start <= now_ms && now_ms - start < DAY_MS
}

/// The network of an address: IPv4 `/24`, IPv6 `/48`.
fn network(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(ip) => Ipv4Addr::from_bits(ip.to_bits() >> 8 << 8).into(),
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 80 << 80).into(),
    }
}

/// The request of a `reserve`, with every field that it needs.
#[derive(Clone, Copy)]
struct Asked<'a> {
    hold_id: &'a str,
    sender: &'a str,
    recipient: &'a str,
    upload_id: &'a str,
    sealed_bytes: u64,
    expires_at_ms: u64,
    permission: &'a Statement,
}

impl<'a> Asked<'a> {
    fn of(message: &'a HoldMessage) -> Option<Self> {
        Some(Self {
            hold_id: message.hold_id.as_deref()?,
            sender: message.sender.as_deref()?,
            recipient: message.recipient.as_deref()?,
            upload_id: message.upload_id.as_deref()?,
            sealed_bytes: message.sealed_bytes?,
            expires_at_ms: message.expires_at_ms?,
            permission: message.permission.as_ref()?,
        })
    }

    fn say(&self, state: &str) -> HoldMessage {
        HoldMessage::about(RESERVE, self.hold_id, self.sender, state)
    }

    fn is_that_of(&self, placed: &Placed) -> bool {
        placed.recipient == self.recipient
            && placed.upload_id == self.upload_id
            && placed.sealed_bytes == self.sealed_bytes
            && placed.asked_expires_at_ms == self.expires_at_ms
            && placed.permission == *self.permission
    }

    /// The permission, if it covers this placement at `holder` now.
    fn permitted(&self, holder: &str, now_ms: u64) -> Option<Permission> {
        let permission = Permission::read(self.permission, self.recipient).ok()?;
        let placement = Placement {
            sender: self.sender,
            holder,
            sealed_bytes: self.sealed_bytes,
            now_ms,
        };
        (self.expires_at_ms > now_ms && permission.allows(&placement)).then_some(permission)
    }
}

const FULL: &str = "full";
const STOPPED: &str = "stopped";
const UNKNOWN: &str = "unknown";

/// What a holder does with a request.
pub(crate) enum Step<'a> {
    Say(Box<HoldMessage>),
    /// Ask the app, and then [`State::hold_decided`]. A stranger has its place
    /// among the questions as long as the second part lives.
    Ask(HoldRequest, Option<Question<'a>>),
}

pub(crate) struct Question<'a>(&'a State, String);

impl Drop for Question<'_> {
    fn drop(&mut self) {
        lock(&self.0.strangers).asking.remove(&self.1);
    }
}

/// For the holder.
impl State {
    /// Lets this peer hold up to `room`. Turning it off drops reservations,
    /// uploads and held copies. Turning off strangers drops theirs. Failed
    /// deletions remain charged until cleanup. A smaller room keeps existing files.
    pub fn open_hold_room(&self, room: Option<HoldRoom>) -> Result<()> {
        let _peers = self.alone()?;
        let mut shelf = match self.shelf() {
            Ok(shelf) => shelf,
            Err(_) if room.is_none() => {
                self.storage().remove(ROOM)?;
                self.remove_orphans(&Shelf::default())?;
                lock(&self.strangers).placed.clear();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if room.is_none() {
            shelf.retain(|_| false);
        }
        shelf.room = room;
        if room.is_some_and(|room| room.strangers_max_bytes.is_none()) {
            let known = self.known_senders(&shelf)?;
            shelf.retain(|placed| known.contains(&placed.sender));
        }
        self.save_shelf(&mut shelf)
    }

    /// The free bytes now on the disk where this peer would hold files, for
    /// [`Host::hold_free`](crate::Host::hold_free). `None` if its storage has no
    /// folder for them, or if the system does not say.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn hold_free(&self) -> Option<u64> {
        let folder = self.storage().hold_directory()?;
        // Before the first upload it is not there, and nothing can be measured.
        crate::owner_only::create_dir(&folder).ok()?;
        crate::folder::free_space(&folder)
    }

    /// Drop a reservation, upload or held copy. Returns false if absent.
    /// A file still awaiting deletion stays charged and cannot be served.
    pub fn drop_hold(&self, sender: &str, id: &str) -> Result<bool> {
        let _peers = self.alone()?;
        let mut shelf = self.shelf()?;
        let Some(at) = shelf.placed.iter().position(|p| p.is(sender, id)) else {
            return Ok(false);
        };
        shelf.remove(at, false);
        self.save_shelf(&mut shelf)?;
        Ok(true)
    }

    /// The room that is open.
    pub fn hold_room(&self) -> Result<Option<HoldRoom>> {
        let _peers = self.alone()?;
        Ok(self.shelf()?.room)
    }

    /// What this peer holds or reserves now, for everybody.
    pub fn hold_usage(&self) -> Result<HoldUsage> {
        let _peers = self.alone()?;
        Ok(usage(self.live_shelf(crate::now_ms())?.charged()))
    }

    fn shelf(&self) -> Result<Shelf> {
        Ok(self.get(ROOM)?.unwrap_or_default())
    }

    /// Hold `peers`. An ended reservation must stay gone if the clock moves again.
    fn live_shelf(&self, now_ms: u64) -> Result<Shelf> {
        let mut shelf = self.shelf()?;
        let before = (shelf.placed.len(), shelf.ended.len());
        self.check_files(&mut shelf)?;
        let now = Instant::now();
        let ticked = self.count_idle(&mut shelf, now) | self.end_standby(&mut shelf, now);
        // The attempt that a stop waited for is over.
        let sending = |p: &Placed| {
            let file = p.upload.as_ref().map(|u| u.file);
            file.is_some_and(|file| lock(&self.uploads).sending.contains_key(&file))
        };
        for at in (0..shelf.placed.len()).rev() {
            if shelf.placed[at].stopping && !sending(&shelf.placed[at]) {
                shelf.remove(at, true);
            }
        }
        shelf.retain(|p| {
            p.lasts(now_ms)
                || (now_ms < p.expires_at_ms
                    && p.upload.as_ref().is_some_and(|u| {
                        // Only a free lock proves the last window is no longer in use.
                        u.idle_ms < RESERVE_MS && self.writes(u.file).unwrap_or(true)
                    }))
        });
        shelf.ended.retain(|e| e.lasts(now_ms));
        if ticked || !shelf.removing.is_empty() || (shelf.placed.len(), shelf.ended.len()) != before
        {
            self.save_shelf(&mut shelf)?;
        }
        Ok(shelf)
    }

    /// Trim ended records after trust changed. Hold `peers`.
    pub(crate) fn trim_ended(&self) -> Result<()> {
        let mut shelf = self.shelf()?;
        self.save_shelf(&mut shelf)
    }

    fn save_shelf(&self, shelf: &mut Shelf) -> Result<()> {
        if let Some(room) = shelf.room
            && shelf.ended.len() > room.max_placements
        {
            let mut counts = HashMap::new();
            let mut known = HashMap::new();
            for e in &shelf.ended {
                if !known.contains_key(&e.sender) {
                    known.insert(e.sender.clone(), self.paired(&e.sender)?.is_some());
                }
            }
            shelf.ended.reverse();
            shelf.ended.retain(|e| {
                let key = known[&e.sender].then(|| e.sender.clone());
                let count = counts.entry(key).or_insert(0);
                *count += 1;
                *count <= room.max_placements
            });
            shelf.ended.reverse();
        }
        self.put(ROOM, shelf)?;
        self.finish_removal(shelf)?;
        self.retire_rates(shelf);
        lock(&self.strangers)
            .placed
            .retain(|(sender, id), _| shelf.charged().any(|p| p.is(sender, id)));
        Ok(())
    }

    fn known_senders(&self, shelf: &Shelf) -> Result<HashSet<String>> {
        let mut known = HashSet::new();
        for placed in shelf.charged() {
            if self.paired(&placed.sender)?.is_some() {
                known.insert(placed.sender.clone());
            }
        }
        Ok(known)
    }

    /// Frees what `sender` has here. Hold `peers`.
    pub(super) fn free_holding(&self, sender: &str) -> Result<()> {
        let mut shelf = self.shelf()?;
        let before = shelf.placed.len();
        shelf.retain(|placed| placed.sender != sender);
        match shelf.placed.len() == before {
            true => Ok(()),
            false => self.save_shelf(&mut shelf),
        }
    }

    /// Checks 1 and 2 of §11.11: the state to say at once, or whether the
    /// person knows the sender.
    fn hold_admits(
        &self,
        asked: &Asked<'_>,
        from: &str,
        shelf: &Shelf,
    ) -> Result<std::result::Result<bool, HoldMessage>> {
        let denied = Err(asked.say(DENIED));
        if asked.sender == from && shelf.pending(from, asked.hold_id) {
            return Ok(Err(asked.say(FULL)));
        }
        if asked.sender == from
            && let Some(over) = shelf.terminal(RESERVE, from, asked.hold_id)
        {
            return Ok(Err(over));
        }
        let Some(room) = shelf.room.filter(|_| asked.sender == from) else {
            return Ok(denied);
        };
        let known = match self.peer(from)?.map(|peer| peer.trust) {
            Some(Trust::Paired) => true,
            Some(Trust::Revoked) => return Ok(denied),
            None => false,
        };
        if !known && room.strangers_max_bytes.is_none() {
            return Ok(denied);
        }
        let here = shelf.placed.iter().find(|p| p.is(from, asked.hold_id));
        Ok(match here {
            Some(placed) if asked.is_that_of(placed) => Err(placed.reply(RESERVE)),
            Some(_) => denied,
            None => Ok(known),
        })
    }

    /// Whether one more placement of the stranger `asked.sender` fits.
    fn stranger_fits(
        &self,
        asked: &Asked<'_>,
        address: Option<IpAddr>,
        shelf: &Shelf,
        now_ms: u64,
    ) -> Result<bool> {
        let Some((room, most)) = shelf
            .room
            .and_then(|room| Some((room, room.strangers_max_bytes?)))
        else {
            return Ok(false);
        };
        let limits = room.strangers;
        let known = self.known_senders(shelf)?;
        let theirs = |p: &&Placed| !known.contains(&p.sender);
        let theirs: Vec<_> = shelf.charged().filter(theirs).collect();
        let fits = |used: u64, most: Option<u64>| {
            most.is_none_or(|most| used.saturating_add(asked.sealed_bytes) <= most)
        };

        let all = usage(theirs.iter().copied());
        let places = limits.placements.min(room.max_placements / 2);
        let spread =
            limits.spread_when_half_full && (all.bytes > most / 2 || all.placements > places / 2);

        let of_sender = usage(theirs.iter().copied().filter(|p| p.sender == asked.sender));
        let sender_places = match spread {
            true => limits.sender_placements.min(1),
            false => limits.sender_placements,
        };

        let place = |from: Option<IpAddr>| if spread { from.map(network) } else { from };
        let here = place(address);
        let seen = lock(&self.strangers);
        // One from before this process started counts for no address.
        let of_address = usage(theirs.iter().copied().filter(|p| {
            let key = (p.sender.clone(), p.hold_id.clone());
            seen.placed
                .get(&key)
                .is_some_and(|from| place(*from) == here)
        }));
        let today = seen.day.iter();
        let today =
            today.filter(|(from, (start, _))| place(**from) == here && is_today(*start, now_ms));
        let today = today.fold(0, |sum: u64, (_, (_, used))| sum.saturating_add(*used));
        let (address_places, address_bytes, a_day) = match address {
            Some(_) => (
                limits.address_placements,
                limits.address_bytes,
                limits.address_bytes_per_day,
            ),
            None => (
                limits.unknown_placements,
                limits.unknown_bytes,
                limits.unknown_bytes_per_day,
            ),
        };

        Ok(all.placements < places
            && fits(all.bytes, Some(most))
            && of_sender.placements < sender_places
            && fits(of_sender.bytes, limits.sender_bytes)
            && of_address.placements < address_places
            && fits(of_address.bytes, address_bytes)
            && fits(today, a_day))
    }

    /// The first part of the answer of `me` to `from`, which connected from
    /// `address`: all of it, or a question to the app. An error of
    /// [`Error::Unexpected`]: malformed. `clock` is read under the lock: with an
    /// earlier time, a reservation that was made meanwhile would look as if the
    /// clock had been set back.
    pub(crate) fn hold_asked(
        &self,
        message: &HoldMessage,
        me: &str,
        from: &str,
        address: Option<IpAddr>,
        clock: impl Fn() -> u64,
    ) -> std::result::Result<Step<'_>, Error> {
        if message.op == "commit" {
            return self
                .commit_upload(message, me, from, clock)
                .map(Box::new)
                .map(Step::Say);
        }
        let _peers = self.alone()?;
        let now_ms = clock();
        if message.op != RESERVE {
            return Ok(Step::Say(Box::new(
                self.hold_looked(message, from, now_ms)?,
            )));
        }
        let asked = Asked::of(message).ok_or(Error::Unexpected)?;
        let shelf = self.live_shelf(now_ms)?;
        let known = match self.hold_admits(&asked, from, &shelf)? {
            Ok(known) => known,
            Err(reply) => return Ok(Step::Say(Box::new(reply))),
        };
        let mut question = None;
        if !known {
            // Before the signature, so that a refused one costs next to nothing.
            let counted = lock(&self.strangers).count(RESERVE, address, now_ms);
            let may = counted && self.stranger_fits(&asked, address, &shelf, now_ms)?;
            let mut seen = lock(&self.strangers);
            if !may || seen.asking.len() >= QUESTIONS || !seen.asking.insert(from.into()) {
                return Ok(Step::Say(Box::new(asked.say(FULL))));
            }
            question = Some(Question(self, from.into()));
        }
        let Some(permission) = asked.permitted(me, now_ms) else {
            return Ok(Step::Say(Box::new(asked.say(DENIED))));
        };
        let request = HoldRequest {
            sender: from.into(),
            known,
            recipient: asked.recipient.into(),
            any_holder: permission.holder == Holder::Any,
            sealed_bytes: asked.sealed_bytes,
            expires_at_ms: asked.expires_at_ms,
            all: usage(shelf.charged()),
            of_sender: usage(shelf.charged().filter(|p| p.sender == from)),
        };
        Ok(Step::Ask(request, question))
    }

    /// The answer after the app's, and whether it reserved room, which is on
    /// disk then. `free` is what the disk has now. Everything is checked again:
    /// other requests and the person went on meanwhile. `clock` as above.
    pub(crate) fn hold_decided(
        &self,
        message: &HoldMessage,
        me: &str,
        (from, address): (&str, Option<IpAddr>),
        answer: HoldAnswer,
        free: Option<u64>,
        clock: impl FnOnce() -> u64,
    ) -> std::result::Result<(HoldMessage, bool), Error> {
        let asked = Asked::of(message).ok_or(Error::Unexpected)?;
        let no = |state| Ok((asked.say(state), false));
        let sooner = match answer {
            HoldAnswer::Allow { expires_at_ms } => expires_at_ms,
            HoldAnswer::Full => return no(FULL),
            HoldAnswer::Denied => return no(DENIED),
        };
        let _peers = self.alone()?;
        let now_ms = clock();
        let mut shelf = self.live_shelf(now_ms)?;
        let known = match self.hold_admits(&asked, from, &shelf)? {
            Ok(known) => known,
            Err(reply) => return Ok((reply, false)),
        };
        let Some(permission) = asked.permitted(me, now_ms) else {
            return no(DENIED);
        };
        let expires_at_ms = asked
            .expires_at_ms
            .min(permission.expires_at_ms)
            .min(now_ms.saturating_add(MAX_DEADLINE_MS))
            .min(sooner.unwrap_or(u64::MAX));
        if expires_at_ms <= now_ms {
            return no(DENIED);
        }
        let used = usage(shelf.charged());
        let bytes = used.bytes.saturating_add(asked.sealed_bytes);
        let needed = shelf
            .placed
            .iter()
            .map(Placed::unwritten)
            .fold(asked.sealed_bytes, u64::saturating_add);
        let fits = shelf
            .room
            .is_some_and(|room| used.placements < room.max_placements && bytes <= room.max_bytes)
            && free.is_some_and(|free| needed <= free)
            && (known || self.stranger_fits(&asked, address, &shelf, now_ms)?);
        if !fits {
            return no(FULL);
        }
        let placed = Placed {
            hold_id: asked.hold_id.into(),
            sender: from.into(),
            recipient: asked.recipient.into(),
            upload_id: asked.upload_id.into(),
            sealed_bytes: asked.sealed_bytes,
            asked_expires_at_ms: asked.expires_at_ms,
            permission: asked.permission.clone(),
            expires_at_ms,
            reserve_until_ms: expires_at_ms.min(now_ms.saturating_add(RESERVE_MS)),
            made_ms: now_ms,
            upload: None,
            stopping: false,
        };
        let reply = placed.reply(RESERVE);
        shelf.placed.push(placed);
        self.save_shelf(&mut shelf)?;
        if !known {
            let mut seen = lock(&self.strangers);
            seen.placed
                .insert((from.into(), asked.hold_id.into()), address);
            seen.charge(address, asked.sealed_bytes, now_ms);
        }
        Ok((reply, true))
    }

    /// `status` and `stop`. Hold `peers`.
    fn hold_looked(
        &self,
        message: &HoldMessage,
        from: &str,
        now_ms: u64,
    ) -> std::result::Result<HoldMessage, Error> {
        let (Some(hold_id), Some(sender)) = (&message.hold_id, &message.sender) else {
            return Err(Error::Unexpected);
        };
        let say = |state| HoldMessage::about(&message.op, hold_id, sender, state);
        let mut shelf = self.live_shelf(now_ms)?;
        let mine = |p: &Placed| sender == from && p.is(from, hold_id);
        if sender == from && shelf.pending(from, hold_id) {
            return if message.op == STOP {
                Ok(say("pending"))
            } else {
                Err(crate::state::StateError::new("deletion pending").into())
            };
        }
        let Some(at) = shelf.placed.iter().position(mine) else {
            let terminal = (sender == from)
                .then(|| shelf.terminal(&message.op, from, hold_id))
                .flatten();
            return Ok(terminal.unwrap_or_else(|| say(UNKNOWN)));
        };
        if message.op == STATUS {
            return Ok(shelf.placed[at].reply(STATUS));
        }
        debug_assert_eq!(message.op, STOP);
        let file = shelf.placed[at].upload.as_ref().map(|u| u.file);
        let delivery = file.and_then(|file| lock(&self.uploads).sending.get(&file).cloned());
        if let Some(delivery) = delivery {
            // The recipient may have saved it by now, so it is asked once more.
            shelf.placed[at].stopping = true;
            self.save_shelf(&mut shelf)?;
            delivery.cancel();
            return Ok(say("pending"));
        }
        shelf.remove(at, true);
        self.save_shelf(&mut shelf)?;
        Ok(say(if shelf.pending(from, hold_id) {
            "pending"
        } else {
            STOPPED
        }))
    }

    /// One whole answer at `now_ms` to `from`, which came from `address`, with the
    /// app's `answer` and the `free` bytes of the disk given: for test vectors.
    #[doc(hidden)]
    pub fn answer_hold_at(
        &self,
        message: &HoldMessage,
        me: &str,
        (from, address): (&str, Option<IpAddr>),
        (answer, free): (HoldAnswer, Option<u64>),
        now_ms: u64,
    ) -> std::result::Result<Option<HoldMessage>, Error> {
        if !super::is_for_a_holder(message) {
            return Ok(None);
        }
        let address = crate::serve::came_from(address);
        match self.hold_asked(message, me, from, address, || now_ms)? {
            Step::Say(reply) => Ok(Some(*reply)),
            Step::Ask(..) => self
                .hold_decided(message, me, (from, address), answer, free, || now_ms)
                .map(|(reply, _)| Some(reply)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::link::{Link, Mode};
    use crate::state::Memory;

    const H: u8 = 1;
    const R: u8 = 2;
    const NOW: u64 = 1_800_000_000_000;
    const YES: HoldAnswer = HoldAnswer::Allow {
        expires_at_ms: None,
    };

    pub(super) fn id(seed: u8) -> String {
        SecretKey::from_bytes(&[seed; 32]).public().to_string()
    }

    fn ip(text: &str) -> Option<IpAddr> {
        crate::serve::came_from(Some(text.parse().unwrap()))
    }

    fn open(strangers_max_bytes: Option<u64>) -> State {
        let state = State::new(Memory::default());
        let room = HoldRoom {
            max_bytes: 10_000,
            max_placements: 100,
            strangers_max_bytes,
            strangers: StrangerLimits::default(),
        };
        state.open_hold_room(Some(room)).unwrap();
        state
    }

    pub(super) fn pair(state: &State, seed: u8) {
        let name = format!("device {seed}");
        let link = Link::new(id(seed), Mode::Push);
        state.import_paired(link, &name, 1).unwrap();
    }

    fn reserve(sender: u8, hold_id: &str) -> HoldMessage {
        let permission = Permission {
            seal_key: None,
            permission_id: "p".into(),
            recipient: id(R),
            sender: id(sender),
            holder: Holder::Any,
            max_sealed_bytes: 1000,
            signed_ms: NOW,
            expires_at_ms: NOW + 90 * 86_400_000,
        };
        HoldMessage {
            recipient: Some(id(R)),
            upload_id: Some("up".into()),
            sealed_bytes: Some(100),
            expires_at_ms: Some(NOW + 86_400_000),
            permission: Some(permission.sign(&SecretKey::from_bytes(&[R; 32])).unwrap()),
            ..HoldMessage::ask(RESERVE, hold_id, &id(sender))
        }
    }

    /// The state in the reply to `message`, where the app says yes.
    fn ask(state: &State, message: &HoldMessage, from: Option<IpAddr>, now: u64) -> String {
        let sender = message.sender.clone().unwrap();
        // The time is read while nothing else can reserve.
        let clock = || {
            assert!(state.peers.try_lock().is_err());
            now
        };
        let reply = match state
            .hold_asked(message, &id(H), &sender, from, clock)
            .unwrap()
        {
            Step::Say(reply) => *reply,
            Step::Ask(..) => {
                let who = (sender.as_str(), from);
                let free = Some(u64::MAX);
                let decided = state.hold_decided(message, &id(H), who, YES, free, clock);
                decided.unwrap().0
            }
        };
        reply.state.unwrap()
    }

    #[test]
    fn strangers_have_two_places_for_one_address_and_eight_in_all() {
        let state = open(Some(10_000));
        let one = ip("2001:db8::1");
        assert_eq!(ask(&state, &reserve(10, "a"), one, NOW), RESERVED);
        assert_eq!(ask(&state, &reserve(10, "b"), one, NOW), FULL);
        // The same network.
        let same = ip("2001:db8::ffff:2");
        assert_eq!(ask(&state, &reserve(11, "a"), same, NOW), RESERVED);
        assert_eq!(ask(&state, &reserve(12, "a"), one, NOW), FULL);
        // Everybody who is relayed has one address.
        for (sender, wanted) in [(13, RESERVED), (14, RESERVED), (15, FULL)] {
            assert_eq!(ask(&state, &reserve(sender, "a"), None, NOW), wanted);
        }
        for sender in 16..20 {
            let from = ip(&format!("192.0.2.{sender}"));
            assert_eq!(ask(&state, &reserve(sender, "a"), from, NOW), RESERVED);
        }
        let from = ip("192.0.2.99");
        assert_eq!(ask(&state, &reserve(20, "a"), from, NOW), FULL);
        // The person's own devices still have the rest of the room.
        pair(&state, 30);
        for n in 0..5 {
            let known = reserve(30, &format!("known-{n}"));
            assert_eq!(ask(&state, &known, from, NOW), RESERVED);
        }
        // They count no more once they ended, or once the person knows them.
        pair(&state, 10);
        assert_eq!(ask(&state, &reserve(20, "a"), from, NOW), RESERVED);
        let later = NOW + RESERVE_MS;
        assert_eq!(ask(&state, &reserve(21, "a"), from, later), RESERVED);
    }

    /// A room for strangers with limits that no test reaches, but for `change`.
    fn limited(change: impl FnOnce(&mut HoldRoom)) -> State {
        let state = open(Some(10_000));
        let mut room = state.hold_room().unwrap().unwrap();
        room.strangers.placements = 50;
        room.strangers.sender_placements = 50;
        room.strangers.address_placements = 50;
        room.strangers.unknown_placements = 50;
        change(&mut room);
        state.open_hold_room(Some(room)).unwrap();
        state
    }

    fn sized(sender: u8, hold_id: &str, bytes: u64) -> HoldMessage {
        HoldMessage {
            sealed_bytes: Some(bytes),
            ..reserve(sender, hold_id)
        }
    }

    fn stop(state: &State, sender: u8, hold_id: &str, now: u64) -> String {
        let stop = HoldMessage::ask(STOP, hold_id, &id(sender));
        ask(state, &stop, None, now)
    }

    /// The bytes that count today for every address together.
    fn charged(state: &State) -> u64 {
        lock(&state.strangers)
            .day
            .values()
            .map(|(_, used)| used)
            .sum()
    }

    #[test]
    fn one_byte_over_any_limit_of_the_app_is_refused_and_leaves_nothing() {
        type Change = fn(&mut HoldRoom);
        let a = ip("192.0.2.1");
        // The limit, where both come from, and whether the same sender asks.
        let cases: [(Change, _, bool); 6] = [
            (|r| r.strangers_max_bytes = Some(300), a, false),
            (|r| r.strangers.sender_bytes = Some(300), a, true),
            (|r| r.strangers.address_bytes = Some(300), a, false),
            (|r| r.strangers.address_bytes_per_day = Some(300), a, false),
            (|r| r.strangers.unknown_bytes = Some(300), None, false),
            (
                |r| r.strangers.unknown_bytes_per_day = Some(300),
                None,
                false,
            ),
        ];
        for (n, (change, from, same)) in cases.into_iter().enumerate() {
            let state = limited(change);
            let second = if same { 10 } else { 11 };
            assert_eq!(ask(&state, &sized(10, "a", 200), from, NOW), RESERVED);
            assert_eq!(
                ask(&state, &sized(second, "b", 101), from, NOW),
                FULL,
                "{n}"
            );
            assert_eq!(state.shelf().unwrap().placed.len(), 1);
            assert_eq!(charged(&state), 200);
            assert_eq!(
                ask(&state, &sized(second, "b", 100), from, NOW),
                RESERVED,
                "{n}"
            );
        }
    }

    #[test]
    fn one_placement_over_any_limit_of_the_app_is_refused() {
        type Change = fn(&mut HoldRoom);
        let a = ip("192.0.2.1");
        let cases: [(Change, _, bool); 5] = [
            (|r| r.strangers.placements = 3, a, false),
            (|r| r.max_placements = 7, a, false),
            (|r| r.strangers.sender_placements = 3, a, true),
            (|r| r.strangers.address_placements = 3, a, false),
            (|r| r.strangers.unknown_placements = 3, None, false),
        ];
        for (n, (change, from, same)) in cases.into_iter().enumerate() {
            let state = limited(change);
            let said = (0..4).map(|k| {
                let sender = if same { 10 } else { 10 + k };
                ask(&state, &reserve(sender, &format!("{k}")), from, NOW)
            });
            let said: Vec<_> = said.collect();
            assert_eq!(said, [RESERVED, RESERVED, RESERVED, FULL], "{n}");
        }
    }

    #[test]
    fn many_senders_behind_one_address_leave_room_for_others() {
        let state = limited(|r| {
            r.strangers.address_placements = 20;
            r.strangers.unknown_placements = 5;
        });
        let taken = |from: Option<IpAddr>, senders: std::ops::Range<u8>| {
            let said = senders.map(|n| ask(&state, &reserve(n, "a"), from, NOW));
            said.filter(|said| said == RESERVED).count()
        };
        assert_eq!(taken(ip("2001:db8::1"), 40..65), 20);
        assert_eq!(taken(ip("2001:db8::2:1"), 65..70), 0);
        assert_eq!(taken(None, 70..80), 5);
        assert_eq!(taken(ip("2001:db8:0:1::1"), 80..83), 3);
        // The senders that the person knows have all of the other places.
        pair(&state, 30);
        let known = (0..80).filter(|n| {
            let request = reserve(30, &format!("known-{n}"));
            ask(&state, &request, None, NOW) == RESERVED
        });
        assert_eq!(known.count(), 100 - 28);
    }

    #[test]
    fn of_two_requests_at_once_one_gets_the_last_place_and_the_last_bytes_of_a_day() {
        let changes: [fn(&mut HoldRoom); 2] = [
            |r| r.strangers.placements = 1,
            |r| r.strangers.address_bytes_per_day = Some(150),
        ];
        for change in changes {
            let state = limited(change);
            let from = ip("192.0.2.1");
            let both = [reserve(10, "a"), reserve(11, "a")];
            let senders = [id(10), id(11)];
            // The app is asked about both before it says yes to either.
            let asked = [0, 1].map(|n| {
                let step = state.hold_asked(&both[n], &id(H), &senders[n], from, || NOW);
                step.unwrap()
            });
            assert!(asked.iter().all(|step| matches!(step, Step::Ask(..))));
            let said = [0, 1].map(|n| {
                let who = (senders[n].as_str(), from);
                let free = Some(u64::MAX);
                let said = state.hold_decided(&both[n], &id(H), who, YES, free, || NOW);
                said.unwrap().0.state.unwrap()
            });
            assert_eq!(said, [RESERVED, FULL]);
            assert_eq!(charged(&state), 100);
        }
    }

    #[test]
    fn a_stop_gives_no_bytes_of_the_day_back_and_a_repeat_takes_none() {
        let state = limited(|r| r.strangers.address_bytes_per_day = Some(300));
        let from = ip("192.0.2.1");
        for n in 0..3 {
            let request = reserve(10, &format!("{n}"));
            // As after a lost reply or a broken connection.
            for _ in 0..5 {
                assert_eq!(ask(&state, &request, from, NOW + n), RESERVED);
            }
            assert_eq!(charged(&state), 100 * (n + 1));
            assert_eq!(stop(&state, 10, &format!("{n}"), NOW + n), STOPPED);
        }
        assert!(state.shelf().unwrap().placed.is_empty());
        for (sender, now) in [(10, NOW + 3), (11, NOW + DAY_MS - 1)] {
            assert_eq!(ask(&state, &reserve(sender, "x"), from, now), FULL);
        }
        assert_eq!(
            ask(&state, &reserve(12, "x"), ip("192.0.2.2"), NOW),
            RESERVED
        );
        assert_eq!(ask(&state, &reserve(12, "y"), None, NOW), RESERVED);
        let mut next = reserve(10, "x");
        next.expires_at_ms = Some(NOW + 2 * DAY_MS);
        assert_eq!(ask(&state, &next, from, NOW + DAY_MS), RESERVED);
    }

    #[test]
    fn an_unused_reservation_gives_no_bytes_of_the_day_back() {
        let state = limited(|r| r.strangers.unknown_bytes_per_day = Some(100));
        assert_eq!(ask(&state, &reserve(10, "a"), None, NOW), RESERVED);
        let later = NOW + RESERVE_MS;
        assert_eq!(ask(&state, &reserve(10, "a"), None, later), FULL);
    }

    #[test]
    fn a_full_table_of_days_keeps_the_address_with_the_most_bytes() {
        let mut seen = Strangers::default();
        let other = |n: u32| Some(IpAddr::from((0x0a00_0000 + n).to_be_bytes()));
        let busy = ip("192.0.2.1");
        seen.charge(busy, 1000, NOW);
        for n in 0..ADDRESSES as u32 + 5 {
            seen.charge(other(n), 1, NOW + 1);
        }
        assert_eq!(seen.day.len(), ADDRESSES);
        assert_eq!(seen.day.get(&busy), Some(&(NOW, 1000)));
        // One whose day is over goes first.
        seen.charge(other(5000), 1, NOW + DAY_MS);
        assert!(!seen.day.contains_key(&busy));
        assert_eq!(seen.day.len(), ADDRESSES);
    }

    #[test]
    fn a_full_table_of_days_never_forgets_the_entry_of_all_unknown_addresses() {
        let mut seen = Strangers::default();
        seen.charge(None, 1, NOW);
        for n in 0..ADDRESSES as u32 + 5 {
            let other = IpAddr::from((0x0a00_0000 + n).to_be_bytes());
            seen.charge(Some(other), 2, NOW);
        }
        assert_eq!(seen.day.len(), ADDRESSES);
        assert_eq!(seen.day.get(&None), Some(&(NOW, 1)));
    }

    #[test]
    fn a_clock_that_was_set_back_starts_another_day() {
        let state = limited(|r| r.strangers.address_bytes_per_day = Some(100));
        let from = ip("192.0.2.1");
        assert_eq!(ask(&state, &reserve(10, "a"), from, NOW), RESERVED);
        assert_eq!(ask(&state, &reserve(11, "a"), from, NOW), FULL);
        assert_eq!(ask(&state, &reserve(11, "a"), from, NOW - 1), RESERVED);
        assert_eq!(ask(&state, &reserve(12, "a"), from, NOW - 1), FULL);
    }

    #[test]
    fn an_ipv4_address_in_an_ipv6_one_has_the_limits_of_the_ipv4_address() {
        let state = limited(|r| r.strangers.address_bytes = Some(100));
        let (plain, mapped) = (ip("192.0.2.1"), ip("::ffff:192.0.2.1"));
        assert_eq!(ask(&state, &reserve(10, "a"), plain, NOW), RESERVED);
        assert_eq!(ask(&state, &reserve(11, "a"), mapped, NOW), FULL);
    }

    #[test]
    fn a_bad_signature_over_a_limit_of_the_app_is_not_read() {
        let state = limited(|r| r.strangers.address_bytes = Some(100));
        let from = ip("192.0.2.1");
        let mut bad = reserve(11, "a");
        bad.permission.as_mut().unwrap().sig = "no signature".into();
        assert_eq!(ask(&state, &bad, from, NOW), DENIED);
        assert_eq!(ask(&state, &reserve(10, "a"), from, NOW), RESERVED);
        assert_eq!(ask(&state, &bad, from, NOW), FULL);
    }

    #[test]
    fn past_half_of_the_room_a_sender_has_one_placement_and_a_network_one_address() {
        for (near, far) in [
            ("192.0.2.200", "192.0.3.1"),
            ("2001:db8:0:ff::1", "2001:db8:1::1"),
        ] {
            let first = match near.contains(':') {
                true => ip("2001:db8::1"),
                false => ip("192.0.2.1"),
            };
            for on in [true, false] {
                let state = limited(|r| {
                    r.strangers_max_bytes = Some(1000);
                    r.strangers.address_placements = 2;
                    r.strangers.spread_when_half_full = on;
                });
                // Exactly half is not more than half.
                assert_eq!(ask(&state, &sized(10, "a", 400), first, NOW), RESERVED);
                assert_eq!(ask(&state, &sized(10, "b", 100), first, NOW), RESERVED);
                assert_eq!(ask(&state, &sized(11, "a", 1), ip(near), NOW), RESERVED);
                let said = if on { FULL } else { RESERVED };
                assert_eq!(ask(&state, &sized(11, "b", 1), ip(far), NOW), said);
                assert_eq!(ask(&state, &sized(12, "a", 1), ip(near), NOW), said);
                assert_eq!(ask(&state, &sized(13, "a", 1), ip(far), NOW), RESERVED);
                assert_eq!(ask(&state, &sized(14, "a", 1), None, NOW), RESERVED);
            }
        }
    }

    #[test]
    fn past_half_of_the_places_the_bytes_of_a_day_count_for_the_network() {
        let state = limited(|r| {
            r.strangers.placements = 4;
            r.strangers.address_bytes_per_day = Some(300);
            r.strangers.spread_when_half_full = true;
        });
        for n in 1..4 {
            let from = ip(&format!("192.0.2.{n}"));
            assert_eq!(ask(&state, &reserve(10 + n, "a"), from, NOW), RESERVED);
        }
        let near = ip("192.0.2.4");
        assert_eq!(ask(&state, &reserve(20, "a"), near, NOW), FULL);
        assert_eq!(
            ask(&state, &reserve(20, "a"), ip("192.0.3.4"), NOW),
            RESERVED
        );
        for n in 1..3 {
            assert_eq!(stop(&state, 10 + n, "a", NOW), STOPPED);
        }
        assert_eq!(ask(&state, &reserve(21, "a"), near, NOW), RESERVED);
    }

    #[test]
    fn over_a_restart_the_limits_in_all_and_for_a_sender_hold() {
        let dir = tempfile::tempdir().unwrap();
        let start = || State::new(crate::state::Files::open(dir.path()).unwrap());
        let mut room = HoldRoom {
            max_bytes: 10_000,
            max_placements: 100,
            strangers_max_bytes: Some(400),
            strangers: StrangerLimits::default(),
        };
        room.strangers.sender_placements = 5;
        room.strangers.sender_bytes = Some(200);
        room.strangers.address_bytes_per_day = Some(200);
        let from = ip("192.0.2.1");
        let state = start();
        state.open_hold_room(Some(room)).unwrap();
        assert_eq!(ask(&state, &sized(10, "a", 200), from, NOW), RESERVED);
        assert_eq!(ask(&state, &sized(11, "a", 1), from, NOW), FULL);
        drop(state);
        let state = start();
        assert_eq!(state.hold_room().unwrap(), Some(room));
        assert_eq!(ask(&state, &sized(10, "b", 1), from, NOW), FULL);
        // The bytes of the day start again, as no address is on the disk.
        assert_eq!(ask(&state, &sized(11, "a", 200), from, NOW), RESERVED);
        assert_eq!(ask(&state, &sized(12, "a", 1), None, NOW), FULL);
    }

    #[test]
    fn lower_limits_keep_what_is_there() {
        let state = limited(|_| ());
        for n in 0..3 {
            let request = reserve(10, &format!("{n}"));
            assert_eq!(ask(&state, &request, None, NOW), RESERVED);
        }
        let mut room = state.hold_room().unwrap().unwrap();
        room.strangers = StrangerLimits::default();
        state.open_hold_room(Some(room)).unwrap();
        assert_eq!(state.shelf().unwrap().placed.len(), 3);
        assert_eq!(ask(&state, &reserve(10, "x"), None, NOW), FULL);
    }

    #[test]
    fn a_room_of_0_3_3_opens_with_the_limits_of_then() {
        let state = open(None);
        let old =
            r#"{"room":{"max_bytes":9,"max_placements":4,"strangers_max_bytes":5},"placed":[]}"#;
        state.storage().save(ROOM, old).unwrap();
        let room = state.hold_room().unwrap().unwrap();
        assert_eq!((room.max_bytes, room.strangers_max_bytes), (9, Some(5)));
        assert_eq!(room.strangers, StrangerLimits::default());
    }

    #[test]
    fn two_hundred_small_files_fit_and_one_more_does_not() {
        let state = State::new(Memory::default());
        let strangers = StrangerLimits {
            placements: 200,
            sender_placements: 20,
            address_placements: 20,
            ..StrangerLimits::default()
        };
        let room = HoldRoom {
            max_bytes: 1_000_000_000,
            max_placements: 400,
            strangers_max_bytes: Some(1_000_000_000),
            strangers,
        };
        state.open_hold_room(Some(room)).unwrap();
        for n in 0..200u8 {
            let from = ip(&format!("192.0.{}.1", n / 20));
            let request = reserve(40 + n / 20, &format!("{n}"));
            assert_eq!(ask(&state, &request, from, NOW), RESERVED, "{n}");
        }
        let more = reserve(90, "a");
        assert_eq!(ask(&state, &more, ip("198.51.100.1"), NOW), FULL);
    }

    #[test]
    fn strangers_have_at_most_half_of_the_placements() {
        for (max_placements, theirs) in [(1, 0), (2, 1), (5, 2)] {
            let state = open(Some(10_000));
            let room = state.hold_room().unwrap().map(|room| HoldRoom {
                max_placements,
                ..room
            });
            state.open_hold_room(room).unwrap();
            pair(&state, 30);
            let count = |senders: std::ops::Range<u8>, known: bool| {
                let reserved = senders.filter(|n| {
                    let from = ip(&format!("192.0.2.{n}"));
                    let request = match known {
                        true => reserve(30, &format!("known-{n}")),
                        false => reserve(*n, "a"),
                    };
                    ask(&state, &request, from, NOW) == RESERVED
                });
                reserved.count()
            };
            assert_eq!(count(10..20, false), theirs);
            assert_eq!(count(10..20, true), max_placements - theirs);
        }
    }

    #[test]
    fn an_address_is_kept_with_its_placement_but_not_over_a_restart() {
        let mut state = open(Some(10_000));
        let one = ip("192.0.2.1");
        assert_eq!(ask(&state, &reserve(10, "a"), one, NOW), RESERVED);
        assert_eq!(ask(&state, &reserve(11, "a"), one, NOW), RESERVED);
        // Others push it out of the table of requests.
        for n in 0..ADDRESSES as u32 + 5 {
            let other = IpAddr::from((0x0a00_0000 + n).to_be_bytes());
            assert!(lock(&state.strangers).count(RESERVE, Some(other), NOW + 1));
        }
        assert!(lock(&state.strangers).asked.len() <= ADDRESSES);
        assert!(!lock(&state.strangers).asked.contains_key(&(RESERVE, one)));
        assert_eq!(ask(&state, &reserve(12, "a"), one, NOW + 1), FULL);
        // As after a restart: these two count for no address, but in all.
        state.strangers = std::sync::Mutex::default();
        assert_eq!(ask(&state, &reserve(12, "a"), one, NOW + 1), RESERVED);
        assert_eq!(ask(&state, &reserve(10, "b"), None, NOW + 1), FULL);
        assert_eq!(state.shelf().unwrap().placed.len(), 3);
    }

    #[test]
    fn an_ended_reservation_does_not_return_when_the_clock_recovers() {
        for op in [STATUS, STOP] {
            for when in [NOW - 1, NOW + RESERVE_MS] {
                let state = open(Some(10_000));
                assert_eq!(ask(&state, &reserve(10, "a"), None, NOW), RESERVED);
                let request = HoldMessage::ask(op, "a", &id(10));
                assert_eq!(ask(&state, &request, None, when), UNKNOWN);
                let status = HoldMessage::ask(STATUS, "a", &id(10));
                assert_eq!(ask(&state, &status, None, NOW), UNKNOWN);
            }
        }
    }

    #[test]
    fn record_and_signature_each_have_ten_minutes_of_slack() {
        let state = open(Some(10_000));
        let made = NOW + 30;
        assert_eq!(ask(&state, &reserve(10, "a"), None, made), RESERVED);
        let shelf = state.shelf().unwrap();
        let p = &shelf.placed[0];
        let boundary = made - super::super::MAX_AHEAD_MS;
        assert!(!p.uncertain(NOW, boundary));
        assert!(p.uncertain(NOW, boundary - 1));
        assert!(p.uncertain(made + 1, boundary));
    }

    #[test]
    fn restarting_at_zero_cannot_renew_idle_time_or_the_byte_budget() {
        let state = open(Some(10_000));
        assert_eq!(ask(&state, &reserve(10, "a"), None, NOW), RESERVED);
        let mut shelf = state.shelf().unwrap();
        let p = &mut shelf.placed[0];
        let mut u = Upload::default();
        u.progress(50);
        u.idle_ms = RESERVE_MS - 1;
        for _ in 0..6 {
            u.progress(0);
            u.received += 50;
            u.progress(50);
            assert_eq!(u.idle_ms, RESERVE_MS - 1);
        }
        p.upload = Some(u.clone());
        assert!(!p.lasts(NOW));
        u.progress(100);
        assert_eq!(u.idle_ms, 0);
        u.digest = Some("00".repeat(32));
        p.upload = Some(u);
        assert!(p.lasts(NOW));
    }

    #[test]
    fn terminal_history_has_one_bound_for_all_strangers() {
        let state = open(Some(100));
        pair(&state, 10);
        let mut shelf = state.shelf().unwrap();
        shelf.room.as_mut().unwrap().max_placements = 2;
        for i in 1..=4 {
            for sender in [10, 10 + i] {
                shelf.ended.push(Ended {
                    sender: id(sender),
                    hold_id: i.to_string(),
                    expires_at_ms: NOW + RESERVE_MS,
                    stopped: true,
                    result: None,
                });
            }
        }
        state.save_shelf(&mut shelf).unwrap();
        let kept = state.shelf().unwrap().ended;
        assert_eq!(kept.len(), 4);
        assert!(kept.iter().all(|e| matches!(e.hold_id.as_str(), "3" | "4")));
    }

    #[test]
    fn a_stranger_that_reserves_and_stops_in_turn_leaves_nothing() {
        let state = open(Some(10_000));
        let from = ip("192.0.2.1");
        let round = |n: u32, now| {
            let hold_id = format!("trial-{n}");
            let said = ask(&state, &reserve(10, &hold_id), from, now);
            let stop = HoldMessage::ask(STOP, &hold_id, &id(10));
            (said, ask(&state, &stop, from, now))
        };
        for n in 0..REQUESTS {
            let said = round(n, NOW);
            assert_eq!(said, (RESERVED.into(), STOPPED.into()));
            assert!(state.shelf().unwrap().placed.is_empty());
            assert!(lock(&state.strangers).placed.is_empty());
        }
        for (now, wanted) in [(NOW, FULL), (NOW + HOUR_MS - 1, FULL)] {
            assert_eq!(round(100, now), (wanted.into(), UNKNOWN.into()));
        }
        // Another key from there is no way around it, and another address is.
        assert_eq!(ask(&state, &reserve(11, "a"), from, NOW), FULL);
        assert_eq!(ask(&state, &reserve(12, "a"), None, NOW), RESERVED);
        assert_eq!(round(100, NOW + HOUR_MS).0, RESERVED);
    }

    #[test]
    fn a_stranger_is_refused_before_its_signature_is_read() {
        let state = open(None);
        let mut bad = reserve(10, "a");
        bad.permission.as_mut().unwrap().sig = "no signature".into();
        assert_eq!(ask(&state, &bad, None, NOW), DENIED);
        let state = open(Some(10_000));
        assert_eq!(ask(&state, &bad, None, NOW), DENIED);
        for _ in 0..REQUESTS {
            ask(&state, &bad, None, NOW);
        }
        assert_eq!(ask(&state, &bad, None, NOW), FULL);
    }

    #[test]
    fn the_app_hears_of_one_question_for_a_stranger_and_eight_in_all() {
        let state = open(Some(10_000));
        let asked = |sender| {
            let from = ip(&format!("192.0.2.{sender}"));
            state.hold_asked(&reserve(sender, "a"), &id(H), &id(sender), from, || NOW)
        };
        let mut open: Vec<_> = (10..18).map(|sender| asked(sender).unwrap()).collect();
        assert!(open.iter().all(|step| matches!(step, Step::Ask(..))));
        assert!(matches!(asked(10).unwrap(), Step::Say(_)));
        assert!(matches!(asked(18).unwrap(), Step::Say(_)));
        open.pop();
        assert!(matches!(asked(18).unwrap(), Step::Ask(..)));
    }

    #[test]
    fn what_the_person_ends_is_freed() {
        let state = open(Some(10_000));
        pair(&state, 10);
        pair(&state, 11);
        let fill = || {
            for sender in [10, 11, 12] {
                ask(&state, &reserve(sender, "a"), None, NOW);
            }
            state.shelf().unwrap().placed.len()
        };
        assert_eq!(fill(), 3);
        state.unpair(&id(10)).unwrap();
        let left = |state: &State| {
            let placed = state.shelf().unwrap().placed.into_iter();
            placed.map(|p| p.sender).collect::<Vec<_>>()
        };
        assert_eq!(left(&state), [id(11), id(12)]);
        assert_eq!(ask(&state, &reserve(10, "a"), None, NOW), DENIED);
        let mut room = state.hold_room().unwrap().unwrap();
        room.strangers_max_bytes = None;
        // A smaller room keeps what is there.
        room.max_bytes = 1;
        state.open_hold_room(Some(room)).unwrap();
        assert_eq!(left(&state), [id(11)]);
        state.open_hold_room(None).unwrap();
        assert!(left(&state).is_empty());
        assert_eq!(ask(&state, &reserve(11, "a"), None, NOW), DENIED);
    }

    #[test]
    fn unpair_trims_records_that_become_strangers() {
        let state = open(Some(10_000));
        pair(&state, 10);
        state
            .open_hold_room(Some(HoldRoom {
                max_bytes: 10_000,
                max_placements: 2,
                strangers_max_bytes: Some(10_000),
                strangers: StrangerLimits::default(),
            }))
            .unwrap();
        let mut shelf = state.shelf().unwrap();
        for (sender, hold_id) in [(10, "b1"), (10, "b2"), (12, "c")] {
            shelf.ended.push(Ended {
                sender: id(sender),
                hold_id: hold_id.into(),
                expires_at_ms: NOW + RESERVE_MS,
                stopped: true,
                result: None,
            });
        }
        state.put(ROOM, &shelf).unwrap();
        assert!(state.unpair(&id(10)).unwrap());
        assert_eq!(state.shelf().unwrap().ended.len(), 2);
    }

    #[test]
    fn holding_off_and_on_trims_ended_records() {
        let state = open(Some(10_000));
        let room = HoldRoom {
            max_bytes: 10_000,
            max_placements: 2,
            strangers_max_bytes: Some(10_000),
            strangers: StrangerLimits::default(),
        };
        state.open_hold_room(Some(room)).unwrap();
        let mut shelf = state.shelf().unwrap();
        for n in 0..3 {
            shelf.ended.push(Ended {
                sender: id(12),
                hold_id: format!("e{n}"),
                expires_at_ms: NOW + RESERVE_MS,
                stopped: true,
                result: None,
            });
        }
        state.put(ROOM, &shelf).unwrap();
        state.open_hold_room(None).unwrap();
        state.open_hold_room(Some(room)).unwrap();
        assert_eq!(state.shelf().unwrap().ended.len(), 2);
    }

    #[test]
    fn a_record_that_cannot_be_read_does_not_stop_the_person() {
        let state = open(None);
        pair(&state, 10);
        state.storage().save(ROOM, "{").unwrap();
        assert!(state.unpair(&id(10)).is_err());
        assert!(state.paired(&id(10)).unwrap().is_none());
        state.open_hold_room(None).unwrap();
        assert_eq!(state.hold_room().unwrap(), None);
    }
}
