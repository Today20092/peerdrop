//! Receive grants: one paired device may leave files in one folder without a
//! question, within limits. An experiment that nobody has reviewed.
//!
//! The rules are `docs/protocol/extensions/receive-grants.md`; G1 to G10 below
//! are its sections. Nothing here is on the wire. An offer looks at a grant only
//! where [`Host::receive_grants`](crate::Host::receive_grants) says so.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::trust::{PairedPeer, grant_key, usual};
use crate::delivery::Record;
use crate::dir::{Dir, Identity};
use crate::state::{Result, State, StateError, lock_file_in, slot};
use crate::wire::{Item, ItemKind};

mod home;
mod serve;

#[cfg(debug_assertions)]
pub use home::see_home_as;
pub use serve::GrantedOffer;
pub(super) use serve::{Granted, over};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const GB: u64 = 1_000_000_000;
const SETTINGS: &str = "grants-settings";
const RUNNING: &str = "running-";

/// How much one device may leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveLimits {
    /// Items in one delivery.
    pub files: u64,
    /// Bytes of one file.
    pub file_size: u64,
    /// Deliveries in any 24 hours.
    pub daily_deliveries: u64,
    /// Bytes in any 24 hours.
    pub daily_bytes: u64,
    /// Deliveries that run at the same time.
    pub at_once: u64,
}

impl Default for ReceiveLimits {
    fn default() -> Self {
        Self {
            files: 500,
            file_size: 10 * GB,
            daily_deliveries: 20,
            daily_bytes: 20 * GB,
            at_once: 4,
        }
    }
}

/// How long a grant stands. The person chooses; there is no default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Until {
    /// Milliseconds since 1970.
    Ms(u64),
    TurnedOff(Never),
}

impl Until {
    /// Until the person turns it off.
    pub const TURNED_OFF: Self = Self::TurnedOff(Never::Never);

    fn is_over(self, now_ms: u64) -> bool {
        matches!(self, Self::Ms(end) if end <= now_ms)
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Never {
    Never,
}

/// What a person allows.
#[derive(Debug, Clone)]
pub struct NewGrant {
    /// The whole id of a peer that is paired now, in hex or base32.
    pub peer: String,
    /// A folder that exists.
    pub folder: PathBuf,
    pub until: Until,
    pub limits: ReceiveLimits,
}

/// What holds for all grants of this store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantSettings {
    /// Every offer is asked about, until the person turns this off again.
    pub paused: bool,
    /// Bytes that stay free on the drive.
    pub stay_free: u64,
    /// More folders that no grant may reach, such as where the app keeps its
    /// own state. The folder of this store and the home folder are always out.
    pub avoid: Vec<PathBuf>,
}

impl Default for GrantSettings {
    fn default() -> Self {
        Self {
            paused: false,
            stay_free: 10 * GB,
            avoid: Vec::new(),
        }
    }
}

/// Why a grant does not cover an offer: the words of G3, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WhyAsked {
    Unreadable,
    Paused,
    Revoked,
    PairingEnded,
    Ended,
    Clock,
    AskedBefore,
    Content,
    Files,
    FileSize,
    DailyDeliveries,
    DailyBytes,
    AtOnce,
    Folder,
    FreeSpace,
    NotLocal,
}

/// Why no grant was made.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GrantError {
    #[error("this device is not paired")]
    NotPaired,
    #[error("that end is over already")]
    Over,
    #[error("a grant may not reach this folder: {0}")]
    Refused(Refusal),
    #[error("the folder cannot be used: {0}")]
    Folder(#[from] std::io::Error),
    #[error(transparent)]
    State(#[from] StateError),
}

/// Folders where a new file can change how the computer behaves (G7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    #[error("it is the root of a drive")]
    Root,
    #[error("it is the home folder, or holds it")]
    Home,
    #[error("the home folder is not known")]
    NoHome,
    #[error("it holds the state of this program, or is in it")]
    State,
    #[error("programs keep their settings there")]
    Settings,
    #[error("the system does not tell this folder from another one")]
    NoIdentity,
}

/// One grant, for the person's list (G10).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GrantStatus {
    pub peer: String,
    /// `None` while it stands. Otherwise why it covers nothing now. `Paused`
    /// only for one that stands apart from that.
    pub not_now: Option<WhyAsked>,
    /// `None` if it is [`WhyAsked::Unreadable`].
    pub details: Option<GrantDetails>,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GrantDetails {
    pub folder: PathBuf,
    pub routes: Routes,
    pub until: Until,
    pub limits: ReceiveLimits,
    pub made_ms: u64,
    pub last_use_ms: Option<u64>,
    /// Of the last 24 hours, also under an earlier grant of this peer.
    pub deliveries: u64,
    pub bytes: u64,
    /// Deliveries that run now.
    pub running: usize,
}

/// Where this device may leave files. The receiver's route policy still applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Routes {
    /// A local path must be open now.
    Local,
    /// Only after the person has seen the four warnings in G8 and agreed.
    Anywhere,
}

/// As it is stored. A field or value of a newer program makes it unreadable, so
/// that no limit is missed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    v: u8,
    /// Tells it from the one that it takes the place of.
    id: String,
    /// The pairing it belongs to.
    paired_ms: u64,
    made_ms: u64,
    ends: Until,
    /// Its end was seen to pass. Setting the clock back does not undo it.
    ended: bool,
    revoked: bool,
    routes: Routes,
    files: u64,
    file_size: u64,
    daily_deliveries: u64,
    daily_bytes: u64,
    at_once: u64,
    /// Resolved, and what was there.
    folder: String,
    folder_number: String,
    folder_made_ns: u64,
}

impl Grant {
    fn limits(&self) -> ReceiveLimits {
        ReceiveLimits {
            files: self.files,
            file_size: self.file_size,
            daily_deliveries: self.daily_deliveries,
            daily_bytes: self.daily_bytes,
            at_once: self.at_once,
        }
    }

    /// The first rows of G3: what does not depend on an offer.
    fn stands(
        &self,
        paused: bool,
        paired: Option<u64>,
        last_ms: u64,
        now: u64,
    ) -> Option<WhyAsked> {
        let rows = [
            (paused, WhyAsked::Paused),
            (self.revoked, WhyAsked::Revoked),
            (paired != Some(self.paired_ms), WhyAsked::PairingEnded),
            (self.ended || self.ends.is_over(now), WhyAsked::Ended),
            (now < self.made_ms.max(last_ms), WhyAsked::Clock),
        ];
        rows.into_iter().find_map(|(fits, why)| fits.then_some(why))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Use {
    delivery: String,
    at_ms: u64,
    bytes: u64,
    /// It counted every item of the delivery. Only such a one makes a retry
    /// free, so one that does not say it makes none free.
    #[serde(default)]
    every: bool,
}

/// What a peer used (G4). It belongs to the peer, so a new grant or a new
/// pairing empties nothing. Made with the first grant: one that is missing
/// later counts as unreadable and not as empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Uses {
    last_ms: u64,
    uses: Vec<Use>,
}

impl Uses {
    /// Leaves out what is 24 hours old.
    fn count(&mut self, now: u64) {
        self.uses
            .retain(|one| one.at_ms > now.saturating_sub(DAY_MS));
    }

    fn bytes(&self) -> u64 {
        let bytes = self.uses.iter().map(|one| one.bytes);
        bytes.fold(0, u64::saturating_add)
    }
}

/// A delivery that a grant accepted and that runs. It counts while its lock
/// file is locked, which the system undoes also after a crash.
#[derive(Debug, Serialize, Deserialize)]
struct Running {
    peer: String,
    delivery: String,
    bytes: u64,
    drive: u64,
}

impl Running {
    /// Whether enough stays free beside all that run, of which this may be one.
    /// How much of another one is written is not known here: all of it counts.
    fn fits(&self, all: &[Self], still_to_write: u64, stay_free: u64, free: Option<u64>) -> bool {
        let others = all.iter().filter(|one| {
            one.drive == self.drive && (&one.peer, &one.delivery) != (&self.peer, &self.delivery)
        });
        let needed = [still_to_write, self.bytes, stay_free].into_iter();
        let needed = needed.chain(others.map(|one| one.bytes));
        free.is_some_and(|free| free >= needed.fold(0, u64::saturating_add))
    }
}

/// What the decision takes from outside, so that tests can set it.
struct Around<'a> {
    now_ms: u64,
    homes: Vec<PathBuf>,
    free: &'a dyn Fn(&Path) -> Option<u64>,
}

impl Around<'_> {
    fn now() -> Self {
        Self {
            homes: home::homes(),
            now_ms: crate::now_ms(),
            free: &crate::folder::free_space,
        }
    }
}

/// An offer at the point where the person would be asked.
pub(crate) struct Offered<'a> {
    /// The receiver turned the experiment on, and the offer stands on the
    /// pairing alone: it came over version 2, with no token, no spoken code and
    /// no holder, and this side did not ask for it (G2).
    pub(crate) by_pairing: bool,
    pub(crate) paired: Option<&'a PairedPeer>,
    pub(crate) delivery: &'a str,
    /// Execute bits and text hints only if they would be applied.
    pub(crate) items: &'a [Item],
    /// What is known of this delivery from before (§9.3).
    pub(crate) record: Option<&'a Record>,
    /// Bytes that other deliveries of this process, which no grant accepted,
    /// may still write on a drive.
    pub(crate) still_to_write: &'a dyn Fn(&Path) -> u64,
    /// A local path is open now.
    pub(crate) local: bool,
}

pub(crate) enum Decision {
    /// Nobody looks at a grant.
    Without,
    /// The person is asked, as without a grant, and hears why.
    Ask(WhyAsked),
    Cover(Box<Covered>),
}

/// Room for one delivery. Keep it while the delivery runs.
pub(crate) struct Covered {
    peer: String,
    grant: Grant,
    /// What was counted for it. `None` for a retry of the same delivery.
    used: Option<Use>,
    /// Save through this one, and not by the path again.
    pub(crate) folder: Arc<Dir>,
    pub(crate) path: PathBuf,
    running: Running,
    _slot: File,
}

impl Covered {
    pub(super) fn local_only(&self) -> bool {
        self.grant.routes == Routes::Local
    }
}

impl State {
    /// Allows a paired peer to leave files on the local network without a question. Only ever in
    /// answer to a person who chose this peer and this folder. A grant that the
    /// peer had is replaced, and what runs under it stops.
    pub fn grant_receiving(&self, new: &NewGrant) -> std::result::Result<(), GrantError> {
        self.grant_receiving_on(new, Routes::Local)
    }

    /// Like [`Self::grant_receiving`], with the route the person explicitly chose (G8).
    pub fn grant_receiving_on(
        &self,
        new: &NewGrant,
        routes: Routes,
    ) -> std::result::Result<(), GrantError> {
        self.grant_at(new, routes, Around::now)
    }

    fn grant_at<'a>(
        &self,
        new: &NewGrant,
        routes: Routes,
        now: impl FnOnce() -> Around<'a>,
    ) -> std::result::Result<(), GrantError> {
        let _peers = self.alone()?;
        let own = self.grant_folder()?;
        let _only = lock_between_processes(&own)?;
        // A use counted while we waited must keep its full 24 hours.
        let around = now();
        let now = around.now_ms;
        // What is no id is no paired peer either.
        let peer = &usual(&new.peer).map_err(|_| GrantError::NotPaired)?;
        let paired = self.paired(peer)?.ok_or(GrantError::NotPaired)?;
        if new.until.is_over(now) {
            return Err(GrantError::Over);
        }
        let folder = new.folder.canonicalize()?;
        let is = Dir::open_itself(&folder)?.identity()?;
        let no_identity = GrantError::Refused(Refusal::NoIdentity);
        let (Some(made_ns), Some(path)) = (is.made_ns, folder.to_str()) else {
            return Err(no_identity);
        };
        let settings = self.grant_settings()?;
        if let Some(why) = refused(&folder, &around.homes, &own, &settings.avoid)? {
            return Err(GrantError::Refused(why));
        }
        // A clock that was ahead once would hold everything up until then.
        let mut uses: Uses = self.get(&uses_key(peer))?.unwrap_or_default();
        uses.last_ms = uses.last_ms.min(now);
        for one in &mut uses.uses {
            one.at_ms = one.at_ms.min(now);
        }
        self.put(&uses_key(peer), &uses)?;
        // Before the grant: with one, settings that are missing are lost.
        self.put(SETTINGS, &settings)?;
        let grant = Grant {
            v: 1,
            id: crate::token::new_id(),
            paired_ms: paired.paired_ms,
            made_ms: now,
            ends: new.until,
            ended: false,
            revoked: false,
            routes,
            files: new.limits.files,
            file_size: new.limits.file_size,
            daily_deliveries: new.limits.daily_deliveries,
            daily_bytes: new.limits.daily_bytes,
            at_once: new.limits.at_once,
            folder: path.to_owned(),
            folder_number: is.number,
            folder_made_ns: made_ns,
        };
        Ok(self.put(&grant_key(peer), &grant)?)
    }

    /// Ends the grant of `peer`, its id in hex or base32. What runs under it stops within a second.
    /// False if none stood.
    pub fn revoke_receiving(&self, peer: &str) -> Result<bool> {
        let _peers = self.alone()?;
        // Grants are stored under the usual spelling only. What is no id has none.
        self.revoke_grant(usual(peer).as_deref().unwrap_or(peer))
    }

    /// What holds for all grants. Fails if there are grants and this is missing
    /// or cannot be read: a pause may be lost with it, and only
    /// [`pause_grants`](Self::pause_grants) stores it anew (G5).
    pub fn grant_settings(&self) -> Result<GrantSettings> {
        let lost = |error: &dyn std::fmt::Display| {
            StateError::new(format!(
                "the settings of all grants are lost ({error}). Turn grants on or off to store them anew"
            ))
        };
        match self.get(SETTINGS).map_err(|error| lost(&error))? {
            Some(settings) => Ok(settings),
            None if self.storage().list(&grant_key(""))?.is_empty() => Ok(GrantSettings::default()),
            None => Err(lost(&"they are missing")),
        }
    }

    /// Changes what holds for all grants, such as the space that stays free.
    pub fn change_grant_settings(&self, change: impl FnOnce(&mut GrantSettings)) -> Result<()> {
        let _peers = self.alone()?;
        let mut settings = self.grant_settings()?;
        change(&mut settings);
        self.put(SETTINGS, &settings)
    }

    /// Pauses all grants, or turns them on. Only ever in answer to a person who
    /// chose that. True if the settings were lost: the others start anew, so
    /// name [`GrantSettings::avoid`] again. Before you turn lost ones on, say
    /// that a pause from before is lost and that every grant will count.
    pub fn pause_grants(&self, paused: bool) -> Result<bool> {
        let _peers = self.alone()?;
        let (settings, lost) = match self.grant_settings() {
            Ok(settings) => (settings, false),
            Err(_) => (GrantSettings::default(), true),
        };
        self.put(SETTINGS, &GrantSettings { paused, ..settings })?;
        Ok(lost)
    }

    /// Every grant that was ever made and not replaced, for the person's list.
    pub fn receive_grants(&self) -> Result<Vec<GrantStatus>> {
        self.grants_at(Around::now)
    }

    fn grants_at<'a>(&self, now: impl FnOnce() -> Around<'a>) -> Result<Vec<GrantStatus>> {
        let _peers = self.alone()?;
        let own = self.grant_folder()?;
        let _only = lock_between_processes(&own)?;
        let settings = self.grant_settings();
        let running = self.running(&own)?;
        let around = now();
        let mut all = Vec::new();
        for key in self.storage().list(&grant_key(""))? {
            let Some(peer) = key.strip_prefix(&grant_key("")) else {
                continue;
            };
            let read = self.read_grant(peer, around.now_ms);
            let status = match (&settings, read, self.paired(peer)) {
                (Ok(settings), Ok((grant, uses)), Ok(paired)) => {
                    let paired = paired.map(|peer| peer.paired_ms);
                    let now = around.now_ms;
                    // A pause last: it must not hide that a grant is revoked.
                    let why = grant.stands(false, paired, uses.last_ms, now);
                    let folder = || open_granted(&grant, &around, &own, &settings.avoid).err();
                    let paused = || settings.paused.then_some(WhyAsked::Paused);
                    GrantStatus {
                        peer: peer.to_owned(),
                        not_now: why.or_else(folder).or_else(paused),
                        details: Some(GrantDetails {
                            routes: grant.routes,
                            limits: grant.limits(),
                            folder: grant.folder.into(),
                            until: grant.ends,
                            made_ms: grant.made_ms,
                            last_use_ms: Some(uses.last_ms).filter(|ms| *ms != 0),
                            deliveries: uses.uses.len() as u64,
                            bytes: uses.bytes(),
                            running: running.iter().filter(|one| one.peer == peer).count(),
                        }),
                    }
                }
                _ => GrantStatus {
                    peer: peer.to_owned(),
                    not_now: Some(WhyAsked::Unreadable),
                    details: None,
                },
            };
            all.push(status);
        }
        Ok(all)
    }

    /// Whether a grant covers `offer` (G3). If one does, its use is counted and
    /// on disk, and the offer may be accepted.
    pub(crate) fn charge_grant(&self, offer: &Offered) -> Decision {
        self.charge_at(offer, Around::now)
    }

    fn charge_at<'a>(&self, offer: &Offered, now: impl FnOnce() -> Around<'a>) -> Decision {
        let (true, Some(paired)) = (offer.by_pairing, offer.paired) else {
            return Decision::Without;
        };
        match self.storage().load(&grant_key(&paired.peer)) {
            Ok(None) => Decision::Without,
            Ok(Some(_)) => match self.charge(offer, paired, now) {
                Ok(Ok(covered)) => Decision::Cover(Box::new(covered)),
                Ok(Err(why)) => Decision::Ask(why),
                Err(_) => Decision::Ask(WhyAsked::Unreadable),
            },
            Err(_) => Decision::Ask(WhyAsked::Unreadable),
        }
    }

    /// One step for every process: what is checked here is still so when the
    /// use is written.
    fn charge<'a>(
        &self,
        offer: &Offered,
        paired: &PairedPeer,
        now: impl FnOnce() -> Around<'a>,
    ) -> Result<std::result::Result<Covered, WhyAsked>> {
        let peer = &paired.peer;
        let _peers = self.alone()?;
        let own = self.grant_folder()?;
        let _only = lock_between_processes(&own)?;
        // Not before: another delivery may have been counted while this one waited.
        let around = &now();
        let now = around.now_ms;
        let settings = self.grant_settings()?;
        let (grant, mut uses) = self.read_grant(peer, now)?;
        let still_paired = self.paired(peer)?.map(|now| now.paired_ms);
        let still_paired = still_paired.filter(|ms| *ms == paired.paired_ms);
        if let Some(why) = grant.stands(settings.paused, still_paired, uses.last_ms, now) {
            return Ok(Err(why));
        }

        if offer.record.is_some_and(|record| !record.by_grant) {
            return Ok(Err(WhyAsked::AskedBefore));
        }
        let mut bytes = 0u64;
        let mut largest = 0;
        for item in offer.items {
            let plain = item.kind == ItemKind::File
                && !item.exec
                && item.link.is_none()
                && item.text.is_none()
                && item.text_intent.is_none();
            let (true, Some(size)) = (plain, item.size) else {
                return Ok(Err(WhyAsked::Content));
            };
            bytes = bytes.saturating_add(size);
            largest = largest.max(size);
        }
        if offer.items.len() as u64 > grant.files {
            return Ok(Err(WhyAsked::Files));
        }
        if largest > grant.file_size {
            return Ok(Err(WhyAsked::FileSize));
        }
        // Free only if it is the same delivery. An id alone proves nothing: a
        // device could bring something else under it each time.
        let mut counted = uses.uses.iter();
        let counted = counted.any(|one| one.every && one.delivery == offer.delivery);
        let same = offer
            .record
            .is_some_and(|record| record.matches(offer.items));
        if !(counted && same) {
            if uses.uses.len() as u64 >= grant.daily_deliveries {
                return Ok(Err(WhyAsked::DailyDeliveries));
            }
            if uses.bytes().saturating_add(bytes) > grant.daily_bytes {
                return Ok(Err(WhyAsked::DailyBytes));
            }
        }

        let running = self.running(&own)?;
        let mut ours = running.iter().filter(|one| one.peer == *peer);
        if ours.clone().count() as u64 >= grant.at_once
            || ours.any(|one| one.delivery == offer.delivery)
        {
            return Ok(Err(WhyAsked::AtOnce));
        }
        let (folder, drive, path) = match open_granted(&grant, around, &own, &settings.avoid) {
            Ok(opened) => opened,
            Err(why) => return Ok(Err(why)),
        };
        let ours = Running {
            peer: peer.clone(),
            delivery: offer.delivery.to_owned(),
            bytes,
            drive,
        };
        let still = (offer.still_to_write)(&path);
        if !ours.fits(&running, still, settings.stay_free, (around.free)(&path)) {
            return Ok(Err(WhyAsked::FreeSpace));
        }
        if grant.routes == Routes::Local && !offer.local {
            return Ok(Err(WhyAsked::NotLocal));
        }

        let slot = self.take_slot(&own, &ours)?;
        let used = (!(counted && same)).then(|| Use {
            delivery: offer.delivery.to_owned(),
            at_ms: now,
            bytes,
            // A retry may name some of the items only (§9.4).
            every: offer
                .record
                .is_none_or(|record| record.holds(offer.items.len())),
        });
        if let Some(used) = &used {
            uses.last_ms = now;
            uses.uses.push(used.clone());
            self.put(&uses_key(peer), &uses)?;
        }
        Ok(Ok(Covered {
            peer: peer.clone(),
            grant,
            used,
            folder: Arc::new(folder),
            path,
            running: ours,
            _slot: slot,
        }))
    }

    /// Gives the use back, if no `accept` was sent.
    pub(crate) fn give_back(&self, covered: &Covered) -> Result<()> {
        let Some(used) = &covered.used else {
            return Ok(());
        };
        let _peers = self.alone()?;
        let _only = lock_between_processes(&self.grant_folder()?)?;
        let key = uses_key(&covered.peer);
        let mut uses = self.get::<Uses>(&key)?.ok_or_else(no_uses)?;
        if let Some(at) = uses.uses.iter().position(|one| one == used) {
            uses.uses.remove(at);
            self.put(&key, &uses)?;
        }
        Ok(())
    }

    /// The last look before `accept`: the rows of G3 that can have changed since
    /// [`charge_grant`](Self::charge_grant), in their order (G6).
    pub(crate) fn grant_again(
        &self,
        covered: &Covered,
        still_to_write: &dyn Fn(&Path) -> u64,
        local: impl FnOnce() -> bool,
    ) -> Option<WhyAsked> {
        let look = self.again_at(covered, still_to_write, local, Around::now);
        look.unwrap_or(Some(WhyAsked::Unreadable))
    }

    fn again_at<'a>(
        &self,
        covered: &Covered,
        still_to_write: &dyn Fn(&Path) -> u64,
        local: impl FnOnce() -> bool,
        now: impl FnOnce() -> Around<'a>,
    ) -> Result<Option<WhyAsked>> {
        let _peers = self.alone()?;
        let own = self.grant_folder()?;
        let _only = lock_between_processes(&own)?;
        let settings = self.grant_settings()?;
        // The grant can end and the path can change while we wait for the locks.
        let around = now();
        let (grant, uses) = self.read_grant(&covered.peer, around.now_ms)?;
        let paired = self.paired(&covered.peer)?.map(|peer| peer.paired_ms);
        let why = grant.stands(settings.paused, paired, uses.last_ms, around.now_ms);
        // Another grant, which this offer was not checked against.
        let replaced = (grant.id != covered.grant.id).then_some(WhyAsked::Revoked);
        if let Some(why) = why.or(replaced) {
            return Ok(Some(why));
        }
        if let Err(why) = open_granted(&grant, &around, &own, &settings.avoid) {
            return Ok(Some(why));
        }
        let running = self.running(&own)?;
        // A write that leaves the budget has already taken its space on disk.
        let still = still_to_write(&covered.path);
        let free = (around.free)(&covered.path);
        if !covered
            .running
            .fits(&running, still, settings.stay_free, free)
        {
            return Ok(Some(WhyAsked::FreeSpace));
        }
        Ok((covered.local_only() && !local()).then_some(WhyAsked::NotLocal))
    }

    /// Why what `covered` runs on does not stand any more (G6).
    pub(crate) fn grant_gone(&self, covered: &Covered) -> Option<WhyAsked> {
        self.gone_at(covered, crate::now_ms)
    }

    fn gone_at(&self, covered: &Covered, now: impl FnOnce() -> u64) -> Option<WhyAsked> {
        let look = || -> Result<_> {
            let _peers = self.alone()?;
            let _only = lock_between_processes(&self.grant_folder()?)?;
            let paused = self.grant_settings()?.paused;
            let now = now();
            let (grant, _) = self.read_grant(&covered.peer, now)?;
            let paired = self.paired(&covered.peer)?.map(|peer| peer.paired_ms);
            // Replaced by another one, which this delivery was not checked against.
            let replaced = (grant.id != covered.grant.id).then_some(WhyAsked::Revoked);
            // The clock was looked at when it was counted, and does not stop it (G6).
            let now = now.max(grant.made_ms);
            Ok(grant.stands(paused, paired, 0, now).or(replaced))
        };
        look().unwrap_or(Some(WhyAsked::Unreadable))
    }

    /// The grant and what was used of it. Notes an end that has passed, which is
    /// all that receiving ever writes in the grant. Only under the lock.
    fn read_grant(&self, peer: &str, now: u64) -> Result<(Grant, Uses)> {
        let missing = || StateError::new("no grant");
        let mut grant = self.get::<Grant>(&grant_key(peer))?.ok_or_else(missing)?;
        if grant.v != 1 {
            return Err(StateError::new("a grant of a newer program"));
        }
        if !grant.ended && grant.ends.is_over(now) {
            grant.ended = true;
            self.put(&grant_key(peer), &grant)?;
        }
        let mut uses = self.get::<Uses>(&uses_key(peer))?.ok_or_else(no_uses)?;
        uses.count(now);
        Ok((grant, uses))
    }

    fn grant_folder(&self) -> Result<PathBuf> {
        let none = || StateError::new("this store cannot lock out other processes");
        self.storage().directory().ok_or_else(none)
    }

    /// Every delivery that runs under a grant, in any process. Only under the
    /// lock.
    fn running(&self, own: &Path) -> Result<Vec<Running>> {
        let mut all = Vec::new();
        for key in self.storage().list(RUNNING)? {
            if slot(own, &key)?.is_some() {
                // Nobody holds it any more.
                self.storage().remove(&key)?;
            } else if let Some(running) = self.get(&key)? {
                all.push(running);
            }
        }
        Ok(all)
    }

    fn take_slot(&self, own: &Path, running: &Running) -> Result<File> {
        let mut n = 0u64;
        loop {
            let key = format!("{RUNNING}{}-{n}", running.peer);
            if let Some(held) = slot(own, &key)? {
                self.put(&key, running)?;
                return Ok(held);
            }
            n += 1;
        }
    }
}

fn uses_key(peer: &str) -> String {
    format!("granted-{peer}")
}

fn no_uses() -> StateError {
    StateError::new("the uses of a grant are missing")
}

/// Keeps every other process out, or fails. [`Storage::exclusive`] says yes
/// also on a drive without locks, which is not enough here (G5).
///
/// shortcut: a network drive may take a lock for this computer alone and not
/// say so; refuse such drives if somebody keeps a store on one.
///
/// [`Storage::exclusive`]: crate::state::Storage::exclusive
fn lock_between_processes(own: &Path) -> Result<File> {
    let file = lock_file_in(own, "grants.lock")?;
    file.lock().map_err(StateError::new)?;
    Ok(file)
}

/// The folder of `grant`, held open, with its drive and its path now. Makes
/// nothing (G7).
fn open_granted(
    grant: &Grant,
    around: &Around,
    own: &Path,
    avoid: &[PathBuf],
) -> std::result::Result<(Dir, u64, PathBuf), WhyAsked> {
    let open = || -> std::io::Result<_> {
        let path = Path::new(&grant.folder);
        let dir = Dir::open_itself(path)?;
        let is = dir.identity()?;
        let same = is.number == grant.folder_number && is.made_ns == Some(grant.folder_made_ns);
        // A folder above it may have become a link since.
        let path = path.canonicalize()?;
        let still = Dir::open(&path)?.identity()? == is;
        let fine = same && still && refused(&path, &around.homes, own, avoid)?.is_none();
        Ok(fine.then_some((dir, is.drive, path)))
    };
    open().ok().flatten().ok_or(WhyAsked::Folder)
}

/// Whether a grant may not reach `folder`, which is resolved. Compares what the
/// folders are and not their names, as one folder can have several (G7).
fn refused(
    folder: &Path,
    homes: &[PathBuf],
    own: &Path,
    avoid: &[PathBuf],
) -> std::io::Result<Option<Refusal>> {
    // Each is opened once: several lists below share the upper ones.
    let mut known: HashMap<PathBuf, Identity> = HashMap::new();
    let mut chain = |path: &Path| -> std::io::Result<Vec<Identity>> {
        path.ancestors()
            .map(|at| {
                if let Some(is) = known.get(at) {
                    return Ok(is.clone());
                }
                let is = Dir::open(at)?.identity()?;
                known.insert(at.to_owned(), is.clone());
                Ok(is)
            })
            .collect()
    };
    let ours = chain(folder)?;
    let [is, parent, ..] = &ours[..] else {
        return Ok(Some(Refusal::Root));
    };
    if is.drive != parent.drive {
        return Ok(Some(Refusal::Root));
    }
    // One that is not there is no folder that this could be.
    let mut above_homes = Vec::new();
    for home in homes {
        match home.canonicalize() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            home => above_homes.push(chain(&home?)?),
        }
    }
    if above_homes.is_empty() {
        return Ok(Some(Refusal::NoHome));
    }
    if above_homes.iter().any(|home| home.contains(is)) {
        return Ok(Some(Refusal::Home));
    }
    for private in std::iter::once(own).chain(avoid.iter().map(PathBuf::as_path)) {
        let private = match private.canonicalize() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            path => chain(&path?)?,
        };
        if private.contains(is) || private.first().is_some_and(|own| ours.contains(own)) {
            return Ok(Some(Refusal::State));
        }
    }
    let system = if cfg!(windows) {
        Some("appdata")
    } else if cfg!(target_vendor = "apple") {
        Some("library")
    } else {
        None
    };
    let settings = above_homes.iter().any(|home| {
        let Some(depth) = ours.iter().position(|at| home.first() == Some(at)) else {
            return false;
        };
        // The names below home, the last one first.
        let names = folder.ancestors().take(depth);
        let names: Vec<_> = names
            .filter_map(|at| Some(at.file_name()?.to_string_lossy().to_lowercase()))
            .collect();
        names.iter().any(|name| name.starts_with('.'))
            || system.is_some_and(|system| names.last().is_some_and(|first| first == system))
    });
    Ok(settings.then_some(Refusal::Settings))
}

#[cfg(test)]
mod tests;
