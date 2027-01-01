//! The names that the node of a meeting looks up: those of its own relays, and
//! for the relay of a hint only the addresses that were checked.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::RelayUrl;
use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};
use n0_future::boxed::BoxFuture;

use crate::state::lock;

/// iroh has shorter limits of its own.
const USUAL: Duration = Duration::from_secs(10);

/// iroh asks this for every address of a name. The certificate of a relay is
/// still checked against its name.
#[derive(Clone, Default)]
pub(crate) struct Names {
    /// Relays that the owner of the node chose, and its proxy.
    own: Arc<HashSet<String>>,
    usual: DnsResolver,
    /// The relays of hints. These are never looked up again.
    checked: Arc<Mutex<HashMap<String, Vec<IpAddr>>>>,
    /// A proxy looks the names of relays up itself, so nothing here holds.
    pub(super) proxied: bool,
}

/// Without the names, which say where somebody is.
impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Names")
    }
}

impl Names {
    pub(crate) fn new(own: &[RelayUrl], proxy: Option<&RelayUrl>) -> Self {
        let own = own.iter().chain(proxy).filter_map(name_of).collect();
        Self {
            own: Arc::new(own),
            proxied: proxy.is_some(),
            ..Self::default()
        }
    }

    pub(crate) fn resolver(&self) -> DnsResolver {
        DnsResolver::custom(self.clone())
    }

    /// From now on `name` leads to `addresses` only.
    pub(super) fn keep(&self, name: String, addresses: Vec<IpAddr>) {
        lock(&self.checked).insert(name, addresses);
    }

    /// `None` if it may be looked up.
    fn known(&self, host: &str) -> Option<Vec<IpAddr>> {
        let host = plain(host);
        let checked = lock(&self.checked).get(&host).cloned();
        // A name that nobody checked leads nowhere.
        checked.or_else(|| (!self.own.contains(&host)).then(Vec::new))
    }
}

/// The name that iroh asks for when it dials `url`, or `None` if it dials an
/// address, in whatever form that is written.
pub(super) fn name_of(url: &RelayUrl) -> Option<String> {
    url.domain().map(plain)
}

fn plain(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

impl Resolver for Names {
    fn lookup_ipv4(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv4Addr>, DnsError>> {
        let this = self.clone();
        Box::pin(async move {
            let found: Vec<_> = match this.known(&host) {
                Some(known) => known,
                None => this.usual.lookup_ipv4(host, USUAL).await?.collect(),
            };
            let v4 = found.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            });
            Ok(Box::new(v4) as BoxIter<_>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> BoxFuture<Result<BoxIter<Ipv6Addr>, DnsError>> {
        let this = self.clone();
        Box::pin(async move {
            let found: Vec<_> = match this.known(&host) {
                Some(known) => known,
                None => this.usual.lookup_ipv6(host, USUAL).await?.collect(),
            };
            let v6 = found.into_iter().filter_map(|ip| match ip {
                IpAddr::V6(ip) => Some(ip),
                IpAddr::V4(_) => None,
            });
            Ok(Box::new(v6) as BoxIter<_>)
        })
    }

    /// Only lookup services ask for these, and a meeting has none.
    fn lookup_txt(&self, _: String) -> BoxFuture<Result<BoxIter<TxtRecordData>, DnsError>> {
        Box::pin(async { Ok(Box::new(std::iter::empty()) as BoxIter<_>) })
    }

    fn clear_cache(&self) {
        self.usual.clear_cache();
    }

    fn reset(&self) -> Box<dyn Resolver> {
        self.usual.reset();
        Box::new(self.clone())
    }
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
