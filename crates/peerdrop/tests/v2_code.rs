//! Meeting by spoken code (v2 §11.2), over loopback: who gets in, who does
//! not, and what a stranger can learn.
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Memory, State};
use peerdrop::v2::capability::X_SHORT_CODE;
use peerdrop::v2::{
    self, Code, FrameLimits, Frames, Hello, Limits, Message, PakeConfirm, PakeShare,
};
use peerdrop::wire::DeclineReason;
use peerdrop::{Error, Node, SendOptions};
use sha2::{Digest, Sha256};

const MINUTE: Duration = Duration::from_secs(60);
/// What `profile` and the test host call themselves, and the fields for it.
const NAMES: [&str; 6] = [
    "sender",
    "receiver",
    "\"app\"",
    "app_version",
    "device_name",
    "device_kind",
];

async fn listening() -> Receiver {
    let receiver = Receiver::start(false).await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    receiver
}

fn open_code(receiver: &Receiver, lifetime: Duration) -> Code {
    let state = &receiver.host.state;
    state
        .open_code(X_SHORT_CODE, lifetime, &HashSet::new())
        .unwrap()
}

/// The same slot with other words.
fn wrong(code: &Code) -> Code {
    let text = format!("{}-able-able-able", code.slot());
    Code::parse(&text).unwrap()
}

async fn join(link: &Link, code: &Code) -> Result<v2::Session, Error> {
    let state = State::new(Memory::default());
    let node = node(None).await;
    node.connect_by_code(link, SOON, &state, code).await
}

fn refused(joined: &Result<v2::Session, Error>) -> bool {
    matches!(joined, Err(Error::Declined(DeclineReason::Unauthorized)))
}

#[tokio::test]
async fn a_spoken_code_lets_one_peer_send() {
    let mut receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    // As a person types it.
    let typed = Code::parse(&code.expose().to_uppercase().replace('-', " ")).unwrap();
    let state = State::new(Memory::default());
    let joiner = node(None).await;
    let session = joiner.connect_by_code(&link, SOON, &state, &typed).await;
    let session = session.unwrap();
    let number = session.number().unwrap().to_owned();
    assert_eq!(number.len(), 7, "{number}");
    let items = vec![v2::from_text("hello")];
    let report = session.send(items, None, SendOptions::default()).await;
    assert!(report.unwrap().arrived());
    assert!(receiver.report().await.arrived());
    {
        let offers = receiver.host.offers.lock().unwrap();
        assert_eq!(offers[0].met_by_code.as_ref(), Some(&number));
    }
    assert!(refused(&join(&link, &code).await), "used twice");

    // Without a code this host takes nothing from a stranger.
    let session = joiner.connect_v2(&link, SOON, None).await;
    let items = vec![v2::from_text("hello")];
    let report = session.unwrap().send(items, None, SendOptions::default());
    let declined = report.await.unwrap();
    assert!(!declined.arrived());
    assert_eq!(receiver.names().len(), 1);
}

/// The code lets the other device send once, also over a session that stays.
/// §11.2 rule 2 (#57): of two peers that know the code, one gets in; and a
/// code that let a peer in is used, though nothing came of it.
#[tokio::test]
async fn a_code_works_once_for_one_of_two_and_also_if_nothing_follows() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let (one, other) = tokio::join!(join(&link, &code), join(&link, &code));
    let joined = [&one, &other].map(|j| j.is_ok());
    assert_eq!(joined.iter().filter(|ok| **ok).count(), 1, "{joined:?}");
    assert!(refused(if joined[0] { &other } else { &one }));
    drop((one, other));

    let code = open_code(&receiver, MINUTE);
    drop(join(&link, &code).await.unwrap());
    assert!(
        refused(&join(&link, &code).await),
        "used, though no offer came"
    );
    assert!(receiver.names().is_empty());
}

#[tokio::test]
async fn a_kept_session_sends_once_by_its_code() {
    let mut receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let here = Receiver::start(false).await;
    let joiner = node(None).await;
    let state = State::new(Memory::default());
    let session = joiner.connect_by_code(&link, SOON, &state, &code).await;
    let kept = session.unwrap().keep(here.host.clone()).unwrap();
    let mut arrived = Vec::new();
    for _ in 0..2 {
        let items = vec![v2::from_text("hello")];
        let report = kept.send(items, None, SendOptions::default()).await;
        arrived.push(report.is_ok_and(|report| report.arrived()));
    }
    assert_eq!(arrived, [true, false]);
    assert!(receiver.report().await.arrived());
    assert_eq!(receiver.names().len(), 1);
}

/// Review for #169: the code lets the device that typed it send once (§11.2).
/// The device that showed it is no more invited than a stranger, also in a
/// session that the joiner keeps for transfers from both sides.
#[tokio::test]
async fn a_code_invites_no_offer_from_the_device_that_showed_it() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    // Takes nothing without a token, and opened no code itself.
    let here = Receiver::start(false).await;
    let joiner = node(None).await;
    let state = &here.host.state;
    let session = joiner.connect_by_code(&link, SOON, state, &code).await;
    let kept = session.unwrap().keep(here.host.clone()).unwrap();
    until("the session on the other side", || {
        receiver.host.sessions.lock().unwrap().len() == 1
    })
    .await;
    let back = receiver.host.sessions.lock().unwrap().pop().unwrap();
    let items = vec![v2::from_text("hello")];
    let report = back.send(items, None, SendOptions::default()).await;
    assert_eq!(report.unwrap().declined, Some(DeclineReason::Unauthorized));
    {
        let offers = here.host.offers.lock().unwrap();
        assert_eq!(offers.len(), 1);
        assert!(offers[0].met_by_code.is_none());
    }
    assert!(here.names().is_empty());

    // The offer that answers a fetch is not invited by the code either.
    receiver.host.shares_openly.store(true, Ordering::Relaxed);
    *receiver.host.text.lock().unwrap() = Some("a note".into());
    let fetched = kept
        .fetch(state, None, Default::default(), |offer| {
            assert!(offer.met_by_code.is_none());
            Box::pin(async { Err(DeclineReason::UserDeclined) })
        })
        .await;
    assert!(matches!(
        fetched,
        Err(Error::Declined(DeclineReason::UserDeclined))
    ));
}

/// The same in a session that carries one transfer (§4.2), where the first
/// offer was declined.
#[tokio::test]
async fn a_session_of_one_transfer_is_invited_once_by_its_code() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let no = Some(Err(DeclineReason::UserDeclined));
    receiver.host.answer.send_replace(no);
    let mut raw = Raw2::dial(&link).await;
    raw.greet(&[X_SHORT_CODE]).await;
    join_by_hand(&mut raw, &code, &link.peer).await;
    for (id, reason) in [
        ("one", DeclineReason::UserDeclined),
        ("two", DeclineReason::Unauthorized),
        ("three", DeclineReason::Unauthorized),
    ] {
        let folder = serde_json::json!({"id": "1", "kind": "dir", "path": id});
        let items = vec![serde_json::from_value(folder).unwrap()];
        raw.say(&Message::Offer(v2::Offer::new(id.into(), None, items)))
            .await;
        let decline = v2::Decline {
            transfer_id: Some(id.into()),
            reason,
        };
        assert_eq!(raw.hear().await, Some(Message::Decline(decline)));
    }
}

#[tokio::test]
async fn it_is_off_until_the_host_turns_it_on() {
    let receiver = Receiver::start(true).await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let joined = join(&link, &code).await;
    assert!(matches!(joined, Err(Error::Unsupported(X_SHORT_CODE))));
    // Whoever sends the messages all the same breaks the protocol.
    let mut raw = Raw2::dial(&link).await;
    raw.greet(&[X_SHORT_CODE]).await;
    raw.say(&share(code.slot())).await;
    assert_eq!(raw.hear().await, None);
    assert_eq!(raw.closed().await, 1);
    receiver.host.short_code.store(true, Ordering::Relaxed);
    assert!(join(&link, &code).await.is_ok(), "no guess was counted");
}

#[tokio::test]
async fn guesses_of_many_peers_at_once_share_three_tries() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let mut guessing = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let link = link.clone();
        let slot = code.slot();
        guessing.spawn(async move {
            let mut raw = Raw2::dial(&link).await;
            raw.greet(&[X_SHORT_CODE]).await;
            raw.say(&share(slot)).await;
            matches!(raw.hear().await, Some(Message::PakeShare(_)))
        });
    }
    let answered = guessing.join_all().await;
    assert_eq!(answered.iter().filter(|got| **got).count(), 3);
    assert!(refused(&join(&link, &code).await), "it is burnt");
    let receiver = receiver.restart().await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    let link = receiver.link(Mode::Push, None).await;
    assert!(refused(&join(&link, &code).await), "also after a restart");
}

#[tokio::test]
async fn wrong_old_and_unknown_codes_are_refused() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    // The two wrong guesses and restart test the attempt budget. Test expiry
    // separately below, so a slow runner cannot spend the valid code's minute.
    let code = open_code(&receiver, 60 * MINUTE);
    for _ in 0..2 {
        assert!(refused(&join(&link, &wrong(&code)).await));
    }
    // A restart leaves one try, which the right code may still use.
    let receiver = receiver.restart().await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    let link = receiver.link(Mode::Push, None).await;
    join(&link, &code).await.expect("last try after restart");
    let expired = open_code(&receiver, Duration::ZERO);
    assert!(refused(&join(&link, &expired).await));
    let slot = (1..).find(|s| *s != code.slot() && *s != expired.slot());
    let nobody = format!("{}-able-able-able", slot.unwrap());
    assert!(refused(&join(&link, &Code::parse(&nobody).unwrap()).await));
}

#[tokio::test]
async fn messages_of_an_earlier_meeting_are_worth_nothing() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    // Both are what somebody says who knows this very code.
    let said = said_by_a_joiner(&code).await;
    for _ in 0..2 {
        let mut raw = Raw2::dial(&link).await;
        raw.say(&said[0]).await;
        assert!(matches!(raw.hear().await, Some(Message::Hello(_))));
        raw.say(&said[1]).await;
        assert!(matches!(raw.hear().await, Some(Message::PakeShare(_))));
        raw.say(&said[2]).await;
        assert_eq!(raw.hear().await, Some(unauthorized()));
    }
    assert!(join(&link, &code).await.is_ok());
    let mut raw = Raw2::dial(&link).await;
    raw.greet(&[X_SHORT_CODE]).await;
    raw.say(&said[1]).await;
    assert_eq!(raw.hear().await, Some(unauthorized()), "its code is used");
    assert!(receiver.host.offers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nobody_is_named_before_the_code_is_confirmed() {
    // This host shows its name to everyone who probes it over v1.
    let receiver = Receiver::start(true).await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let mut transcript = said_by_a_joiner(&code).await;
    let mut raw = Raw2::dial(&link).await;
    raw.greet(&[X_SHORT_CODE]).await;
    raw.say(&share(code.slot())).await;
    assert!(matches!(raw.hear().await, Some(Message::PakeShare(_))));
    let mac = "00".repeat(32);
    raw.say(&Message::PakeConfirm(v2::PakeConfirm { mac }))
        .await;
    assert_eq!(raw.hear().await, Some(unauthorized()));
    transcript.extend(raw.heard);
    assert_eq!(transcript.len(), 3 + 3);
    for message in transcript {
        let json = serde_json::to_string(&message).unwrap();
        for name in NAMES {
            assert!(!json.contains(name), "{name} in {json}");
        }
    }
}

#[tokio::test]
async fn a_joiner_gives_a_false_host_three_guesses_at_most() {
    let host = node(None).await;
    let link = host.link(Mode::Push, None).await;
    let code = Code::parse("1-able-able-zoo").unwrap();
    let state = State::new(Memory::default());
    let joiner = node(None).await;
    let shares = tokio::spawn(async move {
        let mut shares = 0;
        for _ in 0..5 {
            let mut raw = Raw2::accept(&host).await;
            raw.hear().await.unwrap();
            raw.say(&greeting()).await;
            // And it hangs up, as if the network broke.
            shares += usize::from(matches!(raw.hear().await, Some(Message::PakeShare(_))));
            raw.conn.close(0u32.into(), b"");
        }
        shares
    });
    for _ in 0..5 {
        let joined = joiner.connect_by_code(&link, SOON, &state, &code).await;
        assert!(joined.is_err());
    }
    assert_eq!(shares.await.unwrap(), 3);
}

#[tokio::test]
async fn bad_points_and_orders_break_the_protocol() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let slot = open_code(&receiver, MINUTE).slot();
    let with = |slot, share: &str| {
        Message::PakeShare(PakeShare {
            slot,
            share: share.into(),
        })
    };
    let identity = format!("01{}", "00".repeat(31));
    let confirm = v2::PakeConfirm {
        mac: "00".repeat(32),
    };
    for first in [
        with(None, &identity),
        Message::PakeConfirm(confirm),
        with(Some(slot), &identity),
    ] {
        let mut raw = Raw2::dial(&link).await;
        raw.greet(&[X_SHORT_CODE]).await;
        raw.say(&first).await;
        assert_eq!(raw.hear().await, None, "{first:?}");
        assert_eq!(raw.closed().await, 1, "{first:?}");
    }
}

/// The joiner's side of the exchange (§11.2), in a session that `raw` greeted
/// by itself: `connect_by_code` always offers a persistent one.
async fn join_by_hand(raw: &mut Raw2, code: &v2::Code, acceptor_id: &str) {
    const M: [u8; 32] = [
        0xd0, 0x48, 0x03, 0x2c, 0x6e, 0xa0, 0xb6, 0xd6, 0x97, 0xdd, 0xc2, 0xe8, 0x6b, 0xda, 0x85,
        0xa3, 0x3a, 0xda, 0xc9, 0x20, 0xf1, 0xbf, 0x18, 0xe1, 0xb0, 0xc6, 0xd1, 0x66, 0xa5, 0xce,
        0xcd, 0xaf,
    ];
    const N: [u8; 32] = [
        0xd3, 0xbf, 0xb5, 0x18, 0xf4, 0x4f, 0x34, 0x30, 0xf2, 0x9d, 0x0c, 0x92, 0xaf, 0x50, 0x38,
        0x65, 0xa1, 0xed, 0x32, 0x81, 0xdc, 0x69, 0xb3, 0x5d, 0xd8, 0x68, 0xba, 0x85, 0xf8, 0x86,
        0xc4, 0xab,
    ];
    let salt = [b"peerdrop/pake/v2\0", X_SHORT_CODE.as_bytes()].concat();
    let params = scrypt::Params::new(15, 8, 1).unwrap();
    let mut long = [0u8; 64];
    scrypt::scrypt(code.expose().as_bytes(), &salt, &params, &mut long).unwrap();
    let w = Scalar::from_bytes_mod_order_wide(&long);
    let x = Scalar::from(42u64);
    let m = CompressedEdwardsY(M).decompress().unwrap();
    let n = CompressedEdwardsY(N).decompress().unwrap();
    let share_a = (EdwardsPoint::mul_base(&x) + w * m).compress().to_bytes();

    raw.say(&Message::PakeShare(PakeShare {
        slot: Some(code.slot()),
        share: blake3::Hash::from_bytes(share_a).to_string(),
    }))
    .await;

    let Some(Message::PakeShare(PakeShare {
        slot: None,
        share: share_b_hex,
    })) = raw.hear().await
    else {
        panic!("expected acceptor x-pake-share");
    };
    let share_b = *blake3::Hash::from_hex(&share_b_hex).unwrap().as_bytes();
    let pb = CompressedEdwardsY(share_b).decompress().unwrap();
    let k = (x * (pb - w * n)).mul_by_cofactor().compress().to_bytes();
    let mut w_be = w.to_bytes();
    w_be.reverse();
    let initiator_id = raw._node.id();
    let mut tt = Vec::new();
    for part in [
        initiator_id.as_bytes(),
        acceptor_id.as_bytes(),
        &share_a[..],
        &share_b[..],
        &k[..],
        &w_be[..],
    ] {
        tt.extend_from_slice(&(part.len() as u64).to_le_bytes());
        tt.extend_from_slice(part);
    }
    let digest = Sha256::digest(&tt);
    let mut conf = [0u8; 32];
    Hkdf::<Sha256>::new(None, &digest[16..])
        .expand_multi_info(&[b"ConfirmationKeys", b"peerdrop/pake/v2"], &mut conf)
        .unwrap();
    let mut mac_a = Hmac::<Sha256>::new_from_slice(&conf[..16]).unwrap();
    mac_a.update(&tt);
    let ca: [u8; 32] = mac_a.finalize().into_bytes().into();
    raw.say(&Message::PakeConfirm(PakeConfirm {
        mac: blake3::Hash::from_bytes(ca).to_string(),
    }))
    .await;
    assert!(matches!(raw.hear().await, Some(Message::PakeConfirm(_))));
}

fn share(slot: u16) -> Message {
    // Any good point: the base point of the curve.
    let share = format!("58{}", "66".repeat(31));
    Message::PakeShare(PakeShare {
        slot: Some(slot),
        share,
    })
}

fn unauthorized() -> Message {
    Message::Decline(v2::Decline {
        transfer_id: None,
        reason: DeclineReason::Unauthorized,
    })
}

fn greeting() -> Message {
    let mut hello = Hello::ours(None);
    hello.capabilities = vec![X_SHORT_CODE.into()];
    Message::Hello(hello)
}

/// All that this library sends as the joiner with `code`, up to its proof.
async fn said_by_a_joiner(code: &Code) -> Vec<Message> {
    let host = node(None).await;
    let link = host.link(Mode::Push, None).await;
    let heard = async {
        let mut raw = Raw2::accept(&host).await;
        raw.hear().await;
        raw.say(&greeting()).await;
        raw.hear().await;
        let mut theirs = share(1);
        if let Message::PakeShare(share) = &mut theirs {
            share.slot = None;
        }
        raw.say(&theirs).await;
        raw.hear().await;
        // It proves nothing in return.
        raw.say(&Message::PakeConfirm(v2::PakeConfirm {
            mac: "00".repeat(32),
        }))
        .await;
        assert_eq!(raw.hear().await, None);
        assert_eq!(raw.closed().await, 1);
        raw.heard
    };
    // Its last word gets out only while its endpoint lives.
    let (joiner, state) = (node(None).await, State::new(Memory::default()));
    let joined = joiner.connect_by_code(&link, SOON, &state, code);
    let (heard, joined) = tokio::join!(heard, joined);
    assert!(matches!(joined, Err(Error::Unexpected)));
    assert_eq!(heard.len(), 3, "{heard:?}");
    heard
}

/// A v2 peer that writes its own messages.
struct Raw2 {
    /// The connection ends with its endpoint.
    _node: Node,
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    frames: Frames,
    heard: Vec<Message>,
}

impl Raw2 {
    /// From a new device with a fresh id.
    async fn dial(link: &Link) -> Self {
        let node = node(None).await;
        let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
        for ip in &link.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        let conn = node.endpoint().connect(addr, v2::ALPN).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        Self::new(node.clone(), conn, send, recv)
    }

    async fn accept(node: &Node) -> Self {
        let conn = node.endpoint().accept().await.unwrap().await.unwrap();
        let (send, recv) = conn.accept_bi().await.unwrap();
        Self::new(node.clone(), conn, send, recv)
    }

    fn new(node: Node, conn: Connection, send: SendStream, recv: RecvStream) -> Self {
        Self {
            _node: node,
            conn,
            send,
            recv,
            frames: Frames::default(),
            heard: Vec::new(),
        }
    }

    async fn say(&mut self, message: &Message) {
        let frame = message.frame(FrameLimits::of(&Limits::OURS)).unwrap();
        // The other side may have hung up already.
        let _ = self.send.write_all(&frame).await;
    }

    /// `None` once the peer hung up.
    async fn hear(&mut self) -> Option<Message> {
        let limits = FrameLimits::of(&Limits::OURS);
        let next = async {
            loop {
                if let Some(message) = self.frames.next(limits).unwrap() {
                    return Some(message);
                }
                let chunk = self.recv.read_chunk(1 << 16).await.ok().flatten()?;
                self.frames.push(&chunk);
            }
        };
        let next = tokio::time::timeout(SOON, next).await;
        let next = next.expect("an answer");
        self.heard.extend(next.clone());
        next
    }

    async fn first_answer(&mut self, message: &Message, several: bool) -> Option<Message> {
        // Keep stream 0 open for the lifetime of a persistent session.
        let mut operation;
        let stream = if several {
            let (send, recv) = self.conn.open_bi().await.unwrap();
            operation = Self::new(self._node.clone(), self.conn.clone(), send, recv);
            &mut operation
        } else {
            self
        };
        stream.say(message).await;
        stream.hear().await
    }

    async fn greet(&mut self, capabilities: &[&str]) {
        let mut hello = Hello::ours(None);
        hello.capabilities = capabilities.iter().map(ToString::to_string).collect();
        self.say(&Message::Hello(hello)).await;
        assert!(matches!(self.hear().await, Some(Message::Hello(_))));
    }

    /// The code the peer closed the connection with.
    async fn closed(&self) -> u64 {
        let closed = tokio::time::timeout(SOON, self.conn.closed()).await;
        match closed.unwrap() {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => close.error_code.into(),
            other => panic!("{other:?}"),
        }
    }
}

/// As an app that runs none of `Node`, over a connection of its own endpoint.
#[tokio::test]
async fn a_spoken_code_works_over_a_connection_of_the_app() {
    let mut receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    let joiner = node(None).await;
    let mut addr = iroh::EndpointAddr::new(link.peer.parse().unwrap());
    for ip in &link.addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let conn = joiner.endpoint().connect(addr, v2::ALPN).await.unwrap();
    let state = State::new(Memory::default());
    let session = v2::Session::open_by_code(conn, &joiner.id(), &state, &code).await;
    let session = session.unwrap();
    assert!(session.number().is_some());
    let items = vec![v2::from_text("hello")];
    let report = session.send(items, None, SendOptions::default()).await;
    assert!(report.unwrap().arrived());
    assert!(receiver.report().await.arrived());
}

/// Review for #169: a `fetch` is judged as if no code had been used, in both
/// kinds of session (§4.2), and the one offer that the code invites stays good.
#[tokio::test]
async fn a_code_invites_no_fetch() {
    for several in [true, false] {
        let receiver = listening().await;
        receiver.host.shares_openly.store(true, Ordering::Relaxed);
        *receiver.host.text.lock().unwrap() = Some("private".into());
        let no = Some(Err(DeclineReason::UserDeclined));
        receiver.host.answer.send_replace(no);
        let link = receiver.link(Mode::Push, None).await;
        let mut raw = Raw2::dial(&link).await;
        let (me, state) = (raw._node.id(), &receiver.host.state);
        state
            .import_paired(Link::new(me.clone(), Mode::Push), "Former", 1_000)
            .unwrap();
        assert!(state.unpair(&me).unwrap());
        let capabilities = [X_SHORT_CODE, "fetch", "multi_transfer"];
        raw.greet(&capabilities[..if several { 3 } else { 2 }])
            .await;
        let code = open_code(&receiver, MINUTE);
        join_by_hand(&mut raw, &code, &link.peer).await;
        let fetch = serde_json::json!({"type": "fetch", "transfer_id": "one"});
        let folder = serde_json::json!({"id": "1", "kind": "dir", "path": "a"});
        let items = vec![serde_json::from_value(folder).unwrap()];
        for (message, id, reason) in [
            (
                serde_json::from_value(fetch).unwrap(),
                "one",
                DeclineReason::Unauthorized,
            ),
            (
                Message::Offer(v2::Offer::new("two".into(), None, items)),
                "two",
                DeclineReason::UserDeclined,
            ),
        ] {
            let decline = v2::Decline {
                transfer_id: Some(id.into()),
                reason,
            };
            let heard = raw.first_answer(&message, several).await;
            assert_eq!(heard, Some(Message::Decline(decline)), "{several}");
        }
        assert!(receiver.host.shared.lock().unwrap().is_empty());
    }
}

/// Even a declined private upload counts as the first offer (§11.2).
#[cfg(feature = "unstable-hold")]
#[tokio::test]
async fn a_held_offer_uses_the_invitation() {
    let receiver = listening().await;
    let hold = v2::capability::X_PEERDROP_HOLD;
    receiver.host.experiments.lock().unwrap().push(hold.into());
    let link = receiver.link(Mode::Push, None).await;
    let mut raw = Raw2::dial(&link).await;
    raw.greet(&[X_SHORT_CODE, "multi_transfer", hold]).await;
    join_by_hand(&mut raw, &open_code(&receiver, MINUTE), &link.peer).await;
    for id in ["held", "ordinary"] {
        let file = serde_json::json!({"id": "0", "kind": "file", "path": "0", "size": 16});
        let items = vec![serde_json::from_value(file).unwrap()];
        let mut offer = v2::Offer::new(id.into(), None, items);
        if id == "held" {
            offer.hold_id = Some("hold".into());
            offer.delivery_id = Some("upload".into());
        }
        let heard = raw.first_answer(&Message::Offer(offer), true).await;
        let decline = v2::Decline {
            transfer_id: Some(id.into()),
            reason: DeclineReason::Unauthorized,
        };
        assert_eq!(heard, Some(Message::Decline(decline)));
    }
}

/// Review for #169: a bad share is malformed for a slot with a code and for one
/// without, and it uses no guess (§11.2).
#[tokio::test]
async fn a_bad_share_costs_no_guess_and_tells_nothing() {
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    let code = open_code(&receiver, MINUTE);
    for slot in [code.slot(), code.slot() % 999 + 1] {
        for _ in 0..3 {
            let mut raw = Raw2::dial(&link).await;
            raw.greet(&[X_SHORT_CODE]).await;
            raw.say(&Message::PakeShare(PakeShare {
                slot: Some(slot),
                share: format!("01{}", "00".repeat(31)),
            }))
            .await;
            assert_eq!(raw.hear().await, None);
            assert_eq!(raw.closed().await, 1);
        }
    }
    assert!(join(&link, &code).await.is_ok(), "no guess was counted");
}

/// The exchange has the limit of a control message, not that of a list (§11.2).
/// The length alone ends the connection.
#[tokio::test]
async fn no_long_frame_is_read_in_the_exchange() {
    let long = (Limits::OURS.max_control_bytes as u32 + 1).to_be_bytes();
    let receiver = listening().await;
    let link = receiver.link(Mode::Push, None).await;
    for several in [true, false] {
        let code = open_code(&receiver, MINUTE);
        let mut raw = Raw2::dial(&link).await;
        if several {
            raw.greet(&[X_SHORT_CODE, "multi_transfer"]).await;
        } else {
            // It may start with an offer, so only what follows is short.
            raw.greet(&[X_SHORT_CODE]).await;
            raw.say(&share(code.slot())).await;
            assert!(matches!(raw.hear().await, Some(Message::PakeShare(_))));
        }
        raw.send.write_all(&long).await.unwrap();
        assert_eq!(raw.closed().await, 1, "{several}");
    }

    let host = node(None).await;
    let link = host.link(Mode::Push, None).await;
    let hosting = async {
        let mut raw = Raw2::accept(&host).await;
        raw.hear().await;
        raw.say(&greeting()).await;
        raw.hear().await;
        raw.send.write_all(&long).await.unwrap();
        raw.closed().await
    };
    let code = Code::parse("1-able-able-zoo").unwrap();
    let (joiner, state) = (node(None).await, State::new(Memory::default()));
    let joining = joiner.connect_by_code(&link, SOON, &state, &code);
    let (closed, joined) = tokio::join!(hosting, joining);
    assert_eq!(closed, 1);
    assert!(joined.is_err());
}
