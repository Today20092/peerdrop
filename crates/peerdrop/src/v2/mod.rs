//! PeerDrop v2, beside v1: a peer offers both names, and the connection's ALPN
//! says which one it speaks.
//!
//! The specification is `docs/protocol/peerdrop-v2.md`, and a `§` in this
//! module is a section of that. Each file here holds one part of it:
//!
//! | File | Section |
//! | --- | --- |
//! | `frame` | §3 framing, JSON rules, deadlines, close codes |
//! | `message` | §3 every message, and which types this peer knows |
//! | `hello` | §4.1 greeting |
//! | `capability` | §4.3 the registry, and which of it this peer implements |
//! | `negotiated` | §4.3 to §5.2 what both `hello`s make, §4.4 fail closed |
//! | `profile` | §10.2 the answer to a `probe` |
//! | `identity` | §8.1 fingerprints, §4.1 labels fit to show |
//! | `session` | §4.2 control streams |
//! | `persistent` | §4.2 many transfers over one connection |
//! | `warm` | §4.2, §5 the sessions that a node keeps for the next transfer |
//! | `limits` | §4.5 |
//! | `route` | §5 |
//! | `offer` | §6.1 items, §6.3 paths |
//! | `accept` | §6.4 `accept` and `decline` |
//! | `manifest` | §6.5 offers in pages: cutting, checking and keeping them |
//! | `paging` | §6.5 answers in pages |
//! | `progress` | §6.6 what each side tells, and hears, of the work |
//! | `pause` | §6.6, and the selected items of §6.7 |
//! | `cancel` | §6.7 |
//! | `complete` | §6.8 results, and what a sender may claim |
//! | `ranges` | §7.4 which parts of a file are asked for |
//! | `tree` | §7.5 the hash tree that ties a range to its file |
//! | `status` | §9.5 what became of a delivery |
//! | `data` | §7.1 the header of a data stream |
//! | `streams` | §7.1 the one reader of a connection's data streams |
//! | `pieces` | §7.5 ranges between a stream and a file |
//! | `fetch` | §7.4 what a receiver asks for, and when a file is whole |
//! | `send` | §6.2, §7.2, §7.6 the file sender |
//! | `receive` | §6.2, §7.3 the file receiver |
//! | `pull` | §6.9 the message, and the peer that asks for files |
//! | `share` | §6.9, §8.4 the peer that is asked |
//! | `client` | the initiator |
//! | `serve` | the acceptor |
//! | `token` | §8.2, §8.3 proofs; the records and limits of §8.4 are `crate::token` |
//! | `link` | §10.1 links, and which of their hints may be used |
//! | `source` | files on this device as items |
//! | `outboards` | §7.4 their digests and hash trees, kept in a folder |
//! | `code` | §11.2 spoken codes, and the limit on guesses |
//! | `pake` | §11.2 SPAKE2 and the number people compare |
//! | `meet` | §11.2 the exchange over the control stream |
//! | `pair` | §11.3 pairing, once both know who the other is |
//! | `trust` | §11.3 the peers that are paired, and those that were |
//! | `preview` | §11.5 previews: messages and the header rules of a picture |
//! | `packed` | §11.6 files packed with zstd, and the limits of unpacking |
//! | `relays` | §11.8 the list of volunteer relays: entries, copies and their merge |
//! | `batch` | §11.9 small-file batching (`x-small-batch`, `mode = 2`) |
//! | `text_intent` | §11.10 what to do with a saved text, a hint |
//! | `grants` | who may leave files without a question, with the feature `unstable-receive-grants` |
//! | `hold` | §11.11 what a recipient signs for a holder, with the feature `unstable-hold` |
//! | `rendezvous` | §11.12 meeting by code across networks, with the feature `unstable-rendezvous` |
//!
//! **To add a capability:** say `true` in its line of `capability::REGISTRY`,
//! put what it needs in the `hello` in `Hello::ours`, and ask
//! [`Negotiated::has`] before anything of it is sent or read, or
//! [`Negotiated::require`] before an operation that can't do without it.
//! `Negotiated` is at hand on both sides and keeps both `hello`s.
//!
//! Beyond the baseline, this peer has what the registry says `true` to. A
//! request that needs anything else fails before it is offered (§4.4), but an
//! execute bit or a hint for a text is left out.
//!
//! The exchange of §11.2 is an experiment, off unless `Host::short_code` or
//! `Node::connect_by_code` turns it on, or `Host::pairing` or `Node::pair` for
//! pairing (§11.3). Its cryptography has had no outside review.
//!
//! Packed streams (§11.6) are an experiment too, off unless
//! `NodeOptions::compress` turns them on.
//!
//! An app's own experiments (§11.7) are what `Host::experiments` lists, and
//! what [`Session::open_with`] lists on the side that connects. Their messages
//! go with [`Persistent::extension`], and `Host::extension` answers them.

mod accept;
pub mod batch;
mod cancel;
pub mod capability;
mod client;
mod code;
mod complete;
mod data;
mod fetch;
pub(crate) mod frame;
#[cfg(all(feature = "unstable-receive-grants", not(target_family = "wasm")))]
pub mod grants;
mod hello;
#[cfg(feature = "unstable-hold")]
pub mod hold;
mod identity;
mod limits;
pub mod link;
mod manifest;
mod meet;
mod message;
mod negotiated;
mod offer;
#[cfg(not(target_family = "wasm"))]
mod outboards;
#[cfg(not(target_family = "wasm"))]
mod packed;
mod paging;
mod pair;
mod pake;
mod pause;
pub(crate) mod persistent;
mod pieces;
pub mod preview;
mod profile;
mod progress;
mod pull;
pub mod ranges;
mod receive;
pub mod relays;
#[cfg(all(feature = "unstable-rendezvous", not(target_family = "wasm")))]
pub mod rendezvous;
pub(crate) mod route;
mod send;
pub(crate) mod serve;
mod session;
mod share;
mod source;
mod status;
mod streams;
mod text_intent;
mod token;
pub mod tree;
mod trust;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod warm;

pub use accept::{Accept, AcceptItem, Decline};
pub use cancel::{Cancel, CancelReason};
pub use client::Session;
#[cfg(not(target_family = "wasm"))]
pub use client::probe;
pub(crate) use code::Making;
pub use code::{BadCode, Code, CodeError};
pub use complete::Complete;
pub use data::{DataHeader, Mode};
pub use frame::{Close, FrameLimits, Frames, GREETING};
pub use hello::Hello;
pub use identity::{Labels, fingerprint};
pub use limits::{BAO_CHUNK_LOG, Limits};
pub use manifest::Manifest;
pub(crate) use manifest::prune_manifests;
pub use meet::{PakeConfirm, PakeShare};
pub use message::{Extension, ManifestAck, Message, Refused, RefusedReason};
pub use negotiated::Negotiated;
pub use offer::{Auth, Item, ItemKind, Offer};
#[cfg(not(target_family = "wasm"))]
pub use outboards::Outboards;
#[cfg(not(target_family = "wasm"))]
pub(crate) use packed::worth_packing;
pub(crate) use packed::{Pack, Unpack};
pub use paging::{Gathered, Paging};
pub use pair::{LinkProof, Pair, PairBy, PairRequest, Pairing};
pub use pause::{Pause, PauseReason};
pub use persistent::{Persistent, congestion, transport};
pub use preview::{PreviewData, PreviewRequest};
pub use profile::Profile;
pub use progress::{Phase, Progress, ProgressItem, Waiting};
pub use pull::{Chosen, Fetch};
pub use ranges::RangeRequest;
#[cfg(debug_assertions)]
#[doc(hidden)]
pub use route::see_paths_as;
pub use route::{Direct, PathKind, Permissions, RoutePolicy, Services};
#[cfg(not(target_family = "wasm"))]
pub use source::{from_paths, from_paths_keeping, from_reader};
pub use source::{from_text, from_text_as};
pub use status::{DeliveryCheck, DeliveryStatus, StatusItem};
pub use text_intent::TextIntent;
pub use token::{Direction, Proof, token_id};
pub use trust::{PairAs, PairedPeer, Trust};

/// A browser has no zstd, so it never lists `x-compress-zstd` and these are
/// never made.
#[cfg(target_family = "wasm")]
mod packed {
    pub(crate) struct Bad;
    pub(crate) enum Unpack {}
    pub(crate) enum Pack {}
    pub(crate) const SAMPLE: usize = 0;
    pub(crate) const MIN_PACK: usize = 0;

    pub(crate) fn sample_name(_: &str) -> bool {
        false
    }

    impl Unpack {
        pub(crate) fn new() -> Result<Self, Bad> {
            Err(Bad)
        }
        pub(crate) fn next(&mut self, _: &[u8], _: &mut usize) -> Result<Option<Vec<u8>>, Bad> {
            match *self {}
        }
        pub(crate) fn done(&self) -> bool {
            match *self {}
        }
    }

    impl Pack {
        pub(crate) fn push(&mut self, _: &[u8]) -> std::io::Result<Vec<u8>> {
            match *self {}
        }
        pub(crate) fn end(self) -> std::io::Result<Vec<u8>> {
            match self {}
        }
    }
}

/// Without the experiment nothing looks at a grant, and every question is as
/// without one.
#[cfg(not(all(feature = "unstable-receive-grants", not(target_family = "wasm"))))]
mod grants {
    use std::sync::Arc;

    use super::negotiated::Negotiated;
    use super::offer::Offer;
    use super::serve::{Applies, Asked, ConfirmGrant, Here, Serving, Ways};
    use crate::control::Error;
    use crate::delivery::Record;
    use crate::wire::Item;

    /// Never made.
    #[derive(Clone, Copy)]
    pub(super) enum WhyAsked {}
    pub(super) enum Covered {}

    impl Covered {
        pub(super) fn local_only(&self) -> bool {
            match *self {}
        }
    }

    pub(super) enum Granted {
        Ask(Option<WhyAsked>),
        #[allow(dead_code)]
        Cover(ConfirmGrant, Vec<Item>),
    }

    pub(super) async fn over(_: &Arc<crate::state::State>, _: Option<&Arc<Covered>>) {
        std::future::pending().await
    }

    impl Serving<'_> {
        #[allow(clippy::too_many_arguments)]
        pub(super) async fn granted(
            &mut self,
            _: &Offer,
            _: &Negotiated,
            _: Ways<'_>,
            _: Option<&Record>,
            _: &[usize],
            _: Applies,
            _: &Here,
        ) -> Result<Asked<Granted>, Error> {
            Ok(Asked::Yes(Granted::Ask(None)))
        }
    }
}

/// The iroh binding's protocol name (§2.2).
pub const ALPN: &[u8] = b"/peerdrop/2";
/// What `protocol` says in a `hello` (§4.1).
pub const PROTOCOL: u32 = 2;
