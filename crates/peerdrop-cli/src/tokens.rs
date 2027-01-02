//! Tokens: what other programs may do here.

use std::path::PathBuf;
use std::time::Duration;

use peerdrop::link::{Link, Mode};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::capability::X_EXEC_MODE;
use serde_json::{Value, json};

use crate::home::{Home, now_ms, write_secret};
use crate::links::{RELAY_LEFT_OUT, write_link};
use crate::reply::{Exit, Reply, Result, unreadable};
use crate::transfer::Protocol;

#[derive(Debug, clap::Subcommand)]
pub enum TokenCommand {
    /// Allow one thing, and write the link that allows it to a file. Whoever
    /// holds the link can do it, so hand the file over privately
    ///
    /// Example: peerdrop token create --into ./reports --uses 1 --link-file reports.link
    Create(CreateArgs),
    /// Show every token, without its secret
    ///
    /// Example: peerdrop token list
    List {
        /// The most tokens to show, newest first by their end
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// End a token at once, with what runs on it
    ///
    /// Example: peerdrop token revoke TOKEN
    Revoke {
        /// The id from `token list`
        #[arg(value_parser = crate::id)]
        id: String,
    },
}

#[derive(Debug, clap::Args)]
#[command(group = clap::ArgGroup::new("grant").required(true))]
pub struct CreateArgs {
    /// Let the holder send files into this folder, and nowhere else
    #[arg(long, value_name = "FOLDER", group = "grant")]
    pub into: Option<PathBuf>,
    /// Let the holder fetch this file or folder, and nothing else
    #[arg(long, value_name = "PATH", group = "grant")]
    pub share: Option<PathBuf>,
    /// Also share this short text. Version 2 brings it as `message.txt`
    #[arg(long, conflicts_with = "into")]
    pub text: Option<String>,
    /// The new file to write the link to
    #[arg(long, value_name = "FILE")]
    pub link_file: PathBuf,
    /// Ask before each transfer; see `pending`
    #[arg(long, conflicts_with = "share")]
    pub ask: bool,
    /// Let files keep their execute bit, so that a script of the holder can run
    /// here. `serve` needs this option too, and so does the sender. An
    /// experiment (x-exec-mode), not on Windows
    #[arg(long, conflicts_with = "share")]
    pub experimental_exec: bool,
    /// When it stops working, for example 30m, 24h or 7d. `never` is allowed
    #[arg(long, default_value = "24h", value_parser = expiry, value_name = "TIME")]
    pub expires: Expiry,
    /// How many transfers it allows. A retry does not count again. No limit if
    /// left out
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub uses: Option<u32>,
    /// The most bytes that all its transfers together may move. A retry does
    /// not count again. No limit if left out
    #[arg(long, value_name = "BYTES")]
    pub max_total_bytes: Option<u64>,
    /// Only for the peer with this id. Not for the `peerdrop` command, which
    /// has a new id for each transfer
    #[arg(long, value_parser = peer, value_name = "PEER_ID", conflicts_with = "first_peer")]
    pub peer: Option<String>,
    /// Only for the first peer that uses it, so that a copy of the link is of
    /// no use then. From the `peerdrop` command that is one transfer and its
    /// retries
    #[arg(long)]
    pub first_peer: bool,
    /// The PeerDrop version of the link: 1 for a program that cannot read links
    /// of version 2
    #[arg(long, default_value = "2", value_parser = crate::transfer::protocol())]
    pub protocol: Protocol,
    /// A note for yourself
    #[arg(long)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Expiry(pub Option<Duration>);

pub fn expiry(text: &str) -> std::result::Result<Expiry, String> {
    if text == "never" {
        return Ok(Expiry(None));
    }
    crate::duration(text).map(|time| Expiry(Some(time)))
}

fn peer(text: &str) -> std::result::Result<String, String> {
    if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(text.to_ascii_lowercase());
    }
    Err("a peer id has 64 characters, from 0 to 9 and a to f".into())
}

pub fn run(home: &Home, command: TokenCommand) -> Result<Reply> {
    match command {
        TokenCommand::Create(args) => create(home, args),
        TokenCommand::List { limit } => {
            let state = home.state()?;
            let mut all = Vec::new();
            for token in state.tokens()? {
                let used = state.uses(&token.id())?;
                let mut line = describe(&token);
                line["used"] = used.into();
                if token.max_total_bytes.is_some() {
                    line["used_bytes"] = state.bytes_used(&token.id())?.into();
                }
                if let Some(peer) = state.holder(&token)? {
                    line["peer"] = peer.into();
                }
                all.push(line);
            }
            // A token that never ends comes before all others.
            all.sort_by_key(|line| {
                std::cmp::Reverse(line["expires_ms"].as_u64().unwrap_or(u64::MAX))
            });
            let count = all.len();
            let reply = Reply::ok(json!({})).cut("tokens", all, limit);
            Ok(match count > limit {
                true => reply.next(format!("peerdrop token list --limit {count}")),
                false => reply,
            })
        }
        TokenCommand::Revoke { id } => {
            let state = home.state()?;
            if state.revoke(&id)? {
                home.take_word("text", &id)?;
                return Ok(Reply::ok(json!({ "id": id, "revoked": true })));
            }
            let none = format!("no token has the id {id}");
            let known = state.tokens()?.into_iter().map(|token| token.id());
            Err(Reply::not_found(none, &id, known).next("peerdrop token list"))
        }
    }
}

fn create(home: &Home, args: CreateArgs) -> Result<Reply> {
    let exec = crate::network::Exec {
        experimental_exec: args.experimental_exec,
    };
    let exec = exec.on()?;
    if exec && args.protocol != Protocol::V2 {
        let message = "--experimental-exec needs PeerDrop 2";
        return Err(Reply::fail(Exit::Usage, "usage", message));
    }
    if let Some(text) = &args.text {
        // Says now what it would say at the first fetch.
        peerdrop::from_text(text)
            .map_err(|e| Reply::fail(Exit::Usage, "too_large", e.to_string()))?;
    }
    let (grant, mode) = match (args.into, args.share) {
        (Some(folder), _) => {
            std::fs::create_dir_all(&folder)?;
            (Grant::Push(text(folder)?), Mode::Push)
        }
        (None, Some(path)) => {
            std::fs::metadata(&path).map_err(|e| unreadable(&path, &e))?;
            (Grant::Pull(text(path)?), Mode::Pull)
        }
        (None, None) => unreachable!("clap asks for one"),
    };
    let policy = if args.ask {
        Policy::Ask
    } else {
        Policy::AutoAccept
    };
    let mut token = Token::new(grant, policy);
    token.label = args.label;
    if exec {
        token.experiments.push(X_EXEC_MODE.into());
    }
    token.max_uses = args.uses;
    token.max_total_bytes = args.max_total_bytes;
    token.allowed_peer = args.peer;
    token.lock_to_first_peer = args.first_peer;
    token.expires_ms = args
        .expires
        .0
        .map(|time| now_ms() + time.as_millis() as u64);
    let serving = home.serving()?;
    let mut link = Link::new(crate::peer_id(&home.key()?), mode);
    link.token = Some(token.secret.clone());
    let running = serving.is_some();
    let relay_left_out = serving.as_ref().is_some_and(|info| info.relay_left_out);
    if let Some(serving) = serving {
        (link.relays, link.addrs) = (serving.relays, serving.addrs);
        link.lan_tcp = serving.lan_tcp;
        if relay_left_out {
            eprintln!("{RELAY_LEFT_OUT}");
        }
    }
    // First the file: a token whose link nobody has is of no use.
    let written = write_link(&link, args.protocol);
    write_secret(&args.link_file, written.as_bytes())?;
    let shared = args
        .text
        .map(|text| home.say_this("text", &token.id(), &text));
    let issued = shared
        .transpose()
        .and_then(|_| Ok(home.state()?.issue(&token)?));
    if let Err(error) = issued {
        let _ = std::fs::remove_file(&args.link_file);
        let _ = home.take_word("text", &token.id());
        return Err(error);
    }
    let file = std::path::absolute(&args.link_file)?;
    let reply =
        Reply::new(Exit::Ok, describe(&token)).with("link_file", file.display().to_string());
    if running {
        return Ok(reply.with_relay_warning(relay_left_out));
    }
    let message = "nobody can use the token until `peerdrop serve` runs; a link made while it \
                   runs also holds this machine's addresses, which peers need without internet";
    let reply = reply
        .with("message", message)
        .warn("not_serving", json!({}));
    Ok(reply.next("peerdrop serve"))
}

/// Everything but the secret.
fn describe(token: &Token) -> Value {
    let mut line = match &token.grant {
        Grant::Push(folder) => json!({ "id": token.id(), "allows": "send", "into": folder }),
        Grant::Pull(path) => json!({ "id": token.id(), "allows": "fetch", "share": path }),
    };
    if token.policy == Policy::Ask {
        line["asks"] = true.into();
    }
    if token.experiments.iter().any(|name| name == X_EXEC_MODE) {
        line["allows_exec"] = true.into();
    }
    if let Some(label) = &token.label {
        line["label"] = label.clone().into();
    }
    if let Some(at) = token.expires_ms {
        line["expires_ms"] = at.into();
        if at <= now_ms() {
            line["expired"] = true.into();
        }
    }
    if let Some(uses) = token.max_uses {
        line["max_uses"] = uses.into();
    }
    if let Some(bytes) = token.max_total_bytes {
        line["max_total_bytes"] = bytes.into();
    }
    if let Some(peer) = &token.allowed_peer {
        line["peer"] = peer.clone().into();
    }
    if token.lock_to_first_peer {
        line["first_peer"] = true.into();
    }
    line
}

/// An absolute path, as text: `serve` may run from another folder.
fn text(path: PathBuf) -> Result<String> {
    let path = std::path::absolute(path)?;
    path.into_os_string()
        .into_string()
        .map_err(|_| Reply::fail(Exit::Usage, "io", "that path is not plain text"))
}
