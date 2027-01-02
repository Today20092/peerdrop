//! What two devices tell each other before WebRTC connects them, over their
//! authenticated iroh connection. Trial only: no part of the protocol.
//!
//! Nobody gathers or tells an address before both sides said that they want
//! this and that their route policy allows it. The other side's details are
//! checked here, before anything of them reaches a WebRTC library.

use peerdrop::v2::RoutePolicy;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"peerdrop-trial/webrtc/0";
/// Bytes of one message.
const LONGEST: usize = 8192;
const CANDIDATES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// An address, or the `.local` name that a browser shows instead of one.
    pub ip: String,
    pub port: u16,
    pub priority: u32,
    /// `host` or `srflx`. Never `relay`: a TURN server would be a relay.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub ufrag: String,
    pub pwd: String,
    /// SHA-256 of the DTLS certificate, in lowercase hex.
    pub fingerprint: String,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
enum Message {
    Ask { route: RoutePolicy },
    Yes { route: RoutePolicy },
    No { why: Refusal },
    Details(Details),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("the other device did not switch the direct connection on")]
    Off,
    #[error("a route policy does not allow this direct connection")]
    Route,
    #[error("the other device is busy with another direct connection")]
    Busy,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the other device sent something that is not allowed")]
    Invalid,
    #[error("the connection ended: {0}")]
    Io(#[from] std::io::Error),
    #[error("no direct way: {0}")]
    Gather(String),
}

fn word(text: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    let ice = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    lengths.contains(&text.len()) && text.bytes().all(ice)
}

fn host(ip: &str) -> bool {
    let browser = |name: &str| {
        name.len() == 36
            && name
                .bytes()
                .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    ip.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| !ip.is_unspecified() && !ip.is_multicast())
        || ip.strip_suffix(".local").is_some_and(browser)
}

impl Details {
    fn checked(self) -> Result<Self, Error> {
        let candidate = |c: &Candidate| {
            host(&c.ip) && c.port > 0 && c.priority > 0 && matches!(&*c.kind, "host" | "srflx")
        };
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        let good = word(&self.ufrag, 4..=256)
            && word(&self.pwd, 22..=256)
            && self.fingerprint.len() == 64
            && self.fingerprint.bytes().all(hex)
            && (1..=CANDIDATES).contains(&self.candidates.len())
            && self.candidates.iter().all(candidate);
        good.then_some(self).ok_or(Error::Invalid)
    }
}

async fn tell(to: &mut (impl AsyncWrite + Unpin), message: &Message) -> Result<(), Error> {
    let bytes = serde_json::to_vec(message).map_err(|_| Error::Invalid)?;
    let length = u16::try_from(bytes.len()).map_err(|_| Error::Invalid)?;
    to.write_all(&length.to_be_bytes()).await?;
    to.write_all(&bytes).await?;
    Ok(to.flush().await?)
}

async fn hear(from: &mut (impl AsyncRead + Unpin)) -> Result<Message, Error> {
    let length = usize::from(from.read_u16().await?);
    if length > LONGEST {
        return Err(Error::Invalid);
    }
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)
}

/// Only `auto`. Neither side can see whether the other reaches it through a
/// TURN server, so this path cannot keep the promise of another policy.
pub fn allowed(route: RoutePolicy) -> Result<(), Refusal> {
    (route == RoutePolicy::Auto)
        .then_some(())
        .ok_or(Refusal::Route)
}

async fn details(from: &mut (impl AsyncRead + Unpin)) -> Result<Details, Error> {
    match hear(from).await? {
        Message::Details(details) => details.checked(),
        _ => Err(Error::Invalid),
    }
}

/// The side that wants to connect. `gather` finds this device's addresses, and
/// runs only once both sides agreed. Returns what the other side told.
pub async fn ask(
    to: &mut (impl AsyncWrite + Unpin),
    from: &mut (impl AsyncRead + Unpin),
    route: RoutePolicy,
    gather: impl AsyncFnOnce() -> Result<Details, String>,
) -> Result<Details, Error> {
    allowed(route)?;
    tell(to, &Message::Ask { route }).await?;
    match hear(from).await? {
        Message::Yes { route } => allowed(route)?,
        Message::No { why } => return Err(why.into()),
        _ => return Err(Error::Invalid),
    }
    let mine = gather().await.map_err(Error::Gather)?;
    tell(to, &Message::Details(mine)).await?;
    details(from).await
}

/// The other side. `ready` says no if its person did not switch this on.
pub async fn answer(
    to: &mut (impl AsyncWrite + Unpin),
    from: &mut (impl AsyncRead + Unpin),
    route: RoutePolicy,
    ready: Result<(), Refusal>,
    gather: impl AsyncFnOnce(&Details) -> Result<Details, String>,
) -> Result<(), Error> {
    let Message::Ask { route: theirs } = hear(from).await? else {
        return Err(Error::Invalid);
    };
    if let Err(why) = ready.and(allowed(route)).and(allowed(theirs)) {
        tell(to, &Message::No { why }).await?;
        return Err(why.into());
    }
    tell(to, &Message::Yes { route }).await?;
    let theirs = details(from).await?;
    let mine = gather(&theirs).await.map_err(Error::Gather)?;
    tell(to, &Message::Details(mine)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn good() -> Details {
        Details {
            ufrag: "abcd".into(),
            pwd: "p".repeat(22),
            fingerprint: "0a".repeat(32),
            candidates: vec![Candidate {
                ip: "192.168.1.2".into(),
                port: 5000,
                priority: 1,
                kind: "host".into(),
            }],
        }
    }

    /// Runs both sides. Returns their results and how many gathered addresses.
    async fn both(
        asks: RoutePolicy,
        answers: RoutePolicy,
        ready: Result<(), Refusal>,
        told: Details,
    ) -> (Result<Details, Error>, Result<(), Error>, u32) {
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        let gathered = Cell::new(0);
        let found = |details: Details| {
            gathered.set(gathered.get() + 1);
            Ok(details)
        };
        let one = async {
            let (mut from, mut to) = tokio::io::split(&mut a);
            let result = ask(&mut to, &mut from, asks, async || found(told)).await;
            let _ = to.shutdown().await;
            result
        };
        let two = async {
            let (mut from, mut to) = tokio::io::split(&mut b);
            let result = answer(&mut to, &mut from, answers, ready, async |_| found(good())).await;
            let _ = to.shutdown().await;
            result
        };
        let (one, two) = tokio::join!(one, two);
        (one, two, gathered.get())
    }

    #[tokio::test]
    async fn both_sides_learn_the_details_once_they_agree() {
        let (one, two, gathered) = both(RoutePolicy::Auto, RoutePolicy::Auto, Ok(()), good()).await;
        assert_eq!(one.unwrap(), good());
        two.unwrap();
        assert_eq!(gathered, 2);
    }

    #[tokio::test]
    async fn another_policy_on_either_side_is_refused_before_an_address_is_gathered() {
        for policy in [
            RoutePolicy::DirectOnly,
            RoutePolicy::PrivateOnly,
            RoutePolicy::LocalOnly,
        ] {
            for (asks, answers) in [(policy, RoutePolicy::Auto), (RoutePolicy::Auto, policy)] {
                let (one, two, gathered) = both(asks, answers, Ok(()), good()).await;
                assert!(
                    matches!(one, Err(Error::Refused(Refusal::Route))),
                    "{one:?}"
                );
                assert!(two.is_err());
                assert_eq!(gathered, 0, "{asks:?} {answers:?}");
            }
        }
    }

    /// A peer that hides its policy from the other side's check still gets a no.
    #[tokio::test]
    async fn the_answering_side_refuses_a_policy_that_it_hears() {
        for route in ["direct_only", "private_only", "local_only"] {
            let text = format!(r#"{{"is":"ask","route":"{route}"}}"#);
            let mut from = (text.len() as u16).to_be_bytes().to_vec();
            from.extend(text.bytes());
            let (mut to, mut from) = (Vec::new(), &from[..]);
            let result = answer(&mut to, &mut from, RoutePolicy::Auto, Ok(()), async |_| {
                panic!("gathered an address")
            });
            assert!(matches!(result.await, Err(Error::Refused(Refusal::Route))));
            assert!(String::from_utf8_lossy(&to).contains(r#""why":"route""#));
        }
    }

    #[tokio::test]
    async fn a_side_that_did_not_switch_it_on_gathers_nothing() {
        let off = Err(Refusal::Off);
        let (one, _, gathered) = both(RoutePolicy::Auto, RoutePolicy::Auto, off, good()).await;
        assert!(matches!(one, Err(Error::Refused(Refusal::Off))));
        assert_eq!(gathered, 0);
    }

    #[tokio::test]
    async fn bad_details_never_reach_the_webrtc_library() {
        let with = |change: &dyn Fn(&mut Details)| {
            let mut details = good();
            change(&mut details);
            details
        };
        let bad = [
            with(&|d| d.candidates[0].kind = "relay".into()),
            with(&|d| d.candidates[0].ip = "turn.example.org".into()),
            with(&|d| d.candidates[0].ip = "1.2.3.4\r\na=x".into()),
            with(&|d| d.candidates[0].ip = "224.0.0.251".into()),
            with(&|d| d.candidates[0].port = 0),
            with(&|d| d.candidates = vec![d.candidates[0].clone(); CANDIDATES + 1]),
            with(&|d| d.candidates.clear()),
            with(&|d| d.ufrag = "ab\r\n".into()),
            with(&|d| d.pwd = "short".into()),
            with(&|d| d.fingerprint = "AB".repeat(32)),
            with(&|d| d.pwd = "p".repeat(LONGEST)), // longer than a message may be
        ];
        for details in bad {
            let (_, two, gathered) = both(
                RoutePolicy::Auto,
                RoutePolicy::Auto,
                Ok(()),
                details.clone(),
            )
            .await;
            assert!(matches!(two, Err(Error::Invalid)), "{details:?}");
            assert_eq!(gathered, 1, "the answering side gathered for {details:?}");
        }
    }
}
