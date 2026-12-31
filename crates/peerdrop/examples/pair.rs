//! Pairs two devices (v2 §11.3), and shows what that is good for. Its person
//! says yes to everything, so it is for trying out and for the live checks, not
//! for use. Every answer is one line of JSON.
//!
//! ```text
//! cargo run --example pair -- HOME listen code|short|qr|off [expired|resume]
//! cargo run --example pair -- HOME with LINK [CODE]
//! cargo run --example pair -- HOME probe|send|fetch|unpair PEER
//! ```

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::state::{Files, State};
use peerdrop::v2::capability::{X_PAKE_PAIR, X_SHORT_CODE};
use peerdrop::v2::{self, Code, PairAs, PairBy, PairRequest, PairedPeer};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{
    Accepted, Cancel, Error, FetchOptions, Folder, FolderOptions, Host, Incoming, Node,
    NodeOptions, ReceiveReport, SendOptions,
};
use serde_json::json;

const SOON: Duration = Duration::from_secs(20);
const TEN_MINUTES: Duration = Duration::from_secs(600);

struct App {
    state: Arc<State>,
    inbox: PathBuf,
    pairing: Option<PairBy>,
    short_code: bool,
}

fn profile() -> Profile {
    Profile {
        app: "pair example".into(),
        device_name: "the example".into(),
        ..Profile::default()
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

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        let folder = Folder::open(&self.inbox, FolderOptions::default());
        Box::pin(async move {
            if offer.paired.is_none() && offer.met_by_code.is_none() {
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

    fn short_code(&self) -> bool {
        self.short_code
    }

    fn pairing(&self) -> Option<PairBy> {
        self.pairing
    }

    fn pair(&self, request: PairRequest) -> BoxFuture<Result<(Profile, PairAs), DeclineReason>> {
        let asked = json!({
            "asked": request.peer,
            "fingerprint": request.fingerprint,
            "number": request.number,
            "key_changed": request.key_changed.is_some(),
        });
        println!("{asked}");
        let how = known_as(&request.peer);
        Box::pin(async { Ok((profile(), how)) })
    }

    fn paired(&self, peer: PairedPeer) {
        println!("{}", json!({ "paired": peer.peer, "label": peer.label }));
    }
}

/// Every device here gives itself one name, and no two paired peers share one.
fn known_as(peer: &str) -> PairAs {
    PairAs {
        label: peer.get(..8).map(str::to_owned),
        ..PairAs::default()
    }
}

/// The same identity each time.
fn key(home: &Path) -> std::io::Result<[u8; 32]> {
    let file = home.join("key");
    if let Ok(bytes) = std::fs::read(&file)
        && let Ok(key) = bytes.try_into()
    {
        return Ok(key);
    }
    let key = iroh::SecretKey::generate().to_bytes();
    peerdrop::owner_only::create_file(&file)?.write_all(&key)?;
    Ok(key)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [home, verb, rest @ ..] = &args[..] else {
        return Err("see the top of examples/pair.rs".into());
    };
    let home = PathBuf::from(home);
    std::fs::create_dir_all(&home)?;
    let state = Arc::new(State::new(Files::open(home.join("state"))?));
    let options = NodeOptions {
        key: Some(key(&home)?),
        ..NodeOptions::default()
    };
    let node = Node::start(options).await?;
    let said = match (verb.as_str(), rest) {
        ("listen", [by, mode @ ..]) => {
            let pairing = match by.as_str() {
                "code" => Some(PairBy::Code),
                "qr" => Some(PairBy::Qr),
                _ => None,
            };
            // The CLI retires old invitations on startup. The live checks also
            // need a host that keeps serving the same one after a restart.
            let lifetime = match mode {
                [] => Some(TEN_MINUTES),
                [how] if how == "expired" => Some(Duration::ZERO),
                [how] if how == "resume" => None,
                _ => return Err("expected expired or resume".into()),
            };
            let short_code = by == "short";
            let code = match (by.as_str(), lifetime) {
                ("short" | "code", Some(ttl)) => {
                    let ext = if short_code {
                        X_SHORT_CODE
                    } else {
                        X_PAKE_PAIR
                    };
                    Some(state.open_code(ext, ttl, &HashSet::new())?)
                }
                _ => None,
            };
            let link = node.link(Mode::Push, None).await;
            let shown = json!({
                "link": v2::link::expose(&link),
                "code": code.as_ref().map(Code::expose),
            });
            println!("{shown}");
            let inbox = home.join("in");
            let app = App {
                state,
                inbox,
                pairing,
                short_code,
            };
            node.serve(Arc::new(app)).await;
            return Ok(());
        }
        ("with", [link, code @ ..]) => {
            let code = code.first().map(|code| Code::parse(code)).transpose()?;
            let link = v2::link::parse(link)?;
            let pairing = node.pair(&link, SOON, &state, code.as_ref()).await?;
            let (number, print) = (pairing.number().map(str::to_owned), pairing.fingerprint());
            let (ours, how) = (profile(), known_as(&link.peer));
            let label = pairing.confirm(&state, &ours, how).await?.label;
            json!({ "paired": link.peer, "label": label, "number": number, "fingerprint": print })
        }
        ("probe", [peer]) => {
            let found = node.probe_paired(&state, peer, SOON).await?;
            json!({ "name": found.map(|found| found.profile.device_name) })
        }
        ("send", [peer]) => {
            let session = node.connect_paired(&state, peer, SOON, &profile()).await?;
            let items = vec![v2::from_text("from the example")];
            let report = session.send(items, None, SendOptions::default()).await?;
            json!({ "arrived": report.arrived(), "declined": report.declined })
        }
        ("fetch", [peer]) => {
            // Use the paired identity, without a grant. Never take an unexpected offer.
            let session = node.connect_paired(&state, peer, SOON, &profile()).await?;
            let result = session
                .fetch(&state, None, FetchOptions::default(), |_| {
                    Box::pin(async { Err(DeclineReason::UserDeclined) })
                })
                .await;
            match result {
                Err(Error::Declined(reason)) => json!({ "declined": reason }),
                Err(error) => return Err(error.into()),
                Ok(report) => json!({ "arrived": report.arrived() }),
            }
        }
        ("unpair", [peer]) => json!({ "unpaired": state.unpair(peer)? }),
        _ => return Err("see the top of examples/pair.rs".into()),
    };
    println!("{said}");
    node.close().await;
    Ok(())
}
