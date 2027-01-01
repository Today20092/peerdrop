//! One generated two-chunk file. See ../README.md for the matching worklet.
use std::time::Duration;

use blake2::Blake2bMac;
use blake2::digest::{Mac, consts::U32};
use peeroxide::{JoinOpts, SwarmConfig};
use peeroxide_dht::protomux::{Channel, ChannelEvent, Mux};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::time::timeout;

const CHUNK: usize = 65536;
const SIZE: usize = CHUNK + 17;
const NAME: &str = "trial.bin";
const PATH: &str = "/trial.bin";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// compact-encoding 2.19.2 c.json, restricted to small messages.
fn send(channel: &Channel, mut message: Value) -> Result<()> {
    if channel.protocol() == "altersend/control" {
        message["protocolVersion"] = json!(1);
    }
    let body = serde_json::to_vec(&message)?;
    let len = u16::try_from(body.len())?;
    let mut frame = if len <= 252 {
        vec![len as u8]
    } else {
        let [lo, hi] = len.to_le_bytes();
        vec![253, lo, hi]
    };
    frame.extend(body);
    channel.send(0, &frame)?;
    Ok(())
}

async fn message(channel: &mut Channel, kind: &str) -> Result<Value> {
    eprintln!("waiting for {kind}");
    loop {
        let Some(ChannelEvent::Message {
            message_type: 0,
            data,
        }) = channel.recv().await
        else {
            return Err("expected JSON".into());
        };
        let (size, body) = match data.as_slice() {
            [len @ 0..=252, rest @ ..] => (usize::from(*len), rest),
            [253, lo, hi, rest @ ..] => (usize::from(u16::from_le_bytes([*lo, *hi])), rest),
            _ => return Err("bad length".into()),
        };
        if size != body.len() || size > 4096 {
            return Err("unexpected message size".into());
        }
        let msg: Value = serde_json::from_slice(body)?;
        if channel.protocol() == "altersend/control" {
            if msg["protocolVersion"] != 1 {
                return Err("wrong version".into());
            }
            if matches!(
                msg["type"].as_str(),
                Some("pro-status" | "download-progress")
            ) {
                continue;
            }
        }
        if msg["type"] != kind {
            return Err("unexpected message".into());
        }
        return Ok(msg);
    }
}

async fn authenticate(
    control: &mut Channel,
    topic: &[u8; 32],
    hash: &[u8; 64],
    role: u8,
) -> Result<()> {
    let proof = |tag: u8, nonce: &[u8; 32]| {
        peeroxide_dht::crypto::hash_batch(&[b"altersend/topic-auth/v2", &[tag], topic, hash, nonce])
    };
    let nonce = rand::random::<[u8; 32]>();
    send(
        control,
        json!({"type":"challenge","nonce":hex::encode(nonce),"authVersion":2}),
    )?;
    let challenge = message(control, "challenge").await?;
    let mut other = [0; 32];
    hex::decode_to_slice(challenge["nonce"].as_str().ok_or("nonce")?, &mut other)?;
    if challenge["authVersion"] != 2 {
        return Err("challenge version".into());
    }
    send(
        control,
        json!({"type":"auth","proof":hex::encode(proof(role, &other)),"authVersion":2}),
    )?;
    let auth = message(control, "auth").await?;
    let mut answer = [0; 32];
    hex::decode_to_slice(auth["proof"].as_str().ok_or("proof")?, &mut answer)?;
    if auth["authVersion"] != 2 || !bool::from(answer.ct_eq(&proof(3 - role, &nonce))) {
        return Err("proof mismatch".into());
    }
    eprintln!("verified peer proof");
    Ok(())
}

async fn receive(control: &mut Channel, drive: &mut Channel) -> Result<()> {
    let start = message(control, "transfer-start").await?;
    let offer = message(control, "transfer-ready").await?;
    let transfer = offer["transferId"].as_str().ok_or("transfer")?;
    let file = &offer["files"][0];
    let id = file["id"].as_str().ok_or("file")?;
    if start["transferId"] != transfer
        || start["totalFiles"] != 1
        || start["totalBytes"] != SIZE
        || offer["files"]
            .as_array()
            .is_none_or(|files| files.len() != 1)
        || transfer.len() != 32
        || id.len() != 24
        || file["transferId"] != transfer
        || file["kind"] != "file"
        || file["size"] != SIZE
        || file["name"] != NAME
        || file["path"] != PATH
    {
        return Err("unexpected offer".into());
    }
    send(
        control,
        json!({"type":"download-request","transferId":transfer,"fileId":id,
        "fileName":NAME,"path":PATH,"totalBytes":SIZE}),
    )?;
    let begin = message(drive, "start").await?;
    if begin["transferId"] != id
        || begin["size"] != SIZE
        || begin["chunkSize"] != CHUNK
        || begin["name"] != NAME
    {
        return Err("unexpected geometry".into());
    }
    send(
        drive,
        json!({"type":"need","transferId":id,"indices":[0,1]}),
    )?;
    let mut bytes = Vec::with_capacity(SIZE);
    for (index, len) in [CHUNK, SIZE - CHUNK].into_iter().enumerate() {
        let Some(ChannelEvent::Message {
            message_type: 1,
            data,
        }) = drive.recv().await
        else {
            return Err("missing chunk".into());
        };
        if data.len() != 26 + len
            || data[0] != 24
            || &data[1..25] != id.as_bytes()
            || data[25] != index as u8
        {
            return Err("wrong chunk".into());
        }
        bytes.extend_from_slice(&data[26..]);
    }
    if message(drive, "complete").await?["transferId"] != id {
        return Err("wrong completion".into());
    }
    println!("{:x}", Sha256::digest(&bytes));
    send(drive, json!({"type":"ack","transferId":id}))?;
    send(
        control,
        json!({"type":"download-complete","transferId":transfer,"fileId":id,
        "fileName":NAME,"savedTo":"memory"}),
    )?;
    // Keep the mux alive until the harness observes the receipt and closes.
    let _ = control.recv().await;
    Ok(())
}

async fn offer(control: &mut Channel, drive: &mut Channel, mode: &str) -> Result<()> {
    let transfer = "trial";
    let id = "one";
    send(
        control,
        json!({"type":"transfer-start","transferId":transfer,"totalFiles":1,"totalBytes":SIZE}),
    )?;
    send(
        control,
        json!({"type":"transfer-ready","transferId":transfer,"files":[{
        "kind":"file","id":id,"transferId":transfer,"size":SIZE,"name":NAME,"path":PATH}]}),
    )?;
    let request = message(control, "download-request").await?;
    if request["fileId"] != id || request["transferId"] != transfer || request["totalBytes"] != SIZE
    {
        return Err("unexpected download".into());
    }
    send(
        drive,
        json!({"type":"start","transferId":id,"name":NAME,"size":SIZE,"chunkSize":CHUNK}),
    )?;
    let need = message(drive, "need").await?;
    if need["transferId"] != id || need["indices"] != json!([0, 1]) {
        return Err("unexpected indices".into());
    }
    let mut bytes = vec![0; SIZE];
    rand::fill(&mut bytes[..]);
    for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
        let mut data = vec![id.len() as u8];
        data.extend_from_slice(id.as_bytes());
        data.push(index as u8);
        data.extend_from_slice(chunk);
        drive.send(1, &data)?;
        if index == 0 && mode == "cancel" {
            send(
                drive,
                json!({"type":"cancel","transferId":id,"reason":"trial stop"}),
            )?;
            let failure = message(control, "download-failed").await?;
            if failure["fileId"] != id || failure["transferId"] != transfer {
                return Err("missing cancellation".into());
            }
            return Ok(());
        }
        if index == 0 && mode == "cut" {
            eprintln!("waiting for disconnect");
            return match drive.recv().await {
                None | Some(ChannelEvent::Closed { .. }) => Ok(()),
                _ => Err("unexpected response after cut".into()),
            };
        }
    }
    send(drive, json!({"type":"complete","transferId":id}))?;
    if message(drive, "ack").await?["transferId"] != id {
        return Err("wrong acknowledgement".into());
    }
    println!("{:x}", Sha256::digest(&bytes));
    Ok(())
}

async fn trial() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or("mode")?;
    let role = match mode.as_str() {
        "receive" | "wrong" => 2,
        "send" | "cancel" | "cut" => 1,
        _ => return Err("mode".into()),
    };
    let bootstrap = args.next().ok_or("bootstrap port")?;
    let config = if bootstrap == "public" {
        SwarmConfig::with_public_bootstrap()
    } else {
        let mut config = SwarmConfig::default();
        let port = bootstrap.parse::<u16>()?;
        let host = std::net::Ipv4Addr::LOCALHOST;
        config.dht.dht.host = host.to_string();
        config.dht.dht.bootstrap = vec![format!("{host}:{port}")];
        config
    };
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let mut code = [0; 32];
    hex::decode_to_slice(input.trim(), &mut code)?;
    let mut mac = Blake2bMac::<U32>::new_from_slice(&code).map_err(|_| "discovery key")?;
    mac.update(b"hypercore");
    let topic = mac.finalize().into_bytes().into();
    let (_task, swarm, mut connections) = peeroxide::spawn(config).await?;
    let mut join = JoinOpts::default();
    join.server = false;
    swarm.join(topic, join).await?;
    eprintln!("joined, waiting for Noise");
    if mode == "wrong" {
        return match timeout(Duration::from_secs(8), connections.recv()).await {
            Err(_) => Ok(()),
            Ok(_) => Err("unexpected connection or closed swarm".into()),
        };
    }
    let conn = connections.recv().await.ok_or("discovery")?;
    let stream = conn.peer.stream;
    let hash = *stream.handshake_hash();
    eprintln!("Noise connected, opening Protomux");
    let (mux, run) = Mux::new(stream);
    tokio::spawn(run);
    let mut control = mux.create_channel("altersend/control", None, None).await?;
    let mut drive = mux.create_channel("altersend/drive", None, None).await?;
    control.wait_opened().await?;
    drive.wait_opened().await?;
    authenticate(&mut control, &code, &hash, role).await?;
    if role == 2 {
        receive(&mut control, &mut drive).await
    } else {
        offer(&mut control, &mut drive, &mode).await
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match timeout(Duration::from_secs(45), trial()).await {
        Ok(Ok(())) => return std::process::ExitCode::SUCCESS,
        Ok(Err(_)) => eprintln!("trial failed"),
        Err(_) => eprintln!("trial timed out"),
    }
    std::process::ExitCode::FAILURE
}
