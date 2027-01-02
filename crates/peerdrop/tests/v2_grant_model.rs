//! Model tests for receive grants: random steps against a small model of what
//! the receiver owes each offer. The rules are in
//! docs/protocol/extensions/receive-grants.md, "What the random tests check".
#![cfg(all(debug_assertions, feature = "unstable-receive-grants"))]
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use common::{Receiver, SOON, files_in, on_the_lan, profile, until};
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, Storage};
use peerdrop::v2::grants::{NewGrant, ReceiveLimits, Routes, Until, WhyAsked};
use peerdrop::v2::{PathKind, see_paths_as};
use peerdrop::wire::DeclineReason;
use peerdrop::{Canceller, Node, SendOptions, Source, SourceReader, from_paths};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use serde_json::Value;

/// A delivery is two files of half this size.
const SIZE: u64 = 1000;
const HOUR: i64 = 3_600_000;

/// Deliveries and bytes in 24 hours, bytes of one file, and hours until the end.
const KINDS: [(u64, u64, u64, Option<i64>); 6] = [
    (20, 20 * SIZE, SIZE, None),
    (1, 20 * SIZE, SIZE, None),
    (2, 20 * SIZE, SIZE, None),
    (20, 2 * SIZE + 1, SIZE, None),
    (20, 20 * SIZE, SIZE, Some(10)),
    (20, 20 * SIZE, SIZE / 2 - 1, None),
];

/// Hours that the clock moves. No sum of them meets a limit to the second.
const JUMPS: [i64; 3] = [7, 25, -7];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Grant,
    Revoke,
    Pause,
    Resume,
    Unpair,
    /// By a program that knows no grants: it leaves them as they are. Half the
    /// time the device is paired again at once.
    UnpairOld,
    Pair,
    Offer,
    /// The person says no, if asked.
    Refuse,
    /// It breaks off after the yes, and nothing is saved.
    Break,
    /// A retry that names the first file only, and breaks off too.
    Part,
    /// It breaks off, and a day later two retries follow: one that names the
    /// first file only, and one that names both.
    NextDay,
    Two,
    /// It breaks off twice, with all grants paused in between, and comes again:
    /// a person said yes to what a grant began.
    TakenOver,
    /// No local path is open.
    Away,
    /// The person revokes the grant between the count and `accept`.
    Late,
    /// The process dies between the count and `accept`.
    Crash,
    /// Two offers at the same time, one to each process.
    Both,
    /// Another offer comes while a delivery runs in the other process, and the
    /// grant lets one run at once. Half the time that process is killed then.
    Busy,
    /// The records of deliveries are too old and dropped.
    Forget,
    Swap,
    Clock,
    Restart,
}

const WEIGHTS: [(Op, u32); 23] = [
    (Op::Grant, 9),
    (Op::Revoke, 2),
    (Op::Pause, 2),
    (Op::Resume, 4),
    (Op::Unpair, 1),
    (Op::UnpairOld, 2),
    (Op::Pair, 10),
    (Op::Offer, 12),
    (Op::Refuse, 3),
    (Op::Break, 16),
    (Op::Part, 4),
    (Op::NextDay, 3),
    (Op::Two, 4),
    (Op::TakenOver, 3),
    (Op::Away, 1),
    (Op::Late, 3),
    (Op::Crash, 2),
    (Op::Both, 6),
    (Op::Busy, 3),
    (Op::Forget, 2),
    (Op::Swap, 2),
    (Op::Clock, 5),
    (Op::Restart, 2),
];

/// What the person gave a device, in hours of the model.
struct Given {
    kind: usize,
    routes: Routes,
    pairing: u64,
    made: i64,
    ended: bool,
    revoked: bool,
    folder: usize,
}

#[derive(Default)]
struct Device {
    /// When it was paired.
    paired: Option<u64>,
    grant: Option<Given>,
    last: Option<i64>,
    uses: Vec<Used>,
}

#[derive(Clone, Copy)]
struct Used {
    at: i64,
    delivery: usize,
    /// Of its two files.
    files: u64,
}

/// What the receiver remembers of a delivery.
#[derive(Clone, Copy)]
struct Known {
    by_grant: bool,
    saved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expected {
    /// The person is asked, and hears why if there is a grant.
    Asked(Option<WhyAsked>),
    Covered {
        free: bool,
    },
    /// It is here already.
    Here,
    /// The person ended the pairing (§11.3).
    Refused,
}

type R = Result<(), String>;

struct Model {
    /// Two processes on one store.
    receivers: [Option<Receiver>; 2],
    /// The process that does this step, for the person and for a sender.
    at: usize,
    senders: Vec<Node>,
    devices: [Device; 2],
    known: HashMap<(usize, usize), Known>,
    /// Saved files, by the folder that was there.
    files: Vec<(usize, String)>,
    /// Deliveries that were saved in a folder that is gone.
    retired: HashSet<(usize, usize)>,
    folder: usize,
    paused: bool,
    hours: i64,
    pairings: u64,
    fresh: usize,
    trace: Vec<String>,
}

/// Keeps every node of this process on loopback.
fn runtime() -> tokio::runtime::Runtime {
    peerdrop::force_loopback();
    // On Windows a temporary folder is among the settings of the real one.
    peerdrop::v2::grants::see_home_as(env!("CARGO_TARGET_TMPDIR").into());
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

async fn open_senders() -> Vec<Node> {
    vec![
        common::node(Some([8; 32])).await,
        common::node(Some([9; 32])).await,
    ]
}

fn content(device: usize, delivery: usize, file: u64) -> String {
    let what = format!("{device} {delivery} {file} ");
    what.chars().cycle().take(SIZE as usize / 2).collect()
}

/// A file that never gives a byte.
struct Never;

impl tokio::io::AsyncRead for Never {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Pending
    }
}

/// Whether it arrived, and what the receiver said if it refused.
async fn send(
    sender: Node,
    link: Link,
    device: usize,
    delivery: usize,
    files: u64,
    stuck: bool,
) -> (bool, Option<DeclineReason>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = (0..files).map(|file| {
        let path = dir.path().join(format!("file-{file}"));
        std::fs::write(&path, content(device, delivery, file)).unwrap();
        path
    });
    let mut items = from_paths(&paths.collect::<Vec<_>>()).unwrap().items;
    // The same files each time, as far as a receiver can tell.
    for one in &mut items {
        one.item.modified_ms = Some(1_000);
        if stuck {
            one.source = Some(Source::new(|| {
                Box::pin(async {
                    let reader: SourceReader = Box::pin(Never);
                    Ok(reader)
                })
            }));
        }
    }
    let options = SendOptions {
        delivery_id: Some(format!("d{delivery}")),
        ..SendOptions::default()
    };
    let Ok(session) = sender.connect_v2(&link, SOON, Some(&profile())).await else {
        return (false, None);
    };
    match session.send(items, None, options).await {
        Ok(report) => (report.arrived(), report.declined),
        Err(_) => (false, None),
    }
}

impl Model {
    async fn new() -> Self {
        let receiver = Receiver::start(true).await;
        std::fs::create_dir_all(&receiver.host.inbox).unwrap();
        let roomy = |all: &mut peerdrop::v2::grants::GrantSettings| all.stay_free = 0;
        receiver.host.state.change_grant_settings(roomy).unwrap();
        receiver.host.grants.store(true, SeqCst);
        let second = receiver.beside().await;
        second.host.grants.store(true, SeqCst);
        let mut model = Self {
            receivers: [Some(receiver), Some(second)],
            at: 0,
            senders: open_senders().await,
            devices: Default::default(),
            known: HashMap::new(),
            files: Vec::new(),
            retired: HashSet::new(),
            folder: 0,
            paused: false,
            hours: 0,
            pairings: 0,
            fresh: 100,
            trace: Vec::new(),
        };
        model.pair(0);
        model.pair(1);
        // Most steps need one.
        model.grant(0, 0);
        model.grant(1, 0);
        model
    }

    fn receiver(&self) -> &Receiver {
        self.receivers[self.at].as_ref().unwrap()
    }

    fn store(&self) -> Files {
        Files::open(self.receiver().home().join("state")).unwrap()
    }

    fn fail(&self, rule: &str, message: &str) -> String {
        format!("{rule}: {message}; steps={:?}", self.trace)
    }

    fn pair(&mut self, device: usize) {
        if self.devices[device].paired.is_some() {
            return;
        }
        self.pairings += 1;
        let link = Link::new(self.senders[device].id(), Mode::Push);
        let state = &self.receiver().host.state;
        let label = format!("Phone {device}");
        state.import_paired(link, &label, self.pairings).unwrap();
        self.devices[device].paired = Some(self.pairings);
    }

    fn grant(&mut self, device: usize, kind: usize) {
        self.grant_with(
            device,
            kind,
            ReceiveLimits::default().at_once,
            Routes::Local,
        );
    }

    fn grant_with(&mut self, device: usize, kind: usize, at_once: u64, routes: Routes) {
        let (daily_deliveries, daily_bytes, file_size, hours) = KINDS[kind];
        let now = std::time::SystemTime::now();
        let now = now.duration_since(std::time::UNIX_EPOCH).unwrap();
        let end = |hours: i64| Until::Ms(now.as_millis() as u64 + (hours * HOUR) as u64);
        let new = NewGrant {
            peer: self.senders[device].id(),
            folder: self.receiver().host.inbox.clone(),
            until: hours.map_or(Until::TURNED_OFF, end),
            limits: ReceiveLimits {
                file_size,
                daily_deliveries,
                daily_bytes,
                at_once,
                ..ReceiveLimits::default()
            },
        };
        let made = self.receiver().host.state.grant_receiving_on(&new, routes);
        let (hours, folder) = (self.hours, self.folder);
        let one = &mut self.devices[device];
        let Some(pairing) = one.paired else {
            assert!(made.is_err(), "only a paired device gets one");
            return;
        };
        made.unwrap();
        one.grant = Some(Given {
            kind,
            routes,
            pairing,
            made: hours,
            ended: false,
            revoked: false,
            folder,
        });
        one.last = one.last.map(|last| last.min(hours));
        for used in &mut one.uses {
            used.at = used.at.min(hours);
        }
    }

    fn pause(&mut self, paused: bool) {
        self.paused = paused;
        let state = &self.receiver().host.state;
        let change = |all: &mut peerdrop::v2::grants::GrantSettings| all.paused = paused;
        state.change_grant_settings(change).unwrap();
    }

    /// The uses that still count, and their bytes.
    fn recent(&self, device: usize) -> (Vec<Used>, u64) {
        let uses = self.devices[device].uses.iter().copied();
        let recent: Vec<_> = uses.filter(|used| used.at > self.hours - 24).collect();
        let files: u64 = recent.iter().map(|used| used.files).sum();
        (recent, files * SIZE / 2)
    }

    /// Why the grant covers nothing now, whatever is offered.
    fn stands(&self, device: usize) -> Option<WhyAsked> {
        let paused = self.devices[device].grant.is_some() && self.paused;
        let paused = paused.then_some(WhyAsked::Paused);
        paused.or_else(|| self.ends(device))
    }

    /// The same without the pause of all, which the list shows last (G10).
    fn ends(&self, device: usize) -> Option<WhyAsked> {
        let one = &self.devices[device];
        let grant = one.grant.as_ref()?;
        let rows = [
            (grant.revoked, WhyAsked::Revoked),
            (one.paired != Some(grant.pairing), WhyAsked::PairingEnded),
            (grant.ended, WhyAsked::Ended),
            (
                self.hours < one.last.unwrap_or(grant.made).max(grant.made),
                WhyAsked::Clock,
            ),
        ];
        rows.into_iter().find_map(|(fits, why)| fits.then_some(why))
    }

    /// The model: what the receiver owes this offer.
    fn expected(&self, device: usize, delivery: usize, files: u64) -> Expected {
        if self.devices[device].paired.is_none() {
            return Expected::Refused;
        }
        let known = self.known.get(&(device, delivery));
        if known.is_some_and(|known| known.saved) {
            return Expected::Here;
        }
        let one = &self.devices[device];
        let Some(grant) = &one.grant else {
            return Expected::Asked(None);
        };
        let (deliveries, bytes, file_size, _) = KINDS[grant.kind];
        let (recent, used) = self.recent(device);
        let counted = |used: &Used| used.delivery == delivery && used.files == 2;
        let free = known.is_some() && recent.iter().any(counted);
        let full = recent.len() as u64 >= deliveries;
        let asked = known.is_some_and(|known| !known.by_grant);
        let rows = [
            (asked, WhyAsked::AskedBefore),
            (SIZE / 2 > file_size, WhyAsked::FileSize),
            (!free && full, WhyAsked::DailyDeliveries),
            (
                !free && used + files * SIZE / 2 > bytes,
                WhyAsked::DailyBytes,
            ),
            (grant.folder != self.folder, WhyAsked::Folder),
        ];
        let why = rows.into_iter().find_map(|(fits, why)| fits.then_some(why));
        match self.stands(device).or(why) {
            Some(why) => Expected::Asked(Some(why)),
            None => Expected::Covered { free },
        }
    }

    /// What the model remembers once an offer was answered with a yes.
    fn note(&mut self, slot: (usize, usize), files: u64, expected: Expected, saved: bool) {
        let (device, delivery) = slot;
        if matches!(expected, Expected::Here | Expected::Refused) {
            return;
        }
        if expected == (Expected::Covered { free: false }) {
            self.count(device, delivery, files);
        }
        let by_grant = matches!(expected, Expected::Covered { .. });
        self.known.insert(slot, Known { by_grant, saved });
        if saved {
            let saved = (0..files).map(|file| (self.folder, content(device, delivery, file)));
            self.files.extend(saved);
        }
    }

    fn count(&mut self, device: usize, delivery: usize, files: u64) {
        let hours = self.hours;
        let one = &mut self.devices[device];
        one.uses.retain(|used| used.at > hours - 24);
        one.uses.push(Used {
            at: hours,
            delivery,
            files,
        });
        one.last = Some(hours);
    }

    /// Offers these at the same time, and compares who was asked.
    async fn offer(&mut self, device: usize, deliveries: &[usize], op: Op) -> R {
        let hosts = self.receivers.iter().flatten();
        let hosts: Vec<_> = hosts.map(|one| one.host.clone()).collect();
        for host in &hosts {
            host.offers.lock().unwrap().clear();
            host.granted.lock().unwrap().clear();
            // Time for the other one between the look and the count.
            let slow = (op == Op::Both).then_some(("granted-", Duration::from_millis(150)));
            *host.slow.lock().unwrap() = slow;
        }
        let files = if op == Op::Part { 1 } else { 2 };
        let breaks = matches!(op, Op::Break | Op::Part);
        let anywhere = self.devices[device]
            .grant
            .as_ref()
            .is_some_and(|grant| grant.routes == Routes::Anywhere);
        let mut expected = Vec::new();
        for delivery in deliveries {
            let mut one = self.expected(device, *delivery, files);
            if op == Op::Away && !anywhere && matches!(one, Expected::Covered { .. }) {
                one = Expected::Asked(Some(WhyAsked::NotLocal));
            }
            if op == Op::Busy && matches!(one, Expected::Covered { .. }) {
                one = Expected::Asked(Some(WhyAsked::AtOnce));
            }
            if op == Op::Late && one == (Expected::Covered { free: false }) {
                one = Expected::Asked(Some(WhyAsked::Revoked));
                self.revoke_late(device);
            }
            let asked = matches!(one, Expected::Asked(_));
            if !(op == Op::Refuse && asked) {
                self.note((device, *delivery), files, one, !breaks);
            }
            expected.push(one);
        }
        let no = op == Op::Refuse;
        let answer = no
            .then_some(DeclineReason::UserDeclined)
            .map_or(Ok(()), Err);
        let host = &self.receiver().host;
        for host in if op == Op::Both {
            &hosts[..]
        } else {
            std::slice::from_ref(host)
        } {
            host.answer.send_replace(Some(answer));
            *host.canceller.lock().unwrap() = Canceller::default();
            if breaks {
                host.canceller.lock().unwrap().cancel();
            }
        }
        let id: iroh::EndpointId = self.senders[device].id().parse().unwrap();
        see_paths_as(
            id,
            (anywhere || op == Op::Away).then_some(PathKind::OtherDirect),
        );
        let mut sending = Vec::new();
        for (n, delivery) in deliveries.iter().enumerate() {
            let to = if op == Op::Both { n } else { self.at };
            let link = self.receivers[to].as_ref().unwrap().link(Mode::Push, None);
            let (sender, link) = (self.senders[device].clone(), on_the_lan(link.await));
            sending.push((sender, link, *delivery));
        }
        let sending: Vec<_> = sending
            .into_iter()
            .map(|(sender, link, delivery)| {
                tokio::spawn(send(sender, link, device, delivery, files, false))
            })
            .collect();
        let mut got = Vec::new();
        for one in sending {
            got.push(one.await.unwrap());
        }
        see_paths_as(id, None);

        let (mut asked, mut granted) = (Vec::new(), 0);
        for host in &hosts {
            let offers = host.offers.lock().unwrap();
            asked.extend(offers.iter().map(|offer| offer.not_covered));
            granted += host.granted.lock().unwrap().len();
            *host.slow.lock().unwrap() = None;
        }
        let mut owed = Vec::new();
        for one in &expected {
            if let Expected::Asked(why) = one {
                owed.push(*why);
            }
        }
        let order = |why: &Option<WhyAsked>| format!("{why:?}");
        asked.sort_by_key(order);
        owed.sort_by_key(order);
        let covered = expected.iter();
        let covered = covered.filter(|one| matches!(one, Expected::Covered { .. }));
        if (&asked, granted) != (&owed, covered.count()) {
            let rule = match owed.first().copied().flatten() {
                _ if asked.len() + granted < expected.len() => "else-ask",
                Some(WhyAsked::DailyBytes | WhyAsked::DailyDeliveries) => "limits-hold",
                Some(WhyAsked::Revoked | WhyAsked::Ended) => "ended-stays-ended",
                Some(WhyAsked::AskedBefore) => "asked-stays-asked",
                _ => "only-its-device",
            };
            let what = format!("{expected:?}, but asked {asked:?}, accepted {granted}: {got:?}");
            return Err(self.fail(rule, &what));
        }
        for (one, (arrived, declined)) in expected.iter().zip(&got) {
            let owed = match one {
                Expected::Refused => (false, Some(DeclineReason::Unauthorized)),
                Expected::Here => (true, None),
                Expected::Asked(_) if no => (false, Some(DeclineReason::UserDeclined)),
                _ => (!breaks, None),
            };
            if (*arrived, *declined) != owed {
                let what = format!("{one:?} ended with arrived={arrived} {declined:?}");
                return Err(self.fail("else-ask", &what));
            }
        }
        Ok(())
    }

    /// Right after the count, and before the last look.
    fn revoke_late(&mut self, device: usize) {
        let key = format!("grant-{}", self.senders[device].id());
        let revoke = move |files: &Files| {
            let text = files.load(&key).unwrap().unwrap();
            let mut grant: Value = serde_json::from_str(&text).unwrap();
            grant["revoked"] = true.into();
            files.save(&key, &grant.to_string()).unwrap();
        };
        *self.receiver().host.then.lock().unwrap() = Some(("granted-", Box::new(revoke)));
        let hours = self.hours;
        let one = &mut self.devices[device];
        one.grant.as_mut().unwrap().revoked = true;
        // The use is given back, but not its time.
        one.uses.retain(|used| used.at > hours - 24);
        one.last = Some(hours);
    }

    /// The use is on disk, and the process dies before it says yes.
    async fn crash(&mut self, device: usize, delivery: usize) -> R {
        let host = self.receiver().host.clone();
        host.granted.lock().unwrap().clear();
        *host.canceller.lock().unwrap() = Canceller::default();
        let dead = host.dead.clone();
        let die = move |_: &Files| dead.store(true, SeqCst);
        *host.then.lock().unwrap() = Some(("granted-", Box::new(die)));
        let link = on_the_lan(self.receiver().link(Mode::Push, None).await);
        drop(host);
        let (arrived, _) = send(
            self.senders[device].clone(),
            link,
            device,
            delivery,
            2,
            false,
        )
        .await;
        if arrived {
            return Err(self.fail("limits-hold", "a file came in that was not counted"));
        }
        self.count(device, delivery, 2);
        self.restart().await;
        Ok(())
    }

    /// A delivery runs in one process, and the other one must see that.
    async fn busy(&mut self, device: usize, delivery: usize, kill: bool) -> R {
        let grant = self.devices[device].grant.as_ref();
        let kind = grant.map_or(0, |grant| grant.kind);
        self.grant_with(device, kind, 1, Routes::Local);
        if self.expected(device, delivery, 2) != (Expected::Covered { free: false }) {
            self.grant(device, kind);
            return Ok(());
        }
        let host = self.receiver().host.clone();
        host.granted.lock().unwrap().clear();
        let canceller = Canceller::default();
        *host.canceller.lock().unwrap() = canceller.clone();
        let link = on_the_lan(self.receiver().link(Mode::Push, None).await);
        let sender = self.senders[device].clone();
        let running = tokio::spawn(send(sender, link, device, delivery, 2, true));
        until("it runs", || !host.granted.lock().unwrap().is_empty()).await;
        drop(host);
        self.note(
            (device, delivery),
            2,
            Expected::Covered { free: false },
            false,
        );
        self.at = 1 - self.at;
        self.fresh += 1;
        self.offer(device, &[self.fresh], Op::Busy).await?;
        self.at = 1 - self.at;
        if kill {
            self.restart().await;
        } else {
            canceller.cancel();
        }
        running.await.unwrap();
        self.check().await?;
        self.at = 1 - self.at;
        self.fresh += 1;
        self.offer(device, &[self.fresh], Op::Offer).await?;
        self.check().await?;
        self.grant(device, kind); // or no two of the other steps run at once
        Ok(())
    }

    async fn restart(&mut self) {
        // They would dial the old port too.
        for sender in &self.senders {
            sender.close().await;
        }
        let receiver = self.receivers[self.at].take().unwrap().restart().await;
        receiver.host.grants.store(true, SeqCst);
        self.receivers[self.at] = Some(receiver);
        self.senders = open_senders().await;
    }

    /// As if the clock had moved: everything that is stored moves the other way.
    fn move_clock(&mut self, hours: i64) {
        self.hours += hours;
        let store = self.store();
        let back = |value: &mut Value| {
            if let Some(ms) = value.as_i64().filter(|ms| *ms != 0) {
                *value = (ms - hours * HOUR).into();
            }
        };
        for prefix in ["grant-", "granted-"] {
            for key in store.list(prefix).unwrap() {
                let text = store.load(&key).unwrap().unwrap();
                let mut record: Value = serde_json::from_str(&text).unwrap();
                for field in ["made_ms", "ends", "last_ms"] {
                    record.get_mut(field).map(back);
                }
                let uses = record.get_mut("uses").and_then(Value::as_array_mut);
                for one in uses.into_iter().flatten() {
                    back(&mut one["at_ms"]);
                }
                store.save(&key, &record.to_string()).unwrap();
            }
        }
    }

    /// The list, and every file that came in, are as the model says.
    async fn check(&mut self) -> R {
        let hours = self.hours;
        for one in &mut self.devices {
            let Some(grant) = &mut one.grant else {
                continue;
            };
            let end = KINDS[grant.kind].3;
            grant.ended |= end.is_some_and(|end| grant.made + end <= hours);
        }
        let state = self.receiver().host.state.clone();
        let list = || state.receive_grants().unwrap();
        until("nothing runs", || {
            let details = list().into_iter().flat_map(|one| one.details);
            details.map(|one| one.running).sum::<usize>() == 0
        })
        .await;
        if matches!(self.trace.last(), Some(step) if step.starts_with("Late")) {
            let used: usize = (0..2).map(|device| self.recent(device).0.len()).sum();
            let counted = || {
                let details = list().into_iter().flat_map(|one| one.details);
                details.map(|one| one.deliveries as usize).sum::<usize>()
            };
            until("the use is given back", || counted() == used).await;
        }
        let list = list();
        for (device, one) in self.devices.iter().enumerate() {
            let peer = self.senders[device].id();
            let shown = list.iter().find(|shown| shown.peer == peer);
            let (Some(grant), Some(shown)) = (&one.grant, shown) else {
                if one.grant.is_some() || shown.is_some() {
                    return Err(self.fail("only-its-device", "the list has another device"));
                }
                continue;
            };
            let moved = (grant.folder != self.folder).then_some(WhyAsked::Folder);
            let paused = self.paused.then_some(WhyAsked::Paused);
            let why = self.ends(device).or(moved).or(paused);
            if shown.not_now != why {
                let what = format!("device {device} is {:?}, not {why:?}", shown.not_now);
                return Err(self.fail("ended-stays-ended", &what));
            }
            let details = shown.details.as_ref().unwrap();
            if details.routes != grant.routes {
                return Err(self.fail("only-its-device", "the route changed"));
            }
            let (recent, bytes) = self.recent(device);
            let used = (recent.len() as u64, bytes);
            let shown = (details.deliveries, details.bytes);
            if shown != used {
                let what = format!("device {device} used {shown:?}, not {used:?}");
                return Err(self.fail("limits-hold", &what));
            }
        }
        let home = self.receiver().home();
        let mut here = Vec::new();
        for folder in 0..=self.folder {
            let at = match folder == self.folder {
                true => home.join("inbox"),
                false => home.join(format!("old-{folder}")),
            };
            let files = files_in(&at).into_iter();
            here.extend(files.map(|(_, bytes)| (folder, String::from_utf8(bytes).unwrap())));
        }
        here.sort();
        self.files.sort();
        if here != self.files {
            let what = format!("{} files, not {}", here.len(), self.files.len());
            return Err(self.fail("only-its-device", &what));
        }
        Ok(())
    }

    async fn apply(&mut self, pick: Pick) -> R {
        self.at = pick.at;
        let (op, device) = (pick.op, pick.device);
        let mut delivery = pick.delivery;
        while self.retired.contains(&(device, delivery)) {
            delivery += 2;
        }
        // Few are offered again once they are here, and what needs a count gets one.
        let known = self.known.get(&(device, delivery));
        let here = known.is_some_and(|known| known.saved) && pick.kind > 0;
        if here
            || matches!(
                op,
                Op::Late | Op::Away | Op::Crash | Op::Busy | Op::TakenOver | Op::NextDay
            )
        {
            self.fresh += 1;
            delivery = self.fresh;
        }
        let state = self.receiver().host.state.clone();
        match op {
            Op::Grant => self.grant_with(
                device,
                pick.kind,
                ReceiveLimits::default().at_once,
                pick.routes,
            ),
            Op::Revoke => {
                state.revoke_receiving(&self.senders[device].id()).unwrap();
                if let Some(grant) = &mut self.devices[device].grant {
                    grant.revoked = true;
                }
            }
            Op::Pause | Op::Resume => self.pause(op == Op::Pause),
            Op::TakenOver => {
                self.offer(device, &[delivery], Op::Break).await?;
                self.pause(true);
                self.offer(device, &[delivery], Op::Break).await?;
                self.pause(false);
                self.offer(device, &[delivery], Op::Offer).await?;
            }
            Op::Unpair => {
                let was = self.devices[device].paired.take().is_some();
                assert_eq!(state.unpair(&self.senders[device].id()).unwrap(), was);
                if let Some(grant) = &mut self.devices[device].grant {
                    grant.revoked = true;
                }
            }
            Op::UnpairOld => {
                if self.devices[device].paired.take().is_some() {
                    let (peer, store) = (self.senders[device].id(), self.store());
                    let key = format!("grant-{peer}");
                    let grant = store.load(&key).unwrap();
                    assert!(state.unpair(&peer).unwrap());
                    if let Some(grant) = grant {
                        store.save(&key, &grant).unwrap();
                    }
                    if pick.kind % 2 == 0 {
                        self.pair(device);
                    }
                }
            }
            Op::Pair => self.pair(device),
            Op::Offer | Op::Refuse | Op::Break | Op::Away | Op::Late => {
                self.offer(device, &[delivery], op).await?;
            }
            Op::Part => {
                // Only a delivery that the receiver knows has a part.
                let known = self.known.contains_key(&(device, delivery));
                let op = if known { op } else { Op::Break };
                self.offer(device, &[delivery], op).await?;
            }
            Op::NextDay => {
                self.offer(device, &[delivery], Op::Break).await?;
                self.move_clock(25);
                self.check().await?;
                self.offer(device, &[delivery], Op::Part).await?;
                self.offer(device, &[delivery], Op::Offer).await?;
            }
            Op::Busy => {
                drop(state);
                self.busy(device, delivery, pick.kind % 2 == 0).await?;
            }
            Op::Two | Op::Both => {
                if op == Op::Both && pick.kind > 2 {
                    // One use is left, so that the two meet there.
                    self.pause(false);
                    self.grant(device, 1);
                    self.move_clock(25);
                }
                self.fresh += 2;
                let two = [self.fresh - 1, self.fresh];
                self.offer(device, &two, op).await?;
            }
            Op::Crash => {
                drop(state);
                if self.expected(device, delivery, 2) == (Expected::Covered { free: false }) {
                    self.crash(device, delivery).await?;
                } else {
                    self.offer(device, &[delivery], Op::Offer).await?;
                }
            }
            Op::Forget => {
                let store = self.store();
                for key in store.list("got-").unwrap() {
                    store.remove(&key).unwrap();
                }
                self.known.clear();
            }
            Op::Swap => {
                let inbox = self.receiver().host.inbox.clone();
                let old = self.receiver().home().join(format!("old-{}", self.folder));
                // Windows waits until nothing has it open.
                until("the folder moves", || std::fs::rename(&inbox, &old).is_ok()).await;
                std::fs::create_dir(&inbox).unwrap();
                self.folder += 1;
                let saved = self.known.iter().filter(|(_, known)| known.saved);
                self.retired.extend(saved.map(|(slot, _)| *slot));
            }
            Op::Clock => self.move_clock(JUMPS[pick.kind % JUMPS.len()]),
            Op::Restart => {
                drop(state);
                self.restart().await;
            }
        }
        self.check().await
    }

    async fn step(&mut self, pick: Pick) -> R {
        self.trace.push(format!("{pick:?}"));
        match tokio::time::timeout(Duration::from_secs(40), self.apply(pick)).await {
            Ok(done) => done,
            Err(_) => Err(self.fail("else-ask", "this step never ended")),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Pick {
    op: Op,
    routes: Routes,
    device: usize,
    delivery: usize,
    kind: usize,
    at: usize,
}

/// `long`: also the steps that wait 6 s each. `v2_grants.rs` has one too.
fn picks(steps: usize, long: bool) -> impl Strategy<Value = Vec<Pick>> {
    let ops = WEIGHTS
        .into_iter()
        .filter(|(op, _)| long || *op != Op::Away);
    let ops = ops.map(|(op, weight)| (weight, Just(op)));
    let op = proptest::strategy::Union::new_weighted(ops.collect());
    // The first device more often, so that its steps meet.
    let device = prop_oneof![3 => Just(0usize), 1 => Just(1usize)];
    let routes = prop_oneof![Just(Routes::Local), Just(Routes::Anywhere)];
    let pick = (op, device, 0..2usize, 0..KINDS.len(), 0..2usize, routes);
    let pick = pick.prop_map(|(op, device, delivery, kind, at, routes)| Pick {
        op,
        routes,
        device,
        delivery,
        kind,
        at,
    });
    prop::collection::vec(pick, 1..steps)
}

async fn run_case(picks: Vec<Pick>) -> R {
    let mut model = Model::new().await;
    let mut result = Ok(());
    for pick in picks {
        result = model.step(pick).await;
        if result.is_err() {
            break;
        }
    }
    for sender in &model.senders {
        sender.close().await;
    }
    for receiver in model.receivers.iter().flatten() {
        receiver.node.close().await;
    }
    result
}

fn search(seed: u64, cases: u32, steps: usize, long: bool) {
    let runtime = runtime();
    let config = ProptestConfig {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        // A step that never ends is slow to repeat.
        max_shrink_time: 60_000,
        ..ProptestConfig::default()
    };
    TestRunner::new(config)
        .run(&picks(steps, long), |picks| {
            runtime
                .block_on(run_case(picks))
                .map_err(TestCaseError::fail)
        })
        .unwrap_or_else(|error| panic!("GRANT_MODEL_SEED={seed}: {error}"));
}

#[test]
fn skipped_busy_restores_the_limit() {
    runtime().block_on(async {
        let mut model = Model::new().await;
        model.pause(true);
        model.busy(0, 0, false).await.unwrap();
        let grants = model.receiver().host.state.receive_grants().unwrap();
        assert_eq!(grants.len(), 2);
        for grant in grants {
            assert_eq!(
                grant.details.unwrap().limits.at_once,
                ReceiveLimits::default().at_once
            );
        }
    });
}

#[test]
fn grant_model() {
    search(181, 15, 40, false);
}

/// Rounds with the seeds from `GRANT_MODEL_SEED` up, for `GRANT_MODEL_SECONDS`
/// (one round without it). It ends by itself, so that a timeout is a failure.
#[test]
#[ignore = "long random search"]
fn grant_model_long() {
    let number = |name| std::env::var(name).map_or(0, |v| v.parse::<u64>().expect(name));
    let end = std::time::Instant::now() + Duration::from_secs(number("GRANT_MODEL_SECONDS"));
    for seed in number("GRANT_MODEL_SEED").. {
        eprintln!("GRANT_MODEL_SEED={seed}");
        search(seed, 30, 80, true);
        if std::time::Instant::now() >= end {
            break;
        }
    }
}
