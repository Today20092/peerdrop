//! `progress`: what each side tells the other of its work, as advice (§6.6).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use n0_future::time::Instant;
use serde::{Deserialize, Serialize};

use super::Message;
use super::frame::{code, optional_objects};
use crate::state::lock;
use crate::wire::{MAX_INTEGER, valid_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Progress {
    pub transfer_id: String,
    #[serde(
        default,
        deserialize_with = "optional_objects",
        skip_serializing_if = "Option::is_none"
    )]
    pub items: Option<Vec<ProgressItem>>,
    /// In place of `items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Waiting>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Waiting {
    /// A person is being asked.
    #[serde(rename = "waiting_consent")]
    Consent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProgressItem {
    pub id: String,
    #[serde(deserialize_with = "code")]
    pub phase: Phase,
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_verified: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Phase {
    VerifyingExisting,
    Committing,
    Paused,
    /// Also what a phase this version does not know reads as.
    #[serde(other)]
    Transferring,
}

impl Progress {
    pub(crate) fn valid(&self) -> bool {
        let item = |i: &ProgressItem| {
            valid_id(&i.id)
                && i.bytes_done <= MAX_INTEGER
                && i.bytes_verified.is_none_or(|n| n <= MAX_INTEGER)
        };
        let items = self.items.as_ref();
        valid_id(&self.transfer_id)
            && (items.is_some() != self.phase.is_some())
            && items.is_none_or(|all| (1..=64).contains(&all.len()) && all.iter().all(item))
    }
}

/// At most 4 messages a second for a transfer (§6.6).
const EVERY: Duration = Duration::from_millis(250);

/// What this side has to tell about its items: only those that changed since
/// it last told.
#[derive(Default)]
pub(crate) struct Board(Mutex<News>);

#[derive(Default)]
struct News {
    transfer_id: String,
    changed: HashMap<String, ProgressItem>,
    told: Option<Instant>,
    /// Grows with every change.
    changes: u64,
}

impl Board {
    pub(crate) fn new(transfer_id: &str) -> Self {
        Self(Mutex::new(News {
            transfer_id: transfer_id.to_owned(),
            ..News::default()
        }))
    }

    /// `verified` bytes of an item were hashed, of the `done` that are here.
    pub(crate) fn hashed(&self, id: &str, done: u64, verified: u64) {
        self.put(id, Phase::VerifyingExisting, done, Some(verified));
    }

    /// `done` bytes of an item are here.
    pub(crate) fn moved(&self, id: &str, done: u64) {
        self.put(id, Phase::Transferring, done, None);
    }

    fn put(&self, id: &str, phase: Phase, bytes_done: u64, bytes_verified: Option<u64>) {
        let mut news = lock(&self.0);
        news.changes += 1;
        // Most reads update a file already waiting for the next report.
        if let Some(item) = news.changed.get_mut(id) {
            item.phase = phase;
            item.bytes_done = bytes_done;
            item.bytes_verified = bytes_verified;
            return;
        }
        let item = ProgressItem {
            id: id.to_owned(),
            phase,
            bytes_done,
            bytes_verified,
        };
        news.changed.insert(item.id.clone(), item);
    }

    /// Nothing more is told of an item that ended.
    pub(crate) fn ended(&self, id: &str) {
        lock(&self.0).changed.remove(id);
    }

    pub(crate) fn changes(&self) -> u64 {
        lock(&self.0).changes
    }

    /// What is new, unless it told something just now.
    pub(crate) fn next(&self) -> Option<Message> {
        let mut news = lock(&self.0);
        if news.changed.is_empty() || news.told.is_some_and(|at| at.elapsed() < EVERY) {
            return None;
        }
        let ids: Vec<_> = news.changed.keys().take(64).cloned().collect();
        let items = ids.iter().filter_map(|id| news.changed.remove(id));
        let items = items.collect();
        news.told = Some(Instant::now());
        Some(Message::Progress(Progress {
            transfer_id: news.transfer_id.clone(),
            items: Some(items),
            phase: None,
        }))
    }
}

/// What the other peer told of its work. Only a number that grows counts, and
/// only up to the item's size, so talk alone moves no deadline.
#[derive(Default)]
pub(crate) struct Told {
    /// Of each item that counts: the most it can say, and what it said.
    items: HashMap<String, (u64, u64)>,
    total: u64,
}

impl Told {
    /// Each item that counts, with its size.
    pub(crate) fn of(items: impl Iterator<Item = (String, Option<u64>)>) -> Self {
        let items = items.map(|(id, size)| (id, (size.unwrap_or(MAX_INTEGER), 0)));
        Self {
            items: items.collect(),
            total: 0,
        }
    }

    /// Whether it says of any item more than before.
    pub(crate) fn hear(&mut self, progress: &Progress) -> bool {
        let before = self.total;
        for item in progress.items.iter().flatten() {
            let Some((most, said)) = self.items.get_mut(&item.id) else {
                continue;
            };
            let now = match item.phase {
                Phase::VerifyingExisting => item.bytes_verified.unwrap_or(0),
                _ => item.bytes_done,
            };
            let more = now.min(*most).saturating_sub(*said);
            *said += more;
            self.total += more;
        }
        self.total > before
    }

    /// Nothing that is said of this item counts any more.
    pub(crate) fn forget(&mut self, id: &str) {
        self.items.remove(id);
    }

    /// All that it said, which only grows. 0 from a peer that tells nothing.
    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn heard(board: &Board) -> Option<Vec<ProgressItem>> {
        board.next().map(|message| match message {
            Message::Progress(progress) => {
                assert!(progress.valid());
                progress.items.unwrap()
            }
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn a_large_tree_is_told_of_four_times_a_second_at_most() {
        let board = Board::new("t");
        let start = Instant::now();
        let mut messages = 0;
        let mut n = 0u64;
        while start.elapsed() < Duration::from_millis(1100) {
            for item in 0..1000 {
                board.moved(&item.to_string(), n);
            }
            n += 1;
            messages += usize::from(heard(&board).is_some_and(|items| items.len() == 64));
        }
        assert!((2..=5).contains(&messages), "{messages} in 1.1 s");
    }

    #[test]
    fn only_what_changed_and_still_runs_is_told() {
        let board = Board::new("t");
        board.moved("1", 1);
        board.moved("2", 1);
        board.ended("2");
        assert_eq!(heard(&board).unwrap().len(), 1);
        std::thread::sleep(EVERY);
        assert_eq!(heard(&board), None, "nothing changed");
    }

    #[test]
    fn only_growing_numbers_within_the_item_count() {
        let mut told = Told::of([("1".to_owned(), Some(10))].into_iter());
        let mut say = |id: &str, verified| {
            let board = Board::new("t");
            board.hashed(id, 10, verified);
            let Some(Message::Progress(progress)) = board.next() else {
                panic!("nothing told");
            };
            told.hear(&progress)
        };
        assert!(say("1", 4));
        assert!(!say("1", 4) && !say("1", 3), "no more than before");
        assert!(say("1", 11));
        assert!(!say("1", 12), "more than there is");
        assert!(!say("9", 5), "another item");
        assert_eq!(told.total(), 10);
    }
}
