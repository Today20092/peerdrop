//! `sendme`: receives from the sendme program, over the adapter
//! `peerdrop-sendme`. None of it is PeerDrop: a ticket is no PeerDrop link, and
//! there is no `retry`.

use std::path::PathBuf;

use iroh::endpoint::{RelayMode, presets};
use iroh::{Endpoint, RelayMap, RelayUrl};
use peerdrop::wire::DeclineReason;
use peerdrop::{Accepted, Cancel, Folder, FolderOptions};
use peerdrop_sendme::{Error, Ticket};

use crate::links::read_ticket;
use crate::localsend::arrived;
use crate::reply::{APPROVAL, Exit, Reply, Result, declined};
use crate::transfer::with_path;
use crate::wormhole::Bounds;

#[derive(Debug, clap::Subcommand)]
pub enum SendmeCommand {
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
    let SendmeCommand::Receive {
        ticket,
        into,
        max_bytes,
        relays,
        direct,
        bounds,
    } = command;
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
    Ok(with_path(reply, report.path.as_ref()))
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
    assert!(allowed(both.clone(), vec![], false).is_err());
    assert_eq!(allowed(both.clone(), other, false).unwrap(), both);
    assert!(allowed(both, vec![], true).unwrap().is_empty());
}
