//! Shares a file or folder, and fetches one (v2 §6.9). It is for trying out and
//! for the live checks, not for use. What it prints is one line of JSON.
//!
//! ```text
//! cargo run --example share -- HOME open|token PATH
//! cargo run --example share -- HOME fetch LINK INTO
//! ```
//!
//! With `token`, the share is for one delivery only.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::token::{Grant, Policy, Token};
use peerdrop::v2::{self, Chosen};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Error, FetchOptions, Folder, FolderOptions, Host, Incoming, Node, NodeOptions,
    Outgoing, ReceiveReport,
};
use serde_json::json;

const SOON: Duration = Duration::from_secs(20);

struct App {
    state: Arc<State>,
    path: PathBuf,
    open: bool,
}

impl Host for App {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, _: &str, _: bool) -> Option<Profile> {
        None
    }

    fn incoming(&self, _: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }

    fn received(&self, _: ReceiveReport) {}

    fn share(
        &self,
        _: String,
        token: Option<Token>,
    ) -> BoxFuture<Result<Vec<Outgoing>, DeclineReason>> {
        let (path, allowed) = (self.path.clone(), self.open || token.is_some());
        Box::pin(async move {
            allowed.then_some(()).ok_or(DeclineReason::Unauthorized)?;
            let found = v2::from_paths(&[path]).map_err(|_| DeclineReason::Internal)?;
            Ok(found.items)
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [home, verb, what, rest @ ..] = &args[..] else {
        return Err("see the top of examples/share.rs".into());
    };
    let state = Arc::new(State::new(Files::open(PathBuf::from(home).join("state"))?));
    let node = Node::start(NodeOptions::default()).await?;
    match (verb.as_str(), rest) {
        ("open" | "token", []) => {
            let open = verb == "open";
            let mut token = Token::new(Grant::Pull("share".into()), Policy::AutoAccept);
            token.max_uses = Some(1);
            state.issue(&token)?;
            let secret = (!open).then_some(token.secret);
            let link = node.link(Mode::Pull, secret).await;
            println!("{}", json!({ "link": v2::link::expose(&link) }));
            let path = what.into();
            node.serve(Arc::new(App { state, path, open })).await;
        }
        ("fetch", [into]) => {
            let link = v2::link::parse(what)?;
            let folder = Folder::open(into, FolderOptions::default())?;
            let all = move |offer: Incoming| -> BoxFuture<Chosen> {
                let to = Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
                Box::pin(async move { Ok((offer.items, to as _)) })
            };
            let session = node.connect_v2(&link, SOON, None).await?;
            let options = FetchOptions::default();
            let fetching = session.fetch(&state, link.token.as_ref(), options, all);
            let said = match fetching.await {
                Ok(report) => json!({ "arrived": report.arrived() }),
                Err(Error::Declined(reason)) => json!({ "declined": reason }),
                Err(error) => return Err(error.into()),
            };
            println!("{said}");
            node.close().await;
        }
        _ => return Err("see the top of examples/share.rs".into()),
    }
    Ok(())
}
