use super::{Peer, TxtData, sender::MdnsMsg};
use acto::{ActoCell, ActoRef, ActoRuntime};
use hickory_proto::{
    op::Message,
    rr::{DNSClass, Name, RData, RecordType},
};
use std::{collections::BTreeMap, net::IpAddr, str::FromStr, sync::Arc, time::Instant};
use thiserror::Error;
use tokio::net::UdpSocket;

/// Errors that can occur when receiving on the socket.
#[derive(Debug, Error)]
#[error("Could not receive from the socket")]
pub struct ReceiverError {
    #[from]
    source: std::io::Error,
}

/// Added by PeerDrop: what one datagram may name. A device answers for itself,
/// with one service for each port and one address for each network.
const MOST_SERVICES: usize = 32;
const MOST_ADDRESSES: usize = 64;

fn packet_buffer() -> Vec<u8> {
    // Windows returns WSAEMSGSIZE instead of truncating oversized datagrams.
    vec![0; 65_535]
}

pub async fn receiver(
    _ctx: ActoCell<(), impl ActoRuntime>,
    service_name: Name,
    socket: Arc<UdpSocket>,
    target: ActoRef<MdnsMsg>,
) -> Result<(), ReceiverError> {
    // Changed by Waft from upstream's `[0; 1472]`: mDNS packets can be far bigger,
    // and Windows fails such a receive (error 10040) instead of truncating it,
    // which stops discovery for good.
    let mut buf = packet_buffer();
    loop {
        let (len, addr) = socket
            .recv_from(&mut buf)
            .await
            .map_err(ReceiverError::from)?;
        let msg = &buf[..len];
        tracing::trace!("received {} bytes from {}", len, addr);
        if let Some(msg) = handle_msg(msg, &service_name, addr.ip()) {
            target.send(msg);
        }
    }
}

// Added by PeerDrop: the top bit of the class is mDNS's cache-flush bit
// (RFC 6762 §10.2), which other responders set.
fn is_internet(class: DNSClass) -> bool {
    u16::from(class) & 0x7fff == u16::from(DNSClass::IN)
}

fn handle_msg(buf: &[u8], service_name: &Name, addr: IpAddr) -> Option<MdnsMsg> {
    let packet = match Message::from_vec(buf) {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("error parsing mDNS packet: {}", e);
            return None;
        }
    };
    for question in &packet.queries {
        if question.query_class() != DNSClass::IN {
            tracing::trace!(
                "received mDNS query with wrong class {}",
                question.query_class()
            );
            continue;
        }
        if question.query_type() != RecordType::PTR {
            tracing::trace!(
                "received mDNS query with wrong type {}",
                question.query_type()
            );
            continue;
        }
        if question.name() != service_name {
            tracing::trace!("received mDNS query for wrong service {}", question.name());
            continue;
        }
        tracing::debug!("received mDNS query for {}", question.name());
        return Some(match addr {
            IpAddr::V4(_) => MdnsMsg::QueryV4,
            IpAddr::V6(_) => MdnsMsg::QueryV6,
        });
    }

    let local = Name::from_str("local.").unwrap();

    let mut peer_ports: BTreeMap<Name, Vec<(u16, String)>> = BTreeMap::new();
    let mut peer_txt: BTreeMap<String, TxtData> = BTreeMap::new();
    let mut services = 0;
    // Changed by PeerDrop: upstream reads services only among the answers and
    // addresses only among the additionals, as its own sender puts them. Other
    // DNS-SD responders send them in either section (RFC 6763 §12).
    let records = || packet.answers.iter().chain(&packet.additionals);
    for response in records() {
        if !is_internet(response.dns_class) {
            tracing::trace!(
                "received mDNS response with wrong class {:?}",
                response.dns_class
            );
            continue;
        }
        let name = &response.name;
        if name.base_name() != *service_name {
            tracing::trace!("received mDNS response with wrong service {}", name);
            continue;
        }
        tracing::debug!("received mDNS response for {}", name);
        let Some(peer_id_bytes) = name.iter().next() else {
            continue;
        };
        let Ok(peer_id) = std::str::from_utf8(peer_id_bytes) else {
            tracing::debug!(
                "received mDNS response with invalid peer ID {:?}",
                peer_id_bytes
            );
            continue;
        };
        match &response.data {
            RData::SRV(srv) if services < MOST_SERVICES => {
                services += 1;
                peer_ports
                    .entry(srv.target.clone())
                    .or_default()
                    .push((srv.port, peer_id.to_string()));
            }
            RData::TXT(txt) => {
                for s in txt.txt_data.iter() {
                    let Ok(s) = std::str::from_utf8(s) else {
                        continue;
                    };
                    if s.is_empty() {
                        continue;
                    }
                    let (key, value) = match s.split_once('=') {
                        Some((key, value)) => (key, Some(value)),
                        None => (s, None),
                    };
                    let map = peer_txt.entry(peer_id.to_string()).or_default();
                    if !map.contains_key(key) {
                        map.insert(key.to_string(), value.map(ToString::to_string));
                    }
                }
            }
            _ => {
                tracing::trace!("received mDNS response with wrong data {:?}", response.data);
            }
        }
    }

    let mut peer_addrs: BTreeMap<String, Vec<(IpAddr, u16)>> = BTreeMap::new();
    for additional in records() {
        if !is_internet(additional.dns_class) {
            tracing::trace!(
                "received mDNS additional with wrong class {:?}",
                additional.dns_class
            );
            continue;
        }
        let name = &additional.name;
        if name.base_name() != local {
            tracing::trace!("received mDNS additional for wrong service {}", name);
            continue;
        }
        tracing::trace!("received mDNS additional for {}", name);
        let ip: IpAddr = match &additional.data {
            RData::A(a) => a.0.into(),
            RData::AAAA(a) => a.0.into(),
            _ => {
                tracing::debug!(
                    "received mDNS additional with wrong data {:?}",
                    additional.data
                );
                continue;
            }
        };
        for (port, peer_id) in peer_ports.get(name).map(|x| &**x).unwrap_or(&[]) {
            let addrs = peer_addrs.entry(peer_id.clone()).or_default();
            if addrs.len() < MOST_ADDRESSES {
                addrs.push((ip, *port));
            }
        }
    }
    let mut ret = BTreeMap::new();
    for (peer_id, mut addrs) in peer_addrs {
        addrs.sort_unstable();
        addrs.dedup();
        let txt = peer_txt.remove(&peer_id).unwrap_or_default();
        let last_seen = Instant::now();
        let peer = Peer {
            addrs,
            last_seen,
            txt,
        };
        ret.insert(peer_id, peer);
    }
    Some(MdnsMsg::Response(ret))
}

// Added by PeerDrop (see WAFT.md).
#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::rr::{
        Record,
        rdata::{A, PTR, SRV, TXT},
    };

    #[tokio::test]
    async fn large_discovery_datagram_arrives_in_full() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let packet = [42; 4096];
        socket
            .send_to(&packet, socket.local_addr().unwrap())
            .await
            .unwrap();
        let mut buf = packet_buffer();
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            socket.recv_from(&mut buf),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&buf[..n], &packet);
    }

    #[test]
    fn one_datagram_names_few_peers_and_addresses() {
        let service = Name::from_str("_peerdrop._udp.local.").unwrap();
        let host = Name::from_str("h.local.").unwrap();
        let mut msg = Message::response(0, hickory_proto::op::OpCode::Query);
        for n in 0..1000 {
            let name = Name::from_str(&format!("{n:x}._peerdrop._udp.local.")).unwrap();
            let srv = SRV::new(0, 0, 4433, host.clone());
            msg.add_answer(Record::from_rdata(name, 60, RData::SRV(srv)));
        }
        for n in 0..500_u16 {
            let [high, low] = n.to_be_bytes();
            let address = A::new(10, 0, high, low);
            msg.add_additional(Record::from_rdata(host.clone(), 60, RData::A(address)));
        }
        let from = IpAddr::from([10, 0, 0, 9]);
        let read = handle_msg(&msg.to_vec().unwrap(), &service, from);
        let Some(MdnsMsg::Response(peers)) = read else {
            panic!("no response");
        };
        assert_eq!(peers.len(), MOST_SERVICES);
        assert!(peers.values().all(|p| p.addrs.len() == MOST_ADDRESSES));
    }

    #[test]
    fn reads_what_other_responders_send() {
        let service = Name::from_str("_peerdrop._udp.local.").unwrap();
        let name = Name::from_str("abc._peerdrop._udp.local.").unwrap();
        let host = Name::from_str("abc.local.").unwrap();
        let ptr = Record::from_rdata(service.clone(), 60, RData::PTR(PTR(name.clone())));
        let details = [
            Record::from_rdata(
                name.clone(),
                60,
                RData::SRV(SRV::new(0, 0, 4433, host.clone())),
            ),
            Record::from_rdata(name, 60, RData::TXT(TXT::new(vec!["user-data=v=2".into()]))),
            Record::from_rdata(host, 60, RData::A(A::new(192, 168, 8, 2))),
        ];
        // The answer to a question has the details as additionals; an
        // announcement has everything as answers.
        for announced in [false, true] {
            let mut msg = Message::response(0, hickory_proto::op::OpCode::Query);
            msg.add_answer(ptr.clone());
            for mut record in details.clone() {
                record.dns_class = DNSClass::from(0x8001);
                if announced {
                    msg.add_answer(record);
                } else {
                    msg.add_additional(record);
                }
            }
            let from = IpAddr::from([192, 168, 8, 2]);
            let read = handle_msg(&msg.to_vec().unwrap(), &service, from);
            let Some(MdnsMsg::Response(peers)) = read else {
                panic!("no response");
            };
            assert_eq!(peers["abc"].addrs, [(from, 4433)]);
            assert_eq!(peers["abc"].txt["user-data"].as_deref(), Some("v=2"));
        }
    }
}
