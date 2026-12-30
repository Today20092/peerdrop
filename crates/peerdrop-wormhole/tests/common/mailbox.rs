//! A mailbox server on loopback that follows `server-protocol.md`, for the tests
//! of this crate and of the command.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use n0_future::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_websockets::{Message, ServerBuilder};

#[derive(Default)]
pub struct Rendezvous {
    pub next_nameplate: u32,
    /// Nameplate to mailbox.
    pub nameplates: HashMap<String, String>,
    /// Each mailbox's messages so far, and who has it open.
    pub mail: HashMap<String, Vec<String>>,
    pub open: HashMap<String, Vec<mpsc::UnboundedSender<String>>>,
    /// Nameplates released and the moods mailboxes closed with, in order.
    pub released: Vec<String>,
    pub moods: Vec<String>,
}

pub async fn serve_mailbox(stream: TcpStream, state: Arc<Mutex<Rendezvous>>) {
    let Ok((_, mut ws)) = ServerBuilder::new().accept(stream).await else {
        return;
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let send = |v: Value| Message::text(v.to_string());
    let _ = ws
        .send(send(json!({ "type": "welcome", "welcome": {} })))
        .await;
    let (mut side, mut opened) = (String::new(), None::<String>);
    loop {
        let message = tokio::select! {
            m = ws.next() => match m {
                Some(Ok(m)) => m,
                _ => return,
            },
            Some(out) = rx.recv() => {
                let _ = ws.send(Message::text(out)).await;
                continue;
            }
        };
        let Some(text) = message.as_text() else {
            continue;
        };
        let m: Value = serde_json::from_str(text).unwrap();
        let _ = ws.send(send(json!({ "type": "ack", "id": m["id"] }))).await;
        let reply = {
            let mut s = state.lock().unwrap();
            match m["type"].as_str().unwrap() {
                "bind" => {
                    side = m["side"].as_str().unwrap().to_owned();
                    None
                }
                "allocate" => {
                    s.next_nameplate += 1;
                    let nameplate = s.next_nameplate.to_string();
                    Some(json!({ "type": "allocated", "nameplate": nameplate }))
                }
                "claim" => {
                    let nameplate = m["nameplate"].as_str().unwrap().to_owned();
                    let count = s.nameplates.len();
                    let mailbox = s
                        .nameplates
                        .entry(nameplate)
                        .or_insert_with(|| format!("mailbox{count}"))
                        .clone();
                    Some(json!({ "type": "claimed", "mailbox": mailbox }))
                }
                "open" => {
                    let mailbox = m["mailbox"].as_str().unwrap().to_owned();
                    for old in s.mail.get(&mailbox).into_iter().flatten() {
                        let _ = tx.send(old.clone());
                    }
                    s.open.entry(mailbox.clone()).or_default().push(tx.clone());
                    opened = Some(mailbox);
                    None
                }
                "add" => {
                    let mailbox = opened.clone().unwrap();
                    let out = json!({
                        "type": "message", "side": side, "phase": m["phase"],
                        "body": m["body"], "id": m["id"],
                    })
                    .to_string();
                    s.mail.entry(mailbox.clone()).or_default().push(out.clone());
                    for member in s.open.get(&mailbox).into_iter().flatten() {
                        let _ = member.send(out.clone());
                    }
                    None
                }
                "release" => {
                    s.released.push(m["nameplate"].as_str().unwrap().to_owned());
                    Some(json!({ "type": "released" }))
                }
                "close" => {
                    s.moods.push(m["mood"].as_str().unwrap().to_owned());
                    Some(json!({ "type": "closed" }))
                }
                _ => None,
            }
        };
        if let Some(reply) = reply {
            let _ = ws.send(send(reply)).await;
        }
    }
}
