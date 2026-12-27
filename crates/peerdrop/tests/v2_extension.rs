//! An app's own experiments over a persistent session (v2 §11.7), the probe of
//! a connection an app made itself, and sessions a host keeps open.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Receiver, SOON, node, profile, until};
use iroh::endpoint::Connection;
use peerdrop::link::Mode;
use peerdrop::v2::{
    self, Close, Extension, FrameLimits, Frames, GREETING, Hello, Limits, Message, Persistent,
};
use peerdrop::{Error, Node};
use serde_json::{Map, Value, json};

const APP: &str = "x-test-presence";

fn body(value: Value) -> Map<String, Value> {
    let Value::Object(fields) = value else {
        panic!("not an object")
    };
    fields
}

/// A receiver whose app lists `experiments`.
async fn receiver(experiments: &[&str]) -> Receiver {
    let there = Receiver::start(true).await;
    let names = experiments.iter().map(|name| (*name).to_owned());
    *there.host.experiments.lock().unwrap() = names.collect();
    there
}

async fn dial(node: &Node, there: &Receiver) -> Connection {
    let link = there.link(Mode::Push, None).await;
    let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    node.endpoint().connect(addr, v2::ALPN).await.unwrap()
}

/// Both sessions of one connection, from `here`, which lists `experiments`.
async fn meet(here: &Receiver, there: &Receiver, experiments: &[&str]) -> (Persistent, Persistent) {
    let conn = dial(&here.node, there).await;
    let profile = profile();
    let session = v2::Session::open_with(conn, here.node.id(), Some(&profile), experiments);
    let ours = session.await.unwrap().keep(here.host.clone()).unwrap();
    until("the session on the other side", || {
        there.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let theirs = there.host.sessions.lock().unwrap().pop().unwrap();
    (ours, theirs)
}

#[tokio::test]
async fn both_sides_send_an_apps_messages_and_hear_its_answers() {
    let (here, there) = (
        receiver(&[APP]).await,
        receiver(&[APP, "x-only-there", "x-relay-list"]).await,
    );
    let (ours, theirs) = meet(
        &here,
        &there,
        &[APP, "not-an-experiment", "x-pair", "x-relay-list"],
    )
    .await;
    for session in [&ours, &theirs] {
        assert!(
            !session
                .negotiated()
                .ours()
                .capabilities
                .iter()
                .any(|name| name == "x-relay-list")
        );
    }
    let listed = &ours.negotiated().ours().capabilities;
    assert!(listed.iter().any(|c| c == APP), "{listed:?}");
    // Neither a name without `x-` nor one of §11.
    assert!(
        !listed
            .iter()
            .any(|c| c == "not-an-experiment" || c == "x-pair")
    );
    assert!(ours.negotiated().has(APP));

    let answer = ours.extension(APP, body(json!({"seen": [1, 2]}))).await;
    let expected = body(json!({"seen": [1, 2], "answered": true}));
    assert_eq!(answer.unwrap(), Some(expected));
    assert_eq!(*there.host.extensions.lock().unwrap(), [APP]);
    // The other way too, over the same connection.
    let answer = theirs.extension(APP, body(json!({"silent": true}))).await;
    assert_eq!(answer.unwrap(), None);
    assert_eq!(*here.host.extensions.lock().unwrap(), [APP]);

    // One that only the other side lists is never sent.
    let one_sided = ours.extension("x-only-there", Map::new()).await;
    assert!(
        matches!(one_sided, Err(Error::Unsupported(_))),
        "{one_sided:?}"
    );
    // An answer leaves the session as it was: files still go.
    let answer = ours.extension(APP, Map::new()).await.unwrap();
    assert_eq!(answer, Some(body(json!({"answered": true}))));
    assert_eq!(there.host.extensions.lock().unwrap().len(), 2);
    tokio::time::timeout(SOON, ours.end()).await.unwrap();
}

/// A peer that writes its own frames on v2 control streams.
struct Stream {
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    frames: Frames,
    limits: FrameLimits,
}

impl Stream {
    async fn open(conn: &Connection, limits: FrameLimits) -> Self {
        let (send, recv) = conn.open_bi().await.unwrap();
        let frames = Frames::default();
        Self {
            send,
            recv,
            frames,
            limits,
        }
    }

    async fn say(&mut self, message: &Message) {
        let frame = message.frame(self.limits).unwrap();
        self.send.write_all(&frame).await.unwrap();
    }

    /// The next message, or how the stream ended.
    async fn hear(&mut self) -> Result<Message, String> {
        let heard = tokio::time::timeout(SOON, async {
            loop {
                if let Some(message) = self.frames.next(self.limits).unwrap() {
                    return Ok(message);
                }
                match self.recv.read_chunk(1 << 16).await {
                    Ok(Some(chunk)) => self.frames.push(&chunk),
                    Ok(None) => return Err("finished".to_owned()),
                    Err(error) => return Err(error.to_string()),
                }
            }
        });
        heard.await.expect("the peer answers")
    }
}

#[tokio::test]
async fn a_message_of_an_experiment_that_was_not_negotiated_is_malformed() {
    let there = receiver(&[APP]).await;
    let me = node(None).await;
    let conn = dial(&me, &there).await;
    let mut zero = Stream::open(&conn, GREETING).await;
    // This side lists the multi_transfer of a persistent session, but no app.
    zero.say(&Message::Hello(Hello::ours(Some(&profile()))))
        .await;
    let Ok(Message::Hello(theirs)) = zero.hear().await else {
        panic!("no hello");
    };
    assert!(theirs.capabilities.iter().any(|c| c == APP));
    let limits = FrameLimits::of(&Limits::OURS.effective(&theirs.limits));
    let mut stream = Stream::open(&conn, limits).await;
    stream
        .say(&Message::Extension(Extension::new(APP, Map::new())))
        .await;
    let heard = stream.hear().await;
    let code = u32::from(Close::ProtocolError as u8);
    assert!(
        heard.as_ref().is_err_and(|e| e.contains(&code.to_string())),
        "{heard:?}"
    );
    // The host never saw it.
    assert!(there.host.extensions.lock().unwrap().is_empty());
}

#[test]
fn an_apps_message_reads_and_writes_as_its_fields() {
    let frame = br#"{"type":"x-test-presence","here":true,"n":1.5}"#;
    let read = Message::parse(frame).unwrap();
    let Message::Extension(extension) = &read else {
        panic!("{read:?}")
    };
    assert_eq!(extension.kind, APP);
    assert_eq!(extension.body, body(json!({"here": true, "n": 1.5})));
    assert_eq!(read.needs(), [APP]);
    let again = read.frame(GREETING).unwrap();
    assert_eq!(Message::parse(&again[4..]).unwrap(), read);

    for malformed in [
        // Not an app's, by name.
        &br#"{"type":"later"}"#[..],
        // One of §11 that breaks its rules is not an app's instead.
        br#"{"type":"x-pair","app":7}"#,
        br#"{"type":"x-Upper"}"#,
        br#"{"type":7}"#,
        // A field given twice.
        br#"{"type":"x-test-presence","n":1,"n":2}"#,
        br#"{"type":"x-test-presence","type":"x-test-presence"}"#,
    ] {
        let read = Message::parse(malformed);
        assert!(
            read.is_err(),
            "{}: {read:?}",
            String::from_utf8_lossy(malformed)
        );
    }
    // Its fields can't hold a second `type`.
    let twice = Extension::new(APP, body(json!({"type": "offer"})));
    assert!(Message::Extension(twice).frame(GREETING).is_err());
}

#[tokio::test]
async fn an_app_probes_a_connection_it_made() {
    let there = receiver(&[]).await;
    let me = node(None).await;
    let conn = dial(&me, &there).await;
    let probed = v2::probe(&conn).await.unwrap().expect("a profile");
    assert_eq!(probed.profile.device_name, "receiver");
    assert!(probed.capabilities.iter().any(|c| c == "multi_transfer"));
    // The answer ends the connection.
    tokio::time::timeout(SOON, conn.closed()).await.unwrap();
}

/// A session over which nothing ran ends after 30 s on the side that was
/// connected to, unless its host keeps that peer.
#[tokio::test]
async fn a_host_keeps_a_session_open_for_a_peer_it_knows() {
    let here = receiver(&[]).await;
    let (kept, stranger) = (receiver(&[]).await, receiver(&[]).await);
    kept.host.keeps.store(true, Ordering::Relaxed);
    let ((_with_kept, kept_side), (_with_stranger, stranger_side)) =
        tokio::join!(meet(&here, &kept, &[]), meet(&here, &stranger, &[]));
    let long = Duration::from_secs(45);
    tokio::time::timeout(long, stranger_side.closed())
        .await
        .expect("a stranger's idle session ends");
    let still = tokio::time::timeout(Duration::from_secs(5), kept_side.closed()).await;
    assert!(still.is_err(), "the kept session ended");
}
