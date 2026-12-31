//! What a peer may be able to do beyond the baseline (§4.3).

pub const MULTI_TRANSFER: &str = "multi_transfer";
pub const PAUSE: &str = "pause";
pub const BAO_RANGES: &str = "bao_ranges";
pub const PAGED_MANIFEST: &str = "paged_manifest";
pub const TOKEN: &str = "token";
pub const FETCH: &str = "fetch";
pub const DELIVERY: &str = "delivery";

/// The whole registry of v2.0, and whether this peer implements each one, for
/// either role. Say `true` only once all of its section is kept.
pub const REGISTRY: [(&str, bool); 7] = [
    // §4.2
    (MULTI_TRANSFER, true),
    // §6.6, §6.7
    (PAUSE, true),
    // §7.4, §7.5
    (BAO_RANGES, true),
    // §6.5
    (PAGED_MANIFEST, true),
    // §8.2, §8.3
    (TOKEN, true),
    // §6.9
    (FETCH, true),
    // §9.5
    (DELIVERY, true),
];

/// An experiment (§11.2), so it is not in the registry: only a peer whose
/// person turned it on lists it.
pub const X_SHORT_CODE: &str = "x-short-code";

/// Pairing (§11.3), as much of an experiment.
pub const X_PAKE_PAIR: &str = "x-pake-pair";

/// Execute bits (§11.4), off unless a person turns it on.
pub const X_EXEC_MODE: &str = "x-exec-mode";

/// Links (§11.4), off unless a person turns it on.
pub const X_SYMLINK: &str = "x-symlink";
/// Previews (§11.5), off unless a person turns it on.
pub const X_PREVIEW: &str = "x-preview";

/// Packed data streams (§11.6), an experiment too.
pub const X_COMPRESS_ZSTD: &str = "x-compress-zstd";

/// Small-file batching (§11.9), off unless a person turns it on.
pub const X_SMALL_BATCH: &str = "x-small-batch";

/// Multi-stream striped transfers (draft extension `x-striped`), off unless a person turns it on.
pub const X_STRIPED: &str = "x-striped";

/// What to do with a saved text (§11.10), off unless a person turns it on.
pub const X_TEXT_INTENT: &str = "x-text-intent";

/// Holding on a chosen device (§11.11), off unless a person turns it on. An app
/// lists it as it does its own, with the feature `unstable-hold`.
pub const X_PEERDROP_HOLD: &str = "x-peerdrop-hold";

/// §11 takes these names even for drafts, fields and messages outside the
/// session. Keep retired names here too. This list never populates a hello.
const RESERVED: &[&str] = &[
    X_SHORT_CODE,
    X_PAKE_PAIR,
    X_EXEC_MODE,
    X_SYMLINK,
    X_PREVIEW,
    X_COMPRESS_ZSTD,
    X_SMALL_BATCH,
    X_TEXT_INTENT,
    "x-content-reuse",
    X_STRIPED,
    "x-stripe_done",
    "x-stripe_retry",
    "x-webrtc",
    "x-exec",
    "x-target",
    "x-pake-share",
    "x-pake-confirm",
    "x-pair",
    "x-lan-tcp",
    X_PEERDROP_HOLD,
    "x-preview_request",
    "x-preview_data",
    "x-relay-list",
    "x-relay-seed",
    "x-relay-list_have",
    "x-relay-list_entries",
    "x-relay-list_taken",
];

/// Whether `name` may be an app's own experiment (§11.7): an `x-` code that
/// §11 does not take.
pub(crate) fn is_app(name: &str) -> bool {
    let part = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    name.len() > 2
        && name.len() <= 64
        && name.starts_with("x-")
        && name.bytes().all(part)
        && !RESERVED.contains(&name)
}

/// Whether an app may list `name`: its own, or the one of §11 that has no other
/// switch.
pub(crate) fn may_list(name: &str) -> bool {
    is_app(name) || cfg!(feature = "unstable-hold") && name == X_PEERDROP_HOLD
}

/// What this peer lists in its `hello`.
pub(crate) fn ours() -> Vec<String> {
    let implemented = REGISTRY.iter().filter(|(_, implemented)| *implemented);
    implemented.map(|(name, _)| (*name).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_names_only_its_own_experiments() {
        for name in ["x-myapp-presence", "x-a", "x-app_sync-2"] {
            assert!(is_app(name), "{name}");
        }
        let taken = [
            "x-webrtc",
            X_STRIPED,
            "x-stripe_done",
            "x-stripe_retry",
            "x-relay-list",
        ];
        let allowed = taken
            .into_iter()
            .filter(|name| is_app(name))
            .collect::<Vec<_>>();
        assert!(allowed.is_empty(), "accepted reserved names {allowed:?}");
        assert!(!ours().iter().any(|name| name.starts_with("x-")));
        assert!(!ours().contains(&X_STRIPED.to_owned()));
        let too_long = format!("x-{}", "a".repeat(63));
        for name in ["x-", "app", "x-App", "x-app presence", too_long.as_str()] {
            assert!(!is_app(name), "{name}");
        }
        for name in RESERVED {
            assert!(!is_app(name), "{name}");
        }
    }
}
