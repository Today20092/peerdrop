//! The two Protomux channels opened by the worklet, in order. Await each
//! encrypted write directly. Channel::send would queue an entire fast source
//! ahead of a slow socket. No read-ahead while the destination is busy.
use super::{Code, Error, IDLE, Result};
use libudx::UdxAsyncStream;
use peeroxide_dht::{protomux, secret_stream::SecretStream};
use serde_json::{Value, json};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::time::timeout;

pub(crate) const CONTROL: u8 = 1;
pub(crate) const DRIVE: u8 = 2;
pub(crate) const MAX_FILES: usize = 10_000;
const MAX_JSON: usize = 1 << 20;
pub(crate) const MAX_SIZE: u64 = 64 << 30;

pub(crate) struct File {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
}

impl File {
    pub fn check(&self) -> Result<()> {
        let path = self.path.strip_prefix('/').ok_or(Error::Protocol)?;
        if peerdrop::path::check(path).is_err()
            || peerdrop::path::check(&self.name).is_err()
            || self.name.contains('/')
            || self.name.encode_utf16().count() > 255
            || self.size > MAX_SIZE
            || self.id.is_empty()
            || self.id.len() > 128
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    // packages/drive/src/engine/chunker.ts
    pub fn chunk_size(&self) -> u64 {
        if self.size < 1 << 20 {
            1 << 16
        } else if self.size < 100 << 20 {
            1 << 18
        } else if self.size < 10 << 30 {
            1 << 20
        } else {
            4 << 20
        }
    }

    pub fn count(&self) -> u64 {
        self.size.div_ceil(self.chunk_size())
    }

    pub fn len(&self, index: u64) -> usize {
        self.chunk_size().min(self.size - index * self.chunk_size()) as usize
    }

    pub fn header(&self, index: u64) -> Vec<u8> {
        let mut head = vec![self.id.len() as u8];
        head.extend(self.id.as_bytes());
        uint(&mut head, index as usize);
        head
    }
}

// compact-encoding unsigned integers. All lengths and indices fit in u32.
fn uint(out: &mut Vec<u8>, n: usize) {
    if n <= 252 {
        out.push(n as u8);
    } else if n <= 65535 {
        out.push(253);
        out.extend((n as u16).to_le_bytes());
    } else {
        out.push(254);
        out.extend((n as u32).to_le_bytes());
    }
}

pub(crate) fn encode(channel: u8, mut value: Value) -> Result<Vec<u8>> {
    if channel == CONTROL {
        value["protocolVersion"] = json!(1);
    }
    let body = serde_json::to_vec(&value).map_err(|_| Error::Invalid)?;
    if body.len() > MAX_JSON {
        return Err(Error::Invalid);
    }
    let mut data = vec![channel, 0];
    uint(&mut data, body.len());
    data.extend(body);
    Ok(data)
}

fn decode(data: &[u8]) -> Result<Value> {
    let (length, body) = match data {
        [len @ 0..=252, rest @ ..] => (usize::from(*len), rest),
        [253, a, b, rest @ ..] => (usize::from(u16::from_le_bytes([*a, *b])), rest),
        [254, a, b, c, d, rest @ ..] => (u32::from_le_bytes([*a, *b, *c, *d]) as usize, rest),
        _ => return Err(Error::Protocol),
    };
    if length != body.len() || length > MAX_JSON {
        return Err(Error::Protocol);
    }
    serde_json::from_slice(body).map_err(|_| Error::Protocol)
}

pub(crate) type Stream = SecretStream<UdxAsyncStream>;
pub(crate) struct Peer {
    hash: [u8; 64],
    handle: libudx::UdxStreamHandle,
    pub reader: Reader,
    pub writer: Writer,
}

use peeroxide_dht::secret_stream::{SecretStreamReadHalf, SecretStreamWriteHalf};
use tokio::io::{ReadHalf, WriteHalf};

pub(crate) struct Reader(SecretStreamReadHalf<ReadHalf<UdxAsyncStream>>);
pub(crate) struct Writer(SecretStreamWriteHalf<WriteHalf<UdxAsyncStream>>);

impl Drop for Peer {
    fn drop(&mut self) {
        self.handle.destroy();
    }
}

impl Writer {
    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        timeout(IDLE, self.0.write(data))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Disconnected)
    }
}
pub(crate) enum Frame {
    Message(u8, Value),
    Chunk(Vec<u8>),
}

impl Reader {
    pub async fn read(&mut self) -> Result<Vec<u8>> {
        self.0
            .read()
            .await
            .ok()
            .flatten()
            .ok_or(Error::Disconnected)
    }

    // The caller's deadline covers the entire loop, including side messages
    // the worklet sends on the control channel during proof or file data.
    pub async fn next(&mut self) -> Result<Frame> {
        loop {
            let frame = self.read().await?;
            let [id, 0, body @ ..] = frame.as_slice() else {
                return if frame.starts_with(&[DRIVE, 1]) {
                    Ok(Frame::Chunk(frame))
                } else {
                    Err(Error::Protocol)
                };
            };
            let msg = decode(body)?;
            if *id == CONTROL {
                if msg["protocolVersion"] != 1 {
                    return Err(Error::Protocol);
                }
                match msg["type"].as_str() {
                    Some(
                        "recognition" | "pro-status" | "pairing-info" | "remember-vote" | "invite"
                        | "invite-response" | "hello" | "web-relay" | "online-copy"
                        | "seeded-share" | "seeded-fetch" | "download-progress"
                        | "download-complete",
                    ) => continue,
                    Some("download-failed") => return Err(Error::Cancelled),
                    _ => {}
                }
            }
            if *id == DRIVE && msg["type"] == "cancel" {
                return Err(Error::Cancelled);
            }
            return Ok(Frame::Message(*id, msg));
        }
    }

    pub async fn message(&mut self, channel: u8, kind: &str) -> Result<Value> {
        match self.next().await? {
            Frame::Message(CONTROL, msg)
                if kind == "download-request" && msg["type"] == "session-end" =>
            {
                Ok(msg)
            }
            Frame::Message(id, msg) if id == channel && msg["type"] == kind => Ok(msg),
            _ => Err(Error::Protocol),
        }
    }
}

impl Peer {
    pub fn new(stream: Stream) -> Self {
        let hash = *stream.handshake_hash();
        let handle = stream.get_ref().handle();
        let (read, write) = stream.into_split();
        Self {
            hash,
            handle,
            reader: Reader(read),
            writer: Writer(write),
        }
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        self.writer.write(data).await
    }

    pub async fn send(&mut self, channel: u8, msg: Value) -> Result<()> {
        self.write(&encode(channel, msg)?).await
    }

    pub async fn message(&mut self, channel: u8, kind: &str) -> Result<Value> {
        self.reader.message(channel, kind).await
    }

    pub async fn chunk(&mut self, file: &File, index: u64) -> Result<bytes::Bytes> {
        let Frame::Chunk(data) = self.reader.next().await? else {
            return Err(Error::Protocol);
        };
        let header = file.header(index);
        if !data[2..].starts_with(&header) || data.len() != 2 + header.len() + file.len(index) {
            return Err(Error::Protocol);
        }
        Ok(bytes::Bytes::from(data).slice(2 + header.len()..))
    }

    pub async fn authenticate(&mut self, code: &Code, role: u8) -> Result<()> {
        for (id, name) in [(CONTROL, "altersend/control"), (DRIVE, "altersend/drive")] {
            self.write(&protomux::encode_open(id.into(), name, None, None))
                .await?;
        }
        for (id, name) in [(CONTROL, "altersend/control"), (DRIVE, "altersend/drive")] {
            if self.reader.read().await? != protomux::encode_open(id.into(), name, None, None) {
                return Err(Error::Protocol);
            }
        }
        let hash = self.hash;
        let proof = |tag: u8, nonce: &[u8; 32]| {
            peeroxide_dht::crypto::hash_batch(&[
                b"altersend/topic-auth/v2",
                &[tag],
                &code.0,
                &hash,
                nonce,
            ])
        };
        let nonce = rand::random::<[u8; 32]>();
        self.send(
            CONTROL,
            json!({"type":"challenge","nonce":hex::encode(nonce),"authVersion":2}),
        )
        .await?;
        let other = auth_bytes(self.message(CONTROL, "challenge").await?, "nonce")?;
        self.send(
            CONTROL,
            json!({"type":"auth","proof":hex::encode(proof(role,&other)),"authVersion":2}),
        )
        .await?;
        let answer = auth_bytes(self.message(CONTROL, "auth").await?, "proof")?;
        if !bool::from(answer.ct_eq(&proof(3 - role, &nonce))) {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    pub async fn stop(&mut self, id: &str) {
        let _ = timeout(
            Duration::from_secs(1),
            self.send(
                DRIVE,
                json!({"type":"cancel","transferId":id,"reason":"Cancelled"}),
            ),
        )
        .await;
    }

    pub async fn close(&mut self) {
        // UDX shutdown waits for transport acknowledgement of pending receipts.
        let _ = timeout(Duration::from_secs(2), self.writer.0.shutdown()).await;
    }
}

fn auth_bytes(msg: Value, field: &str) -> Result<[u8; 32]> {
    if msg["authVersion"] != 2 {
        return Err(Error::Protocol);
    }
    let mut bytes = [0; 32];
    hex::decode_to_slice(msg[field].as_str().ok_or(Error::Protocol)?, &mut bytes)
        .map_err(|_| Error::Protocol)?;
    Ok(bytes)
}
