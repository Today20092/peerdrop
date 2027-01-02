//! Two devices meet by a code across networks (v2 §11.12), an experiment that
//! nobody outside the project has reviewed. For trying out and for the checks,
//! not for use: its person says yes to everything. Every answer is one line of
//! JSON.
//!
//! ```text
//! cargo run --features unstable-rendezvous --example meet -- ENTRIES show HOME
//! cargo run --features unstable-rendezvous --example meet -- ENTRIES look
//! cargo run --features unstable-rendezvous --example meet -- ENTRIES send FILE
//! ```
//!
//! `ENTRIES` is a file with a JSON list of entries (§11.8). For the directory
//! of a group it is an object with its `url`, the files `access` and `ca`, and
//! the route policy of this device as `policy`. `look` and `send`
//! read the code from standard input. Run `show` with its own home for one
//! meeting. `new` replaces the code, `end` says why it ended, and anything
//! else stops it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::state::{Files, Memory, State};
use peerdrop::v2::capability::X_SHORT_CODE;
use peerdrop::v2::rendezvous::Volunteers;
use peerdrop::v2::{self, Code, RoutePolicy};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Cancel, Folder, FolderOptions, Host, Incoming, Node, NodeOptions, ReceiveReport,
    SendOptions,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

struct App {
    state: Arc<State>,
    inbox: PathBuf,
}

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn short_code(&self) -> bool {
        true
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.inbox, FolderOptions::default());
        Box::pin(async move {
            if offer.met_by_code.is_none() {
                return Err(DeclineReason::Unauthorized);
            }
            let folder = folder.map_err(|_| DeclineReason::StorageFull)?;
            Ok(Accepted::new(
                Box::new(folder.delivery(&offer.peer, &offer.delivery_id)),
                Cancel::never(),
            ))
        })
    }

    fn received(&self, report: ReceiveReport) {
        println!("{}", json!({ "received": report.arrived() }));
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let [entries, verb, rest @ ..] = &args[..] else {
        return Err("see the top of examples/meet.rs".into());
    };
    let whom: Value = serde_json::from_slice(&std::fs::read(entries)?)?;
    let volunteers = match whom["url"].as_str() {
        Some(url) => {
            let file = |name: &str| std::fs::read(whom[name].as_str().unwrap_or_default());
            let access = String::from_utf8(file("access")?)?;
            Volunteers::directory(url, access.trim(), &file("ca")?)?
        }
        None => Volunteers::new(&serde_json::from_value::<Vec<_>>(whom.clone())?),
    };
    let policy = match &whom["policy"] {
        Value::Null => RoutePolicy::DirectOnly,
        policy => serde_json::from_value(policy.clone())?,
    };
    // A new key for this meeting, and no relay, so the hint holds addresses.
    let options = NodeOptions {
        internet: true,
        // No node for a meeting starts under `local_only`. One without a meeting
        // shows that nobody is asked.
        meeting: policy != RoutePolicy::LocalOnly,
        route_policy: policy,
        ..NodeOptions::default()
    };
    let node = Node::start(options).await?;
    let said = match (*verb, rest) {
        ("show", [home]) => show(&node, &volunteers, Path::new(home)).await?,
        // Twice, as after an answer that was lost.
        ("look", []) => {
            let code = read_code()?;
            let first = node.find_code(&code, &volunteers).await;
            let again = node.find_code(&code, &volunteers).await;
            json!([first, again].map(|found| match found {
                Ok(link) => json!({ "peer": link.peer }),
                Err(error) => json!({ "error": error.to_string() }),
            }))
        }
        ("send", [file]) => match send(&node, &volunteers, file).await {
            Ok(arrived) => json!({ "arrived": arrived }),
            Err(error) => json!({ "error": error.to_string() }),
        },
        _ => return Err("see the top of examples/meet.rs".into()),
    };
    println!("{said}");
    node.close().await;
    Ok(())
}

fn read_code() -> Result<Code, Box<dyn std::error::Error>> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(Code::parse_ring(&line)?)
}

async fn show(
    node: &Node,
    volunteers: &Volunteers,
    home: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let state = Arc::new(State::new(Files::open(home.join("state"))?));
    state.close_codes(X_SHORT_CODE)?;
    let app = App {
        state: state.clone(),
        inbox: home.join("in"),
    };
    let serving = node.clone();
    tokio::spawn(async move { serving.serve(Arc::new(app)).await });
    let mut shown = None;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let said = match (line.trim(), &shown) {
            ("new", _) => {
                if let Some(old) = shown.take() {
                    state.close_codes(X_SHORT_CODE)?;
                    v2::rendezvous::Shown::close(old).await;
                }
                let new = node
                    .show_code(&state, volunteers, Duration::from_secs(300))
                    .await?;
                let code = new.code().expose().to_owned();
                shown = Some(new);
                json!({ "code": code })
            }
            ("end", Some(shown)) => {
                let end = shown.end(&state)?;
                json!({ "end": end.map(|end| end.to_string()) })
            }
            _ => break,
        };
        println!("{said}");
    }
    if let Some(shown) = shown {
        state.close_codes(X_SHORT_CODE)?;
        shown.close().await;
    }
    Ok(json!({ "closed": true }))
}

async fn send(
    node: &Node,
    volunteers: &Volunteers,
    file: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    let code = read_code()?;
    let link = node.find_code(&code, volunteers).await?;
    let state = State::new(Memory::default());
    let within = Duration::from_secs(20);
    let session = node.connect_by_code(&link, within, &state, &code).await?;
    let items = v2::from_paths(&[PathBuf::from(file)])?.items;
    let report = session.send(items, None, SendOptions::default()).await?;
    Ok(report.arrived())
}
