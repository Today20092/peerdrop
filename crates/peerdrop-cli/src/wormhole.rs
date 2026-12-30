//! `wormhole`: exchanges files with Magic Wormhole programs, over the adapter
//! `peerdrop-wormhole`. None of it is PeerDrop: its codes are not those of
//! `serve` and `pair`, there is no `retry`, and what the other program says is
//! never called `saved`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use peerdrop::wire::DeclineReason;
use peerdrop::{Accepted, Cancel, Canceller, Event, Events, Folder, FolderOptions, SendEnd};
use peerdrop_wormhole::{
    Error, Listing, Options, PUBLIC_MAILBOX, PUBLIC_RELAY, SendReport, Staging, Transit, allocate,
};
use serde_json::json;

use crate::home::Home;
use crate::links::read_wormhole_code;
use crate::localsend::{acknowledged, arrived, files_alone};
use crate::reply::{Exit, Reply, Result, declined};
use crate::serve::say;
use crate::transfer::{show, with_left_out, with_path};

/// The most files of a folder that is received: their names are held in memory.
const MAX_FILES: u64 = 100_000;

#[derive(Debug, clap::Subcommand)]
pub enum WormholeCommand {
    /// Make a code and send files to whoever types it
    ///
    /// The first line holds the code, and the last one how it ended. Give the
    /// code only to the person who should get the files: it works once. An
    /// interrupted send cannot go on, as Magic Wormhole has no way to.
    ///
    /// Example: peerdrop wormhole send ./report.pdf --timeout 10m
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        how: How,
    },
    /// Receive by a code, into a folder
    ///
    /// The code is the yes: nobody is asked again.
    ///
    /// Example: peerdrop wormhole receive --code code.txt --into ./inbox
    Receive {
        /// The file that holds the code or the `wormhole-transfer:` link, or
        /// `-` to type it. Others can read a command line
        #[arg(long, value_name = "CODE_FILE")]
        code: String,
        /// The folder. A file never takes the place of one that is there
        #[arg(long, value_name = "FOLDER")]
        into: PathBuf,
        /// The most bytes it may bring
        #[arg(long, value_name = "BYTES")]
        max_bytes: Option<u64>,
        #[command(flatten)]
        how: How,
    },
}

#[derive(Debug, clap::Args)]
pub struct How {
    /// The mailbox server where the two sides meet. Both need the same one.
    /// By default the public one of Magic Wormhole
    #[arg(long, value_name = "URL", default_value = PUBLIC_MAILBOX, hide_default_value = true)]
    server: String,
    /// The relay for when no direct connection works, as HOST:PORT. By default
    /// the public one of Magic Wormhole
    #[arg(long, value_name = "RELAY", default_value = PUBLIC_RELAY, hide_default_value = true)]
    relay: String,
    /// Use no relay, also not one that the other side names
    #[arg(long, conflicts_with = "relay")]
    direct: bool,
    #[command(flatten)]
    bounds: Bounds,
}

/// How long a transfer over another protocol may take, and what it shows.
#[derive(Debug, clap::Args)]
pub struct Bounds {
    /// Stop after this long, for example 10m
    #[arg(long, value_parser = crate::duration, value_name = "TIME")]
    pub timeout: Option<Duration>,
    /// Print no progress on stderr
    #[arg(long)]
    pub quiet: bool,
}

impl How {
    fn options(&self) -> Options {
        let mut options = Options::default();
        options.mailbox.clone_from(&self.server);
        options.transit = match self.direct {
            true => Transit::DirectOnly,
            false => Transit::DirectOrRelay(self.relay.clone()),
        };
        options
    }
}

impl Bounds {
    pub fn events(&self) -> Events {
        let (quiet, last) = (self.quiet, Mutex::new(None));
        Events::new(move |event: Event| {
            if !quiet {
                show(&event, &last);
            }
        })
    }

    /// Runs `work` to its end, which Ctrl+C and the timeout bring about early.
    pub async fn run(&self, work: impl AsyncFnOnce(Cancel) -> Result<Reply>) -> Result<Reply> {
        let stop = Canceller::default();
        let work = work(stop.token());
        tokio::pin!(work);
        let late = async {
            match self.timeout {
                Some(time) => tokio::time::sleep(time).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(late);
        let mut timed_out = false;
        let ended = loop {
            tokio::select! {
                ended = &mut work => break ended,
                () = &mut late, if !timed_out => {
                    timed_out = true;
                    stop.cancel();
                }
                Ok(()) = tokio::signal::ctrl_c() => stop.cancel(),
            }
        };
        let cut_off = |reply: &Reply| timed_out && reply.reason() == Some("cancelled");
        match ended {
            // The rest of the reply stays: it says what was saved by then.
            Ok(mut reply) | Err(mut reply) if cut_off(&reply) => {
                reply.exit = Exit::Unreachable;
                let message = peerdrop::Error::Timeout.to_string();
                Err(reply.with("reason", "timeout").with("message", message))
            }
            ended => ended,
        }
    }
}

pub async fn run(home: &Home, command: WormholeCommand) -> Result<Reply> {
    match command {
        WormholeCommand::Send { paths, how } => {
            let ended = how
                .bounds
                .run(async |stop| send(&paths, &how, stop).await)
                .await;
            Ok(ended.unwrap_or_else(|reply| reply).with("event", "ended"))
        }
        WormholeCommand::Receive {
            code,
            into,
            max_bytes,
            how,
        } => {
            let code = read_wormhole_code(&code)?;
            let options = FolderOptions {
                max_bytes,
                ..FolderOptions::default()
            };
            let folder = Folder::open(std::path::absolute(into)?, options)?;
            let most = max_bytes.unwrap_or(u64::MAX);
            let staging = Staging::new(home.wormhole()?, most, MAX_FILES);
            how.bounds
                .run(async |stop| receive(code, folder, staging, &how, stop).await)
                .await
        }
    }
}

async fn send(paths: &[PathBuf], how: &How, stop: Cancel) -> Result<Reply> {
    let (files, left_out) = files_alone(paths)?;
    let pending = allocate(files, how.options(), stop).await?;
    say("code", &Reply::ok(json!({ "code": pending.code.expose() })));
    let report = pending.send(how.bounds.events()).await;
    Ok(with_left_out(sent_reply(report), left_out))
}

fn sent_reply(report: SendReport) -> Reply {
    if report.declined {
        return declined(DeclineReason::UserDeclined);
    }
    let went = |end: &SendEnd| matches!(end, SendEnd::Received | SendEnd::Unconfirmed);
    let reply = match report.error {
        // Bytes that may be there matter more than why nobody said so.
        Some(error) if !report.items.iter().any(|sent| went(&sent.end)) => {
            let wrong = error == Error::WrongCode;
            let reply = Reply::from(error);
            match wrong {
                true => reply.with(
                    "message",
                    "someone typed a wrong code, which ends this one; send again",
                ),
                false => reply,
            }
        }
        _ => {
            let items = report.items.into_iter().map(|sent| (sent.path, sent.end));
            acknowledged(items, report.cancelled, "the other program")
        }
    };
    with_path(reply, report.path.as_ref())
}

async fn receive(
    code: peerdrop_wormhole::Code,
    folder: Folder,
    staging: Staging,
    how: &How,
    stop: Cancel,
) -> Result<Reply> {
    let incoming = peerdrop_wormhole::receive(code, how.options(), stop.clone()).await?;
    if !how.bounds.quiet {
        match &incoming.listing {
            Listing::File { name, size } => {
                eprintln!("offered: {}, {size} bytes", peerdrop::path::visible(name));
            }
            Listing::Folder {
                name, files, bytes, ..
            } => {
                let name = peerdrop::path::visible(name);
                eprintln!("offered: the folder {name}, {files} files, {bytes} bytes");
            }
            _ => {}
        }
    }
    // Nothing names the sender, so no delivery of another run is this one.
    let delivery = folder.delivery("wormhole", &incoming.id);
    let mut accepted = Accepted::new(Box::new(delivery.clone()), stop);
    accepted.events = how.bounds.events();
    let report = incoming.accept(accepted, Some(staging)).await;
    let reply = match report.error {
        Some(error) if !report.items.iter().any(|item| item.result.arrived()) => error.into(),
        _ => {
            let items: Vec<_> = (report.items.into_iter())
                .map(|item| (item.path, item.result))
                .collect();
            arrived(&items, report.cancelled, Some(&delivery))
        }
    };
    Ok(with_path(reply, report.path.as_ref()))
}

impl From<Error> for Reply {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        match error {
            Error::Invalid(_) => Self::fail(Exit::Usage, "usage", message),
            Error::ServerNotAllowed => {
                let message = "the link names another mailbox server. If you trust it, give it \
                               with --server, and /v1 at its end";
                Self::fail(Exit::Usage, "usage", message)
            }
            Error::Unsupported(_) => declined(DeclineReason::Unsupported).with("message", message),
            Error::Server(_) | Error::Connection(_) => {
                Self::fail(Exit::Unreachable, "connection_lost", message)
            }
            Error::CodeInUse | Error::WrongCode => {
                let message = "that code is wrong or was used; it works once, so ask for a new one";
                Self::fail(Exit::Declined, "code_wrong", message)
            }
            Error::TimedOut(_) => Self::fail(Exit::Unreachable, "timeout", message),
            Error::GaveUp | Error::Cancelled => Self::fail(Exit::Cancelled, "cancelled", message),
            Error::Protocol(_) => Self::fail(Exit::Failed, "protocol", message),
            Error::Source => Self::fail(Exit::Failed, "source_changed", message),
            Error::TooLarge | Error::Declined(DeclineReason::TooLarge) => {
                let message = "it is more than --max-bytes, or too many files";
                declined(DeclineReason::TooLarge).with("message", message)
            }
            Error::Declined(reason) => {
                let message = "it cannot be saved here";
                declined(reason).with("message", message)
            }
            Error::NotSaved(_) | Error::Staging(_) => Self::fail(Exit::Failed, "io", message),
            _ => Self::fail(Exit::Failed, "failed", message),
        }
    }
}

#[tokio::test]
async fn a_timeout_still_says_what_was_saved() {
    let bounds = Bounds {
        timeout: Some(Duration::ZERO),
        quiet: true,
    };
    let work = async |stop: Cancel| {
        stop.cancelled().await;
        Ok(Reply::from(Error::Cancelled).with("saved", vec!["a.txt"]))
    };
    let reply = bounds.run(work).await.expect_err("it was cut off");
    assert_eq!(
        (reply.exit, reply.reason()),
        (Exit::Unreachable, Some("timeout"))
    );
    assert_eq!(reply.get("saved"), Some(&json!(["a.txt"])));
}
