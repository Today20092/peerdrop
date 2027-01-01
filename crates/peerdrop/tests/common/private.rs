//! A private network's servers on one address: a relay with a certificate of
//! its own, also as `relay.example`, a pkarr server and a DNS server.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use iroh_relay::server::{
    AllowAll, CertConfig, RelayConfig, RelayUrls, Server, ServerConfig, TlsConfig,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct PrivateServers {
    pub relay: String,
    /// The certificate of the relay, in PEM.
    pub certificate: String,
    pub pkarr: String,
    pub dns: SocketAddr,
    /// What the DNS server says of each name.
    pub names: Arc<Mutex<HashMap<String, Answer>>>,
    /// The names it was asked for.
    pub asked: Arc<Mutex<Vec<String>>>,
    server: Server,
    records: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

pub enum Answer {
    Address([u8; 4]),
    Texts(Vec<String>),
}

impl PrivateServers {
    /// Each on a free port of `ip`, or from `port` on.
    pub async fn start(ip: IpAddr, port: Option<u16>) -> Self {
        Self::known_as(ip, port, None).await
    }

    /// The same, with a relay that peers also reach at `door`.
    pub async fn known_as(ip: IpAddr, port: Option<u16>, door: Option<&str>) -> Self {
        let at = |n| SocketAddr::new(ip, port.map_or(0, |port| port + n));
        let cert = rcgen::generate_simple_self_signed(vec![ip.to_string(), "relay.example".into()])
            .unwrap();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));
        #[expect(deprecated, reason = "a test server needs no post-quantum algorithms")]
        let crypto = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = rustls::ServerConfig::builder_with_provider(crypto)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key)
            .unwrap();
        let https = TcpListener::bind(at(0)).unwrap();
        let cert_config = CertConfig::Manual { server_config };
        let tls = TlsConfig::from_https_listener(https, cert_config).unwrap();
        let relay = format!("https://{}/", tls.https_bind_addr);
        let by_name = format!("https://relay.example:{}/", tls.https_bind_addr.port());
        let urls = [&relay, &by_name]
            .into_iter()
            .map(String::as_str)
            .chain(door);
        let mut config = RelayConfig::new(at(1));
        config.tls = Some(tls);
        config.access = Arc::new(AllowAll);
        config.relay_urls = Some(RelayUrls::new(urls.map(|url| url.parse().unwrap())).unwrap());
        let mut all = ServerConfig::default();
        all.relay = Some(config);
        let server = Server::spawn(all).await.unwrap();

        let records = Arc::default();
        let listener = tokio::net::TcpListener::bind(at(2)).await.unwrap();
        let pkarr = format!("http://{}/pkarr", listener.local_addr().unwrap());
        tokio::spawn(keep_records(listener, Arc::clone(&records)));

        let (names, asked) = (Arc::default(), Arc::default());
        let socket = tokio::net::UdpSocket::bind(at(3)).await.unwrap();
        let dns = socket.local_addr().unwrap();
        tokio::spawn(answer_names(socket, Arc::clone(&names), Arc::clone(&asked)));
        Self {
            relay,
            certificate: cert.cert.pem(),
            pkarr,
            dns,
            names,
            asked,
            server,
            records,
        }
    }

    /// How many peers the pkarr server knows.
    pub fn published(&self) -> usize {
        self.records.lock().unwrap().len()
    }

    /// Whether a record on the pkarr server has `text` in it.
    pub fn publishes(&self, text: &str) -> bool {
        let records = self.records.lock().unwrap();
        let has = |record: &Vec<u8>| record.windows(text.len()).any(|w| w == text.as_bytes());
        records.values().any(has)
    }

    /// The bytes of datagrams that went over the relay.
    pub fn relayed(&self) -> u64 {
        self.server.metrics().server.bytes_sent.get()
    }

    /// How many times a peer came to the relay.
    pub fn came(&self) -> u64 {
        self.server.metrics().server.accepts.get()
    }

    pub async fn stop_relay(self) {
        self.server.shutdown().await.unwrap();
    }
}

/// `PUT /pkarr/<id>` keeps a body, and `GET` gives it back.
async fn keep_records(
    listener: tokio::net::TcpListener,
    records: Arc<Mutex<HashMap<String, Vec<u8>>>>,
) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let records = records.clone();
        tokio::spawn(async move {
            let mut all = Vec::new();
            let end = loop {
                if let Some(end) = all.windows(4).position(|w| w == b"\r\n\r\n") {
                    break end;
                }
                if stream.read_buf(&mut all).await.unwrap_or(0) == 0 {
                    return;
                }
            };
            let head = String::from_utf8_lossy(&all[..end]).to_lowercase();
            let mut body = all.split_off(end + 4);
            let mut line = head.lines().next().unwrap().split(' ');
            let (method, path) = (line.next().unwrap(), line.next().unwrap().to_owned());
            let reply = if method == "put" {
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "));
                let len: usize = len.unwrap().parse().unwrap();
                while body.len() < len && stream.read_buf(&mut body).await.unwrap_or(0) > 0 {}
                records.lock().unwrap().insert(path, body);
                Some(Vec::new())
            } else {
                records.lock().unwrap().get(&path).cloned()
            };
            let status = if reply.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let reply = reply.unwrap_or_default();
            let len = reply.len();
            let head =
                format!("HTTP/1.1 {status}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n");
            let _ = stream.write_all(&[head.into_bytes(), reply].concat()).await;
        });
    }
}

async fn answer_names(
    socket: tokio::net::UdpSocket,
    names: Arc<Mutex<HashMap<String, Answer>>>,
    asked: Arc<Mutex<Vec<String>>>,
) {
    let mut query = [0; 512];
    while let Ok((len, from)) = socket.recv_from(&mut query).await {
        let (mut at, mut labels) = (12, Vec::new());
        while query[at] > 0 {
            let end = at + 1 + usize::from(query[at]);
            labels.push(String::from_utf8_lossy(&query[at + 1..end]).to_lowercase());
            at = end;
        }
        let name = labels.join(".");
        let kind = query[at + 2];
        let question = &query[12..at + 5];
        assert!(len >= at + 5);
        asked.lock().unwrap().push(name.clone());
        let found = match names.lock().unwrap().get(&name) {
            Some(Answer::Address(ip)) if kind == 1 => vec![ip.to_vec()],
            Some(Answer::Texts(texts)) if kind == 16 => {
                let text = |t: &String| [&[t.len() as u8], t.as_bytes()].concat();
                texts.iter().map(text).collect()
            }
            _ => Vec::new(),
        };
        // The id, "a fine answer", one question, the answers, nothing else.
        let count = found.len() as u8;
        let head = [query[0], query[1], 0x85, 0x80, 0, 1, 0, count, 0, 0, 0, 0];
        let mut reply = [&head, question].concat();
        for data in found {
            reply.extend([0xc0, 12, 0, kind, 0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
            reply.extend(data);
        }
        let _ = socket.send_to(&reply, from).await;
    }
}
