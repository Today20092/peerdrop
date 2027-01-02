//! SPAKE2 over edwards25519 as in RFC 9382, and the number that two people
//! compare (§11.2). Pure: nothing here does I/O.
//!
//! Experimental. Nobody outside this project has reviewed it, so nothing may
//! use it unless a person turned it on.

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::IsIdentity;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::token::random;

/// What the initiator adds its password to.
const M: [u8; 32] = [
    0xd0, 0x48, 0x03, 0x2c, 0x6e, 0xa0, 0xb6, 0xd6, 0x97, 0xdd, 0xc2, 0xe8, 0x6b, 0xda, 0x85, 0xa3,
    0x3a, 0xda, 0xc9, 0x20, 0xf1, 0xbf, 0x18, 0xe1, 0xb0, 0xc6, 0xd1, 0x66, 0xa5, 0xce, 0xcd, 0xaf,
];
/// What the acceptor adds its password to.
const N: [u8; 32] = [
    0xd3, 0xbf, 0xb5, 0x18, 0xf4, 0x4f, 0x34, 0x30, 0xf2, 0x9d, 0x0c, 0x92, 0xaf, 0x50, 0x38, 0x65,
    0xa1, 0xed, 0x32, 0x81, 0xdc, 0x69, 0xb3, 0x5d, 0xd8, 0x68, 0xba, 0x85, 0xf8, 0x86, 0xc4, 0xab,
];
const AAD: &[u8] = b"peerdrop/pake/v2";

#[cfg(test)]
thread_local! {
    /// How many passwords this thread made: each is a tenth of a second.
    pub(crate) static DERIVED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The number `w` that a code stands for.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Password(Scalar);

impl Password {
    /// Takes 32 MiB and about a tenth of a second, so that a stolen `w` does
    /// not give the code away for free. `extension` keeps codes for one
    /// purpose from working for another.
    pub(crate) fn derive(extension: &str, code: &str) -> Self {
        #[cfg(test)]
        DERIVED.with(|made| made.set(made.get() + 1));
        let salt = [b"peerdrop/pake/v2\0", extension.as_bytes()].concat();
        let params = scrypt::Params::new(15, 8, 1).expect("the parameters are in range");
        let mut long = Zeroizing::new([0; 64]);
        scrypt::scrypt(code.as_bytes(), &salt, &params, &mut *long).expect("64 bytes can be made");
        Self(Scalar::from_bytes_mod_order_wide(&long))
    }

    pub(crate) fn to_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.0.to_bytes())
    }

    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Option<Self> {
        Scalar::from_canonical_bytes(bytes).into_option().map(Self)
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// A in the RFC.
    Initiator,
    /// B in the RFC.
    Acceptor,
}

/// The two authenticated ids, as the transport proved them.
#[derive(Clone, Copy)]
pub(crate) struct Ids<'a> {
    pub(crate) initiator: &'a str,
    pub(crate) acceptor: &'a str,
}

/// One side of one exchange. It is good for one answer.
pub(crate) struct Exchange {
    role: Role,
    password: Password,
    secret: Zeroizing<Scalar>,
    share: [u8; 32],
}

impl Exchange {
    pub(crate) fn start(role: Role, password: Password) -> Self {
        let wide = Zeroizing::new(random::<64>());
        let secret = Scalar::from_bytes_mod_order_wide(&wide);
        Self::with_secret(role, password, secret)
    }

    fn with_secret(role: Role, password: Password, secret: Scalar) -> Self {
        let (own, _) = constants(role);
        let share = EdwardsPoint::mul_base(&secret) + password.0 * own;
        Self {
            role,
            password,
            secret: Zeroizing::new(secret),
            share: share.compress().to_bytes(),
        }
    }

    /// What the other side gets.
    pub(crate) fn share(&self) -> [u8; 32] {
        self.share
    }

    /// `None` if the other side sent no good point, or one that cancels the
    /// exchange out.
    pub(crate) fn finish(self, theirs: &[u8; 32], ids: Ids<'_>) -> Option<Unconfirmed> {
        let (_, other) = constants(self.role);
        let blinded = good_point(theirs)? - self.password.0 * other;
        let shared = (*self.secret * blinded).mul_by_cofactor();
        if shared.is_identity() {
            return None;
        }
        let (share_a, share_b) = match self.role {
            Role::Initiator => (&self.share, theirs),
            Role::Acceptor => (theirs, &self.share),
        };
        let shared = Zeroizing::new(shared.compress().to_bytes());
        let mut w = self.password.to_bytes();
        w.reverse();
        let (a, b) = (ids.initiator.as_bytes(), ids.acceptor.as_bytes());
        let keys = schedule([a, b, share_a, share_b, &*shared, &*w], AAD);
        Some(Unconfirmed {
            role: self.role,
            number: number(&keys.ke, ids.initiator, ids.acceptor),
            confirm_a: keys.confirm_a,
            confirm_b: keys.confirm_b,
        })
    }
}

/// A finished exchange. Whether the other side knew the code shows only in its
/// proof, and nothing but this side's proof comes out before that.
pub(crate) struct Unconfirmed {
    role: Role,
    number: String,
    confirm_a: [u8; 32],
    confirm_b: [u8; 32],
}

impl Unconfirmed {
    /// This side's proof.
    pub(crate) fn proof(&self) -> [u8; 32] {
        match self.role {
            Role::Initiator => self.confirm_a,
            Role::Acceptor => self.confirm_b,
        }
    }

    /// The number people compare, if `theirs` proves that the other side knew
    /// the code.
    pub(crate) fn confirm(self, theirs: &[u8; 32]) -> Option<String> {
        let expected = match self.role {
            Role::Initiator => self.confirm_b,
            Role::Acceptor => self.confirm_a,
        };
        // `blake3::Hash` compares in constant time.
        let same = blake3::Hash::from_bytes(expected) == blake3::Hash::from_bytes(*theirs);
        same.then_some(self.number)
    }
}

/// This side's constant, and the other's.
fn constants(role: Role) -> (EdwardsPoint, EdwardsPoint) {
    let point = |bytes| {
        let point = CompressedEdwardsY(bytes).decompress();
        point.expect("a constant of RFC 9382 is a point")
    };
    match role {
        Role::Initiator => (point(M), point(N)),
        Role::Acceptor => (point(N), point(M)),
    }
}

/// A point in its one right spelling, in the subgroup that the base point
/// makes, and not the identity. Both implementations refuse the same ones.
pub(super) fn good_point(bytes: &[u8; 32]) -> Option<EdwardsPoint> {
    let point = CompressedEdwardsY(*bytes).decompress()?;
    let good =
        point.compress().to_bytes() == *bytes && point.is_torsion_free() && !point.is_small_order();
    good.then_some(point)
}

struct Keys {
    ke: Zeroizing<[u8; 16]>,
    confirm_a: [u8; 32],
    confirm_b: [u8; 32],
}

/// RFC 9382, §3.3 and §4. `parts` are A, B, pA, pB, K and w, whatever the
/// curve.
fn schedule(parts: [&[u8]; 6], aad: &[u8]) -> Keys {
    let mut transcript = Zeroizing::new(Vec::with_capacity(512));
    for part in parts {
        transcript.extend_from_slice(&(part.len() as u64).to_le_bytes());
        transcript.extend_from_slice(part);
    }
    let digest = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(&*transcript)));
    let (ke, ka) = digest.split_at(16);
    let mut confirmation = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, ka)
        .expand_multi_info(&[b"ConfirmationKeys", aad], &mut *confirmation)
        .expect("32 bytes can be made");
    let mac = |key: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length");
        mac.update(&transcript);
        <[u8; 32]>::from(mac.finalize().into_bytes())
    };
    let (kca, kcb) = confirmation.split_at(16);
    Keys {
        ke: Zeroizing::new(ke.try_into().expect("half of 32 bytes")),
        confirm_a: mac(kca),
        confirm_b: mac(kcb),
    }
}

/// It comes from `Ke`: RFC 9382 keeps `Ka` and what is made of it for the
/// confirmation alone.
fn number(ke: &[u8; 16], one: &str, other: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"peerdrop/sas/v2\0");
    for field in [
        &ke[..],
        one.min(other).as_bytes(),
        one.max(other).as_bytes(),
    ] {
        hasher.update(&(field.len() as u16).to_be_bytes());
        hasher.update(field);
    }
    let mut stream = hasher.finalize_xof();
    loop {
        let mut word = [0; 4];
        stream.fill(&mut word);
        let word = u32::from_be_bytes(word);
        // The words above are no whole round of a million, and would favour
        // the low numbers.
        if word < 4_294_000_000 {
            let number = word % 1_000_000;
            return format!("{:03}-{:03}", number / 1000, number % 1000);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/fixtures/spake2-v2.json"
        );
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn cases<'a>(all: &'a Value, name: &str) -> &'a [Value] {
        let cases = all[name]["cases"].as_array().unwrap();
        assert!(cases.len() > 1);
        cases
    }

    fn text<'a>(case: &'a Value, key: &str) -> &'a str {
        case[key].as_str().unwrap_or_else(|| panic!("{key}"))
    }

    fn hex(case: &Value, key: &str) -> Vec<u8> {
        data_encoding::HEXLOWER
            .decode(text(case, key).as_bytes())
            .unwrap()
    }

    fn bytes(case: &Value, key: &str) -> [u8; 32] {
        hex(case, key).try_into().unwrap()
    }

    fn scalar(case: &Value, key: &str) -> Scalar {
        Scalar::from_bytes_mod_order(bytes(case, key))
    }

    #[test]
    fn the_key_schedule_is_that_of_rfc_9382() {
        for case in cases(&vectors(), "rfc9382") {
            let (a, b) = (text(case, "a").as_bytes(), text(case, "b").as_bytes());
            let part = |key| hex(case, key);
            let (pa, pb, k, w) = (part("share_a"), part("share_b"), part("k"), part("w"));
            let keys = schedule([a, b, &pa, &pb, &k, &w], b"");
            assert_eq!(keys.ke[..], part("ke"));
            assert_eq!(keys.confirm_a[..], part("confirm_a"));
            assert_eq!(keys.confirm_b[..], part("confirm_b"));
        }
    }

    #[test]
    fn the_points_are_those_of_rfc_9588() {
        for case in cases(&vectors(), "rfc9588") {
            let w = Password(scalar(case, "w"));
            let start = |role, key| Exchange::with_secret(role, w.clone(), scalar(case, key));
            let a = start(Role::Initiator, "x");
            let b = start(Role::Acceptor, "y");
            assert_eq!(a.share(), bytes(case, "share_a"));
            assert_eq!(b.share(), bytes(case, "share_b"));
            let blinded = good_point(&b.share()).unwrap() - w.0 * constants(Role::Initiator).1;
            let shared = *a.secret * blinded;
            assert_eq!(shared.compress().to_bytes(), bytes(case, "k_9588"));
        }
    }

    #[test]
    fn both_sides_make_the_vectors_of_a_meeting() {
        for case in cases(&vectors(), "meetings") {
            let w = Password::derive(text(case, "extension"), text(case, "code"));
            let mut big_endian = w.to_bytes();
            big_endian.reverse();
            assert_eq!(*big_endian, bytes(case, "w_big_endian"));
            let ids = Ids {
                initiator: text(case, "initiator"),
                acceptor: text(case, "acceptor"),
            };
            let start = |role, key| Exchange::with_secret(role, w.clone(), scalar(case, key));
            let a = start(Role::Initiator, "x_little_endian");
            let b = start(Role::Acceptor, "y_little_endian");
            let (share_a, share_b) = (a.share(), b.share());
            assert_eq!(share_a, bytes(case, "share_a"));
            assert_eq!(share_b, bytes(case, "share_b"));
            let a = a.finish(&share_b, ids).unwrap();
            let b = b.finish(&share_a, ids).unwrap();
            let (proof_a, proof_b) = (a.proof(), b.proof());
            assert_eq!(proof_a, bytes(case, "confirm_a"));
            assert_eq!(proof_b, bytes(case, "confirm_b"));
            let number = Some(text(case, "number").to_owned());
            assert_eq!(a.confirm(&proof_b), number);
            assert_eq!(b.confirm(&proof_a), number);
        }
    }

    #[test]
    fn a_wrong_code_or_another_peer_proves_nothing() {
        let w = |n: u64| Password(Scalar::from(n));
        let ids = |initiator, acceptor| Ids {
            initiator,
            acceptor,
        };
        let run = |wa, wb, ids_a, ids_b| {
            let a = Exchange::start(Role::Initiator, wa);
            let b = Exchange::start(Role::Acceptor, wb);
            let (share_a, share_b) = (a.share(), b.share());
            let a = a.finish(&share_b, ids_a).unwrap();
            let b = b.finish(&share_a, ids_b).unwrap();
            let (proof_a, proof_b) = (a.proof(), b.proof());
            assert_ne!(proof_a, proof_b, "a proof sent back proves nothing");
            (a.confirm(&proof_b), b.confirm(&proof_a))
        };
        let (one, other) = run(w(7), w(7), ids("a", "b"), ids("a", "b"));
        assert!(one.is_some() && one == other);
        assert_eq!(run(w(7), w(8), ids("a", "b"), ids("a", "b")), (None, None));
        // Someone in between, who passes the shares on under its own id.
        assert_eq!(run(w(7), w(7), ids("a", "m"), ids("m", "b")), (None, None));
    }

    #[test]
    fn bad_points_end_the_exchange() {
        let all = vectors();
        for case in cases(&all, "bad_shares") {
            assert!(
                good_point(&bytes(case, "share")).is_none(),
                "{}",
                case["name"]
            );
        }
        let case = &all["cancels"];
        let w = Password::derive(text(case, "extension"), text(case, "code"));
        let ids = Ids {
            initiator: "a",
            acceptor: "b",
        };
        for (role, key) in [
            (Role::Initiator, "from_acceptor"),
            (Role::Acceptor, "from_initiator"),
        ] {
            let theirs = bytes(case, key);
            assert!(good_point(&theirs).is_some());
            let exchange = Exchange::start(role, w.clone());
            assert!(exchange.finish(&theirs, ids).is_none());
        }
    }

    #[test]
    fn numbers_are_even_and_keep_their_zeros() {
        for case in cases(&vectors(), "numbers") {
            let ke = hex(case, "ke").try_into().unwrap();
            let (one, other) = (text(case, "one"), text(case, "other"));
            assert_eq!(number(&ke, one, other), text(case, "number"));
            assert_eq!(number(&ke, other, one), text(case, "number"));
        }
    }
}
