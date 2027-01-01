//! Capability tokens (spec §3.4): the secret, the proof that a peer holds it,
//! and the issuer's records.

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use serde::{Deserialize, Serialize};

use crate::state::{Result, State, lock};
use crate::wire::{Auth, DeclineReason, valid_digest};

const PREFIX: &str = "pdt_";

/// A token's secret: whoever has it has the token. Its text never shows up in
/// `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub(crate) [u8; 32]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a PeerDrop token")]
pub struct BadToken;

impl Secret {
    #[must_use]
    pub fn generate() -> Self {
        Self(random())
    }

    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn parse(text: &str) -> std::result::Result<Self, BadToken> {
        let encoded = text.strip_prefix(PREFIX).ok_or(BadToken)?;
        let bytes = BASE64URL_NOPAD
            .decode(encoded.as_bytes())
            .map_err(|_| BadToken)?;
        Ok(Self(bytes.try_into().map_err(|_| BadToken)?))
    }

    /// The token itself, for the one place it has to be written.
    #[must_use]
    pub fn expose(&self) -> String {
        format!("{PREFIX}{}", BASE64URL_NOPAD.encode(&self.0))
    }

    /// What the issuer finds its record by. Proves nothing.
    #[must_use]
    pub fn id(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"peerdrop/token-id/v1\0").update(&self.0);
        HEXLOWER.encode(&hasher.finalize().as_bytes()[..8])
    }

    fn mac(
        &self,
        challenge: &[u8; 32],
        issuer: &str,
        holder: &str,
        operation: Operation,
    ) -> blake3::Hash {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        hasher.update(b"peerdrop/auth/v1\0");
        for field in [
            challenge.as_slice(),
            issuer.as_bytes(),
            holder.as_bytes(),
            operation.name().as_bytes(),
        ] {
            hasher.update(&(field.len() as u16).to_be_bytes());
            hasher.update(field);
        }
        hasher.finalize()
    }

    /// The holder's proof for one operation in one session.
    #[must_use]
    pub fn prove(
        &self,
        challenge: &[u8; 32],
        issuer: &str,
        holder: &str,
        operation: Operation,
    ) -> Auth {
        Auth {
            token_id: self.id(),
            mac: self
                .mac(challenge, issuer, holder, operation)
                .to_hex()
                .to_string(),
        }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret({})", self.id())
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.expose())
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

/// `N` random bytes from the system.
pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system's random source works");
    bytes
}

/// A new transfer or delivery id.
#[must_use]
pub fn new_id() -> String {
    HEXLOWER.encode(&random::<16>())
}

/// The message a proof is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operation {
    Offer,
    Fetch,
    /// `x-pair` (v2 §11.3), with the secret of the link that was scanned. No
    /// grant allows it: only the app that made the link checks it.
    Pair,
}

impl Operation {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Offer => "offer",
            Self::Fetch => "fetch",
            Self::Pair => "x-pair",
        }
    }
}

/// The one thing a token allows. Never both, and never changed (§3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum Grant {
    /// Send into this folder; what the string means is the app's to say.
    Push(String),
    /// Fetch this share.
    Pull(String),
}

impl Grant {
    /// Tells two grants apart without naming the target.
    pub(crate) fn digest(&self) -> String {
        let (kind, target) = match self {
            Self::Push(target) => ("push", target),
            Self::Pull(target) => ("pull", target),
        };
        let digest = blake3::hash(format!("{kind}\0{target}").as_bytes());
        HEXLOWER.encode(&digest.as_bytes()[..16])
    }

    fn allows(&self, operation: Operation) -> bool {
        matches!(
            (self, operation),
            (Self::Push(_), Operation::Offer) | (Self::Pull(_), Operation::Fetch)
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Policy {
    /// A person still answers each time.
    #[default]
    Ask,
    AutoAccept,
}

/// The issuer's record of a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Token {
    pub secret: Secret,
    pub grant: Grant,
    pub policy: Policy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// The most bytes that all deliveries together may bring or take. Each
    /// item counts once per delivery (v2 §8.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    /// The only peer that may use it, by its id in lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_peer: Option<String>,
    /// Without an `allowed_peer`: it belongs to the first peer that proves it.
    #[serde(default)]
    pub lock_to_first_peer: bool,
    /// The experiments of v2 §11.4, such as `x-symlink`, that an offer with
    /// this token may apply. None unless named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub experiments: Vec<String>,
}

impl Token {
    #[must_use]
    pub fn new(grant: Grant, policy: Policy) -> Self {
        Self {
            secret: Secret::generate(),
            grant,
            policy,
            label: None,
            created_ms: crate::now_ms(),
            expires_ms: None,
            max_uses: None,
            max_total_bytes: None,
            allowed_peer: None,
            lock_to_first_peer: false,
            experiments: Vec::new(),
        }
    }

    #[must_use]
    pub fn id(&self) -> String {
        self.secret.id()
    }
}

fn key(id: &str) -> String {
    format!("token-{id}")
}

/// Who a token locked to its first peer belongs to. Apart from the record:
/// writing that one again could bring back a token that was just revoked.
fn holder_key(id: &str) -> String {
    format!("holder-{id}")
}

/// The issuer's side of tokens.
impl State {
    /// Makes `token` work from now on. One [`State`] has to answer for a store
    /// with tokens that have a limit or belong to their first peer: two at once
    /// do not see what the other one is about to accept.
    pub fn issue(&self, token: &Token) -> Result<()> {
        self.put(&key(&token.id()), token)
    }

    pub fn tokens(&self) -> Result<Vec<Token>> {
        let mut tokens: Vec<Token> = Vec::new();
        for key in self.storage().list("token-")? {
            tokens.extend(self.get(&key)?);
        }
        tokens.sort_by_key(|t| t.created_ms);
        Ok(tokens)
    }

    pub fn token(&self, id: &str) -> Result<Option<Token>> {
        let hex = id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
        if hex { self.get(&key(id)) } else { Ok(None) }
    }

    /// Deletes the token: every later proof fails, and transfers it started
    /// stop. False if there was none.
    pub fn revoke(&self, id: &str) -> Result<bool> {
        if self.token(id)?.is_none() {
            return Ok(false);
        }
        // In this order, or a crash between them would let another peer in.
        self.storage().remove(&key(id))?;
        self.storage().remove(&holder_key(id))?;
        Ok(true)
    }

    /// The one peer that may use `token`, if it has one by now.
    pub fn holder(&self, token: &Token) -> Result<Option<String>> {
        match &token.allowed_peer {
            Some(peer) => Ok(Some(peer.clone())),
            None if token.lock_to_first_peer => self.get(&holder_key(&token.id())),
            None => Ok(None),
        }
    }

    /// What a right proof still has to pass, in both versions: the operation,
    /// the peer and the time. A token that waits for its first peer then
    /// belongs to this one.
    pub(crate) fn admit_holder(
        &self,
        token: Token,
        holder: &str,
        operation: Operation,
    ) -> std::result::Result<Token, DeclineReason> {
        let internal = |_| DeclineReason::Internal;
        // Until it is stored, so that of two first peers one wins.
        let _binding = lock(&self.reserved);
        let only = self.holder(&token).map_err(internal)?;
        let theirs = only.as_deref().is_none_or(|only| only == holder);
        if !theirs || !token.grant.allows(operation) {
            return Err(DeclineReason::TokenInvalid);
        }
        if token.expires_ms.is_some_and(|at| at <= crate::now_ms()) {
            return Err(DeclineReason::TokenExpired);
        }
        if only.is_none() && token.lock_to_first_peer {
            let key = holder_key(&token.id());
            self.put(&key, &holder).map_err(internal)?;
        }
        Ok(token)
    }

    /// Steps 2 to 5 of "Checking a proof" (§3.4). `challenge` is the session's
    /// unused one, which the caller has already thrown away.
    pub(crate) fn check_proof(
        &self,
        auth: &Auth,
        challenge: Option<[u8; 32]>,
        issuer: &str,
        holder: &str,
        operation: Operation,
    ) -> std::result::Result<Token, DeclineReason> {
        let invalid = DeclineReason::TokenInvalid;
        let challenge = challenge.ok_or(invalid)?;
        let token = self
            .token(&auth.token_id)
            .map_err(|_| DeclineReason::Internal)?
            .ok_or(invalid)?;
        let given = valid_digest(&auth.mac)
            .then(|| blake3::Hash::from_hex(&auth.mac).ok())
            .flatten()
            .ok_or(invalid)?;
        // `blake3::Hash` compares in constant time.
        if token.secret.mac(&challenge, issuer, holder, operation) != given {
            return Err(invalid);
        }
        self.admit_holder(token, holder, operation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Memory;

    #[test]
    fn secrets_never_show_in_debug_output() {
        let token = Token::new(Grant::Push("inbox".into()), Policy::Ask);
        let shown = format!("{token:?}");
        assert!(!shown.contains(PREFIX), "{shown}");
        assert_eq!(Secret::parse(&token.secret.expose()), Ok(token.secret));
        assert_eq!(Secret::parse("pdt_short"), Err(BadToken));
    }

    #[test]
    fn a_proof_is_good_for_one_session_operation_and_pair_of_peers() {
        let state = State::new(Memory::default());
        let token = Token::new(Grant::Push("inbox".into()), Policy::Ask);
        state.issue(&token).unwrap();
        let (now, later) = ([1; 32], [2; 32]);
        let auth = token
            .secret
            .prove(&now, "issuer", "holder", Operation::Offer);
        let check = |challenge, issuer, holder, operation| {
            state
                .check_proof(&auth, challenge, issuer, holder, operation)
                .map(|t| t.id())
        };
        let invalid = Err(DeclineReason::TokenInvalid);
        let offer = Operation::Offer;
        assert_eq!(check(Some(now), "issuer", "holder", offer), Ok(token.id()));
        assert_eq!(check(None, "issuer", "holder", offer), invalid, "no hello");
        assert_eq!(
            check(Some(later), "issuer", "holder", offer),
            invalid,
            "replay"
        );
        assert_eq!(
            check(Some(now), "holder", "issuer", offer),
            invalid,
            "swapped"
        );
        assert_eq!(check(Some(now), "issuer", "other", offer), invalid);
        assert_eq!(
            check(Some(now), "issuer", "holder", Operation::Fetch),
            invalid,
            "an offer's proof used to fetch"
        );
        let fetch = token
            .secret
            .prove(&now, "issuer", "holder", Operation::Fetch);
        assert_eq!(
            state
                .check_proof(&fetch, Some(now), "issuer", "holder", Operation::Fetch)
                .unwrap_err(),
            DeclineReason::TokenInvalid,
            "a push token cannot fetch"
        );
        assert!(state.revoke(&token.id()).unwrap());
        assert_eq!(
            check(Some(now), "issuer", "holder", offer),
            invalid,
            "revoked"
        );
    }

    fn admitted(state: &State, token: &Token, peer: &str) -> bool {
        let auth = token.secret.prove(&[1; 32], "i", peer, Operation::Offer);
        match state.check_proof(&auth, Some([1; 32]), "i", peer, Operation::Offer) {
            Ok(_) => true,
            Err(DeclineReason::TokenInvalid) => false,
            Err(other) => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_token_of_one_peer_is_invalid_for_every_other() {
        let state = State::new(Memory::default());
        let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
        token.allowed_peer = Some("a".into());
        state.issue(&token).unwrap();
        assert!(admitted(&state, &token, "a"));
        assert!(!admitted(&state, &token, "b"));
        // That it is over is for its own peer to know.
        token.expires_ms = Some(1);
        state.issue(&token).unwrap();
        assert!(!admitted(&state, &token, "b"));
    }

    #[test]
    fn of_many_first_peers_at_once_one_gets_the_token_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let files = || crate::state::Files::open(dir.path().join("state")).unwrap();
        let state = State::new(files());
        let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
        token.lock_to_first_peer = true;
        state.issue(&token).unwrap();
        let start = std::sync::Barrier::new(16);
        let peers: Vec<String> = (0..16).map(|n| format!("peer{n}")).collect();
        let won: Vec<&String> = std::thread::scope(|scope| {
            let race = peers.iter().map(|peer| {
                let (state, token, start) = (&state, &token, &start);
                scope.spawn(move || {
                    start.wait();
                    admitted(state, token, peer).then_some(peer)
                })
            });
            let race: Vec<_> = race.collect();
            race.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(won.len(), 1, "{won:?}");
        // As a process that starts after this one died.
        let state = State::new(files());
        assert_eq!(state.holder(&token).unwrap().as_ref(), Some(won[0]));
        for peer in &peers {
            assert_eq!(admitted(&state, &token, peer), peer == won[0]);
        }
        state.revoke(&token.id()).unwrap();
        assert!(!admitted(&state, &token, won[0]));
    }

    #[test]
    fn an_expired_token_says_so_only_to_its_holder() {
        let state = State::new(Memory::default());
        let mut token = Token::new(Grant::Pull("album".into()), Policy::AutoAccept);
        token.expires_ms = Some(1);
        state.issue(&token).unwrap();
        let mut auth = token.secret.prove(&[1; 32], "i", "h", Operation::Fetch);
        let check = |auth: &Auth| {
            state
                .check_proof(auth, Some([1; 32]), "i", "h", Operation::Fetch)
                .unwrap_err()
        };
        assert_eq!(check(&auth), DeclineReason::TokenExpired);
        auth.mac = "0".repeat(64);
        assert_eq!(check(&auth), DeclineReason::TokenInvalid);
    }
}
