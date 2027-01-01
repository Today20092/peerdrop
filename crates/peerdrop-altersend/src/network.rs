use crate::{
    Code, Error, Result, wait,
    wire::{Peer, Stream},
};
use blake2::{
    Blake2bMac,
    digest::{Mac, consts::U32},
};
use libudx::UdxRuntime;
use peerdrop::{ActivePath, Cancel, Event, Events};
use peeroxide::{JoinOpts, SwarmConfig, SwarmHandle};
use peeroxide_dht::{
    hyperdht::{HyperDhtHandle, alloc_stream_id},
    hyperdht_messages as dht, noise,
    noise_wrap::NoiseWrap,
    rpc::UserRequestParams,
};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::time::{sleep, timeout};

const HOST_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
const JOIN_LIMIT: Duration = Duration::from_secs(60);

/// Discovery settings. Creating these does no I/O. Defaults to the public
/// HyperDHT bootstrap nodes with up to 24 hours to host or 60 seconds to join.
#[derive(Clone)]
pub struct Network {
    bootstrap: Option<Vec<SocketAddrV4>>,
    pub(crate) search: Duration,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            bootstrap: None,
            search: HOST_LIMIT,
        }
    }
}

pub(crate) struct Connection {
    pub peer: Peer,
    addr: Option<SocketAddr>,
    // Dropping the last handle shuts down the server, discovery and DHT.
    swarm: SwarmHandle,
}

impl Connection {
    pub fn path(&self, events: &Events) {
        if let Some(addr) = self.addr {
            events.emit(Event::Path(ActivePath::Direct(addr)));
        }
    }

    pub async fn close(mut self) {
        self.peer.close().await;
        let _ = timeout(Duration::from_secs(1), self.swarm.destroy()).await;
    }
}

pub(crate) fn topic(code: &Code) -> [u8; 32] {
    let mut mac = Blake2bMac::<U32>::new_from_slice(&code.0).expect("32 byte key");
    mac.update(b"hypercore");
    mac.finalize().into_bytes().into()
}

impl Network {
    /// Replace all bootstrap nodes. An all-loopback list also binds locally.
    #[must_use]
    pub fn bootstrap(mut self, nodes: Vec<SocketAddrV4>) -> Self {
        self.bootstrap = Some(nodes);
        self
    }

    /// Shorten the search, including bootstrap and authentication.
    #[must_use]
    pub fn search_for(mut self, limit: Duration) -> Self {
        self.search = limit.min(HOST_LIMIT);
        self
    }

    pub(crate) async fn connect(
        &self,
        code: &Code,
        hosting: bool,
        cancel: &Cancel,
    ) -> Result<Connection> {
        let work = async {
            let mut config = SwarmConfig::mobile();
            config.max_peers = 4;
            config.dht.dht.bootstrap = match &self.bootstrap {
                Some(nodes) => {
                    if nodes.is_empty() {
                        return Err(Error::NoDirectPath);
                    }
                    if nodes.iter().all(|n| n.ip().is_loopback()) {
                        config.dht.dht.host = Ipv4Addr::LOCALHOST.to_string();
                    }
                    nodes.iter().map(ToString::to_string).collect()
                }
                None => peeroxide::DEFAULT_BOOTSTRAP
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            };
            let (_task, swarm, mut incoming) = peeroxide::spawn(config)
                .await
                .map_err(|_| Error::NoDirectPath)?;
            let key = topic(code);
            if hosting {
                let mut opts = JoinOpts::default();
                opts.client = false;
                swarm
                    .join(key, opts)
                    .await
                    .map_err(|_| Error::NoDirectPath)?;
                loop {
                    let conn = incoming.recv().await.ok_or(Error::NoDirectPath)?;
                    let mut peer = Peer::new(conn.peer.stream);
                    if matches!(
                        timeout(Duration::from_secs(8), peer.authenticate(code, 1)).await,
                        Ok(Ok(()))
                    ) {
                        return Ok(Connection {
                            peer,
                            addr: conn.peer.remote_addr,
                            swarm,
                        });
                    }
                    // A failed proof closes only this connection.
                }
            }
            let dht = swarm.dht();
            loop {
                let replies = dht.lookup(key).await.unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                for candidate in replies.iter().flat_map(|r| &r.peers).take(256) {
                    if !seen.insert(candidate.public_key) {
                        continue;
                    }
                    let attempt = async {
                        let (mut peer, addr) = dial(dht, candidate.public_key).await?;
                        peer.authenticate(code, 2).await.ok()?;
                        Some((peer, addr))
                    };
                    if let Ok(Some((peer, addr))) = timeout(Duration::from_secs(8), attempt).await {
                        return Ok(Connection {
                            peer,
                            addr: Some(addr),
                            swarm,
                        });
                    }
                }
                sleep(Duration::from_secs(1)).await;
            }
        };
        let limit = if hosting {
            self.search
        } else {
            self.search.min(JOIN_LIMIT)
        };
        match wait(cancel, limit, work).await {
            Err(Error::Timeout) => Err(Error::NoDirectPath),
            result => result,
        }
    }
}

// peeroxide 1.8.3's normal dial follows a peer's relay_through automatically.
// Use its Noise and DHT APIs up to that decision, then connect UDX only to the
// endpoint observed by the DHT. No peer-supplied relay or alternate address.
pub(super) async fn dial(node: &HyperDhtHandle, key: [u8; 32]) -> Option<(Peer, SocketAddr)> {
    let target = peeroxide_dht::crypto::hash(&key);
    let replies = node.query_find_peer(target).await.ok()?;
    let socket = node.server_socket().await.ok()??;
    for reply in replies.iter().filter(|r| r.value.is_some()).take(4) {
        let local = alloc_stream_id();
        let mut handshake = NoiseWrap::new_initiator(noise::generate_keypair(), key);
        let payload = dht::NoisePayload {
            version: 1,
            error: 0,
            firewall: dht::FIREWALL_UNKNOWN,
            holepunch: None,
            addresses4: node
                .noise_addresses4(socket.local_addr().await.ok()?.port())
                .await,
            addresses6: vec![],
            udx: Some(dht::UdxInfo {
                version: 1,
                reusable_socket: true,
                id: local.into(),
                seq: 0,
            }),
            secret_stream: Some(dht::SecretStreamInfo { version: 1 }),
            relay_through: None,
            relay_addresses: None,
        };
        let message = dht::HandshakeMessage {
            mode: dht::MODE_FROM_CLIENT,
            noise: handshake.send(&payload).ok()?,
            peer_address: None,
            relay_address: None,
        };
        let mut request = UserRequestParams::default();
        request.command = dht::PEER_HANDSHAKE;
        request.target = Some(target);
        request.value = Some(dht::encode_handshake_to_bytes(&message).ok()?);
        request.timeout_ms = Some(1500);
        request.retries = Some(0);
        let from = &reply.from;
        let Ok(response) = node.dht().request(request, &from.host, from.port).await else {
            continue;
        };
        if response.error != 0 || response.from != *from {
            continue;
        }
        let answer = dht::decode_handshake_from_bytes(&response.value?).ok()?;
        if answer.mode != dht::MODE_REPLY {
            continue;
        }
        let remote = handshake.recv(&answer.noise).ok()?;
        if remote.error != 0 || remote.version != 1 || remote.relay_through.is_some() {
            return None;
        }
        let keys = handshake.finalize().ok()?;
        let server = answer.peer_address?;
        let addr = SocketAddr::new(server.host.parse().ok()?, server.port);
        let stream = UdxRuntime::new().ok()?.create_stream(local).await.ok()?;
        stream.set_read_buffer_limit(Some(1 << 20));
        stream.set_write_buffer_limit(Some(1 << 20));
        stream
            .connect(&socket, u32::try_from(remote.udx?.id).ok()?, addr)
            .await
            .ok()?;
        let stream = Stream::from_session(
            true,
            stream.into_async_stream(),
            keys.tx,
            keys.rx,
            keys.handshake_hash,
            keys.remote_public_key,
        )
        .await
        .ok()?;
        return Some((Peer::new(stream), addr));
    }
    None
}
