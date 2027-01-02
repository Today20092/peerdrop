//! The names that the node of a meeting looks up: those of its own relays, and
//! for the relay of a hint only the addresses that were checked.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::RelayUrl;
use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};
use n0_future::boxed::BoxFuture;

use super::{MeetError, NAME, World, relay_host};
use crate::private::Private;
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
    /// Concurrent retries share the first check, without blocking the dialler.
    checking: Arc<tokio::sync::Mutex<()>>,
    /// The relays of hints. These are never looked up again.
    checked: Arc<Mutex<HashMap<String, Vec<IpAddr>>>>,
    /// A proxy looks the names of relays up itself, so nothing here holds.
    pub(super) proxied: bool,
    /// The node has no relay transport.
    relayless: bool,
    /// Under `private_only`, the relays on the owner's list that it may look up.
    listed: Option<Arc<[RelayUrl]>>,
    /// The DNS servers on that list, in place of those of the system.
    dns: Option<DnsResolver>,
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

    pub(crate) fn without_relays(mut self) -> Self {
        self.relayless = true;
        self
    }

    /// For `private_only`. Without a DNS server on the list, no name is looked
    /// up but those of the owner's own relays, as §5.1 has it.
    pub(crate) fn private(mut self, relays: &Arc<[RelayUrl]>, list: &Private) -> Self {
        self.usual = list.dns();
        self.dns = list.has_dns().then(|| self.usual.clone());
        let none = || Arc::from([]);
        self.listed = Some(if self.dns.is_some() {
            relays.clone()
        } else {
            none()
        });
        self
    }

    /// Whether the policy and the transport let this node use a relay that the
    /// hint of a directory names.
    pub(super) fn may_use(&self, relay: &str) -> bool {
        let on = |listed: &Arc<[RelayUrl]>| relay.parse().is_ok_and(|url| listed.contains(&url));
        !self.relayless && !self.proxied && self.listed.as_ref().is_none_or(on)
    }

    /// Every address of a name, or none, from the DNS that the policy allows.
    pub(super) async fn resolve(&self, world: &World, at: (&str, u16)) -> Vec<IpAddr> {
        let Some(dns) = &self.dns else {
            return world.resolve(at).await;
        };
        let (v4, v6) = tokio::join!(dns.lookup_ipv4(at.0, NAME), dns.lookup_ipv6(at.0, NAME));
        let v4 = v4.into_iter().flatten();
        v4.chain(v6.into_iter().flatten()).collect()
    }

    pub(crate) fn resolver(&self) -> DnsResolver {
        DnsResolver::custom(self.clone())
    }

    /// Publish new addresses only once the whole hint passes.
    pub(super) async fn check(&self, relays: &[String], world: &World) -> Result<(), MeetError> {
        let _checking = self.checking.lock().await;
        let mut new = HashMap::new();
        for relay in relays {
            let url = relay.parse().map_err(|_| MeetError::BadHint)?;
            let name = name_of(&url).ok_or(MeetError::BadHint)?;
            if new.contains_key(&name) || lock(&self.checked).contains_key(&name) {
                continue;
            }
            let host = relay_host(relay).ok_or(MeetError::BadHint)?;
            let found = self.resolve(world, host).await;
            if found.is_empty() || !found.iter().all(|ip| world.public(*ip)) {
                return Err(MeetError::BadHint);
            }
            new.insert(name, world.reached(found));
        }
        lock(&self.checked).extend(new);
        Ok(())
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
fn name_of(url: &RelayUrl) -> Option<String> {
    url.domain().map(plain)
}

pub(super) fn plain(name: &str) -> String {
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
