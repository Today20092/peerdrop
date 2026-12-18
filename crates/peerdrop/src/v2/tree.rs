//! The hash tree over a file's chunk groups (§7.5): who checks a range, who
//! sends one, and who looks at a file on disk all walk it the same way. Pure:
//! nothing here does I/O, and memory grows with the tree's depth only.
//!
//! `tests/v2_bao.rs` holds it against the `bao-tree` crate, whose encoding
//! this is. The crate reads its input by blocking, which an async stream and a
//! browser can't.
//!
//! An **outboard** is every hash pair of a file, each at its place in the
//! order in which the whole file would be sent. Like the pairs, it has no
//! header. A pair that was never written reads as zeros, which fit no hash.

use blake3::Hash;
use blake3::hazmat::{HasherExt, Mode, merge_subtrees_non_root, merge_subtrees_root};

use super::ranges::{GROUP, GroupRange, groups};

/// The bytes of a pair.
pub const PAIR: usize = 64;

/// The bytes of a file's outboard.
#[must_use]
pub fn outboard_len(size: u64) -> u64 {
    (groups(size) - 1) * PAIR as u64
}

/// The groups in the left half of `groups`, which are 2 or more.
fn left(groups: u64) -> u64 {
    groups.next_power_of_two() / 2
}

fn merge(left: &Hash, right: &Hash, root: bool) -> Hash {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if root {
        merge_subtrees_root(left, right, Mode::Hash)
    } else {
        merge_subtrees_non_root(left, right, Mode::Hash).into()
    }
}

/// The hash of chunk group `start`, `root` if the file has no other.
fn hash_group(start: u64, bytes: &[u8], root: bool) -> Hash {
    let mut hasher = subtree(start);
    hasher.update(bytes);
    finish(&hasher, root)
}

/// Hashes the bytes of a part of the tree that starts at group `start`, as
/// the pair above it sees them. [`finish`] gives the hash.
#[must_use]
pub fn subtree(start: u64) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.set_input_offset(start * GROUP);
    hasher
}

/// The hash of what [`subtree`] took, `root` if it is the whole file.
#[must_use]
pub fn finish(hasher: &blake3::Hasher, root: bool) -> Hash {
    if root {
        hasher.finalize()
    } else {
        hasher.finalize_non_root().into()
    }
}

/// A part of the tree: one chunk group, or a pair and what is below it.
#[derive(Debug, Clone, Copy)]
struct Node {
    start: u64,
    groups: u64,
    /// The place of its pair in the outboard, counted in pairs.
    at: u64,
    hash: Hash,
}

/// What a [`Walk`] wants to see next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// 64 bytes, which the outboard has from this byte on.
    Pair(u64),
    /// These bytes of the file.
    Group { offset: u64, len: usize },
}

impl Part {
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Pair(_) => PAIR,
            Self::Group { len, .. } => *len,
        }
    }

    /// Only of a file without bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What a [`Walk`] was shown is not what the root stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Differs;

/// Goes over the parts of a range in stream order, and checks each one against
/// the root.
#[derive(Debug)]
pub struct Walk {
    size: u64,
    range: GroupRange,
    /// What is left, the next part last.
    stack: Vec<Node>,
}

impl Walk {
    /// `range` must lie in a file of `size` bytes.
    #[must_use]
    pub fn new(root: Hash, size: u64, range: GroupRange) -> Self {
        let root = Node {
            start: 0,
            groups: groups(size),
            at: 0,
            hash: root,
        };
        Self {
            size,
            range,
            stack: vec![root],
        }
    }

    /// `None` once every part was right.
    #[must_use]
    pub fn next(&self) -> Option<Part> {
        let node = self.stack.last()?;
        Some(if node.groups > 1 {
            Part::Pair(node.at * PAIR as u64)
        } else {
            let offset = node.start * GROUP;
            let len = GROUP.min(self.size - offset) as usize;
            Part::Group { offset, len }
        })
    }

    /// Checks the bytes of the [`next`](Self::next) part, and goes on behind
    /// it. If they differ, the walk stays where it is.
    pub fn take(&mut self, bytes: &[u8]) -> Result<(), Differs> {
        let node = *self.stack.last().ok_or(Differs)?;
        if self.next().is_none_or(|part| part.len() != bytes.len()) {
            return Err(Differs);
        }
        let root = node.groups == groups(self.size);
        if node.groups == 1 {
            let same = hash_group(node.start, bytes, root) == node.hash;
            if same {
                self.stack.pop();
            }
            return same.then_some(()).ok_or(Differs);
        }
        let (one, other) = bytes.split_first_chunk::<32>().ok_or(Differs)?;
        let pair = [
            Hash::from(*one),
            Hash::from_slice(other).map_err(|_| Differs)?,
        ];
        if merge(&pair[0], &pair[1], root) != node.hash {
            return Err(Differs);
        }
        self.stack.pop();
        let left = left(node.groups);
        let halves = [
            Node {
                groups: left,
                at: node.at + 1,
                hash: pair[0],
                ..node
            },
            Node {
                start: node.start + left,
                groups: node.groups - left,
                // Behind the pairs of the left half.
                at: node.at + left,
                hash: pair[1],
            },
        ];
        for half in halves.into_iter().rev() {
            if half.start < self.range.1 && self.range.0 < half.start + half.groups {
                self.stack.push(half);
            }
        }
        Ok(())
    }

    /// The part of the tree that [`next`](Self::next) is in: its groups, the
    /// hash it must have, and whether that is the root.
    #[must_use]
    pub fn node(&self) -> Option<(GroupRange, Hash, bool)> {
        let node = self.stack.last()?;
        let root = node.groups == groups(self.size);
        Some(((node.start, node.start + node.groups), node.hash, root))
    }

    /// Goes on behind a part that can't be shown, and everything below it.
    /// Returns what of the range that leaves out.
    pub fn skip(&mut self) -> Option<GroupRange> {
        let node = self.stack.pop()?;
        let end = node.start + node.groups;
        Some((node.start.max(self.range.0), end.min(self.range.1)))
    }
}

/// Where a pair goes in the outboard, in bytes, and the pair.
pub type Pair = (u64, [u8; PAIR]);

/// Makes the root and the outboard of a file that is read once, in order.
#[derive(Debug)]
pub struct Builder {
    size: u64,
    seen: u64,
    /// The start of a chunk group.
    rest: Vec<u8>,
    /// Whole subtrees, from the left: their first group, size and hash.
    done: Vec<(u64, u64, Hash)>,
}

impl Builder {
    #[must_use]
    pub fn new(size: u64) -> Self {
        Self {
            size,
            seen: 0,
            rest: Vec::new(),
            done: Vec::new(),
        }
    }

    /// Takes the next bytes, and adds the pairs they complete to `pairs`.
    /// Bytes over the size are an error.
    pub fn push(&mut self, mut bytes: &[u8], pairs: &mut Vec<Pair>) -> Result<(), Differs> {
        if bytes.len() as u64 > self.size - self.seen - self.rest.len() as u64 {
            return Err(Differs);
        }
        while !bytes.is_empty() {
            let len = GROUP.min(self.size - self.seen) as usize;
            let (now, later) = bytes.split_at(bytes.len().min(len - self.rest.len()));
            bytes = later;
            if now.len() == len {
                self.group(now, pairs);
                continue;
            }
            self.rest.extend_from_slice(now);
            if self.rest.len() == len {
                let mut group = std::mem::take(&mut self.rest);
                self.group(&group, pairs);
                group.clear();
                self.rest = group;
            }
        }
        Ok(())
    }

    /// The root, once the whole file was seen.
    #[must_use]
    pub fn finish(mut self) -> Option<Hash> {
        if self.size == 0 {
            self.group(&[], &mut Vec::new());
        }
        let whole = self.seen == self.size && self.done.len() == 1;
        whole.then(|| self.done[0].2)
    }

    fn group(&mut self, bytes: &[u8], pairs: &mut Vec<Pair>) {
        let all = groups(self.size);
        let start = self.seen / GROUP;
        self.seen += bytes.len() as u64;
        self.done
            .push((start, 1, hash_group(start, bytes, all == 1)));
        let last = start + 1 == all;
        while let [.., (start, left, one), (_, right, other)] = self.done[..] {
            // Two halves of one size are whole. At the end, all the others are.
            if left != right && !last {
                break;
            }
            self.done.truncate(self.done.len() - 2);
            let both = left + right;
            let mut pair = [0; PAIR];
            pair[..32].copy_from_slice(one.as_bytes());
            pair[32..].copy_from_slice(other.as_bytes());
            pairs.push((place(all, start, both) * PAIR as u64, pair));
            self.done
                .push((start, both, merge(&one, &other, both == all)));
        }
    }
}

/// The place in the outboard of the pair over `groups` groups from `start` on.
fn place(all: u64, start: u64, groups: u64) -> u64 {
    let (mut from, mut size, mut at) = (0, all, 0);
    while (from, size) != (start, groups) {
        let left = left(size);
        if start < from + left {
            size = left;
            at += 1;
        } else {
            from += left;
            size -= left;
            at += left;
        }
    }
    at
}
