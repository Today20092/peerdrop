//! Writes and checks `docs/protocol/fixtures/bao-v2.json` with the `bao-tree` crate, the library
//! whose range encoding peerdrop-v2.md §7.4 names. `PEERDROP_WRITE_VECTORS=1 cargo test -p
//! peerdrop --test v2_bao` rewrites the file. The Python tests check it again from the spec alone.

#![cfg(not(target_family = "wasm"))]
#![allow(clippy::unwrap_used)]

use bao_tree::io::outboard::PreOrderMemOutboard;
use bao_tree::io::sync::{decode_ranges, encode_ranges_validated};
use bao_tree::iter::BaoChunk;
use bao_tree::{BaoTree, BlockSize, ChunkNum, ChunkRanges};
use data_encoding::HEXLOWER;
use serde_json::{Value, json};

const GROUP: u64 = 16384;
const ID: &str = "0194f1c2-8a7b-7e10-9c3d-123456789abc";

fn noise(size: u64) -> Vec<u8> {
    let mut data = vec![0; size as usize];
    blake3::Hasher::new().finalize_xof().fill(&mut data);
    data
}

fn chunks(start: u64, end: u64) -> ChunkRanges {
    ChunkRanges::from(ChunkNum(start * 16)..ChunkNum(end * 16))
}

fn header(offset: u64, body_len: u64) -> Vec<u8> {
    let mut out = b"PDD2\x01\x00".to_vec();
    for id in [ID, "1"] {
        out.extend((id.len() as u16).to_be_bytes());
        out.extend(id.as_bytes());
    }
    out.extend(offset.to_be_bytes());
    out.extend(body_len.to_be_bytes());
    out
}

struct Encoded {
    root: blake3::Hash,
    tree: BaoTree,
    payload: Vec<u8>,
    /// Hash pairs as hex and file bytes as `[offset, length]`, in stream order.
    parts: Vec<Value>,
}

fn encode(size: u64, start: u64, end: u64) -> Encoded {
    let data = noise(size);
    let outboard = PreOrderMemOutboard::create(&data, BlockSize::from_chunk_log(4));
    assert_eq!(
        outboard.root,
        blake3::hash(&data),
        "the root is the plain file digest"
    );
    let ranges = chunks(start, end);
    let mut payload = Vec::new();
    encode_ranges_validated(&data[..], &outboard, &ranges, &mut payload).unwrap();
    let mut parts = Vec::new();
    let mut at = 0;
    // The iterator wants a range that reaches the end of the file left open, as the encoder does.
    let layout = if end * GROUP >= size {
        ChunkRanges::from(ChunkNum(start * 16)..)
    } else {
        ranges
    };
    for part in outboard.tree.ranges_pre_order_chunks_iter_ref(&layout, 0) {
        match part {
            BaoChunk::Parent { .. } => {
                parts.push(json!(HEXLOWER.encode(&payload[at..at + 64])));
                at += 64;
            }
            BaoChunk::Leaf {
                start_chunk, size, ..
            } => {
                parts.push(json!([start_chunk.to_bytes(), size]));
                at += size;
            }
        }
    }
    assert_eq!(at, payload.len());
    Encoded {
        root: outboard.root,
        tree: outboard.tree,
        payload,
        parts,
    }
}

/// Whether `bao-tree` takes `payload` as exactly this range of the file with this root.
fn accepts(root: blake3::Hash, tree: BaoTree, start: u64, end: u64, payload: &[u8]) -> bool {
    let mut outboard = PreOrderMemOutboard {
        root,
        tree,
        data: vec![0; tree.outboard_size() as usize],
    };
    let mut target = Vec::new();
    let mut rest = payload;
    decode_ranges(&mut rest, &chunks(start, end), &mut target, &mut outboard).is_ok()
        && rest.is_empty()
}

fn vectors() -> Value {
    let groups = |size: u64| size.div_ceil(GROUP).max(1);
    let mut valid = Vec::new();
    let mut add = |size: u64, start: u64, end: u64| {
        let e = encode(size, start, end);
        assert!(accepts(e.root, e.tree, start, end, &e.payload));
        let offset = start * GROUP;
        let body_len = size.min(end * GROUP) - offset;
        valid.push(json!({
            "name": format!("{size} bytes, groups {start} to {end}"),
            "size": size,
            "root": e.root.to_hex().as_str(),
            "range": [start, end],
            "offset": offset,
            "body_len": body_len,
            "header_hex": HEXLOWER.encode(&header(offset, body_len)),
            "parts": e.parts,
            "payload_len": e.payload.len(),
            "payload_blake3": blake3::hash(&e.payload).to_hex().as_str(),
            "outboard_len": e.tree.outboard_size(),
        }));
    };
    for size in [
        0,
        1,
        GROUP - 1,
        GROUP,
        GROUP + 1,
        2 * GROUP,
        5 * GROUP + 100,
        8 * GROUP,
    ] {
        add(size, 0, groups(size));
    }
    for (size, start, end) in [
        (GROUP + 1, 0, 1),
        (GROUP + 1, 1, 2),
        (5 * GROUP + 100, 0, 1),
        (5 * GROUP + 100, 2, 3),
        (5 * GROUP + 100, 3, 5),
        (5 * GROUP + 100, 4, 6),
        (5 * GROUP + 100, 5, 6),
        (8 * GROUP, 3, 6),
    ] {
        add(size, start, end);
    }

    let (size, start, end) = (5 * GROUP + 100, 2, 3);
    let good = encode(size, start, end);
    let mut invalid = Vec::new();
    let mut refuse = |name: &str, change: Value, root: blake3::Hash, payload: &[u8]| {
        assert!(!accepts(root, good.tree, start, end, payload), "{name}");
        invalid.push(json!({
            "name": name, "size": size, "range": [start, end], "root": root.to_hex().as_str(),
            "change": change, "payload_blake3": blake3::hash(payload).to_hex().as_str(),
        }));
    };
    let flip = |at: usize| {
        let mut bad = good.payload.clone();
        bad[at] ^= 1;
        bad
    };
    let last = good.payload.len() - 1;
    for (name, at) in [
        ("the first proof is damaged", 0),
        ("the last proof is damaged", 191),
        ("a file byte is damaged", last),
    ] {
        refuse(name, json!({"flip": at}), good.root, &flip(at));
    }
    refuse(
        "the root is of another file",
        json!(null),
        blake3::hash(b"other"),
        &good.payload,
    );
    refuse(
        "a byte is missing",
        json!({"cut": 1}),
        good.root,
        &good.payload[..last],
    );
    refuse(
        "a byte too many",
        json!({"add_hex": "00"}),
        good.root,
        &[&good.payload[..], b"\0"].concat(),
    );

    // A wrong size goes unnoticed until the last group is checked (§7.5).
    let mut claims = Vec::new();
    for claimed in [size - 1, size + 1] {
        for (start, end) in [(2, 3), (5, 6)] {
            let e = encode(size, start, end);
            let tree = BaoTree::new(claimed, BlockSize::from_chunk_log(4));
            claims.push(json!({
                "name": format!("{size} bytes offered as {claimed}, groups {start} to {end}"),
                "size": size,
                "claimed": claimed,
                "range": [start, end],
                "verifies": accepts(e.root, tree, start, end, &e.payload),
            }));
        }
    }

    json!({
        "about": "Bao range payloads (§7.4), written by the bao-tree crate. File bytes are the first `size` bytes of the \
                  BLAKE3 output stream of the empty input. `parts` is the payload in order: a string is a hash pair in hex, \
                  a pair is [offset, length] of file bytes. `invalid` starts from the valid payload of the same `size` and \
                  `range`, makes `change`, and checks it against `root`. `claims` sends the valid payload to a receiver that \
                  was told the size `claimed`.",
        "transfer_id": ID,
        "item_id": "1",
        "valid": valid,
        "invalid": invalid,
        "claims": claims,
    })
}

#[test]
fn bao_vectors_are_what_bao_tree_writes() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/protocol/fixtures/bao-v2.json"
    );
    let fresh = vectors();
    if std::env::var_os("PEERDROP_WRITE_VECTORS").is_some() {
        std::fs::write(path, serde_json::to_string_pretty(&fresh).unwrap() + "\n").unwrap();
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        saved, fresh,
        "bao-v2.json is stale: run with PEERDROP_WRITE_VECTORS=1"
    );
}
