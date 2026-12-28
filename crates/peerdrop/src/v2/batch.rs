//! Small-file batching (`x-small-batch`, §11.9): packs multiple small whole
//! files sequentially onto one `mode = 2` data stream while preserving
//! per-item BLAKE3 verification, durable commit, and fail-closed framing.

use crate::connection::RecvStream;
use bytes::{Bytes, BytesMut};
use tokio::io::AsyncReadExt;

use super::{AcceptItem, Close, Item, ItemKind};
use crate::receive::ItemWriter;
use crate::send::CHUNK;
use crate::wire::{FailReason, Item as WireItem, ItemKind as WireKind, TRAILER, valid_id};

/// The largest file that may travel in a `mode = 2` batch stream (256 KiB).
pub const MAX_BATCH_ITEM: u64 = 256 * 1024;
/// Soft sender cap on file bytes per batch stream (4 MiB).
pub const MAX_BATCH_BYTES: u64 = 4 * 1024 * 1024;
/// Soft sender cap on items per batch stream.
pub const MAX_BATCH_ITEMS: usize = 256;
/// The 2-byte `0x0000` end-of-batch sentinel.
pub const SENTINEL: [u8; 2] = [0, 0];

/// Whether `item` accepted as `want` may travel in a `mode = 2` batch stream
/// on the sender side (§11.9).
pub(crate) fn eligible_send(item: &Item, want: &AcceptItem) -> bool {
    item.kind == ItemKind::File
        && item.size.is_some_and(|size| size <= MAX_BATCH_ITEM)
        && want.offset.unwrap_or(0) == 0
        && want.ranges.is_none()
}

/// Whether an accepted item may be fulfilled by a `mode = 2` batch record on
/// the receiver side (§11.9).
pub(crate) fn eligible_receive(item: &WireItem, offset: u64, is_prove: bool) -> bool {
    !is_prove
        && item.kind == WireKind::File
        && item.size.is_some_and(|size| size <= MAX_BATCH_ITEM)
        && offset == 0
}

/// Splits eligible items into bounded batch chunks (at most
/// [`MAX_BATCH_ITEMS`] items and [`MAX_BATCH_BYTES`] file bytes each),
/// returning each chunk with its total file bytes.
pub(crate) fn partition<T>(items: Vec<T>, size_of: impl Fn(&T) -> u64) -> Vec<(Vec<T>, u64)> {
    let mut batches = Vec::new();
    let mut current = Vec::new();
    let mut bytes = 0u64;
    for item in items {
        let size = size_of(&item);
        if !current.is_empty()
            && (current.len() >= MAX_BATCH_ITEMS || bytes.saturating_add(size) > MAX_BATCH_BYTES)
        {
            batches.push((std::mem::take(&mut current), bytes));
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
        current.push(item);
    }
    if !current.is_empty() {
        batches.push((current, bytes));
    }
    batches
}

/// Appends one batch item record into `out`:
/// `[u16 iid_len | item_id | u64 file_len | file_bytes | 32-byte blake3]`.
pub(crate) fn encode_record_into(
    out: &mut BytesMut,
    item_id: &str,
    body: &[u8],
    digest: &[u8; TRAILER],
) {
    debug_assert!(valid_id(item_id));
    debug_assert!(body.len() as u64 <= MAX_BATCH_ITEM);
    let need = 2 + item_id.len() + 8 + body.len() + TRAILER;
    out.clear();
    out.reserve(need);
    out.extend_from_slice(&(item_id.len() as u16).to_be_bytes());
    out.extend_from_slice(item_id.as_bytes());
    out.extend_from_slice(&(body.len() as u64).to_be_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(digest);
}

/// What the next header position in a `mode = 2` batch stream holds.
pub(crate) enum BatchNext {
    /// A syntactically valid record header, positioned at byte 0 of `file_bytes`.
    Record { item_id: String, file_len: u64 },
    /// Clean `0x0000` sentinel after at least one record, followed immediately by FIN.
    Done,
    /// EOF or stream reset before a complete record header or sentinel.
    Truncated,
    /// Framing violation that closes the connection with code `1` (§11.9 rule 4).
    ProtocolError,
}

/// Why reading one item record's `file_bytes` + 32-byte trailer failed.
pub(crate) enum BatchBodyError {
    Truncated,
    HashMismatch,
    /// Writing to storage failed; `drained` is `true` when the remaining bytes
    /// of this record were discarded cleanly so the next record stays aligned.
    Storage {
        reason: FailReason,
        drained: bool,
    },
}

/// Stateful reader for a `mode = 2` batch stream after its `PDD2` header.
pub(crate) struct BatchReader {
    stream: RecvStream,
    buf: BytesMut,
    records: u64,
    /// Unread bytes (`file_bytes + 32-byte trailer`) left in the current record.
    record_left: u64,
}

impl BatchReader {
    pub(crate) fn new(stream: RecvStream, first: Bytes) -> Self {
        Self {
            stream,
            buf: BytesMut::from(first),
            records: 0,
            record_left: 0,
        }
    }

    /// Stops this batch stream with code `0` (§11.9 rule 5).
    pub(crate) fn stop(mut self) {
        let _ = self.stream.stop(Close::Done.into());
    }

    /// Reads until `self.buf` has at least `n` bytes. Returns `false` on EOF
    /// or stream error before `n` bytes arrive.
    async fn fill(&mut self, n: usize) -> bool {
        if self.buf.len() >= n {
            return true;
        }
        self.buf.reserve(n - self.buf.len());
        while self.buf.len() < n {
            match self.stream.read_buf(&mut self.buf).await {
                Ok(0) | Err(_) => return false,
                Ok(_) => {}
            }
        }
        true
    }

    /// Reads the next record header (`iid_len | item_id | file_len`) or the
    /// `0x0000` end-of-batch sentinel + immediate EOF check.
    pub(crate) async fn next_header(&mut self) -> BatchNext {
        debug_assert_eq!(self.record_left, 0);
        if !self.fill(2).await {
            return BatchNext::Truncated;
        }
        let raw_len = self.buf.split_to(2);
        let iid_len = usize::from(u16::from_be_bytes([raw_len[0], raw_len[1]]));
        if iid_len == 0 {
            if self.records == 0 {
                return BatchNext::ProtocolError;
            }
            if !self.buf.is_empty() {
                return BatchNext::ProtocolError;
            }
            self.buf.reserve(1);
            return match self.stream.read_buf(&mut self.buf).await {
                Ok(0) => BatchNext::Done,
                Ok(_) => BatchNext::ProtocolError,
                Err(_) => BatchNext::Truncated,
            };
        }
        if iid_len > 64 {
            return BatchNext::ProtocolError;
        }
        if !self.fill(iid_len).await {
            return BatchNext::Truncated;
        }
        let raw_id = self.buf.split_to(iid_len);
        let item_id = match std::str::from_utf8(&raw_id) {
            Ok(id) if valid_id(id) => id.to_owned(),
            _ => return BatchNext::ProtocolError,
        };
        if !self.fill(8).await {
            return BatchNext::Truncated;
        }
        let raw_file_len = self.buf.split_to(8);
        let file_len = u64::from_be_bytes([
            raw_file_len[0],
            raw_file_len[1],
            raw_file_len[2],
            raw_file_len[3],
            raw_file_len[4],
            raw_file_len[5],
            raw_file_len[6],
            raw_file_len[7],
        ]);
        self.records += 1;
        self.record_left = file_len.saturating_add(TRAILER as u64);
        BatchNext::Record { item_id, file_len }
    }

    /// Consumes and discards any unread bytes (`file_bytes + 32-byte trailer`)
    /// remaining in the current record (§11.9 rules 3 & 5). Returns `false` on
    /// premature EOF or stream error.
    pub(crate) async fn drain_record(&mut self) -> bool {
        while self.record_left > 0 {
            if !self.buf.is_empty() {
                let take = (self.record_left as usize).min(self.buf.len());
                let _ = self.buf.split_to(take);
                self.record_left -= take as u64;
                continue;
            }
            let want = self.record_left.min(CHUNK as u64) as usize;
            self.buf.reserve(want);
            match self.stream.read_buf(&mut self.buf).await {
                Ok(0) | Err(_) => return false,
                Ok(_) => {}
            }
        }
        true
    }

    /// Streams `file_len` bytes into `writer` while hashing with BLAKE3, then
    /// reads and verifies the 32-byte BLAKE3 trailer. On a storage write error,
    /// drains the remaining bytes of this record so the next record stays
    /// framed. Cancel-safe with respect to `drain_record()`: `self.record_left`
    /// always equals the unread bytes left in this record.
    pub(crate) async fn read_body(
        &mut self,
        file_len: u64,
        writer: &mut dyn ItemWriter,
        on_bytes: &impl Fn(u64),
    ) -> Result<blake3::Hash, BatchBodyError> {
        let mut hasher = blake3::Hasher::new();
        let mut left = file_len;
        while left > 0 {
            if self.buf.is_empty() {
                let want = (left.min(CHUNK as u64) as usize + TRAILER).min(CHUNK + TRAILER);
                self.buf.reserve(want);
                match self.stream.read_buf(&mut self.buf).await {
                    Ok(0) | Err(_) => return Err(BatchBodyError::Truncated),
                    Ok(_) => {}
                }
            }
            let take = (left as usize).min(self.buf.len());
            let chunk = self.buf.split_to(take).freeze();
            self.record_left -= take as u64;
            hasher.update(&chunk);
            if let Err(reason) = writer.write(chunk).await {
                let drained = self.drain_record().await;
                return Err(BatchBodyError::Storage { reason, drained });
            }
            on_bytes(take as u64);
            left -= take as u64;
        }
        if !self.fill(TRAILER).await {
            return Err(BatchBodyError::Truncated);
        }
        let trailer = self.buf.split_to(TRAILER);
        self.record_left -= TRAILER as u64;
        let digest = hasher.finalize();
        if digest.as_bytes()[..] != trailer[..] {
            return Err(BatchBodyError::HashMismatch);
        }
        Ok(digest)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use n0_future::boxed::BoxFuture;
    use serde_json::Value;

    use super::*;
    use crate::delivery::Intent;
    use crate::v2::route::tests::pair;
    use crate::v2::{DataHeader, Mode};
    use crate::wire::{ItemResult, Status, WireError};

    struct MemWriter {
        buf: Vec<u8>,
    }

    impl ItemWriter for MemWriter {
        fn write(&mut self, bytes: Bytes) -> BoxFuture<Result<(), FailReason>> {
            self.buf.extend_from_slice(&bytes);
            Box::pin(async { Ok(()) })
        }
        fn commit(self: Box<Self>, _intent: Intent) -> BoxFuture<ItemResult> {
            Box::pin(async { ItemResult::new("", Status::Saved) })
        }
        fn keep(self: Box<Self>) -> BoxFuture<()> {
            Box::pin(async {})
        }
        fn discard(self: Box<Self>) -> BoxFuture<()> {
            Box::pin(async {})
        }
    }

    fn fixture() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/fixtures/small-batch-v2.json"
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn hex(val: &Value) -> Vec<u8> {
        data_encoding::HEXLOWER
            .decode(val.as_str().unwrap().as_bytes())
            .unwrap()
    }

    /// Runs every single vector and bad_header case in `small-batch-v2.json`
    /// through `DataHeader::parse` and `BatchReader` over a real QUIC stream.
    #[tokio::test]
    async fn small_batch_fixture_vectors_match_spec() {
        let all = fixture();
        assert_eq!(all["max_batch_item"].as_u64().unwrap(), MAX_BATCH_ITEM);

        // Verify header layout & encode/parse round-trip.
        let mut joined = Vec::new();
        for entry in all["layout"].as_array().unwrap() {
            let offset = entry[1].as_u64().unwrap() as usize;
            assert_eq!(offset, joined.len());
            joined.extend_from_slice(&hex(&entry[2]));
        }
        assert_eq!(joined, hex(&all["header_hex"]));
        let (parsed, len) = DataHeader::parse(&joined).unwrap().unwrap();
        assert_eq!(len, joined.len());
        assert_eq!(parsed.mode, Mode::SmallBatch);
        assert!(!parsed.zstd);
        assert_eq!(parsed.offset, 0);
        assert_eq!(parsed.body_len, None);
        assert_eq!(parsed.transfer_id, all["transfer_id"].as_str().unwrap());
        assert_eq!(parsed.item_id, all["batch_id"].as_str().unwrap());
        assert_eq!(parsed.encode(), joined);

        // Every bad_headers entry MUST be rejected by DataHeader::parse.
        for bad in all["bad_headers"].as_array().unwrap() {
            let name = bad["name"].as_str().unwrap();
            let raw = hex(&bad["stream_hex"]);
            assert_eq!(
                DataHeader::parse(&raw),
                Err(WireError::BadHeader),
                "bad header should fail: {name}"
            );
        }

        // Every case in `cases` through real QUIC stream + BatchReader.
        let (dialled, accepted, _nodes) = pair().await;
        for case in all["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let raw = hex(&case["stream_hex"]);
            let (header, hdr_len) = DataHeader::parse(&raw).unwrap().unwrap();
            assert_eq!(header.mode, Mode::SmallBatch, "{name}");
            let payload = raw[hdr_len..].to_vec();

            let mut out = dialled.open_uni().await.unwrap();
            let write_task = tokio::spawn(async move {
                let _ = out.write_all(&payload).await;
                let _ = out.finish();
            });
            let stream = accepted.accept_uni().await.unwrap();
            let mut reader = BatchReader::new(stream, Bytes::new());

            let items = case["items"].as_array().unwrap();
            let mut waiting: HashMap<String, &Value> = HashMap::new();
            let mut stopped: HashMap<String, u64> = HashMap::new();
            let mut results: HashMap<String, String> = HashMap::new();
            let mut saved: HashMap<String, Vec<u8>> = HashMap::new();
            for item in items {
                let id = item["id"].as_str().unwrap().to_owned();
                if let Some(state) = item["stopped"].as_str() {
                    results.insert(id.clone(), state.to_owned());
                    if let Some(sz) = item["size"].as_u64() {
                        stopped.insert(id, sz);
                    }
                } else {
                    waiting.insert(id, item);
                }
            }

            let outcome = loop {
                match reader.next_header().await {
                    BatchNext::Done => break "ok",
                    BatchNext::Truncated => {
                        reader.stop();
                        break "stopped";
                    }
                    BatchNext::ProtocolError => {
                        reader.stop();
                        break "protocol_error";
                    }
                    BatchNext::Record { item_id, file_len } => {
                        if let Some(expected_size) = stopped.remove(&item_id) {
                            if file_len != expected_size {
                                reader.stop();
                                break "stopped";
                            }
                            if !reader.drain_record().await {
                                reader.stop();
                                break "stopped";
                            }
                            continue;
                        }
                        let Some(item_val) = waiting.remove(&item_id) else {
                            reader.stop();
                            break "stopped";
                        };
                        let wire_item = WireItem {
                            id: item_id.clone(),
                            kind: match item_val["kind"].as_str().unwrap() {
                                "file" => WireKind::File,
                                "dir" => WireKind::Dir,
                                _ => WireKind::Link,
                            },
                            size: item_val["size"].as_u64(),
                            blake3: item_val["blake3"].as_str().map(str::to_owned),
                            ..WireItem::default()
                        };
                        let offset = item_val["accepted_offset"].as_u64().unwrap_or(0);
                        let ranged = item_val["ranged"].as_bool().unwrap_or(false);
                        let ok = eligible_receive(&wire_item, offset, false)
                            && !ranged
                            && wire_item.size == Some(file_len);
                        if !ok {
                            results.insert(item_id, "not_received".into());
                            reader.stop();
                            break "stopped";
                        }
                        if let Some(err) = item_val["save_error"].as_str() {
                            results.insert(item_id, err.to_owned());
                            if !reader.drain_record().await {
                                reader.stop();
                                break "stopped";
                            }
                            continue;
                        }
                        let mut writer = MemWriter { buf: Vec::new() };
                        match reader.read_body(file_len, &mut writer, &|_| {}).await {
                            Ok(digest) => {
                                if wire_item
                                    .blake3
                                    .as_deref()
                                    .is_none_or(|b| b == digest.to_hex().as_str())
                                {
                                    saved.insert(item_id.clone(), writer.buf);
                                    results.insert(item_id, "saved".into());
                                } else {
                                    results.insert(item_id, "hash_mismatch".into());
                                }
                            }
                            Err(BatchBodyError::HashMismatch) => {
                                results.insert(item_id, "hash_mismatch".into());
                            }
                            Err(BatchBodyError::Storage { reason, drained }) => {
                                results.insert(
                                    item_id,
                                    match reason {
                                        FailReason::StorageFull => "storage_full",
                                        _ => "not_saved",
                                    }
                                    .into(),
                                );
                                if !drained {
                                    reader.stop();
                                    break "stopped";
                                }
                            }
                            Err(BatchBodyError::Truncated) => {
                                results.insert(item_id, "not_received".into());
                                reader.stop();
                                break "stopped";
                            }
                        }
                    }
                }
            };
            let _ = write_task.await;

            for item in items {
                let id = item["id"].as_str().unwrap().to_owned();
                results.entry(id).or_insert_with(|| "not_received".into());
            }
            assert_eq!(outcome, case["stream_outcome"].as_str().unwrap(), "{name}");
            let expected: HashMap<String, String> = case["expected"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            assert_eq!(results, expected, "{name}");
            let expected_saved: HashMap<String, Vec<u8>> = case["saved_hex"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), hex(v)))
                .collect();
            assert_eq!(saved, expected_saved, "{name}");
        }
    }
}
