//! The commands that start a transfer, and those that look after one that did
//! not end well.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::nearby::{Nearby, Sighting};
use peerdrop::state::State;
use peerdrop::token::new_id;
use peerdrop::v2::capability::X_EXEC_MODE;
use peerdrop::wire::{
    DeclineReason, DeviceKind, Item, ItemKind, ItemResult, Offer, Profile, Status,
};
use peerdrop::{
    ActivePath, Answer, Canceller, Error, Event, Events, FetchOptions, Folder, FolderDelivery,
    FolderOptions, Incoming, Keep, LeftOut, Node, Outgoing, ReceiveReport, SendEnd, SendOptions,
    SendReport, Session, from_paths, from_reader, from_text, v2,
};
use serde_json::json;

use crate::home::{self, Home, Items, Kind, Record, Stamp, Stop, Stopped, now_ms};
use crate::links::{parse_link, read_code, read_link, write_link};
use crate::network::{self, Network};
use crate::reply::{self, Exit, Recovery, Reply, Result, send_end, wire_name};
use crate::serve::by_name;
use crate::trace::{Attempt, Trace};

/// The time one connection gets to come about.
pub const CONNECT: Duration = Duration::from_secs(30);

/// How long a peer that was not seen nearby has to say its version.
const ASK: Duration = Duration::from_secs(10);

/// The most time a retry spends on digests before it sends (audit ticket 4).
pub(crate) const DIGEST_WITHIN: Duration = Duration::from_secs(2);

/// The word with the ids of the large files that went with a digest.
const OFFERED: &str = "digests";

pub const WRONG_CODE: &str =
    "that code is wrong, or it was used, tried too often or is over; ask for a new one";

/// The PeerDrop version a transfer speaks. Kept and shown as its number.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(from = "u8", into = "u8")]
pub enum Protocol {
    V1 = 1,
    V2 = 2,
}

impl From<u8> for Protocol {
    /// What is not 2 has always been taken for 1.
    fn from(number: u8) -> Self {
        match number {
            2 => Self::V2,
            _ => Self::V1,
        }
    }
}

impl From<Protocol> for u8 {
    fn from(protocol: Protocol) -> Self {
        protocol as u8
    }
}

/// `--protocol`, read as its number.
pub fn protocol() -> impl clap::builder::TypedValueParser<Value = Protocol> {
    use clap::builder::TypedValueParser;
    clap::builder::PossibleValuesParser::new(["1", "2"]).map(|number| match &*number {
        "1" => Protocol::V1,
        _ => Protocol::V2,
    })
}

/// How long and how often to try. The same for every transfer.
#[derive(Debug, Clone, clap::Args)]
pub struct Trying {
    /// Give up after this long, for example 90s, 10m or 2h. What arrived is
    /// kept, and `retry` goes on from there
    #[arg(long, value_parser = crate::duration, default_value = "1h", value_name = "TIME")]
    pub timeout: Duration,
    /// How long to wait for the other person to answer
    #[arg(long, value_parser = crate::duration, default_value = "11m", value_name = "TIME")]
    pub answer_timeout: Duration,
    /// How often to connect again when the connection breaks
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=20))]
    pub attempts: u32,
    /// Print progress on stderr
    #[arg(long)]
    pub progress: bool,
    /// Write what happens to this new file, in facts that are safe to pass on:
    /// see `doctor`
    #[arg(long, value_name = "FILE")]
    pub trace_out: Option<PathBuf>,
    /// The most bytes per second to send: `--max-rate` of `send` and `retry`
    #[arg(skip)]
    pub max_rate: Option<std::num::NonZeroU64>,
}

#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// Omit app and device labels from the v2 greeting. The authenticated
    /// peer ID is still visible
    #[arg(long)]
    pub no_labels: bool,
    #[command(flatten)]
    pub compression: network::Compression,
    #[command(flatten)]
    pub ranges: network::Ranges,
    #[command(flatten)]
    pub exec: network::Exec,
    /// Send nothing: say what would be sent, and check that the receiver can be
    /// reached. `retry` with the `id` of the reply then sends exactly that. Only
    /// the receiver can check the permission, when it gets the offer
    #[arg(long, conflicts_with_all = ["stdin", "experimental_code", "trace_out"])]
    pub dry_run: bool,
    /// Files and folders to send
    #[arg(required_unless_present_any = ["text", "stdin"])]
    pub paths: Vec<PathBuf>,
    /// The file that holds the other peer's link, `-` to read the link from
    /// stdin, or the id of a peer `discover` found
    #[arg(
        long,
        value_name = "LINK_FILE",
        required_unless_present = "experimental_code"
    )]
    pub to: Option<String>,
    /// An experiment whose cryptography nobody outside the project has
    /// reviewed: send with the code that `serve --experimental-code` printed on
    /// the other machine. The file that holds the code, or `-` to type it.
    /// Without --to, the other machine is looked for on this network. It speaks
    /// PeerDrop 2, and cannot be retried
    #[arg(long, value_name = "CODE_FILE", conflicts_with = "experimental_exec")]
    pub experimental_code: Option<String>,
    /// Also send this short text
    #[arg(long)]
    pub text: Option<String>,
    /// Send what comes in on stdin, as a file with this name. It cannot be retried
    #[arg(long, value_name = "NAME", conflicts_with_all = ["paths", "text"])]
    pub stdin: Option<String>,
    /// Your own id for this transfer. The same id again goes on with it and
    /// never makes a second copy
    #[arg(long, value_parser = crate::id)]
    pub id: Option<String>,
    #[command(flatten)]
    pub network: Network,
    /// The PeerDrop version to speak. Without it the link says which, or the
    /// peer itself
    #[arg(long, value_parser = protocol())]
    pub protocol: Option<Protocol>,
    /// Send no faster than this many bytes per second, over all files at
    /// once, for example 500K, 2M or 1G (K is 1024)
    #[arg(long, value_parser = crate::rate, value_name = "RATE")]
    pub max_rate: Option<std::num::NonZeroU64>,
    #[command(flatten)]
    pub trying: Trying,
}

#[derive(Debug, clap::Args)]
pub struct FetchArgs {
    /// Omit app and device labels from the v2 greeting. The authenticated
    /// peer ID is still visible
    #[arg(long)]
    pub no_labels: bool,
    #[command(flatten)]
    pub compression: network::Compression,
    #[command(flatten)]
    pub reuse: network::Reuse,
    #[command(flatten)]
    pub exec: network::Exec,
    /// Save nothing: say what the share holds, and what would become of each
    /// file here. `retry` with the `id` of the reply then fetches exactly that.
    /// It uses up nothing of the link. Needs a link for PeerDrop 2
    #[arg(long, conflicts_with = "trace_out")]
    pub dry_run: bool,
    /// The file that holds the share's link, or `-` to read the link from stdin
    #[arg(long, value_name = "LINK_FILE")]
    pub from: String,
    /// The folder to save into. It is made if it is not there
    #[arg(long, value_name = "FOLDER")]
    pub into: PathBuf,
    /// Let a fetched file take the place of one with the same name, which is
    /// gone then. Without it, the new one gets a number
    #[arg(long)]
    pub replace: bool,
    /// Your own id for this transfer. The same id again goes on with it and
    /// never makes a second copy
    #[arg(long, value_parser = crate::id)]
    pub id: Option<String>,
    #[command(flatten)]
    pub network: Network,
    #[command(flatten)]
    pub trying: Trying,
}

pub async fn send(home: &Home, mut args: SendArgs) -> Result<Reply> {
    args.trying.max_rate = args.max_rate;
    args.network.compress = args.compression.experimental_compress;
    args.network.check()?;
    let exec = args.exec.on()?;
    let (to, typed) = (args.to.as_deref(), args.experimental_code.as_deref());
    let dashes = [to, typed]
        .iter()
        .filter(|from| **from == Some("-"))
        .count();
    if dashes + usize::from(args.stdin.is_some()) > 1 {
        let both = "stdin holds either the link, the code or the content; put the others in files";
        return Err(Reply::fail(Exit::Usage, "usage", both));
    }
    let code = typed.map(read_code).transpose()?;
    let (link, version) = match (to, &code) {
        (Some(to), _) => read_link(to)?,
        (None, Some(code)) => (find_code(code, &args.network).await?, Some(Protocol::V2)),
        (None, None) => unreachable!("clap asks for one of them"),
    };
    if version == Some(Protocol::V2) && link.mode == Mode::Pull {
        let wrong = "use fetch with a share link, or ask for a receiver link to send files";
        return Err(Reply::fail(Exit::Usage, "link_damaged", wrong));
    }
    // A paired device is named by its id, and knows this machine by its own.
    let paired = code.is_none()
        && version.is_none()
        && args.protocol != Some(Protocol::V1)
        && home.state()?.paired(&link.peer)?.is_some();
    let mut seen = Vec::new();
    let protocol = match code {
        Some(_) => Protocol::V2,
        None if paired => Protocol::V2,
        None => match args.protocol.or(version) {
            Some(protocol) => protocol,
            None => match earlier_version(home, args.id.as_deref())? {
                Some(protocol) => protocol,
                None => {
                    let protocol;
                    (protocol, seen) = version_of(&link, &args.network).await;
                    protocol
                }
            },
        },
    };
    if version > Some(protocol) {
        let wrong = "that link is for PeerDrop 2; leave `--protocol 1` out";
        return Err(Reply::fail(Exit::Usage, "link_damaged", wrong));
    }
    let stdin = match &args.stdin {
        Some(name) => {
            let stdin = Box::pin(tokio::io::stdin());
            Some(vec![match protocol {
                Protocol::V2 => v2::from_reader(name, stdin),
                Protocol::V1 => from_reader(name, stdin).map_err(nothing)?,
            }])
        }
        None => None,
    };
    let key = match paired {
        true => home::write_key(&home.key()?),
        false => home::new_key(),
    };
    let mut record = Record {
        paired,
        ranges: args.ranges.experimental_ranges,
        exec,
        paths: absolute(&args.paths)?,
        text: args.text,
        ..Record::new(
            Kind::Send,
            args.id.clone(),
            &link,
            args.network,
            protocol,
            key,
        )
    };
    let _claim = home.claim(&record.id)?;
    if let Some(earlier) = home.load(&record.id)? {
        let same = earlier.kind == Kind::Send
            && !earlier.once
            && record.network.accepts_saved_route(&earlier.network)
            && earlier.protocol == record.protocol
            && earlier.paths == record.paths
            && earlier.text == record.text
            && parse_link(&earlier.link, earlier.protocol).is_ok_and(|l| l.peer == link.peer);
        if !same || stdin.is_some() || code.is_some() {
            let once = earlier.once || stdin.is_some() || code.is_some();
            return Err(in_use(&record, &earlier, once));
        }
        // The link may be a newer one: only the peer has to be the same.
        let newer = (record.link, record.network.compress, record.ranges);
        record = earlier;
        (record.link, record.network.compress, record.ranges) = newer;
        record.exec = exec;
    }
    record.labels(args.no_labels)?;
    // Walk the tree once for both the durable record and the first offer.
    // Each further attempt must collect and check it again.
    record.once = stdin.is_some() || code.is_some();
    let (items, skipped) = match stdin {
        Some(pipe) => (pipe, Vec::new()),
        None => collect(&record)?,
    };
    if record.files.is_empty() {
        record.files = stamps(&items);
    } else {
        check_sources(&record, &items)?;
    }
    let earlier = match args.id {
        None => unfinished(home, &record)?,
        Some(_) => None,
    };
    let mut reply = if args.dry_run {
        preview_send(home, record, &args.trying).await?
    } else {
        home.save(&record)?;
        started(&record, earlier.as_ref());
        run_send(home, record, Some(items), code, false, &args.trying, seen).await?
    };
    if let Some(earlier) = &earlier {
        reply = reply.warn("earlier_unfinished", way_on(earlier));
    }
    let left_out = skipped.iter().map(ToString::to_string).collect();
    Ok(with_left_out(reply, left_out))
}

/// Tells what was named and is not sent.
pub fn with_left_out(reply: Reply, left_out: Vec<String>) -> Reply {
    if left_out.is_empty() {
        return reply;
    }
    let count = json!({ "count": left_out.len() });
    let reply = reply.cut("left_out", left_out, SAVED);
    reply.warn("left_out", count)
}

/// A peer to look around on this network alone, so without the relays and
/// lookup of a private one.
async fn looker(network: &Network) -> Result<Node> {
    let here = Network {
        local: true,
        route: network.route,
        ..Network::default()
    };
    network::start(home::parse_key(&home::new_key())?, &here, None).await
}

/// The version that transfer `id` began with: each has deliveries of its own.
fn earlier_version(home: &Home, id: Option<&str>) -> Result<Option<Protocol>> {
    let Some(id) = id else { return Ok(None) };
    Ok(home.load(id)?.map(|earlier| earlier.protocol))
}

/// The version that the peer behind `to` speaks, as it says on this network, and
/// where it was seen. One that is not seen in time is asked.
async fn version_of(to: &Link, network: &Network) -> (Protocol, Vec<SocketAddr>) {
    use n0_future::StreamExt;
    let Ok(node) = looker(network).await else {
        return (Protocol::V1, Vec::new());
    };
    let look = async {
        let nearby = node.nearby(false).ok()?;
        let mut sightings = nearby.watch().await;
        while let Some(sighting) = sightings.next().await {
            match sighting {
                Sighting::Seen { link, protocol } if link.peer == to.peer => {
                    return Some((protocol, link.addrs));
                }
                _ => {}
            }
        }
        None
    };
    // With `--local` nothing else finds it either, so this waits as long as the
    // connection would. Without, it may be somewhere else.
    let within = match network.local {
        true => CONNECT,
        false => Duration::from_secs(3),
    };
    let seen = tokio::time::timeout(within, look).await;
    node.close().await;
    match seen {
        // A later version comes with those before it.
        Ok(Some((version, at))) if version >= 2 => (Protocol::V2, at),
        Ok(Some((_, at))) => (Protocol::V1, at),
        _ => (ask_version(to, network).await, Vec::new()),
    }
}

/// Version 1 if the peer does not answer: every later one has to speak it.
async fn ask_version(to: &Link, network: &Network) -> Protocol {
    // Not with this device's own key, as the transfer may use another.
    let started = match home::parse_key(&home::new_key()) {
        Ok(key) => Peer::on(key, network, to, None).await,
        Err(error) => Err(error),
    };
    let Ok((node, _nearby)) = started else {
        return Protocol::V1;
    };
    let version = node.version(to, ASK).await;
    node.close().await;
    match version {
        Ok(version) if version >= 2 => Protocol::V2,
        _ => Protocol::V1,
    }
}

/// The peer on this network that shows the slot of `code`.
pub async fn find_code(code: &v2::Code, network: &Network) -> Result<Link> {
    let node = looker(network).await?;
    let nearby = node.nearby(false)?;
    let found = nearby.find_slot(code.slot(), CONNECT).await;
    node.close().await;
    Ok(found?)
}

pub async fn fetch(home: &Home, mut args: FetchArgs) -> Result<Reply> {
    args.network.compress = args.compression.experimental_compress;
    args.network.check()?;
    let exec = args.exec.on()?;
    let (link, protocol) = read_link(&args.from)?;
    let protocol = protocol.unwrap_or(Protocol::V1);
    if link.mode != Mode::Pull {
        let wrong =
            "that link is not one to fetch from; ask for one made with `token create --share`";
        return Err(Reply::fail(Exit::Usage, "link_damaged", wrong));
    }
    let mut record = Record {
        into: Some(std::path::absolute(&args.into)?),
        replace: args.replace,
        reuse: args.reuse.experimental_reuse,
        exec,
        ..Record::new(
            Kind::Fetch,
            args.id.clone(),
            &link,
            args.network,
            protocol,
            home::new_key(),
        )
    };
    let _claim = home.claim(&record.id)?;
    if let Some(earlier) = home.load(&record.id)? {
        let same = earlier.kind == Kind::Fetch
            && earlier.into == record.into
            && record.network.accepts_saved_route(&earlier.network)
            // Each version has deliveries of its own.
            && earlier.protocol == protocol
            && parse_link(&earlier.link, protocol).is_ok_and(|l| l.peer == link.peer);
        if !same {
            return Err(in_use(&record, &earlier, false));
        }
        let newer = (
            record.link,
            record.network.compress,
            record.reuse,
            record.replace,
        );
        record = earlier;
        (
            record.link,
            record.network.compress,
            record.reuse,
            record.replace,
        ) = newer;
        record.exec = exec;
    }
    record.labels(args.no_labels)?;
    let earlier = match args.id {
        None => unfinished(home, &record)?,
        Some(_) => None,
    };
    let reply = if args.dry_run {
        preview_fetch(home, record, &args.trying).await?
    } else {
        home.save(&record)?;
        started(&record, earlier.as_ref());
        run_fetch(home, record, &args.trying).await?
    };
    Ok(match &earlier {
        Some(earlier) => reply.warn("earlier_unfinished", way_on(earlier)),
        None => reply,
    })
}

/// Says the id at once: whoever is stopped before the reply can go on with it.
fn started(record: &Record, earlier: Option<&Record>) {
    eprintln!("transfer {}", record.id);
    if let Some(earlier) = earlier {
        eprintln!(
            "the same was started before as {} and did not finish",
            earlier.id
        );
    }
}

/// An earlier transfer of the same that did not finish, where a new one can
/// make a second copy.
fn unfinished(home: &Home, record: &Record) -> Result<Option<Record>> {
    if record.once {
        return Ok(None);
    }
    let peer = |r: &Record| parse_link(&r.link, r.protocol).map(|l| l.peer).ok();
    let to = peer(record);
    let same = |r: &Record| {
        let what = |r: &Record| (r.kind, r.paths.clone(), r.text.clone(), r.into.clone());
        let begun = r.outcome.as_deref() != Some("previewed") && r.way_on().is_some();
        r.id != record.id && begun && !r.once && what(r) == what(record) && peer(r) == to
    };
    let (all, unreadable) = home.records()?;
    // One of those may be this very transfer. An id of its own says it is not.
    if let Some(id) = unreadable.first() {
        return Err(home::unreadable(id, &"give a new one with --id"));
    }
    Ok(all.into_iter().find(same))
}

fn way_on(record: &Record) -> serde_json::Value {
    json!({ "id": record.id, "recovery": record.way_on().map(Recovery::name) })
}

/// The entries that a preview or a reply lists.
fn listed(reply: Reply, entries: Vec<serde_json::Value>, bytes: u64) -> Reply {
    let total = entries.len();
    let reply = reply.cut("entries", entries, SAVED);
    reply.with("total", total).with("bytes", bytes)
}

/// Keeps `record` as it was shown, for `retry`.
fn previewed(home: &Home, mut record: Record) -> Result<Reply> {
    // One that went further already stays what it is.
    record.outcome.get_or_insert_with(|| "previewed".into());
    home.save(&record)?;
    let peer = parse_link(&record.link, record.protocol)
        .map(|l| l.peer)
        .unwrap_or_default();
    let reply = Reply::ok(json!({ "state": "previewed", "peer": peer }));
    let reply = reply.with("protocol", u8::from(record.protocol));
    if record.ended_by_person().is_some() {
        return Ok(reply.with("id", record.id));
    }
    Ok(reply.recover(&record.id, record.recovery()))
}

async fn preview_send(home: &Home, record: Record, trying: &Trying) -> Result<Reply> {
    // Any answer will do: the receiver is there, and is the one meant.
    let asked = tokio::time::timeout(trying.timeout, ask_receiver(home, &record));
    asked.await.map_err(|_| timed_out())??;
    let entry = |f: &Stamp| json!({ "path": f.path, "size": f.size });
    let entries = record.files.iter().map(entry).collect();
    let bytes = record.files.iter().filter_map(|f| f.size).sum();
    Ok(listed(previewed(home, record)?, entries, bytes))
}

async fn preview_fetch(home: &Home, mut record: Record, trying: &Trying) -> Result<Reply> {
    if record.protocol != Protocol::V2 {
        let old = "--dry-run needs a link for PeerDrop 2";
        return Err(Reply::fail(Exit::Usage, "usage", old));
    }
    let into = record.into.clone().unwrap_or_default();
    // The folder itself is not made. What is there of it has the same disk.
    let there = into.ancestors().find(|p| p.exists()).unwrap_or(&into);
    let folder = Folder::open(there, FolderOptions::default())?;
    let state = home.state()?;
    let offered = Arc::new(Mutex::new(None::<(String, Vec<Item>)>));
    let peer = Peer::start(&record).await?;
    let options = FetchOptions {
        delivery_id: record.delivery.clone(),
        ..FetchOptions::default()
    };
    let seen = offered.clone();
    let choose = move |offer: Incoming| -> BoxFuture<v2::Chosen> {
        Box::pin(async move {
            let room = folder.delivery(&offer.peer, &offer.delivery_id);
            peerdrop::Destination::prepare(&room, &offer.items).await?;
            *lock(&seen) = Some((offer.delivery_id, offer.items));
            Err(DeclineReason::UserDeclined)
        })
    };
    let ask = async {
        let session = peer.dial_v2().await?;
        let token = peer.link.token.as_ref();
        session.fetch(&state, token, options, choose).await
    };
    let got = tokio::time::timeout(trying.timeout, ask).await;
    peer.close().await;
    let Some((delivery, items)) = lock(&offered).take() else {
        return Err(match got {
            Ok(Err(error)) => error.into(),
            _ => timed_out(),
        });
    };
    record.delivery = Some(delivery);
    let replace = record.replace;
    let reply = previewed(home, record)?;
    Ok(fetch_listing(reply, &items, &into, replace))
}

fn fetch_listing(reply: Reply, items: &[Item], into: &std::path::Path, replace: bool) -> Reply {
    let bytes = items.iter().filter_map(|i| i.size).sum();
    let mut executables = 0_usize;
    let entry = |item: &Item| {
        let taken = |path: &String| std::fs::symlink_metadata(into.join(path)).is_ok();
        let will = match item.path.as_ref().is_some_and(taken) {
            true if item.kind == ItemKind::Dir => "keep",
            true if replace => "replace",
            true => "rename",
            false => "create",
        };
        let mut entry = json!({ "path": item.path, "size": item.size, "will": will });
        if item.exec {
            entry["executable"] = true.into();
            executables += 1;
        }
        entry
    };
    let entries = items.iter().map(entry).collect();
    let mut reply = listed(reply, entries, bytes);
    if executables > 0 {
        reply = reply.with("executables", executables);
    }
    reply
        .with("into", into.display().to_string())
        .untrusted(&["entries[].path"])
}

pub async fn retry(home: &Home, id: &str, accept_copy: bool, trying: &Trying) -> Result<Reply> {
    let record = home.find(id)?;
    let _claim = home.claim(id)?;
    match record.kind {
        Kind::Fetch => run_fetch(home, record, trying).await,
        Kind::Send => {
            if record.once {
                let message = "this came from stdin or went by a code, and neither works twice; \
                               send the content again as a new transfer if check says it did not arrive";
                let reply = Reply::fail(Exit::Failed, "not_repeatable", message);
                return Err(reply.recover(id, Recovery::Check));
            }
            run_send(home, record, None, None, accept_copy, trying, Vec::new()).await
        }
    }
}

/// Why a person has to decide about a retry (§3.7).
const FORGOTTEN: &str = "the receiver cannot confirm how much arrived. A retry may make a \
                         second copy, so ask the user first";

/// Asks what became of a delivery. With `wait`, again until it has ended.
pub async fn check(home: &Home, id: &str, wait: Option<Duration>) -> Result<Reply> {
    let deadline = Instant::now() + wait.unwrap_or_default();
    loop {
        let reply = check_once(home, id).await?;
        let pause = match reply.get("state").and_then(|state| state.as_str()) {
            // In another process here, or at the receiver.
            Some("running") => home::POLL,
            Some("active") => Duration::from_secs(5),
            _ => return Ok(reply),
        };
        if Instant::now() + pause > deadline {
            return Ok(reply);
        }
        tokio::time::sleep(pause).await;
    }
}

/// What the receiver says of the delivery of `record`.
async fn ask_receiver(home: &Home, record: &Record) -> Result<Answer> {
    let mut peer = Peer::start(record).await?;
    let answer = if record.protocol == Protocol::V2 {
        // Without the code of a meeting, as that works once: only this peer's
        // own identity counts here.
        if record.paired {
            peer.paired = Some(home.state()?);
        }
        let mut session = peer.dial_v2().await?;
        let answer = match session.check(&record.id).await {
            Err(Error::Unsupported(_)) => Answer::Unknown,
            answer => answer?,
        };
        session.close();
        answer
    } else {
        let mut session = peer.dial().await?;
        let answer = session.check(&record.id).await?;
        session.close();
        answer
    };
    peer.close().await;
    Ok(answer)
}

/// Asks the receiver what became of a delivery, and sends nothing.
async fn check_once(home: &Home, id: &str) -> Result<Reply> {
    let mut record = home.find(id)?;
    let ended = record.ended_by_person().map(str::to_owned);
    let explain = |reply: Reply| match &ended {
        Some(problem) if reply.exit != Exit::Ok => reply.with("last_problem", problem.as_str()),
        _ => reply,
    };
    let reply = |exit, state: &str| explain(Reply::new(exit, json!({ "id": id, "state": state })));
    let retry = |reply: Reply| match ended {
        Some(_) => reply,
        None => reply.recover(id, Recovery::Retry),
    };
    if record.outcome.as_deref() == Some("arrived") {
        return Ok(reply(Exit::Ok, "arrived"));
    }
    let Ok(_claim) = home.lock(id) else {
        let running = reply(Exit::Unconfirmed, "running");
        return Ok(running.recover(id, Recovery::Check));
    };
    if record.kind == Kind::Fetch {
        // This side is the receiver: it knows by itself.
        if record.skipped > 0 {
            return Ok(reply(Exit::Partial, "partial").with("skipped", record.skipped));
        }
        return Ok(retry(reply(Exit::Partial, "not_arrived")));
    }
    let answer = ask_receiver(home, &record).await.map_err(explain);
    let answer = answer.map_err(|failed| match failed.exit {
        Exit::Unreachable => failed.recover(id, Recovery::Check),
        _ => failed.with("id", id),
    })?;
    Ok(match answer {
        Answer::Ended(results) => {
            let (all, unknown) = outcomes(&record, &results);
            if all
                .iter()
                .all(|(_, status, _)| matches!(*status, "saved" | "received"))
            {
                record.outcome = Some("arrived".into());
                record.last_problem = None;
                record.skipped = 0;
                home.save(&record)?;
                home.take_word("sent", id)?;
                home.take_word(OFFERED, id)?;
                return Ok(reply(Exit::Ok, "arrived").with_items(&all));
            }
            let exit = if unknown {
                Exit::Unconfirmed
            } else {
                Exit::Partial
            };
            let partial = reply(exit, "partial").with_items(&all);
            let skipped = all
                .iter()
                .filter(|(_, status, _)| *status == "skipped")
                .count() as u64;
            if skipped > 0 || record.skipped > 0 {
                // Missing results cannot undo a previous selection.
                if skipped > 0 {
                    record.skipped = skipped;
                }
                home.save(&record)?;
                partial
                    .with("skipped", record.skipped)
                    .with("message", REVIEW_SELECTION)
            } else if !record.repeatable() {
                partial.with("message", "this one-time transfer cannot be retried")
            } else if unknown && home.has_word("sent", id) {
                // `retry` stops here too.
                let partial = partial.with("message", FORGOTTEN);
                partial.recover(id, Recovery::ConfirmCopy)
            } else {
                retry(partial)
            }
        }
        Answer::Active => {
            let active = reply(Exit::Unconfirmed, "active");
            active.recover(id, Recovery::Check)
        }
        _ if record.skipped > 0 => reply(Exit::Unconfirmed, "unknown")
            .with("skipped", record.skipped)
            .with("message", REVIEW_SELECTION),
        _ if !record.repeatable() => reply(Exit::Unconfirmed, "unknown").with(
            "message",
            "this one-time transfer cannot be retried and may already have arrived",
        ),
        Answer::Unknown if home.has_word("sent", id) => {
            let unknown = reply(Exit::Unconfirmed, "unknown").with("message", FORGOTTEN);
            unknown.recover(id, Recovery::ConfirmCopy)
        }
        // Unknown, or an answer of a later version.
        _ => retry(
            reply(Exit::Unconfirmed, "unknown")
                .with("message", "the receiver cannot confirm what arrived"),
        ),
    })
}

/// Stops a transfer of this program, in whatever process it runs.
pub async fn cancel(home: &Home, id: &str) -> Result<Reply> {
    let reply = |stopped: bool| Reply::ok(json!({ "id": id, "cancelled": stopped }));
    let known = home.load(id)?.is_some();
    if known && home.lock(id).is_ok() {
        return Ok(not_running(reply(false)));
    }
    let _stopping = my_turn(home, id, known).await?;
    home.say("cancel", id)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    // Without a record, all there is to see is whether someone took the word.
    let over = || match known {
        true => home.lock(id).is_ok(),
        false => !home.has_word("cancel", id),
    };
    let over = wait_for(deadline, || over().then_some(())).await.is_some();
    // It heard this, but can wait longer than that for the other peer's receipt.
    if !home.take_word("cancel", id)? {
        return Ok(reply(true));
    }
    if over {
        // It ended by itself before it looked.
        return Ok(not_running(reply(false)));
    }
    Err(unheard(home, id, known))
}

/// Waits for another command that stops the same transfer, for as long as that
/// one waits for its answer.
async fn my_turn(home: &Home, id: &str, known: bool) -> Result<Option<std::fs::File>> {
    if !known {
        return Ok(None);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let free = wait_for(deadline, || match home.stopping(id) {
        Err(busy) if busy.reason() == Some("busy") => None,
        done => Some(done),
    });
    free.await.unwrap_or_else(|| home.stopping(id)).map(Some)
}

fn not_running(reply: Reply) -> Reply {
    let reply = reply.with("message", "it was not running");
    reply.warn("not_running", json!({}))
}

/// Nobody took a word about `id` in time.
fn unheard(home: &Home, id: &str, known: bool) -> Reply {
    if known {
        home::busy(id)
    } else {
        home.no_transfer(id)
    }
}

/// Pauses a transfer of this program, or pauses or cancels `items` of it, in
/// whatever process it runs.
pub async fn stop(
    home: &Home,
    id: &str,
    reason: Option<v2::PauseReason>,
    items: Vec<String>,
) -> Result<Reply> {
    let wish = Stop {
        pause: reason.is_some(),
        backgrounded: reason == Some(v2::PauseReason::Backgrounded),
        items,
    };
    let done = if wish.pause { "paused" } else { "cancelled" };
    let recovery = home.load(id)?.as_ref().map(Record::recovery);
    let (known, whole) = (recovery.is_some(), wish.items.is_empty());
    if known && home.lock(id).is_ok() {
        return Ok(not_running(Reply::ok(json!({ "id": id, done: false }))));
    }
    let _stopping = my_turn(home, id, known).await?;
    // Another command's wish may not be heard yet.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    wait_for(deadline, || (!home.has_word("stop", id)).then_some(())).await;
    home.take_word("stopped", id)?;
    home.say_this("stop", id, &wish)?;
    // Give the transfer a look's time to hear it, even when the wait above took it all.
    tokio::time::sleep(home::POLL).await;
    let said = wait_for(deadline, || {
        // Looked at first: it answers before it ends.
        let ended = known && home.lock(id).is_ok();
        match home.take_this::<Stopped>("stopped", id) {
            Ok(None) if !ended => None,
            said => Some(said),
        }
    });
    let said = said.await.transpose()?;
    let Some(Some(said)) = said else {
        home.take_word("stop", id)?;
        return match said {
            // It ended by itself before it looked.
            Some(_) => Ok(not_running(Reply::ok(json!({ "id": id, done: false })))),
            None => Err(unheard(home, id, known)),
        };
    };
    if said.cannot {
        let message = "this transfer speaks PeerDrop 1, which can only be cancelled as a whole";
        let reply = Reply::fail(Exit::Failed, "not_pausable", message).with("id", id);
        return Err(reply.next(format!("peerdrop cancel {id}")));
    }
    if !said.unknown.is_empty() {
        let message = "no item of this transfer has that path, so nothing was stopped";
        let reply = Reply::fail(Exit::Failed, "not_found", message);
        let known = home.load(id)?.map(|r| r.files).unwrap_or_default();
        let near = reply::closest(&said.unknown[0], known.into_iter().map(|f| f.path));
        let reply = reply.with("id", id).with("unknown", said.unknown);
        return Err(match near {
            Some(near) => reply.with("closest", near),
            None => reply,
        });
    }
    let reply = Reply::ok(json!({ "id": id, done: true }));
    if !whole {
        return Ok(reply.with("items", wish.items));
    }
    if known {
        wait_for(deadline, || home.lock(id).is_ok().then_some(())).await;
    }
    Ok(match recovery {
        Some(action) => reply.recover(id, action),
        None => reply.with("message", "the device that started it can go on with it"),
    })
}

/// Looks every [`home::POLL`] until `found` gives something, or `deadline` is past.
async fn wait_for<T>(
    deadline: tokio::time::Instant,
    mut found: impl FnMut() -> Option<T>,
) -> Option<T> {
    loop {
        if let Some(found) = found() {
            return Some(found);
        }
        if tokio::time::Instant::now() > deadline {
            return None;
        }
        tokio::time::sleep(home::POLL).await;
    }
}

pub fn list(home: &Home, limit: usize) -> Result<Reply> {
    let (all, unreadable) = home.records()?;
    let mut dropped_paths = 0;
    let transfers: Vec<_> = all
        .iter()
        .take(limit)
        .map(|record| {
            let mut line = json!({
                "id": record.id,
                "kind": record.kind,
                "created_ms": record.created_ms,
                "outcome": record.outcome.as_deref().unwrap_or("unknown"),
                "peer": parse_link(&record.link, record.protocol).map(|l| l.peer).unwrap_or_default(),
                "local": record.network.local,
                "route": record.network.route,
            });
            match &record.into {
                Some(into) => line["into"] = into.display().to_string().into(),
                None => {
                    let mut paths = record.paths.iter();
                    line["paths"] = paths.by_ref().take(5).map(|p| p.display().to_string()).collect();
                    dropped_paths += paths.len();
                    line["files"] = record.files.len().into();
                    line["bytes"] = record
                        .files
                        .iter()
                        .filter_map(|f| f.size)
                        .sum::<u64>()
                        .into();
                }
            }
            if record.skipped > 0 {
                line["skipped"] = record.skipped.into();
                return line;
            }
            if let Some(next) = record.way_on() {
                line["recovery"] = next.name().into();
                line["next"] = json!([reply::command(next.suggestion(&record.id))]);
            }
            line
        })
        .collect();
    let mut reply =
        Reply::ok(json!({ "transfers": transfers })).dropped("transfers[].paths", dropped_paths);
    if !unreadable.is_empty() {
        reply = reply.with("unreadable", unreadable);
    }
    if all.len() > limit {
        let more = format!("peerdrop list --limit {}", all.len());
        let left = all.len() - limit;
        reply = reply
            .with("more", left)
            .dropped("transfers", left)
            .next(more);
    }
    Ok(reply)
}

/// Who shows itself on this network.
pub async fn discover(home: &Home, time: Duration) -> Result<Reply> {
    let on_this_network = Network {
        local: true,
        ..Network::default()
    };
    let node = network::start(home.key()?, &on_this_network, None).await?;
    let nearby = node.nearby(false)?;
    let mut found = std::collections::BTreeMap::new();
    let watch = async {
        use n0_future::StreamExt;
        let mut sightings = nearby.watch().await;
        while let Some(sighting) = sightings.next().await {
            match sighting {
                Sighting::Seen { link, protocol } => {
                    found.insert(link.peer.clone(), (link, protocol));
                }
                Sighting::Gone(peer) => {
                    found.remove(&peer);
                }
            }
        }
    };
    let _ = tokio::time::timeout(time, watch).await;
    // All at once, or each peer that never answers adds its whole wait.
    let probes = found.into_iter().map(|(id, (link, protocol))| {
        let node = &node;
        async move {
            let mut peer = json!({ "id": id, "protocol": protocol });
            let within = Duration::from_secs(3);
            let probed = async {
                match protocol {
                    1 => node.connect(&link, within).await?.probe().await,
                    _ => node.probe_v2(&link, within).await,
                }
            };
            // The dial has its time, and so has all of it: one that connects
            // and never answers holds nobody up.
            if let Ok(Ok(Some(probed))) = tokio::time::timeout(within, probed).await {
                let profile = probed.profile.cleaned();
                // Chosen by the peer, so anyone can claim any name.
                peer["claims"] = json!({ "device_name": profile.device_name, "app": profile.app });
            }
            peer
        }
    });
    let peers = n0_future::join_all(probes).await;
    // A peer that never answered may keep its connection open until QUIC
    // gives up on it, after 30 s. This process ends anyway.
    let _ = tokio::time::timeout(Duration::from_secs(3), node.close()).await;
    Ok(Reply::ok(json!({ "peers": peers })).untrusted(&["peers[].claims"]))
}

/// This side's connection for one transfer: its own identity, so that two
/// transfers at once never look like one peer in two places.
struct Peer {
    /// With what looks for the other peer on this network, if the link has no
    /// address.
    on: Mutex<(Node, Option<Nearby>)>,
    key: [u8; 32],
    network: Network,
    /// The experiments of v2 §11.4 that are on.
    applies: Vec<&'static str>,
    link: Link,
    protocol: Protocol,
    /// Where a peer with a bare id was seen. With many peers about, mDNS lets
    /// each answer only now and then, so it may not be seen again for a while.
    seen: Vec<SocketAddr>,
    /// Who is paired here, if the other peer is.
    paired: Option<Arc<State>>,
    /// The spoken code to prove, what counts its uses, and the number that
    /// came of it.
    code: Option<(v2::Code, Arc<State>)>,
    number: std::sync::OnceLock<String>,
    /// A transfer may lose its route even before it gets its first offer.
    connected: AtomicBool,
    /// What an earlier attempt had brought over already.
    kept: Arc<AtomicU64>,
    attempt: Arc<Mutex<Option<Attempt>>>,
    trace: Trace,
}

impl Peer {
    async fn start(record: &Record) -> Result<Self> {
        Self::start_on(record, None).await
    }

    async fn start_on(record: &Record, port: Option<u16>) -> Result<Self> {
        let key = home::parse_key(&record.key)?;
        let link = parse_link(&record.link, record.protocol)
            .map_err(|e| Reply::fail(Exit::Failed, "link_damaged", e.to_string()))?;
        Ok(Self {
            on: Mutex::new(Self::on(key, &record.network, &link, port).await?),
            key,
            network: record.network.clone(),
            applies: if record.exec {
                vec![X_EXEC_MODE]
            } else {
                vec![]
            },
            link,
            protocol: record.protocol,
            seen: Vec::new(),
            paired: None,
            code: None,
            number: std::sync::OnceLock::new(),
            connected: AtomicBool::new(false),
            kept: Arc::default(),
            attempt: Arc::default(),
            trace: Trace::default(),
        })
    }

    async fn on(
        key: [u8; 32],
        network: &Network,
        link: &Link,
        port: Option<u16>,
    ) -> Result<(Node, Option<Nearby>)> {
        let node = match network::start(key, network, port).await {
            Err(_) if port.is_some() => network::start(key, network, None).await?,
            result => result?,
        };
        // A bare id, as `discover` gives it, is looked up on this network.
        let nearby = if link.addrs.is_empty() {
            Some(node.nearby(false)?)
        } else {
            None
        };
        Ok((node, nearby))
    }

    fn node(&self) -> Node {
        lock(&self.on).0.clone()
    }

    fn finish_attempt(&self, home: &Home, error: Option<&Error>) {
        let done = lock(&self.attempt).take();
        if let Some(done) = done {
            let _ = done.record(home.folder(), error);
        }
    }

    /// Starts on the networks that this device is on now, if its node can't
    /// follow there. Without success the next attempt says what is wrong.
    async fn follow(&self) {
        let old = self.node();
        if old.has_moved()
            && let Ok(new) = Self::on(self.key, &self.network, &self.link, None).await
        {
            *lock(&self.on) = new;
            let _ = tokio::time::timeout(Duration::from_secs(3), old.close()).await;
        }
    }

    /// The link, with where the peer was seen if it has no address. The node
    /// looks for the peer as well, in case it moved.
    fn dialled(&self) -> Link {
        let mut link = self.link.clone();
        if link.addrs.is_empty() {
            link.addrs.clone_from(&self.seen);
        }
        self.trace.hints(&link);
        link
    }

    async fn dial(&self) -> std::result::Result<Session, Error> {
        let mut session = self.node().connect(&self.dialled(), CONNECT).await?;
        session.greet(&profile("peerdrop")).await?;
        if let Some(attempt) = lock(&self.attempt).as_mut() {
            attempt.connected(session.active_path());
        }
        Ok(session)
    }

    async fn dial_v2(&self) -> std::result::Result<v2::Session, Error> {
        let node = self.node();
        let us = (!self.network.no_labels).then(|| profile("peerdrop"));
        let session = match (&self.code, &self.paired) {
            (Some((code, state)), _) => {
                let session = node
                    .connect_by_code(&self.link, CONNECT, state, code)
                    .await?;
                // The other person sees it too, next to the question.
                let number = self
                    .number
                    .get_or_init(|| session.number().unwrap_or("").into());
                eprintln!("the number on both devices: {number}");
                Ok(session)
            }
            (None, Some(state)) => {
                let id = &self.link.peer;
                node.connect_paired_with(state, id, CONNECT, us.as_ref(), &self.applies)
                    .await
            }
            (None, None) => {
                let link = self.dialled();
                node.connect_v2_with(&link, CONNECT, us.as_ref(), &self.applies)
                    .await
            }
        }?;
        let session = session.applying(self.applies.clone());
        self.connected.store(true, Ordering::Relaxed);
        if let Some(attempt) = lock(&self.attempt).as_mut() {
            attempt.connected(session.active_path());
        }
        Ok(session)
    }

    async fn close(&self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.node().close()).await;
    }
}

pub fn profile(name: &str) -> Profile {
    Profile {
        app: format!("peerdrop-cli/{}", env!("CARGO_PKG_VERSION")),
        device_name: name.to_owned(),
        device_kind: DeviceKind::Cli,
    }
}

async fn run_send(
    home: &Home,
    record: Record,
    mut first: Option<Vec<Outgoing>>,
    code: Option<v2::Code>,
    accept_copy: bool,
    trying: &Trying,
    seen: Vec<SocketAddr>,
) -> Result<Reply> {
    let id = record.id.as_str();
    let v2 = record.protocol == Protocol::V2;

    let canceller = Canceller::default();
    let attempts = if record.once { 1 } else { trying.attempts };
    let retry = first.is_none();
    let mut items = || -> Result<Vec<Outgoing>> {
        if let Some(items) = first.take() {
            return Ok(items);
        }
        let (items, _) = collect(&record)?;
        check_sources(&record, &items)?;
        Ok(items)
    };
    // A retry keeps the same link. A repeated v1 send may have a new target to check.
    if (v2 || retry) && !accept_copy && record.outcome.as_deref() == Some("arrived") {
        items()?;
        return Ok(Reply::ok(json!({ "id": id, "state": "arrived" })));
    }
    // The sender marks acceptance before the first byte. After a crash any
    // item might have arrived, even if the sender never heard back.
    let sent_before = home.has_word("sent", id);
    let mut doubt = Doubt {
        check: HashSet::new(),
        deferred: sent_before,
        without_exec: HashSet::new(),
    };
    // Without it, files still go as before.
    let outboards = v2.then(|| home.outboards().ok()).flatten();
    let mut digests = Digests {
        home,
        outboards: outboards.as_ref(),
        soon: sent_before || record.ranges,
        // Unreadable, a retry may start again, as if it never went in ranges.
        offered: home
            .said_this(OFFERED, id)
            .ok()
            .flatten()
            .unwrap_or_default(),
    };
    let trace = Trace::open(trying.trace_out.as_deref(), &record.network)?;
    // iroh may still prefer the previous sender's address on the receiver
    // (#386). Try to keep that mapping for this delivery alone.
    let port = if v2 && sent_before {
        home.sent_port(id)
    } else {
        None
    };
    let mut peer = Peer::start_on(&record, port).await?;
    trace.proxy(&peer.node());
    peer.trace = trace;
    peer.seen = seen;
    if let Some(code) = code {
        peer.code = Some((code, home.state()?));
    }
    if record.paired {
        peer.paired = Some(home.state()?);
    }
    let peer = peer;
    let work = async |late: &AtomicBool| {
        let broken: fn(&Tried) -> Option<&Error> = |tried| match tried {
            Tried::Sent(report) if report.items.iter().any(|i| i.end == SendEnd::Skipped) => None,
            Tried::Sent(report) => report.error.as_ref(),
            Tried::Forgotten => None,
        };
        let stops = (&canceller, late);
        tries(home, attempts, &peer, stops, broken, async || {
            if doubt.deferred && !accept_copy {
                doubt
                    .check
                    .extend(record.files.iter().map(|f| f.id.clone()));
                doubt.deferred = false;
            }
            let options = send_options(home, id, &peer, &canceller, trying);
            let result = send_once(
                id,
                &peer,
                items()?,
                &mut doubt,
                options,
                &mut digests,
                || stop_reason(&canceller, late).is_some(),
            )
            .await;
            crate::volunteer::ended(matches!(
                &result,
                Ok(Tried::Sent(report))
                    if trying.max_rate.is_none() && report.error.is_none() && report.arrived()
            ));
            Ok(result)
        })
        .await
    };
    let files = record.files.iter();
    let files = v2.then(|| files.map(|f| (f.path.clone(), f.id.clone())).collect());
    let stops = (&Mutex::new(files), &canceller);
    let result = bounded(home, id, stops, trying.timeout, &peer, work).await;
    peer.close().await;
    // Rechecking the sources or saving the outcome can fail after a file went.
    let without_exec = doubt.without_exec.len();
    result
        .and_then(|(tried, late)| finish_send(home, record, &peer, doubt, tried, late))
        .map_err(|error| warn_exec(error, without_exec))
}

fn finish_send(
    home: &Home,
    mut record: Record,
    peer: &Peer,
    mut doubt: Doubt,
    tried: Option<std::result::Result<Tried, Error>>,
    late: bool,
) -> Result<Reply> {
    let id = record.id.clone();
    // Shutdown can time out after acceptance but before we get a report.
    let reported = matches!(&tried, Some(Ok(Tried::Sent(_))));
    let cancelled = matches!(&tried, Some(Ok(Tried::Sent(r))) if r.cancelled);
    let without_exec = doubt.without_exec.len();
    let mut last = match tried {
        Some(Ok(Tried::Sent(report))) if report.arrived() => {
            doubt = Doubt::default();
            resumed(attempt_reply(report), &peer.kept)
        }
        Some(Ok(Tried::Forgotten)) => {
            let reply = Reply::fail(Exit::Unconfirmed, "unconfirmed", FORGOTTEN);
            let reply = warn_exec(reply, without_exec).recover(&id, Recovery::ConfirmCopy);
            peer.trace.reply("ended", &reply);
            record.outcome = Some("unconfirmed".into());
            home.save(&record)?;
            return Ok(reply.with("id", id));
        }
        _ if late => timed_out(),
        Some(Ok(Tried::Sent(report))) => attempt_reply(report),
        Some(Err(error)) => error.into(),
        None => timed_out(),
    };
    if let Some(number) = peer.number.get() {
        last = last.with("number", number.as_str());
    } else if peer.code.is_some() && last.reason() == Some("unauthorized") {
        last = last.with("message", WRONG_CODE);
    }
    if doubt.check.is_empty() {
        last = warn_exec(last, without_exec);
        let clear_sent = reported && !doubt.deferred;
        return finish(home, &mut record, last, &peer.trace, clear_sent);
    }
    // Whatever went wrong last, these may have arrived before it.
    let names = record.files.iter().filter(|f| doubt.check.contains(&f.id));
    let names: Vec<_> = names.map(|f| f.path.clone()).collect();
    let mut reply = unconfirmed()
        .with("unconfirmed_items", doubt.check.len())
        .cut("unconfirmed", names, SAVED);
    // Keep the cause even when the final attempt itself has an unconfirmed item.
    let problem = last.reason().filter(|r| *r != "unconfirmed");
    if let Some(reason) = problem.or(cancelled.then_some("cancelled")) {
        reply = reply.with("last_problem", reason);
    }
    // The receiver can have said how the others ended (v2 §6.5).
    if let Some(items) = last.get("items") {
        let left = items["not_listed"].as_u64().unwrap_or(0) as usize;
        reply = reply
            .with("items", items.clone())
            .dropped("items.not_arrived", left);
    }
    let reply = warn_exec(reply, without_exec);
    finish(home, &mut record, reply, &peer.trace, false)
}

enum Tried {
    Sent(SendReport),
    /// The receiver knows nothing of items that may have arrived.
    Forgotten,
}

/// A session of either version: both send alike. One at a time, as before.
#[allow(clippy::large_enum_variant)]
enum Sending {
    V1(Session),
    V2(v2::Session),
}

impl Sending {
    async fn check(&mut self, id: &str) -> std::result::Result<Answer, Error> {
        match self {
            Self::V1(session) => session.check(id).await,
            Self::V2(session) => session.check(id).await,
        }
    }

    async fn send(
        self,
        items: Vec<Outgoing>,
        token: Option<&peerdrop::token::Secret>,
        options: SendOptions,
    ) -> std::result::Result<SendReport, Error> {
        match self {
            Self::V1(session) => session.send(items, token, options).await,
            Self::V2(session) => session.send(items, token, options).await,
        }
    }
}

#[derive(Clone, Default)]
struct Doubt {
    /// Items to ask about before the next offer (§3.7).
    check: HashSet<String>,
    /// An earlier send still needs a receipt, even if this offer can go ahead.
    deferred: bool,
    /// The items that any attempt sent without their execute bit.
    without_exec: HashSet<String>,
}

/// What to read of the files before an offer.
struct Digests<'a> {
    home: &'a Home,
    outboards: Option<&'a v2::Outboards>,
    /// Whether to give all files a digest, as far as [`DIGEST_WITHIN`] allows.
    soon: bool,
    /// The large files that went with a digest in an earlier attempt.
    offered: HashSet<String>,
}

impl Digests<'_> {
    fn within(&self) -> Duration {
        // Only debug builds listen: a test has no file that takes 2 s to read.
        #[cfg(debug_assertions)]
        if !self.offered.is_empty()
            && let Some(ms) = std::env::var_os("PEERDROP_TEST_RETRY_DIGEST_MS")
        {
            let ms = ms.to_str().and_then(|ms| ms.parse().ok());
            return Duration::from_millis(ms.expect("a number"));
        }
        DIGEST_WITHIN
    }

    /// Before the first byte: if this process dies, the next one reads them again.
    fn remember(&mut self, id: &str, items: &[Outgoing]) {
        let before = self.offered.len();
        self.offered.extend(v2::Outboards::offered(items));
        if self.offered.len() > before {
            let _ = self.home.say_this(OFFERED, id, &self.offered);
        }
    }
}

/// One attempt.
async fn send_once(
    id: &str,
    peer: &Peer,
    mut items: Vec<Outgoing>,
    doubt: &mut Doubt,
    options: SendOptions,
    digests: &mut Digests<'_>,
    stopped: impl Fn() -> bool,
) -> std::result::Result<Tried, Error> {
    let mut session = match peer.protocol {
        Protocol::V2 => Sending::V2(peer.dial_v2().await?),
        Protocol::V1 => Sending::V1(peer.dial().await?),
    };
    let mut saved = HashSet::new();
    if !doubt.check.is_empty() && !can_offer(session.check(id).await, doubt, &mut saved)? {
        return Ok(Tried::Forgotten);
    }
    let mut far = None;
    // The receiver asks for proof of those it saved, and needs no digest.
    let unfinished = &digests.offered - &saved;
    // Read file contents for digests only after connecting, resolving any
    // doubt and negotiating ranges. The offer must still prove saved files,
    // including ones changed without changing their length or time.
    if let (Some(outboards), Sending::V2(v2)) = (digests.outboards, &session)
        && v2.negotiated().has(v2::capability::BAO_RANGES)
    {
        if digests.soon {
            let until = tokio::time::Instant::now() + digests.within();
            outboards
                .digest_retry_until(&mut items, &saved, until, &stopped)
                .await;
        }
        let lacks = |o: &Outgoing| o.item.blake3.is_none() && unfinished.contains(&o.item.id);
        if peer.code.is_none() {
            far = (!digests.soon || items.iter().any(lacks)).then_some(outboards);
        // A code lets this device in once, so its session has to stay.
        } else if !digests.soon
            && let Some(within) = v2.digests_pay(&items)
        {
            let reading = outboards.digest_large(&mut items, within, &stopped);
            aloud(reading, &peer.trace).await;
        }
    }
    let session = match (session, far) {
        (Sending::V2(v2), Some(outboards)) => {
            let reading = outboards.digest_far(v2, &mut items, &unfinished, &stopped);
            let open = aloud(reading, &peer.trace).await;
            Sending::V2(still_open(open, stopped, async || peer.dial_v2().await).await?)
        }
        (session, _) => session,
    };
    digests.remember(id, &items);
    let report = session
        .send(items, peer.link.token.as_ref(), options)
        .await?;
    doubt.check.extend(unsure(&report));
    let without = report.items.iter().filter(|i| i.exec_not_sent);
    doubt.without_exec.extend(without.map(|i| i.id.clone()));
    Ok(Tried::Sent(report))
}

/// Waits for `reading`, and says once what it waits for if that takes a while:
/// silence looks like a hang to a person, and to a program with a time limit.
async fn aloud<T>(reading: impl Future<Output = T>, trace: &Trace) -> T {
    let mut reading = std::pin::pin!(reading);
    if let Ok(read) = tokio::time::timeout(Duration::from_secs(3), &mut reading).await {
        return read;
    }
    trace.note("reading", []);
    eprintln!("reading the files before the offer; large ones can take minutes");
    reading.await
}

/// `open`, or a new session where the first one closed during a long read. One
/// that was stopped meanwhile does not connect again.
async fn still_open<S>(
    open: Option<S>,
    stopped: impl Fn() -> bool,
    dial: impl AsyncFnOnce() -> std::result::Result<S, Error>,
) -> std::result::Result<S, Error> {
    match open {
        Some(session) => Ok(session),
        None if stopped() => Err(Error::Cancelled),
        None => dial().await,
    }
}

/// Whether it is safe to offer the files again.
fn can_offer(
    answer: std::result::Result<Answer, Error>,
    doubt: &mut Doubt,
    saved: &mut HashSet<String>,
) -> std::result::Result<bool, Error> {
    match answer {
        Ok(Answer::Ended(results)) => {
            for result in results {
                doubt.check.remove(&result.id);
                if result.arrived() {
                    saved.insert(result.id);
                }
            }
        }
        // The offer waits for the earlier attempt, but may time out before it ends.
        Ok(Answer::Active) => {
            doubt.check.clear();
            doubt.deferred = true;
        }
        // Unknown, or an answer of a later version: nothing is settled.
        Ok(_) | Err(Error::Unsupported(_)) => {}
        Err(error) => return Err(error),
    }
    Ok(doubt.check.is_empty())
}

fn send_options(
    home: &Home,
    id: &str,
    peer: &Peer,
    canceller: &Canceller,
    trying: &Trying,
) -> SendOptions {
    let (marked, told) = (home.clone(), id.to_owned());
    let show = progress(trying.progress, peer);
    let network = &peer.network;
    let port = if peer.protocol == Protocol::V2
        && !network.local
        && (network.route == v2::RoutePolicy::Auto
            || (network.route == v2::RoutePolicy::PrivateOnly && !network.relays.is_empty()))
    {
        home::bound_port(&peer.node())
    } else {
        None
    };
    SendOptions {
        delivery_id: Some(id.to_owned()),
        answer_within: trying.answer_timeout,
        max_rate: trying.max_rate,
        cancel: canceller.token(),
        events: Events::new(move |event| {
            if event == Event::Accepted {
                // Before the first byte: if this process dies, the next one asks.
                let _ = marked.mark_sent(&told, port);
            }
            show(event);
        }),
    }
}

/// The items that may have arrived though nobody said so.
fn unsure(report: &SendReport) -> impl Iterator<Item = String> {
    let unsure = report.items.iter();
    let unsure = unsure.filter(|i| i.end == SendEnd::Unconfirmed);
    unsure.map(|i| i.id.clone())
}

async fn run_fetch(home: &Home, mut record: Record, trying: &Trying) -> Result<Reply> {
    let id = record.id.clone();
    let into = record.into.clone().unwrap_or_default();
    let options = FolderOptions {
        replace: record.replace,
        reuse: record.protocol == Protocol::V2 && record.reuse,
        ..FolderOptions::default()
    };
    let folder = Arc::new(Folder::open(&into, options)?);
    let state = home.state()?;
    let canceller = Canceller::default();
    let items: Arc<Items> = Arc::new(Mutex::new(
        (record.protocol == Protocol::V2).then(HashMap::new),
    ));
    // What the offer said, for the record, and where its files went.
    let offered: Arc<Mutex<Option<(String, FolderDelivery)>>> = Arc::default();
    let trace = Trace::open(trying.trace_out.as_deref(), &record.network)?;
    let mut peer = Peer::start(&record).await?;
    trace.proxy(&peer.node());
    peer.trace = trace;
    let peer = peer;
    let mut odd = Odd::default();
    let work = async |late: &AtomicBool| {
        let broken: fn(&ReceiveReport) -> Option<&Error> = |report| match report.arrived() {
            true => None,
            false => report.error.as_ref(),
        };
        let stops = (&canceller, late);
        tries(home, trying.attempts, &peer, stops, broken, async || {
            let options = FetchOptions {
                delivery_id: record.delivery.clone(),
                accept_new_delivery: false,
                // The record above remembers it.
                carry_on: false,
                cancel: canceller.token(),
                events: Events::new(progress(trying.progress, &peer)),
                // The command shows no pictures (v2 §11.5).
                previews: None,
            };
            let (folder, offered_to, from) =
                (folder.clone(), offered.clone(), peer.link.peer.clone());
            let (home, mut now, known) = (home.clone(), record.clone(), items.clone());
            let mut choose = move |id: &str, items: Vec<Item>| {
                let delivery = folder.delivery(&from, id);
                *lock(&offered_to) = Some((id.to_owned(), delivery.clone()));
                // Kept before the first byte, so a crash loses nothing.
                now.delivery = Some(id.to_owned());
                if home.save(&now).is_err() {
                    return Err(DeclineReason::Internal);
                }
                if let Some(known) = &mut *lock(&known) {
                    *known = by_name(&items);
                }
                let to: Box<dyn peerdrop::Destination> = Box::new(delivery);
                Ok((items, to))
            };
            let token = peer.link.token.as_ref();
            let got = async {
                if record.protocol == Protocol::V2 {
                    let session = peer.dial_v2().await?;
                    let choose = |offer: Incoming| -> BoxFuture<v2::Chosen> {
                        Box::pin(async move { choose(&offer.delivery_id, offer.items) })
                    };
                    return session.fetch(&state, token, options, choose).await;
                }
                let choose = async |offer: &Offer, items| choose(offer.delivery(), items);
                peer.dial()
                    .await?
                    .fetch(&state, token, options, choose)
                    .await
            };
            let got = got.await;
            crate::volunteer::ended(
                got.as_ref()
                    .is_ok_and(|report| report.error.is_none() && report.arrived()),
            );
            if let Some((id, delivery)) = &*lock(&offered) {
                record.delivery = Some(id.clone());
                record.add_saved(saved(delivery));
                if let Ok(report) = &got {
                    odd.note(delivery, named(report));
                    odd.bits(report);
                }
            }
            Ok(got)
        })
        .await
    };
    let stops = (&*items, &canceller);
    let (got, late) = bounded(home, &id, stops, trying.timeout, &peer, work).await?;
    peer.close().await;
    let mut reply = match got {
        Some(Ok(report)) if report.arrived() || !late => received_reply(&report),
        Some(Err(error)) if !late => error.into(),
        _ => timed_out(),
    };
    reply = resumed(reply, &peer.kept);
    if let Some((_, delivery)) = &*lock(&offered) {
        record.add_saved(saved(delivery));
        reply = odd.tell(reply, delivery.unmarked());
    }
    // Nobody is asked where to if everything is there already.
    if !record.saved.is_empty() {
        // All that came in any attempt, where the list holds the first ones.
        let count = saved_count(&reply);
        reply = told(reply, record.saved.clone(), count);
    }
    finish(
        home,
        &mut record,
        with_saved_gap(reply).with("into", into.display().to_string()),
        &peer.trace,
        false,
    )
}

/// Says how much of the last attempt was there before it.
fn resumed(reply: Reply, kept: &AtomicU64) -> Reply {
    match kept.load(Ordering::Relaxed) {
        0 => reply,
        bytes => reply.with("resumed_bytes", bytes),
    }
}

fn stop_reason(canceller: &Canceller, late: &AtomicBool) -> Option<Error> {
    if late.load(Ordering::Relaxed) {
        return Some(Error::Timeout);
    }
    canceller.token().is_cancelled().then_some(Error::Cancelled)
}

/// Runs `once` up to `most` times, while what broke may pass. `broken` says
/// what broke in an attempt that did not fail as a whole.
async fn tries<T>(
    home: &Home,
    most: u32,
    peer: &Peer,
    (canceller, late): (&Canceller, &AtomicBool),
    broken: fn(&T) -> Option<&Error>,
    mut once: impl AsyncFnMut() -> Result<std::result::Result<T, Error>>,
) -> Result<std::result::Result<T, Error>> {
    let stopped = || stop_reason(canceller, late);
    let cancel = canceller.token();
    let mut attempt = 1;
    loop {
        *lock(&peer.attempt) = Some(Attempt::default());
        let tried = once().await?;
        let broken = match &tried {
            Ok(done) => broken(done),
            Err(error) => Some(error),
        };
        peer.finish_attempt(home, broken);
        let begun = attempt > 1 || tried.is_ok() || peer.connected.load(Ordering::Relaxed);
        if stopped().is_some() || attempt == most || !broken.is_some_and(|e| passes(e, begun)) {
            return Ok(tried);
        }
        tokio::select! {
            biased;
            () = cancel.halted_all() => return Ok(Err(stopped().unwrap_or(Error::Paused))),
            () = async {
                pause(&mut attempt, broken, &peer.trace).await;
                if stopped().is_none() {
                    peer.follow().await;
                }
            } => {}
        }
        if let Some(reason) = stopped() {
            return Ok(Err(reason));
        }
    }
}

/// Waits before the next attempt, longer each time.
async fn pause(attempt: &mut u32, broken: Option<&Error>, trace: &Trace) {
    let wait = Duration::from_secs(1 << (*attempt).min(5));
    *attempt += 1;
    let why = match broken {
        Some(Error::NoRoute(_)) => "no_route",
        Some(Error::Timeout) => "timeout",
        _ => "connection_lost",
    };
    let facts = [
        ("attempt", u64::from(*attempt).into()),
        ("reason", why.into()),
    ];
    trace.note("broken", facts);
    eprintln!("the connection broke; attempt {attempt} follows");
    tokio::time::sleep(wait).await;
}

/// Runs `work` until it ends or someone stops it. When the time is up, it ends
/// the connections and lets `work` note what it saved: the result says whether
/// that happened. `None`: even that took too long.
async fn bounded<T>(
    home: &Home,
    id: &str,
    (items, canceller): (&Items, &Canceller),
    within: Duration,
    peer: &Peer,
    work: impl AsyncFnOnce(&AtomicBool) -> Result<T>,
) -> Result<(Option<T>, bool)> {
    let late = AtomicBool::new(false);
    let state = home.state()?;
    let paired = state.paired(&peer.link.peer)?;
    let work = work(&late);
    tokio::pin!(work);
    let watch = async {
        tokio::select! {
            () = home.watch_stops(id, items, canceller) => {}
            // Unpairing stops what runs with the peer, also over a link or v1
            // (v2 §11.3).
            () = state.unpaired(paired.as_ref()) => canceller.cancel(),
        }
        // The transfer ends by itself then, and tells the other peer.
        std::future::pending::<()>().await;
    };
    tokio::select! {
        done = &mut work => return done.map(|done| (Some(done), false)),
        () = watch => unreachable!("it waits for ever"),
        () = tokio::time::sleep(within) => {}
    }
    late.store(true, Ordering::Relaxed);
    // Closing the node can turn a dial timeout into a generic connection error.
    peer.finish_attempt(home, Some(&Error::Timeout));
    let node = peer.node();
    let end = async { tokio::join!(node.close(), &mut work).1 };
    match tokio::time::timeout(Duration::from_secs(20), end).await {
        Ok(done) => done.map(|done| (Some(done), true)),
        Err(_) => Ok((None, true)),
    }
}

const REVIEW_SELECTION: &str =
    "the receiver skipped some items. Review the selection before offering them again";

/// Keeps the outcome, and says how to go on.
fn finish(
    home: &Home,
    record: &mut Record,
    reply: Reply,
    trace: &Trace,
    clear_sent: bool,
) -> Result<Reply> {
    let id = &record.id;
    let outcome = match reply.exit {
        Exit::Ok => "arrived",
        _ => reply.reason().unwrap_or("failed"),
    };
    record.outcome = Some(outcome.to_owned());
    record.last_problem = reply
        .get("last_problem")
        .and_then(|problem| problem.as_str())
        .map(str::to_owned);
    record.skipped = reply
        .get("items")
        .and_then(|items| items["counts"]["skipped"].as_u64())
        .unwrap_or(0);
    let reply = match reply.exit {
        Exit::Partial if record.skipped > 0 => reply.with("message", REVIEW_SELECTION),
        Exit::Unconfirmed | Exit::Unreachable
            if record.skipped > 0 || record.ended_by_person().is_some() =>
        {
            reply.recover(id, Recovery::Check)
        }
        Exit::Unconfirmed | Exit::Partial | Exit::Unreachable => {
            reply.recover(id, record.recovery())
        }
        _ => reply,
    };
    let reply = reply.with("id", id.as_str());
    let reply = reply.with("protocol", u8::from(record.protocol));
    trace.reply("ended", &reply);
    home.save(record)?;
    if clear_sent {
        home.take_word("sent", id)?;
    }
    if reply.exit == Exit::Ok {
        home.take_word(OFFERED, id)?;
    }
    Ok(reply)
}

fn timed_out() -> Reply {
    let message = "the time given was up; what arrived is kept";
    Reply::fail(Exit::Unreachable, "timeout", message)
}

/// Whether trying again may help. Devices that had a way between them may soon
/// have one again; others may not.
fn passes(error: &Error, begun: bool) -> bool {
    match error {
        Error::Connection(_) | Error::Timeout => true,
        Error::NoRoute(_) => begun,
        _ => false,
    }
}

pub fn sent_reply(report: SendReport) -> Reply {
    let without_exec = report.exec_not_sent;
    warn_exec(attempt_reply(report), without_exec)
}

fn warn_exec(reply: Reply, count: usize) -> Reply {
    match count {
        0 => reply,
        count => reply.warn("exec_not_sent", json!({ "count": count })),
    }
}

/// Without the warning about execute bits: a send counts those over all its attempts.
fn attempt_reply(report: SendReport) -> Reply {
    if let Some(reason) = report.declined {
        return reply::declined(reason);
    }
    let name = |sent: &peerdrop::Sent| sent.path.clone().unwrap_or_else(|| sent.id.clone());
    let all: Vec<_> = report
        .items
        .iter()
        .map(|sent| {
            let (status, why) = send_end(sent.end);
            (name(sent), status, why)
        })
        .collect();
    let ends = report.items.iter().map(|i| i.end);
    let reply = if report.arrived() {
        Reply::ok(json!({ "state": "arrived" }))
    } else if let Some(reply) = unsure_or_cancelled(report.cancelled, ends) {
        reply
    } else if let Some(error) = report.error {
        error.into()
    } else {
        Reply::incomplete(&all)
    };
    with_path(reply.with_items(&all), report.path.as_ref())
}

fn unconfirmed() -> Reply {
    let message = "the sender cannot confirm that the receiver saved everything";
    Reply::fail(Exit::Unconfirmed, "unconfirmed", message)
}

/// A whole item may already be saved, even after a cancel (v2 §6.7).
fn unsure_or_cancelled(cancelled: bool, mut ends: impl Iterator<Item = SendEnd>) -> Option<Reply> {
    if ends.any(|end| end == SendEnd::Unconfirmed) {
        Some(unconfirmed())
    } else if cancelled {
        let message = "the transfer was cancelled";
        Some(Reply::fail(Exit::Cancelled, "cancelled", message))
    } else {
        None
    }
}

// Same outcome as the v2 fixture a_cancel_nobody_answers.
#[test]
fn an_unconfirmed_item_outranks_a_cancel() {
    let ends = [SendEnd::Saved, SendEnd::Unconfirmed];
    for cancelled in [true, false] {
        let reply = unsure_or_cancelled(cancelled, ends.into_iter()).unwrap();
        assert_eq!(reply.exit, Exit::Unconfirmed);
        assert_eq!(reply.reason(), Some("unconfirmed"));
    }
    let partial = [SendEnd::Saved, SendEnd::Cancelled];
    let reply = unsure_or_cancelled(true, partial.into_iter()).unwrap();
    assert_eq!(reply.exit, Exit::Cancelled);
    assert_eq!(reply.reason(), Some("cancelled"));
    assert!(unsure_or_cancelled(false, partial.into_iter()).is_none());
}

/// Says which way it went at last: straight to an address, or over a relay.
pub fn with_path(reply: Reply, path: Option<&ActivePath>) -> Reply {
    match path {
        // A word of this program beside the address: the trace takes the word.
        Some(path) if crate::volunteer::is_volunteer(path) => reply
            .with("path", json!(path))
            .with("volunteer_relay", true),
        Some(path) => reply.with("path", json!(path)),
        None => reply,
    }
}

pub fn received_reply(report: &ReceiveReport) -> Reply {
    let all: Vec<_> = report
        .items
        .iter()
        .map(|item| {
            let name = item.path.clone().unwrap_or_else(|| item.result.id.clone());
            let (status, why) = result_end(&item.result);
            (name, status, why)
        })
        .collect();
    let reply = if report.arrived() {
        Reply::ok(json!({ "state": "arrived" }))
    } else if report.cancelled {
        Reply::fail(Exit::Cancelled, "cancelled", "the transfer was cancelled")
    } else if let Some(error) = &report.error {
        error.clone().into()
    } else {
        Reply::incomplete(&all)
    };
    let reply = reply.with_items(&all);
    let reply = match reply.get("items") {
        Some(items) if items["not_arrived"].is_array() => {
            reply.untrusted(&["items.not_arrived[].path"])
        }
        _ => reply,
    };
    with_path(reply, report.path.as_ref())
}

fn saved_count(reply: &Reply) -> usize {
    reply
        .get("items")
        .and_then(|items| items["counts"]["saved"].as_u64())
        .unwrap_or(0) as usize
}

/// Counts cover the delivery. The paths may cover only this attempt, even
/// when the list was short enough that nothing was dropped from it.
pub fn with_saved_gap(reply: Reply) -> Reply {
    let shown = reply
        .get("saved")
        .and_then(|paths| paths.as_array())
        .map_or(0, Vec::len);
    match saved_count(&reply).saturating_sub(shown) {
        0 => reply,
        missing => reply.with("saved_unlisted", missing),
    }
}

/// `saved` in a reply, where `count` files are saved.
pub fn told(reply: Reply, saved: Vec<String>, count: usize) -> Reply {
    let left = match saved.len() {
        SAVED => count.saturating_sub(SAVED),
        _ => 0,
    };
    reply
        .with("saved", saved)
        .dropped("saved", left)
        .untrusted(&["saved"])
}

/// The path that each item was offered with, and its id.
pub fn named(report: &ReceiveReport) -> impl Iterator<Item = (Option<&String>, &String)> {
    let items = report.items.iter();
    items.map(|item| (item.path.as_ref(), &item.result.id))
}

/// What a person would not expect of the files that were saved.
#[derive(Default)]
pub struct Odd {
    renamed: Vec<serde_json::Value>,
    replaced: Vec<String>,
    executables: usize,
    exec_dropped: usize,
}

impl Odd {
    /// Counts the execute bits of one attempt.
    pub fn bits(&mut self, report: &ReceiveReport) {
        self.executables += report.executables;
        self.exec_dropped += report.exec_dropped;
    }

    /// Takes in what one attempt saved.
    /// `items` are the path that each was offered with, and its id.
    pub fn note<'a>(
        &mut self,
        delivery: &FolderDelivery,
        items: impl Iterator<Item = (Option<&'a String>, &'a String)>,
    ) {
        let saved = delivery.saved();
        for (asked, id) in items {
            let (Some(asked), Some(at)) = (asked, saved.get(id)) else {
                continue;
            };
            if !at.ends_with(asked) {
                let line = json!({ "asked": asked, "saved": plain(at) });
                self.renamed.push(line);
            }
        }
        let replaced = delivery.replaced();
        self.replaced.extend(replaced.iter().map(|at| plain(at)));
    }

    pub fn tell(self, mut reply: Reply, unmarked: bool) -> Reply {
        let mut warn = |reason: &str, mut files: Vec<serde_json::Value>| {
            let count = files.len();
            files.truncate(SAVED);
            let more = json!({ "count": count, "files": files });
            reply = std::mem::replace(&mut reply, Reply::ok(json!({})))
                .warn(reason, more)
                .untrusted(&["warnings[].files"]);
        };
        if !self.renamed.is_empty() {
            warn("renamed", self.renamed);
        }
        if !self.replaced.is_empty() {
            let files = self.replaced.into_iter().map(Into::into);
            warn("replaced", files.collect());
        }
        if unmarked {
            reply = reply.with("unmarked", true).warn("unmarked", json!({}));
        }
        if self.executables > 0 {
            reply = reply.with("executables", self.executables);
        }
        if self.exec_dropped > 0 {
            reply = reply.warn("exec_dropped", json!({ "count": self.exec_dropped }));
        }
        reply
    }
}

/// How many paths of saved files are told.
pub const SAVED: usize = 50;

/// Where the files are now: a taken name gets a number, so it can differ.
pub fn saved(delivery: &FolderDelivery) -> Vec<String> {
    let saved = delivery.saved();
    let mut paths: Vec<_> = saved.values().map(|p| plain(p)).collect();
    paths.sort();
    paths.truncate(SAVED);
    paths
}

/// A path as people and shells write it, without the `\\\\?\\` that Windows puts
/// before a resolved one.
fn plain(path: &std::path::Path) -> String {
    let path = path.display().to_string();
    match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => rest.to_owned(),
        _ => path,
    }
}

pub fn result_end(result: &ItemResult) -> (&'static str, Option<String>) {
    let status = match result.status {
        Status::Saved => "saved",
        Status::Received => "received",
        Status::Skipped => "skipped",
        Status::Cancelled => "cancelled",
        Status::Paused => "paused",
        _ => "failed",
    };
    (status, result.reason.map(wire_name))
}

/// How each item of a record ended, and whether the receiver left one out. It
/// names items by id; this side knows their paths.
fn outcomes(record: &Record, results: &[ItemResult]) -> (Vec<reply::Ended>, bool) {
    let results: HashMap<_, _> = results.iter().map(|r| (&r.id, r)).collect();
    let line = |file: &Stamp| match results.get(&file.id) {
        Some(result) => {
            let (status, why) = result_end(result);
            (file.path.clone(), status, why)
        }
        None => (file.path.clone(), "unknown", None),
    };
    let unknown = record.files.iter().any(|f| !results.contains_key(&f.id));
    (record.files.iter().map(line).collect(), unknown)
}

/// What to read of files beside their content and time.
pub fn keep(exec: bool) -> Keep {
    Keep {
        exec,
        ..Keep::default()
    }
}

/// What a record sends, and what was left out of it.
fn collect(record: &Record) -> Result<(Vec<Outgoing>, Vec<LeftOut>)> {
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    if !record.paths.is_empty() {
        for path in &record.paths {
            if let Err(error) = std::fs::symlink_metadata(path) {
                return Err(reply::unreadable(path, &error).with("reason", "nothing_to_send"));
            }
        }
        let found = match record.protocol {
            Protocol::V2 => v2::from_paths_keeping(&record.paths, keep(record.exec)),
            Protocol::V1 => from_paths(&record.paths),
        };
        let found = found.map_err(nothing)?;
        (items, skipped) = (found.items, found.skipped);
    }
    if let Some(text) = &record.text {
        items.push(match record.protocol {
            Protocol::V2 => v2::from_text(text),
            Protocol::V1 => from_text(text)?,
        });
    }
    Ok((items, skipped))
}

#[allow(clippy::needless_pass_by_value)]
pub fn nothing(error: std::io::Error) -> Reply {
    Reply::fail(Exit::Usage, "nothing_to_send", error.to_string())
}

/// `wanted` has the id of `earlier`, which is another transfer. `once`: one of
/// them came from stdin or went by a code, so it cannot be repeated.
fn in_use(wanted: &Record, earlier: &Record, once: bool) -> Reply {
    let peer = |r: &Record| parse_link(&r.link, r.protocol).map(|l| l.peer).ok();
    let id = &wanted.id;
    let other = [
        ("kind", wanted.kind != earlier.kind),
        ("paths", wanted.paths != earlier.paths),
        ("text", wanted.text != earlier.text),
        ("into", wanted.into != earlier.into),
        ("peer", peer(wanted) != peer(earlier)),
        ("protocol", wanted.protocol != earlier.protocol),
        (
            "route",
            !wanted.network.accepts_saved_route(&earlier.network),
        ),
        ("works_once", once),
    ];
    let differs: Vec<_> = other
        .iter()
        .filter(|(_, is)| *is)
        .map(|(what, _)| *what)
        .collect();
    let message = format!("{id} belongs to a transfer with other content, peer, folder or route");
    Reply::fail(Exit::Conflict, "id_in_use", message)
        .with("id", id.as_str())
        .with("differs", differs)
        .next(Recovery::Check.suggestion(id))
        .next("peerdrop list")
}

fn stamps(items: &[Outgoing]) -> Vec<Stamp> {
    let stamp = |o: &Outgoing| Stamp {
        id: o.item.id.clone(),
        path: o.item.path.clone().unwrap_or_else(|| o.item.id.clone()),
        size: o.item.size,
        modified_ms: o.item.modified_ms,
    };
    items.iter().map(stamp).collect()
}

fn check_sources(record: &Record, items: &[Outgoing]) -> Result<()> {
    let same = |(before, outgoing): (&Stamp, &Outgoing)| {
        let item = &outgoing.item;
        before.id == item.id
            && before.path == item.path.as_ref().unwrap_or(&item.id).as_str()
            && before.size == item.size
            && before.modified_ms == item.modified_ms
    };
    if items.len() == record.files.len() && record.files.iter().zip(items).all(same) {
        return Ok(());
    }
    let before: HashMap<_, _> = record.files.iter().map(|f| (&f.path, f)).collect();
    let now = stamps(items);
    let mut changed: Vec<_> = (now.iter())
        .filter(|f| {
            let same = |b: &&Stamp| (b.size, b.modified_ms) == (f.size, f.modified_ms);
            before.get(&f.path).filter(|b| same(b)).is_none()
        })
        .map(|f| f.path.clone())
        .collect();
    let now: HashSet<_> = now.iter().map(|f| &f.path).collect();
    let gone = record.files.iter().filter(|f| !now.contains(&f.path));
    changed.extend(gone.map(|f| f.path.clone()));
    let message = "a file changed, came or went since the first attempt; send it as a new transfer";
    Err(Reply::fail(Exit::Conflict, "source_changed", message)
        .with("id", record.id.as_str())
        .cut("changed", changed, SAVED)
        .next(Recovery::Check.suggestion(&record.id))
        .next_with(
            "peerdrop send PATHS --to LINK_FILE",
            &["PATHS", "LINK_FILE"],
        ))
}

fn absolute(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let absolute = paths.iter().map(std::path::absolute);
    Ok(absolute.collect::<std::io::Result<_>>()?)
}

/// Progress on stderr, at most once in two seconds. Adds to `kept` what an
/// earlier attempt had brought over.
fn progress(wanted: bool, peer: &Peer) -> impl Fn(Event) + Send + Sync + use<> {
    let attempt = peer.attempt.clone();
    let (kept, trace) = (peer.kept.clone(), peer.trace.clone());
    let last = Mutex::new(None::<Instant>);
    move |event| {
        crate::volunteer::saw(&event);
        trace.event(&event);
        match event {
            Event::Path(ref path) => {
                if let Some(current) = lock(&attempt).as_mut() {
                    current.path(path);
                }
            }
            Event::Accepted => kept.store(0, Ordering::Relaxed),
            Event::Resumed(bytes) => drop(kept.fetch_add(bytes, Ordering::Relaxed)),
            _ => {}
        }
        if wanted {
            show(&event, &last);
        }
    }
}

pub fn show(event: &Event, last: &Mutex<Option<Instant>>) {
    match event {
        Event::Path(ActivePath::Direct(addr)) => eprintln!("connected directly to {addr}"),
        Event::Path(ActivePath::Relay(url)) => eprintln!("connected over the relay {url}"),
        Event::Offered => eprintln!("offered; waiting for the answer"),
        Event::Accepted => eprintln!("accepted"),
        Event::AllSent => eprintln!("all bytes sent; waiting for the confirmation"),
        Event::Resumed(bytes) => eprintln!("{bytes} bytes are there already"),
        Event::Progress { done, total } => {
            let mut last = lock(last);
            if last.is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
                *last = Some(Instant::now());
                let total = total.map_or("?".into(), |t: u64| t.to_string());
                eprintln!("{done} of {total} bytes");
            }
        }
        _ => {}
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Record {
    /// A new transfer, with `key` and nothing in it yet.
    fn new(
        kind: Kind,
        id: Option<String>,
        link: &Link,
        network: Network,
        protocol: Protocol,
        key: String,
    ) -> Self {
        Self {
            id: id.unwrap_or_else(new_id),
            kind,
            link: write_link(link, protocol),
            needs: network.requirements(),
            network,
            protocol,
            key,
            paired: false,
            created_ms: now_ms(),
            once: false,
            files: Vec::new(),
            paths: Vec::new(),
            text: None,
            into: None,
            replace: false,
            reuse: false,
            exec: false,
            ranges: false,
            saved: Vec::new(),
            delivery: None,
            outcome: None,
            last_problem: None,
            skipped: 0,
            extra: serde_json::Map::new(),
        }
    }

    fn repeatable(&self) -> bool {
        !self.once
    }

    fn ended_by_person(&self) -> Option<&str> {
        let problem = match self.outcome.as_deref() {
            Some("unconfirmed") => self.last_problem.as_deref(),
            other => other,
        };
        problem.filter(|p| matches!(*p, "user_declined" | "no_answer" | "cancelled"))
    }

    fn labels(&mut self, omit: bool) -> Result<()> {
        if self.exec && self.protocol != Protocol::V2 {
            let message = "--experimental-exec needs PeerDrop 2";
            return Err(Reply::fail(Exit::Usage, "usage", message));
        }
        if omit && self.protocol != Protocol::V2 {
            return Err(Reply::fail(
                Exit::Usage,
                "usage",
                "--no-labels needs PeerDrop 2",
            ));
        }
        self.network.no_labels |= omit;
        Ok(())
    }

    /// How to go on with it, if that can help.
    fn way_on(&self) -> Option<Recovery> {
        match self.outcome.as_deref() {
            // Its process runs still, or died before it could say.
            None | Some("unconfirmed") => Some(Recovery::Check),
            Some(
                "connection_lost" | "timeout" | "no_route" | "items_failed" | "paused"
                | "previewed",
            ) => Some(self.recovery()),
            Some(_) => None,
        }
    }

    fn recovery(&self) -> Recovery {
        if self.repeatable() {
            Recovery::Retry
        } else {
            Recovery::Check
        }
    }
}

#[test]
fn a_fetch_preview_counts_executables_beyond_the_first_page() {
    let into = tempfile::tempdir().unwrap();
    let mut items = vec![Item::default(); SAVED + 1];
    items[0].exec = true;
    items[SAVED].exec = true;
    let reply = fetch_listing(Reply::ok(json!({})), &items, into.path(), false);
    let entries = reply.get("entries").unwrap().as_array().unwrap();
    assert_eq!(entries.len(), SAVED);
    assert_eq!(entries[0]["executable"], true);
    assert!(entries[1].get("executable").is_none());
    assert_eq!(reply.get("executables"), Some(&json!(2)));
}

#[cfg(test)]
fn local_record(protocol: Protocol) -> Record {
    let mut link = Link::new(crate::peer_id(&[1; 32]), Mode::Push);
    link.addrs.push("127.0.0.1:1".parse().unwrap());
    let network = Network {
        local: true,
        ..Network::default()
    };
    Record::new(Kind::Send, None, &link, network, protocol, home::new_key())
}

#[cfg(test)]
async fn local_sender() -> (Record, Peer) {
    let record = local_record(Protocol::V2);
    let peer = Peer::start(&record).await.unwrap();
    (record, peer)
}

#[tokio::test]
async fn a_retry_leaves_a_busy_port_to_its_owner() {
    use clap::Parser;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let (record, mut first) = local_sender().await;
    let port = home::bound_port(&first.node()).unwrap();
    let cli = crate::Cli::parse_from(["peerdrop", "retry", &record.id]);
    let crate::Command::Retry { trying, .. } = cli.command else {
        unreachable!()
    };
    let accepted = |peer: &Peer| {
        send_options(&home, &record.id, peer, &Canceller::default(), &trying)
            .events
            .emit(Event::Accepted);
    };
    first.network.local = false;
    first.network.route = v2::RoutePolicy::PrivateOnly;
    accepted(&first);
    assert!(home.has_word("sent", &record.id));
    assert_eq!(home.sent_port(&record.id), None);
    first.network.relays.push("https://relay.example".into());
    accepted(&first);
    assert_eq!(home.sent_port(&record.id), Some(port));
    let retry = Peer::start_on(&record, home.sent_port(&record.id))
        .await
        .unwrap();
    assert_ne!(home::bound_port(&retry.node()).unwrap(), port);
    assert_eq!(home::bound_port(&first.node()), Some(port));
    retry.close().await;
    first.close().await;

    // A previous version's empty marker still requires a delivery check.
    home.say("sent", &record.id).unwrap();
    assert!(home.has_word("sent", &record.id));
    assert_eq!(home.sent_port(&record.id), None);
}

#[test]
fn a_clock_set_back_does_not_hide_the_newest_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    for (id, ahead) in [("early", 3_600_000), ("new", 0)] {
        let mut record = local_record(Protocol::V2);
        record.id = id.to_owned();
        record.created_ms = now_ms() + ahead;
        home.save(&record).unwrap();
    }
    let reply = list(&home, 1).unwrap();
    assert_eq!(reply.get("transfers").unwrap()[0]["id"], "new");
}

#[test]
fn list_counts_paths_left_out_of_the_shown_transfers() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    for count in [5, 6, 7] {
        let mut record = local_record(Protocol::V2);
        record.created_ms = count;
        record.paths = (0..count).map(|i| PathBuf::from(i.to_string())).collect();
        home.save(&record).unwrap();
    }
    let reply = list(&home, 3).unwrap();
    assert_eq!(
        reply.get("transfers").unwrap()[0]["paths"],
        json!(["0", "1", "2", "3", "4"])
    );
    assert_eq!(reply.get("truncated"), Some(&json!(true)));
    assert_eq!(reply.get("dropped"), Some(&json!({"transfers[].paths": 3})));
    let reply = list(&home, 1).unwrap();
    assert_eq!(
        reply.get("dropped"),
        Some(&json!({"transfers": 2, "transfers[].paths": 2}))
    );
}

#[test]
fn a_failed_outcome_write_preserves_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let mut record = local_record(Protocol::V2);
    home.say("sent", &record.id).unwrap();
    std::fs::remove_dir(dir.path().join("transfers")).unwrap();
    let arrived = Reply::ok(json!({ "state": "arrived" }));
    assert!(finish(&home, &mut record, arrived, &Trace::default(), true).is_err());
    assert!(home.has_word("sent", &record.id));
}

/// A read without the session can end because the person stopped it (#291).
#[tokio::test]
async fn a_send_stopped_during_a_long_read_does_not_connect_again() {
    let stopped = still_open(None::<()>, || true, async || panic!("it connected"));
    assert!(matches!(stopped.await, Err(Error::Cancelled)));
    let goes_on = still_open(None, || false, async || Ok("new"));
    assert_eq!(goes_on.await.unwrap(), "new");
    let same = still_open(Some("same"), || true, async || panic!("it connected"));
    assert_eq!(same.await.unwrap(), "same");
}

#[tokio::test]
async fn a_confirmed_v1_retry_needs_no_connection() {
    use clap::Parser;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let mut record = local_record(Protocol::V1);
    record.text = Some("delivered".into());
    record.files = stamps(&collect(&record).unwrap().0);
    home.say("sent", &record.id).unwrap();
    let arrived = Reply::ok(json!({ "state": "arrived" }));
    finish(&home, &mut record, arrived, &Trace::default(), true).unwrap();
    assert!(!home.has_word("sent", &record.id));
    // An existing trace path would fail before opening a socket.
    let cli = crate::Cli::parse_from(["peerdrop", "retry", &record.id, "--trace-out", "."]);
    let reply = crate::dispatch(&home, cli.command).await.unwrap();
    assert_eq!(reply.get("state"), Some(&json!("arrived")));
}

#[tokio::test(start_paused = true)]
async fn a_deadline_without_a_report_preserves_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let (record, peer) = local_sender().await;
    let id = record.id.clone();
    let work = async |_: &AtomicBool| {
        home.say("sent", &id)?;
        std::future::pending().await
    };
    let stops = (&Mutex::new(None), &Canceller::default());
    let (tried, late) = bounded(&home, &id, stops, Duration::from_secs(1), &peer, work)
        .await
        .unwrap();
    assert!(late && tried.is_none());
    // Neither a dropped future nor a timeout returned during shutdown is a report.
    for outcome in [tried, Some(Err(Error::Timeout))] {
        let reply = finish_send(
            &home,
            record.clone(),
            &peer,
            Doubt::default(),
            outcome,
            late,
        )
        .unwrap();
        assert_eq!(reply.reason(), Some("timeout"));
        assert!(
            home.has_word("sent", &id),
            "a timeout cannot rule out a saved copy"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn stopping_during_backoff_ends_the_wait_without_another_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let (_, peer) = local_sender().await;
    let late = AtomicBool::new(false);
    for pause in [false, true] {
        let canceller = Canceller::default();
        let mut attempts = 0;
        let work = tries(
            &home,
            2,
            &peer,
            (&canceller, &late),
            |_: &()| None,
            async || {
                attempts += 1;
                Ok(Err(Error::Timeout))
            },
        );
        let start = tokio::time::Instant::now();
        let (result, ()) = tokio::join!(work, async {
            canceller.pause_items(["one".into()], v2::PauseReason::UserPaused);
            tokio::time::sleep(Duration::from_secs(1)).await;
            if pause {
                canceller.pause(v2::PauseReason::UserPaused);
            } else {
                canceller.cancel();
            }
        });
        assert_eq!(attempts, 1);
        assert_eq!(start.elapsed().as_secs(), 1);
        assert!(matches!(
            (pause, result.unwrap()),
            (true, Err(Error::Paused)) | (false, Err(Error::Cancelled))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_deadline_during_backoff_does_not_count_another_attempt() {
    use crate::trace::{Fact, connections};

    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let (record, peer) = local_sender().await;
    let canceller = Canceller::default();
    let work = async |late: &AtomicBool| {
        tries(
            &home,
            3,
            &peer,
            (&canceller, late),
            |_: &()| None,
            async || Ok(Err(Error::Timeout)),
        )
        .await
    };
    // Simulate an immediate dial failure. The deadline falls in the two-second wait.
    let stops = (&Mutex::new(None), &canceller);
    let (_, late) = bounded(
        &home,
        &record.id,
        stops,
        Duration::from_secs(1),
        &peer,
        &work,
    )
    .await
    .unwrap();
    assert!(late);
    assert_eq!(connections(dir.path()).unwrap()["timeout"], Fact::Number(1));

    let on_time = AtomicBool::new(false);
    let (result, ()) = tokio::join!(work(&on_time), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        canceller.cancel();
    });
    assert!(matches!(result.unwrap(), Err(Error::Cancelled)));
    assert_eq!(connections(dir.path()).unwrap()["timeout"], Fact::Number(2));
}

#[tokio::test(start_paused = true)]
async fn stopping_a_transfer_that_just_ended_does_not_deny_it_existed() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let record = local_record(Protocol::V2);
    home.save(&record).unwrap();
    for pause in [false, true] {
        let claim = home.claim(&record.id).unwrap();
        let ends = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            drop(claim);
            // A second command sees the exit before the first one wakes up.
            cancel(&home, &record.id).await.unwrap();
        };
        let asked = async {
            let reply = if pause {
                stop(&home, &record.id, Some(v2::PauseReason::UserPaused), vec![]).await
            } else {
                cancel(&home, &record.id).await
            };
            reply.unwrap()
        };
        let ((), reply) = tokio::join!(ends, tokio::time::timeout(Duration::from_secs(5), asked));
        let reply = reply.unwrap();
        let done = if pause { "paused" } else { "cancelled" };
        assert_eq!(reply.get(done), Some(&json!(false)));
        assert_eq!(reply.get("warnings").unwrap()[0]["reason"], "not_running");
    }
}

#[tokio::test(start_paused = true)]
async fn overlapping_cancels_cannot_acknowledge_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let record = local_record(Protocol::V2);
    home.save(&record).unwrap();
    let id = &record.id;
    let claim = home.claim(id).unwrap();
    let (first, second, ()) = tokio::join!(biased;
        cancel(&home, id),
        cancel(&home, id),
        async {
            drop(claim);
            // A retry must not clear the unread request either.
            assert_eq!(home.claim(id).unwrap_err().reason(), Some("busy"));
        },
    );
    assert_eq!(first.unwrap().get("cancelled"), Some(&json!(false)));
    assert_eq!(second.unwrap().get("cancelled"), Some(&json!(false)));
    home.claim(id).unwrap();
}

#[tokio::test(start_paused = true)]
async fn checking_an_ended_fetch_leaves_its_pause_reply_alone() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let mut record = local_record(Protocol::V2);
    record.kind = Kind::Fetch;
    home.save(&record).unwrap();
    let id = &record.id;
    let claim = home.claim(id).unwrap();
    let pause = || stop(&home, id, Some(v2::PauseReason::UserPaused), vec![]);
    let (reply, ()) = tokio::join!(pause(), async {
        tokio::time::sleep(home::POLL / 2).await;
        let items = Mutex::new(Some(HashMap::new()));
        home.hear_stop(id, &items, &Canceller::default());
        drop(claim);
        check(&home, id, None).await.unwrap();
        assert_eq!(pause().await.unwrap().get("paused"), Some(&json!(false)));
    });
    assert_eq!(reply.unwrap().get("paused"), Some(&json!(true)));
}

#[tokio::test(start_paused = true)]
async fn stopping_an_unresponsive_transfer_suggests_checking_it() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().to_owned())).unwrap();
    let mut record = local_record(Protocol::V2);
    record.id = "job".into();
    home.save(&record).unwrap();
    let _claim = home.claim("job").unwrap();
    for word in ["cancel", "stop"] {
        let reply = if word == "cancel" {
            cancel(&home, "job").await
        } else {
            stop(&home, "job", Some(v2::PauseReason::UserPaused), vec![]).await
        }
        .unwrap_err();
        assert_eq!(reply.reason(), Some("busy"));
        assert_eq!(reply.get("next").unwrap()[0], "peerdrop check job");
        assert!(!home.has_word(word, "job"));
    }
}

/// Takes every offer into a folder.
#[cfg(test)]
struct Inbox(Arc<State>, Folder);

#[cfg(test)]
impl peerdrop::Host for Inbox {
    fn state(&self) -> &Arc<State> {
        &self.0
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(
        &self,
        offer: Incoming,
    ) -> BoxFuture<std::result::Result<peerdrop::Accepted, DeclineReason>> {
        let to = Box::new(self.1.delivery(&offer.peer, &offer.delivery_id));
        let cancel = Canceller::default().token();
        Box::pin(async move { Ok(peerdrop::Accepted::new(to, cancel)) })
    }

    fn received(&self, _: ReceiveReport) {}
}

/// Each file that went without its execute bit counts once, whatever the last attempt says.
#[tokio::test(flavor = "multi_thread")]
async fn files_sent_without_their_bit_count_over_all_attempts() {
    use clap::Parser;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().join("home"))).unwrap();
    let inbox = Folder::open(dir.path().join("in"), FolderOptions::default()).unwrap();
    let state = Arc::new(State::new(peerdrop::state::Memory::default()));
    let node = Node::start(peerdrop::NodeOptions::default()).await.unwrap();
    let host = Arc::new(Inbox(state, inbox));
    let serving = tokio::spawn({
        let node = node.clone();
        async move { node.serve(host).await }
    });
    let sockets = node.endpoint().bound_sockets();
    let port = sockets.iter().find(|a| a.is_ipv4()).unwrap().port();
    let mut link = node.link(Mode::Push, None).await;
    link.addrs = vec![([127, 0, 0, 1], port).into()];

    let network = Network {
        local: true,
        ..Network::default()
    };
    let key = home::new_key();
    let mut record = Record::new(Kind::Send, None, &link, network, Protocol::V2, key);
    for (name, size) in [("a.sh", 20_000), ("b.sh", 3_000_000)] {
        std::fs::write(dir.path().join(name), vec![7; size]).unwrap();
        record.paths.push(dir.path().join(name));
    }
    // As on a system with execute bits. The receiver takes none.
    let items = || {
        let mut items = collect(&record).unwrap().0;
        items.iter_mut().for_each(|o| o.item.exec = true);
        items
    };
    let trying = |more: &[&str]| {
        let args = [&["peerdrop", "retry", &record.id][..], more].concat();
        match crate::Cli::parse_from(args).command {
            crate::Command::Retry {
                mut trying,
                max_rate,
                ..
            } => {
                trying.max_rate = max_rate;
                trying
            }
            _ => unreachable!(),
        }
    };
    let mut doubt = Doubt::default();
    // As for `peerdrop retry`. A saved file over 16 KiB then goes with a digest and needs no proof, so only the first attempt
    // tells of it.
    let outboards = home.outboards().unwrap();
    let mut digests = Digests {
        home: &home,
        outboards: Some(&outboards),
        soon: true,
        offered: HashSet::new(),
    };
    let canceller = Canceller::default();

    let first = Peer::start(&record).await.unwrap();
    let slowly = trying(&["--max-rate", "500K"]);
    let options = send_options(&home, &record.id, &first, &canceller, &slowly);
    let cut = async {
        let started = |name: &str| std::fs::read_dir(dir.path().join("in").join(name));
        let partial = || started(".peerdrop-partial").is_ok_and(|all| all.count() > 0);
        while !dir.path().join("in/a.sh").exists() || !partial() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        first.node().close().await;
    };
    let sending = send_once(
        &record.id,
        &first,
        items(),
        &mut doubt,
        options,
        &mut digests,
        || false,
    );
    let (lost, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(sending, cut)
    })
    .await
    .expect("the first file should arrive while the second is still in progress");
    let lost = lost.unwrap();
    assert!(matches!(&lost, Tried::Sent(report) if !report.arrived()));
    let mut saved = record.clone();
    saved.files = stamps(&items());
    let known = Doubt::clone(&doubt);
    let reply = finish_send(&home, saved.clone(), &first, known, Some(Ok(lost)), false).unwrap();
    assert_eq!(reply.reason(), Some("unconfirmed"));
    assert_eq!(reply.get("warnings").unwrap()[0]["count"], 1);

    let second = Peer::start(&record).await.unwrap();
    let options = send_options(&home, &record.id, &second, &canceller, &trying(&[]));
    let sent = send_once(
        &record.id,
        &second,
        items(),
        &mut doubt,
        options,
        &mut digests,
        || false,
    );
    let sent = sent.await.unwrap();
    second.close().await;
    let reply = finish_send(&home, saved, &second, doubt, Some(Ok(sent)), false).unwrap();
    assert_eq!(reply.get("state"), Some(&json!("arrived")));
    let warnings = reply.get("warnings").unwrap().as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["reason"], "exec_not_sent");
    assert_eq!(warnings[0]["count"], 2);

    // A local error can replace the reply even after both files arrived.
    let failed = Home::open(Some(dir.path().join("failed"))).unwrap();
    std::fs::remove_dir(dir.path().join("failed/transfers")).unwrap();
    let mut fresh = record.clone();
    fresh.id = new_id();
    let files = items();
    fresh.files = stamps(&files);
    let args = trying(&[]);
    let send = run_send(&failed, fresh, Some(files), None, false, &args, vec![]);
    let error = send.await.unwrap_err();
    assert_eq!(error.reason(), Some("io"));
    assert_eq!(error.get("warnings"), reply.get("warnings"));
    node.close().await;
    serving.abort();
}
