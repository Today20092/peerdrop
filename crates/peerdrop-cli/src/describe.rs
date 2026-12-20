//! `describe`: the interface as data, made from the interface itself, so it
//! cannot say something else than what the program does.

use clap::{Arg, Command};
use serde_json::{Value, json};

use crate::reply::{DECLINES, EXITS, Exit, REASONS, Recovery, Reply, Result, declined};

/// The commands that print a line for each event, and the `event`s of theirs.
/// Every other command prints one line.
const STREAMS: [(&str, &[&str]); 4] = [
    (
        "peerdrop serve",
        &[
            "ready",
            "code",
            "asked",
            "receiving",
            "received",
            "shared",
            "stopped",
        ],
    ),
    (
        "peerdrop pair open",
        &["ready", "code", "number", "asked", "ended"],
    ),
    ("peerdrop pair join", &["asked", "ended"]),
    ("peerdrop relay run", &["ready", "stopped"]),
];

/// All of it, or the one command whose name is `only`.
pub fn describe(root: &Command, only: &str) -> Result<Reply> {
    let mut commands = Vec::new();
    for command in root.get_subcommands() {
        walk(command, "peerdrop", &mut commands);
    }
    if !only.is_empty() {
        let name = format!("peerdrop {only}");
        commands.retain(|c| c["command"].as_str().is_some_and(|c| c.starts_with(&name)));
        if commands.is_empty() {
            let none = Reply::fail(Exit::Usage, "usage", format!("there is no command {only}"));
            return Err(none.next("peerdrop describe"));
        }
        return Ok(Reply::ok(json!({ "commands": commands })));
    }
    let exits: Vec<_> = EXITS
        .iter()
        .map(|(exit, when)| json!({ "code": *exit as u8, "when": when }))
        .collect();
    let mut reasons: Vec<_> = REASONS
        .iter()
        .map(|(reason, when)| json!({ "reason": reason, "when": when }))
        .collect();
    reasons.push(json!({ "reason": "usage", "when": "the command line is wrong" }));
    for (_, reason) in DECLINES {
        let reply = declined(reason);
        let line: Value = serde_json::from_str(&reply.line()).unwrap_or_default();
        reasons.push(json!({
            "reason": line["reason"], "when": line["message"], "exit": reply.exit as u8,
        }));
    }
    Ok(Reply::ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocols": [
            String::from_utf8_lossy(peerdrop::v2::ALPN),
            String::from_utf8_lossy(peerdrop::ALPN),
        ],
        "streams": STREAMS,
        "commands": commands,
        "recovery_actions": {
            (Recovery::Check.name()): "Run check with the same id. Sends no files.",
            (Recovery::Retry.name()): "Run retry with the same id and home.",
            (Recovery::ConfirmCopy.name()): "Stop. Ask the owner before allowing a possible duplicate with --accept-copy.",
        },
        "exit_codes": exits,
        "reasons": reasons,
    })))
}

fn walk(command: &Command, above: &str, all: &mut Vec<Value>) {
    let name = format!("{above} {}", command.get_name());
    if command.has_subcommands() {
        for command in command.get_subcommands() {
            walk(command, &name, all);
        }
        return;
    }
    let mut line = json!({ "command": &name });
    if let Some(about) = command.get_about() {
        line["does"] = about.to_string().into();
    }
    let stream = STREAMS.iter().find(|(command, _)| *command == name);
    if let Some((_, events)) = stream {
        line["events"] = json!(events);
    }
    let args: Vec<_> = command
        .get_arguments()
        .filter(|a| !matches!(a.get_id().as_str(), "help" | "version" | "home"))
        .map(option)
        .collect();
    if !args.is_empty() {
        line["options"] = args.into();
    }
    all.push(line);
}

fn option(arg: &Arg) -> Value {
    let id = arg.get_id().as_str();
    let name = match arg.get_long() {
        Some(long) if arg.get_action().takes_values() => {
            let value = arg.get_value_names().and_then(|n| n.first());
            format!("--{long} {}", value.map_or(id, |n| n.as_str()))
        }
        Some(long) => format!("--{long}"),
        None => id.to_uppercase(),
    };
    let mut line = json!({ "option": name });
    if let Some(help) = arg.get_help() {
        line["does"] = help.to_string().into();
    }
    if arg.is_required_set() {
        line["required"] = true.into();
    }
    if let Some(default) = arg.get_default_values().first()
        && arg.get_action().takes_values()
    {
        line["default"] = default.to_string_lossy().into();
    }
    line
}
