//! `sendme`: exchanges files with the sendme program, over the adapter
//! `peerdrop-sendme`. None of it is PeerDrop: a ticket is no PeerDrop link,
//! there is no `retry`, and sendme never says that it saved anything.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use iroh::endpoint::{RelayMode, presets};
use iroh::{Endpoint, RelayMap, RelayUrl};
use peerdrop::wire::DeclineReason;
use peerdrop::{Accepted, Cancel, Event, Events, Folder, FolderOptions, SendEnd};
use peerdrop_sendme::{Error, SendReport, Sent, Ticket};
use serde_json::json;

use crate::home::write_secret;
use crate::links::{RELAY_LEFT_OUT, read_ticket};
use crate::localsend::{acknowledged, arrived, external, files_alone};
use crate::reply::{APPROVAL, Exit, Reply, Result, declined};
use crate::serve::say;
use crate::transfer::{with_left_out, with_path};
use crate::wormhole::Bounds;

#[derive(Debug, clap::Subcommand)]
pub enum SendmeCommand {
    /// Make a sendme ticket and send files to whoever has it
    ///
    /// The first line says that the ticket is in its file, and the last one how
    /// it ended. Whoever has the ticket can fetch the files while this runs, and
    /// sees the addresses of this device. Send it only to the person who should
    /// get them. sendme takes it on its command line, where other programs on
    /// that device can read it.
    ///
    /// sendme never says that it saved anything: do not delete the originals
    /// because of `sent`.
    ///
    /// Example: peerdrop sendme send ./report.pdf --ticket-out ticket.txt --timeout 1h
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// A new file for the ticket, which only you can read. One that is there
        /// is not replaced
        #[arg(long, value_name = "TICKET_FILE")]
        ticket_out: PathBuf,
        /// Use this relay, and not one of the public ones that `serve` uses. A
        /// relay sees the addresses, but no file
        #[arg(long, value_name = "URL")]
        relay: Option<RelayUrl>,
        /// Use no relay
        #[arg(long, conflicts_with = "relay")]
        direct: bool,
        #[command(flatten)]
        bounds: Bounds,
    },
    /// Receive by a sendme ticket, into a folder
    ///
    /// The ticket is the yes: nobody is asked again. sendme has to run on the
    /// other device meanwhile. It hears nothing about what was saved.
    ///
    /// Example: peerdrop sendme receive --ticket ticket.txt --into ./inbox
    Receive {
        /// The file that holds the ticket that `sendme send` printed, or `-` to
        /// type it. Whoever has it can fetch the files, and others can read a
        /// command line
        #[arg(long, value_name = "TICKET_FILE")]
        ticket: String,
        /// The folder. A file never takes the place of one that is there
        #[arg(long, value_name = "FOLDER")]
        into: PathBuf,
        /// The most bytes it may bring
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        /// Also allow this relay, if the ticket names it. The public relays that
        /// `fetch` uses are allowed already. Can be given more than once
        #[arg(long = "relay", value_name = "URL")]
        relays: Vec<RelayUrl>,
        /// Use no relay
        #[arg(long, conflicts_with = "relays")]
        direct: bool,
        #[command(flatten)]
        bounds: Bounds,
    },
}

pub async fn run(command: SendmeCommand) -> Result<Reply> {
    match command {
        SendmeCommand::Send {
            paths,
            ticket_out,
            relay,
            direct,
            bounds,
        } => {
            let relays = match relay {
                _ if direct => Vec::new(),
                Some(relay) => vec![relay],
                None => iroh::defaults::prod::default_relay_map().urls(),
            };
            let work = async |stop| send(&paths, &ticket_out, &relays, &bounds, stop).await;
            let ended = bounds.run(work).await;
            Ok(ended.unwrap_or_else(|reply| reply).with("event", "ended"))
        }
        SendmeCommand::Receive {
            ticket,
            into,
            max_bytes,
            relays,
            direct,
            bounds,
        } => {
            let ticket = read_ticket(&ticket)?;
            let relays = allowed(ticket.relays(), relays, direct)?;
            let options = FolderOptions {
                max_bytes,
                ..FolderOptions::default()
            };
            let folder = Folder::open(std::path::absolute(into)?, options)?;
            let work = async |stop| receive(&ticket, &relays, &folder, &bounds, stop).await;
            bounds.run(work).await
        }
    }
}

async fn send(
    paths: &[PathBuf],
    ticket_out: &Path,
    relays: &[RelayUrl],
    bounds: &Bounds,
    stop: Cancel,
) -> Result<Reply> {
    // Before every file is read for its hash, which can take minutes.
    if ticket_out.symlink_metadata().is_ok() {
        return Err(crate::home::is_there(ticket_out));
    }
    let file = std::path::absolute(ticket_out)?;
    file.parent().map(Path::metadata).transpose()?;
    let (files, left_out) = files_alone(paths)?;
    let relay_left_out = !relays.iter().all(peerdrop::link::may_share);
    if relay_left_out {
        eprintln!("{RELAY_LEFT_OUT}");
    }
    let endpoint = Endpoint::builder(presets::Minimal);
    let offer = peerdrop_sendme::offer(files, endpoint, relays, stop).await?;
    write_secret(ticket_out, offer.ticket().expose().as_bytes())?;
    let file = file.display().to_string();
    let ready = Reply::ok(json!({ "ticket_file": file }));
    say("ready", &ready.with_relay_warning(relay_left_out));
    // Its text says that a confirmation comes, and sendme has none.
    let shown = bounds.events();
    let began = Arc::new(AtomicBool::new(false));
    let moved = began.clone();
    let events = Events::new(move |event| {
        if matches!(event, Event::Progress { done: 1.., .. }) {
            moved.store(true, Ordering::Relaxed);
        }
        if !matches!(event, Event::AllSent) {
            shown.emit(event);
        }
    });
    let report = offer.send(events).await;
    let reply = sent_reply(report, began.load(Ordering::Relaxed));
    Ok(with_left_out(reply, left_out))
}

/// The two programs connected, and that is only possible if both speak
/// `/iroh-bytes/4`, the ALPN of iroh-blobs.
fn over_iroh_bytes(reply: Reply) -> Reply {
    external(reply, "iroh-bytes", "4", "negotiated")
}

/// `began`: bytes of a file went out.
fn sent_reply(report: SendReport, began: bool) -> Reply {
    let went = |end: &SendEnd| matches!(end, SendEnd::Unconfirmed);
    let any = report.items.iter().any(|sent| went(&sent.end));
    let connected = began || report.error.is_none() || report.path.is_some();
    let items = report.items.into_iter();
    let unconfirmed = |sent: Sent| (sent.path.unwrap_or_default(), "unconfirmed", None);
    let reply = match report.error {
        None => {
            let all: Vec<_> = items.map(unconfirmed).collect();
            let message = "the other device has every byte, but sendme never says that it saved \
                           them. Ask the person there before you delete the originals";
            Reply::ok(json!({ "state": "sent", "message": message })).with_items(&all)
        }
        // Bytes that may be there matter more than what ended it.
        Some(error) if any => {
            let items = items.map(|sent| (sent.path, sent.end));
            acknowledged(items, error == Error::Cancelled, "sendme")
        }
        // sendme keeps what an earlier ticket brought and asks only for the rest,
        // so it can have a file that did not go out whole here.
        Some(error) if began && error != Error::Source => {
            let all: Vec<_> = items.map(unconfirmed).collect();
            let message = "it ended after some of the bytes went out, and sendme never says what \
                           it has. Ask the person there before you send them again";
            Reply::fail(Exit::Unconfirmed, "unconfirmed", message).with_items(&all)
        }
        Some(error) => error.into(),
    };
    let reply = if connected {
        over_iroh_bytes(reply)
    } else {
        reply
    };
    with_path(reply, report.path.as_ref())
}

/// The relays to use of those that the ticket names. One that nobody allowed
/// ends it before anybody is contacted: it would see this device's address.
fn allowed(named: Vec<RelayUrl>, more: Vec<RelayUrl>, direct: bool) -> Result<Vec<RelayUrl>> {
    if direct {
        return Ok(Vec::new());
    }
    let ours: Vec<RelayUrl> = iroh::defaults::prod::default_relay_map().urls();
    let known = |relay: &RelayUrl| ours.contains(relay) || more.contains(relay);
    let Some(other) = named.iter().find(|relay| !known(relay)) else {
        return Ok(named);
    };
    if !peerdrop::link::may_share(other) {
        let message = "the ticket names an unapproved relay. Its address is shown without private \
                       details. Ask for a new ticket or try --direct";
        return Err(Reply::fail(Exit::Unreachable, "relay_not_allowed", message)
            .with("relay", peerdrop::link::without_secret(other))
            .untrusted(&["relay"])
            .next_with(
                "peerdrop sendme receive --ticket TICKET_FILE --into FOLDER --direct",
                &["TICKET_FILE", "FOLDER"],
            ));
    }
    let message = "the ticket names a relay that is not one of the public ones that `fetch` uses. \
                   It would see the address of this device, but no file. Allow it with --relay, or \
                   use none with --direct";
    // The address stays out of the command, as a shell would read what is in it.
    let again = "peerdrop sendme receive --ticket TICKET_FILE --into FOLDER --relay URL";
    Err(Reply::fail(Exit::Unreachable, "relay_not_allowed", message)
        .with("relay", other.to_string())
        .untrusted(&["relay"])
        .next_with(again, &["TICKET_FILE", "FOLDER", "URL", APPROVAL]))
}

async fn receive(
    ticket: &Ticket,
    relays: &[RelayUrl],
    folder: &Folder,
    bounds: &Bounds,
    stop: Cancel,
) -> Result<Reply> {
    // A new identity, no lookup and no other relay: only those that the ticket
    // names hear of this device.
    let way = match relays {
        [] => RelayMode::Disabled,
        relays => RelayMode::Custom(RelayMap::from_iter(relays.iter().cloned())),
    };
    let endpoint = Endpoint::builder(presets::Minimal).relay_mode(way);
    let endpoint = (endpoint.bind().await)
        .map_err(|error| Reply::fail(Exit::Failed, "io", error.to_string()))?;
    let ended = fetch(&endpoint, ticket, relays, folder, bounds, stop).await;
    endpoint.close().await;
    ended
}

async fn fetch(
    endpoint: &Endpoint,
    ticket: &Ticket,
    relays: &[RelayUrl],
    folder: &Folder,
    bounds: &Bounds,
    stop: Cancel,
) -> Result<Reply> {
    let incoming = peerdrop_sendme::receive(endpoint, ticket, relays, stop.clone()).await?;
    if !bounds.quiet {
        let bytes: u64 = incoming.files().iter().filter_map(|file| file.size).sum();
        eprintln!("offered: {} files, {bytes} bytes", incoming.files().len());
    }
    let delivery = folder.delivery("sendme", &incoming.id);
    let mut accepted = Accepted::new(Box::new(delivery.clone()), stop);
    accepted.events = bounds.events();
    let report = incoming.accept(accepted).await;
    let reply = match report.error {
        Some(error) if !report.items.iter().any(|item| item.result.arrived()) => error.into(),
        error => {
            let items: Vec<_> = (report.items.into_iter())
                .map(|item| (item.path, item.result))
                .collect();
            arrived(&items, error == Some(Error::Cancelled), Some(&delivery))
        }
    };
    Ok(with_path(over_iroh_bytes(reply), report.path.as_ref()))
}

impl From<Error> for Reply {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        match error {
            Error::NotATicket => Self::fail(Exit::Usage, "ticket_damaged", message),
            Error::Unsupported(_) => declined(DeclineReason::Unsupported).with("message", message),
            Error::RelayNotAllowed => Self::fail(Exit::Unreachable, "relay_not_allowed", message),
            Error::Unreachable => {
                let message = "the sender could not be reached. sendme has to run there still, and \
                               the ticket has to hold an address or a relay";
                Self::fail(Exit::Unreachable, "connection_lost", message)
            }
            Error::TimedOut => Self::fail(Exit::Unreachable, "timeout", message),
            Error::ConnectionLost => Self::fail(Exit::Unreachable, "connection_lost", message),
            Error::NotFound => Self::fail(Exit::Conflict, "delivery_gone", message),
            Error::Damaged | Error::Protocol(_) => Self::fail(Exit::Failed, "protocol", message),
            Error::Cancelled => Self::fail(Exit::Cancelled, "cancelled", message),
            Error::Declined(DeclineReason::TooLarge) => {
                let message = "it is more than --max-bytes, or too many files";
                declined(DeclineReason::TooLarge).with("message", message)
            }
            Error::Declined(reason) => declined(reason).with("message", "it cannot be saved here"),
            Error::Invalid(_) => Self::fail(Exit::Usage, "usage", message),
            Error::NoNetwork => Self::fail(Exit::Unreachable, "connection_lost", message),
            Error::RelayUnreachable => {
                let message = "the relay could not be reached. Try again, name another with \
                               --relay, or use none with --direct";
                Self::fail(Exit::Unreachable, "connection_lost", message)
            }
            Error::NobodyCame => Self::fail(Exit::Unreachable, "timeout", message),
            Error::Source => Self::fail(Exit::Failed, "source_changed", message),
            Error::NotSaved(_) => Self::fail(Exit::Failed, "io", message),
            _ => Self::fail(Exit::Failed, "failed", message),
        }
    }
}

#[test]
fn files_that_are_gone_have_the_exit_code_of_other_commands() {
    assert_eq!(Reply::from(Error::NotFound).exit, Exit::Conflict);
}

#[test]
fn only_known_relays_are_used() {
    let relay = |url: &str| url.parse::<RelayUrl>().unwrap();
    let ours = iroh::defaults::prod::default_relay_map().urls::<Vec<_>>();
    let public = vec![ours[0].clone()];
    let other = vec![relay("https://relay.example./")];
    let both = [public.clone(), other.clone()].concat();
    assert_eq!(allowed(public.clone(), vec![], false).unwrap(), public);
    assert!(allowed(other.clone(), vec![], false).is_err());
    let private = vec![relay("https://relay.example./?made-up")];
    let refused = allowed(private.clone(), other.clone(), false).unwrap_err();
    assert_eq!(refused.get("relay"), Some(&json!(other[0].as_str())));
    assert!(!refused.line().contains("made-up"));
    assert!(
        refused
            .get("next")
            .unwrap()
            .to_string()
            .contains("--direct")
    );
    assert_eq!(
        allowed(private.clone(), private.clone(), false).unwrap(),
        private
    );
    assert!(allowed(both.clone(), vec![], false).is_err());
    assert_eq!(allowed(both.clone(), other, false).unwrap(), both);
    assert!(allowed(both, vec![], true).unwrap().is_empty());
}
