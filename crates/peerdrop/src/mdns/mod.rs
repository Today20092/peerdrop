//! Adapted from n0's iroh-mdns-address-lookup 0.6.1 (MIT OR Apache-2.0).
//! <https://github.com/n0-computer/iroh-address-lookups>
//! Use the bundled discovery transport so consumers need no Cargo patch.
#![allow(dead_code)] // Private upstream APIs retained to simplify updates.

mod swarm;

use crate::state::lock;

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr},
    str::FromStr,
    sync::{Arc, Mutex},
};

use self::swarm::{Discoverer, DropGuard, IpClass, Peer};
use iroh::{
    Endpoint,
    address_lookup::{
        AddrFilter, AddressLookup, AddressLookupBuilder, AddressLookupBuilderError, EndpointData,
        EndpointInfo, Error as AddressLookupError, Item as AddressLookupItem,
    },
};
use iroh_base::{EndpointId, PublicKey};
use n0_future::{
    boxed::BoxStream,
    task::{self, AbortOnDropHandle, JoinSet},
    time::{self, Duration},
};
use n0_watcher::{Watchable, Watcher as _};
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::oneshot;
use tracing::{Instrument, debug, error, info_span, trace, warn};

/// The n0 local service name.
const N0_SERVICE_NAME: &str = "irohv1";

/// Name of this address lookup service.
///
/// Used as the `provenance` field in [`AddressLookupItem`]s.
pub const NAME: &str = "mdns";

/// The key of the attribute under which the `UserData` is stored in
/// the TXT record supported by swarm-discovery.
const USER_DATA_ATTRIBUTE: &str = "user-data";

/// Minimum time to wait while resolving an endpoint ID to an address.
const MIN_LOOKUP_DURATION: Duration = Duration::from_secs(10);

/// The key of the attribute under which the `RelayUrl` is stored in
/// the TXT record supported by swarm-discovery.
const RELAY_URL_ATTRIBUTE: &str = "relay";

/// Address Lookup using `swarm-discovery`, a variation on mdns.
#[derive(Debug, Clone)]
pub struct MdnsAddressLookup {
    #[allow(dead_code)]
    handle: Arc<AbortOnDropHandle<()>>,
    sender: mpsc::Sender<Message>,
    advertise: Arc<Mutex<bool>>,
    /// When `local_addrs` changes, we re-publish our info.
    pub(crate) local_addrs: Watchable<Option<EndpointData>>,
}

enum Message {
    Discovered(String, Peer),
    Resolve(
        EndpointId,
        mpsc::Sender<Result<AddressLookupItem, AddressLookupError>>,
    ),
    Timeout(EndpointId, usize),
    Subscribe(oneshot::Sender<BoxStream<DiscoveryEvent>>),
}

/// What one watch has yet to hear: at most one event for each endpoint, its
/// newest. Strangers cannot fill it, as one that comes and goes unread leaves
/// nothing.
#[derive(Debug, Default)]
struct Waiting {
    events: VecDeque<DiscoveryEvent>,
    /// Those the watch last heard are here, so it has to hear that they left.
    told: HashSet<EndpointId>,
}

impl Waiting {
    fn push(&mut self, event: DiscoveryEvent) {
        let id = event.endpoint_id();
        let at = self.events.iter().position(|e| e.endpoint_id() == id);
        let unheard = matches!(event, DiscoveryEvent::Expired { .. }) && !self.told.contains(&id);
        match at {
            Some(at) if unheard => drop(self.events.remove(at)),
            Some(at) => self.events[at] = event,
            None if unheard => {}
            None => self.events.push_back(event),
        }
    }

    fn pop(&mut self) -> Option<DiscoveryEvent> {
        let event = self.events.pop_front()?;
        match &event {
            DiscoveryEvent::Discovered { endpoint_info, .. } => {
                self.told.insert(endpoint_info.endpoint_id)
            }
            DiscoveryEvent::Expired { endpoint_id } => self.told.remove(endpoint_id),
        };
        Some(event)
    }
}

/// Manages the list of subscribers that are subscribed to this Address Lookup.
/// Each has what it has yet to hear, and a bell that says there is more.
#[derive(Debug)]
struct Subscribers(Vec<(Arc<Mutex<Waiting>>, mpsc::Sender<()>)>);

impl Subscribers {
    fn new() -> Self {
        Self(vec![])
    }

    /// Take the snapshot and register for changes in the same turn.
    fn listen(&mut self, cache: &HashMap<PublicKey, Cached>) -> BoxStream<DiscoveryEvent> {
        use futures_util::StreamExt;

        self.0.retain(|(_, bell)| !bell.is_closed());
        let current = cache.values().filter(|entry| entry.passive);
        let waiting = Arc::new(Mutex::new(Waiting {
            events: current.map(|entry| discovered(&entry.item)).collect(),
            told: HashSet::new(),
        }));
        let (bell, rings) = mpsc::channel(1);
        self.0.push((waiting.clone(), bell));
        let events =
            futures_util::stream::unfold((waiting, rings), |(waiting, mut rings)| async move {
                loop {
                    let next = lock(&waiting).pop();
                    if let Some(event) = next {
                        return Some((event, (waiting, rings)));
                    }
                    rings.recv().await?;
                }
            });
        // An app may ask again after the end, where a bare `unfold` panics.
        Box::pin(events.fuse())
    }

    /// Leaves `event` for each subscriber, in place of an older one for the same
    /// endpoint.
    ///
    /// Cleans up any subscribers that have been dropped.
    fn send(&mut self, event: DiscoveryEvent) {
        self.0.retain(|(waiting, bell)| {
            lock(waiting).push(event.clone());
            // A full bell has yet to be heard, and then all is read.
            !matches!(bell.try_send(()), Err(TrySendError::Closed(())))
        });
    }
}

/// Builder for [`MdnsAddressLookup`].
#[derive(Debug)]
pub struct MdnsAddressLookupBuilder {
    advertise: bool,
    service_name: String,
    filter: AddrFilter,
    cadence: Duration,
}

impl MdnsAddressLookupBuilder {
    /// Creates a new [`MdnsAddressLookupBuilder`] with default settings.
    fn new() -> Self {
        Self {
            advertise: true,
            service_name: N0_SERVICE_NAME.to_string(),
            filter: AddrFilter::default(),
            cadence: Duration::from_millis(700),
        }
    }

    /// Sets whether this endpoint should advertise its presence.
    ///
    /// Default is true.
    pub fn advertise(mut self, advertise: bool) -> Self {
        self.advertise = advertise;
        self
    }

    /// Sets a custom service name.
    ///
    /// The default is `irohv1`, which will show up on a record in the
    /// following form, for example:
    /// `7rutqynuzu65fcdgoerbt4uoh3p62wuto2mp56x3uvhitqzssxga._irohv1._udp.local`
    ///
    /// Any custom service name will take the form, for example:
    /// `7rutqynuzu65fcdgoerbt4uoh3p62wuto2mp56x3uvhitqzssxga._{service_name}._udp.local`
    pub fn service_name(mut self, service_name: impl Into<String>) -> Self {
        self.service_name = service_name.into();
        self
    }

    /// Sets the base interval between mDNS discovery query cycles.
    ///
    /// Queries ask peers on the local network to announce their addresses.
    /// Before sending a query, `swarm-discovery` waits for this interval plus
    /// a random delay that grows with the number of currently known peers.
    /// If another peer sends a query during that wait, it uses that query
    /// instead of sending its own, reducing duplicate traffic.
    ///
    /// The default is 700 ms. Longer intervals reduce background traffic and
    /// also lengthen peer-expiry detection. Must be nonzero.
    /// The address lookup deadline grows with the cadence, so longer intervals
    /// also make unsuccessful lookups take longer.
    ///
    /// # Panics
    /// Panics if the cadence is zero.
    pub fn discovery_cadence(mut self, cadence: Duration) -> Self {
        assert!(!cadence.is_zero());
        self.cadence = cadence;
        self
    }

    /// Sets a filter to control which addresses are published by this service.
    pub fn addr_filter(mut self, filter: AddrFilter) -> Self {
        self.filter = filter;
        self
    }

    /// Builds an [`MdnsAddressLookup`] instance with the configured settings.
    ///
    /// # Errors
    /// Returns an error if the network does not allow ipv4 OR ipv6.
    ///
    /// # Panics
    /// This relies on [`tokio::runtime::Handle::current`] and will panic if called outside of the context of a tokio runtime.
    pub fn build(
        self,
        endpoint_id: EndpointId,
    ) -> Result<MdnsAddressLookup, AddressLookupBuilderError> {
        MdnsAddressLookup::new(
            endpoint_id,
            self.advertise,
            self.service_name,
            self.filter,
            self.cadence,
        )
    }
}

impl Default for MdnsAddressLookupBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl AddressLookupBuilder for MdnsAddressLookupBuilder {
    fn into_address_lookup(
        self,
        endpoint: &Endpoint,
    ) -> Result<impl AddressLookup, AddressLookupBuilderError> {
        self.build(endpoint.id())
    }
}

/// An event emitted from the [`MdnsAddressLookup`] service.
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub enum DiscoveryEvent {
    /// A peer was discovered or it's information was updated.
    Discovered {
        /// The endpoint info for the endpoint, as discovered.
        endpoint_info: EndpointInfo,
        /// Optional timestamp when this endpoint address info was last updated.
        last_updated: Option<u64>,
    },
    /// A peer was expired due to being inactive, unreachable, or otherwise
    /// unavailable.
    Expired {
        /// The id of the endpoint that expired.
        endpoint_id: EndpointId,
    },
}

impl DiscoveryEvent {
    fn endpoint_id(&self) -> EndpointId {
        match self {
            Self::Discovered { endpoint_info, .. } => endpoint_info.endpoint_id,
            Self::Expired { endpoint_id } => *endpoint_id,
        }
    }
}

impl MdnsAddressLookup {
    /// Returns a [`MdnsAddressLookupBuilder`] used to construct [`MdnsAddressLookup`].
    pub fn builder() -> MdnsAddressLookupBuilder {
        MdnsAddressLookupBuilder::default()
    }

    /// Create a new [`MdnsAddressLookup`] Service.
    ///
    /// This starts a [`Discoverer`] that broadcasts your addresses (if advertise is set to true)
    /// and receives addresses from other endpoints in your local network.
    ///
    /// # Errors
    /// Returns an error if the network does not allow ipv4 OR ipv6.
    ///
    /// # Panics
    /// This relies on [`tokio::runtime::Handle::current`] and will panic if called outside of the context of a tokio runtime.
    fn new(
        endpoint_id: EndpointId,
        advertise: bool,
        service_name: String,
        filter: AddrFilter,
        cadence: Duration,
    ) -> Result<Self, AddressLookupBuilderError> {
        debug!("Creating new Mdns service");
        let lookup_duration = lookup_duration(cadence);
        let (send, mut recv) = mpsc::channel(64);
        // Discovery opens its own multicast sockets, independent of the endpoint bind.
        if crate::lan::loopback_only() {
            return Ok(Self {
                handle: Arc::new(AbortOnDropHandle::new(task::spawn(async {}))),
                sender: send,
                advertise: Arc::new(Mutex::new(false)),
                local_addrs: Watchable::default(),
            });
        }
        let task_sender = send.clone();
        let rt = tokio::runtime::Handle::current();
        let address_lookup = MdnsAddressLookup::spawn_discoverer(
            endpoint_id,
            advertise,
            task_sender.clone(),
            BTreeSet::new(),
            service_name,
            cadence,
            &rt,
        )?;

        let local_addrs: Watchable<Option<EndpointData>> = Watchable::default();
        let mut addrs_change = local_addrs.watch();
        let address_lookup_fut = async move {
            let mut endpoint_addrs: HashMap<PublicKey, Cached> = HashMap::default();
            let mut subscribers = Subscribers::new();
            let mut last_id = 0;
            let mut senders: HashMap<
                PublicKey,
                HashMap<usize, mpsc::Sender<Result<AddressLookupItem, AddressLookupError>>>,
            > = HashMap::default();
            let mut timeouts = JoinSet::new();
            loop {
                trace!(?endpoint_addrs, "Mdns Service loop tick");
                let msg = tokio::select! {
                    msg = recv.recv() => {
                        msg
                    }
                    Ok(data) = addrs_change.updated() => {
                        tracing::trace!(?data, "Mdns address changed");
                        address_lookup.remove_all();
                        // None: advertising was turned off.
                        let Some(data) = data else { continue };

                        // apply user-supplied filter
                        let data = data.apply_filter(&filter).into_owned();


                        let addrs =
                            MdnsAddressLookup::socketaddrs_to_addrs(data.ip_addrs());
                        for addr in addrs {
                            address_lookup.add(addr.0, addr.1)
                        }
                        if let Some(relay) = data.relay_urls().next()
                            && let Err(err) = address_lookup.set_txt_attribute(RELAY_URL_ATTRIBUTE.to_string(), Some(relay.to_string()))  {
                                warn!("Failed to set the relay url in mDNS: {err:?}");
                        }
                        if let Some(user_data) = data.user_data()
                            && let Err(err) = address_lookup.set_txt_attribute(USER_DATA_ATTRIBUTE.to_string(), Some(user_data.to_string())) {
                                warn!("Failed to set the user-defined data in mDNS: {err:?}");
                        }
                        continue;
                    }
                };
                let msg = match msg {
                    None => {
                        error!("Mdns channel closed");
                        error!("closing Mdns");
                        timeouts.abort_all();
                        address_lookup.remove_all();
                        return;
                    }
                    Some(msg) => msg,
                };
                match msg {
                    Message::Discovered(discovered_endpoint_id, peer_info) => {
                        trace!(
                            ?discovered_endpoint_id,
                            ?peer_info,
                            "Mdns Message::Discovered"
                        );
                        let discovered_endpoint_id =
                            match PublicKey::from_str(&discovered_endpoint_id) {
                                Ok(endpoint_id) => endpoint_id,
                                Err(e) => {
                                    warn!(
                                        discovered_endpoint_id,
                                        "couldn't parse endpoint_id from mdns Address Lookup: {e:?}"
                                    );
                                    continue;
                                }
                            };

                        if discovered_endpoint_id == endpoint_id {
                            continue;
                        }

                        if peer_info.is_expiry() {
                            trace!(
                                ?discovered_endpoint_id,
                                "removing endpoint from Mdns address book"
                            );
                            endpoint_addrs.remove(&discovered_endpoint_id);
                            subscribers.send(DiscoveryEvent::Expired {
                                endpoint_id: discovered_endpoint_id,
                            });
                            continue;
                        }

                        let item = peer_to_discovery_item(&peer_info, &discovered_endpoint_id);
                        let passive = !senders.contains_key(&discovered_endpoint_id);
                        if !cache_discovery(&mut endpoint_addrs, item.clone(), passive) {
                            continue;
                        }
                        debug!(
                            ?discovered_endpoint_id,
                            ?peer_info,
                            "adding endpoint to Mdns address book"
                        );
                        if let Some(senders) = senders.get(&discovered_endpoint_id) {
                            trace!(?item, senders = senders.len(), "sending AddressLookupItem");
                            for sender in senders.values() {
                                sender.send(Ok(item.clone())).await.ok();
                            }
                        } else {
                            subscribers.send(discovered(&item));
                        }
                    }
                    Message::Resolve(endpoint_id, sender) => {
                        let id = last_id + 1;
                        last_id = id;
                        trace!(?endpoint_id, "Mdns Message::SendAddrs");
                        if let Some(cached) = endpoint_addrs.get(&endpoint_id) {
                            debug!(item = ?cached.item, "sending AddressLookupItem");
                            sender.send(Ok(cached.item.clone())).await.ok();
                        }
                        if let Some(senders_for_endpoint_id) = senders.get_mut(&endpoint_id) {
                            senders_for_endpoint_id.insert(id, sender);
                        } else {
                            let mut senders_for_endpoint_id = HashMap::new();
                            senders_for_endpoint_id.insert(id, sender);
                            senders.insert(endpoint_id, senders_for_endpoint_id);
                        }
                        let timeout_sender = task_sender.clone();
                        timeouts.spawn(async move {
                            time::sleep(lookup_duration).await;
                            trace!(?endpoint_id, "resolution timeout");
                            timeout_sender
                                .send(Message::Timeout(endpoint_id, id))
                                .await
                                .ok();
                        });
                    }
                    Message::Timeout(endpoint_id, id) => {
                        trace!(?endpoint_id, "Mdns Message::Timeout");
                        if let Some(senders_for_endpoint_id) = senders.get_mut(&endpoint_id) {
                            senders_for_endpoint_id.remove(&id);
                            if senders_for_endpoint_id.is_empty() {
                                senders.remove(&endpoint_id);
                            }
                        }
                    }
                    Message::Subscribe(subscriber) => {
                        trace!("Mdns Message::Subscribe");
                        if !subscriber.is_closed() {
                            let _ = subscriber.send(subscribers.listen(&endpoint_addrs));
                        }
                    }
                }
            }
        };
        let handle =
            task::spawn(address_lookup_fut.instrument(info_span!("swarm-discovery.actor")));
        Ok(Self {
            handle: Arc::new(AbortOnDropHandle::new(handle)),
            sender: send,
            advertise: Arc::new(Mutex::new(advertise)),
            local_addrs,
        })
    }

    /// Added by PeerDrop: starts or stops advertising. Off forgets what was
    /// published, so publish again after turning it on.
    pub(crate) fn set_advertise(&self, advertise: bool) {
        let mut on = lock(&self.advertise);
        *on = advertise;
        if !advertise {
            self.local_addrs.set(None).ok();
        }
    }

    /// Subscribe to discovered endpoints.
    pub async fn subscribe(&self) -> BoxStream<DiscoveryEvent> {
        let (send, recv) = oneshot::channel();
        let _ = self.sender.send(Message::Subscribe(send)).await;
        recv.await
            .unwrap_or_else(|_| Box::pin(tokio_stream::empty()))
    }

    fn spawn_discoverer(
        endpoint_id: PublicKey,
        advertise: bool,
        sender: mpsc::Sender<Message>,
        socketaddrs: BTreeSet<SocketAddr>,
        service_name: String,
        cadence: Duration,
        rt: &tokio::runtime::Handle,
    ) -> Result<DropGuard, AddressLookupBuilderError> {
        let spawn_rt = rt.clone();
        let callback = move |endpoint_id: &str, peer: &Peer| {
            trace!(endpoint_id, ?peer, "Received peer information from Mdns");

            let gone = peer.is_expiry();
            let message = Message::Discovered(endpoint_id.to_string(), peer.clone());
            // Under a flood a sighting is dropped, as the next answer repeats
            // it. That a peer is gone is said once, so it waits for room.
            if let Err(TrySendError::Full(message)) = sender.try_send(message)
                && gone
            {
                let sender = sender.clone();
                spawn_rt.spawn(async move { sender.send(message).await.ok() });
            }
        };
        let endpoint_id_str = data_encoding::BASE32_NOPAD
            .encode(endpoint_id.as_bytes())
            .to_ascii_lowercase();
        let mut discoverer = Discoverer::new_interactive(service_name, endpoint_id_str)
            .with_cadence(cadence)
            .with_callback(callback)
            .with_ip_class(IpClass::Auto);
        if advertise {
            let addrs = MdnsAddressLookup::socketaddrs_to_addrs(socketaddrs.iter());
            for addr in addrs {
                discoverer = discoverer.with_addrs(addr.0, addr.1);
            }
        }
        discoverer
            .spawn(rt)
            .map_err(|e| AddressLookupBuilderError::from_err("mdns", e))
    }

    fn socketaddrs_to_addrs<'a>(
        socketaddrs: impl Iterator<Item = &'a SocketAddr>,
    ) -> HashMap<u16, Vec<IpAddr>> {
        let mut addrs: HashMap<u16, Vec<IpAddr>> = HashMap::default();
        for socketaddr in socketaddrs {
            addrs
                .entry(socketaddr.port())
                .and_modify(|a| a.push(socketaddr.ip()))
                .or_insert(vec![socketaddr.ip()]);
        }
        addrs
    }
}

/// Computes the lookup timeout from the query cadence.
///
/// Allows for swarm-discovery's worst-case query delay of 1.2 times the cadence,
/// plus five seconds for the response, with a minimum of [`MIN_LOOKUP_DURATION`].
fn lookup_duration(cadence: Duration) -> Duration {
    MIN_LOOKUP_DURATION.max(
        cadence
            .saturating_add(cadence / 5)
            .saturating_add(Duration::from_secs(5)),
    )
}

#[derive(Debug)]
struct Cached {
    item: AddressLookupItem,
    /// An explicit address lookup alone does not advertise a peer to watchers.
    passive: bool,
}

fn discovered(item: &AddressLookupItem) -> DiscoveryEvent {
    DiscoveryEvent::Discovered {
        endpoint_info: item.endpoint_info().clone(),
        last_updated: item.last_updated(),
    }
}

/// Caches the latest discovery item for an endpoint.
///
/// Returns `true` for new content or the first passive sighting of it.
/// Observation timestamps do not affect the comparison. The cached item is
/// always replaced so later lookups use the latest addresses.
fn cache_discovery(
    cache: &mut HashMap<PublicKey, Cached>,
    item: AddressLookupItem,
    passive: bool,
) -> bool {
    let id = item.endpoint_id();
    let same = cache
        .get(&id)
        .filter(|old| old.item.endpoint_info() == item.endpoint_info());
    let was_passive = same.is_some_and(|old| old.passive);
    let changed = same.is_none() || (passive && !was_passive);
    cache.insert(
        id,
        Cached {
            item,
            passive: passive || was_passive,
        },
    );
    changed
}

fn peer_to_discovery_item(peer: &Peer, endpoint_id: &EndpointId) -> AddressLookupItem {
    let ip_addrs: BTreeSet<SocketAddr> = peer
        .addrs()
        .iter()
        .map(|(ip, port)| SocketAddr::new(*ip, *port))
        .collect();

    // Get the relay url from the resolved peer info. We expect an attribute that parses as
    // a `RelayUrl`. Otherwise, omit.
    let relay_url = if let Some(Some(relay_url)) = peer.txt_attribute(RELAY_URL_ATTRIBUTE) {
        match relay_url.parse() {
            Err(err) => {
                debug!("failed to parse relay url from TXT attribute: {err}");
                None
            }
            Ok(url) => Some(url),
        }
    } else {
        None
    };

    // Get the user-defined data from the resolved peer info. We expect an attribute with a value
    // that parses as `UserData`. Otherwise, omit.
    let user_data = if let Some(Some(user_data)) = peer.txt_attribute(USER_DATA_ATTRIBUTE) {
        match user_data.parse() {
            Err(err) => {
                debug!("failed to parse user data from TXT attribute: {err}");
                None
            }
            Ok(data) => Some(data),
        }
    } else {
        None
    };

    let mut data = EndpointData::from(ip_addrs);
    if let Some(relay_url) = relay_url {
        data.add_relay_url(relay_url);
    }
    data.set_user_data(user_data);

    let endpoint_info = EndpointInfo::from_parts(*endpoint_id, data);
    AddressLookupItem::new(endpoint_info, NAME, None)
}

impl AddressLookup for MdnsAddressLookup {
    fn resolve(
        &self,
        endpoint_id: EndpointId,
    ) -> Option<BoxStream<Result<AddressLookupItem, AddressLookupError>>> {
        use futures_util::FutureExt;

        let (send, recv) = mpsc::channel(20);
        let address_lookup_sender = self.sender.clone();
        let stream = async move {
            address_lookup_sender
                .send(Message::Resolve(endpoint_id, send))
                .await
                .ok();
            tokio_stream::wrappers::ReceiverStream::new(recv)
        };
        Some(Box::pin(stream.flatten_stream()))
    }

    fn publish(&self, data: &EndpointData) {
        // Held over the set, so a publish can't undo `set_advertise(false)`.
        let on = lock(&self.advertise);
        if *on {
            self.local_addrs.set(Some(data.clone())).ok();
        }
    }
}

#[cfg(test)]
impl MdnsAddressLookup {
    /// Shows each new watch the next of `peers`, without a network.
    pub(crate) fn showing(peers: Vec<Option<EndpointInfo>>) -> Self {
        let (sender, mut recv) = mpsc::channel(64);
        let task = task::spawn(async move {
            let mut subscribers = Subscribers::new();
            let mut peers = peers.into_iter();
            while let Some(message) = recv.recv().await {
                let Message::Subscribe(subscriber) = message else {
                    continue;
                };
                let mut cache = HashMap::new();
                if let Some(info) = peers.next().flatten() {
                    cache_discovery(&mut cache, AddressLookupItem::new(info, NAME, None), true);
                }
                subscriber.send(subscribers.listen(&cache)).ok();
            }
        });
        Self {
            handle: Arc::new(AbortOnDropHandle::new(task)),
            sender,
            advertise: Arc::new(Mutex::new(false)),
            local_addrs: Watchable::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{FutureExt, StreamExt};

    #[tokio::test]
    async fn a_late_listener_sees_current_peers_before_new_changes() {
        let mut cache = HashMap::new();
        let mut subscribers = Subscribers::new();
        let mut expected = BTreeSet::new();
        // No network is needed.
        for _ in 0..32 {
            let id = iroh::SecretKey::generate().public();
            let info = EndpointInfo::from_parts(id, EndpointData::default());
            let item = AddressLookupItem::new(info, NAME, None);
            assert!(cache_discovery(&mut cache, item.clone(), true));
            assert!(!cache_discovery(&mut cache, item, true));
            expected.insert(id);
        }
        let events = subscribers.listen(&cache);
        let gone = expected.first().copied().unwrap();
        cache.remove(&gone);
        subscribers.send(DiscoveryEvent::Expired { endpoint_id: gone });
        drop(subscribers.listen(&cache));
        let later = subscribers.listen(&cache);
        assert_eq!(subscribers.0.len(), 2);
        drop(subscribers);

        expected.remove(&gone);
        for seen in [events.collect::<Vec<_>>().await, later.collect().await] {
            let mut missing = expected.clone();
            for event in seen {
                let DiscoveryEvent::Discovered { endpoint_info, .. } = event else {
                    panic!("unexpected expiry");
                };
                assert!(missing.remove(&endpoint_info.endpoint_id));
            }
            assert!(missing.is_empty(), "a known peer was missed");
        }
    }

    #[tokio::test]
    async fn a_watch_that_falls_behind_ends_with_who_is_here() {
        let mut subscribers = Subscribers::new();
        let mut events = subscribers.listen(&HashMap::new());
        let new = || {
            let id = iroh::SecretKey::generate().public();
            let info = EndpointInfo::from_parts(id, EndpointData::default());
            (id, discovered(&AddressLookupItem::new(info, NAME, None)))
        };
        let left = |endpoint_id| DiscoveryEvent::Expired { endpoint_id };
        let (gone, seen) = new();
        let (back, seen_again) = new();
        // The watch waits already when the first one comes.
        let (first, ()) = tokio::join!(events.next(), async { subscribers.send(seen.clone()) });
        assert_eq!(first, Some(seen));
        subscribers.send(seen_again.clone());
        assert_eq!(events.next().await, Some(seen_again.clone()));

        // Now it reads nothing, while more come than a queue would hold.
        let mut here = BTreeSet::from([back]);
        for _ in 0..30 {
            let (id, seen) = new();
            subscribers.send(seen);
            here.insert(id);
        }
        for _ in 0..1000 {
            let (id, seen) = new();
            subscribers.send(seen);
            subscribers.send(left(id));
        }
        subscribers.send(left(gone));
        subscribers.send(left(back));
        subscribers.send(seen_again);
        drop(subscribers);

        let rest: Vec<_> = events.collect().await;
        assert_eq!(rest.len(), 32, "one for each that is here or was told of");
        let mut shown = BTreeSet::from([gone, back]);
        for event in rest {
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => {
                    shown.insert(endpoint_info.endpoint_id);
                }
                DiscoveryEvent::Expired { endpoint_id } => {
                    assert!(shown.remove(&endpoint_id));
                }
            }
        }
        assert_eq!(shown, here);
    }

    #[tokio::test]
    async fn a_watch_that_ended_can_be_asked_again() {
        let mut subscribers = Subscribers::new();
        let mut events = subscribers.listen(&HashMap::new());
        drop(subscribers);
        assert_eq!(events.next().await, None);
        assert_eq!(events.next().await, None);
    }

    #[tokio::test]
    async fn of_two_unread_changes_only_the_newer_is_told() {
        let mut subscribers = Subscribers::new();
        let events = subscribers.listen(&HashMap::new());
        let id = iroh::SecretKey::generate().public();
        let saying = |text: &str| {
            let mut data = EndpointData::default();
            data.set_user_data(Some(text.parse().unwrap()));
            let info = EndpointInfo::from_parts(id, data);
            discovered(&AddressLookupItem::new(info, NAME, None))
        };
        subscribers.send(saying("old"));
        subscribers.send(saying("new"));
        drop(subscribers);
        assert_eq!(events.collect::<Vec<_>>().await, [saying("new")]);
    }

    #[tokio::test]
    async fn only_passively_announced_addresses_are_shown_to_listeners() {
        let mut cache = HashMap::new();
        let mut subscribers = Subscribers::new();
        let id = iroh::SecretKey::generate().public();
        let info = EndpointInfo::from_parts(id, EndpointData::default());
        let item = AddressLookupItem::new(info, NAME, None);
        assert!(cache_discovery(&mut cache, item.clone(), false));
        assert!(subscribers.listen(&cache).next().now_or_never().is_none());
        assert!(cache_discovery(&mut cache, item.clone(), true));
        assert!(!cache_discovery(&mut cache, item.clone(), false));
        let mut now = subscribers.listen(&cache);
        assert_eq!(now.next().now_or_never(), Some(Some(discovered(&item))));
        assert!(now.next().now_or_never().is_none());
        let mut data = EndpointData::default();
        data.set_user_data(Some("updated".parse().unwrap()));
        let changed = AddressLookupItem::new(EndpointInfo::from_parts(id, data), NAME, None);
        assert!(cache_discovery(&mut cache, changed, false));
        assert!(subscribers.listen(&cache).next().now_or_never().is_none());
    }
}
