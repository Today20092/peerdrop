//! The relays and lookup services on this peer's own list: all that
//! `private_only` uses (v2 §5.1).

use std::borrow::Cow;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;

use iroh::address_lookup::{
    AddrFilter, AddressLookup, AddressLookupBuilder, DnsAddressLookup, EndpointData,
    Error as LookupError, Item, PkarrPublisher, PkarrResolver,
};
use iroh::dns::{DnsResolver, NameserverConfig};
use iroh::endpoint::Builder;
use iroh::endpoint_info::EndpointInfo;
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointId, RelayMap, RelayMode, RelayUrl, TransportAddr};
use iroh_mainline_address_lookup::DhtAddressLookup;
use n0_future::StreamExt;
use n0_future::boxed::BoxStream;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;

use crate::control::Error;
use crate::link::may_share;

/// What `private_only` may use. Whatever is not in it is never contacted: a
/// relay from a link or a lookup is left out, and there is no public fallback.
/// Empty, it leaves the addresses in a link.
#[derive(Debug, Clone, Default)]
pub struct Private {
    /// Relays, such as `https://relay.example`. One that [`may_share`] refuses,
    /// as its address holds a password or the like, is used and never named to
    /// others: not in a link, nearby or to a lookup service.
    ///
    /// [`may_share`]: crate::link::may_share
    pub relays: Vec<String>,
    /// Web lookups must bypass the system proxy or use the owner's explicit
    /// proxy via [`crate::Node::start_with_private_proxy`].
    pub lookup: Vec<Lookup>,
    /// Certificates in PEM of authorities that these servers use, on top of
    /// the well-known ones.
    pub authorities: Vec<u8>,
}

/// One lookup service.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Lookup {
    /// A pkarr server, such as `https://dns.example/pkarr`. This peer
    /// publishes its IP addresses there too, as the server is its owner's.
    Pkarr(String),
    /// A DNS server, instead of those of the system, for every name: of a
    /// relay, of a pkarr server and in a link. With a `domain`, it also has
    /// the addresses of peers, under that domain.
    Dns {
        server: SocketAddr,
        domain: Option<String>,
    },
    /// The BitTorrent Mainline DHT, which strangers run. This peer publishes
    /// only its relays there.
    Dht,
}

impl Private {
    pub(crate) fn is_empty(&self) -> bool {
        self.relays.is_empty() && self.lookup.is_empty() && self.authorities.is_empty()
    }

    /// iroh's pkarr client inherits the HTTP client's default proxy. That
    /// proxy is not a service the owner listed for this private network.
    pub(crate) fn check_lookup_proxies(&self) -> Result<(), Error> {
        for lookup in &self.lookup {
            if let Lookup::Pkarr(text) = lookup {
                let url: RelayUrl = text.parse().map_err(|_| bad_lookup(text))?;
                let uri = url.as_str().parse().map_err(|_| bad_lookup(text))?;
                let proxies = hyper_util::client::proxy::matcher::Matcher::from_system();
                if proxies.intercept(&uri).is_some() {
                    return Err(Error::Invalid(
                        "a private lookup would use a proxy. Add the lookup host to NO_PROXY or remove that lookup"
                            .into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// The relays, checked.
    pub(crate) fn relays(&self) -> Result<Arc<[RelayUrl]>, Error> {
        self.relays.iter().map(|text| relay(text)).collect()
    }

    pub(crate) fn certificates(&self) -> Result<Vec<CertificateDer<'static>>, Error> {
        let found =
            CertificateDer::pem_slice_iter(&self.authorities).collect::<Result<Vec<_>, _>>();
        let found = found
            .ok()
            .filter(|all| all.is_empty() == self.authorities.is_empty());
        found.ok_or_else(|| Error::Invalid("the authorities are not certificates in PEM".into()))
    }

    /// Whether names may be looked up: the system's DNS is on nobody's list.
    pub(crate) fn has_dns(&self) -> bool {
        self.servers().next().is_some()
    }

    fn servers(&self) -> impl Iterator<Item = SocketAddr> {
        self.lookup.iter().filter_map(|lookup| match lookup {
            Lookup::Dns { server, .. } => Some(*server),
            _ => None,
        })
    }

    /// Asks the DNS servers on the list, or without one those of the system.
    pub(crate) fn dns(&self) -> DnsResolver {
        let mut dns = DnsResolver::builder();
        if self.has_dns() {
            let servers = self.servers();
            dns = dns.add_nameserver_configs(
                servers.map(|at| NameserverConfig::udp(at.ip()).with_port(at.port())),
            );
        } else {
            dns = dns.with_system_defaults();
        }
        // Otherwise iroh asks public DNS servers when these don't answer.
        dns.disable_fallback().build()
    }

    /// Sets up an endpoint that has nothing yet.
    pub(crate) fn apply(&self, builder: Builder, relays: &[RelayUrl]) -> Result<Builder, Error> {
        let relays = match relays {
            [] => RelayMode::Disabled,
            relays => RelayMode::Custom(RelayMap::from_iter(relays.iter().cloned())),
        };
        Ok(builder
            .relay_mode(relays)
            .dns_resolver(self.dns())
            .ca_tls_config(CaTlsConfig::embedded().with_extra_roots(self.certificates()?)))
    }

    /// Starts the lookup services on `endpoint`.
    pub(crate) fn look_up(
        &self,
        endpoint: &Endpoint,
        relays: &Arc<[RelayUrl]>,
    ) -> Result<(), Error> {
        for lookup in &self.lookup {
            match lookup {
                Lookup::Pkarr(url) => {
                    let url: RelayUrl = url.parse().map_err(|_| bad_lookup(url))?;
                    let publisher = PkarrPublisher::builder(url.clone().into());
                    add(endpoint, relays, publisher.addr_filter(the_best()))?;
                    add(endpoint, relays, PkarrResolver::builder(url.into()))?;
                }
                Lookup::Dns {
                    domain: Some(domain),
                    ..
                } => add(endpoint, relays, DnsAddressLookup::builder(domain.clone()))?,
                Lookup::Dns { domain: None, .. } => {}
                Lookup::Dht => add(endpoint, relays, DhtAddressLookup::builder())?,
            }
        }
        Ok(())
    }
}

fn add(
    endpoint: &Endpoint,
    relays: &Arc<[RelayUrl]>,
    lookup: impl AddressLookupBuilder,
) -> Result<(), Error> {
    let lookup = lookup
        .into_address_lookup(endpoint)
        .map_err(Error::connection)?;
    let listed = Listed {
        lookup,
        relays: relays.clone(),
    };
    let services = endpoint.address_lookup().map_err(Error::connection)?;
    services.add(listed);
    Ok(())
}

/// The address of a relay as the owner gave it.
pub(crate) fn relay(text: &str) -> Result<RelayUrl, Error> {
    let url = text.parse::<RelayUrl>().ok();
    let url = url.filter(|url| url.scheme() == "https" && url.host().is_some());
    url.ok_or_else(|| {
        let text = repeated(text);
        Error::Invalid(format!("{text} is not the https address of a relay"))
    })
}

/// `text` for an error, which gets copied into reports, so without what may be
/// a secret.
fn repeated(text: &str) -> &str {
    match text.contains(['@', '?', '#']) {
        true => "an address given",
        false => text,
    }
}

/// What a lookup service and others nearby may learn.
pub(crate) fn no_secrets() -> AddrFilter {
    AddrFilter::new(|addrs| {
        let fine = |addr: &&TransportAddr| match addr {
            TransportAddr::Relay(url) => may_share(url),
            _ => true,
        };
        Cow::Owned(addrs.iter().filter(fine).cloned().collect())
    })
}

/// Relays first, and no more than fit in a pkarr record of 1000 bytes.
fn the_best() -> AddrFilter {
    AddrFilter::new(|addrs| {
        let mut addrs = addrs.clone();
        addrs.sort_by_key(|addr| !addr.is_relay());
        addrs.truncate(10);
        Cow::Owned(addrs)
    })
}

/// A lookup service whose answers only bring relays on the list. iroh would
/// dial any other as well: the relays it is given are no limit to it.
#[derive(Debug)]
pub(crate) struct Listed<T> {
    pub(crate) lookup: T,
    pub(crate) relays: Arc<[RelayUrl]>,
}

impl<T: AddressLookup> AddressLookup for Listed<T> {
    fn publish(&self, data: &EndpointData) {
        self.lookup.publish(data);
    }

    fn resolve(&self, id: EndpointId) -> Option<BoxStream<Result<Item, LookupError>>> {
        let relays = self.relays.clone();
        let found = self.lookup.resolve(id)?;
        Some(Box::pin(found.map(move |item| {
            item.map(|item| {
                let on = |addr: &&TransportAddr| match addr {
                    TransportAddr::Relay(url) => relays.contains(url),
                    addr => addr.is_ip(),
                };
                let left = item.addrs().filter(on).cloned().collect();
                let info = EndpointInfo::from_parts(item.endpoint_id(), EndpointData::new(left));
                Item::new(info, item.provenance(), item.last_updated())
            })
        })))
    }
}

fn bad_lookup(text: &str) -> Error {
    let text = repeated(text);
    Error::Invalid(format!(
        "{text} is not a lookup service: give the https address of a pkarr server, \
         dns://IP:PORT/DOMAIN, dns://IP or dht"
    ))
}

impl FromStr for Lookup {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        if text == "dht" {
            return Ok(Self::Dht);
        }
        if let Some(rest) = text.strip_prefix("dns://") {
            let (server, domain) = rest.split_once('/').unwrap_or((rest, ""));
            let ip = || server.trim_matches(['[', ']']).parse::<IpAddr>().ok();
            let server = server.parse::<SocketAddr>().ok();
            let server = server.or_else(|| Some((ip()?, 53).into()));
            return Ok(Self::Dns {
                server: server.ok_or_else(|| bad_lookup(text))?,
                domain: (!domain.is_empty()).then(|| domain.to_owned()),
            });
        }
        // What a pkarr server says is signed, so plain http can't forge it.
        let url = text.parse::<RelayUrl>().ok();
        let url = url.filter(|u| matches!(u.scheme(), "https" | "http") && u.host().is_some());
        url.map(|_| Self::Pkarr(text.to_owned()))
            .ok_or_else(|| bad_lookup(text))
    }
}

impl fmt::Display for Lookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pkarr(url) => f.write_str(url),
            Self::Dns { server, domain } => {
                write!(f, "dns://{server}/{}", domain.as_deref().unwrap_or(""))
            }
            Self::Dht => f.write_str("dht"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_in_the_address_of_a_relay_is_not_announced_or_repeated() {
        let relay_at = |url: &str| TransportAddr::Relay(url.parse().unwrap());
        let fine = relay_at("https://relay.example/");
        let ip = TransportAddr::Ip(([192, 0, 2, 7], 4000).into());
        let all = vec![
            relay_at("https://me:made-up@relay.example/"),
            fine.clone(),
            relay_at("https://relay.example/?token=made-up"),
            ip.clone(),
        ];
        let told = EndpointData::new(all.into_iter().collect());
        let told = told.apply_filter(&no_secrets()).into_owned();
        assert_eq!(told.addrs().cloned().collect::<Vec<_>>(), [fine, ip]);

        let wrong = relay("http://me:made-up@relay.example").unwrap_err();
        assert!(!wrong.to_string().contains("made-up"), "{wrong}");
        let wrong = "ftp://me:made-up@dns.example".parse::<Lookup>();
        let wrong = wrong.unwrap_err().to_string();
        assert!(!wrong.contains("made-up"), "{wrong}");
        let wrong = relay("http://relay.example").unwrap_err();
        assert!(wrong.to_string().contains("http://relay.example"));
    }

    #[test]
    fn a_lookup_service_is_read_as_it_is_written() {
        let dns = |server: &str, domain: Option<&str>| Lookup::Dns {
            server: server.parse().unwrap(),
            domain: domain.map(Into::into),
        };
        for (text, want) in [
            ("dht", Lookup::Dht),
            (
                "https://dns.example/pkarr",
                Lookup::Pkarr("https://dns.example/pkarr".into()),
            ),
            ("dns://10.0.0.53", dns("10.0.0.53:53", None)),
            (
                "dns://10.0.0.53:5300/p2p.example",
                dns("10.0.0.53:5300", Some("p2p.example")),
            ),
            (
                "dns://[fd00::1]/p2p.example",
                dns("[fd00::1]:53", Some("p2p.example")),
            ),
        ] {
            let read: Lookup = text.parse().unwrap();
            assert_eq!(read, want);
            assert_eq!(read.to_string().parse::<Lookup>().unwrap(), want);
        }
        for wrong in [
            "",
            "dns.example",
            "dns://dns.example",
            "ftp://dns.example",
            "DHT!",
        ] {
            assert!(wrong.parse::<Lookup>().is_err(), "{wrong}");
        }
    }
}
