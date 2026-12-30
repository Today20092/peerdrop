//! The mailbox (rendezvous) server: a WebSocket of JSON messages, a SPAKE2
//! exchange over it, then messages encrypted per phase. Written from
//! `server-protocol.md` and `client-protocol.md`, checked against the Python
//! reference's `_rendezvous.py` and `_key.py` (both MIT).

use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use data_encoding::HEXLOWER;
use http::Uri;
use n0_future::{SinkExt, StreamExt};
use serde_json::{Value, json};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_websockets::{
    ClientBuilder, Connector, Limits, MaybeTlsStream, Message, WebSocketStream,
};

use crate::{APPID, Error, is_public, open, phase_key, random_bytes, seal, tls_connector};

type Result<T> = std::result::Result<T, Error>;

type Ws = WebSocketStream<Capped<MaybeTlsStream<TcpStream>>>;

/// How long the server gets for each step that is its own to answer:
/// connecting, its welcome, a nameplate, a mailbox, the version message. The
/// other side's PAKE has no such limit: a person is typing the code.
const SERVER_WAIT: Duration = Duration::from_secs(30);
/// How long the server may be silent before it is pinged, and then again before
/// it counts as gone: a dead connection says nothing by itself. The Python
/// program does the same.
const PING_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// The biggest frame the server may send. Wormhole's messages are small; an
/// offer with a long name is a few KiB.
const MAX_FRAME: usize = 1 << 20;
/// The most bytes read before the WebSocket upgrade is done.
const MAX_UPGRADE: usize = 16 << 10;
/// How many of the other side's messages may wait unread.
const MAX_INBOX: usize = 32;
/// How long saying goodbye may hold a transfer up.
const GOODBYE_WAIT: Duration = Duration::from_secs(5);

/// A connection to the mailbox server, bound to Wormhole's app id.
struct Server {
    /// `None` once closed, or handed to the cleanup in [`Drop`].
    ws: Option<Ws>,
    side: String,
    /// Mail from the other side not read yet: (its side, phase, body).
    inbox: Vec<(String, String, Vec<u8>)>,
    /// Phases already read: the server sends a mailbox's old mail again.
    read: HashSet<String>,
    /// The nameplate this side claimed and hasn't released.
    nameplate: Option<String>,
    /// The mailbox this side opened and hasn't closed.
    mailbox: Option<String>,
    /// Messages to send if this connection is dropped before it closes.
    last_words: Vec<Value>,
}

/// One side's mailbox after the PAKE: it sends and reads the application's
/// messages, encrypted, in order.
pub(crate) struct Mailbox {
    server: Server,
    /// The SPAKE2 key both sides share.
    pub(crate) key: [u8; 32],
    /// Numbered phases sent and read so far.
    sent: u64,
    read: u64,
}

/// A nameplate this side holds, waiting for the other side's PAKE.
pub(crate) struct Pending {
    server: Server,
    code: String,
}

/// Opens a new nameplate as the sender. Returns its full code (`words` after
/// the nameplate) and the key exchange, waiting for whoever types it.
pub(crate) async fn allocate(url: &str, words: &str) -> Result<Pending> {
    let mut server = Server::connect(url, false).await?;
    server.send(json!({ "type": "allocate" })).await?;
    let allocated = within(server.expect("allocated")).await?;
    let nameplate = allocated["nameplate"]
        .as_str()
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(Error::Server("it sent no nameplate"))?;
    let code = format!("{nameplate}-{words}");
    // Allocating claims it too, so a code that is dropped has to be released.
    server.nameplate = Some(nameplate.to_owned());
    Ok(Pending { server, code })
}

/// Joins the nameplate `code` names, as the receiver, and runs the PAKE.
/// `linked`: a link named `url`, so it must be a public server.
pub(crate) async fn join(url: &str, code: &str, linked: bool) -> Result<Mailbox> {
    let server = Server::connect(url, linked).await?;
    Pending {
        server,
        code: code.to_owned(),
    }
    .exchange()
    .await
}

impl Pending {
    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    /// Claims the nameplate, opens its mailbox and runs the PAKE with the other
    /// side, then checks they derived the same key. A wrong code fails here
    /// with [`Error::WrongCode`].
    pub(crate) async fn exchange(self) -> Result<Mailbox> {
        let Self { mut server, code } = self;
        let nameplate = code.split('-').next().unwrap_or_default();
        server
            .send(json!({ "type": "claim", "nameplate": nameplate }))
            .await?;
        server.nameplate = Some(nameplate.to_owned());
        let claimed = within(server.expect("claimed")).await?;
        let mailbox = claimed["mailbox"]
            .as_str()
            .ok_or(Error::Server("it sent no mailbox"))?
            .to_owned();
        server
            .send(json!({ "type": "open", "mailbox": mailbox }))
            .await?;
        server.mailbox = Some(mailbox);
        let (pake, ours) = Spake2::<Ed25519Group>::start_symmetric(
            &Password::new(code.as_bytes()),
            &Identity::new(APPID.as_bytes()),
        );
        let body = json!({ "pake_v1": HEXLOWER.encode(&ours) }).to_string();
        server.add("pake", body.as_bytes()).await?;
        let (_, theirs) = server.take("pake").await?;
        let malformed = || Error::Protocol("a malformed key exchange");
        let theirs: Value = serde_json::from_slice(&theirs).map_err(|_| malformed())?;
        let theirs = theirs["pake_v1"]
            .as_str()
            .and_then(|hex| HEXLOWER.decode(hex.as_bytes()).ok())
            .ok_or_else(malformed)?;
        let key: [u8; 32] = pake
            .finish(&theirs)
            .ok()
            .and_then(|k| k.try_into().ok())
            .ok_or_else(malformed)?;
        // Both sides are in: free the nameplate so nobody else can claim it.
        server
            .send(json!({ "type": "release", "nameplate": nameplate }))
            .await?;
        server.nameplate = None;
        let mut keyed = Mailbox {
            server,
            key,
            sent: 0,
            read: 0,
        };
        // The version messages prove both sides derived the same key.
        let versions = json!({ "app_versions": {} }).to_string();
        keyed.add_sealed("version", versions.as_bytes()).await?;
        let (side, theirs) = within(keyed.server.take("version")).await?;
        if open(&phase_key(&keyed.key, &side, "version"), &theirs).is_none() {
            keyed.close("scary").await;
            return Err(Error::WrongCode);
        }
        Ok(keyed)
    }
}

impl Server {
    async fn connect(url: &str, linked: bool) -> Result<Self> {
        let ws = within(dial(url, linked)).await?;
        let mut server = Self {
            ws: Some(ws),
            side: HEXLOWER.encode(&random_bytes::<5>()),
            inbox: Vec::new(),
            read: HashSet::new(),
            nameplate: None,
            mailbox: None,
            last_words: Vec::new(),
        };
        let welcome = within(server.expect("welcome")).await?;
        let welcome = &welcome["welcome"];
        if welcome["error"].is_string() {
            return Err(Error::Server("it refused the connection"));
        }
        if let Some(methods) = welcome["permission-required"].as_object() {
            // shortcut: no hashcash, which the public server does not ask for.
            if !methods.contains_key("none") {
                return Err(Error::Unsupported("a server that asks for proof of work"));
            }
            server
                .send(json!({ "type": "submit-permissions", "method": "none" }))
                .await?;
        }
        let side = server.side.clone();
        server
            .send(json!({
                "type": "bind",
                "appid": APPID,
                "side": side,
                "client_version": ["peerdrop-wormhole", env!("CARGO_PKG_VERSION")],
            }))
            .await?;
        Ok(server)
    }

    fn ws(&mut self) -> Result<&mut Ws> {
        self.ws
            .as_mut()
            .ok_or(Error::Server("the connection is closed"))
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        self.ws()?
            .send(frame(message))
            .await
            .map_err(|_| Error::Server("it hung up"))
    }

    /// Puts `body` in the mailbox under `phase`.
    async fn add(&mut self, phase: &str, body: &[u8]) -> Result<()> {
        let body = HEXLOWER.encode(body);
        self.send(json!({ "type": "add", "phase": phase, "body": body }))
            .await
    }

    /// The next message from the server; the other side's mail also goes in the inbox.
    async fn next(&mut self) -> Result<Value> {
        let hung_up = || Error::Server("it hung up");
        let mut pinged = false;
        loop {
            // Reading a ping queues its pong: send it before reading more, so
            // that a server which reads nothing cannot grow the queue.
            timeout(SERVER_WAIT, self.ws()?.flush())
                .await
                .map_err(|_| Error::TimedOut("the mailbox server"))?
                .map_err(|_| hung_up())?;
            let Ok(frame) = timeout(PING_AFTER, self.ws()?.next()).await else {
                if pinged {
                    return Err(Error::TimedOut("the mailbox server"));
                }
                pinged = true;
                let ping = self.ws()?.send(Message::ping(""));
                timeout(SERVER_WAIT, ping)
                    .await
                    .map_err(|_| Error::TimedOut("the mailbox server"))?
                    .map_err(|_| hung_up())?;
                continue;
            };
            pinged = false;
            let frame = frame.ok_or_else(hung_up)?.map_err(|_| hung_up())?;
            let Some(text) = frame.as_text() else {
                continue;
            };
            let message: Value = serde_json::from_str(text)
                .map_err(|_| Error::Server("it sent something malformed"))?;
            match message["type"].as_str() {
                Some("message") => {
                    let side = message["side"].as_str().unwrap_or_default();
                    // The server echoes our own messages back.
                    if side == self.side {
                        continue;
                    }
                    let phase = message["phase"].as_str().unwrap_or_default();
                    let known =
                        self.read.contains(phase) || self.inbox.iter().any(|(_, p, _)| p == phase);
                    if known {
                        continue;
                    }
                    if self.inbox.len() >= MAX_INBOX {
                        return Err(Error::Protocol("too many messages"));
                    }
                    let body = message["body"]
                        .as_str()
                        .and_then(|hex| HEXLOWER.decode(hex.as_bytes()).ok())
                        .ok_or(Error::Protocol("a malformed message"))?;
                    self.inbox.push((side.to_owned(), phase.to_owned(), body));
                    return Ok(message);
                }
                Some("error") => {
                    let crowded = message["error"]
                        .as_str()
                        .is_some_and(|e| e.contains("crowded"));
                    return Err(if crowded {
                        Error::CodeInUse
                    } else {
                        Error::Server("it reported an error")
                    });
                }
                _ => return Ok(message),
            }
        }
    }

    /// Waits for the server's message of type `kind`, skipping acks and the like.
    async fn expect(&mut self, kind: &str) -> Result<Value> {
        loop {
            let message = self.next().await?;
            if message["type"] == kind {
                return Ok(message);
            }
        }
    }

    /// The other side's mail for `phase` (its side and body), waiting for it.
    async fn take(&mut self, phase: &str) -> Result<(String, Vec<u8>)> {
        loop {
            if let Some(i) = self.inbox.iter().position(|(_, p, _)| p == phase) {
                let (side, _, body) = self.inbox.remove(i);
                self.read.insert(phase.to_owned());
                return Ok((side, body));
            }
            self.next().await?;
        }
    }
}

impl Mailbox {
    /// Sends one application message (JSON) in the next numbered phase.
    pub(crate) async fn send(&mut self, message: &Value) -> Result<()> {
        let phase = self.sent.to_string();
        self.sent += 1;
        self.add_sealed(&phase, message.to_string().as_bytes())
            .await
    }

    /// Reads the other side's next application message.
    pub(crate) async fn read(&mut self) -> Result<Value> {
        let phase = self.read.to_string();
        let (side, body) = self.server.take(&phase).await?;
        self.read += 1;
        let plain = open(&phase_key(&self.key, &side, &phase), &body)
            .ok_or(Error::Protocol("a message did not decrypt"))?;
        serde_json::from_slice(&plain).map_err(|_| Error::Protocol("a malformed message"))
    }

    /// Tells the other side that this one gives up, as the Python program
    /// does. Best effort, and short.
    pub(crate) async fn give_up(&mut self, why: &str) {
        let said = json!({ "error": why });
        let _ = timeout(Duration::from_secs(1), self.send(&said)).await;
    }

    /// Tells the server this side is done with the mailbox; best effort, and
    /// never longer than [`GOODBYE_WAIT`].
    pub(crate) async fn close(&mut self, mood: &str) {
        let mailbox = self.server.mailbox.take();
        let close = json!({ "type": "close", "mailbox": mailbox, "mood": mood });
        let _ = timeout(GOODBYE_WAIT, async {
            let _ = self.server.send(close).await;
            if let Some(mut ws) = self.server.ws.take() {
                let _ = ws.close().await;
            }
        })
        .await;
    }

    /// Queues one application message to go out, ahead of the close, if this
    /// mailbox is dropped before it closes.
    pub(crate) fn send_on_drop(&mut self, message: &Value) {
        let phase = self.sent.to_string();
        self.sent += 1;
        let key = phase_key(&self.key, &self.server.side, &phase);
        let body = HEXLOWER.encode(&seal(&key, message.to_string().as_bytes()));
        self.server
            .last_words
            .push(json!({ "type": "add", "phase": phase, "body": body }));
    }

    async fn add_sealed(&mut self, phase: &str, plain: &[u8]) -> Result<()> {
        let sealed = seal(&phase_key(&self.key, &self.server.side, phase), plain);
        self.server.add(phase, &sealed).await
    }
}

/// A connection dropped part-way (a cancel, an error) still frees its
/// nameplate and closes its mailbox, so the server doesn't keep them and the
/// other side hears it is over. Best effort, in the background.
impl Drop for Server {
    fn drop(&mut self) {
        let Some(mut ws) = self.ws.take() else {
            return;
        };
        let mut goodbye = std::mem::take(&mut self.last_words);
        if let Some(nameplate) = self.nameplate.take() {
            goodbye.push(json!({ "type": "release", "nameplate": nameplate }));
        }
        if let Some(mailbox) = self.mailbox.take() {
            goodbye.push(json!({ "type": "close", "mailbox": mailbox, "mood": "errory" }));
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if goodbye.is_empty() {
            return;
        }
        runtime.spawn(async move {
            let _ = timeout(SERVER_WAIT, async {
                for message in goodbye {
                    if ws.send(frame(message)).await.is_err() {
                        return;
                    }
                }
                let _ = ws.close().await;
            })
            .await;
        });
    }
}

/// Opens the WebSocket to `url`. If a link named it (`linked`), every address
/// of the server must be public, and one of those is used.
async fn dial(url: &str, linked: bool) -> Result<Ws> {
    let malformed = || Error::Invalid("the mailbox address is malformed");
    let unreached = || Error::Server("it cannot be reached");
    let uri: Uri = url.parse().map_err(|_| malformed())?;
    let host = uri.host().ok_or_else(malformed)?;
    let host = host.trim_matches(['[', ']']).to_owned();
    let tls = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let found: Vec<_> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| unreached())?
        .collect();
    if linked && !found.iter().all(|a| is_public(a.ip())) {
        return Err(Error::ServerNotAllowed);
    }
    let tcp = TcpStream::connect(&found[..])
        .await
        .map_err(|_| unreached())?;
    let connector = if tls {
        tls_connector()
    } else {
        Connector::Plain
    };
    let stream = connector.wrap(&host, tcp).await.map_err(|_| unreached())?;
    let capped = Capped {
        stream,
        left: Some(MAX_UPGRADE),
    };
    let (mut ws, _) = ClientBuilder::from_uri(uri)
        .limits(Limits::default().max_payload_len(Some(MAX_FRAME)))
        .connect_on(capped)
        .await
        .map_err(|_| unreached())?;
    ws.get_mut().left = None;
    Ok(ws)
}

/// A stream that fails once more than `left` bytes were read, while set.
struct Capped<S> {
    stream: S,
    left: Option<usize>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Capped<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        if let Some(left) = self.left {
            let Some(left) = left.checked_sub(buf.filled().len() - before) else {
                return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
            };
            self.left = Some(left);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Capped<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, data)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// A message for the server, with the id it acks.
fn frame(mut message: Value) -> Message {
    message["id"] = HEXLOWER.encode(&random_bytes::<2>()).into();
    Message::text(message.to_string())
}

/// `work`, failing if the server takes longer than [`SERVER_WAIT`].
async fn within<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(SERVER_WAIT, work)
        .await
        .map_err(|_| Error::TimedOut("the mailbox server"))?
}
