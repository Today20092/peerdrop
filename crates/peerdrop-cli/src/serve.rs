//! `serve`: answers other peers, and prints one line for each thing that
//! happens.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::nearby::Nearby;
use peerdrop::state::State;
use peerdrop::token::{Grant, Policy, Token, new_id};
use peerdrop::v2;
use peerdrop::v2::capability::{X_EXEC_MODE, X_SHORT_CODE};
use peerdrop::v2::grants::{GrantedOffer, WhyAsked};
use peerdrop::wire::{DeclineReason, Item, Profile};
use peerdrop::{
    Accepted, Budget, Cancel, Canceller, Events, Folder, FolderDelivery, FolderOptions, Host,
    Incoming, Node, Outgoing, Paths, ReceiveReport, SendReport, Sharing, from_paths, from_text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::grant;
use crate::home::{Home, Items, POLL, Pending, Serving, now_ms};
use crate::links::{RELAY_LEFT_OUT, write_link};
use crate::network::{self, Network};
use crate::reply::{APPROVAL, Exit, Reply, Result, wire_name};
use crate::trace::Trace;
use crate::transfer::{
    Odd, Protocol, keep, lock, named, profile, received_reply, saved, sent_reply, told,
    with_saved_gap,
};

/// The time a person has to answer: less than the library gives them, so that
/// this program hears how a question ended.
const ANSWER: Duration = Duration::from_secs(570);
/// A persistent sender may keep the connection open after a refusal.
const DECLINE_GRACE: Duration = Duration::from_secs(2);
/// How long a spoken code works.
pub const CODE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, clap::Subcommand)]
enum ServiceCommand {
    /// Start the receiver now and at login for the current user
    ///
    /// Example: peerdrop serve install
    Install,
    /// Tell whether a receiver is running in this home
    ///
    /// Example: peerdrop serve status
    Status,
    /// Stop the background receiver and remove it from login
    ///
    /// Example: peerdrop serve uninstall
    Uninstall,
}

#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ServeArgs {
    #[command(subcommand)]
    service: Option<ServiceCommand>,
    // A service has no consumer for names or link events.
    #[arg(long, hide = true, conflicts_with = "inbox")]
    pub no_events: bool,
    #[command(flatten)]
    pub compression: network::Compression,
    #[command(flatten)]
    pub reuse: network::Reuse,
    #[command(flatten)]
    pub ranges: network::Ranges,
    #[command(flatten)]
    pub exec: network::Exec,
    /// Also take offers from peers on this network that hold no token, into
    /// this folder. Each one waits for `approve`. This shows the machine to
    /// everyone on the network; without it only token holders are answered
    #[arg(long, value_name = "FOLDER")]
    pub inbox: Option<PathBuf>,
    /// The name other people on the network see. Needs --inbox
    #[arg(long, default_value = "peerdrop", requires = "inbox")]
    pub name: String,
    /// Stop after one transfer, with its exit code
    #[arg(long)]
    pub once: bool,
    /// Stop after this long, for example 10m. Without it, serve runs until it
    /// is stopped
    #[arg(long, value_parser = crate::duration, value_name = "TIME")]
    pub timeout: Option<Duration>,
    /// The most bytes one transfer may bring
    #[arg(long, value_name = "BYTES")]
    pub max_bytes: Option<u64>,
    /// An experiment whose cryptography nobody outside the project has
    /// reviewed: print a code for one sender, good for ten minutes and three
    /// tries. Say it to them. While this is on, --inbox takes offers from that
    /// sender alone, and each one still waits for `approve`
    #[arg(long, requires = "inbox", conflicts_with = "experimental_exec")]
    pub experimental_code: bool,
    /// An experiment that nobody has reviewed: take files without a question from
    /// the devices in `grant list`, each into its own folder and within its
    /// limits. Everything else is asked about as always
    #[arg(long)]
    pub experimental_grants: bool,
    #[command(flatten)]
    pub network: Network,
    /// The UDP port. By default the one used last time, so links keep working
    #[arg(long)]
    pub port: Option<u16>,
    /// Write what happens to this new file, in facts that are safe to pass on:
    /// see `doctor`
    #[arg(long, value_name = "FILE")]
    pub trace_out: Option<PathBuf>,
}

pub async fn serve(home: &Home, mut args: ServeArgs) -> Result<Reply> {
    if let Some(command) = args.service.take() {
        let service = crate::service::Service::Serve;
        return match command {
            ServiceCommand::Install => {
                if home.serving()?.is_some() {
                    return Err(already_serving(home).next("peerdrop serve status"));
                }
                service.install(
                    &std::env::current_exe()?,
                    &std::path::absolute(home.folder())?,
                )
            }
            ServiceCommand::Status => {
                Ok(Reply::ok(json!({ "serving": home.serving()?.is_some() })))
            }
            ServiceCommand::Uninstall => service.uninstall(),
        };
    }
    if args.experimental_grants && args.max_bytes.is_some() {
        let message = "--max-bytes does not limit what a grant takes, so it cannot go with \
                       --experimental-grants. Limit a device with `grant add --daily-bytes`";
        return Err(Reply::fail(Exit::Usage, "usage", message));
    }
    let exec = args.exec.on()?;
    args.network.compress = args.compression.experimental_compress;
    let Some(_claim) = home.claim_serving().await? else {
        return Err(already_serving(home));
    };
    home.forget_pending()?;
    let trace = Trace::open(args.trace_out.as_deref(), &args.network)?;
    let mut node = home.start_as_me(&args.network, args.port).await?;
    trace.proxy(&node);
    let relay_left_out = args.network.has_secret_relay();
    if relay_left_out {
        eprintln!("{RELAY_LEFT_OUT}");
    }
    let state = home.state()?;
    if args.experimental_grants {
        grant::prepare(home, &state)?;
    }
    let (mut nearby, mut link) = announce(home, &args, &node).await?;
    let (tell, mut heard) = mpsc::unbounded_channel();
    let host = Arc::new(CliHost {
        home: home.clone(),
        no_events: args.no_events,
        state,
        grants: args.experimental_grants,
        inbox: args.inbox.as_ref().map(std::path::absolute).transpose()?,
        name: args.name.clone(),
        by_code: args.experimental_code,
        ranges: args.ranges.experimental_ranges,
        exec,
        options: FolderOptions {
            reuse: args.reuse.experimental_reuse,
            max_bytes: args.max_bytes,
            budget: Some(Arc::new(Budget::default())),
            ..FolderOptions::default()
        },
        tell,
        running: Arc::default(),
        sharing: Mutex::default(),
        deciding: Arc::default(),
        reporting: Arc::default(),
    });
    let stopping = crate::service::asked_to_stop();
    ready(&link, &host, relay_left_out)?;
    trace.note("ready", [("grants", args.experimental_grants.into())]);
    let mut slot = None;
    if let Some(nearby) = nearby.as_ref().filter(|_| args.experimental_code) {
        let taken = nearby.slots(Duration::from_secs(2)).await;
        // One of a run that crashed is over, though its time is not.
        host.state.close_codes(X_SHORT_CODE)?;
        let code = host.state.open_code(X_SHORT_CODE, CODE, &taken);
        let code = code.map_err(|e| Reply::fail(Exit::Failed, "io", e.to_string()))?;
        slot = Some(code.slot());
        nearby.show_slot(slot);
        say(
            "code",
            &Reply::ok(json!({ "code": code.expose(), "expires_in_s": CODE.as_secs() })),
        );
    }
    let until = async {
        match args.timeout {
            Some(time) => tokio::time::sleep(time).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(until);
    tokio::pin!(stopping);
    let completed = |event: &str| matches!(event, "received" | "shared");
    let report = |event: &'static str, reply: &Reply| {
        trace.reply(event, reply);
        if !args.no_events {
            say(event, reply);
        }
        if completed(event)
            && let Err(error) = note(home, event, reply)
            && !args.no_events
        {
            eprintln!("this transfer is not in `list --served`: {}", error.line());
        }
    };
    let mut serving = answering(&node, &host);
    // Transfer events must not restart the wait for a new address.
    let mut refresh = Box::pin(changed_link(&node, &link));
    let last = loop {
        tokio::select! {
            () = &mut serving => break if args.no_events {
                // The manager can restart an unexpected exit. Normal stops have their own branch.
                Reply::fail(Exit::Failed, "service_failed", "the receiver stopped listening")
            } else {
                Reply::ok(json!({}))
            },
            () = &mut until => break if args.once {
                Reply::fail(Exit::Unreachable, "timeout", "no transfer came in time")
            } else {
                Reply::ok(json!({}))
            },
            () = moved(home, &node, &host) => {
                drop((refresh, serving, nearby));
                node = home.reopen(node, &args.network, args.port).await?;
                (nearby, link) = announce(home, &args, &node).await?;
                if let Some(nearby) = nearby.as_ref().filter(|_| slot.is_some()) {
                    nearby.show_slot(slot);
                }
                serving = answering(&node, &host);
                ready(&link, &host, relay_left_out)?;
                trace.note("network_changed", []);
            }
            fresh = &mut refresh => {
                drop(refresh);
                // Direct addresses come and go too often to tell each time.
                let tell = needs_ready(&fresh, &link);
                // A full disk ends no transfer: the next look tries again.
                if save_link(home, &args, &fresh).is_ok() {
                    link = fresh;
                    if tell {
                        ready(&link, &host, relay_left_out)?;
                        trace.note("network_changed", []);
                    }
                }
            }
            () = &mut stopping => break Reply::ok(json!({})),
            Some((event, reply)) = heard.recv() => {
                report(event, &reply);
                // One that only looked, as `fetch --dry-run` does, took nothing.
                let looked = event == "shared" && reply.reason() == Some("user_declined");
                if args.once && completed(event) && !looked {
                    // The last message must reach the sender first.
                    let over = async {
                        while host.busy() {
                            tokio::time::sleep(POLL).await;
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(10), over).await;
                    break reply.last();
                }
                continue;
            }
        }
        refresh = Box::pin(changed_link(&node, &link));
    };
    if args.experimental_code {
        host.state.close_codes(X_SHORT_CODE)?;
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), node.close()).await;
    // A file that is being saved now must also be remembered, or its sender
    // would send a second copy.
    let saving = async {
        while host.saving() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(20), saving).await;
    // A receiver can finish a save while the main loop is shutting down.
    heard.close();
    while let Ok((event, reply)) = heard.try_recv() {
        if completed(event) {
            report(event, &reply);
        }
    }
    trace.reply("stopped", &last);
    Ok(last.with("event", "stopped"))
}

/// Keeps what became of a transfer.
pub fn note(home: &Home, event: &str, reply: &Reply) -> Result<()> {
    let mut line = json!({ "at_ms": now_ms(), "event": event });
    for field in [
        "id",
        "peer",
        "fingerprint",
        "state",
        "reason",
        "saved",
        "saved_unlisted",
        "by_grant",
    ] {
        if let Some(value) = reply.get(field) {
            line[field] = value.clone();
        }
    }
    if let Some(items) = reply.get("items") {
        line["counts"] = items["counts"].clone();
    }
    home.note_served(&line)
}

/// A notification consumer only needs facts from this receiver.
pub fn arrivals(home: &Home, limit: usize) -> Result<Reply> {
    let mut notices = Vec::new();
    for event in home.served()? {
        if event["event"] == "received"
            && event["state"] == "arrived"
            && let Some(at_ms) = event["at_ms"].as_u64()
            && let Some(saved) = event["counts"]["saved"].as_u64()
            && saved > 0
        {
            notices.push(json!({ "at_ms": at_ms, "saved": saved }));
        }
    }
    Ok(Reply::ok(json!({})).cut("arrivals", notices, limit.min(100)))
}

/// What `serve` received and shared here.
pub fn served(home: &Home, limit: usize) -> Result<Reply> {
    let all = home.served()?;
    let count = all.len();
    let reply = Reply::ok(json!({}))
        .cut("served", all, limit)
        .untrusted(&["served[].saved"]);
    Ok(match count > limit {
        true => reply.next(format!("peerdrop list --served --limit {count}")),
        false => reply,
    })
}

/// Show where the peer is on the networks that this device is on now.
async fn announce(home: &Home, args: &ServeArgs, node: &Node) -> Result<(Option<Nearby>, Link)> {
    let nearby = match args.inbox {
        // A code is found only here.
        Some(_) if args.experimental_code => Some(node.nearby(true)?),
        // Its link still works where the system allows no multicast.
        Some(_) => node
            .nearby(true)
            .inspect_err(|error| eprintln!("others can't find this device nearby: {error}"))
            .ok(),
        None => None,
    };
    let link = node.link(Mode::Push, None).await;
    save_link(home, args, &link)?;
    Ok((nearby, link))
}

fn save_link(home: &Home, args: &ServeArgs, link: &Link) -> Result<()> {
    home.set_serving(&Serving {
        peer: link.peer.clone(),
        relays: link.relays.clone(),
        addrs: link.addrs.clone(),
        lan_tcp: link.lan_tcp.clone(),
        relay_left_out: args.network.has_secret_relay(),
        grants: args.experimental_grants,
    })
}

fn answering(node: &Node, host: &Arc<CliHost>) -> BoxFuture<()> {
    let (node, host) = (node.clone(), host.clone());
    Box::pin(async move { node.serve(host).await })
}

/// A relay, a network or a late TCP bind can change a link without requiring
/// new sockets. Reopening the node could lose the port in earlier links. Let
/// `moved` handle changes that do need a new node, and keep serving while the
/// link is prepared.
async fn changed_link(node: &Node, published: &Link) -> Link {
    let mut seen = None;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = (node.endpoint().addr(), node.lan_tcp_addresses());
        if seen.as_ref() != Some(&now) && !node.has_moved() {
            let mut fresh = node.link(Mode::Push, None).await;
            // A relay that is away for a moment still leads here later.
            if fresh.relays.is_empty() {
                fresh.relays.clone_from(&published.relays);
            }
            let changed = needs_ready(&fresh, published) || !same(&fresh.addrs, &published.addrs);
            if changed && !node.has_moved() {
                return fresh;
            }
            seen = Some(now);
        }
    }
}

fn needs_ready(fresh: &Link, published: &Link) -> bool {
    // The first relay is the current one, and may be the only one a QR code holds.
    fresh.relays != published.relays || fresh.lan_tcp != published.lan_tcp
}

/// Whether both hold the same, in any order.
fn same<T: Ord>(one: &[T], other: &[T]) -> bool {
    one.iter().collect::<BTreeSet<_>>() == other.iter().collect()
}

/// Resolves once `node` has to start again to be on this device's networks, and
/// that interrupts nobody: the networks of a transfer may all still be there.
async fn moved(home: &Home, node: &Node, host: &CliHost) {
    loop {
        node.moved().await;
        if !host.deciding() && !host.busy() && home.pending().is_ok_and(|asked| asked.is_empty()) {
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

fn ready(link: &Link, host: &CliHost, relay_left_out: bool) -> Result<()> {
    if host.no_events {
        return Ok(());
    }
    let mut ready = json!({
        "peer": link.peer,
        "link": write_link(link, Protocol::V2),
        "tokens": host.state.tokens()?.len(),
    });
    let mut theirs: &[&str] = &[];
    if host.grants {
        ready["grants"] = json!(grant::reminder(&host.state));
        theirs = &["grants[].label"];
    }
    let ready = Reply::ok(ready).with_relay_warning(relay_left_out);
    say("ready", &ready.untrusted(theirs));
    Ok(())
}

pub fn already_serving(home: &Home) -> Reply {
    let message = "a `peerdrop serve`, `pair open` or `localsend receive` runs here already; `serve` \
                   answers for every token";
    let reply = Reply::fail(Exit::Failed, "already_serving", message);
    let reply = match home.key() {
        Ok(key) => reply.with("peer", crate::peer_id(&key)),
        Err(_) => reply,
    };
    reply.next("peerdrop pending").next("peerdrop token list")
}

/// One line for one event.
pub fn say(event: &str, reply: &Reply) {
    println!("{}", reply.clone().with("event", event).line());
}

struct CliHost {
    home: Home,
    no_events: bool,
    state: Arc<State>,
    /// Whether a grant may take an offer.
    grants: bool,
    inbox: Option<PathBuf>,
    name: String,
    /// Only a sender that knows the code may use the inbox.
    by_code: bool,
    ranges: bool,
    /// Whether execute bits are kept, here and in what is shared.
    exec: bool,
    options: FolderOptions,
    tell: mpsc::UnboundedSender<(&'static str, Reply)>,
    /// The deliveries whose connection is still there, by peer and delivery.
    running: Arc<Mutex<HashMap<(String, String), Running>>>,
    /// The fetches that run, by peer and delivery. Dropping one ends its watch:
    /// the connection can outlast it, and the same delivery can come again.
    sharing: Mutex<HashMap<(String, String), oneshot::Sender<()>>>,
    /// Each offer holds a copy from its arrival until it is in `running`.
    deciding: Arc<()>,
    /// Keeps shutdown waiting between taking a folder and queuing its report.
    reporting: Arc<()>,
}

struct Running {
    conn: peerdrop::Connection,
    /// Where it saves, until it has ended.
    folder: Option<FolderDelivery>,
    by_grant: bool,
}

impl CliHost {
    fn digests(&self, mut items: Vec<Outgoing>, budget: Duration) -> BoxFuture<Vec<Outgoing>> {
        let outboards = self.home.outboards().ok();
        Box::pin(async move {
            let until = tokio::time::Instant::now() + budget;
            if let Some(outboards) = &outboards {
                outboards.digest_until(&mut items, until, || false).await;
            }
            items
        })
    }

    fn busy(&self) -> bool {
        !lock(&self.running).is_empty()
    }

    /// Whether an offer is between its arrival and `running`. Ask this before
    /// `busy`, or an offer that is accepted meanwhile shows in neither.
    fn deciding(&self) -> bool {
        Arc::strong_count(&self.deciding) > 1
    }

    fn saving(&self) -> bool {
        lock(&self.running).values().any(|r| r.folder.is_some())
            || Arc::strong_count(&self.reporting) > 1
    }

    fn tell(&self, event: &'static str, reply: Reply) {
        let _ = self.tell.send((event, reply));
    }

    /// What a pull token shares, with the rules that `collect` has for names.
    fn shares(
        &self,
        token: Option<Token>,
        collect: impl FnOnce(&[PathBuf]) -> std::io::Result<Paths> + Send + 'static,
    ) -> BoxFuture<std::result::Result<Vec<Outgoing>, DeclineReason>> {
        let text = token.as_ref().map(|t| self.home.shared_text(&t.id()));
        let no_events = self.no_events;
        Box::pin(async move {
            let Some(Token {
                grant: Grant::Pull(path),
                ..
            }) = token
            else {
                return Err(DeclineReason::Unauthorized);
            };
            let text = text.transpose().map_err(|_| DeclineReason::Internal)?;
            let read = move || {
                let mut items = collect(&[PathBuf::from(path)])?.items;
                if let Some(text) = text.flatten() {
                    items.push(from_text(&text)?);
                }
                std::io::Result::Ok(items)
            };
            match tokio::task::spawn_blocking(read).await {
                Ok(Ok(items)) => Ok(items),
                Ok(Err(error)) => {
                    if !no_events {
                        eprintln!("the share cannot be read: {error}");
                    }
                    Err(DeclineReason::Internal)
                }
                Err(_) => Err(DeclineReason::Internal),
            }
        })
    }

    /// A folder only for what `offer` may write.
    fn folder(&self, offer: &Incoming) -> std::result::Result<PathBuf, DeclineReason> {
        match &offer.token {
            Some(Token {
                grant: Grant::Push(folder),
                ..
            }) => Ok(PathBuf::from(folder)),
            Some(_) => Err(DeclineReason::TokenInvalid),
            // Over the internet a stranger is refused unasked (§3.5).
            None => match &self.inbox {
                Some(inbox) if offer.met_by_code.is_some() => Ok(inbox.clone()),
                Some(inbox) if !self.by_code && (offer.is_nearby() || offer.paired.is_some()) => {
                    Ok(inbox.clone())
                }
                // Nobody can be asked. Every paired device hears the same, so none
                // learns whether it has or had a grant (G3).
                None if self.grants && offer.paired.is_some() => Err(DeclineReason::NoAnswer),
                _ => Err(DeclineReason::Unauthorized),
            },
        }
    }
}

impl Host for CliHost {
    fn allow_paged_stranger(&self, nearby: bool) -> bool {
        nearby && self.inbox.is_some() && !self.by_code
    }

    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, peer: &str, nearby: bool) -> Option<Profile> {
        let shown = self.inbox.is_some() && !self.by_code && nearby;
        // A paired device may know it also when it hides (v2 §10.2).
        let paired = || matches!(self.state.paired(peer), Ok(Some(_)));
        (shown || paired()).then(|| profile(&self.name))
    }

    fn metadata(&self) -> Vec<&'static str> {
        if self.exec { vec![X_EXEC_MODE] } else { vec![] }
    }

    fn short_code(&self) -> bool {
        self.by_code
    }

    fn receive_grants(&self) -> bool {
        self.grants
    }

    fn granted(&self, granted: GrantedOffer) -> (Cancel, Events) {
        let offer = &granted.offer;
        let into = PathBuf::from(grant::shown(granted.delivery.root()));
        let bytes: Option<u64> = offer.items.iter().map(|item| item.size).sum();
        let accepted = json!({
            "id": offer.delivery_id,
            "peer": offer.peer,
            "label": offer.paired.as_ref().map(|peer| &peer.label),
            "items": offer.items.len(),
            "bytes": bytes,
            "names": first_names(&offer.items),
            "into": into.display().to_string(),
        });
        let accepted = Reply::ok(accepted).untrusted(&["label", "names"]);
        self.tell("accepted_by_grant", accepted);
        let begun = Begun {
            home: &self.home,
            tell: &self.tell,
            running: &self.running,
            by_grant: true,
        };
        let canceller = begun.runs(offer, &into, granted.delivery.clone());
        (canceller.token(), Events::default())
    }

    fn incoming(
        &self,
        mut offer: Incoming,
    ) -> BoxFuture<std::result::Result<Accepted, DeclineReason>> {
        let into = match self.folder(&offer) {
            Ok(into) => into,
            Err(reason) => return Box::pin(async move { Err(reason) }),
        };
        let mut options = self.options.clone();
        options.reuse &= offer.conn.alpn() == v2::ALPN;
        let folder = match Folder::open(&into, options) {
            Ok(folder) => folder,
            Err(error) => {
                if !self.no_events {
                    eprintln!("{}: {error}", into.display());
                }
                return Box::pin(async { Err(DeclineReason::Internal) });
            }
        };
        let delivery = folder.delivery(&offer.peer, &offer.delivery_id);
        let running = self.running.clone();
        let deciding = self.deciding.clone();
        let unasked = offer
            .token
            .as_ref()
            .is_some_and(|t| t.policy == Policy::AutoAccept);
        let (home, tell) = (self.home.clone(), self.tell.clone());
        Box::pin(async move {
            let mut chosen = None;
            if !unasked && let Some(paths) = ask(&home, &offer, &into, &tell).await? {
                offer
                    .items
                    .retain(|item| item.path.as_ref().is_some_and(|path| paths.contains(path)));
                chosen = Some(offer.items.iter().map(|item| item.id.clone()).collect());
            }
            let begun = Begun {
                home: &home,
                tell: &tell,
                running: &running,
                by_grant: false,
            };
            let canceller = begun.runs(&offer, &into, delivery.clone());
            drop(deciding);
            let mut accepted = Accepted::new(Box::new(delivery), canceller.token());
            accepted.items = chosen;
            Ok(accepted)
        })
    }

    fn received(&self, report: ReceiveReport) {
        let _reporting = self.reporting.clone();
        let key = (report.peer.clone(), report.delivery_id.clone());
        let mut reply = received_reply(&report);
        let (folder, by_grant) = match lock(&self.running).get_mut(&key) {
            Some(running) => (running.folder.take(), running.by_grant),
            None => (None, false),
        };
        if by_grant {
            reply = reply.with("by_grant", true);
        }
        if let Some(delivery) = folder {
            let mut odd = Odd::default();
            odd.note(&delivery, named(&report));
            odd.bits(&report);
            let count = delivery.saved().len();
            reply = told(reply, saved(&delivery), count);
            reply = odd.tell(reply, delivery.unmarked());
        }
        let reply = with_saved_gap(reply)
            .with("id", report.delivery_id)
            .with("peer", report.peer);
        self.tell("received", reply);
    }

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<std::result::Result<Vec<Outgoing>, DeclineReason>> {
        self.shares(token, from_paths)
    }

    fn share_v2(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<std::result::Result<Vec<Outgoing>, DeclineReason>> {
        let keep = keep(self.exec);
        self.shares(token, move |paths| v2::from_paths_keeping(paths, keep))
    }

    fn digest_first_offer(&self, items: Vec<Outgoing>) -> BoxFuture<Vec<Outgoing>> {
        if self.ranges {
            self.digests(items, crate::transfer::DIGEST_WITHIN)
        } else {
            Box::pin(async { items })
        }
    }

    fn digest_far_offer(
        &self,
        mut items: Vec<Outgoing>,
        within: Duration,
    ) -> BoxFuture<Vec<Outgoing>> {
        let outboards = self.home.outboards().ok();
        Box::pin(async move {
            if let Some(outboards) = &outboards {
                outboards.digest_large(&mut items, within, || false).await;
            }
            items
        })
    }

    fn digest_again(&self, items: Vec<Outgoing>, within: Duration) -> BoxFuture<Vec<Outgoing>> {
        self.digests(items, within)
    }

    fn sharing(&self, sharing: Sharing) {
        let key = (sharing.peer, sharing.delivery_id);
        let begun = Reply::ok(json!({
            "id": key.1,
            "peer": key.0,
            "items": sharing.items.len(),
            "names": first_names(&sharing.items),
        }));
        let items = (sharing.conn.alpn() == v2::ALPN).then(|| by_name(&sharing.items));
        let _ = self.home.forget_words(&key.1);
        self.tell("sharing", begun);
        let (home, id) = (self.home.clone(), key.1.clone());
        let (running, mut over) = oneshot::channel();
        lock(&self.sharing).insert(key, running);
        tokio::spawn(async move {
            let (items, gone) = (Mutex::new(items), sharing.conn.closed());
            tokio::pin!(gone);
            loop {
                tokio::select! {
                    _ = &mut over => break,
                    _ = &mut gone => break,
                    () = tokio::time::sleep(POLL) => {}
                }
                home.hear_stop(&id, &items, &sharing.canceller);
            }
        });
    }

    fn shared(&self, peer: String, report: SendReport) {
        let id = report.delivery_id.clone();
        lock(&self.sharing).remove(&(peer.clone(), id.clone()));
        self.tell(
            "shared",
            sent_reply(report).with("id", id).with("peer", peer),
        );
    }
}

/// What an offer needs once it is accepted.
struct Begun<'a> {
    home: &'a Home,
    tell: &'a mpsc::UnboundedSender<(&'static str, Reply)>,
    running: &'a Arc<Mutex<HashMap<(String, String), Running>>>,
    by_grant: bool,
}

impl Begun<'_> {
    /// Says that `offer` runs, and lets other processes stop it from now on.
    fn runs(self, offer: &Incoming, into: &Path, delivery: FolderDelivery) -> Canceller {
        let canceller = Canceller::default();
        let items = (offer.conn.alpn() == v2::ALPN).then(|| by_name(&offer.items));
        let begun = Reply::ok(json!({
            "id": offer.delivery_id,
            "peer": offer.peer,
            "items": offer.items.len(),
            "names": first_names(&offer.items),
            "into": into.display().to_string(),
        }))
        .untrusted(&["names"]);
        let key = (offer.peer.clone(), offer.delivery_id.clone());
        let now = Running {
            conn: offer.conn.clone(),
            folder: Some(delivery),
            by_grant: self.by_grant,
        };
        lock(self.running).insert(key.clone(), now);
        let _ = self.home.forget_words(&key.1);
        let _ = self.tell.send(("receiving", begun));
        tokio::spawn(watch(
            self.home.clone(),
            self.running.clone(),
            key,
            offer.conn.clone(),
            Mutex::new(items),
            canceller.clone(),
        ));
        canceller
    }
}

fn first_names(items: &[Item]) -> Vec<String> {
    items.iter().take(5).map(name).collect()
}

fn name(item: &Item) -> String {
    item.path.clone().unwrap_or_else(|| item.id.clone())
}

/// The ids of `items`, to stop some of them by name.
pub fn by_name(items: &[Item]) -> HashMap<String, String> {
    items.iter().map(|i| (name(i), i.id.clone())).collect()
}

const NOT_LOCAL: &str = "this grant covers only the local network, and this came another way. If both \
     devices are at home, the connection went over a VPN such as Tailscale: sending again usually helps";

/// What to tell the person about a word of G3, where the word is not enough.
fn advice(why: Option<WhyAsked>) -> Option<&'static str> {
    (why == Some(WhyAsked::NotLocal)).then_some(NOT_LOCAL)
}

/// Asks about an offer.
async fn ask(
    home: &Home,
    offer: &Incoming,
    into: &Path,
    tell: &mpsc::UnboundedSender<(&'static str, Reply)>,
) -> std::result::Result<Option<HashSet<String>>, DeclineReason> {
    let total = offer.items.iter().map(|i| i.size);
    let pending = Pending {
        id: new_id(),
        peer: offer.peer.clone(),
        claims: offer.sender.device_name.clone(),
        items: offer.items.len(),
        bytes: total.sum(),
        executables: offer.items.iter().filter(|item| item.exec).count(),
        names: offer
            .items
            .iter()
            .take(5)
            .filter_map(|i| i.path.clone())
            .collect(),
        into: into.display().to_string(),
        token: offer.token.as_ref().map(Token::id),
        number: offer.met_by_code.clone(),
        paired: offer.paired.as_ref().map(|p| p.label.clone()),
        key_changed: offer.key_changed.as_ref().map(|p| p.label.clone()),
        not_covered: offer.not_covered.map(wire_name),
    };
    let mut asked = serde_json::to_value(&pending).map_err(|_| DeclineReason::Internal)?;
    asked["can_select"] = offer.items.iter().any(|item| item.path.is_some()).into();
    if let Some(advice) = advice(offer.not_covered) {
        asked["message"] = advice.into();
    }
    let theirs = ["claims", "names", "paired", "key_changed"];
    let tell = |asked: Reply| drop(tell.send(("asked", asked.untrusted(&theirs))));
    wait_for_answer(home, &pending.id, asked, tell, Some(offer)).await
}

/// Puts what `asked`, an object, holds to a person, and waits for `approve` or
/// `decline` from another process.
pub async fn question(
    home: &Home,
    id: &str,
    asked: Value,
    tell: impl FnOnce(Reply),
) -> std::result::Result<(), DeclineReason> {
    wait_for_answer(home, id, asked, tell, None).await.map(drop)
}

/// Rapid answers from an app can arrive within milliseconds. Back off to
/// the usual poll interval while waiting for a person.
async fn poll(delay: &mut Duration) {
    tokio::time::sleep(*delay).await;
    *delay = (*delay * 2).min(POLL);
}

const FIRST_POLL: Duration = Duration::from_millis(5);

async fn wait_for_answer(
    home: &Home,
    id: &str,
    mut asked: Value,
    tell: impl FnOnce(Reply),
    offer: Option<&Incoming>,
) -> std::result::Result<Option<HashSet<String>>, DeclineReason> {
    /// Takes the question away however the wait ends.
    struct Asked<'a>(&'a Home, String);
    impl Drop for Asked<'_> {
        fn drop(&mut self) {
            self.0.answered(&self.1);
        }
    }
    asked["id"] = id.into();
    home.ask(id, &asked).map_err(|_| DeclineReason::Internal)?;
    let question = Reply::ok(asked)
        .next_with(format!("peerdrop approve {id}"), &[APPROVAL])
        .next_with(format!("peerdrop decline {id}"), &[APPROVAL]);
    let asked = Asked(home, id.to_owned());
    tell(question);
    let answer = async {
        let mut delay = FIRST_POLL;
        loop {
            poll(&mut delay).await;
            if home.take_word("approve", &asked.1).unwrap_or(false) {
                return Ok(None);
            }
            if home.has_word("decline", id) {
                if let Some(offer) = offer {
                    // Record the local decision separately from waiting for the
                    // sender. A server stop can interrupt the wait after a refusal.
                    if home.declining(id).is_err() {
                        continue;
                    }
                    let (home, id, conn) = (home.clone(), id.to_owned(), offer.conn.clone());
                    tokio::spawn(async move {
                        let _ = tokio::time::timeout(DECLINE_GRACE, conn.closed()).await;
                        let _ = home.take_word("declining", &id);
                    });
                } else if !home.take_word("decline", id).unwrap_or(false) {
                    continue;
                }
                return Err(DeclineReason::UserDeclined);
            }
            if let Some(offer) = offer
                && !offer.items.is_empty()
                && let Some((receipt, action)) = home
                    .take_this::<(String, Action)>("request", id)
                    .map_err(|_| DeclineReason::Internal)?
            {
                let (reply, selected) = action.apply(&offer.items);
                home.say_this("selection", &receipt, &reply)
                    .map_err(|_| DeclineReason::Internal)?;
                if selected.is_some() {
                    return Ok(selected);
                }
                delay = FIRST_POLL;
            }
        }
    };
    let late = Err(DeclineReason::NoAnswer);
    tokio::time::timeout(ANSWER, answer).await.unwrap_or(late)
}

/// Keeps a delivery in `all` while its connection lives, and lets
/// `peerdrop cancel` and `peerdrop pause` stop it, or some of its `items`.
async fn watch(
    home: Home,
    all: Arc<Mutex<HashMap<(String, String), Running>>>,
    key: (String, String),
    conn: peerdrop::Connection,
    items: Items,
    canceller: Canceller,
) {
    let over = conn.closed();
    tokio::pin!(over);
    loop {
        tokio::select! {
            _ = &mut over => break,
            () = tokio::time::sleep(POLL) => {}
        }
        home.hear_stop(&key.1, &items, &canceller);
    }
    // What it saved last may still have to be noted.
    let start = std::time::Instant::now();
    let mine = |r: &Running| r.conn.stable_id() == conn.stable_id();
    while start.elapsed() < Duration::from_secs(30)
        && lock(&all)
            .get(&key)
            .is_some_and(|r| mine(r) && r.folder.is_some())
    {
        tokio::time::sleep(POLL).await;
    }
    let mut all = lock(&all);
    if all.get(&key).is_some_and(mine) {
        all.remove(&key);
    }
}

/// Local requests about an offer. Keep the complete, potentially paged
/// manifest in the serving process. Only a requested page crosses processes.
#[derive(Serialize, Deserialize)]
pub enum Action {
    Inspect(usize),
    Approve(Vec<String>),
    Decline,
}

impl Action {
    /// A missing or ambiguous path leaves the question open. A directory
    /// names just that entry. A path never falls back to a sender's item ID.
    fn apply(self, offered: &[Item]) -> (Value, Option<HashSet<String>>) {
        match self {
            Self::Inspect(offset) => {
                let items = offered.get(offset..).unwrap_or_default().iter().take(50);
                let entries: Vec<_> = items
                    .map(|item| {
                        let mut entry = json!({
                            "kind": item.kind, "path": item.path, "size": item.size,
                        });
                        if item.exec {
                            entry["executable"] = true.into();
                        }
                        entry
                    })
                    .collect();
                let end = offset + entries.len();
                let reply = json!({
                    "total": offered.len(), "entries": entries,
                    "next_offset": (end < offered.len()).then_some(end),
                });
                (reply, None)
            }
            Self::Approve(items) if !items.is_empty() => {
                let paths: HashSet<_> = items.into_iter().collect();
                let mut found = HashSet::with_capacity(paths.len());
                for path in offered.iter().filter_map(|item| item.path.as_deref()) {
                    if paths.contains(path) && !found.insert(path) {
                        return (Value::Null, None);
                    }
                }
                if found.len() != paths.len() {
                    return (Value::Null, None);
                }
                (
                    json!({"answer":"approve", "items":paths.len()}),
                    Some(paths),
                )
            }
            // A request can never mean "take everything".
            _ => (Value::Null, None),
        }
    }
}

/// Answers a waiting offer or reads one page of its items.
pub async fn answer(home: &Home, id: &str, action: Action) -> Result<Reply> {
    let gone = || {
        let message = format!("no offer waits with the id {id}; it was answered or it left");
        let known = home.pending().unwrap_or_default().into_iter();
        let known = known.filter_map(|asked| asked["id"].as_str().map(str::to_owned));
        Reply::not_found(message, id, known).next("peerdrop pending")
    };
    let (_lock, pending) = home.answering(id)?.ok_or_else(gone)?;
    let mut delay = FIRST_POLL;
    let page = match action {
        Action::Inspect(offset) => Some(offset),
        _ => None,
    };
    let word = match action {
        Action::Decline => "decline",
        Action::Approve(ref items) if items.is_empty() => "approve",
        request => {
            // A pairing or an older server must never interpret a choice of
            // items as unconditional approval.
            if pending["can_select"] != true {
                let message = "only an offer with can_select supports inspecting or choosing items";
                return Err(Reply::fail(Exit::Failed, "not_found", message));
            }
            let receipt = new_id();
            home.say_this("request", id, &(&receipt, request))?;
            for _ in 0..25 {
                poll(&mut delay).await;
                if let Some(reply) = home.take_this::<Value>("selection", &receipt)? {
                    if !reply.is_object() {
                        let message = "each requested path must match exactly one item. No items were approved";
                        return Err(Reply::fail(Exit::Failed, "not_found", message).with("id", id));
                    }
                    let Some(offset) = page else {
                        return Ok(Reply::ok(reply).with("id", id));
                    };
                    let shown = reply["entries"].as_array().map_or(0, Vec::len);
                    let total = reply["total"].as_u64().unwrap_or(0) as usize;
                    let next = reply["next_offset"].as_u64();
                    let left = total.saturating_sub(offset.saturating_add(shown));
                    let reply = Reply::ok(reply).with("id", id);
                    let reply = reply
                        .untrusted(&["entries[].path"])
                        .dropped("entries", left);
                    return Ok(match next {
                        Some(next) => {
                            reply.next(format!("peerdrop pending --id {id} --offset {next}"))
                        }
                        None => reply,
                    });
                }
            }
            home.take_word("request", id)?;
            return Err(gone());
        }
    };
    home.say(word, id)?;
    for _ in 0..25 {
        poll(&mut delay).await;
        if !home.has_word(word, id) {
            if word == "decline" && home.has_word("declining", id) {
                // A temporary host can stop serve as soon as this command returns.
                let wait = async {
                    while home.has_word("declining", id) {
                        poll(&mut delay).await;
                    }
                };
                if tokio::time::timeout(DECLINE_GRACE, wait).await.is_err() {
                    let _ = home.take_word("declining", id);
                }
            }
            return Ok(Reply::ok(json!({ "id": id, "answer": word })));
        }
    }
    home.take_word(word, id)?;
    Err(gone())
}

pub fn pending(home: &Home) -> Result<Reply> {
    if !home.claimed()? {
        let message =
            "offers are only asked about while `peerdrop serve` or `localsend receive` runs";
        return Err(Reply::fail(Exit::Failed, "not_serving", message).next("peerdrop serve"));
    }
    let theirs = ["claims", "names", "paired", "key_changed", "replaces"];
    let theirs = theirs.map(|field| format!("pending[].{field}"));
    let reply = Reply::ok(json!({ "pending": home.pending()? }));
    Ok(reply.untrusted(&theirs.each_ref().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_the_home_relay_needs_a_new_ready_link() {
        let mut link = Link::new("peer".into(), Mode::Push);
        link.relays = vec!["https://a.example/".into(), "https://b.example/".into()];
        let mut fresh = link.clone();
        fresh.relays.reverse();
        assert!(needs_ready(&fresh, &link));
    }

    #[test]
    fn only_a_way_that_is_not_local_comes_with_advice() {
        use WhyAsked::*;
        assert!(advice(Some(NotLocal)).unwrap().contains("VPN"));
        assert_eq!(advice(None), None);
        for why in [
            Unreadable,
            Paused,
            Revoked,
            PairingEnded,
            Ended,
            Clock,
            AskedBefore,
            Content,
            Files,
            FileSize,
            DailyDeliveries,
            DailyBytes,
            AtOnce,
            Folder,
            FreeSpace,
        ] {
            assert_eq!(advice(Some(why)), None, "{why:?}");
        }
    }

    #[test]
    fn selecting_by_path_never_guesses_or_uses_an_id_instead() {
        let first = Item {
            id: "one".into(),
            path: Some("notes".into()),
            ..Item::default()
        };
        let second = Item {
            id: "two".into(),
            ..first.clone()
        };
        let items = [first, second];
        for choice in [vec![], vec!["one".into()], vec!["notes".into()]] {
            assert_eq!(Action::Approve(choice).apply(&items), (Value::Null, None));
        }
        let action = Action::Approve(vec!["notes".into(), "notes".into()]);
        let (reply, selected) = action.apply(&items[..1]);
        assert_eq!(reply["items"], 1);
        assert_eq!(selected.unwrap(), HashSet::from(["notes".to_owned()]));
    }
}
