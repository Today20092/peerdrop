//! One WebRTC data channel, by str0m, that carries the packets of a [`Link`].

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, IceCreds, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

use crate::pipe::Link;
use crate::signal::{self, Details};

pub struct Made {
    rtc: Rtc,
    sockets: Vec<Arc<UdpSocket>>,
    initiator: bool,
}

fn wrong(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Listens on `binds` only, and says how the other side can reach them.
pub async fn make(binds: &[IpAddr], initiator: bool) -> Result<(Made, Details), String> {
    let mut rtc = Rtc::builder().build(Instant::now());
    let (mut sockets, mut candidates) = (Vec::new(), Vec::new());
    for ip in binds {
        let socket = UdpSocket::bind((*ip, 0)).await.map_err(wrong)?;
        let at = socket.local_addr().map_err(wrong)?;
        let candidate = Candidate::host(at, "udp").map_err(wrong)?;
        candidates.push(signal::Candidate {
            ip: at.ip().to_string(),
            port: at.port(),
            priority: candidate.prio(),
            kind: "host".into(),
        });
        rtc.add_local_candidate(candidate);
        sockets.push(Arc::new(socket));
    }
    let mut api = rtc.direct_api();
    api.set_ice_controlling(initiator);
    let creds = api.local_ice_credentials();
    let bytes = &api.local_dtls_fingerprint().bytes;
    let details = Details {
        ufrag: creds.ufrag,
        pwd: creds.pass,
        fingerprint: bytes.iter().map(|b| format!("{b:02x}")).collect(),
        candidates,
    };
    let made = Made {
        rtc,
        sockets,
        initiator,
    };
    Ok((made, details))
}

impl Made {
    /// Carries packets until the channel or the pipe ends. `theirs` is checked.
    pub async fn run(
        self,
        theirs: Details,
        link: Link,
        opened: oneshot::Sender<()>,
    ) -> Result<(), String> {
        let result = self.carry(theirs, &link, opened).await;
        link.close();
        result
    }

    async fn carry(
        mut self,
        theirs: Details,
        link: &Link,
        opened: oneshot::Sender<()>,
    ) -> Result<(), String> {
        for c in &theirs.candidates {
            // A browser's `.local` name is not looked up: its own checks reach this side first.
            let Ok(ip) = c.ip.parse::<IpAddr>() else {
                continue;
            };
            let at = SocketAddr::new(ip, c.port);
            self.rtc
                .add_remote_candidate(Candidate::host(at, "udp").map_err(wrong)?);
        }
        let pairs: Vec<_> = theirs
            .fingerprint
            .as_bytes()
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).to_uppercase())
            .collect();
        let mut api = self.rtc.direct_api();
        api.set_remote_ice_credentials(IceCreds {
            ufrag: theirs.ufrag,
            pass: theirs.pwd,
        });
        api.set_remote_fingerprint(format!("sha-256 {}", pairs.join(":")).parse()?);
        // As in the description that the page makes: an answer is `active`.
        api.start_dtls(!self.initiator).map_err(wrong)?;
        api.start_sctp(!self.initiator);
        let channel = api.create_data_channel(ChannelConfig {
            label: "peerdrop".into(),
            ordered: false,
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            negotiated: Some(0),
            protocol: String::new(),
        });

        let (arrive, mut arrived) = mpsc::channel::<(SocketAddr, SocketAddr, Vec<u8>)>(1024);
        for socket in &self.sockets {
            let (socket, arrive) = (socket.clone(), arrive.clone());
            tokio::spawn(async move {
                let at = socket.local_addr()?;
                let mut buf = vec![0; 65_536];
                while !arrive.is_closed() {
                    // Windows reports an unreachable peer here. That ends nothing.
                    if let Ok((n, from)) = socket.recv_from(&mut buf).await
                        && arrive.send((at, from, buf[..n].to_vec())).await.is_err()
                    {
                        break;
                    }
                }
                io::Result::Ok(())
            });
        }
        self.turn(channel, link, opened, &mut arrived).await
    }

    async fn turn(
        &mut self,
        channel: ChannelId,
        link: &Link,
        opened: oneshot::Sender<()>,
        arrived: &mut mpsc::Receiver<(SocketAddr, SocketAddr, Vec<u8>)>,
    ) -> Result<(), String> {
        let (mut opened, mut waiting) = (Some(opened), None::<Bytes>);
        loop {
            let until = loop {
                match self.rtc.poll_output().map_err(wrong)? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(t) => {
                        let from =
                            |s: &&Arc<UdpSocket>| s.local_addr().is_ok_and(|a| a == t.source);
                        if let Some(socket) = self.sockets.iter().find(from) {
                            let _ = socket.send_to(&t.contents, t.destination).await;
                        }
                    }
                    Output::Event(Event::ChannelOpen(id, _)) if id == channel => {
                        if let Some(opened) = opened.take() {
                            let _ = opened.send(());
                        }
                    }
                    Output::Event(Event::ChannelData(data))
                        if data.id == channel && data.binary =>
                    {
                        link.inbox.push(data.data.into());
                    }
                    Output::Event(Event::ChannelClose(_)) => return Ok(()),
                    Output::Event(Event::IceConnectionStateChange(
                        IceConnectionState::Disconnected,
                    )) => return Err("the direct way was lost".into()),
                    Output::Event(_) => {}
                }
            };
            if let Some(packet) = waiting.take()
                && let Some(mut open) = self.rtc.channel(channel)
            {
                if open.write(true, &packet).map_err(wrong)? {
                    continue; // and poll what that made
                }
                waiting = Some(packet);
            }
            let now = Instant::now();
            let until = until.clamp(now, now + Duration::from_secs(1));
            let more = std::future::poll_fn(|cx| link.out.poll_pop(cx));
            tokio::select! {
                Some((at, from, bytes)) = arrived.recv() => {
                    if let Ok(receive) = Receive::new(Protocol::Udp, from, at, &bytes) {
                        let input = Input::Receive(Instant::now(), receive);
                        if self.rtc.accepts(&input) {
                            self.rtc.handle_input(input).map_err(wrong)?;
                        }
                    }
                }
                packet = more, if opened.is_none() && waiting.is_none() => match packet {
                    Some(packet) => waiting = Some(packet),
                    None => {
                        self.rtc.direct_api().close_data_channel(channel);
                        while let Output::Transmit(t) = self.rtc.poll_output().map_err(wrong)? {
                            for socket in &self.sockets {
                                let _ = socket.send_to(&t.contents, t.destination).await;
                            }
                        }
                        return Ok(());
                    }
                },
                () = tokio::time::sleep_until(until.into()) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now())).map_err(wrong)?;
                }
            }
        }
    }
}
