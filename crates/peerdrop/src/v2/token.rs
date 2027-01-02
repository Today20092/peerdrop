//! Token proofs (§8.2, §8.3). The secret and the issuer's record are v1's.

use data_encoding::HEXLOWER;

use super::Auth;
use crate::state::State;
use crate::token::{Operation, Secret, Token};
use crate::wire::{DeclineReason, valid_digest};

/// Which way the operation of a token goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The holder is the one who connected.
    InitiatorToAcceptor,
    AcceptorToInitiator,
}

/// All that a proof is for. Each side fills it in from what it knows itself,
/// and never from what a message says about it.
#[derive(Debug, Clone, Copy)]
pub struct Proof<'a> {
    /// From the issuer's `hello`, as it stands there.
    pub challenge: &'a str,
    /// Both ids as the transport proved them.
    pub issuer: &'a str,
    pub holder: &'a str,
    pub direction: Direction,
    pub operation: Operation,
    /// The number of the control stream it goes over (§2.1).
    pub stream: u64,
    pub transfer_id: &'a str,
}

/// What the issuer finds its record by. Proves nothing.
#[must_use]
pub fn token_id(secret: &Secret) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"peerdrop/token-id/v2\0").update(&secret.0);
    HEXLOWER.encode(&hasher.finalize().as_bytes()[..8])
}

impl Proof<'_> {
    /// `None` without a good challenge.
    fn mac(&self, secret: &Secret) -> Option<blake3::Hash> {
        let challenge = HEXLOWER.decode(self.challenge.as_bytes()).ok()?;
        if challenge.len() != 32 {
            return None;
        }
        let direction = match self.direction {
            Direction::InitiatorToAcceptor => "initiator_to_acceptor",
            Direction::AcceptorToInitiator => "acceptor_to_initiator",
        };
        let mut hasher = blake3::Hasher::new_keyed(&secret.0);
        hasher.update(b"peerdrop/auth/v2\0");
        for field in [
            challenge.as_slice(),
            self.issuer.as_bytes(),
            self.holder.as_bytes(),
            direction.as_bytes(),
            self.operation.name().as_bytes(),
            &self.stream.to_be_bytes(),
            self.transfer_id.as_bytes(),
        ] {
            hasher.update(&(field.len() as u16).to_be_bytes());
            hasher.update(field);
        }
        Some(hasher.finalize())
    }

    /// The holder's `auth` for this one operation.
    #[must_use]
    pub fn auth(&self, secret: &Secret) -> Option<Auth> {
        Some(Auth {
            token_id: token_id(secret),
            mac: self.mac(secret)?.to_hex().to_string(),
        })
    }

    /// Steps 2 to 5 of the issuer's checks (§8.3). That `transfer_id` is new in
    /// the session is the caller's to know, and what makes a proof work once.
    pub(crate) fn check(&self, auth: &Auth, state: &State) -> Result<Token, DeclineReason> {
        let invalid = DeclineReason::TokenInvalid;
        // shortcut: the store goes by the v1 id, so this reads every token;
        // keep an index by the v2 id once an issuer has thousands.
        let tokens = state.tokens().map_err(|_| DeclineReason::Internal)?;
        let mut tokens = tokens.into_iter();
        let token = tokens.find(|token| token_id(&token.secret) == auth.token_id);
        let token = token.ok_or(invalid)?;
        if !self.proved_by(auth, &token.secret) {
            return Err(invalid);
        }
        state.admit_holder(token, self.holder, self.operation)
    }

    /// Whether `auth` is the proof of `secret` for this; step 3 of §8.3.
    pub(crate) fn proved_by(&self, auth: &Auth, secret: &Secret) -> bool {
        let given = valid_digest(&auth.mac)
            .then(|| blake3::Hash::from_hex(&auth.mac).ok())
            .flatten();
        // `blake3::Hash` compares in constant time.
        given.is_some_and(|given| self.mac(secret).is_some_and(|mac| mac == given))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Memory;
    use crate::token::{Grant, Policy};

    /// Several operations of one session, as they come once it can carry them.
    #[test]
    fn one_challenge_serves_operations_that_run_together() {
        let state = State::new(Memory::default());
        let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
        token.lock_to_first_peer = true;
        state.issue(&token).unwrap();
        let challenge = "5f".repeat(32);
        let ids: Vec<String> = (0..16).map(|n| format!("t{n}")).collect();
        let proof = |n: usize| Proof {
            challenge: &challenge,
            issuer: "issuer",
            holder: "holder",
            direction: Direction::InitiatorToAcceptor,
            operation: Operation::Offer,
            stream: 4 * n as u64,
            transfer_id: &ids[n],
        };
        let check = |proof: Proof, auth: &Auth| proof.check(auth, &state).map(|t| t.id());
        std::thread::scope(|scope| {
            for n in 0..ids.len() {
                let (proof, check, token) = (&proof, &check, &token);
                scope.spawn(move || {
                    let (mine, next) = (proof(n), proof((n + 1) % 16));
                    let auth = mine.auth(&token.secret).unwrap();
                    assert_eq!(check(mine, &auth), Ok(token.id()));
                    let invalid = Err(DeclineReason::TokenInvalid);
                    let stream = next.stream;
                    assert_eq!(check(Proof { stream, ..mine }, &auth), invalid, "stream");
                    let transfer_id = next.transfer_id;
                    let other = Proof {
                        transfer_id,
                        ..mine
                    };
                    assert_eq!(check(other, &auth), invalid, "transfer");
                });
            }
        });
    }

    #[test]
    fn nothing_is_proved_without_a_whole_challenge() {
        let secret = Secret::generate();
        let proof = |challenge| Proof {
            challenge,
            issuer: "issuer",
            holder: "holder",
            direction: Direction::InitiatorToAcceptor,
            operation: Operation::Pair,
            stream: 0,
            transfer_id: "",
        };
        let whole = "5f".repeat(32);
        let auth = proof(&whole).auth(&secret).unwrap();
        for short in ["", "5f", &whole[2..]] {
            assert!(proof(short).auth(&secret).is_none(), "{short:?}");
            assert!(!proof(short).proved_by(&auth, &secret), "{short:?}");
        }
    }

    #[test]
    fn every_bad_token_looks_the_same() {
        let state = State::new(Memory::default());
        let issue = |change: fn(&mut Token)| {
            let mut token = Token::new(Grant::Push("inbox".into()), Policy::AutoAccept);
            change(&mut token);
            state.issue(&token).unwrap();
            token
        };
        let (unknown, revoked) = (
            Token::new(Grant::Push("x".into()), Policy::Ask),
            issue(|_| ()),
        );
        state.revoke(&revoked.id()).unwrap();
        let wrong_peer = issue(|t| {
            t.allowed_peer = Some("someone else".into());
            t.expires_ms = Some(1);
        });
        let wrong_grant = issue(|t| t.grant = Grant::Pull("album".into()));
        let challenge = "5f".repeat(32);
        let proof = Proof {
            challenge: &challenge,
            issuer: "issuer",
            holder: "holder",
            direction: Direction::InitiatorToAcceptor,
            operation: Operation::Offer,
            stream: 0,
            transfer_id: "t1",
        };
        for token in [unknown, revoked, wrong_peer, wrong_grant] {
            let auth = proof.auth(&token.secret).unwrap();
            let refused = proof.check(&auth, &state).unwrap_err();
            assert_eq!(refused, DeclineReason::TokenInvalid, "{token:?}");
        }
        let mut badly_formed = proof.auth(&issue(|_| ()).secret).unwrap();
        badly_formed.mac = "x".into();
        let refused = proof.check(&badly_formed, &state).unwrap_err();
        assert_eq!(refused, DeclineReason::TokenInvalid);
    }
}
