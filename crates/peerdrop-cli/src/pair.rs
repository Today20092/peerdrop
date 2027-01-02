//! `pair` and `unpair`: two devices that know each other from now on (v2
//! §11.3). Both `pair open` and `pair join` ask their person, so they print one
//! line for each event, and the result as the last one.

use std::sync::Arc;
use std::time::Duration;

use n0_future::boxed::BoxFuture;
use peerdrop::link::Mode;
use peerdrop::nearby::vpn_takes_over;
use peerdrop::state::State;
use peerdrop::token::new_id;
use peerdrop::v2::capability::X_PAKE_PAIR;
use peerdrop::v2::{self, CodeError, PairAs, PairBy, PairRequest, PairedPeer, RoutePolicy, Trust};
use peerdrop::wire::{DeclineReason, Profile};
use peerdrop::{Accepted, Error, Host, Incoming, ReceiveReport};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::home::{Home, POLL, now_ms};
use crate::links::{RELAY_LEFT_OUT, read_code, read_link, write_link};
use crate::network::Network;
use crate::reply::{APPROVAL, Exit, Reply, Result, wire_name};
use crate::serve::{CODE, already_serving, question, say};
use crate::transfer::{CONNECT, Protocol, WRONG_CODE, find_code, profile};

#[derive(Debug, clap::Subcommand)]
pub enum PairCommand {
    /// Show a code, and wait for the other device to pair with it
    ///
    /// Example: peerdrop pair open --experimental-code
    Open {
        /// An experiment whose cryptography nobody outside the project has
        /// reviewed: pair by a code, good for ten minutes and three tries. Say
        /// it to the other person
        #[arg(long, required = true)]
        experimental_code: bool,
        #[command(flatten)]
        how: How,
    },
    /// Pair with the device that shows a code
    ///
    /// Example: peerdrop pair join --experimental-code code.secret
    Join {
        /// An experiment whose cryptography nobody outside the project has
        /// reviewed: pair by the code that `pair open` printed on the other
        /// machine. The file that holds the code, or `-` to type it
        #[arg(long, value_name = "CODE_FILE")]
        experimental_code: String,
        /// The file that holds the link `pair open` printed. Without it, the
        /// other machine is looked for on this network
        #[arg(long, value_name = "LINK_FILE")]
        to: Option<String>,
        #[command(flatten)]
        how: How,
    },
    /// Show the paired devices, and those that were unpaired
    ///
    /// Example: peerdrop pair list
    List,
}

#[derive(Debug, clap::Args)]
pub struct How {
    /// The name the other device gets to see
    #[arg(long, default_value = "peerdrop")]
    name: String,
    /// What to call the other device here. Without it, the name that it gives
    /// itself
    #[arg(long)]
    label: Option<String>,
    /// Pair also if DEVICE, by its id or name in `pair list`, has the name that
    /// the other device gets here, and unpair DEVICE. Only a person can tell
    /// that it was set up anew, so ask them. No other device is unpaired
    #[arg(long, value_name = "DEVICE")]
    replace: Option<String>,
    /// Stop after this long
    #[arg(long, value_parser = crate::duration, default_value = "10m", value_name = "TIME")]
    timeout: Duration,
    #[command(flatten)]
    network: Network,
}

impl How {
    /// What the person said with the flags, and the device that `--replace`
    /// names.
    fn pair_as(&self, state: &State) -> Result<(PairAs, Option<PairedPeer>)> {
        let replaces = match &self.replace {
            Some(device) => Some(find(&state.peers()?, device)?.clone()),
            None => None,
        };
        let how = PairAs {
            label: self.label.clone(),
            replace: replaces.as_ref().map(|p| p.peer.clone()),
        };
        Ok((how, replaces))
    }
}

/// A device by its id, or by its name if it is paired.
pub fn find<'a>(peers: &'a [PairedPeer], peer: &str) -> Result<&'a PairedPeer> {
    let by_id = peers.iter().find(|p| p.peer.eq_ignore_ascii_case(peer));
    let named = |p: &&PairedPeer| p.trust == Trust::Paired && p.label == peer;
    by_id.or_else(|| peers.iter().find(named)).ok_or_else(|| {
        let none = format!("no paired device has the id or name {peer}");
        let known = peers.iter().flat_map(|p| [p.peer.clone(), p.label.clone()]);
        Reply::not_found(none, peer, known).next("peerdrop pair list")
    })
}

pub async fn run(home: &Home, command: PairCommand) -> Result<Reply> {
    let ended = match command {
        PairCommand::List => return list(home),
        PairCommand::Open { how, .. } => open(home, how).await,
        PairCommand::Join {
            experimental_code,
            to,
            how,
        } => {
            let within = how.timeout;
            let joining = join(home, &experimental_code, to.as_deref(), how);
            let late = tokio::time::timeout(within, joining).await;
            late.unwrap_or_else(|_| Err(Error::Timeout.into()))
        }
    };
    let reply = ended.unwrap_or_else(|reply| reply);
    Ok(reply.with("event", "ended"))
}

// Only these targets run keep_pinned for a local_only UDP endpoint.
const LOCAL_ONLY_PINS_UDP: bool = cfg!(any(target_os = "linux", target_os = "android"));

pub const VPN_TAKES_OVER: &str = if LOCAL_ONLY_PINS_UDP {
    "a VPN may block replies to nearby devices. Open the pairing again with `--route-policy local_only`, or open it on the other device"
} else {
    "a VPN may block replies to nearby devices. Open the pairing on the other device"
};

fn check_vpn(route: RoutePolicy) -> bool {
    route != RoutePolicy::LocalOnly || !LOCAL_ONLY_PINS_UDP
}

#[test]
fn the_vpn_warning_matches_whether_local_only_pins_replies() {
    assert!(check_vpn(RoutePolicy::Auto));
    let pinned = matches!(std::env::consts::OS, "linux" | "android");
    assert_eq!(check_vpn(RoutePolicy::LocalOnly), !pinned);
    assert_eq!(VPN_TAKES_OVER.contains("--route-policy local_only"), pinned);
}

async fn open(home: &Home, how: How) -> Result<Reply> {
    let Some(_claim) = home.claim_serving().await? else {
        return Err(already_serving(home));
    };
    home.forget_pending()?;
    let state = home.state()?;
    let (pair_as, _) = how.pair_as(&state)?;
    let node = home.start_as_me(&how.network, None).await?;
    let relay_left_out = how.network.has_secret_relay();
    if relay_left_out {
        eprintln!("{RELAY_LEFT_OUT}");
    }
    let nearby = node.nearby(true)?;
    let link = node.link(Mode::Push, None).await;
    let taken = nearby.slots(Duration::from_secs(2)).await;
    // One of a run that crashed is over, though its time is not.
    state.close_codes(X_PAKE_PAIR)?;
    let code = state.open_code(X_PAKE_PAIR, CODE, &taken);
    let code = code.map_err(|error| match error {
        CodeError::State(error) => error.into(),
        error => Reply::fail(Exit::Failed, "io", error.to_string()),
    })?;
    nearby.show_slot(Some(code.slot()));
    let (tell, mut heard) = mpsc::unbounded_channel();
    let within = how.timeout;
    let host = Arc::new(Opener {
        home: home.clone(),
        state: state.clone(),
        name: how.name,
        pair_as,
        tell,
    });
    let ready = json!({ "peer": link.peer, "link": write_link(&link, Protocol::V2) });
    let mut ready = Reply::ok(ready).with_relay_warning(relay_left_out);
    if check_vpn(how.network.route) && vpn_takes_over() {
        ready = ready.warn("vpn_takes_over", json!({}));
    }
    say("ready", &ready);
    let shown = json!({ "code": code.expose(), "expires_in_s": CODE.as_secs() });
    say("code", &Reply::ok(shown));
    let waiting = async {
        while let Some((event, reply)) = heard.recv().await {
            if event == "ended" {
                // The other device hears the result only now.
                tokio::time::sleep(POLL).await;
                return reply;
            }
            say(event, &reply);
        }
        Error::Timeout.into()
    };
    let last = tokio::select! {
        last = waiting => last,
        () = node.serve(host) => Error::Timeout.into(),
        () = tokio::time::sleep(within) => Error::Timeout.into(),
        _ = tokio::signal::ctrl_c() => Error::Cancelled.into(),
    };
    let closed = state.close_codes(X_PAKE_PAIR);
    let _ = tokio::time::timeout(Duration::from_secs(5), node.close()).await;
    // A pairing that is done is no failure, and used the code up.
    if last.reason().is_some() {
        closed?;
    }
    Ok(last)
}

/// The device that shows a code. It does nothing but pair meanwhile.
struct Opener {
    home: Home,
    state: Arc<State>,
    name: String,
    pair_as: PairAs,
    tell: mpsc::UnboundedSender<(&'static str, Reply)>,
}

impl Host for Opener {
    fn state(&self) -> &Arc<State> {
        &self.state
    }

    fn profile(&self, peer: &str, _: bool) -> Option<Profile> {
        let paired = self.state.paired(peer).ok().flatten();
        paired.map(|_| profile(&self.name))
    }

    fn incoming(&self, _: Incoming) -> BoxFuture<std::result::Result<Accepted, DeclineReason>> {
        Box::pin(async { Err(DeclineReason::Unauthorized) })
    }

    fn received(&self, _: ReceiveReport) {}

    fn pairing(&self) -> Option<PairBy> {
        Some(PairBy::Code)
    }

    fn pairing_number(&self, peer: &str, number: &str) {
        let number = json!({ "peer": peer, "number": number });
        let _ = self.tell.send(("number", Reply::ok(number)));
    }

    fn pair(
        &self,
        request: PairRequest,
    ) -> BoxFuture<std::result::Result<(Profile, PairAs), DeclineReason>> {
        let how = self.pair_as.clone();
        let claims = request.claims.device_name.unwrap_or_default();
        let label = how.label.as_deref();
        let Ok(replaces) = self.state.clash(&request.peer, &claims, label) else {
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        };
        // Only the device that the person named may make room.
        if let Some(other) = &replaces
            && how.replace.as_deref() != Some(other.peer.as_str())
        {
            let changed = Reply::from(Error::KeyChanged(other.label.clone()));
            let _ = self.tell.send((
                "ended",
                changed
                    .with("device", describe(other))
                    .untrusted(&["message", "device.label"]),
            ));
            return Box::pin(async { Err(DeclineReason::Unauthorized) });
        }
        let (home, tell) = (self.home.clone(), self.tell.clone());
        let ours = profile(&self.name);
        let asked = json!({
            "pairing": true,
            "peer": request.peer,
            "claims": claims,
            "fingerprint": request.fingerprint,
            "number": request.number,
            "key_changed": request.key_changed.as_ref().map(describe),
            "replaces": replaces.as_ref().map(describe),
        });
        Box::pin(async move {
            let ask = |asked: Reply| {
                let theirs = ["claims", "key_changed.label", "replaces.label"];
                drop(tell.send(("asked", asked.untrusted(&theirs))));
            };
            let said = question(&home, &new_id(), asked, ask).await;
            if let Err(reason) = said {
                let _ = tell.send(("ended", nobody_agreed(reason)));
            }
            said.map(|()| (ours, how))
        })
    }

    fn refused(&self, _: DeclineReason) {
        let message = "the pairing could not be stored, so this device did not pair";
        let failed = Reply::fail(Exit::Failed, "io", message);
        let _ = self.tell.send(("ended", failed));
    }

    fn paired(&self, peer: PairedPeer) {
        let _ = self.tell.send(("ended", paired(&peer)));
    }
}

async fn join(home: &Home, code: &str, to: Option<&str>, how: How) -> Result<Reply> {
    if (code, to) == ("-", Some("-")) {
        let both = "stdin holds either the link or the code; put the other one in a file";
        return Err(Reply::fail(Exit::Usage, "usage", both));
    }
    how.network.check()?;
    let code = read_code(code)?;
    let link = match to {
        Some(to) => read_link(to)?.0,
        None => find_code(&code, &how.network).await?,
    };
    let state = home.state()?;
    let (pair_as, replaces) = how.pair_as(&state)?;
    // shortcut: a `serve` that runs here now has the same id, and a relay knows
    // only the last one to come; pair inside `serve` if that ever matters.
    let node = home.start_beside(&how.network).await?;
    let pairing = node.pair(&link, CONNECT, &state, Some(&code)).await;
    let pairing = pairing.map_err(|error| {
        let wrong = matches!(error, Error::Declined(DeclineReason::Unauthorized));
        let reply = Reply::from(error);
        if wrong {
            return reply.with("message", WRONG_CODE);
        }
        reply
    })?;
    let asked = json!({
        "pairing": true,
        "peer": link.peer,
        "fingerprint": pairing.fingerprint(),
        "number": pairing.number(),
        "replaces": replaces.as_ref().map(describe),
    });
    let ask = |asked: Reply| say("asked", &asked.untrusted(&["replaces.label"]));
    let ended = match question(home, &new_id(), asked, ask).await {
        Ok(()) => {
            let ours = profile(&how.name);
            let confirmed = pairing.confirm(&state, &ours, pair_as).await;
            confirmed.map_or_else(not_stored, |peer| paired(&peer))
        }
        Err(reason) => {
            // Only a person's no is said. Otherwise the connection just ends.
            if reason == DeclineReason::UserDeclined {
                pairing.decline().await;
            }
            nobody_agreed(reason)
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(3), node.close()).await;
    Ok(ended)
}

/// The other device stores the pairing first.
fn not_stored(error: Error) -> Reply {
    let again = matches!(error, Error::State(_))
        .then(|| format!("{error}. The other device may be paired already, so pair again"));
    let reply = Reply::from(error);
    match again {
        Some(again) => reply.with("message", again),
        None => reply,
    }
}

fn nobody_agreed(reason: DeclineReason) -> Reply {
    let message = "nobody here said yes, so nothing was paired";
    Reply::fail(Exit::Declined, wire_name(reason), message)
}

const OWN_DEVICE: &str = "pairing alone gives no permission to send files unasked. Ask the user once: \
    is it your own device, and may its files arrive without a question? Only a clear yes to both \
    leads to the `grant add` preview. Otherwise leave it";

/// Pairing gives no grant (receive-grants.md, G1). The step names the key and
/// never the label, which the other device may have chosen.
fn paired(peer: &PairedPeer) -> Reply {
    let send = format!("peerdrop send PATHS --to {}", peer.peer);
    let grant = format!(
        "peerdrop grant add {} --into FOLDER --expires TIME --experimental-grants",
        peer.peer
    );
    Reply::ok(describe(peer))
        .untrusted(&["label"])
        .with("message", OWN_DEVICE)
        .next_with(send, &["PATHS"])
        .next_with(grant, &["FOLDER", "TIME", APPROVAL])
}

fn describe(peer: &PairedPeer) -> Value {
    let id = peer.peer.parse();
    json!({
        "peer": peer.peer,
        "label": peer.label,
        "fingerprint": id.map(|id| v2::fingerprint(&id)).unwrap_or_default(),
        "paired": peer.trust == Trust::Paired,
        "paired_ms": peer.paired_ms,
    })
}

fn list(home: &Home) -> Result<Reply> {
    let peers = home.state()?.peers()?;
    let peers: Vec<_> = peers.iter().map(describe).collect();
    Ok(Reply::ok(json!({ "peers": peers })).untrusted(&["peers[].label"]))
}

/// Ends the trust in a device, by its id or its name here. A token is a
/// permission of its own, so it says which ones still stand.
pub fn unpair(home: &Home, peer: &str, revoke_tokens: bool) -> Result<Reply> {
    let state = home.state()?;
    let peers = state.peers()?;
    let found = find(&peers, peer)?;
    // `unpair` ends it too, and does not say so.
    let granted = match state.revoke_receiving(&found.peer) {
        Err(error) if error.is_locked() => return Err(error.into()),
        granted => granted,
    };
    // A grant that cannot be read keeps no lost device paired.
    let unpaired = match state.unpair(&found.peer) {
        Err(_) if granted.is_err() && state.paired(&found.peer)?.is_none() => {
            found.trust == Trust::Paired
        }
        unpaired => unpaired?,
    };
    let (mut its, mut open) = (Vec::new(), Vec::new());
    for token in state.tokens()? {
        if token.expires_ms.is_some_and(|at| at <= now_ms()) {
            continue;
        }
        match state.holder(&token)? {
            Some(holder) if holder == found.peer => its.push(token.id()),
            Some(_) => {}
            None => open.push(token.id()),
        }
    }
    let mut reply = Reply::ok(json!({ "peer": found.peer, "unpaired": unpaired }));
    match granted {
        Ok(true) => reply = reply.with("grant_revoked", true),
        Ok(false) => {}
        Err(_) => reply = reply.warn("grant_unreadable", json!({})),
    }
    if revoke_tokens {
        for id in &its {
            state.revoke(id)?;
        }
        reply = reply.with("revoked", std::mem::take(&mut its));
    }
    if its.is_empty() && open.is_empty() {
        return Ok(reply);
    }
    let message = "a link that this device got from you still works: unpairing does not end its \
                   token. Those in `its_tokens` are for this device alone. Those in `open_tokens` \
                   work for anyone who has the link, so ask the user whether this device has one";
    reply = reply.with("message", message);
    if !its.is_empty() {
        let again = format!("peerdrop unpair {} --revoke-tokens", found.peer);
        reply = reply.with("its_tokens", its).next_with(again, &[APPROVAL]);
    }
    if !open.is_empty() {
        reply = reply.with("open_tokens", open).next("peerdrop token list");
    }
    Ok(reply)
}
