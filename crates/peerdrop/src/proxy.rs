//! iroh has one HTTP proxy for the entire endpoint, including pkarr.

use hyper_util::client::proxy::matcher::Matcher;
use iroh::RelayUrl;
use iroh::address_lookup::{N0_DNS_PKARR_RELAY_PROD, N0_DNS_PKARR_RELAY_STAGING};
use iroh::endpoint::{default_relay_mode, force_staging_infra};

use crate::{Error, Lookup};

// No Debug: the URL can contain credentials.
pub(crate) enum Proxy {
    Direct,
    Use(RelayUrl),
    Mixed,
    Invalid,
}

fn variable(upper: &str, lower: &str) -> Option<String> {
    std::env::var(upper)
        .or_else(|_| std::env::var(lower))
        .ok()
        .filter(|v| !v.is_empty())
}

pub(crate) fn auto(volunteers: &[RelayUrl]) -> Proxy {
    // Match reqwest's precedence and CGI guard for HTTPS destinations.
    if std::env::var_os("REQUEST_METHOD").is_some() {
        return Proxy::Direct;
    }
    let Some(text) =
        variable("HTTPS_PROXY", "https_proxy").or_else(|| variable("ALL_PROXY", "all_proxy"))
    else {
        return Proxy::Direct;
    };
    let defaults;
    let relays = if volunteers.is_empty() {
        defaults = default_relay_mode().relay_map().urls::<Vec<_>>();
        &defaults[..]
    } else {
        volunteers
    };
    let lookup = if force_staging_infra() {
        N0_DNS_PKARR_RELAY_STAGING
    } else {
        N0_DNS_PKARR_RELAY_PROD
    };
    let except = variable("NO_PROXY", "no_proxy").unwrap_or_default();
    choose(&text, &except, lookup, relays)
}

fn choose(text: &str, except: &str, lookup: &str, relays: &[RelayUrl]) -> Proxy {
    let Some((proxy, matcher)) = parse(text, except) else {
        return Proxy::Invalid;
    };
    let uses = |url: &str| {
        url.parse()
            .is_ok_and(|uri| matcher.intercept(&uri).is_some())
    };
    let pkarr = uses(lookup);
    if relays.iter().any(|url| uses(url.as_str()) != pkarr) {
        Proxy::Mixed
    } else if pkarr {
        Proxy::Use(proxy)
    } else {
        Proxy::Direct
    }
}

/// The owner names the proxy, never the environment. One proxy must cover
/// all web destinations, including when the only one is a lookup.
pub(crate) fn private(
    text: &str,
    relays: &[RelayUrl],
    lookups: &[Lookup],
) -> Result<RelayUrl, Error> {
    let except = variable("NO_PROXY", "no_proxy").unwrap_or_default();
    let (proxy, matcher) = text
        .contains("://")
        .then(|| parse(text, &except))
        .flatten()
        .ok_or_else(|| {
            Error::Invalid("give one HTTP or HTTPS proxy address for the private network".into())
        })?;
    let web = lookups.iter().filter_map(|lookup| match lookup {
        Lookup::Pkarr(url) => Some(url.as_str()),
        _ => None,
    });
    let mut hosts = relays
        .iter()
        .map(|relay| relay.as_str())
        .chain(web)
        .peekable();
    if hosts.peek().is_none() {
        return Err(Error::Invalid(
            "a private proxy needs a relay or web lookup".into(),
        ));
    }
    for host in hosts {
        let url: RelayUrl = host
            .parse()
            .map_err(|_| Error::Invalid("invalid private server address".into()))?;
        let uri = url
            .as_str()
            .parse()
            .map_err(|_| Error::Invalid("invalid private server address".into()))?;
        if matcher.intercept(&uri).is_none() {
            return Err(Error::Invalid(
                "the private proxy must cover every relay and web lookup. Check NO_PROXY".into(),
            ));
        }
    }
    Ok(proxy)
}

fn parse(text: &str, except: &str) -> Option<(RelayUrl, Matcher)> {
    // A lossy matcher can intercept via ALL_PROXY even when it rejected HTTPS_PROXY.
    let matcher = Matcher::builder()
        .http(text)
        .https(text)
        .no(except)
        .build_strict()
        .ok()?;
    // Reject paths before RelayUrl parsing: normalising a path can log the full URL.
    let (scheme, authority) = text.split_once("://").unwrap_or(("http", text));
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority
            .strip_suffix('/')
            .unwrap_or(authority)
            .contains(['/', '\\', '?', '#'])
        || authority.matches('@').count() > 1
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let proxy = format!("{scheme}://{authority}").parse::<RelayUrl>().ok()?;
    if proxy.host().is_none()
        || proxy.port() == Some(0)
        || (proxy.username().is_empty() && proxy.password().is_some())
    {
        return None;
    }
    Some((proxy, matcher))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn one_proxy_must_fit_the_lookup_and_every_relay() {
        let proxy = "http://user:generated@127.0.0.1:3128";
        let relays =
            ["https://first.example", "https://second.example."].map(|url| url.parse().unwrap());
        let route = |except: &str| choose(proxy, except, "https://lookup.example/pkarr", &relays);
        assert!(matches!(route("127.0.0.1,localhost"), Proxy::Use(_)));
        assert!(matches!(route(".example"), Proxy::Direct));
        assert!(matches!(route("*"), Proxy::Direct));
        assert!(matches!(route("lookup.example"), Proxy::Mixed));
        assert!(matches!(route("second.example"), Proxy::Mixed));
    }

    #[test]
    fn auto_proxy_accepts_bare_hosts_and_mixed_case_schemes() {
        for (prefix, expected) in [("", "http"), ("HtTp://", "http"), ("HTTPS://", "https")] {
            for login in ["", "user:generated%40value@"] {
                let text = format!("{prefix}{login}proxy.example:3128");
                let Proxy::Use(proxy) = choose(&text, "", "https://lookup.example", &[]) else {
                    panic!("expected a proxy");
                };
                assert_eq!(proxy.scheme(), expected);
                assert_eq!(proxy.host_str(), Some("proxy.example"));
                assert_eq!(proxy.port(), Some(3128));
                assert!(proxy.password() == (!login.is_empty()).then_some("generated%40value"));
            }
        }
    }

    #[test]
    fn invalid_proxy_never_reaches_iroh() {
        for text in [
            "proxy.example:3128/",
            "ftp://user:generated@localhost",
            "http://user:generated@:8080",
            "https://user:generated@localhost:broken",
            "https://:generated@localhost",
            "http://user:generated@localhost/path",
        ] {
            assert!(matches!(
                choose(text, "", "https://lookup.example", &[]),
                Proxy::Invalid
            ));
        }
    }
}
