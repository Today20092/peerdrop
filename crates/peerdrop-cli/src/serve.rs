//! `serve`: answers other peers, and prints one line for each thing that
//! happens.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::nearby::Nearby;
use peerdrop::state::State;
use peerdrop::token::{Grant, Policy, Token, new_id};
use peerdrop::v2;
use peerdrop::v2::capability::X_SHORT_CODE;
use peerdrop::wire::{DeclineReason, Item, Profile};
use peerdrop::{
    Accepted, Budget, Canceller, Events, Folder, FolderDelivery, FolderOptions, Host, Incoming,
    Node, Outgoing, ReceiveReport, SendReport, from_paths, from_text,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::home::{Home, Items, POLL, Pending, Serving};
use crate::links::write_link;
use crate::network::Network;
use crate::reply::{Exit, Reply, Result};
use crate::trace::Trace;
use crate::transfer::{Protocol, lock, profile, received_reply, saved, sent_reply};

/// The time a person has to answer an offer.
const ANSWER: Duration = Duration::from_secs(270);
/// How long a spoken code works.
pub const CODE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, clap::Args)]
pub struct ServeArgs {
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
    #[arg(long, requires = "inbox")]
    pub experimental_code: bool,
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

pub async fn serve(home: &Home, args: ServeArgs) -> Result<Reply> {
    let Some(_claim) = home.claim_serving().await? else {
        return Err(already_serving());
    };
    home.forget_pending()?;
    let trace = Trace::open(args.trace_out.as_deref(), &args.network)?;
    let (mut node, mut nearby, link) = open(home, &args).await?;
    let (tell, mut heard) = mpsc::unbounded_channel();
    let host = Arc::new(CliHost {
        home: home.clone(),
        state: home.state()?,
        inbox: args.inbox.as_ref().map(std::path::absolute).transpose()?,
        name: args.name.clone(),
        by_code: args.experimental_code,
        options: FolderOptions {
            max_bytes: args.max_bytes,
            budget: Some(Arc::new(Budget::default())),
            ..FolderOptions::default()
        },
        tell,
        running: Arc::default(),
    });
    ready(&link, &host)?;
    trace.note("ready", []);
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
    let mut serving = answering(&node, &host);
    let last = loop {
        tokio::select! {
            () = &mut serving => break Reply::ok(json!({})),
            () = &mut until => break if args.once {
                Reply::fail(Exit::Unreachable, "timeout", "no transfer came in time")
            } else {
                Reply::ok(json!({}))
            },
            () = moved(home, &node, &host) => {
                let _ = tokio::time::timeout(Duration::from_secs(5), node.close()).await;
                // Its port is free once nothing holds it any more.
                drop((serving, nearby, node));
                let link;
                (node, nearby, link) = open(home, &args).await?;
                if let Some(nearby) = nearby.as_ref().filter(|_| slot.is_some()) {
                    nearby.show_slot(slot);
                }
                serving = answering(&node, &host);
                ready(&link, &host)?;
                trace.note("network_changed", []);
            }
            _ = tokio::signal::ctrl_c() => break Reply::ok(json!({})),
            Some((event, reply)) = heard.recv() => {
                trace.reply(event, &reply);
                say(event, &reply);
                if args.once && matches!(event, "received" | "shared") {
                    // The last message must reach the sender first.
                    let over = async {
                        while host.busy() {
                            tokio::time::sleep(POLL).await;
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_secs(10), over).await;
                    let exit = reply.exit;
                    break Reply::new(exit, json!({}));
                }
            }
        }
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
    trace.reply("stopped", &last);
    Ok(last.with("event", "stopped"))
}

/// Starts the peer on the networks that this device is on now, and shows where
/// it is.
async fn open(home: &Home, args: &ServeArgs) -> Result<(Node, Option<Nearby>, Link)> {
    let node = home.start_as_me(&args.network, args.port).await?;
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
    home.set_serving(&Serving {
        peer: link.peer.clone(),
        relays: link.relays.clone(),
        addrs: link.addrs.clone(),
    })?;
    Ok((node, nearby, link))
}

fn answering(node: &Node, host: &Arc<CliHost>) -> BoxFuture<()> {
    let (node, host) = (node.clone(), host.clone());
    Box::pin(async move { node.serve(host).await })
}

/// Resolves once `node` has to start again to be on this device's networks, and
/// that interrupts nobody: the networks of a transfer may all still be there.
async fn moved(home: &Home, node: &Node, host: &CliHost) {
    loop {
        node.moved().await;
        if !host.busy() && home.pending().is_ok_and(|asked| asked.is_empty()) {
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

fn ready(link: &Link, host: &CliHost) -> Result<()> {
    let ready = json!({
        "peer": link.peer,
        "link": write_link(link, Protocol::V2),
        "tokens": host.state.tokens()?.len(),
    });
    say("ready", &Reply::ok(ready));
    Ok(())
}

pub fn already_serving() -> Reply {
    let message = "a `peerdrop serve` or `pair open` runs here already, under this machine's id; \
                   it answers for every token";
    Reply::fail(Exit::Failed, "already_serving", message)
}

/// One line for one event.
#[allow(clippy::print_stdout)]
pub fn say(event: &str, reply: &Reply) {
    let line = reply.line();
    // Right after the version, where a reader looks first.
    let line = line.replacen(',', &format!(",\"event\":\"{event}\","), 1);
    println!("{line}");
}

struct CliHost {
    home: Home,
    state: Arc<State>,
    inbox: Option<PathBuf>,
    name: String,
    /// Only a sender that knows the code may use the inbox.
    by_code: bool,
    options: FolderOptions,
    tell: mpsc::UnboundedSender<(&'static str, Reply)>,
    /// The deliveries whose connection is still there, by peer and delivery.
    running: Arc<Mutex<HashMap<(String, String), Running>>>,
}

struct Running {
    conn: iroh::endpoint::Connection,
    /// Where it saves, until it has ended.
    folder: Option<FolderDelivery>,
}

impl CliHost {
    fn busy(&self) -> bool {
        !lock(&self.running).is_empty()
    }

    fn saving(&self) -> bool {
        lock(&self.running).values().any(|r| r.folder.is_some())
    }

    fn tell(&self, event: &'static str, reply: Reply) {
        let _ = self.tell.send((event, reply));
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

    fn short_code(&self) -> bool {
        self.by_code
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<std::result::Result<Accepted, DeclineReason>> {
        let into = match self.folder(&offer) {
            Ok(into) => into,
            Err(reason) => return Box::pin(async move { Err(reason) }),
        };
        let folder = match Folder::open(&into, self.options.clone()) {
            Ok(folder) => folder,
            Err(error) => {
                eprintln!("{}: {error}", into.display());
                return Box::pin(async { Err(DeclineReason::Internal) });
            }
        };
        let delivery = folder.delivery(&offer.peer, &offer.delivery_id);
        let running = self.running.clone();
        let unasked = offer
            .token
            .as_ref()
            .is_some_and(|t| t.policy == Policy::AutoAccept);
        let (home, tell) = (self.home.clone(), self.tell.clone());
        Box::pin(async move {
            if !unasked {
                ask(&home, &offer, &into, &tell).await?;
            }
            let canceller = Canceller::default();
            let cancel = canceller.token();
            let items = (offer.conn.alpn() == v2::ALPN).then(|| by_name(&offer.items));
            let begun = Reply::ok(json!({
                "id": offer.delivery_id,
                "peer": offer.peer,
                "items": offer.items.len(),
                "names": offer.items.iter().take(5).map(name).collect::<Vec<_>>(),
                "into": into.display().to_string(),
            }));
            let key = (offer.peer, offer.delivery_id);
            let now = Running {
                conn: offer.conn.clone(),
                folder: Some(delivery.clone()),
            };
            lock(&running).insert(key.clone(), now);
            let _ = home.forget_words(&key.1);
            let _ = tell.send(("receiving", begun));
            let items = Mutex::new(items);
            tokio::spawn(watch(home, running, key, offer.conn, items, canceller));
            Ok(Accepted {
                items: None,
                destination: Box::new(delivery),
                cancel,
                events: Events::default(),
            })
        })
    }

    fn received(&self, report: ReceiveReport) {
        let key = (report.peer.clone(), report.delivery_id.clone());
        let mut reply = received_reply(&report);
        let folder = lock(&self.running)
            .get_mut(&key)
            .and_then(|r| r.folder.take());
        if let Some(delivery) = folder {
            reply = reply.with("saved", saved(&delivery));
            if delivery.unmarked() {
                reply = reply.with("unmarked", true);
            }
        }
        let reply = reply
            .with("id", report.delivery_id)
            .with("peer", report.peer);
        self.tell("received", reply);
    }

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<std::result::Result<Vec<Outgoing>, DeclineReason>> {
        let text = token.as_ref().map(|t| self.home.shared_text(&t.id()));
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
                let mut items = from_paths(&[PathBuf::from(path)])?.items;
                if let Some(text) = text.flatten() {
                    items.push(from_text(&text)?);
                }
                std::io::Result::Ok(items)
            };
            match tokio::task::spawn_blocking(read).await {
                Ok(Ok(items)) => Ok(items),
                Ok(Err(error)) => {
                    eprintln!("the share cannot be read: {error}");
                    Err(DeclineReason::Internal)
                }
                Err(_) => Err(DeclineReason::Internal),
            }
        })
    }

    fn digest(&self, mut items: Vec<Outgoing>) -> BoxFuture<Vec<Outgoing>> {
        let outboards = self.home.outboards().ok();
        Box::pin(async move {
            // The fetch waits for the offer at most 5 minutes (v2 §3.4): what
            // is not hashed by then goes whole.
            let until = tokio::time::Instant::now() + Duration::from_secs(60);
            if let Some(outboards) = &outboards {
                for item in &mut items {
                    let _ = tokio::time::timeout_at(until, outboards.digest(item)).await;
                }
            }
            items
        })
    }

    fn shared(&self, peer: String, report: SendReport) {
        let id = report.delivery_id.clone();
        self.tell(
            "shared",
            sent_reply(report).with("id", id).with("peer", peer),
        );
    }
}

fn name(item: &Item) -> String {
    item.path.clone().unwrap_or_else(|| item.id.clone())
}

/// The ids of `items`, to stop some of them by name.
pub fn by_name(items: &[Item]) -> HashMap<String, String> {
    items.iter().map(|i| (name(i), i.id.clone())).collect()
}

/// Asks about an offer.
async fn ask(
    home: &Home,
    offer: &Incoming,
    into: &Path,
    tell: &mpsc::UnboundedSender<(&'static str, Reply)>,
) -> std::result::Result<(), DeclineReason> {
    let total = offer.items.iter().map(|i| i.size);
    let pending = Pending {
        id: new_id(),
        peer: offer.peer.clone(),
        claims: offer.sender.device_name.clone(),
        items: offer.items.len(),
        bytes: total.sum(),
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
    };
    let asked = serde_json::to_value(&pending).map_err(|_| DeclineReason::Internal)?;
    let tell = |asked| drop(tell.send(("asked", asked)));
    question(home, &pending.id, asked, tell).await
}

/// Puts what `asked`, an object, holds to a person, and waits for `approve` or
/// `decline` from another process.
pub async fn question(
    home: &Home,
    id: &str,
    mut asked: Value,
    tell: impl FnOnce(Reply),
) -> std::result::Result<(), DeclineReason> {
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
        .next(format!("peerdrop approve {id}"))
        .next(format!("peerdrop decline {id}"));
    let asked = Asked(home, id.to_owned());
    tell(question);
    let answer = async {
        loop {
            tokio::time::sleep(POLL).await;
            if home.take_word("approve", &asked.1).unwrap_or(false) {
                return Ok(());
            }
            if home.take_word("decline", &asked.1).unwrap_or(false) {
                return Err(DeclineReason::UserDeclined);
            }
        }
    };
    let late = Err(DeclineReason::UserDeclined);
    tokio::time::timeout(ANSWER, answer).await.unwrap_or(late)
}

/// Keeps a delivery in `all` while its connection lives, and lets
/// `peerdrop cancel` and `peerdrop pause` stop it, or some of its `items`.
async fn watch(
    home: Home,
    all: Arc<Mutex<HashMap<(String, String), Running>>>,
    key: (String, String),
    conn: iroh::endpoint::Connection,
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

/// Answers a waiting offer.
pub async fn answer(home: &Home, id: &str, word: &str) -> Result<Reply> {
    let gone = || {
        let message = format!("no offer waits with the id {id}; it was answered or it left");
        Reply::fail(Exit::Failed, "not_found", message).next("peerdrop pending")
    };
    if !home.asked(id)? {
        return Err(gone());
    }
    home.say(word, id)?;
    for _ in 0..20 {
        tokio::time::sleep(POLL).await;
        if !home.has_word(word, id) {
            return Ok(Reply::ok(json!({ "id": id, "answer": word })));
        }
    }
    home.take_word(word, id)?;
    Err(gone())
}

pub fn pending(home: &Home) -> Result<Reply> {
    if home.serving()?.is_none() {
        let message = "offers are only asked about while `peerdrop serve` runs";
        return Err(Reply::fail(Exit::Failed, "not_serving", message).next("peerdrop serve"));
    }
    Ok(Reply::ok(json!({ "pending": home.pending()? })))
}
