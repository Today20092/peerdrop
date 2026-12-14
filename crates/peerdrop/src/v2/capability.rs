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
    (MULTI_TRANSFER, false),
    // §6.6, §6.7
    (PAUSE, false),
    // §7.4, §7.5
    (BAO_RANGES, false),
    // §6.5
    (PAGED_MANIFEST, false),
    // §8.2, §8.3
    (TOKEN, false),
    // §6.9
    (FETCH, false),
    // §9.5
    (DELIVERY, false),
];

/// What this peer lists in its `hello`.
pub(crate) fn ours() -> Vec<String> {
    let implemented = REGISTRY.iter().filter(|(_, implemented)| *implemented);
    implemented.map(|(name, _)| (*name).to_owned()).collect()
}
