//! Which path of a connection carries the data.
//!
//! iroh takes the fastest direct path, changes only for a gain of 5 ms, and the
//! side that dialled closes the other direct ones. At home a VPN such as
//! Tailscale is about as fast as the local path. If the VPN answers first, the
//! local path is closed as soon as it opens, and a receive grant for the local
//! network then asks the person (G8 of `receive-grants.md`). iroh can prefer a
//! kind of address, but not a network, so its rule is repeated here with that.

use std::time::Duration;

use iroh::endpoint::transports::{
    Addr, FourTuple, PathSelection, PathSelectionContext, PathSelector,
};

use crate::lan::Lan;

/// The local path's head start. It has to cover `SWITCH`, `IPV6` and a busy
/// local network: between two computers at home it took up to 7 ms under a
/// transfer at full speed, and Tailscale 2 to 4 ms. It stays small because a
/// private address can also be far away, in the VPN of a company.
const LOCAL: Duration = Duration::from_millis(15);
/// As in iroh: what an IPv6 path may be slower.
const IPV6: Duration = Duration::from_millis(3);
/// As in iroh: the gain that is worth a change.
const SWITCH: Duration = Duration::from_millis(5);

#[derive(Debug)]
pub(crate) struct PreferLocal;

impl PathSelector for PreferLocal {
    fn select(&self, context: &PathSelectionContext<'_>) -> PathSelection {
        let (open, paths): (Vec<_>, Vec<_>) = context
            .paths()
            // One that closed meanwhile has no numbers.
            .filter_map(|path| {
                let seen = (path.network_path().clone(), path.stats()?.rtt);
                Some((path, seen))
            })
            .unzip();
        let mut selection = PathSelection::none();
        if let Some(path) = choose(&paths, context.current(), &Lan::now()) {
            selection.set(&open[path]);
        }
        selection
    }
}

/// The path to change to. `None`: stay.
fn choose(
    paths: &[(FourTuple, Duration)],
    current: Option<&FourTuple>,
    lan: &Lan,
) -> Option<usize> {
    // A relay comes after everything else. Then the lower time wins.
    let cost = |(path, rtt): &(FourTuple, Duration)| {
        let head_start = match path.remote() {
            Addr::Ip(addr) => {
                let local = if lan.holds(&addr) {
                    LOCAL
                } else {
                    Duration::ZERO
                };
                let ipv6 = if addr.is_ipv6() { IPV6 } else { Duration::ZERO };
                local + ipv6
            }
            _ => Duration::ZERO,
        };
        // Everyone waits for the longest head start, so that no time is negative.
        (path.is_relay(), *rtt + LOCAL + IPV6 - head_start)
    };
    let (best, (relay, time)) = paths.iter().map(cost).enumerate().min_by_key(|(_, c)| *c)?;
    // Each connection to the peer lists its own paths, so one can be here twice.
    let now = paths.iter().filter(|(path, _)| Some(path) == current);
    let stay = now
        .map(cost)
        .min()
        .is_some_and(|now| now.0 == relay && time + SWITCH > now.1);
    (!stay).then_some(best)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::lan::lan;

    const LAN: &str = "192.168.8.3:7";
    const LAN6: &str = "[fd00:1::3]:7";
    const TAILSCALE: &str = "100.101.102.103:7";
    const TAILSCALE6: &str = "[fd7a:115c:a1e0::3]:7";
    const PUBLIC: &str = "203.0.113.3:7";
    const RELAY: &str = "relay";

    fn path(name: &str) -> FourTuple {
        FourTuple::from_remote(match name {
            RELAY => {
                let peer = iroh::SecretKey::from_bytes(&[1; 32]).public();
                Addr::Relay("https://relay.example".parse().unwrap(), peer)
            }
            addr => Addr::Ip(addr.parse().unwrap()),
        })
    }

    /// What carries the data after one look. Times are in milliseconds.
    fn after(current: Option<&str>, paths: &[(&str, u64)]) -> String {
        let here = lan(&[
            ("192.168.8.2/24", 0),
            ("fd00:1::2/64", 4),
            ("10.1.0.2/16", 5),
        ]);
        let all: Vec<_> = paths
            .iter()
            .map(|(name, ms)| (path(name), Duration::from_millis(*ms)))
            .collect();
        match choose(&all, current.map(path).as_ref(), &here) {
            Some(new) => paths[new].0,
            None => current.unwrap(),
        }
        .to_owned()
    }

    #[test]
    fn a_vpn_that_answers_first_gives_way_to_the_local_network() {
        for vpn in [TAILSCALE, TAILSCALE6] {
            for (local, ms) in [(LAN, 1), (LAN, 3), (LAN, 7), (LAN6, 3)] {
                for start in [None, Some(vpn), Some(local)] {
                    let got = after(start, &[(vpn, 2), (local, ms)]);
                    assert_eq!(got, local, "{ms} ms against {vpn}, from {start:?}");
                }
            }
        }
        // Against IPv6, 15 ms less its 3 ms head start and 5 ms to switch leaves 7 ms.
        let paths = |ms| [(TAILSCALE6, 2), (LAN, ms)];
        assert_eq!(after(Some(TAILSCALE6), &paths(9)), LAN);
        assert_eq!(after(Some(TAILSCALE6), &paths(10)), TAILSCALE6);
    }

    #[test]
    fn a_private_path_that_is_far_slower_loses() {
        // The VPN of a company, on a card that looks like any other.
        let company = "10.1.0.3:7";
        for start in [None, Some(company), Some(PUBLIC)] {
            assert_eq!(after(start, &[(company, 60), (PUBLIC, 10)]), PUBLIC);
        }
    }

    #[test]
    fn addresses_of_tailscale_or_another_network_get_no_head_start() {
        for other in [TAILSCALE, "192.168.9.3:7", "10.2.0.3:7"] {
            assert_eq!(after(Some(PUBLIC), &[(other, 6), (PUBLIC, 10)]), PUBLIC);
            assert_eq!(after(Some(PUBLIC), &[(other, 5), (PUBLIC, 10)]), other);
        }
        // Only what every IPv6 path gets.
        let paths = |ms| [(TAILSCALE6, ms), (PUBLIC, 10)];
        assert_eq!(after(Some(PUBLIC), &paths(9)), PUBLIC);
        assert_eq!(after(Some(PUBLIC), &paths(8)), TAILSCALE6);
    }

    #[test]
    fn a_relay_is_used_only_without_a_direct_path() {
        for direct in [LAN, PUBLIC, TAILSCALE] {
            for start in [None, Some(RELAY), Some(direct)] {
                assert_eq!(after(start, &[(RELAY, 1), (direct, 900)]), direct);
            }
        }
        assert_eq!(after(None, &[(RELAY, 100)]), RELAY);
        // The direct path is gone.
        assert_eq!(after(Some(LAN), &[(RELAY, 100)]), RELAY);
    }

    #[test]
    fn nearly_equal_paths_do_not_take_turns() {
        // `slow` is where the two cost the same.
        for (one, other, slow) in [
            (LAN, TAILSCALE, 17_u64),
            (LAN, PUBLIC, 17),
            (PUBLIC, TAILSCALE, 2),
        ] {
            for start in [one, other] {
                let mut now = start.to_owned();
                for ms in [slow, slow + 4, slow.saturating_sub(4), slow + 4, slow] {
                    now = after(Some(&now), &[(one, ms), (other, 2)]);
                    assert_eq!(now, start, "{one} at {ms} ms against {other}");
                }
            }
        }
    }

    #[test]
    fn a_path_counts_once_with_its_best_time() {
        let paths = [(PUBLIC, 90), (TAILSCALE, 9), (PUBLIC, 10)];
        assert_eq!(after(Some(PUBLIC), &paths), PUBLIC);
        assert!(choose(&[], None, &lan(&[])).is_none());
    }
}
