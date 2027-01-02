//! Sends a file through a holder, a device that keeps an encrypted copy, so that
//! the sender can go offline before the recipient comes (v2 §11.11).
//!
//! **An experiment, off by default.** No person outside the project has reviewed
//! its cryptography. This is for trying it out and for reading, not for use, and
//! no output here is stable: every line of JSON names the experiment.
//!
//! ```text
//! cargo run --features unstable-hold --example hold -- HOME VERB ...
//!
//!   keep MAX_BYTES                         the holder: keeps files for paired senders
//!   choose SENDER HOLDER                   the recipient: lets SENDER use HOLDER
//!   meet RECIPIENT                         the sender: takes that permission
//!   send FILE HOLDER RECIPIENT [--direct]  the sender: hands a copy to the holder, and
//!                                          with --direct tries the recipient itself
//!   receive HOLDER [--yes]                 the recipient: picks up, asks before it saves
//!   status [DEVICE]                        the sender: asks that device first, if given
//!   stop HOLD_ID [HOLDER]                  the sender: takes the copy back
//! ```
//!
//! First pair every two of the three devices with `examples/pair.rs` and the same
//! HOME. `keep`, `choose` and `receive` print the id and the link of their device,
//! and a device can be named by either. The link holds no token, and says where
//! the device is now. An id leads to where a lookup on the internet finds it.
//! Every verb takes `--local`: no relay and no lookup. Then use the link that the
//! running program printed, as an id leads only to where the device was when the
//! two paired. If a `send` breaks off, run the same command again: it goes on where
//! it was, once the holder saw that the old connection is gone.
//!
//! Two answers, which an app should show apart:
//!
//! - `placement` is the holder's copy: `reserved`, `standby`, `held`, `gone` and
//!   the others of [`HoldState`]. `unconfirmed` there: the holder may have it.
//! - `outcome` is the recipient's file. `saved` and `declined` come from the
//!   recipient alone. `open`: no result yet. `unconfirmed`: the answer to a direct
//!   send was lost, or the holder had the file and then lost it or its time was
//!   over, so it may have arrived.
//!
//! The sender may go offline once `may_disconnect` is true. A holder can still
//! lose the file: keep the original until the outcome is `saved`.

use std::error::Error as StdError;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::SecretKey;
use n0_future::boxed::BoxFuture;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use peerdrop::v2::capability::X_PEERDROP_HOLD;
use peerdrop::v2::hold::{
    HeldOffer, HoldAnswer, HoldPlacement, HoldRequest, HoldRoom, HoldState, HolderChoice, Outcome,
    Snapshot, StrangerLimits, seal,
};
use peerdrop::v2::{self, PauseReason, Persistent};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Cancel, Canceller, Event, Events, Folder, FolderOptions, Host, Incoming, Node,
    NodeOptions, Outgoing, ReceiveReport, SendEnd, SendOptions,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

type Res<T> = Result<T, Box<dyn StdError + Send + Sync>>;

const SOON: Duration = Duration::from_secs(20);
/// How often a sender renews a copy on standby. The holder waits for 60 s.
const RENEW: Duration = Duration::from_secs(20);
/// How long the holder keeps a file.
const WEEK_MS: u64 = 7 * 86_400_000;
/// The largest file that a permission of `choose` covers.
const LARGEST: u64 = 1 << 40;

enum Role {
    Holder,
    /// The sender that waits for its permission.
    Giver(String),
    Recipient {
        yes: bool,
    },
    Sender,
}

struct App {
    state: Arc<State>,
    key: SecretKey,
    inbox: PathBuf,
    role: Role,
    /// One question at a time.
    asking: Arc<Mutex<()>>,
    /// The sender has its permission.
    given: Arc<Notify>,
}

/// One line of output.
fn say(mut line: Value) {
    line["experiment"] = X_PEERDROP_HOLD.into();
    println!("{line}");
}

fn profile() -> Profile {
    Profile {
        app: "hold example".into(),
        device_name: "the example".into(),
        ..Profile::default()
    }
}

impl App {
    fn me(&self) -> String {
        self.key.public().to_string()
    }

    /// Takes a file only after a person said yes to it, once.
    fn take(
        &self,
        sender: &str,
        delivery_id: &str,
        offer: Value,
        accepted_before: bool,
    ) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let Role::Recipient { yes } = self.role else {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        };
        let folder = Folder::open(&self.inbox, FolderOptions::default());
        let to = folder.map(|folder| folder.delivery(sender, delivery_id));
        let turn = self.asking.clone();
        let offered = Arc::new(());
        let still = Arc::downgrade(&offered);
        // A task of its own goes on when the other side gives up. So a late answer
        // belongs to the question that it was typed for, and not to the next one.
        let asked = tokio::spawn(async move {
            let _turn = turn.lock().await;
            // It gave up before its turn, and may be back in a later question.
            if still.strong_count() == 0 {
                return Err(DeclineReason::Busy);
            }
            say(offer);
            if yes || accepted_before {
                return Ok(());
            }
            let answer = tokio::task::spawn_blocking(|| {
                eprint!("Save it? yes or no: ");
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map(|_| line)
            });
            match answer
                .await
                .ok()
                .and_then(Result::ok)
                .as_deref()
                .map(str::trim)
            {
                Some("yes") => Ok(()),
                // Final: the sender hears it, and the copy goes.
                Some("no") => Err(DeclineReason::UserDeclined),
                // Not now.
                _ => Err(DeclineReason::Busy),
            }
        });
        Box::pin(async move {
            let _offered = offered;
            asked.await.map_err(|_| DeclineReason::Busy)??;
            let to = to.map_err(|_| DeclineReason::StorageFull)?;
            Ok(Accepted::new(Box::new(to), Cancel::never()))
        })
    }
}

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, peer: &str, _: bool) -> Option<Profile> {
        // It hides from everybody else.
        let paired = self.state.paired(peer).ok().flatten();
        paired.map(|_| profile())
    }

    /// The person turned it on by starting this example.
    fn experiments(&self) -> Vec<String> {
        vec![X_PEERDROP_HOLD.into()]
    }

    fn keeps(&self, peer: &str) -> bool {
        self.state.paired(peer).ok().flatten().is_some()
    }

    fn connected(&self, session: Persistent) {
        let peer = session.negotiated().peer().to_string();
        match &self.role {
            Role::Holder => {
                tokio::spawn(bring(self.state.clone(), session, peer));
            }
            Role::Giver(sender) if *sender == peer => {
                let (state, key) = (self.state.clone(), self.key.clone());
                let given = self.given.clone();
                tokio::spawn(async move {
                    match session.settle_holding(&state, &key).await {
                        Ok(true) => {
                            session.end().await;
                            given.notify_one();
                        }
                        other => eprintln!("the sender did not take the permission: {other:?}"),
                    }
                });
            }
            _ => {}
        }
    }

    /// The holder. The library made its own checks, and counts the room again.
    fn hold(&self, request: HoldRequest) -> BoxFuture<HoldAnswer> {
        let known = request.known && matches!(self.role, Role::Holder);
        Box::pin(async move {
            match known {
                true => HoldAnswer::Allow {
                    expires_at_ms: None,
                },
                false => HoldAnswer::Denied,
            }
        })
    }

    fn hold_free(&self) -> Option<u64> {
        self.state.hold_free()
    }

    /// The recipient: a holder brings a file.
    fn held(&self, offer: HeldOffer) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let shown = json!({
            "offer": offer.item.path, "size": offer.item.size,
            "sender": offer.sender, "holder": offer.holder,
        });
        let before = offer.accepted_before;
        self.take(&offer.sender, &offer.delivery_id, shown, before)
    }

    /// The recipient: the sender brings a file itself.
    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        if offer.paired.is_none() {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let files: Vec<_> = offer.items.iter().map(|item| &item.path).collect();
        let size: u64 = offer.items.iter().filter_map(|item| item.size).sum();
        let shown = json!({ "offer": files, "size": size, "sender": offer.peer, "holder": null });
        self.take(&offer.peer, &offer.delivery_id, shown, false)
    }

    /// To sign how a held file ended.
    fn hold_key(&self) -> Option<SecretKey> {
        matches!(self.role, Role::Recipient { .. }).then(|| self.key.clone())
    }

    fn received(&self, report: ReceiveReport) {
        let files: Vec<_> = report.items.iter().map(|item| &item.path).collect();
        say(json!({ "received": report.arrived(), "files": files, "sender": report.peer }));
    }
}

/// The holder: brings `to` what it holds for them, as long as they are connected.
async fn bring(state: Arc<State>, session: Persistent, to: String) {
    let least = Duration::from_secs(2);
    let mut wait = least;
    loop {
        let mut failed = false;
        for (sender, hold_id) in state.held_for(&to).unwrap_or_default() {
            match session.deliver_hold(&state, &sender, &hold_id).await {
                Ok(Some(outcome)) => {
                    let outcome = match outcome {
                        Outcome::Saved => "saved",
                        Outcome::Declined => "declined",
                        _ => "open",
                    };
                    say(json!({ "hold_id": hold_id, "outcome": outcome }));
                }
                _ => failed = true,
            }
        }
        wait = match failed {
            true => (wait * 2).min(Duration::from_secs(60)),
            false => least,
        };
        tokio::select! {
            () = session.closed() => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// A paired device by its id, and its link if the person gave that.
type Known = (String, Option<Link>);

/// The device that a person named by its link or its id. Only one that is paired:
/// a link proves nothing about whose it is, so its key has to be one that we know.
fn known(state: &State, text: &str) -> Res<Known> {
    let link = v2::link::parse(text).ok();
    let peer = link.as_ref().map_or(text, |link| &link.peer).to_owned();
    if state.paired(&peer)?.is_none() {
        let what = "this link or id belongs to no device that is paired with this one, so nothing \
                    was sent. Pair the two first, with examples/pair.rs and the same HOME";
        return Err(what.into());
    }
    Ok((peer, link))
}

/// Connects to a device that [`known`] let through. The transport proves that the
/// other side has its key. [`v2::Session::keep`] ends what is sent if the two are
/// unpaired meanwhile, also where a link led there.
async fn connect(node: &Node, app: &Arc<App>, (peer, link): &Known) -> Res<Persistent> {
    let (me, lists) = (profile(), &[X_PEERDROP_HOLD]);
    let session = match link {
        Some(link) => node.connect_v2_with(link, SOON, Some(&me), lists).await?,
        None => {
            let session = node.connect_paired_with(&app.state, peer, SOON, Some(&me), lists);
            session.await?
        }
    };
    if !session.negotiated().has(X_PEERDROP_HOLD) {
        session.close();
        return Err("the other device did not turn x-peerdrop-hold on".into());
    }
    Ok(session.keep(app.clone())?)
}

/// What the sender remembers of one file besides the library's record.
#[derive(Serialize, Deserialize)]
struct Job {
    hold_id: String,
    /// How the direct attempt ended, as `outcome` says it.
    direct: Option<String>,
}

/// The jobs of a sender, by delivery.
struct Jobs(PathBuf);

impl Jobs {
    fn read(&self, delivery_id: &str) -> Option<Job> {
        let text = std::fs::read(self.0.join(delivery_id)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// Whole or not at all, as a lost note would place a second copy.
    fn write(&self, delivery_id: &str, hold_id: &str, direct: Option<&str>) -> Res<()> {
        let job = Job {
            hold_id: hold_id.to_owned(),
            direct: direct.map(str::to_owned),
        };
        std::fs::create_dir_all(&self.0)?;
        let new = self.0.join(format!("{delivery_id}.new"));
        let mut file = File::create(&new)?;
        file.write_all(&serde_json::to_vec(&job)?)?;
        file.sync_all()?;
        Ok(std::fs::rename(new, self.0.join(delivery_id))?)
    }

    /// How the direct attempt for this placement ended.
    fn direct(&self, hold_id: &str) -> Option<String> {
        let files = std::fs::read_dir(&self.0).ok()?.flatten();
        let mut jobs = files.filter_map(|file| self.read(file.file_name().to_str()?));
        jobs.find(|job| job.hold_id == hold_id)?.direct
    }
}

/// How the recipient's file ended, as far as the sender knows.
fn outcome(state: HoldState, direct: Option<&str>) -> &'static str {
    match (state, direct) {
        (HoldState::Saved, _) | (_, Some("saved")) => "saved",
        (HoldState::Declined, _) | (_, Some("declined")) => "declined",
        // Not `Expired`: then the holder never had the whole file.
        (HoldState::Unconfirmed, _) | (_, Some("unconfirmed")) => "unconfirmed",
        _ => "open",
    }
}

/// §11.11: only a `held` or `standby` of the holder lets the sender go. So does
/// a result, after which there is nothing left to do.
fn may_disconnect(state: HoldState, outcome: &str) -> bool {
    matches!(state, HoldState::Held | HoldState::Standby) || matches!(outcome, "saved" | "declined")
}

/// Prints one placement, and says whether the sender may go offline.
fn report(jobs: &Jobs, placement: &HoldPlacement) -> bool {
    let word = match serde_json::to_value(placement.state) {
        Ok(Value::Object(fields)) => fields.keys().next().cloned().map(Value::String),
        other => other.ok(),
    };
    let outcome = outcome(placement.state, jobs.direct(&placement.hold_id).as_deref());
    let may = may_disconnect(placement.state, outcome);
    say(json!({
        "hold_id": placement.hold_id,
        "holder": placement.holder,
        "recipient": placement.recipient,
        "placement": word,
        "outcome": outcome,
        "may_disconnect": may,
    }));
    may
}

fn find(state: &State, hold_id: &str) -> Res<Option<HoldPlacement>> {
    let mut all = state.hold_placements()?.into_iter();
    Ok(all.find(|placement| placement.hold_id == hold_id))
}

/// One file to send, whichever way it goes.
struct Parcel {
    outgoing: Outgoing,
    /// The same file as the recipient sees it in the sealed copy. The two have to
    /// agree, or the recipient takes them for different files.
    item: seal::Item,
}

impl Parcel {
    fn of(file: &Path, recipient: &str) -> Res<Self> {
        let mut found = v2::from_paths(&[file.to_owned()])?.items;
        let one = found.len() == 1 && file.is_file();
        let outgoing = found.pop().filter(|_| one).ok_or("send one file")?;
        let name = outgoing.item.path.clone().ok_or("a file without a name")?;
        // The same for every attempt at this file, and new once it changed.
        let whole = json!([recipient, file.canonicalize()?, outgoing.item.identity()]);
        let hash = blake3::hash(whole.to_string().as_bytes()).to_hex();
        let item = seal::Item {
            delivery_id: hash[..32].to_owned(),
            item_id: outgoing.item.id.clone(),
            name,
            modified_ms: outgoing.item.modified_ms,
        };
        Ok(Self { outgoing, item })
    }
}

/// Offers the file to the recipient itself. `copy` is paused once they take it or
/// say no: a file that they refused must not go on to the holder.
async fn offer(at: Res<Persistent>, parcel: &Parcel, copy: &Canceller) -> &'static str {
    let at = match at {
        Ok(at) => at,
        Err(error) => {
            eprintln!("the recipient can't be reached: {error}");
            return "open";
        }
    };
    let taken = copy.clone();
    let options = SendOptions {
        delivery_id: Some(parcel.item.delivery_id.clone()),
        events: Events::new(move |event| {
            // Not a cancel, after which the holder would delete what it has.
            if matches!(event, Event::Accepted) {
                taken.pause(PauseReason::UserPaused);
            }
        }),
        ..SendOptions::default()
    };
    let sent = at.send(vec![parcel.outgoing.clone()], None, options).await;
    let ended = match sent {
        Ok(sent) if sent.arrived() => "saved",
        Ok(sent) if sent.declined == Some(DeclineReason::UserDeclined) => "declined",
        Ok(sent) if sent.items.iter().any(|i| i.end == SendEnd::Unconfirmed) => "unconfirmed",
        _ => "open",
    };
    // Also after a `saved` that needed no bytes, as the recipient had the file.
    if matches!(ended, "saved" | "declined") {
        copy.pause(PauseReason::UserPaused);
    }
    at.end().await;
    ended
}

/// The sender: hands a copy to the holder. With `direct` it tries the recipient
/// itself meanwhile, and the holder keeps its copy on standby.
async fn send(node: &Node, app: &Arc<App>, jobs: &Jobs, args: [&str; 3], direct: bool) -> Res<()> {
    let [file, holder, recipient] = args;
    let (state, me) = (&app.state, app.me());
    let holder = known(state, holder)?;
    let there = known(state, recipient)?;
    let recipient = &there.0;
    let parcel = Parcel::of(Path::new(file), recipient)?;
    let delivery = &parcel.item.delivery_id;
    let snapshot = Snapshot {
        // shortcut: nobody may change the file until it is held. The time and the
        // size show most changes. An app takes a copy or a snapshot of its disk.
        version: delivery,
        item: &parcel.item,
        file: &mut File::open(file)?,
    };

    let job = jobs.read(delivery);
    let before = match &job {
        Some(job) => find(state, &job.hold_id)?,
        None => None,
    };
    // Of an earlier try. An unconfirmed one stays that until the recipient says more.
    let tried = job.and_then(|job| job.direct);
    let id = match before {
        Some(p) if matches!(outcome(p.state, tried.as_deref()), "saved" | "declined") => {
            report(jobs, &p);
            return Ok(());
        }
        Some(p) if p.state == HoldState::Unconfirmed => {
            report(jobs, &p);
            let what = "the file may have arrived, so nothing was sent again. Run `status` with the \
                        recipient or the holder. To send it again all the same, `stop` it \
                        first, with the holder";
            return Err(what.into());
        }
        // The holder has nothing of these any more, or never had all of it.
        Some(p)
            if !matches!(
                p.state,
                HoldState::Denied | HoldState::Expired | HoldState::Gone | HoldState::Withdrawn
            ) =>
        {
            if p.holder != holder.0 {
                return Err("another holder has this file. Stop that one first".into());
            }
            p.hold_id
        }
        _ => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
            let ends = u64::try_from(now)? + WEEK_MS;
            let placed = state.place_hold_file(&me, &holder.0, recipient, &snapshot, ends)?;
            let none = "the recipient did not let this device use that holder. Run `choose` there \
                        and `meet` here";
            let hold_id = placed.ok_or(none)?.hold_id;
            jobs.write(delivery, &hold_id, tried.as_deref())?;
            hold_id
        }
    };

    let at_holder = connect(node, app, &holder).await?;
    let mut ended = "open";
    if direct {
        let (copy, over) = (Canceller::default(), Notify::new());
        let keep = async {
            let upload = at_holder.upload_hold(state, &app.key, &id, &snapshot, true, copy.token());
            let mut said = upload.await;
            loop {
                if let Err(error) = &said {
                    eprintln!("the holder: {error}");
                }
                if let Ok(Some(placement)) = &said {
                    report(jobs, placement);
                }
                tokio::select! {
                    () = over.notified() => return,
                    () = tokio::time::sleep(RENEW) => {}
                }
                said = at_holder.commit_hold(state, &id, true).await;
            }
        };
        let offer = async {
            let ended = offer(connect(node, app, &there).await, &parcel, &copy).await;
            over.notify_one();
            ended
        };
        ((), ended) = tokio::join!(keep, offer);
        let direct = match ended {
            "open" => tried.as_deref(),
            ended => Some(ended),
        };
        // Before the note, after which nobody would stop the copy any more.
        if matches!(ended, "saved" | "declined") {
            state.stop_hold(&id)?;
        }
        jobs.write(delivery, &id, direct)?;
    }
    let said = if matches!(ended, "saved" | "declined") {
        at_holder.settle_hold(state, &id).await
    } else {
        let never = Cancel::never();
        let upload = at_holder.upload_hold(state, &app.key, &id, &snapshot, false, never);
        upload.await
    };
    if let Err(error) = said {
        eprintln!("the holder: {error}");
    }
    let may = report(jobs, &find(state, &id)?.ok_or("the placement is gone")?);
    at_holder.end().await;
    match may {
        true => Ok(()),
        false => Err("the holder does not have the file yet. Run the same command again".into()),
    }
}

/// The sender: asks the holder or the recipient `there` about its files, or about
/// the one with this id.
async fn settle(node: &Node, app: &Arc<App>, there: &str, only: Option<&str>) -> Res<()> {
    let there = known(&app.state, there)?;
    let at = connect(node, app, &there).await?;
    for placement in app.state.hold_placements()? {
        let id = &placement.hold_id;
        if only.is_some_and(|only| only != id) {
            continue;
        }
        if placement.holder == there.0 {
            at.settle_hold(&app.state, id).await?;
        } else if placement.recipient == there.0 {
            at.hold_result(&app.state, id).await?;
        }
    }
    at.end().await;
    Ok(())
}

/// Never the home of the `peerdrop` command, which knows nothing of this.
fn home(text: &str) -> Res<PathBuf> {
    let of_the_command = |path: &Path| {
        let mut names = path.components().map(|c| c.as_os_str().to_string_lossy());
        names.any(|name| name.eq_ignore_ascii_case(".peerdrop"))
    };
    let path = std::path::absolute(text)?;
    if of_the_command(&path) || path.canonicalize().is_ok_and(|real| of_the_command(&real)) {
        return Err("HOME must not be in ~/.peerdrop, which is the home of `peerdrop`".into());
    }
    Ok(path)
}

/// The identity that `examples/pair.rs` made.
fn key(home: &Path) -> Res<SecretKey> {
    let bytes = std::fs::read(home.join("key"));
    let bytes =
        bytes.map_err(|_| "no key in HOME: pair the devices first, with examples/pair.rs")?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| "HOME/key is not a key")?;
    Ok(SecretKey::from_bytes(&bytes))
}

#[tokio::main]
async fn main() -> ExitCode {
    // Not on the main thread, whose stack is too small for a debug build on Windows.
    match tokio::spawn(run()).await.expect("no panic") {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Res<()> {
    let usage = "see the top of examples/hold.rs";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, args): (Vec<_>, Vec<_>) = args.iter().partition(|arg| arg.starts_with("--"));
    let args: Vec<&str> = args.into_iter().map(String::as_str).collect();
    let [at, verb, rest @ ..] = &args[..] else {
        return Err(usage.into());
    };
    let (mut local, mut yes, mut direct) = (false, false, false);
    for flag in flags {
        match (flag.as_str(), *verb) {
            ("--local", _) => local = true,
            ("--yes", "receive") => yes = true,
            ("--direct", "send") => direct = true,
            _ => return Err(usage.into()),
        }
    }
    let home = home(at)?;
    let key = key(&home)?;
    let state = Arc::new(State::new(Files::open(home.join("state"))?));
    let jobs = Jobs(home.join("holds"));
    let role = match (*verb, rest) {
        ("keep", [_]) => Role::Holder,
        ("choose", [sender, _]) => Role::Giver(known(&state, sender)?.0),
        ("receive", [_]) => Role::Recipient { yes },
        _ => Role::Sender,
    };
    let app = Arc::new(App {
        state: state.clone(),
        key: key.clone(),
        inbox: home.join("in"),
        role,
        asking: Arc::default(),
        given: Arc::default(),
    });
    let node = Node::start(NodeOptions {
        key: Some(key.to_bytes()),
        internet: !local,
        ..NodeOptions::default()
    })
    .await?;
    let link = async {
        let link = node.link(Mode::Push, None).await;
        say(json!({ "id": node.id(), "link": v2::link::expose(&link) }));
    };
    match (*verb, rest) {
        ("keep", [most]) => {
            state.open_hold_room(Some(HoldRoom {
                max_bytes: most.parse()?,
                max_placements: 100,
                strangers_max_bytes: None,
                strangers: StrangerLimits::default(),
            }))?;
            link.await;
            node.serve(app).await;
        }
        ("choose", [sender, holder]) => {
            let (sender, holder) = (known(&state, sender)?.0, known(&state, holder)?.0);
            let choice = HolderChoice {
                holders: vec![holder],
                any: false,
                max_sealed_bytes: LARGEST,
                ends_ms: None,
            };
            state.choose_holders(&node.id(), &sender, Some(choice))?;
            link.await;
            tokio::select! {
                () = node.serve(app.clone()) => {}
                () = app.given.notified() => {}
            }
            say(json!({ "given_to": sender }));
        }
        ("meet", [recipient]) => {
            let there = known(&state, recipient)?;
            let session = connect(&node, &app, &there).await?;
            // The recipient ends it once this device has the permission.
            let _ = tokio::time::timeout(SOON, session.closed()).await;
            let holders = state.hold_permissions(&there.0)?;
            let holders: Vec<_> = holders.iter().map(|(_, p)| &p.holder).collect();
            say(json!({ "recipient": there.0, "holders": holders }));
        }
        ("send", &[file, holder, recipient]) => {
            send(&node, &app, &jobs, [file, holder, recipient], direct).await?;
        }
        ("receive", [holder]) => {
            let holder = known(&state, holder)?;
            let pick_up = async {
                loop {
                    match connect(&node, &app, &holder).await {
                        Ok(session) => session.closed().await,
                        Err(error) => eprintln!("the holder can't be reached: {error}"),
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            };
            link.await;
            tokio::select! {
                () = node.serve(app.clone()) => {}
                () = pick_up => {}
            }
        }
        ("status", asked @ ([] | [_])) => {
            if let [there] = asked {
                settle(&node, &app, there, None).await?;
            }
            for placement in state.hold_placements()? {
                report(&jobs, &placement);
            }
        }
        ("stop", [hold_id, asked @ ..]) if asked.len() < 2 => {
            if let [holder] = asked {
                known(&state, holder)?;
            }
            if !state.stop_hold(hold_id)? {
                return Err("nothing to stop with this id".into());
            }
            // It says `stopping` until the holder heard it, now or later.
            if let [holder] = asked
                && let Err(error) = settle(&node, &app, holder, Some(hold_id)).await
            {
                eprintln!("the holder: {error}");
            }
            report(&jobs, &find(&state, hold_id)?.ok_or("no such placement")?);
        }
        _ => return Err(usage.into()),
    }
    node.close().await;
    Ok(())
}
