//! `grant`: one paired device leaves files in one folder without a question.
//! An experiment that nobody has reviewed. The rules are in
//! docs/protocol/extensions/receive-grants.md.

use std::path::{Path, PathBuf};

use peerdrop::state::State;
use peerdrop::v2::fingerprint;
use peerdrop::v2::grants::{
    GrantError, GrantStatus, NewGrant, ReceiveLimits, Refusal, Routes, Until, WhyAsked,
};
use serde_json::{Value, json};

use crate::home::{Home, now_ms};
use crate::pair::find;
use crate::reply::{APPROVAL, Exit, Reply, Result, unreadable, wire_name};
use crate::tokens::{Expiry, expiry};

const SETTINGS_LOST: &str = "grant_settings_lost";
const DAYS_90_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const ANYWHERE_RISKS: [&str; 4] = [
    "A lost, stolen or taken-over phone can put files on this computer from anywhere.",
    "This receiver can be found and reached from outside your network.",
    "A relay may carry the files. It cannot read them, but it sees sizes, times and addresses.",
    "Large files can arrive on a metered connection and cost you money.",
];

#[derive(Debug, clap::Subcommand)]
pub enum GrantCommand {
    /// Let one paired device leave files in one folder without a question
    ///
    /// It works on the local network by default, while `serve --experimental-grants` runs.
    /// Without --approved it changes nothing, and shows what it would allow. A
    /// grant that the device has is replaced.
    ///
    /// Example: peerdrop grant add laptop --into ./from-laptop --expires 30d --experimental-grants
    Add(AddArgs),
    /// Show who may leave files without a question
    ///
    /// Also where, until when, and how much they did.
    ///
    /// Example: peerdrop grant list
    List,
    /// End the grant of a device, and what runs under it
    ///
    /// Example: peerdrop grant revoke laptop
    Revoke {
        /// The device's id or name from `grant list`
        device: String,
    },
    /// Ask about every offer again, until `grant resume`
    ///
    /// What runs under a grant stops.
    ///
    /// Example: peerdrop grant pause
    Pause,
    /// Let paused grants count again
    ///
    /// Without --approved it changes nothing, and shows who could leave files.
    ///
    /// Example: peerdrop grant resume
    Resume {
        /// The user saw what this allows, and said yes
        #[arg(long)]
        approved: bool,
    },
}

#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// The device's id or name from `pair list`
    device: String,
    /// The folder that it may leave files in. It has to exist. Choose one that
    /// nothing runs files from
    #[arg(long, value_name = "FOLDER")]
    into: PathBuf,
    /// When it ends, for example 7d or 30d, or `never`: until you revoke it
    #[arg(long, value_parser = expiry, value_name = "TIME")]
    expires: Expiry,
    /// Allow this device from anywhere. Read the four risks to the user and
    /// wait for their explicit yes. A local grant's approval does not count
    #[arg(long)]
    from_anywhere: bool,
    /// The most items in one delivery [default: 500]
    #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u64).range(1..))]
    files: Option<u64>,
    /// The most bytes of one file [default: 10000000000]
    #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u64).range(1..))]
    file_bytes: Option<u64>,
    /// The most deliveries in any 24 hours [default: 20]
    #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u64).range(1..))]
    daily_deliveries: Option<u64>,
    /// The most bytes in any 24 hours [default: 20000000000]
    #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u64).range(1..))]
    daily_bytes: Option<u64>,
    /// The most deliveries at the same time [default: 4]
    #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u64).range(1..))]
    at_once: Option<u64>,
    /// The user saw what this allows, and said yes
    #[arg(long)]
    approved: bool,
    /// An experiment that nobody has reviewed: let a device write here unasked
    #[arg(long, required = true)]
    experimental_grants: bool,
}

pub fn run(home: &Home, command: GrantCommand) -> Result<Reply> {
    let state = home.state()?;
    match command {
        GrantCommand::Add(args) => add(home, &state, args),
        GrantCommand::List => list(home, &state),
        GrantCommand::Revoke { device } => {
            // Resolve names as in add. A full id works even if the pairing is unreadable.
            let known = state
                .peers()
                .map_err(Reply::from)
                .and_then(|peers| find(&peers, &device).map(|paired| paired.peer.clone()));
            let peer = known.or_else(|error| {
                device
                    .parse::<iroh::EndpointId>()
                    .map(|id| id.to_string())
                    .map_err(|_| error)
            })?;
            let revoked = state.revoke_receiving(&peer);
            let revoked = revoked.map_err(|e| unchanged(e, "the grant still stands"))?;
            Ok(Reply::ok(json!({ "peer": peer, "revoked": revoked })))
        }
        GrantCommand::Pause => {
            let lost = state.pause_grants(true);
            let lost = lost.map_err(|e| unchanged(e, "grants still count"))?;
            // Settings that were lost start without it. `resume` needs it, and
            // tries again.
            let _ = protect(home, &state);
            let reply = Reply::ok(json!({ "paused": true }));
            Ok(told_of_loss(reply, lost).next_with("peerdrop grant resume", &[APPROVAL]))
        }
        GrantCommand::Resume { approved } => resume(home, &state, approved),
    }
}

/// An error that says what holds now, if another program kept the lock.
fn unchanged(error: peerdrop::state::StateError, still: &str) -> Reply {
    let locked = error.is_locked();
    let reply = Reply::from(error);
    if !locked {
        return reply;
    }
    let message = format!("another program holds the lock of this home, so {still}; try again");
    reply.with("message", message)
}

fn told_of_loss(reply: Reply, lost: bool) -> Reply {
    match lost {
        true => reply.warn(SETTINGS_LOST, json!({})),
        false => reply,
    }
}

/// No grant may reach this home: the library knows only of the folder with the
/// state, and the identity key is beside it. Fails if the settings are lost.
fn protect(home: &Home, state: &State) -> Result<()> {
    let lost = |_| {
        let message = "the settings of all grants cannot be read, and a pause may be lost with \
                       them. Nothing counts until the user pauses grants or turns them on";
        Reply::fail(Exit::Failed, SETTINGS_LOST, message)
            .next("peerdrop grant pause")
            .next_with("peerdrop grant resume", &[APPROVAL])
    };
    let own = home.folder().canonicalize()?;
    if !state.grant_settings().map_err(lost)?.avoid.contains(&own) {
        state.change_grant_settings(|all| all.avoid.push(own))?;
    }
    Ok(())
}

/// Before `serve` uses any grant. One whose settings are lost covers nothing.
pub fn prepare(home: &Home, state: &State) -> Result<()> {
    if state.receive_grants()?.is_empty() {
        return Ok(());
    }
    match protect(home, state) {
        Err(reply) if reply.reason() != Some(SETTINGS_LOST) => Err(reply),
        _ => Ok(()),
    }
}

fn add(home: &Home, state: &State, args: AddArgs) -> Result<Reply> {
    let peers = state.peers()?;
    let device = find(&peers, &args.device)?;
    let not_paired = || {
        let message = "this device is not paired now, so it can get no grant";
        Reply::fail(Exit::Failed, "not_paired", message).with("peer", device.peer.clone())
    };
    if state.paired(&device.peer)?.is_none() {
        return Err(not_paired());
    }
    let into = args.into.canonicalize();
    let into = into.map_err(|error| unreadable(&args.into, &error))?;
    let end = args.expires.0;
    let end = end.map(|time| now_ms().saturating_add(time.as_millis() as u64));
    let usual = ReceiveLimits::default();
    let limits = ReceiveLimits {
        files: args.files.unwrap_or(usual.files),
        file_size: args.file_bytes.unwrap_or(usual.file_size),
        daily_deliveries: args.daily_deliveries.unwrap_or(usual.daily_deliveries),
        daily_bytes: args.daily_bytes.unwrap_or(usual.daily_bytes),
        at_once: args.at_once.unwrap_or(usual.at_once),
    };
    let before = state.receive_grants()?;
    let before = before.iter().find(|grant| grant.peer == device.peer);
    let routes = if args.from_anywhere {
        Routes::Anywhere
    } else {
        Routes::Local
    };
    let mut allows = json!({
        "peer": device.peer,
        "label": device.label,
        "fingerprint": shown_as(&device.peer),
        "into": shown(&into),
        "routes": routes,
        "expires_ms": end,
        "limits": in_words(&limits),
        "replaces": before.map(|grant| describe(state, grant)),
    });
    if args.from_anywhere {
        allows["risks"] = json!(ANYWHERE_RISKS);
    }
    let theirs = ["label", "replaces.label"];
    if !args.approved {
        let message = "nothing was changed. This would let the device write into the folder \
                       without a question each time. It is an experiment that nobody has \
                       reviewed. Show the user these fields, and add --approved only if they say \
                       yes";
        let reply = Reply::new(Exit::Failed, allows)
            .with("reason", "approval_first")
            .with("message", message)
            .untrusted(&theirs);
        // The time as it was given: `expires_ms` moves on until the yes.
        let asked = args
            .expires
            .0
            .map_or("never".to_owned(), |time| format!("{}s", time.as_secs()));
        let numbers = [
            ("--files", limits.files),
            ("--file-bytes", limits.file_size),
            ("--daily-deliveries", limits.daily_deliveries),
            ("--daily-bytes", limits.daily_bytes),
            ("--at-once", limits.at_once),
        ];
        let mut again = vec!["peerdrop".to_owned(), "grant".into(), "add".into()];
        again.extend([device.peer.clone(), "--into".into(), shown(&into)]);
        again.extend(["--expires".into(), asked]);
        for (option, number) in numbers {
            again.extend([option.to_owned(), number.to_string()]);
        }
        if args.from_anywhere {
            again.push("--from-anywhere".into());
        }
        again.extend(["--approved".into(), "--experimental-grants".into()]);
        return Err(reply.next_args(&again, &[APPROVAL]));
    }
    protect(home, state)?;
    let new = NewGrant {
        peer: device.peer.clone(),
        folder: into,
        until: end.map_or(Until::TURNED_OFF, Until::Ms),
        limits,
    };
    state
        .grant_receiving_on(&new, routes)
        .map_err(|error| match error {
            GrantError::NotPaired => not_paired(),
            GrantError::Refused(why) => {
                let message = format!("a grant may not reach this folder: {why}");
                Reply::fail(Exit::Failed, "folder_refused", message)
                    .with("file", shown(&new.folder))
                    .with("why", refused_as(why))
            }
            GrantError::Folder(error) => unreadable(&new.folder, &error),
            GrantError::State(error) => unchanged(error, "nothing was changed"),
            error => Reply::fail(Exit::Failed, "failed", error.to_string()),
        })?;
    let paused = state.grant_settings().ok().map(|all| all.paused);
    let reply = Reply::ok(allows)
        .with("paused", json!(paused))
        .untrusted(&theirs);
    Ok(told_if_off(home, told_of_loss(reply, paused.is_none())))
}

fn list(home: &Home, state: &State) -> Result<Reply> {
    let all = state.receive_grants()?;
    let settings = state.grant_settings().ok();
    let lines: Vec<_> = all.iter().map(|grant| describe(state, grant)).collect();
    let reply = json!({ "paused": settings.as_ref().map(|all| all.paused), "grants": lines });
    let reply = told_of_loss(Reply::ok(reply), settings.is_none());
    let reply = reply.untrusted(&["grants[].label"]);
    Ok(if all.is_empty() {
        reply
    } else {
        told_if_off(home, reply)
    })
}

/// Otherwise `active` says more than is so.
fn told_if_off(home: &Home, reply: Reply) -> Reply {
    match home.serving() {
        Ok(Some(serving)) if serving.grants => reply,
        Ok(running) => reply.warn("grants_off", json!({ "serving": running.is_some() })),
        Err(_) => reply.warn("grant_receiver_unknown", json!({})),
    }
}

fn resume(home: &Home, state: &State, approved: bool) -> Result<Reply> {
    let settings = state.grant_settings();
    let lost = settings.is_err();
    if settings.is_ok_and(|all| !all.paused) {
        return Ok(Reply::ok(json!({ "paused": false })));
    }
    if !approved {
        let could = state.receive_grants()?;
        // A folder can return and a clock can catch up without another approval.
        let could: Vec<_> = could
            .iter()
            .filter(|grant| {
                !matches!(
                    grant.not_now,
                    Some(WhyAsked::Revoked | WhyAsked::Ended | WhyAsked::PairingEnded)
                )
            })
            .map(|grant| describe(state, grant))
            .collect();
        let message = match lost {
            true => {
                "nothing was changed. The settings of all grants are lost, so nobody knows \
                 whether they were paused. After this every grant counts again. Ask the user first"
            }
            false => {
                "nothing was changed. After this the devices in `grants` may leave files without \
                 a question again, even if some cannot do so yet. Ask the user first"
            }
        };
        let reply = Reply::fail(Exit::Failed, "approval_first", message);
        let reply = reply.with("grants", could).untrusted(&["grants[].label"]);
        return Err(reply.next_with("peerdrop grant resume --approved", &[APPROVAL]));
    }
    let still = |error| unchanged(error, "grants are still paused");
    if lost {
        // Paused, until no grant can reach this home.
        state.pause_grants(true).map_err(still)?;
    }
    protect(home, state)?;
    state.pause_grants(false).map_err(still)?;
    let reply = told_of_loss(Reply::ok(json!({ "paused": false })), lost);
    Ok(told_if_off(home, reply))
}

/// One grant, for a person's list.
fn describe(state: &State, grant: &GrantStatus) -> Value {
    // A name that cannot be read does not hide the grant.
    let known = state.peer(&grant.peer).ok().flatten();
    let mut line = json!({
        "peer": grant.peer,
        "label": known.map(|peer| peer.label),
        "fingerprint": shown_as(&grant.peer),
        "state": grant.not_now.map_or("active".to_owned(), wire_name),
    });
    if let Some(is) = &grant.details {
        let used = is.last_use_ms.unwrap_or(0).max(is.made_ms);
        line["into"] = shown(&is.folder).into();
        line["routes"] = json!(is.routes);
        line["expires_ms"] = match is.until {
            Until::Ms(end) => end.into(),
            Until::TurnedOff(_) => Value::Null,
        };
        line["made_ms"] = is.made_ms.into();
        line["last_use_ms"] = is.last_use_ms.into();
        line["unused_90_days"] = (now_ms().saturating_sub(used) > DAYS_90_MS).into();
        line["limits"] = in_words(&is.limits);
        line["used"] = json!({ "deliveries": is.deliveries, "bytes": is.bytes });
        line["running"] = is.running.into();
    }
    line
}

/// What `serve` says at each start, so that nobody forgets a grant. `None` if it
/// cannot be told.
pub fn reminder(state: &State) -> Option<Vec<Value>> {
    let all = state.receive_grants().ok()?;
    let lines = all.iter().map(|grant| {
        let all = describe(state, grant);
        let kept = ["peer", "label", "into", "routes", "state", "unused_90_days"];
        kept.map(|field| (field.to_owned(), all[field].clone()))
            .into_iter()
            .collect()
    });
    Some(lines.map(Value::Object).collect())
}

fn in_words(limits: &ReceiveLimits) -> Value {
    json!({
        "files": limits.files,
        "file_bytes": limits.file_size,
        "daily_deliveries": limits.daily_deliveries,
        "daily_bytes": limits.daily_bytes,
        "at_once": limits.at_once,
    })
}

fn shown_as(peer: &str) -> String {
    let id = peer.parse();
    id.map(|id| fingerprint(&id)).unwrap_or_default()
}

/// Windows resolves `C:\a` to `\\?\C:\a`, which is the same folder.
pub fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => plain.to_owned(),
        _ => text,
    }
}

fn refused_as(why: Refusal) -> &'static str {
    match why {
        Refusal::Root => "root",
        Refusal::Home => "home",
        Refusal::NoHome => "no_home",
        Refusal::State => "state",
        Refusal::Settings => "settings",
        Refusal::NoIdentity => "no_identity",
        _ => "other",
    }
}
