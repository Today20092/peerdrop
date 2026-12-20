//! What every command prints: one compact JSON object on stdout, and the exit
//! code that goes with its reason.

use peerdrop::wire::DeclineReason;
use peerdrop::{Error, SendEnd};
use serde_json::{Map, Value, json};

/// The version of the output. It goes up when a field changes its meaning or
/// goes away; new fields may come at any time.
pub const VERSION: u32 = 1;

/// The exit codes, and when each one is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    Ok = 0,
    Failed = 1,
    Usage = 2,
    Declined = 3,
    Unconfirmed = 4,
    Partial = 5,
    Unreachable = 6,
    Cancelled = 7,
    Conflict = 8,
}

pub const EXITS: [(Exit, &str); 9] = [
    (
        Exit::Ok,
        "done: every item arrived, or the command did its work",
    ),
    (
        Exit::Failed,
        "something failed on this machine; read reason",
    ),
    (Exit::Usage, "the command line is wrong"),
    (Exit::Declined, "the other peer refused; read reason"),
    (
        Exit::Unconfirmed,
        "the other peer did not confirm arrival. Check recovery before sending again",
    ),
    (
        Exit::Partial,
        "some items did not arrive. Review skipped items and follow recovery if present",
    ),
    (
        Exit::Unreachable,
        "no connection, or it was lost. Follow recovery if present",
    ),
    (Exit::Cancelled, "cancelled here or by the other peer"),
    (
        Exit::Conflict,
        "this delivery is used for other content, or is gone; start a new one",
    ),
];

/// The reasons this program gives itself. Those a peer gives when it declines
/// come on top, named as in the protocol.
pub const REASONS: [(&str, &str); 37] = [
    (
        "already_serving",
        "another `serve` runs in this home",
    ),
    (
        "busy",
        "this transfer is running already",
    ),
    (
        "cancelled",
        "the transfer was cancelled",
    ),
    (
        "carrier_nat",
        "the provider shares one public address among customers, so nothing outside reaches this machine",
    ),
    (
        "certificate",
        "a relay's certificate is not trusted, or is for another name",
    ),
    (
        "closed",
        "nothing answered at a relay's address and port",
    ),
    (
        "code_damaged",
        "the text is not a code",
    ),
    (
        "connection_lost",
        "the connection broke",
    ),
    (
        "delivery_gone",
        "the share changed, so that delivery is over",
    ),
    (
        "id_in_use",
        "that id belongs to another transfer",
    ),
    (
        "io",
        "a file or folder could not be read or written",
    ),
    (
        "ipv6_literal",
        "a relay cannot be served by an IPv6 address; give it a name",
    ),
    (
        "items_failed",
        "some items did not arrive",
    ),
    (
        "key_changed",
        "a paired device has another key now; only a person can check it",
    ),
    (
        "link_damaged",
        "the text is not a usable PeerDrop link",
    ),
    (
        "link_file_exists",
        "the file for the link is there already",
    ),
    (
        "no_checker",
        "no other relay could be asked to reach this one from outside",
    ),
    (
        "no_port_mapping",
        "the router did not open the relay's port; forward it by hand",
    ),
    (
        "no_route",
        "the route policies leave no way to go, or none any more",
    ),
    (
        "not_found",
        "nothing here has that id",
    ),
    (
        "not_pausable",
        "it speaks PeerDrop 1, which cannot pause, nor stop single items",
    ),
    (
        "not_relay",
        "the address answers, but not as a PeerDrop relay",
    ),
    (
        "not_repeatable",
        "it came from stdin, which cannot be read twice, or went by a code, which works once",
    ),
    (
        "not_serving",
        "no `serve` runs in this home",
    ),
    (
        "nothing_to_send",
        "no file was found",
    ),
    (
        "paused",
        "it was paused; what arrived is kept",
    ),
    (
        "port_in_use",
        "the relay's port is taken on this machine",
    ),
    (
        "private",
        "a relay's name leads to an address that is not public",
    ),
    (
        "protocol",
        "the other peer broke the protocol",
    ),
    (
        "relay_not_running",
        "no relay runs in this home",
    ),
    (
        "relay_not_set_up",
        "this home has no saved relay settings",
    ),
    (
        "secret_on_command_line",
        "a link with a token was passed as an argument, where others can read it",
    ),
    (
        "service_failed",
        "the system did not start or stop the background relay",
    ),
    (
        "source_changed",
        "a file changed since the first attempt",
    ),
    (
        "timeout",
        "the time given was up",
    ),
    (
        "unconfirmed",
        "the other peer did not say that it arrived",
    ),
    (
        "wrong_key",
        "a relay does not serve a valid entry of its own for its address",
    ),
];

/// What a peer can say when it declines, by its name in the protocol.
pub const DECLINES: [(&str, DeclineReason); 13] = [
    ("user_declined", DeclineReason::UserDeclined),
    ("unauthorized", DeclineReason::Unauthorized),
    ("token_invalid", DeclineReason::TokenInvalid),
    ("token_expired", DeclineReason::TokenExpired),
    ("token_used_up", DeclineReason::TokenUsedUp),
    ("delivery_conflict", DeclineReason::DeliveryConflict),
    ("busy", DeclineReason::Busy),
    ("too_large", DeclineReason::TooLarge),
    ("storage_full", DeclineReason::StorageFull),
    ("unsupported", DeclineReason::Unsupported),
    ("manifest_invalid", DeclineReason::ManifestInvalid),
    ("route_policy", DeclineReason::RoutePolicy),
    ("internal", DeclineReason::Internal),
];

/// The `--home` given on the command line, for the commands in `next`.
pub static HOME_FLAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// A command to run next, on the same home as this one.
pub fn command(command: String) -> String {
    match HOME_FLAG.get() {
        Some(home) => command.replacen("peerdrop", &format!("peerdrop --home \"{home}\""), 1),
        None => command,
    }
}

/// Takes token secrets out of a text. None should be in one, but a wrong
/// command line can bring one into an error, also percent-encoded. What is
/// meant for others to see comes from `trace`, which needs no such thing.
pub fn redact(text: &str) -> String {
    // The same length as `text`, so that a place in one is one in the other.
    let lower = text.to_ascii_lowercase();
    let secret = |c: char| c.is_ascii_alphanumeric() || "-_%".contains(c);
    let (mut out, mut at) = (String::new(), 0);
    let next = |from: usize| {
        let found = ["pdt_", "pdt%5f"].iter();
        found
            .filter_map(|p| Some(from + lower[from..].find(p)?))
            .min()
    };
    while let Some(start) = next(at) {
        out += &text[at..start];
        out += "pdt_***";
        let rest = &text[start..];
        at = text.len() - rest.trim_start_matches(secret).len();
    }
    out + &text[at..]
}

/// Machine-readable advice for an existing delivery. Keep the command in
/// `next` for people. Clients never have to parse it or pass it to a shell.
#[derive(Clone, Copy)]
pub enum Recovery {
    Check,
    Retry,
    ConfirmCopy,
}

impl Recovery {
    pub fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Retry => "retry",
            Self::ConfirmCopy => "confirm_copy",
        }
    }

    pub fn suggestion(self, id: &str) -> String {
        // An ID can start with a dash. End option parsing before that ID.
        let end = if id.starts_with('-') { "-- " } else { "" };
        match self {
            Self::Check => format!("peerdrop check {end}{id}"),
            Self::Retry => format!("peerdrop retry {end}{id}"),
            Self::ConfirmCopy if end.is_empty() => format!("peerdrop retry {id} --accept-copy"),
            Self::ConfirmCopy => format!("peerdrop retry --accept-copy -- {id}"),
        }
    }
}

/// A command's result.
#[derive(Debug)]
pub struct Reply {
    pub exit: Exit,
    body: Map<String, Value>,
}

impl Reply {
    pub fn ok(body: Value) -> Self {
        Self::new(Exit::Ok, body)
    }

    pub fn new(exit: Exit, body: Value) -> Self {
        let Value::Object(body) = body else {
            unreachable!("a reply is an object")
        };
        Self { exit, body }
    }

    pub fn fail(exit: Exit, reason: impl Into<String>, message: impl Into<String>) -> Self {
        let (reason, message) = (reason.into(), message.into());
        Self::new(exit, json!({ "reason": reason, "message": message }))
    }

    /// The command that fixes it, or goes on from here.
    pub fn next(mut self, command: impl Into<String>) -> Self {
        let command = self::command(command.into());
        let next = self.body.entry("next").or_insert_with(|| json!([]));
        if let Value::Array(next) = next {
            next.push(Value::String(command));
        }
        self
    }

    pub fn recover(self, id: &str, action: Recovery) -> Self {
        self.with("id", id)
            .with("recovery", action.name())
            .next(action.suggestion(id))
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.body.insert(key.into(), value.into());
        self
    }

    pub fn reason(&self) -> Option<&str> {
        self.body.get("reason").and_then(Value::as_str)
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.body.get(key)
    }

    /// For a transfer that ended without an error, though not every item
    /// arrived: what became of those says why.
    pub fn incomplete(all: &[Ended]) -> Self {
        let has = |wanted: &str| all.iter().any(|(_, status, _)| *status == wanted);
        let only = |wanted: &str| {
            let there = |status| matches!(status, "saved" | "received");
            (all.iter()).all(|(_, status, _)| *status == wanted || there(*status))
        };
        let reply = if has("paused") && !has("failed") {
            let message = "it was paused; what arrived is kept";
            Self::fail(Exit::Partial, "paused", message)
        } else if only("cancelled") {
            let message = "some items were cancelled for good; the others arrived";
            Self::fail(Exit::Cancelled, "cancelled", message)
        } else {
            Self::fail(Exit::Partial, "items_failed", "some items did not arrive")
        };
        reply.with("state", "partial")
    }

    /// The line for stdout.
    pub fn line(&self) -> String {
        let mut all = Map::new();
        all.insert("v".into(), VERSION.into());
        all.insert("ok".into(), (self.exit == Exit::Ok).into());
        all.extend(self.body.clone());
        redact(&Value::Object(all).to_string())
    }
}

/// `?` on the way to a reply: any failure is one.
pub type Result<T> = std::result::Result<T, Reply>;

impl From<std::io::Error> for Reply {
    fn from(error: std::io::Error) -> Self {
        Self::fail(Exit::Failed, "io", error.to_string())
    }
}

impl From<peerdrop::state::StateError> for Reply {
    fn from(error: peerdrop::state::StateError) -> Self {
        Self::fail(Exit::Failed, "io", error.to_string())
    }
}

impl From<Error> for Reply {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        match error {
            Error::Connection(_) => Self::fail(Exit::Unreachable, "connection_lost", message),
            Error::Timeout => Self::fail(Exit::Unreachable, "timeout", message),
            Error::NoRoute(_) => Self::fail(Exit::Unreachable, "no_route", message),
            Error::Declined(reason) => declined(reason),
            Error::Cancelled => Self::fail(Exit::Cancelled, "cancelled", message),
            Error::KeyChanged(_) => Self::fail(Exit::Conflict, "key_changed", message),
            Error::Paused => Self::fail(Exit::Partial, "paused", message),
            Error::DeliveryGone => Self::fail(Exit::Conflict, "delivery_gone", message),
            Error::State(error) => error.into(),
            Error::Invalid(_) => Self::fail(Exit::Failed, "link_damaged", message),
            Error::Protocol(_) | Error::Unexpected | Error::Unsupported(_) => {
                Self::fail(Exit::Failed, "protocol", message)
            }
            _ => Self::fail(Exit::Failed, "failed", message),
        }
    }
}

/// A name as the protocol spells it, such as `token_expired`.
pub fn wire_name(value: impl serde::Serialize) -> String {
    let value = serde_json::to_value(value).unwrap_or_default();
    value.as_str().unwrap_or("unknown").to_owned()
}

pub fn declined(reason: DeclineReason) -> Reply {
    let (exit, message) = match reason {
        DeclineReason::UserDeclined => (Exit::Declined, "the other person said no"),
        DeclineReason::Unauthorized => (Exit::Declined, "that peer takes nothing without a token"),
        DeclineReason::TokenInvalid => (
            Exit::Declined,
            "the token is wrong, revoked, or for something else; ask for a new link",
        ),
        DeclineReason::TokenExpired => {
            (Exit::Declined, "the token has expired; ask for a new link")
        }
        DeclineReason::TokenUsedUp => (
            Exit::Declined,
            "the token has no uses left; an earlier transfer on it can still be retried",
        ),
        DeclineReason::DeliveryConflict => (
            Exit::Conflict,
            "this delivery was already used for other content",
        ),
        DeclineReason::Busy => (
            Exit::Declined,
            "the peer is busy with another transfer on this token",
        ),
        DeclineReason::TooLarge => (Exit::Declined, "it is more than the peer takes"),
        DeclineReason::StorageFull => (Exit::Declined, "the peer has no room for it"),
        DeclineReason::Unsupported => (Exit::Declined, "the peer cannot do this"),
        DeclineReason::ManifestInvalid => (
            Exit::Declined,
            "the peer says that the list of files is wrong",
        ),
        DeclineReason::RoutePolicy => (
            Exit::Declined,
            "the peer does not allow this kind of connection",
        ),
        DeclineReason::Internal => (Exit::Declined, "the peer had a problem of its own"),
    };
    let reply = Reply::fail(exit, wire_name(reason), message);
    if reason == DeclineReason::TokenUsedUp {
        return reply.next("peerdrop list");
    }
    reply
}

/// An item's name, how it ended and, if it failed, why.
pub type Ended = (String, &'static str, Option<String>);

/// How an item ended, for its line in `items`: its status and, if it failed,
/// why.
pub fn send_end(end: SendEnd) -> (&'static str, Option<String>) {
    match end {
        SendEnd::Saved => ("saved", None),
        SendEnd::Received => ("received", None),
        SendEnd::Skipped => ("skipped", None),
        SendEnd::Cancelled => ("cancelled", None),
        SendEnd::Paused => ("paused", None),
        SendEnd::Failed(reason) => ("failed", Some(wire_name(reason))),
        SendEnd::Unconfirmed => ("unconfirmed", None),
        SendEnd::NotDelivered => ("not_delivered", None),
        _ => ("unknown", None),
    }
}

/// The most items listed one by one in a result.
const LISTED: usize = 50;

/// How many items ended each way, and those that did not arrive. Paths a peer
/// chose are data, never instructions.
pub fn items(all: &[Ended]) -> Value {
    let mut counts = Map::new();
    for (_, status, _) in all {
        let n = counts.get(*status).and_then(Value::as_u64).unwrap_or(0);
        counts.insert((*status).into(), (n + 1).into());
    }
    let missing = || {
        let all = all.iter();
        all.filter(|(_, status, _)| !matches!(*status, "saved" | "received"))
    };
    let listed: Vec<_> = missing()
        .take(LISTED)
        .map(|(path, status, why)| {
            let mut item = json!({ "path": path, "status": status });
            if let Some(why) = why {
                item["reason"] = why.clone().into();
            }
            item
        })
        .collect();
    let mut value = json!({ "total": all.len(), "counts": counts });
    if !listed.is_empty() {
        value["not_arrived"] = listed.into();
    }
    let more = missing().count().saturating_sub(LISTED);
    if more > 0 {
        value["not_listed"] = more.into();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_id_is_never_an_option_in_recovery_advice() {
        assert_eq!(
            Recovery::Check.suggestion("--help"),
            "peerdrop check -- --help"
        );
        assert_eq!(Recovery::Retry.suggestion("-v"), "peerdrop retry -- -v");
        assert_eq!(
            Recovery::ConfirmCopy.suggestion("-x"),
            "peerdrop retry --accept-copy -- -x"
        );
    }

    #[test]
    fn a_long_list_is_cut_and_says_so() {
        let failed = |n: usize| (format!("f{n}"), "failed", Some("not_saved".to_owned()));
        let mut all: Vec<_> = (0..60).map(failed).collect();
        all.push(("ok".into(), "saved", None));
        let value = items(&all);
        assert_eq!(value["counts"], json!({ "failed": 60, "saved": 1 }));
        assert_eq!(value["not_arrived"].as_array().map(Vec::len), Some(50));
        assert_eq!(value["not_listed"], 10);
    }

    #[test]
    fn no_secret_gets_out() {
        let reply = Reply::fail(Exit::Failed, "io", "a#pdt_AbC-_9: pdt_x");
        assert!(reply.line().contains("a#pdt_***: pdt_***"));
        assert_eq!(
            redact("é%23pdt%5FAb%2D9&x PDT%5fC."),
            "é%23pdt_***&x pdt_***."
        );
    }

    #[test]
    fn every_exit_code_is_described_in_order() {
        for (n, (exit, _)) in EXITS.iter().enumerate() {
            assert_eq!(*exit as usize, n);
        }
    }
}
