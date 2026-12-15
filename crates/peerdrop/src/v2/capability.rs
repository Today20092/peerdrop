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

/// What this peer lists in its `hello`.
pub(crate) fn ours() -> Vec<String> {
    let implemented = REGISTRY.iter().filter(|(_, implemented)| *implemented);
    implemented.map(|(name, _)| (*name).to_owned()).collect()
}
