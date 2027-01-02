//! `peerdrop`: sends and receives files directly between two machines, for
//! scripts and agents. The protocol is in the `peerdrop` library; this is the
//! command line over it.

// The macros of std with these names panic once the program that reads the output is gone, as
// after `| head -1`. That must neither stop a transfer nor change the exit code.
macro_rules! println {
    ($($text:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($text)*);
    }};
}
macro_rules! eprintln {
    ($($text:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($text)*);
    }};
}

mod describe;
mod doctor;
mod grant;
mod home;
mod keys;
mod links;
mod localsend;
mod network;
mod pair;
mod relay;
mod reply;
mod sendme;
mod serve;
mod service;
mod tokens;
mod trace;
mod transfer;
mod volunteer;
mod wormhole;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::error::{ContextKind, ContextValue};
use clap::{CommandFactory, Parser, Subcommand};
use peerdrop::v2::{Code, PauseReason};
use serde_json::json;

use crate::home::Home;
use crate::reply::{Exit, Reply, Result};
use crate::transfer::{FetchArgs, SendArgs, Trying};

/// Sends and receives files directly between two machines.
///
/// Every command prints one JSON object on stdout (`serve`, `pair`,
/// `localsend receive`, `wormhole send`, `sendme send` and `relay run` print one per event) and says the rest on stderr. `ok` tells success, `reason` is a stable
/// code to act on, and `next` holds the commands that go on from there.
/// `peerdrop describe` lists every command, reason and exit code.
#[derive(Debug, Parser)]
#[command(name = "peerdrop", version, propagate_version = true)]
struct Cli {
    /// Where the identity, tokens and transfers are kept [default: ~/.peerdrop]
    #[arg(
        long,
        env = "PEERDROP_HOME",
        global = true,
        value_name = "FOLDER",
        hide_env_values = true
    )]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Send files and folders, and wait until the receiver has saved them
    ///
    /// Example: peerdrop send ./report.pdf ./photos --to inbox.secret
    Send(SendArgs),
    /// Fetch what a link shares, into a folder
    ///
    /// Example: peerdrop fetch --from album.secret --into ./album
    Fetch(FetchArgs),
    /// Ask the receiver whether a transfer arrived. Sends no files
    ///
    /// Uses the original link and route settings, including `--local`.
    ///
    /// Example: peerdrop check nightly-report-3
    Check {
        /// The `id` that `send` or `fetch` printed
        #[arg(value_parser = id)]
        id: String,
        /// If it still runs, wait for its end up to this long, for example 10m
        #[arg(long, value_parser = duration, value_name = "TIME")]
        wait: Option<Duration>,
    },
    /// Go on with a transfer that did not finish. What arrived is not sent again
    ///
    /// Uses the original link and route settings, including `--local`.
    ///
    /// Example: peerdrop retry nightly-report-3
    Retry {
        /// The `id` that `send` or `fetch` printed
        #[arg(value_parser = id)]
        id: String,
        /// Allow this retry to send even if the receiver no longer knows what
        /// arrived. Ask the user each time because it may save a second copy
        #[arg(long)]
        accept_copy: bool,
        /// Send no faster than RATE, as `send --max-rate`: for example 500K,
        /// 2M or 1G (K is 1024). A retry does not remember the first one's,
        /// and a retry of a fetch has nothing to send
        #[arg(long, value_parser = rate, value_name = "RATE")]
        max_rate: Option<std::num::NonZeroU64>,
        #[command(flatten)]
        trying: Trying,
    },
    /// Stop a running transfer for good. Finished files stay
    ///
    /// Example: peerdrop cancel nightly-report-3
    Cancel {
        /// The `id` of the transfer
        #[arg(value_parser = id)]
        id: String,
        /// Cancel only this item, by its path as `send` and `serve` show it, or its id.
        /// The others go on. Can be given more than once
        #[arg(long = "item", value_name = "PATH")]
        items: Vec<String>,
    },
    /// Stop a running transfer, and keep what arrived: `retry` on the side
    /// that started it goes on from there
    ///
    /// Example: peerdrop pause nightly-report-3
    Pause {
        /// The `id` of the transfer
        #[arg(value_parser = id)]
        id: String,
        /// Tell the peer the app moved to the background
        #[arg(long, conflicts_with = "items")]
        backgrounded: bool,
        /// Pause only this item, by its path as `send` and `serve` show it, or its id. The
        /// others go on. Can be given more than once
        #[arg(long = "item", value_name = "PATH")]
        items: Vec<String>,
    },
    /// Show the transfers started here, newest first
    ///
    /// Example: peerdrop list --limit 5
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// What `serve` received and shared here instead
        #[arg(long)]
        served: bool,
        /// Only the times and saved counts of completed incoming deliveries
        #[arg(long, conflicts_with = "served")]
        arrivals: bool,
    },
    /// Receive files, and let others fetch what you share
    ///
    /// Example: peerdrop serve --timeout 1h
    Serve(serve::ServeArgs),
    /// Allow another program one thing: to send into one folder, or to fetch
    /// one share
    #[command(subcommand)]
    Token(tokens::TokenCommand),
    /// Show the offers that wait for an answer
    ///
    /// Example: peerdrop pending
    Pending {
        /// Inspect up to 50 items of this offer without accepting it
        #[arg(long, value_parser = id)]
        id: Option<String>,
        /// Continue at next_offset from the preceding page
        #[arg(long, requires = "id")]
        offset: Option<usize>,
    },
    /// Accept a waiting offer, or a pairing
    ///
    /// Example: peerdrop approve QUESTION --item=photos/cover.jpg
    Approve {
        /// The id from `pending`, or of an `asked` event
        #[arg(value_parser = id)]
        id: String,
        /// Accept only this exact offered path. Repeat for several items.
        /// A directory does not select its contents
        #[arg(long = "item", value_name = "PATH")]
        items: Vec<String>,
    },
    /// Refuse a waiting offer, or a pairing
    ///
    /// Example: peerdrop decline QUESTION
    Decline {
        /// The id from `pending`, or of an `asked` event
        #[arg(value_parser = id)]
        id: String,
    },
    /// Let two devices know each other from now on, so that `send --to PEER_ID`
    /// finds the other one, and it sees who asks. Its person still has to accept
    #[command(subcommand)]
    Pair(pair::PairCommand),
    /// Let one paired device leave files in one folder without a question each
    /// time. An experiment: nobody has reviewed it
    #[command(subcommand)]
    Grant(grant::GrantCommand),
    /// End a pairing on this side, with its grant and what runs on it. A token that
    /// the device got from you still works after that
    ///
    /// Example: peerdrop unpair laptop
    Unpair {
        /// The device's id or name from `pair list`
        peer: String,
        /// Also revoke the tokens that are for this device alone
        #[arg(long)]
        revoke_tokens: bool,
    },
    /// Find peers that show themselves on this network
    ///
    /// Example: peerdrop discover --time 10s
    Discover {
        /// How long to look
        #[arg(long, default_value = "3s", value_parser = duration, value_name = "TIME")]
        time: Duration,
    },
    /// Exchange files with the LocalSend app on this network. It is not
    /// PeerDrop: it proves no identity that you paired with, and cannot resume
    #[command(subcommand)]
    Localsend(localsend::LocalSendCommand),
    /// Exchange files with a Magic Wormhole program, by a code that one person
    /// tells the other. It is not PeerDrop: it uses the public servers of Magic
    /// Wormhole, and its codes are not those of `serve` and `pair`. Nobody
    /// outside the project has reviewed its security
    #[command(subcommand)]
    Wormhole(wormhole::WormholeCommand),
    /// Exchange files with the sendme program, by its ticket. It is not PeerDrop,
    /// and nobody outside the project has reviewed its security
    #[command(subcommand)]
    Sendme(sendme::SendmeCommand),
    /// Check this machine and its network, and print facts that are safe to pass on
    ///
    /// These are counts and fixed words, but no name, id, address, link or token.
    /// For one transfer, give `--trace-out` to the command that runs it.
    ///
    /// Example: peerdrop doctor
    Doctor {
        #[command(flatten)]
        network: network::Network,
    },
    /// Run a volunteer relay for other people's transfers: `relay run`,
    /// `relay check`, `relay status`, `relay stop`, `relay install`, `relay uninstall`
    #[command(subcommand)]
    Relay(relay::RelayCommand),
    /// Choose where the identity key is: in this home, or in the system's store.
    /// An experiment: nobody outside the project has reviewed it
    #[command(subcommand)]
    Keys(keys::KeysCommand),
    /// Show this machine's id, and whether it serves
    ///
    /// Example: peerdrop id
    Id,
    /// Print the skill that teaches an agent to use this version, or install it
    ///
    /// Example: peerdrop skill --into ~/.claude/skills
    Skill {
        /// Write it to peerdrop/SKILL.md in this folder of skills. A file there
        /// that differs is kept beside it, as SKILL.md.1.bak
        #[arg(long, value_name = "SKILLS_FOLDER")]
        into: Option<PathBuf>,
    },
    /// Print every command, option, reason and exit code as JSON
    ///
    /// Example: peerdrop describe send
    Describe {
        /// Only this command, for example `send` or `token create`
        command: Vec<String>,
        /// What this reason means and what to do about it
        #[arg(long, value_name = "REASON", conflicts_with = "command")]
        reason: Option<String>,
        /// Only the name of each command, what it does and what it changes
        #[arg(long, conflicts_with = "reason")]
        brief: bool,
    },
}

const SKILL: &str = include_str!("../skill/SKILL.md");

/// On a thread of its own: the commands need more stack than the 1 MiB that a
/// main thread has on Windows. Linux gives it 8 MiB.
fn main() -> ExitCode {
    let thread = std::thread::Builder::new().stack_size(8 << 20);
    let command = thread.spawn(command).expect("a thread for the command");
    // A panic has said why, and 101 is the code of one.
    command.join().unwrap_or(ExitCode::from(101))
}

#[tokio::main]
async fn command() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if !error.use_stderr() => {
            // --help and --version.
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(mut error) => {
            // clap repeats the rejected value before the parser's own message.
            if let Some(ContextValue::String(arg)) = error.get(ContextKind::InvalidArg)
                && (arg.starts_with("--relay ") || arg.starts_with("--lookup "))
                && let Some(ContextValue::String(value)) = error.get(ContextKind::InvalidValue)
                && value.contains(['@', '?', '#'])
            {
                error.insert(
                    ContextKind::InvalidValue,
                    ContextValue::String("***".into()),
                );
            }
            // A secret can be in what was typed.
            let typed: Vec<_> = (std::env::args_os())
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let clean = |text: &str| {
                let wormhole = typed.iter().any(|arg| arg == "wormhole");
                let codes = typed.iter().filter(|arg| {
                    Code::parse(arg).is_ok()
                        || links::is_ticket(arg)
                        || (wormhole && links::is_wormhole_code(arg))
                });
                codes.fold(reply::redact(text), |text, code| text.replace(code, "***"))
            };
            let message = clean(&error.to_string());
            let _ = std::io::stderr().write_all(message.as_bytes());
            // Up to the empty line before the usage, so with the missing options.
            let lines = message.lines().take_while(|line| !line.is_empty());
            let message = lines.map(str::trim).collect::<Vec<_>>().join(" ");
            let message = message.replace("error: ", "");
            return end(&usage(&error, message, clean));
        }
    };
    let quiet = matches!(&cli.command, Command::Serve(args) if args.no_events);
    let reply = run(cli).await.unwrap_or_else(|reply| reply);
    if quiet {
        ExitCode::from(reply.exit as u8)
    } else {
        end(&reply)
    }
}

/// A wrong command line, with what is wrong in fields of their own.
fn usage(error: &clap::Error, message: String, clean: impl Fn(&str) -> String) -> Reply {
    // A value such as `--inbox install` is not a subcommand.
    let mut about = "peerdrop describe".to_owned();
    if let Ok(parsed) = Cli::command().ignore_errors(true).try_get_matches() {
        let mut args = &parsed;
        while let Some((name, child)) = args.subcommand() {
            about.push(' ');
            about.push_str(name);
            args = child;
        }
    }
    let mut reply = Reply::fail(Exit::Usage, "usage", message);
    for (kind, field) in [
        (ContextKind::InvalidArg, "argument"),
        (ContextKind::InvalidSubcommand, "argument"),
        (ContextKind::ValidValue, "valid"),
        (ContextKind::SuggestedArg, "suggestion"),
        (ContextKind::SuggestedSubcommand, "suggestion"),
        (ContextKind::SuggestedValue, "suggestion"),
    ] {
        let words = match error.get(kind) {
            Some(ContextValue::String(word)) => vec![clean(word)],
            // clap puts the closest one last.
            Some(ContextValue::Strings(words)) if field == "suggestion" => {
                words.iter().rev().map(|w| clean(w)).collect()
            }
            Some(ContextValue::Strings(words)) => words.iter().map(|w| clean(w)).collect(),
            _ => continue,
        };
        reply = reply.with(field, words);
    }
    reply.next(about)
}

fn end(reply: &Reply) -> ExitCode {
    println!("{}", reply.line());
    ExitCode::from(reply.exit as u8)
}

async fn run(cli: Cli) -> Result<Reply> {
    // These two need no home, so they work before anything is set up.
    match &cli.command {
        Command::Describe {
            reason: Some(reason),
            ..
        } => return describe::explain(reason),
        Command::Describe { command, brief, .. } => {
            return describe::describe(&Cli::command(), &command.join(" "), *brief);
        }
        Command::Skill { into } => return skill(into.clone()),
        _ => {}
    }
    if let Some(home) = &cli.home
        && std::env::var_os("PEERDROP_HOME").as_deref() != Some(home.as_os_str())
    {
        let home = std::path::absolute(home)?.display().to_string();
        let _ = reply::HOME_FLAG.set(home);
    }
    if let Command::Keys(command) = cli.command {
        return keys::run(&Home::prepare(cli.home)?, command);
    }
    let home = Home::open(cli.home)?;
    let _ = volunteer::DIR.set(home.folder().join("relays"));
    dispatch(&home, cli.command).await
}

async fn dispatch(home: &Home, command: Command) -> Result<Reply> {
    let home = home.clone();
    // A test has its folders among the temporary ones, which on Windows are
    // among the settings below the real home folder.
    #[cfg(debug_assertions)]
    if let Some(user) = std::env::var_os("PEERDROP_TEST_USER_HOME") {
        peerdrop::v2::grants::see_home_as(user.into());
    }
    // These open sockets of their own, on all addresses.
    #[cfg(debug_assertions)]
    if std::env::var_os("PEERDROP_TEST_LOOPBACK").is_some()
        && let Command::Localsend(_) | Command::Wormhole(_) | Command::Sendme(_) | Command::Relay(_) =
            command
    {
        let message = "PEERDROP_TEST_LOOPBACK is set, and this command can't be kept to loopback";
        return Err(Reply::fail(Exit::Usage, "usage", message));
    }
    match command {
        Command::Send(args) => transfer::send(&home, args).await,
        Command::Fetch(args) => transfer::fetch(&home, args).await,
        Command::Check { id, wait } => transfer::check(&home, &id, wait).await,
        Command::Retry {
            id,
            accept_copy,
            max_rate,
            mut trying,
        } => {
            trying.max_rate = max_rate;
            transfer::retry(&home, &id, accept_copy, &trying).await
        }
        Command::Cancel { id, items } if items.is_empty() => transfer::cancel(&home, &id).await,
        Command::Cancel { id, items } => transfer::stop(&home, &id, None, items).await,
        Command::Pause {
            id,
            items,
            backgrounded,
        } => {
            let reason = if backgrounded {
                PauseReason::Backgrounded
            } else {
                PauseReason::UserPaused
            };
            transfer::stop(&home, &id, Some(reason), items).await
        }
        Command::List {
            limit,
            arrivals: true,
            ..
        } => serve::arrivals(&home, limit),
        Command::List {
            limit,
            served: true,
            ..
        } => serve::served(&home, limit),
        Command::List { limit, .. } => transfer::list(&home, limit),
        Command::Serve(args) => serve::serve(&home, args).await,
        Command::Token(command) => tokens::run(&home, command),
        Command::Pending {
            id: Some(id),
            offset,
        } => serve::answer(&home, &id, serve::Action::Inspect(offset.unwrap_or(0))).await,
        Command::Pending { id: None, .. } => serve::pending(&home),
        Command::Approve { id, items } => {
            serve::answer(&home, &id, serve::Action::Approve(items)).await
        }
        Command::Decline { id } => serve::answer(&home, &id, serve::Action::Decline).await,
        Command::Pair(command) => pair::run(&home, command).await,
        Command::Grant(command) => grant::run(&home, command),
        Command::Unpair {
            peer,
            revoke_tokens,
        } => pair::unpair(&home, &peer, revoke_tokens),
        Command::Doctor { network } => doctor::doctor(&home, &network).await,
        Command::Discover { time } => transfer::discover(&home, time).await,
        Command::Localsend(command) => localsend::run(&home, command).await,
        Command::Wormhole(command) => wormhole::run(&home, command).await,
        Command::Sendme(command) => sendme::run(command).await,
        Command::Relay(command) => relay::run(&home, command).await,
        Command::Id => {
            let peer = peer_id(&home.key()?);
            let serving = home.serving()?.is_some();
            Ok(Reply::ok(json!({ "peer": peer, "serving": serving })))
        }
        Command::Describe { .. } | Command::Skill { .. } | Command::Keys(_) => {
            unreachable!("answered above")
        }
    }
}

/// Prints the skill as it is: the one output that is not JSON, as it is a
/// file's content.
fn skill(into: Option<PathBuf>) -> Result<Reply> {
    let Some(folder) = into else {
        return Ok(Reply::ok(json!({ "skill": SKILL })));
    };
    let folder = std::path::absolute(folder.join("peerdrop"))?;
    std::fs::create_dir_all(&folder)?;
    let file = folder.join("SKILL.md");
    let before = match std::fs::read(&file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        before => Some(before?),
    };
    let reply = Reply::ok(json!({ "installed": file.display().to_string() }));
    let Some(before) = before else {
        std::fs::write(&file, SKILL)?;
        return Ok(reply.with("change", "created"));
    };
    if before == SKILL.as_bytes() {
        return Ok(reply.with("change", "unchanged"));
    }
    // It may hold what the user wrote. Not named .md, so no agent loads it.
    let mut kept = (1..).map(|n| folder.join(format!("SKILL.md.{n}.bak")));
    let kept = kept.find(|path| !path.exists()).unwrap_or_default();
    std::fs::copy(&file, &kept)?;
    std::fs::write(&file, SKILL)?;
    let reply = reply.with("change", "updated");
    Ok(reply.with("kept", kept.display().to_string()))
}

/// The id other peers know a key by.
fn peer_id(key: &[u8; 32]) -> String {
    iroh::SecretKey::from_bytes(key).public().to_string()
}

/// The id of a transfer, question or token, checked before anything uses it.
fn id(text: &str) -> std::result::Result<String, String> {
    match peerdrop::check_id(text) {
        Ok(()) => Ok(text.to_owned()),
        Err(_) => Err("an id has 1 to 64 letters, digits, `-` or `_`".into()),
    }
}

/// A time such as 90s, 10m, 2h or 7d.
fn duration(text: &str) -> std::result::Result<Duration, String> {
    let wrong = || format!("{text} is not a time; write it like 90s, 10m, 2h or 7d");
    let unit = text.chars().last().ok_or_else(wrong)?;
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        _ => return Err(wrong()),
    };
    let number: u64 = text[..text.len() - 1].parse().map_err(|_| wrong())?;
    let total = number
        .checked_mul(seconds)
        .filter(|s| (1..=366 * 86400).contains(s));
    total.map(Duration::from_secs).ok_or_else(wrong)
}

/// Bytes per second: a number with K, M or G after it, in steps of 1024.
fn rate(text: &str) -> std::result::Result<std::num::NonZeroU64, String> {
    let wrong = || format!("{text} is not a rate; write it like 500K, 2M or 1G (bytes per second)");
    let unit = text.chars().last().ok_or_else(wrong)?;
    let step = match unit.to_ascii_uppercase() {
        'K' => 1 << 10,
        'M' => 1 << 20,
        'G' => 1 << 30,
        _ => return Err(wrong()),
    };
    let number: u64 = text[..text.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| wrong())?;
    let bytes = number.checked_mul(step).and_then(std::num::NonZeroU64::new);
    bytes.ok_or_else(wrong)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_sound() {
        Cli::command().debug_assert();
    }

    #[test]
    fn spoken_codes_exclude_execute_bits() {
        for line in [
            "peerdrop serve --inbox in --experimental-code --experimental-exec",
            "peerdrop send file --experimental-code code --experimental-exec",
        ] {
            let args = line.split_whitespace();
            let error = Cli::command().try_get_matches_from(args).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn times_need_a_unit_and_an_end() {
        assert_eq!(duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("7d"), Ok(Duration::from_secs(604_800)));
        for wrong in ["", "5", "0s", "-1s", "1w", "999999999d", "é"] {
            assert!(duration(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn rates_count_in_steps_of_1024() {
        assert_eq!(rate("500K").unwrap().get(), 512_000);
        assert_eq!(rate("2m").unwrap().get(), 2_097_152);
        assert_eq!(rate("1G").unwrap().get(), 1_073_741_824);
        for wrong in ["", "5", "0K", "-1K", "1.5M", "1T", "99999999999999G", "é"] {
            assert!(rate(wrong).is_err(), "{wrong}");
        }
    }

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn page(path: &str) -> String {
        std::fs::read_to_string(root().join(path)).unwrap()
    }

    /// `--help` of every command shows one line that can run.
    #[test]
    fn every_command_has_an_example_and_says_what_it_changes() {
        fn leaves(command: &clap::Command, name: &str, all: &mut Vec<(String, String)>) {
            for sub in command.get_subcommands() {
                let name = format!("{name} {}", sub.get_name());
                if !sub.is_subcommand_required_set() {
                    all.push((name.clone(), describe::example(sub).unwrap_or_default()));
                }
                leaves(sub, &name, all);
            }
        }
        let mut all = Vec::new();
        leaves(&Cli::command(), "peerdrop", &mut all);
        assert!(all.len() > 25);
        for (name, example) in all {
            assert!(example.starts_with(&name), "{name}: `{example}`");
            let right = Cli::command().try_get_matches_from(example.split_whitespace());
            assert!(right.is_ok(), "{name}: `{example}`");
            assert!(describe::facts(&name).is_some(), "{name} is not in FACTS");
        }
    }

    const GUIDE: &str = "docs/commands.md";
    const TRIALS: &str = "docs/protocol/agent-trials.md";
    const CLI_SKILL: &str = "crates/peerdrop-cli/skill/SKILL.md";
    const BUILD_SKILL: &str = "skills/implement-peerdrop/SKILL.md";
    const CONTRIBUTE_SKILL: &str = "skills/contribute-peerdrop/SKILL.md";
    const AGENTS: &str = "AGENTS.md";
    const LLMS: &str = "llms.txt";

    /// Every command in what people and agents read, in a block or in a
    /// sentence.
    #[test]
    fn documents_show_only_commands_that_parse() {
        for (file, at_least) in [
            (CLI_SKILL, 20),
            (GUIDE, 20),
            (BUILD_SKILL, 3),
            (CONTRIBUTE_SKILL, 1),
            (LLMS, 1),
            (TRIALS, 0),
            (AGENTS, 0),
            ("README.md", 3),
            ("crates/peerdrop-cli/README.md", 4),
            ("docs/protocol/README.md", 4),
        ] {
            let text = page(file);
            let in_blocks = text.lines().map(str::trim);
            let shown = in_blocks.chain(text.split('`'));
            let shown: Vec<_> = shown.filter(|part| part.starts_with("peerdrop ")).collect();
            assert!(shown.len() >= at_least, "{file} lost its commands");
            for command in shown {
                let words = command.trim_end_matches(" &").split_whitespace();
                if let Err(error) = Cli::command().try_get_matches_from(words) {
                    use clap::error::ErrorKind::{DisplayHelp, DisplayVersion};
                    let shows = matches!(error.kind(), DisplayHelp | DisplayVersion);
                    assert!(shows, "{file}: `{command}`: {error}");
                }
            }
        }
    }

    #[test]
    fn the_skill_explains_only_reasons_there_are() {
        let rows = SKILL.lines().filter_map(|line| line.strip_prefix("| `"));
        let cells = rows.map(|row| row.split('|').next().unwrap());
        let reasons: Vec<_> = cells
            .flat_map(|cell| cell.split('`').step_by(2))
            .filter(|word| !word.trim_matches([',', ' ']).is_empty())
            .filter(|word| !word.contains(' '))
            .collect();
        assert!(reasons.len() > 8, "{reasons:?}");
        for reason in reasons {
            assert_eq!(trace::reason(reason), reason, "no such reason");
        }
    }

    /// The links of a page, and the paths that it names, from the root.
    #[test]
    fn what_agents_read_points_to_what_is_there() {
        let top: Vec<_> = std::fs::read_dir(root()).unwrap().flatten().collect();
        let top: Vec<_> = top
            .iter()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        for (file, at_least) in [(AGENTS, 10), (LLMS, 10), (BUILD_SKILL, 10)] {
            let text = page(file);
            let links = text
                .split("](")
                .skip(1)
                .map(|l| l.split(')').next().unwrap());
            let links = links.filter(|link| !link.starts_with("http"));
            let named = text
                .split('`')
                .skip(1)
                .step_by(2)
                .flat_map(str::split_whitespace);
            let named = named.filter(|word| {
                word.split_once('/')
                    .is_some_and(|(first, _)| top.iter().any(|t| t == first))
            });
            let all: Vec<_> = links.chain(named).collect();
            assert!(all.len() >= at_least, "{file} lost its paths");
            for path in all {
                assert!(root().join(path).exists(), "{file} names {path}");
            }
        }
        assert!(page(AGENTS).len() <= 32 * 1024);
        for skill in [CLI_SKILL, BUILD_SKILL, CONTRIBUTE_SKILL] {
            let text = page(skill);
            assert!(text.lines().count() < 500);
            // A name and a description that agents can load.
            let head = text.strip_prefix("---\nname: ").unwrap();
            let (head, body) = head.split_once("\n---\n").unwrap();
            let (name, about) = head.split_once("\ndescription: ").unwrap();
            assert_eq!(
                Some(name),
                std::path::Path::new(skill)
                    .parent()
                    .and_then(|p| match p.ends_with("skill") {
                        true => Some("peerdrop"),
                        false => p.file_name()?.to_str(),
                    })
            );
            assert!(about.len() <= 1024 && !about.contains('\n'));
            // Plain YAML: with one of these, the installers of skills skip the file.
            assert!(!about.contains(": ") && !about.contains(" #"), "{skill}");
            // `npx skills add` finds only what the manifest names.
            let folder = skill.strip_suffix("/SKILL.md").unwrap();
            let manifest = page(".claude-plugin/marketplace.json");
            let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
            let listed = manifest["plugins"][0]["skills"].as_array().unwrap();
            assert!(listed.contains(&json!(format!("./{folder}"))), "{folder}");
            assert!(body.contains("Done when"));
        }
    }

    /// §11.3 alone says that a paired device is always asked about, and that
    /// unpairing takes no grant back.
    #[test]
    fn the_specification_knows_of_grants_before_the_command_has_them() {
        let text = page("docs/protocol/peerdrop-v2.md");
        let pairing = text.split("\n### 11.3 ").nth(1).unwrap();
        let pairing = pairing.split("\n### ").next().unwrap();
        assert!(pairing.contains("**receive grant** (§11.13)"));
        assert!(text.contains("\n### 11.13 Files without a question: receive grants\n"));
    }

    /// `docs/README.md` leads to every document, and to nothing that is gone.
    #[test]
    fn the_index_of_the_documents_is_whole() {
        fn pages(folder: &std::path::Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pages(&path, found);
                } else if path.extension().is_some_and(|e| e == "md") {
                    found.push(path);
                }
            }
        }
        let docs = root().join("docs");
        let text = page("docs/README.md");
        let links = text
            .split("](")
            .skip(1)
            .map(|l| l.split(')').next().unwrap());
        let links: Vec<_> = links
            .filter(|link| !link.starts_with("http"))
            .map(|link| docs.join(link).canonicalize().expect(link))
            .collect();
        let mut found = Vec::new();
        pages(&docs, &mut found);
        for path in found {
            let whole = path.canonicalize().unwrap();
            assert!(
                path == docs.join("README.md") || links.contains(&whole),
                "docs/README.md does not name {}",
                path.display()
            );
        }
    }
}
