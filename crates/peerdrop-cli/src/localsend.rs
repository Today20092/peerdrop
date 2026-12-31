//! `localsend`: exchanges files with the LocalSend app, over the adapter
//! `peerdrop-localsend`. None of it is PeerDrop: no token, no pairing, no
//! `retry`, and what the app says is never called `saved`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use n0_future::{BufferedStreamExt, StreamExt};
use peerdrop::wire::{DeclineReason, DeviceKind, Item, ItemKind, ItemResult};
use peerdrop::{
    Accepted, Budget, Cancel, Canceller, Event, Events, Folder, FolderDelivery, FolderOptions,
    Outgoing, SendEnd, v2,
};
use peerdrop_localsend::{
    Error, Host, LocalSend, Offer, PORT, Peer, Profile, ReceiveReport, Seen, SendReport,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::home::Home;
use crate::reply::{Ended, Exit, Reply, Result, declined, unreadable};
use crate::serve::{already_serving, note, question, say};
use crate::transfer::{Odd, lock, nothing, result_end, saved, show, told, with_left_out};

/// How many addresses are asked at once: all of two networks.
const ASKED: usize = 512;
/// How long each has while looking around. One where nobody is takes all of it.
const GLANCE: Duration = Duration::from_secs(2);
/// How long an address has to answer who it is, connection included.
const LOOK: Duration = Duration::from_secs(12);

#[derive(Debug, clap::Subcommand)]
pub enum LocalSendCommand {
    /// Find devices on this network that run the LocalSend app
    ///
    /// Example: peerdrop localsend discover
    Discover {
        /// How long to look. More networks here, such as those of Docker, take longer
        #[arg(long, default_value = "6s", value_parser = crate::duration, value_name = "TIME")]
        time: Duration,
    },
    /// Send files to a device that runs the LocalSend app. Its person has to
    /// accept
    ///
    /// An interrupted send cannot go on, as LocalSend has no way to.
    ///
    /// Example: peerdrop localsend send ./report.pdf --to 192.168.1.20
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The device: `to` from `localsend discover`, which is
        /// FINGERPRINT@ADDRESS, so that no other device gets the files. An
        /// address alone, such as 192.168.1.20 or 192.168.1.20:53317, takes
        /// whoever answers there
        #[arg(long, value_name = "DEVICE", value_parser = device)]
        to: To,
        /// The file that holds the PIN that the other device asks for, or `-`
        /// for stdin
        #[arg(long, value_name = "PIN_FILE")]
        pin_file: Option<String>,
        /// Print no progress on stderr
        #[arg(long)]
        quiet: bool,
        #[command(flatten)]
        name: Name,
    },
    /// Receive files from the LocalSend app. Each offer waits for `approve`
    ///
    /// While it runs, it shows this machine to everyone on the network.
    ///
    /// Example: peerdrop localsend receive --into ./inbox --timeout 10m
    Receive {
        /// The folder. A file never takes the place of one that is there
        #[arg(long, value_name = "FOLDER")]
        into: PathBuf,
        /// The file that holds a PIN that senders have to give before you are
        /// asked, or `-` for stdin
        #[arg(long, value_name = "PIN_FILE")]
        pin_file: Option<String>,
        /// Stop after one transfer, with its exit code
        #[arg(long)]
        once: bool,
        /// Stop after this long, for example 10m. Without it, it runs until it
        /// is stopped
        #[arg(long, value_parser = crate::duration, value_name = "TIME")]
        timeout: Option<Duration>,
        /// The most bytes one transfer may bring
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// The TCP port. By default LocalSend's own, 53317, or a free one if
        /// the LocalSend app runs here too
        #[arg(long)]
        port: Option<u16>,
        #[command(flatten)]
        name: Name,
    },
}

#[derive(Debug, clap::Args)]
pub struct Name {
    /// The name the other devices see
    #[arg(long, default_value = "peerdrop")]
    name: String,
}

/// A device as the command line names it.
#[derive(Debug, Clone)]
pub struct To {
    fingerprint: Option<String>,
    addr: SocketAddr,
}

fn device(text: &str) -> std::result::Result<To, String> {
    let (fingerprint, addr) = match text.split_once('@') {
        Some((fingerprint, addr)) => (Some(fingerprint), addr),
        None => (None, text),
    };
    let whole = |f: &str| f.len() == 64 && f.bytes().all(|b| b.is_ascii_hexdigit());
    if fingerprint.is_some_and(|f| !whole(f)) {
        return Err("a fingerprint has 64 hexadecimal digits".into());
    }
    let alone = addr.parse().map(|ip: Ipv4Addr| (ip, PORT).into());
    let addr = alone.or_else(|_| addr.parse());
    let addr = addr.map_err(|_| "write it like 192.168.1.20, 192.168.1.20:53317 or FINGERPRINT@192.168.1.20:53317. `peerdrop localsend discover` prints it")?;
    Ok(To {
        fingerprint: fingerprint.map(str::to_owned),
        addr,
    })
}

/// What `--to` takes, for exactly this device.
fn exactly(peer: &Peer) -> String {
    format!("{}@{}", peer.fingerprint, peer.addr)
}

/// Names the protocol of another program in the result of a transfer with it.
/// `negotiated`: both sides agreed on `version`. If not, it is only the one that
/// the adapter speaks.
pub fn external(reply: Reply, name: &str, version: &str, negotiated: bool) -> Reply {
    let from = if negotiated { "negotiated" } else { "adapter" };
    let protocol = json!({ "name": name, "version": version, "version_from": from });
    reply.with("external_protocol", protocol)
}

/// LocalSend agrees on no version: each side only says its own.
///
/// shortcut: the version that the other app claims is not told, until the
/// adapter crate gives it.
fn over_localsend(reply: Reply) -> Reply {
    external(reply, "LocalSend", "2.1", false)
}

fn claims(info: &Profile) -> Value {
    json!({ "device_name": info.alias, "model": info.model })
}

fn profile(name: &str) -> Profile {
    Profile {
        alias: name.to_owned(),
        model: None,
        kind: DeviceKind::Cli,
    }
}

/// This device's own IPv4 address on each local network, and its prefix.
fn networks() -> impl Iterator<Item = (Ipv4Addr, u8)> {
    let all = peerdrop::nearby::networks().into_iter();
    all.filter_map(|(ip, prefix)| match ip {
        IpAddr::V4(ip) => Some((ip, prefix)),
        IpAddr::V6(_) => None,
    })
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

/// Whether `addr` is this device or on one of its local networks, and so not
/// behind a router or a VPN.
fn is_local(addr: SocketAddr) -> bool {
    let IpAddr::V4(ip) = addr.ip() else {
        return false;
    };
    let same = |(own, prefix)| u32::from(own) & mask(prefix) == u32::from(ip) & mask(prefix);
    ip.is_loopback() || networks().any(same)
}

/// Looks for LocalSend devices on this device's networks for up to `time`.
///
/// It asks every address on port 53317, as LocalSend itself does when multicast
/// brings nothing. So nothing has to get in through a firewall here.
///
/// shortcut: 256 addresses around this device's own on each network, and the
/// default port only. `--to ADDRESS` reaches any other device.
async fn find(local: &LocalSend, time: Duration) -> Vec<Seen> {
    let own: Vec<_> = networks().map(|(ip, _)| ip).collect();
    let mut around: Vec<_> = networks()
        .filter(|(ip, prefix)| !ip.is_loopback() && !ip.is_link_local() && *prefix < 32)
        .flat_map(|(ip, prefix)| {
            let first = u32::from(ip) & mask(prefix.max(24));
            (first..=first | !mask(prefix.max(24))).map(Ipv4Addr::from)
        })
        .filter(|ip| !own.contains(ip))
        .collect();
    around.sort_unstable();
    around.dedup();
    let mut asked = n0_future::stream::iter(around)
        .map(|ip| tokio::time::timeout(GLANCE, local.probe(SocketAddr::from((ip, PORT)))))
        .buffered_unordered(ASKED);
    let mut found: Vec<Seen> = Vec::new();
    let all = async {
        while let Some(answer) = asked.next().await {
            if let Ok(Ok(seen)) = answer
                && !found
                    .iter()
                    .any(|f| f.peer.fingerprint == seen.peer.fingerprint)
            {
                found.push(seen);
            }
        }
    };
    let _ = tokio::time::timeout(time, all).await;
    found
}

fn pin(file: Option<&str>) -> Result<Option<String>> {
    let Some(file) = file else {
        return Ok(None);
    };
    let text = match file {
        "-" => std::io::read_to_string(std::io::stdin())?,
        file => std::fs::read_to_string(file).map_err(|e| unreadable(file.as_ref(), &e))?,
    };
    match text.trim() {
        "" => Err(Reply::fail(Exit::Usage, "usage", "the PIN is empty")),
        pin => Ok(Some(pin.to_owned())),
    }
}

pub async fn run(home: &Home, command: LocalSendCommand) -> Result<Reply> {
    match command {
        LocalSendCommand::Discover { time } => {
            let found = find(&LocalSend::new(home.localsend()?), time).await;
            let devices: Vec<_> = found
                .iter()
                .map(|seen| json!({ "to": exactly(&seen.peer), "claims": claims(&seen.info) }))
                .collect();
            let reply = Reply::ok(json!({ "devices": devices }));
            let reply = reply.untrusted(&["devices[].claims"]);
            Ok(match found.is_empty() {
                true => reply,
                false => reply.next_with("peerdrop localsend send PATHS --to TO", &["PATHS", "TO"]),
            })
        }
        LocalSendCommand::Send {
            paths,
            to,
            pin_file,
            quiet,
            name,
        } => send(home, &paths, &to, pin_file.as_deref(), quiet, &name.name).await,
        LocalSendCommand::Receive {
            into,
            pin_file,
            once,
            timeout,
            max_bytes,
            port,
            name,
        } => {
            let pin = pin(pin_file.as_deref())?;
            let options = FolderOptions {
                max_bytes,
                budget: Some(Arc::new(Budget::default())),
                ..FolderOptions::default()
            };
            let Some(_claim) = home.claim_serving().await? else {
                return Err(already_serving(home));
            };
            home.forget_pending()?;
            let mut local = LocalSend::new(home.localsend()?);
            if let Some(port) = port {
                local = local.listen_on((Ipv4Addr::UNSPECIFIED, port).into());
            }
            let into = std::path::absolute(into)?;
            let (tell, heard) = mpsc::unbounded_channel();
            let host = Inbox {
                home: home.clone(),
                name: name.name,
                pin,
                folder: Folder::open(&into, options)?,
                into: into.display().to_string(),
                tell,
                running: Arc::default(),
            };
            receive(home, &local, host, heard, once, timeout).await
        }
    }
}

async fn send(
    home: &Home,
    paths: &[PathBuf],
    to: &To,
    pin_file: Option<&str>,
    quiet: bool,
    name: &str,
) -> Result<Reply> {
    let (files, left_out) = files_alone(paths)?;
    let pin = pin(pin_file)?;
    if !is_local(to.addr) {
        let message = "that address is not on a local IPv4 network of this machine";
        return Err(Reply::fail(Exit::Unreachable, "no_route", message));
    }
    let local = LocalSend::new(home.localsend()?);
    let named = to.fingerprint.clone().map(|fingerprint| Peer {
        addr: to.addr,
        fingerprint,
    });
    let look = async {
        match &named {
            Some(peer) => local.info(peer).await,
            None => local.probe(to.addr).await,
        }
    };
    let seen = tokio::time::timeout(LOOK, look).await;
    let seen = seen.map_err(|_| peerdrop::Error::Timeout)??;
    // The app says a port of its own, but this is the one that answered.
    let peer = Peer {
        addr: to.addr,
        fingerprint: seen.peer.fingerprint,
    };
    let last = Mutex::new(None);
    let events = Events::new(move |event: Event| {
        if !quiet {
            show(&event, &last);
        }
    });
    let stop = Canceller::default();
    let me = profile(name);
    let sending = local.send(&me, &peer, pin.as_deref(), files, stop.token(), events);
    tokio::pin!(sending);
    let report = loop {
        tokio::select! {
            report = &mut sending => break report,
            Ok(()) = tokio::signal::ctrl_c() => stop.cancel(),
        }
    };
    let mut reply = over_localsend(sent_reply(report))
        .with("to", exactly(&peer))
        .with("claims", claims(&seen.info))
        .untrusted(&["claims"]);
    if named.is_none() {
        reply = reply.warn("first_contact", json!({}));
    }
    Ok(with_left_out(reply, left_out))
}

/// The files in `paths`, for a protocol that has no folders, only files with a
/// path. And what is left out, empty folders with it.
pub fn files_alone(paths: &[PathBuf]) -> Result<(Vec<Outgoing>, Vec<String>)> {
    for path in paths {
        if let Err(error) = std::fs::symlink_metadata(path) {
            return Err(unreadable(path, &error).with("reason", "nothing_to_send"));
        }
    }
    let found = v2::from_paths(paths).map_err(nothing)?;
    let (files, folders): (Vec<_>, Vec<_>) =
        (found.items.into_iter()).partition(|outgoing| outgoing.item.kind != ItemKind::Dir);
    let folders = folders.into_iter().filter_map(|folder| folder.item.path);
    let left_out = found.skipped.iter().map(ToString::to_string);
    let left_out = left_out.chain(folders.map(|path| format!("{path} (an empty folder)")));
    let left_out: Vec<_> = left_out.collect();
    if files.is_empty() {
        let message = "an empty folder is not sent, and there is no file";
        let reply = Reply::fail(Exit::Usage, "nothing_to_send", message);
        return Err(with_left_out(reply, left_out));
    }
    Ok((files, left_out))
}

/// LocalSend's 200 says that it has a file, and no more.
fn sent_reply(report: SendReport) -> Reply {
    let went = |end: &SendEnd| matches!(end, SendEnd::Received | SendEnd::Unconfirmed);
    if let Some(reason) = report.declined {
        return declined(reason);
    }
    match report.error {
        // Some of it is there, which matters more than why the rest is not.
        Some(error) if !report.items.iter().any(|sent| went(&sent.end)) => return error.into(),
        _ => {}
    }
    let items = report.items.into_iter().map(|sent| (sent.path, sent.end));
    acknowledged(items, report.cancelled, "LocalSend")
}

/// How a send ended to `app`, which speaks another protocol: its yes says that
/// it has the bytes, and no more.
pub fn acknowledged(
    items: impl Iterator<Item = (Option<String>, SendEnd)>,
    cancelled: bool,
    app: &str,
) -> Reply {
    let all: Vec<Ended> = items
        .map(|(path, end)| {
            let status = match end {
                SendEnd::Received => "acknowledged",
                SendEnd::Skipped => "skipped",
                SendEnd::Unconfirmed => "unconfirmed",
                SendEnd::Cancelled => "cancelled",
                _ => "failed",
            };
            (path.unwrap_or_default(), status, None)
        })
        .collect();
    let any = |wanted| all.iter().any(|(_, status, _)| *status == wanted);
    let reply = if all.iter().all(|(_, status, _)| *status == "acknowledged") {
        Reply::ok(json!({ "state": "acknowledged" }))
    } else if any("unconfirmed") {
        let message = format!(
            "the bytes were sent, but {app} did not say that it has them. Look there before you \
             send them again"
        );
        Reply::fail(Exit::Unconfirmed, "unconfirmed", message)
    } else if cancelled {
        Reply::fail(Exit::Cancelled, "cancelled", "the transfer was cancelled")
    } else {
        Reply::incomplete(&all)
    };
    reply.with_items(&all)
}

/// How a receive from another protocol ended. `items` are the path that each
/// was offered with, and its result.
pub fn arrived(
    items: &[(Option<String>, ItemResult)],
    cancelled: bool,
    delivery: Option<&FolderDelivery>,
) -> Reply {
    let all: Vec<Ended> = (items.iter())
        .map(|(path, result)| {
            let (status, why) = result_end(result);
            (path.clone().unwrap_or_default(), status, why)
        })
        .collect();
    let reply = if items.iter().all(|(_, result)| result.arrived()) {
        Reply::ok(json!({ "state": "arrived" }))
    } else if cancelled {
        Reply::fail(Exit::Cancelled, "cancelled", "the transfer was cancelled")
    } else {
        Reply::incomplete(&all)
    };
    let reply = reply
        .with_items(&all)
        .untrusted(&["items.not_arrived[].path"]);
    let Some(delivery) = delivery else {
        return reply;
    };
    let mut odd = Odd::default();
    let named = items
        .iter()
        .map(|(path, result)| (path.as_ref(), &result.id));
    odd.note(delivery, named);
    let reply = told(reply, saved(delivery), delivery.saved().len());
    odd.tell(reply, delivery.unmarked())
}

impl From<Error> for Reply {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        match error {
            Error::Network => Self::fail(Exit::Unreachable, "connection_lost", message),
            Error::Timeout => peerdrop::Error::Timeout.into(),
            Error::NotEncrypted => {
                let message =
                    "the LocalSend app there does not encrypt: turn Encryption on in its settings";
                Self::fail(Exit::Unreachable, "not_encrypted", message)
            }
            Error::WrongDevice => Self::fail(Exit::Conflict, "key_changed", message),
            Error::Busy => declined(DeclineReason::Busy).with("message", message),
            Error::PinRequired => Self::fail(Exit::Declined, "pin_needed", message),
            Error::PinWrong => Self::fail(Exit::Declined, "pin_wrong", message),
            Error::RateLimited => Self::fail(Exit::Declined, "too_many_tries", message),
            Error::Unsupported(_) => Self::fail(Exit::Usage, "nothing_to_send", message),
            Error::Status(_) | Error::Unreadable => Self::fail(Exit::Failed, "protocol", message),
            Error::Source | Error::Listen(_) => Self::fail(Exit::Failed, "io", message),
            _ => Self::fail(Exit::Failed, "failed", message),
        }
    }
}

async fn receive(
    home: &Home,
    local: &LocalSend,
    host: Inbox,
    mut heard: mpsc::UnboundedReceiver<(&'static str, Reply)>,
    once: bool,
    timeout: Option<Duration>,
) -> Result<Reply> {
    let into = host.into.clone();
    let stop = Canceller::default();
    let serving = local.run(Arc::new(host), stop.token());
    tokio::pin!(serving);
    let port = loop {
        if let Some(port) = local.port() {
            break port;
        }
        tokio::select! {
            ended = &mut serving => ended?,
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    };
    let ready = json!({
        "fingerprint": home.localsend()?.fingerprint(),
        "port": port,
        "into": into,
    });
    say("ready", &Reply::ok(ready));
    let until = async {
        match timeout {
            Some(time) => tokio::time::sleep(time).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(until);
    let (mut last, mut open) = (Reply::ok(json!({})), true);
    // Whether it is the one transfer that `once` waits for.
    let tell = |event: &str, reply: &Reply| {
        say(event, reply);
        if event == "received"
            && let Err(error) = note(home, event, reply)
        {
            eprintln!("this transfer is not in `list --served`: {}", error.line());
        }
        once && event == "received"
    };
    loop {
        tokio::select! {
            ended = &mut serving => {
                ended?;
                break;
            }
            () = &mut until, if open => {
                if once {
                    last = Reply::fail(Exit::Unreachable, "timeout", "no transfer came in time");
                }
                open = false;
                stop.cancel();
            }
            _ = tokio::signal::ctrl_c(), if open => {
                open = false;
                stop.cancel();
            }
            Some((event, reply)) = heard.recv() => {
                if tell(event, &reply) {
                    last = Reply::new(reply.exit, json!({}));
                    open = false;
                    stop.cancel();
                }
            }
        }
    }
    while let Ok((event, reply)) = heard.try_recv() {
        if tell(event, &reply) {
            last = Reply::new(reply.exit, json!({}));
        }
    }
    Ok(last.with("event", "stopped"))
}

struct Inbox {
    home: Home,
    name: String,
    pin: Option<String>,
    folder: Folder,
    into: String,
    tell: mpsc::UnboundedSender<(&'static str, Reply)>,
    /// Where each accepted offer is saved, by its id.
    running: Arc<Mutex<HashMap<String, FolderDelivery>>>,
}

impl Host for Inbox {
    fn profile(&self) -> Profile {
        profile(&self.name)
    }

    fn interfaces(&self) -> Vec<Ipv4Addr> {
        networks().map(|(ip, _)| ip).collect()
    }

    fn pin(&self) -> Option<String> {
        self.pin.clone()
    }

    fn seen(&self, _: Seen) {}

    fn incoming(
        &self,
        offer: Offer,
        _: Cancel,
    ) -> BoxFuture<std::result::Result<Accepted, DeclineReason>> {
        let sender = &offer.sender.peer.fingerprint;
        let delivery = self.folder.delivery(sender, &offer.id);
        let (home, tell) = (self.home.clone(), self.tell.clone());
        let running = self.running.clone();
        let asked = asked(&offer, &self.into);
        Box::pin(async move {
            let ask = |asked: Reply| {
                drop(tell.send(("asked", asked.untrusted(&["claims", "names"]))));
            };
            question(&home, &offer.id, asked, ask).await?;
            lock(&running).insert(offer.id, delivery.clone());
            Ok(Accepted::new(Box::new(delivery), Cancel::never()))
        })
    }

    fn finished(&self, id: String, report: ReceiveReport) {
        let items: Vec<_> = (report.items.into_iter())
            .map(|item| (item.path, item.result))
            .collect();
        let delivery = lock(&self.running).remove(&id);
        let reply = arrived(&items, report.cancelled, delivery.as_ref());
        let reply = over_localsend(reply)
            .with("id", id)
            .with("fingerprint", report.sender.peer.fingerprint);
        let _ = self.tell.send(("received", reply));
    }
}

fn asked(offer: &Offer, into: &str) -> Value {
    let name = |item: &Item| item.path.as_deref().map(peerdrop::path::visible);
    let bytes: u64 = offer.items.iter().filter_map(|item| item.size).sum();
    json!({
        "fingerprint": offer.sender.peer.fingerprint,
        // A sender without a certificate only claims its fingerprint.
        "proven": offer.sender.proven,
        "claims": claims(&offer.sender.info),
        "items": offer.items.len(),
        "bytes": bytes,
        "names": offer.items.iter().take(5).filter_map(name).collect::<Vec<_>>(),
        "into": into,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_an_address_with_or_without_its_fingerprint() {
        let to = device("192.168.1.20").unwrap();
        assert_eq!(to.addr, "192.168.1.20:53317".parse().unwrap());
        assert!(to.fingerprint.is_none());
        let print = "AB".repeat(32);
        let to = device(&format!("{print}@10.0.0.2:4000")).unwrap();
        assert_eq!(to.addr, "10.0.0.2:4000".parse().unwrap());
        assert_eq!(to.fingerprint, Some(print.clone()));
        for wrong in ["", "phone", "AB@10.0.0.2", "@10.0.0.2", &print] {
            assert!(device(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_mask_covers_the_whole_network() {
        for (prefix, wanted) in [(0, 0), (24, 0xffff_ff00), (32, u32::MAX)] {
            assert_eq!(mask(prefix), wanted);
        }
        assert!(is_local("127.0.0.1:1".parse().unwrap()));
        assert!(!is_local("192.0.2.1:1".parse().unwrap()));
    }

    /// Six at once, as the end of the transfer and that of the listener come
    /// together and either can be heard first.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_transfer_that_the_timeout_cuts_off_gives_its_exit_code() {
        let one = || async {
            let root = tempfile::tempdir().unwrap();
            let home = Home::open(Some(root.path().join("home"))).unwrap();
            let (tell, heard) = mpsc::unbounded_channel();
            let host = Inbox {
                home: home.clone(),
                name: "there".into(),
                pin: None,
                folder: Folder::open(root.path().join("inbox"), FolderOptions::default()).unwrap(),
                into: String::new(),
                tell,
                running: Arc::default(),
            };
            let local = LocalSend::new(home.localsend().unwrap())
                .listen_on((Ipv4Addr::LOCALHOST, 0).into());
            let time = Some(Duration::from_secs(5));
            let receiving = receive(&home, &local, host, heard, true, time);
            let sending = async {
                let port = loop {
                    match local.port() {
                        Some(port) => break port,
                        None => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                };
                let peer = Peer {
                    addr: (Ipv4Addr::LOCALHOST, port).into(),
                    fingerprint: home.localsend().unwrap().fingerprint().into(),
                };
                // Its bytes never come.
                let source = peerdrop::Source::new(|| {
                    let (writer, reader) = tokio::io::duplex(1);
                    std::mem::forget(writer);
                    Box::pin(async { Ok(Box::pin(reader) as _) })
                });
                let item = Item {
                    id: "0".into(),
                    kind: ItemKind::File,
                    path: Some("a.txt".into()),
                    size: Some(9),
                    ..Item::default()
                };
                let source = Some(source);
                let files = vec![peerdrop::Outgoing { item, source }];
                let from = LocalSend::new(peerdrop_localsend::Identity::generate().unwrap());
                let (me, never) = (profile("here"), Cancel::never());
                from.send(&me, &peer, None, files, never, Events::default())
                    .await
            };
            let approving = async {
                while home.pending().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let id = home.pending().unwrap()[0]["id"].clone();
                home.say("approve", id.as_str().unwrap()).unwrap();
            };
            tokio::join!(receiving, sending, approving).0.unwrap().exit
        };
        let all = tokio::join!(one(), one(), one(), one(), one(), one());
        assert_eq!(<[Exit; 6]>::from(all), [Exit::Cancelled; 6]);
    }
}
