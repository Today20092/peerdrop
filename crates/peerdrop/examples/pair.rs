//! Pairs two devices (v2 §11.3), and shows what that is good for. Its person
//! says yes to everything, so it is for trying out and for the live checks, not
//! for use. Every answer is one line of JSON.
//!
//! ```text
//! cargo run --example pair -- HOME listen code|short|qr|off [expired|resume]
//! cargo run --example pair -- HOME with LINK [CODE]
//! cargo run --example pair -- HOME probe|send|fetch|unpair PEER
//! cargo run --example pair -- HOME send PEER [rate=BYTES_PER_SECOND] FILE...
//! ```
//!
//! Built with `--features unstable-receive-grants`, an experiment that nobody has
//! reviewed, `listen` also uses the receive grants of its HOME. It then says
//! which offer a grant accepted, and which one it asked its person about and why:
//!
//! ```text
//! cargo run --features unstable-receive-grants --example pair -- HOME grant PEER FOLDER [files=N|anywhere]
//! cargo run --features unstable-receive-grants --example pair -- HOME revoke PEER
//! {"granted":PEER,"delivery":ID}
//! {"asked":PEER,"delivery":ID,"not_covered":WORD or null}
//! ```
//!
//! Do not copy this into an app: `grant` also sets the free space that must stay
//! on the drive to 0, for every grant of that HOME, so that a test runs on a
//! drive that is nearly full.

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

    #[cfg(feature = "unstable-receive-grants")]
    fn receive_grants(&self) -> bool {
        true
    }

    #[cfg(feature = "unstable-receive-grants")]
    fn granted(&self, offer: v2::grants::GrantedOffer) -> (Cancel, peerdrop::Events) {
        let offer = offer.offer;
        println!(
            "{}",
            json!({ "granted": offer.peer, "delivery": offer.delivery_id })
        );
        (Cancel::never(), peerdrop::Events::default())
    }

    fn incoming(&self, offer: Incoming) -> BoxFuture<Result<Accepted, DeclineReason>> {
        #[cfg(feature = "unstable-receive-grants")]
        println!(
            "{}",
            json!({
                "asked": offer.peer,
                "delivery": offer.delivery_id,
                "not_covered": offer.not_covered,
            })
        );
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

/// Makes or revokes a grant, while another process may use it. `None`: `verb` is
/// something else.
#[cfg(feature = "unstable-receive-grants")]
fn grants(
    state: &State,
    home: &Path,
    verb: &str,
    rest: &[String],
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error>> {
    use v2::grants::{NewGrant, ReceiveLimits, Routes, Until};

    // A test has its folders among the temporary ones, which on Windows are among
    // the settings below the real home folder.
    #[cfg(debug_assertions)]
    if cfg!(test) || std::env::var_os("PEERDROP_TEST_LOOPBACK").is_some() {
        v2::grants::see_home_as(home.to_owned());
    }
    let _ = home;
    Ok(match (verb, rest) {
        ("grant", [peer, folder, options @ ..]) => {
            let mut limits = ReceiveLimits::default();
            let routes = match options {
                [] => Routes::Local,
                [how] if how == "anywhere" => Routes::Anywhere,
                [files] if files.starts_with("files=") => {
                    limits.files = files["files=".len()..].parse()?;
                    Routes::Local
                }
                _ => return Err("expected files=N or anywhere".into()),
            };
            state.grant_receiving_on(
                &NewGrant {
                    peer: peer.clone(),
                    folder: folder.into(),
                    until: Until::TURNED_OFF,
                    limits,
                },
                routes,
            )?;
            // Only a successful grant lowers the reserve for tests on nearly full drives.
            state
                .change_grant_settings(|all| all.stay_free = 0)
                .map_err(|e| format!("grant made, but could not lower the reserve: {e}"))?;
            Some(json!({ "made": peer }))
        }
        ("revoke", [peer]) => Some(json!({ "revoked": state.revoke_receiving(peer)? })),
        _ => None,
    })
}

fn file_items(files: &[PathBuf]) -> std::io::Result<Vec<peerdrop::Outgoing>> {
    let found = v2::from_paths(files)?;
    if let Some(skipped) = found.skipped.first() {
        return Err(std::io::Error::other(format!("cannot send {skipped}")));
    }
    Ok(found.items)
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
    #[cfg(feature = "unstable-receive-grants")]
    if let Some(said) = grants(&state, &home, verb, rest)? {
        println!("{said}");
        return Ok(());
    }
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
                #[cfg(debug_assertions)]
                [how] if how.starts_with("away=") => {
                    let peer = how["away=".len()..].parse()?;
                    v2::see_paths_as(peer, Some(v2::PathKind::OtherDirect));
                    Some(TEN_MINUTES)
                }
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
        ("send", [peer, files @ ..]) => {
            let rate = files.first().and_then(|first| first.strip_prefix("rate="));
            let options = SendOptions {
                max_rate: rate.map(str::parse).transpose()?,
                ..SendOptions::default()
            };
            let files = files.iter().skip(usize::from(rate.is_some()));
            let files: Vec<PathBuf> = files.map(PathBuf::from).collect();
            let items = file_items(&files)?;
            let session = node.connect_paired(&state, peer, SOON, &profile()).await?;
            match session.send(items, None, options).await {
                Ok(report) => {
                    json!({ "arrived": report.arrived(), "declined": report.declined })
                }
                Err(error) => json!({ "arrived": false, "error": error.to_string() }),
            }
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

#[test]
fn sends_v2_names_without_silently_skipping_entries() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let name = "a\u{200b}b"; // v1 replaces the zero-width space with an underscore.
    let file = dir.path().join(name);
    std::fs::write(&file, b"test")?;
    assert_eq!(file_items(&[file])?[0].item.path.as_deref(), Some(name));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(name, dir.path().join("link"))?;
        assert!(file_items(&[dir.path().into()]).is_err());
    }
    Ok(())
}

#[cfg(feature = "unstable-receive-grants")]
#[test]
fn only_valid_grants_change_the_store() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let state = State::new(Files::open(home.join("state"))?);
    let peer = iroh::SecretKey::generate().public().to_string();
    let inbox = home.join("in");
    std::fs::create_dir(&inbox)?;
    let args = [
        peer.clone(),
        inbox.display().to_string(),
        "files=10".into(),
        "files=1".into(),
    ];
    let before = state.grant_settings()?;
    assert!(grants(&state, home, "grant", &args[..2]).is_err());
    assert_eq!(state.grant_settings()?, before);
    state.import_paired(peerdrop::link::Link::new(peer, Mode::Push), "phone", 1)?;
    assert!(grants(&state, home, "grant", &args).is_err());
    assert!(state.receive_grants()?.is_empty());
    assert_eq!(state.grant_settings()?, before);
    assert!(grants(&state, home, "grant", &args[..3])?.is_some());
    assert_eq!(state.grant_settings()?.stay_free, 0);
    let granted = state.receive_grants()?;
    assert_eq!(
        granted[0].details.as_ref().map(|d| d.limits.files),
        Some(10)
    );
    assert_eq!(
        grants(&state, home, "revoke", &args[..1])?,
        Some(json!({"revoked": true}))
    );
    Ok(())
}
