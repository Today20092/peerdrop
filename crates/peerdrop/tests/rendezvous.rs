//! Two devices that no direct path joins meet by a code (v2 §11.12), and the
//! file goes over the relay that the hint names. Or that relay is lost.

#![cfg(debug_assertions)]
#![allow(clippy::unwrap_used)]

mod common;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Receiver, SOON, until};
use iroh::SecretKey;
use peerdrop::link::{Link, Mode};
use peerdrop::relay_server::{Access, Config, Limits, Relay, Tls};
use peerdrop::state::{Files, Memory, State, Storage};
use peerdrop::v2;
use peerdrop::v2::relays::{Body, Entry, ROLE_RELAY, ROLE_RENDEZVOUS};
use peerdrop::v2::rendezvous::{Shown, Volunteers};
use peerdrop::{Error, Node, NodeOptions, Private, SendOptions};
use tokio::net::TcpListener;

async fn relay(tls: Tls, rendezvous: bool) -> (Relay, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("https://localhost:{port}/");
    let mut config = Config::new(url.parse().unwrap(), tls, Access::Open, Limits::default());
    config.rendezvous = rendezvous;
    (config.start(listener).unwrap(), url)
}

/// Set the relay options before any worker starts. The parent removes the
/// certificate and key when the test exits, even on failure.
fn relay_process() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PEERDROP_MEETING_CHILD") {
        return Some(dir.into());
    }
    let dir = tempfile::tempdir().unwrap();
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = dir.path().join("cert.pem");
    std::fs::write(&cert, made.cert.pem()).unwrap();
    std::fs::write(dir.path().join("key.pem"), made.signing_key.serialize_pem()).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env("PEERDROP_MEETING_CHILD", dir.path())
        .env("PEERDROP_TEST_LOOPBACK", "relays")
        .env("PEERDROP_TEST_RENDEZVOUS_AT_ONCE", "1")
        .env("PEERDROP_TEST_VOLUNTEERS", cert)
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && told.contains("1 passed"),
        "{told}"
    );
    None
}

/// Two devices that only a relay joins, and a code that one of them shows.
struct Meeting {
    /// Holds the hint. No file goes over it, unless it is `payload` too.
    volunteer: Relay,
    /// The relay of the hint, if it is another one.
    payload: Option<Relay>,
    /// The home of the caller.
    own: Relay,
    here: String,
    there: String,
    volunteers: Volunteers,
    receiver: Receiver,
    shown: Shown,
    caller: Node,
    dir: tempfile::TempDir,
    content: Vec<u8>,
}

async fn meeting(apart: bool) -> Option<Meeting> {
    let made = relay_process()?;
    let cert = made.join("cert.pem");
    let authority = std::fs::read(&cert).unwrap();
    let tls = || Tls::files(&cert, &made.join("key.pem")).unwrap();
    let (volunteer, at) = relay(tls(), true).await;
    let (payload, there) = match apart {
        true => {
            let (relay, url) = relay(tls(), false).await;
            (Some(relay), url)
        }
        false => (None, at.clone()),
    };
    let (own, here) = relay(tls(), false).await;
    let options = |url: &String| NodeOptions {
        internet: true,
        meeting: true,
        volunteers: vec![url.clone()],
        private: Private {
            authorities: authority.clone(),
            ..Private::default()
        },
        ..NodeOptions::default()
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let secret = SecretKey::generate();
    let body = Body {
        key: secret.public().to_string(),
        url: at,
        signed: now.as_secs() - 60,
        expires: now.as_secs() + 7200,
        limits: None,
    };
    let entry = Entry::sign_with_roles(&secret, &body, &[ROLE_RELAY, ROLE_RENDEZVOUS]);
    let volunteers = Volunteers::new(&[entry]);

    let receiver = Receiver::for_a_meeting(options(&there)).await;
    receiver.host.short_code.store(true, Ordering::Relaxed);
    let state = &receiver.host.state;
    let minute = Duration::from_secs(60);
    let shown = receiver.node.show_code(state, &volunteers, minute);
    let shown = shown.await.unwrap();
    let caller = Node::start(options(&here)).await.unwrap();
    until("the caller is at home", || own.devices() == 1).await;
    let dir = tempfile::tempdir().unwrap();
    let content = common::noise(3 << 20);
    std::fs::write(dir.path().join("f.bin"), &content).unwrap();
    Some(Meeting {
        volunteer,
        payload,
        own,
        here,
        there,
        volunteers,
        receiver,
        shown,
        caller,
        dir,
        content,
    })
}

impl Meeting {
    fn file(&self) -> Vec<PathBuf> {
        vec![self.dir.path().join("f.bin")]
    }

    async fn find(&self) -> Link {
        let found = self.caller.find_code(self.shown.code(), &self.volunteers);
        let link = found.await.unwrap();
        assert_eq!(link.relays, std::slice::from_ref(&self.there));
        assert!(link.addrs.is_empty());
        link
    }

    /// Nobody went over the volunteer or the caller's own relay instead, and
    /// nothing was saved.
    fn nothing_else_was_tried(&self) {
        assert_eq!((self.volunteer.accepts(), self.own.accepts()), (0, 1));
        assert!(!self.receiver.host.inbox.join("f.bin").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_over_the_relay_of_the_hint() {
    let Some(mut met) = meeting(false).await else {
        return;
    };
    let link = met.find().await;
    let mine = State::new(Memory::default());
    let code = met.shown.code();
    let session = met.caller.connect_by_code(&link, 2 * SOON, &mine, code);
    let session = session.await.unwrap();
    let items = v2::from_paths(&met.file()).unwrap().items;
    let report = session.send(items, None, SendOptions::default()).await;
    assert!(report.unwrap().arrived());
    assert!(met.receiver.report().await.arrived());
    let saved = std::fs::read(met.receiver.host.inbox.join("f.bin")).unwrap();
    assert!(saved == met.content);
    assert_eq!(met.volunteer.devices(), 2);
    // The only volunteer is that relay, so it holds the hint all the same.
    assert!(!met.shown.relay_on_another_network());
    // The relay of the hint did not become one of the caller's own.
    let own = met.caller.link(Mode::Push, None).await.relays;
    assert_eq!(own, [met.here.as_str()]);
    met.shown.close().await;
    met.caller.close().await;
    until("the caller left", || met.volunteer.devices() == 1).await;
}

/// The volunteers still lead to the other device, and that is all.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_lost_before_the_call_ends_it_in_time_without_an_offer() {
    let Some(met) = meeting(true).await else {
        return;
    };
    met.payload.as_ref().unwrap().stop().await;
    let link = met.find().await;
    let state = met.dir.path().join("state");
    let mine = State::new(Files::open(&state).unwrap());
    let within = Duration::from_secs(5);
    let since = Instant::now();
    let code = met.shown.code();
    let error = met.caller.connect_by_code(&link, within, &mine, code).await;
    assert!(matches!(error.err().unwrap(), Error::Timeout));
    assert!(since.elapsed() < within + Duration::from_secs(1));
    assert!(met.receiver.host.offers.lock().unwrap().is_empty());
    // No try of the code was spent.
    let tried = Files::open(state).unwrap().list("tried-").unwrap();
    assert!(tried.is_empty());
    let kept = Files::open(met.receiver.home().join("state")).unwrap();
    let key = format!("code-{}", code.slot());
    let record = kept.load(&key).unwrap().unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["guesses"], 0);
    assert_eq!(met.shown.end(&met.receiver.host.state).unwrap(), None);
    met.nothing_else_was_tried();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_lost_after_the_offer_ends_the_transfer_in_time() {
    let Some(met) = meeting(true).await else {
        return;
    };
    let link = met.find().await;
    let mine = State::new(Memory::default());
    let code = met.shown.code();
    let session = met.caller.connect_by_code(&link, 2 * SOON, &mine, code);
    let session = session.await.unwrap();
    // The person thinks about it while the relay goes.
    met.receiver.host.answer.send_replace(None);
    let items = v2::from_paths(&met.file()).unwrap().items;
    let lost = async {
        let offers = || met.receiver.host.offers.lock().unwrap().len();
        until("the offer arrives", || offers() == 1).await;
        met.payload.as_ref().unwrap().stop().await;
        Instant::now()
    };
    let sending = session.send(items, None, SendOptions::default());
    let (report, since) = tokio::join!(sending, lost);
    // 30 s of silence end a connection. This took 35 s, and a busy computer gets more.
    assert!(since.elapsed() < Duration::from_secs(60));
    let report = report.unwrap();
    assert!(!report.arrived());
    assert!(matches!(report.error, Some(Error::Connection(_))));
    met.nothing_else_was_tried();
}
