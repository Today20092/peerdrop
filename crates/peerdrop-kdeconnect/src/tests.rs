//! A peer that is written by hand against this crate, on loopback. Only the
//! real program shows that both understand each other: see #564.
#![allow(clippy::unwrap_used)]

mod files;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use n0_future::boxed::BoxFuture;
use peerdrop::wire::{DeclineReason, DeviceKind, Item};
use peerdrop::{Accepted, Cancel, Canceller};
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(any(target_os = "linux", windows))]
use tokio::net::TcpSocket;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

use crate::wire::{self, Lines};
use crate::{
    Error, Host, Identity, KdeConnect, Offer, PairQuestion, Paired, Profile, ReceiveReport, Seen,
    lock, run, tls,
};

const LOCALHOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// For what should come. Long, as a busy runner is slow.
const SOON: Duration = Duration::from_secs(20);
/// For what should not come.
const NEVER: Duration = Duration::from_millis(300);

async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(SOON, future).await.expect("in time")
}

#[derive(Debug, PartialEq)]
enum Told {
    Seen(Seen),
    Lost(String),
    Unpaired(String),
}

type Answer = Result<Accepted, DeclineReason>;

/// What happened to files that came.
enum Files {
    Asked(Offer, Cancel, oneshot::Sender<Answer>),
    Arriving(String),
    Finished(ReceiveReport),
}

struct App {
    saved: Mutex<HashMap<String, String>>,
    full: bool,
    told: mpsc::UnboundedSender<Told>,
    asked: mpsc::UnboundedSender<(PairQuestion, Cancel, oneshot::Sender<bool>)>,
    files: mpsc::UnboundedSender<Files>,
}

impl Host for App {
    fn profile(&self) -> Profile {
        Profile {
            name: "Here".into(),
            kind: DeviceKind::Cli,
        }
    }
    fn interfaces(&self) -> Vec<(Ipv4Addr, u8)> {
        Vec::new()
    }
    fn paired(&self, id: &str) -> Option<String> {
        lock(&self.saved).get(id).cloned()
    }
    fn save(&self, paired: Paired) -> bool {
        if !self.full {
            lock(&self.saved).insert(paired.id, paired.fingerprint);
        }
        !self.full
    }
    fn unpaired(&self, id: &str) {
        lock(&self.saved).remove(id);
        let _ = self.told.send(Told::Unpaired(id.into()));
    }
    fn seen(&self, seen: Seen) {
        let _ = self.told.send(Told::Seen(seen));
    }
    fn lost(&self, id: &str) {
        let _ = self.told.send(Told::Lost(id.into()));
    }
    fn pairing(&self, question: PairQuestion, gone: Cancel) -> BoxFuture<bool> {
        let (answer, answered) = oneshot::channel();
        let _ = self.asked.send((question, gone, answer));
        // A test that drops the answer is a person who says nothing.
        Box::pin(async {
            match answered.await {
                Ok(yes) => yes,
                Err(_) => std::future::pending().await,
            }
        })
    }
    fn incoming(&self, offer: Offer, gone: Cancel) -> BoxFuture<Answer> {
        let (answer, answered) = oneshot::channel();
        let _ = self.files.send(Files::Asked(offer, gone, answer));
        Box::pin(async {
            match answered.await {
                Ok(answer) => answer,
                Err(_) => std::future::pending().await,
            }
        })
    }
    fn arriving(&self, _: &str, item: &Item) {
        let name = item.path.clone().unwrap();
        let _ = self.files.send(Files::Arriving(name));
    }
    fn finished(&self, _: String, report: ReceiveReport) {
        let _ = self.files.send(Files::Finished(report));
    }
}

/// This crate, running.
struct Here {
    kde: KdeConnect,
    app: Arc<App>,
    told: mpsc::UnboundedReceiver<Told>,
    asked: mpsc::UnboundedReceiver<(PairQuestion, Cancel, oneshot::Sender<bool>)>,
    files: mpsc::UnboundedReceiver<Files>,
    stop: Canceller,
    running: JoinHandle<Result<(), Error>>,
    udp: SocketAddr,
}

fn free_udp() -> SocketAddr {
    let socket = std::net::UdpSocket::bind((LOCALHOST, 0)).unwrap();
    socket.local_addr().unwrap()
}

impl Here {
    async fn start() -> Self {
        Self::with(|_| (), false).await
    }

    async fn with(change: impl FnOnce(&mut KdeConnect), full: bool) -> Self {
        let mut kde = KdeConnect::new(Identity::generate().unwrap());
        let udp = free_udp();
        kde.net.listen = Some((LOCALHOST, 0).into());
        kde.net.udp = udp;
        kde.net.ports = 1..=u16::MAX;
        kde.net.payload = 0..=0;
        change(&mut kde);
        let (told, heard) = mpsc::unbounded_channel();
        let (asked, questions) = mpsc::unbounded_channel();
        let (files, offered) = mpsc::unbounded_channel();
        let app = Arc::new(App {
            saved: Mutex::default(),
            full,
            told,
            asked,
            files,
        });
        let stop = Canceller::default();
        let (ours, host, token) = (kde.clone(), app.clone(), stop.token());
        let running = tokio::spawn(async move { ours.run(host, token).await });
        soon(async {
            while kde.port().is_none() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await;
        Self {
            kde,
            app,
            told: heard,
            asked: questions,
            files: offered,
            stop,
            running,
            udp,
        }
    }

    fn addr(&self) -> SocketAddr {
        (LOCALHOST, self.kde.port().unwrap()).into()
    }

    fn knows(&self, phone: &Identity) -> bool {
        let fingerprint = tls::fingerprint_of(phone.certificate());
        self.app.paired(phone.device_id()) == Some(fingerprint)
    }

    fn save(&self, phone: &Identity) {
        let fingerprint = tls::fingerprint_of(phone.certificate());
        lock(&self.app.saved).insert(phone.device_id().into(), fingerprint);
    }

    async fn seen(&mut self) -> Seen {
        match soon(self.told.recv()).await {
            Some(Told::Seen(seen)) => seen,
            other => panic!("{other:?}"),
        }
    }

    async fn no_question(&mut self) {
        let asked = tokio::time::timeout(NEVER, self.asked.recv()).await;
        assert!(asked.is_err(), "asked");
    }

    async fn is_untouched(&mut self) {
        let told = tokio::time::timeout(NEVER, self.told.recv()).await;
        assert!(told.is_err(), "{told:?}");
        assert!(self.asked.try_recv().is_err());
    }
}

/// The other device.
struct Phone {
    stream: TlsStream<TcpStream>,
    lines: Lines,
}

fn identity(id: &str) -> Value {
    json!({ "id": 0, "type": "kdeconnect.identity", "body": {
        "deviceId": id, "protocolVersion": 8, "deviceName": "Phone", "deviceType": "phone",
        "tcpPort": 1716, "incomingCapabilities": [], "outgoingCapabilities": [] }})
}

impl Phone {
    /// Connects as `me`, and says `open` before TLS and `inside` in it.
    async fn says(here: &Here, me: &Identity, open: &Value, inside: &Value) -> Option<Self> {
        let tcp = TcpStream::connect(here.addr()).await.unwrap();
        Self::over(tcp, me, open, inside).await
    }

    async fn over(mut tcp: TcpStream, me: &Identity, open: &Value, inside: &Value) -> Option<Self> {
        tcp.write_all(format!("{open}\n").as_bytes()).await.ok()?;
        let config = me.server_config().unwrap();
        let stream = soon(TlsAcceptor::from(config).accept(tcp)).await.ok()?;
        Self::meet(stream.into(), inside).await
    }

    async fn meet(stream: TlsStream<TcpStream>, inside: &Value) -> Option<Self> {
        let mut phone = Self {
            stream,
            lines: Lines::default(),
        };
        phone.send(inside).await;
        let here = phone.hear().await?;
        assert_eq!(here["type"], "kdeconnect.identity");
        Some(phone)
    }

    async fn connect(here: &Here, me: &Identity) -> Self {
        let says = identity(me.device_id());
        Self::says(here, me, &says, &says).await.unwrap()
    }

    async fn send(&mut self, packet: &Value) {
        let _ = self
            .stream
            .write_all(format!("{packet}\n").as_bytes())
            .await;
        let _ = self.stream.flush().await;
    }

    async fn pair(&mut self, body: Value) {
        let packet = json!({ "id": 0, "type": "kdeconnect.pair", "body": body });
        self.send(&packet).await;
    }

    /// The next packet, or `None` once the connection is closed.
    async fn hear(&mut self) -> Option<Value> {
        let line = soon(self.lines.next(&mut self.stream, 1 << 20)).await;
        Some(serde_json::from_slice(&line.ok()??).unwrap())
    }

    async fn hears_pair(&mut self, yes: bool) -> Value {
        let heard = self.hear().await.expect("open");
        assert_eq!(heard["type"], "kdeconnect.pair");
        assert_eq!(heard["body"]["pair"], yes);
        heard
    }

    /// The code as this side shows it.
    fn code(&self, me: &Identity, timestamp: u64) -> String {
        let here = self.stream.get_ref().1.peer_certificates().unwrap();
        let here = tls::public_key_of(&here[0]).unwrap();
        wire::code(
            &tls::public_key_of(me.certificate()).unwrap(),
            &here,
            timestamp,
        )
    }
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs()
}

fn asks() -> Value {
    json!({ "pair": true, "timestamp": now() })
}

#[tokio::test]
async fn a_phone_that_asks_is_paired_after_a_yes_here() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    let seen = here.seen().await;
    assert_eq!((seen.id.as_str(), seen.paired), (me.device_id(), false));
    assert_eq!(seen.info.name, "Phone");
    let at = now();
    // Android writes numbers as text.
    phone
        .pair(json!({ "pair": true, "timestamp": at.to_string() }))
        .await;
    let (question, _, answer) = soon(here.asked.recv()).await.unwrap();
    assert!(!question.asked_here);
    assert!(format!("{question:?}") == "PairQuestion");
    assert_eq!(question.code, phone.code(&me, at));
    assert!(!here.knows(&me), "not before the yes");
    answer.send(true).unwrap();
    phone.hears_pair(true).await;
    assert!(here.knows(&me));
    assert!(here.seen().await.paired);

    // Known when it comes back, by its certificate.
    drop(phone);
    assert_eq!(
        soon(here.told.recv()).await,
        Some(Told::Lost(me.device_id().into()))
    );
    let mut phone = Phone::connect(&here, &me).await;
    assert!(here.seen().await.paired);
    // And forgotten when it says so.
    phone.pair(json!({ "pair": false })).await;
    let told = soon(here.told.recv()).await;
    assert_eq!(told, Some(Told::Unpaired(me.device_id().into())));
    assert!(!here.knows(&me));
}

#[tokio::test]
async fn a_no_here_is_told_and_three_lock_the_address() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    for _ in 0..3 {
        phone.pair(asks()).await;
        let (.., answer) = soon(here.asked.recv()).await.unwrap();
        answer.send(false).unwrap();
        phone.hears_pair(false).await;
    }
    phone.pair(asks()).await;
    phone.hears_pair(false).await;
    here.no_question().await;
    assert!(!here.knows(&me));
    // The person here still can.
    let (kde, id) = (here.kde.clone(), me.device_id().to_owned());
    let pairing = tokio::spawn(async move { kde.pair(&id).await });
    phone.hears_pair(true).await;
    phone.pair(json!({ "pair": true })).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(true).unwrap();
    assert!(soon(pairing).await.unwrap().is_ok());
}

#[tokio::test]
async fn a_yes_that_nobody_asked_for_and_an_old_request_do_nothing() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    for body in [
        json!({ "pair": true }),
        json!({ "pair": true, "timestamp": -1 }),
        json!({ "pair": "true", "timestamp": now() }),
        json!({ "pair": false }),
        json!([true]),
    ] {
        phone.pair(body).await;
    }
    here.no_question().await;
    for wrong in [now() - 31 * 60, now() + 31 * 60, 0, u64::MAX] {
        phone
            .pair(json!({ "pair": true, "timestamp": wrong }))
            .await;
        phone.hears_pair(false).await;
    }
    here.no_question().await;
    assert!(!here.knows(&me));
}

#[tokio::test]
async fn pairing_from_here_needs_both_to_say_yes() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let kde = here.kde.clone();
    assert_eq!(kde.pair(me.device_id()).await, Err(Error::NotConnected));
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    let pair = || {
        let (kde, id) = (here.kde.clone(), me.device_id().to_owned());
        tokio::spawn(async move { kde.pair(&id).await })
    };

    // The phone alone.
    let pairing = pair();
    let asked = phone.hears_pair(true).await;
    let (question, gone, answer) = soon(here.asked.recv()).await.unwrap();
    let at = asked["body"]["timestamp"].as_u64().unwrap();
    assert!(question.asked_here);
    assert_eq!(question.code, phone.code(&me, at));
    phone.pair(json!({ "pair": true })).await;
    tokio::time::sleep(NEVER).await;
    assert!(!here.knows(&me) && !gone.is_cancelled());
    answer.send(false).unwrap();
    assert_eq!(soon(pairing).await.unwrap(), Err(Error::Refused));
    phone.hears_pair(false).await;

    // The person here alone.
    let pairing = pair();
    phone.hears_pair(true).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(true).unwrap();
    tokio::time::sleep(NEVER).await;
    assert!(!here.knows(&me));
    phone.pair(json!({ "pair": false })).await;
    assert_eq!(soon(pairing).await.unwrap(), Err(Error::Declined));

    // Both.
    let pairing = pair();
    phone.hears_pair(true).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(true).unwrap();
    phone.pair(json!({ "pair": true })).await;
    let paired = soon(pairing).await.unwrap().unwrap();
    assert_eq!(
        (paired.id.as_str(), paired.name.as_str()),
        (me.device_id(), "Phone")
    );
    assert!(here.knows(&me));

    here.kde.unpair(me.device_id()).await.unwrap();
    phone.hears_pair(false).await;
}

#[tokio::test]
async fn a_question_that_nobody_answers_ends() {
    let short = |kde: &mut KdeConnect| kde.net.answer = Duration::from_millis(200);
    let mut here = Here::with(short, false).await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    phone.pair(asks()).await;
    let (_, gone, answer) = soon(here.asked.recv()).await.unwrap();
    phone.hears_pair(false).await;
    assert!(gone.is_cancelled());
    assert!(answer.send(true).is_err(), "the question is gone");
    here.seen().await;
    assert_eq!(
        here.kde.pair(me.device_id()).await,
        Err(Error::Timeout),
        "and one from here"
    );
    assert!(!here.knows(&me));
}

/// As KDE Connect sees it: who asks to pair anew is not paired any more.
#[tokio::test]
async fn a_paired_device_that_asks_again_needs_a_new_yes() {
    for how in 0..5 {
        let short = |kde: &mut KdeConnect| {
            if how == 2 {
                kde.net.answer = Duration::from_millis(200);
            }
        };
        let mut here = Here::with(short, false).await;
        let me = Identity::generate().unwrap();
        here.save(&me);
        let mut phone = Phone::connect(&here, &me).await;
        assert!(here.seen().await.paired);
        let id = me.device_id().to_owned();
        let mut answer = None;
        if how == 4 {
            // From here.
            let (kde, id) = (here.kde.clone(), id.clone());
            let pairing = tokio::spawn(async move { kde.pair(&id).await });
            phone.hears_pair(true).await;
            let _answer = soon(here.asked.recv()).await.unwrap();
            assert!(!here.knows(&me));
            phone.pair(json!({ "pair": false })).await;
            assert_eq!(soon(pairing).await.unwrap(), Err(Error::Declined));
        } else {
            let at = if how == 3 { now() - 31 * 60 } else { now() };
            phone.pair(json!({ "pair": true, "timestamp": at })).await;
            if how != 3 {
                answer = soon(here.asked.recv()).await;
                assert!(!here.knows(&me), "{how}");
            }
        }
        match how {
            0 => phone.pair(json!({ "pair": false })).await,
            1 => answer.take().unwrap().2.send(false).unwrap(),
            _ => {}
        }
        // No, no time left, or a request that is too old.
        if (1..=3).contains(&how) {
            phone.hears_pair(false).await;
        }
        let told = soon(here.told.recv()).await;
        assert_eq!(told, Some(Told::Unpaired(id)), "{how}");
        here.is_untouched().await;
        assert!(!here.knows(&me), "{how}");
    }
}

/// The app forgot it, and a yes that was on its way saved it again.
#[tokio::test]
async fn an_unpair_from_here_forgets_what_was_saved_meanwhile() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    here.save(&me);
    here.kde.unpair(me.device_id()).await.unwrap();
    phone.hears_pair(false).await;
    assert!(!here.knows(&me));
}

/// A yes for the first code must not count for the second.
#[tokio::test]
async fn an_answer_counts_only_for_its_own_question() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    phone.pair(asks()).await;
    let (_, gone, first) = soon(here.asked.recv()).await.unwrap();
    phone.pair(asks()).await;
    phone.hears_pair(false).await;
    let (.., second) = soon(here.asked.recv()).await.unwrap();
    assert!(gone.is_cancelled());
    let _ = first.send(true);
    tokio::time::sleep(NEVER).await;
    assert!(!here.knows(&me));
    second.send(true).unwrap();
    phone.hears_pair(true).await;
    assert!(here.knows(&me));
}

#[tokio::test]
async fn one_question_at_a_time_and_the_person_here_comes_first() {
    let mut here = Here::start().await;
    let (me, other) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut stranger = Phone::connect(&here, &other).await;
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    here.seen().await;
    stranger.pair(asks()).await;
    let (_, gone, _answer) = soon(here.asked.recv()).await.unwrap();
    phone.pair(asks()).await;
    phone.hears_pair(false).await;
    here.no_question().await;
    let (kde, id) = (here.kde.clone(), me.device_id().to_owned());
    let pairing = tokio::spawn(async move { kde.pair(&id).await });
    stranger.hears_pair(false).await;
    assert!(gone.is_cancelled());
    phone.hears_pair(true).await;
    // It says yes in the stranger's place: that is not the one who was asked.
    stranger.pair(json!({ "pair": true })).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(true).unwrap();
    tokio::time::sleep(NEVER).await;
    assert!(!here.knows(&me) && !here.knows(&other));
    phone.pair(json!({ "pair": true })).await;
    assert!(soon(pairing).await.unwrap().is_ok());
    assert!(here.knows(&me) && !here.knows(&other));
}

#[tokio::test]
async fn a_pairing_that_cannot_be_saved_is_none() {
    let mut here = Here::with(|_| (), true).await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    phone.pair(asks()).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(true).unwrap();
    phone.hears_pair(false).await;
    assert!(!here.knows(&me));
}

/// The same ID with another certificate, in both directions.
#[tokio::test]
async fn a_paired_device_with_another_certificate_is_refused() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let thief = Identity::generate().unwrap();
    let says = identity(me.device_id());
    assert!(Phone::says(&here, &thief, &says, &says).await.is_none());

    let mut announced = says.clone();
    let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
    announced["body"]["tcpPort"] = listener.local_addr().unwrap().port().into();
    let udp = UdpSocket::bind((LOCALHOST, 0)).await.unwrap();
    let message = announced.to_string();
    udp.send_to(message.as_bytes(), here.udp).await.unwrap();
    assert!(called(&listener, &thief, &says).await.is_none());

    here.is_untouched().await;
    assert!(here.knows(&me));
    udp.send_to(message.as_bytes(), here.udp).await.unwrap();
    let mut phone = called(&listener, &me, &says).await.unwrap();
    assert!(here.seen().await.paired);

    // While it is connected, the other one does not get in its way.
    assert!(Phone::says(&here, &thief, &says, &says).await.is_none());
    here.kde.unpair(me.device_id()).await.unwrap();
    phone.hears_pair(false).await;
}

/// Takes a call from here, as the device that announced itself.
async fn called(listener: &TcpListener, me: &Identity, inside: &Value) -> Option<Phone> {
    let (mut tcp, _) = soon(listener.accept()).await.unwrap();
    // Byte by byte, so that TLS keeps what is its own.
    let mut line = Vec::new();
    while line.last() != Some(&b'\n') {
        line.push(soon(tcp.read_u8()).await.unwrap());
    }
    let open: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(open["body"]["targetDeviceId"], inside["body"]["deviceId"]);
    assert_eq!(open["body"]["targetProtocolVersion"], 8);
    let config = me.client_config().unwrap();
    let name = ServerName::IpAddress(LOCALHOST.into());
    let stream = soon(TlsConnector::from(config).connect(name, tcp)).await;
    Phone::meet(stream.ok()?.into(), inside).await
}

/// An unpaired device cannot take the place of another with its ID.
#[tokio::test]
async fn a_second_stranger_with_the_same_id_is_refused() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let _phone = Phone::connect(&here, &me).await;
    here.seen().await;
    let says = identity(me.device_id());
    let mut other = Phone::says(&here, &Identity::generate().unwrap(), &says, &says).await;
    assert_eq!(other.as_mut().unwrap().hear().await, None, "closed");
    here.is_untouched().await;
}

#[tokio::test]
async fn who_says_something_wrong_first_is_refused() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let right = identity(me.device_id());
    let change = |field: &str, value: Value| {
        let mut packet = right.clone();
        packet["body"][field] = value;
        packet
    };
    let own = here.kde.shared.identity.device_id().to_owned();
    let other = "b".repeat(32);
    for (open, inside) in [
        (change("protocolVersion", 7.into()), &right),
        (change("deviceId", "x".into()), &right),
        (
            change("deviceId", own.clone().into()),
            &change("deviceId", own.into()),
        ),
        (change("targetDeviceId", other.clone().into()), &right),
        (change("targetProtocolVersion", 7.into()), &right),
        (json!({ "type": "kdeconnect.pair", "body": {} }), &right),
        (json!("x".repeat(9000)), &right),
        (right.clone(), &change("deviceId", other.into())),
        (right.clone(), &change("protocolVersion", 9.into())),
        (right.clone(), &change("protocolVersion", 7.into())),
        (
            right.clone(),
            &json!({ "type": "kdeconnect.pair", "body": asks() }),
        ),
        (right.clone(), &json!("x".repeat(70_000))),
    ] {
        let phone = Phone::says(&here, &me, &open, inside).await;
        if let Some(mut phone) = phone {
            assert_eq!(phone.hear().await, None, "closed");
        }
        assert!(here.told.try_recv().is_err(), "{open}");
        // Each of them counts against the address for a while.
        tokio::time::sleep(Duration::from_millis(450)).await;
    }
    here.is_untouched().await;
}

#[tokio::test]
async fn who_shows_no_certificate_or_speaks_too_early_is_refused() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let says = identity(me.device_id());

    // A device that is called back is the TLS client.
    let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
    let mut announced = says.clone();
    announced["body"]["tcpPort"] = listener.local_addr().unwrap().port().into();
    let udp = UdpSocket::bind((LOCALHOST, 0)).await.unwrap();
    let message = announced.to_string();
    udp.send_to(message.as_bytes(), here.udp).await.unwrap();
    let (mut tcp, _) = soon(listener.accept()).await.unwrap();
    while soon(tcp.read_u8()).await.unwrap() != b'\n' {}
    let mut config = Arc::unwrap_or_clone(me.client_config().unwrap());
    config.client_auth_cert_resolver = Arc::new(Nothing);
    let name = ServerName::IpAddress(LOCALHOST.into());
    let stream = soon(TlsConnector::from(Arc::new(config)).connect(name, tcp)).await;
    // With TLS 1.3 the client hears of it only at its first read.
    if let Ok(mut stream) = stream {
        let _ = stream.write_all(format!("{says}\n").as_bytes()).await;
        assert!(!matches!(soon(stream.read(&mut [0; 64])).await, Ok(n) if n > 0));
    }

    // More than one line before TLS.
    let mut tcp = TcpStream::connect(here.addr()).await.unwrap();
    let two = format!("{says}\n{says}\n");
    tcp.write_all(two.as_bytes()).await.unwrap();
    assert!(!matches!(soon(tcp.read(&mut [0; 64])).await, Ok(n) if n > 0));
    here.is_untouched().await;
}

#[derive(Debug)]
struct Nothing;

impl rustls::client::ResolvesClientCert for Nothing {
    fn resolve(
        &self,
        _: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        None
    }
    fn has_certs(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn a_stranger_gets_no_further_than_pairing() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    for kind in [
        "share.request",
        "clipboard",
        "notification",
        "mousepad.request",
        "runcommand.request",
    ] {
        let kind = format!("kdeconnect.{kind}");
        let file = json!({ "filename": "a", "pair": true, "timestamp": now() });
        phone
            .send(
                &json!({ "id": 0, "type": kind, "body": file, "payloadSize": 1,
                "payloadTransferInfo": { "port": 1739 } }),
            )
            .await;
    }
    here.is_untouched().await;
    // It is still there, and heard once it asks.
    phone.pair(asks()).await;
    soon(here.asked.recv()).await.unwrap();

    for broken in ["{".to_owned(), "x".repeat(70_000)] {
        let other = Identity::generate().unwrap();
        let mut phone = Phone::connect(&here, &other).await;
        here.seen().await;
        let _ = phone
            .stream
            .write_all(format!("{broken}\n").as_bytes())
            .await;
        assert_eq!(phone.hear().await, None, "closed");
        let lost = soon(here.told.recv()).await;
        assert_eq!(lost, Some(Told::Lost(other.device_id().into())));
    }
}

/// An announcement is only a claim: this device calls nobody else for it, and
/// no port that KDE Connect does not use.
#[tokio::test]
async fn an_announcement_is_answered_only_on_the_ports_of_kde_connect() {
    let only = |kde: &mut KdeConnect| kde.net.ports = crate::PORTS;
    let mut here = Here::with(only, false).await;
    let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
    let mut says = identity(Identity::generate().unwrap().device_id());
    says["body"]["tcpPort"] = listener.local_addr().unwrap().port().into();
    let udp = UdpSocket::bind((LOCALHOST, 0)).await.unwrap();
    for message in [says.to_string(), "{}".into(), "junk".into()] {
        udp.send_to(message.as_bytes(), here.udp).await.unwrap();
    }
    let called = tokio::time::timeout(NEVER, listener.accept()).await;
    assert!(called.is_err());
    here.is_untouched().await;
}

/// Announces a device that listens, `bytes` long.
async fn announces(here: &Here, me: &Identity, bytes: usize) -> TcpListener {
    announces_from(here, me, bytes, LOCALHOST).await
}

async fn announces_from(here: &Here, me: &Identity, bytes: usize, ip: Ipv4Addr) -> TcpListener {
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let mut says = identity(me.device_id());
    says["body"]["tcpPort"] = listener.local_addr().unwrap().port().into();
    let mut message = says.to_string();
    message.extend(std::iter::repeat_n(
        ' ',
        bytes.saturating_sub(message.len()),
    ));
    let udp = UdpSocket::bind((ip, 0)).await.unwrap();
    udp.send_to(message.as_bytes(), here.udp).await.unwrap();
    listener
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn pending_calls_make_room_for_a_paired_device() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let mut held = Vec::new();
    for n in 0..8 {
        let ip = Ipv4Addr::new(127, 0, 0, 2 + n / 3);
        let listener = announces_from(&here, &Identity::generate().unwrap(), 0, ip).await;
        let (mut tcp, _) = soon(listener.accept()).await.unwrap();
        while soon(tcp.read_u8()).await.unwrap() != b'\n' {}
        held.push(tcp);
    }
    let listener = announces(&here, &me, 0).await;
    let _phone = called(&listener, &me, &identity(me.device_id()))
        .await
        .unwrap();
    assert!(here.seen().await.paired);
    assert!(!matches!(soon(held[0].read(&mut [0])).await, Ok(n) if n > 0));
    for tcp in &held[1..] {
        assert_eq!(
            tcp.try_read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn an_announcement_that_is_too_long_is_not_read() {
    let here = Here::start().await;
    let me = Identity::generate().unwrap();
    let long = announces(&here, &me, 8 * 1024 + 1).await;
    let called = tokio::time::timeout(NEVER, long.accept()).await;
    assert!(called.is_err());
    let right = announces(&here, &me, 8 * 1024).await;
    soon(right.accept()).await.unwrap();
}

#[tokio::test]
async fn a_called_device_counts_against_its_address() {
    let here = Here::start().await;
    let mut held = Vec::new();
    for _ in 0..run::PER_IP {
        held.push(TcpStream::connect(here.addr()).await.unwrap());
    }
    // It has taken all of them by then.
    let mut more = TcpStream::connect(here.addr()).await.unwrap();
    assert!(!matches!(soon(more.read(&mut [0])).await, Ok(n) if n > 0));
    let listener = announces(&here, &Identity::generate().unwrap(), 0).await;
    let called = tokio::time::timeout(NEVER, listener.accept()).await;
    assert!(called.is_err());
}

/// More than the first few, so it takes some seconds.
#[tokio::test]
async fn only_a_paired_device_or_a_question_ends_the_announcements() {
    let udp = UdpSocket::bind((LOCALHOST, 0)).await.unwrap();
    let to = udp.local_addr().unwrap().port();
    let quiet = Duration::from_millis(100);
    let often = |kde: &mut KdeConnect| {
        (kde.net.announce, kde.net.quiet) = (to, quiet);
    };
    let mut here = Here::with(often, false).await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    here.kde.call(LOCALHOST);
    let mut buf = [0; 4096];
    let none = async |buf: &mut [u8]| {
        tokio::time::sleep(quiet).await;
        while udp.try_recv(buf).is_ok() {}
        let more = tokio::time::timeout(5 * quiet, udp.recv(buf)).await;
        assert!(more.is_err());
    };
    for _ in 0..8 {
        soon(udp.recv(&mut buf)).await.unwrap();
    }
    phone.pair(asks()).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    none(&mut buf).await;
    answer.send(false).unwrap();
    for _ in 0..3 {
        soon(udp.recv(&mut buf)).await.unwrap();
    }
    here.save(&me);
    none(&mut buf).await;
}

#[tokio::test]
async fn an_unpaired_connection_counts_against_its_address_again() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let mut phone = Phone::connect(&here, &me).await;
    assert!(here.seen().await.paired);
    here.kde.unpair(me.device_id()).await.unwrap();
    phone.hears_pair(false).await;
    let mut held = Vec::new();
    for _ in 1..run::PER_IP {
        held.push(TcpStream::connect(here.addr()).await.unwrap());
    }
    let other = Identity::generate().unwrap();
    let says = identity(other.device_id());
    assert!(Phone::says(&here, &other, &says, &says).await.is_none());
}

#[tokio::test]
async fn one_address_has_only_so_many_connections() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let mut phone = Phone::connect(&here, &me).await;
    assert!(here.seen().await.paired);
    let mut held = Vec::new();
    for _ in 0..run::PER_IP {
        held.push(TcpStream::connect(here.addr()).await.unwrap());
    }
    let mut more = TcpStream::connect(here.addr()).await.unwrap();
    assert!(!matches!(soon(more.read(&mut [0])).await, Ok(n) if n > 0));
    for tcp in &held {
        let open = tcp.try_read(&mut [0]).unwrap_err();
        assert_eq!(open.kind(), std::io::ErrorKind::WouldBlock);
    }
    // There is no room to keep the phone once it ends the pairing.
    phone.pair(json!({ "pair": false })).await;
    assert_eq!(phone.hear().await, None);
}

/// Connects from another loopback address.
#[cfg(any(target_os = "linux", windows))]
async fn from(n: usize, here: &Here) -> TcpStream {
    let socket = TcpSocket::new_v4().unwrap();
    let from = Ipv4Addr::new(127, 0, 1, n as u8 + 1);
    socket.bind((from, 0).into()).unwrap();
    socket.connect(here.addr()).await.unwrap()
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn silent_connections_do_not_keep_a_paired_device_out() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let mut held = Vec::new();
    for n in 0..4 * run::PER_IP {
        held.push(from(n / run::PER_IP, &here).await);
    }
    let _phone = Phone::connect(&here, &me).await;
    assert!(here.seen().await.paired);
    // The oldest one made room, and no other.
    assert!(!matches!(soon(held[0].read(&mut [0])).await, Ok(n) if n > 0));
    for tcp in &held[1..] {
        let open = tcp.try_read(&mut [0]).unwrap_err();
        assert_eq!(open.kind(), std::io::ErrorKind::WouldBlock);
    }
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn strangers_make_room_for_new_ones_but_a_paired_device_stays() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    here.save(&me);
    let mut phone = Phone::connect(&here, &me).await;
    assert!(here.seen().await.paired);
    let mut held = Vec::new();
    for n in 0..=run::STRANGERS {
        let tcp = from(n / 4, &here).await;
        let other = Identity::generate().unwrap();
        let says = identity(other.device_id());
        let phone = Phone::over(tcp, &other, &says, &says).await.unwrap();
        assert!(!here.seen().await.paired);
        held.push((other, phone));
    }
    let oldest = held[0].0.device_id().to_owned();
    assert_eq!(soon(here.told.recv()).await, Some(Told::Lost(oldest)));
    assert_eq!(held[0].1.hear().await, None, "closed");
    here.is_untouched().await;

    // One that asks to pair anew stays for its question.
    phone.pair(asks()).await;
    assert_eq!(
        soon(here.told.recv()).await,
        Some(Told::Unpaired(me.device_id().into()))
    );
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    answer.send(false).unwrap();
    phone.hears_pair(false).await;

    // Once unpaired, the oldest connection counts toward the limit again.
    here.kde.unpair(me.device_id()).await.unwrap();
    assert_eq!(
        soon(here.told.recv()).await,
        Some(Told::Unpaired(me.device_id().into()))
    );
    assert_eq!(
        soon(here.told.recv()).await,
        Some(Told::Lost(me.device_id().into()))
    );
}

#[tokio::test]
async fn a_new_connection_takes_over_with_its_question() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut old = Phone::connect(&here, &me).await;
    here.seen().await;
    old.pair(asks()).await;
    let (.., answer) = soon(here.asked.recv()).await.unwrap();
    let mut new = Phone::connect(&here, &me).await;
    here.seen().await;
    assert_eq!(old.hear().await, None, "closed");
    answer.send(true).unwrap();
    new.hears_pair(true).await;
    assert!(here.seen().await.paired, "never lost");
}

/// Nothing is open after a stop, also in the middle of a question.
#[tokio::test]
async fn a_stop_leaves_nothing_open() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    let mut silent = TcpStream::connect(here.addr()).await.unwrap();
    here.seen().await;
    phone.pair(asks()).await;
    let (_, gone, _answer) = soon(here.asked.recv()).await.unwrap();
    let (tcp, udp) = (here.addr(), here.udp);
    here.stop.cancel();
    assert_eq!(soon(&mut here.running).await.unwrap(), Ok(()));
    assert!(gone.is_cancelled());
    assert_eq!(here.kde.port(), None);
    // Exclusive: both would fail if anything still had them.
    TcpStream::connect(tcp).await.unwrap_err();
    std::net::UdpSocket::bind(udp).unwrap();
    phone.hears_pair(false).await;
    assert_eq!(phone.hear().await, None);
    assert!(!matches!(soon(silent.read(&mut [0])).await, Ok(n) if n > 0));
    let lost = soon(here.told.recv()).await;
    assert_eq!(lost, Some(Told::Lost(me.device_id().into())));
    assert_eq!(here.kde.pair(me.device_id()).await, Err(Error::NotRunning));

    // It can start again.
    let (kde, host) = (here.kde.clone(), here.app.clone());
    let stopped = Canceller::default();
    stopped.cancel();
    assert_eq!(soon(kde.run(host, stopped.token())).await, Ok(()));
}

#[tokio::test]
async fn dropping_it_leaves_nothing_open_either() {
    let mut here = Here::start().await;
    let me = Identity::generate().unwrap();
    let mut phone = Phone::connect(&here, &me).await;
    here.seen().await;
    let host = here.app.clone();
    assert_eq!(
        here.kde.run(host, Cancel::never()).await,
        Err(Error::Running)
    );
    phone.pair(asks()).await;
    let (_, gone, _answer) = soon(here.asked.recv()).await.unwrap();
    let (tcp, udp) = (here.addr(), here.udp);
    here.running.abort();
    assert!(soon(&mut here.running).await.unwrap_err().is_cancelled());
    assert!(gone.is_cancelled());
    TcpStream::connect(tcp).await.unwrap_err();
    std::net::UdpSocket::bind(udp).unwrap();
    assert_eq!(phone.hear().await, None);
    assert_eq!(here.kde.port(), None);
}

/// Both sides are this crate, which finds itself by UDP.
#[tokio::test]
async fn two_of_these_find_each_other_and_pair() {
    let mut there = Here::start().await;
    let to = there.udp.port();
    let mut here = Here::with(|kde| kde.net.announce = to, false).await;
    here.kde.call(Ipv4Addr::new(8, 8, 8, 8));
    assert!(lock(&here.kde.shared.called).is_empty(), "not local");
    here.kde.call(LOCALHOST);
    let seen = here.seen().await;
    assert_eq!(seen.id, there.kde.shared.identity.device_id());
    assert_eq!(there.seen().await.info.name, "Here");
    let kde = here.kde.clone();
    let pairing = tokio::spawn(async move { kde.pair(&seen.id).await });
    let (ours, _, yes) = soon(here.asked.recv()).await.unwrap();
    let (theirs, _, also) = soon(there.asked.recv()).await.unwrap();
    assert_eq!(ours.code, theirs.code);
    yes.send(true).unwrap();
    also.send(true).unwrap();
    soon(pairing).await.unwrap().unwrap();
    assert!(there.knows(&here.kde.shared.identity));
    assert!(here.knows(&there.kde.shared.identity));
}
