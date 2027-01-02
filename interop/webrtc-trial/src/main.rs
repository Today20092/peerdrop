//! The native side of the WebRTC trial (README.md). Generated files only.
//!
//! ```sh
//! webrtc-trial relay
//! webrtc-trial send RELAY PEER FILE [--route POLICY] [--bind IP]...
//! webrtc-trial receive RELAY PEER NEW_FOLDER [--route POLICY] [--bind IP]...
//! ```
//!
//! `relay` is one for tests on 127.0.0.1: it prints its URL and runs until it is killed.
//! With `--bind` the file goes over WebRTC, from these addresses only, or it
//! fails. Without, it goes through the relay. `receive` first prints its id. It
//! takes one delivery from `PEER`: giving the command was the person's yes.

#[path = "../../../crates/peerdrop-web/src/trial/pipe.rs"]
mod pipe;
mod rtc;
#[path = "../../../crates/peerdrop-web/src/trial/signal.rs"]
mod signal;

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use n0_future::boxed::BoxFuture;
use peerdrop::state::{Files, State};
use peerdrop::v2::{self, RoutePolicy, Session};
use peerdrop::wire::{DeclineReason, Profile, Status};
use peerdrop::{
    Accepted, Cancel, Folder, FolderOptions, Host, Incoming, ReceiveReport, SendOptions,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

type Failed = Box<dyn std::error::Error + Send + Sync>;
/// For each of: agreeing, the data channel, and the connection inside it.
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct How {
    route: RoutePolicy,
    binds: Vec<IpAddr>,
}

#[tokio::main]
async fn main() -> Result<(), Failed> {
    str0m::crypto::from_feature_flags().install_process_default();
    let (mut words, mut how) = (Vec::new(), How::default());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match &*arg {
            "--bind" => how.binds.push(args.next().ok_or("--bind IP")?.parse()?),
            "--route" => how.route = serde_json::from_value(args.next().into())?,
            _ => words.push(arg),
        }
    }
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let said = match words[..] {
        ["relay"] => {
            let (_server, url) = relay().await?;
            println!("{url}");
            std::future::pending().await
        }
        ["send", relay, peer, file] => {
            let relay = relay.parse()?;
            let endpoint = relayed(&relay).await?;
            send_from(endpoint, &relay, peer.parse()?, file.into(), &how).await?
        }
        ["receive", relay, peer, folder] => {
            let endpoint = relayed(&relay.parse()?).await?;
            println!("{}", endpoint.id());
            receive(endpoint, peer.parse()?, Path::new(folder), &how).await?
        }
        _ => return Err("needs `send RELAY PEER FILE` or `receive RELAY PEER NEW_FOLDER`".into()),
    };
    println!("{said}");
    Ok(())
}

/// A relay without encryption of its own, only for this device.
async fn relay() -> Result<(Server, RelayUrl), Failed> {
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let server = Server::spawn(config).await?;
    let url = format!("http://{}/", server.http_addr().ok_or("no address")?);
    Ok((server, url.parse()?))
}

/// An endpoint that has only `relay`, and no other way out.
async fn relayed(relay: &RelayUrl) -> Result<Endpoint, Failed> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::custom([relay.clone()]))
        .clear_ip_transports()
        .transport_config(v2::transport())
        .alpns(vec![v2::ALPN.to_vec(), signal::ALPN.to_vec()])
        .bind()
        .await?;
    timeout(PATIENCE, endpoint.online()).await?;
    Ok(endpoint)
}

/// A direct way to one peer: an endpoint that has the data channel and nothing else.
struct Direct {
    endpoint: Endpoint,
    carrying: JoinHandle<Result<(), String>>,
    link: pipe::Link,
}

impl Direct {
    async fn open(
        endpoint: &Endpoint,
        peer: EndpointId,
        made: rtc::Made,
        theirs: signal::Details,
    ) -> Result<Self, Failed> {
        let link = pipe::Link::default();
        let (opened, open) = oneshot::channel();
        let carrying = tokio::spawn(made.run(theirs, link.clone(), opened));
        timeout(PATIENCE, open)
            .await
            .map_err(|_| "no direct way was found")?
            .map_err(|_| "the direct way closed")?;
        let transport = pipe::Pipe {
            me: endpoint.id(),
            peer,
            link: link.clone(),
        };
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(endpoint.secret_key().clone())
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .add_custom_transport(Arc::new(transport))
            .transport_config(v2::transport())
            .alpns(vec![v2::ALPN.to_vec()])
            .bind()
            .await?;
        Ok(Self {
            endpoint,
            carrying,
            link,
        })
    }

    async fn close(self) {
        self.endpoint.close().await;
        self.link.close();
        let _ = timeout(Duration::from_secs(2), self.carrying).await;
    }
}

async fn dial(
    endpoint: &Endpoint,
    relay: &RelayUrl,
    peer: EndpointId,
    how: &How,
) -> Result<(Connection, Option<Direct>), Failed> {
    let there = EndpointAddr::new(peer).with_relay_url(relay.clone());
    if how.binds.is_empty() {
        return Ok((endpoint.connect(there, v2::ALPN).await?, None));
    }
    signal::allowed(how.route)?; // before this side calls anyone
    let (made, theirs) = timeout(PATIENCE, async {
        let conn = endpoint.connect(there, signal::ALPN).await?;
        let (mut to, mut from) = conn.open_bi().await?;
        let mut made = None;
        let theirs = signal::ask(&mut to, &mut from, how.route, async || {
            let (rtc, details) = rtc::make(&how.binds, true).await?;
            made = Some(rtc);
            Ok(details)
        })
        .await?;
        conn.close(0u32.into(), b"");
        Ok::<_, Failed>((made.ok_or("nothing was made")?, theirs))
    })
    .await??;
    let direct = Direct::open(endpoint, peer, made, theirs).await?;
    let there = EndpointAddr::from_parts(peer, [TransportAddr::Custom(pipe::addr(peer))]);
    let conn = timeout(PATIENCE, direct.endpoint.connect(there, v2::ALPN)).await??;
    Ok((conn, Some(direct)))
}

async fn send_from(
    endpoint: Endpoint,
    relay: &RelayUrl,
    peer: EndpointId,
    file: PathBuf,
    how: &How,
) -> Result<Value, Failed> {
    let start = Instant::now();
    let (conn, direct) = dial(&endpoint, relay, peer, how).await?;
    let connected = start.elapsed();
    let paths = paths(&conn);
    let session = Session::open(conn, endpoint.id().to_string(), None).await?;
    let greeted = start.elapsed();
    let items = v2::from_paths(&[file])?.items;
    let report = session.send(items, None, SendOptions::default()).await?;
    let said = json!({
        "arrived": report.arrived(),
        "paths": paths,
        "connect_s": connected.as_secs_f64(),
        "send_s": (start.elapsed() - greeted).as_secs_f64(),
    });
    if let Some(direct) = direct {
        direct.close().await;
    }
    endpoint.close().await;
    Ok(said)
}

/// Which kinds of path a connection has: `custom` is the data channel.
fn paths(conn: &Connection) -> Vec<&'static str> {
    let kind = |path: iroh::endpoint::Path| match path.remote_addr() {
        addr if addr.is_custom() => "custom",
        addr if addr.is_relay() => "relay",
        _ => "ip",
    };
    conn.paths().iter().map(kind).collect()
}

struct Inbox {
    state: Arc<State>,
    folder: Folder,
    peer: String,
    /// When the yes was given, and then how long until all was saved. A stranger's offer
    /// waits 6 s before that (`LOCAL_PATH`), by any route, which says nothing of its speed.
    accepted: OnceLock<Instant>,
    saved: OnceLock<Option<Duration>>,
}

impl Host for Inbox {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        if offer.peer != self.peer {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let _ = self.accepted.set(Instant::now());
        let delivery = self.folder.delivery(&offer.peer, &offer.delivery_id);
        Box::pin(async move { Ok(Accepted::new(Box::new(delivery), Cancel::never())) })
    }

    fn received(&self, report: ReceiveReport) {
        let saved = |item: &peerdrop::Received| item.result.status == Status::Saved;
        let all = !report.items.is_empty() && report.items.iter().all(saved);
        let took = self.accepted.get().map(Instant::elapsed);
        let _ = self.saved.set(took.filter(|_| all));
    }
}

async fn receive(
    endpoint: Endpoint,
    peer: EndpointId,
    root: &Path,
    how: &How,
) -> Result<Value, Failed> {
    std::fs::create_dir(root)?;
    let inbox = Inbox {
        state: Arc::new(State::new(Files::open(root.join("state"))?)),
        folder: Folder::open(root.join("inbox"), FolderOptions::default())?,
        peer: peer.to_string(),
        accepted: OnceLock::new(),
        saved: OnceLock::new(),
    };
    let conn = endpoint.accept().await.ok_or("closed")?.await?;
    if conn.remote_id() != peer {
        return Err("another peer called".into());
    }
    let (conn, direct) = if conn.alpn() == signal::ALPN {
        let (made, theirs) = timeout(PATIENCE, async {
            let (mut to, mut from) = conn.accept_bi().await?;
            let ready = (!how.binds.is_empty())
                .then_some(())
                .ok_or(signal::Refusal::Off);
            let mut made = None;
            let result = signal::answer(&mut to, &mut from, how.route, ready, async |theirs| {
                let (rtc, details) = rtc::make(&how.binds, false).await?;
                made = Some((rtc, theirs.clone()));
                Ok(details)
            })
            .await;
            to.finish()?;
            conn.closed().await; // once the other side has the last message
            result?;
            made.ok_or(Failed::from("nothing was made"))
        })
        .await??;
        let direct = Direct::open(&endpoint, peer, made, theirs).await?;
        let conn = timeout(PATIENCE, direct.endpoint.accept())
            .await?
            .ok_or("closed")?
            .await?;
        if conn.remote_id() != peer {
            return Err("another peer is at the other end".into());
        }
        (conn, Some(direct))
    } else {
        (conn, None)
    };
    let paths = paths(&conn);
    peerdrop::Server::default()
        .serve(conn, &endpoint.id().to_string(), &inbox)
        .await?;
    if let Some(direct) = direct {
        direct.close().await;
    }
    endpoint.close().await;
    let took = inbox.saved.get().copied().flatten();
    Ok(json!({
        "saved": took.is_some(),
        "receive_s": took.map(|took| took.as_secs_f64()),
        "paths": paths,
    }))
}

#[cfg(test)]
mod tests;
