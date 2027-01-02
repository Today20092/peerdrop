//! Asks the router of this network over UPnP for one chosen outside port.
//! `portmapper` cannot name a port, and a certificate from Let's Encrypt or a
//! device that asks for its address needs exactly one.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use igd_next::aio::Gateway;
use igd_next::aio::tokio::{Tokio, search_gateway};
use igd_next::{
    AddPortError, GetGenericPortMappingEntryError as EntryError, PortMappingProtocol, RequestError,
    SearchOptions,
};
use tokio::sync::OwnedMutexGuard;

/// How long the router has for everything that one renewal or closing asks of
/// it. An opening has it twice: to find the router, and for the rule.
const ANSWER: Duration = Duration::from_secs(5);
/// How long the router keeps an entry that nobody renews, in seconds.
pub const LEASE: u32 = 3600;
/// The entries read at most. A router holds far fewer.
const ENTRIES: u32 = 1024;
const NAME: &str = "peerdrop relay";

/// Why the router does not send the port here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// An existing rule conflicts with the relay's request.
    Taken,
    /// The router itself has no public address.
    Shared,
    /// It does not speak UPnP, or refuses.
    Closed,
}

/// Where the router is and who asks.
#[derive(Clone)]
pub struct Route {
    /// Where it hears UPnP searches.
    router: SocketAddr,
    /// This device in its network.
    here: IpAddr,
    /// The addresses that igd-next trusts besides those it trusts anyway:
    /// none, but loopback in tests.
    trusted: Vec<IpAddr>,
    /// Removing a rejected rule renumbers the entries being read for the other port.
    entries: Arc<tokio::sync::Mutex<()>>,
    /// The entries that this run made before and could not take out yet.
    pub left: Vec<Rule>,
}

/// An entry of this run, and what the router calls it.
#[derive(Clone)]
pub struct Rule {
    protocol: PortMappingProtocol,
    outside: u16,
    here: SocketAddr,
    name: Option<String>,
}

impl Route {
    /// The way from `bind` to the gateway of the local network.
    pub fn find(bind: IpAddr) -> Option<Self> {
        let gateway = netwatch::interfaces::HomeRouter::new()?.gateway;
        if !matches!(gateway, IpAddr::V4(ip) if ip.is_private()) {
            return None;
        }
        let router = SocketAddr::new(gateway, 1900);
        // This sends nothing. It says which address of this device leads there.
        let socket = UdpSocket::bind((bind, 0)).ok()?;
        socket.connect(router).ok()?;
        Some(Self {
            router,
            here: socket.local_addr().ok()?.ip(),
            trusted: Vec::new(),
            entries: Arc::default(),
            left: Vec::new(),
        })
    }

    pub fn is_loopback(&self) -> bool {
        self.router.ip().is_loopback()
    }

    async fn gateway(&self) -> Result<Gateway<Tokio>, Why> {
        let mut options = SearchOptions::default();
        options.bind_addr = (self.here, 0).into();
        // To the router alone, not to the whole network.
        options.broadcast_address = self.router;
        options.timeout = Some(ANSWER);
        options.allowed_gateway_ips.clone_from(&self.trusted);
        let gateway = search_gateway(options).await.map_err(|_| Why::Closed)?;
        // igd-next lets the control URL name no other address than this one.
        if gateway.addr.ip() == self.router.ip() {
            Ok(gateway)
        } else {
            Err(Why::Closed)
        }
    }

    /// Has the router send its port `outside` to the port `inside` of this
    /// device. Gives the address that the outside then sees.
    pub async fn open(
        &self,
        protocol: PortMappingProtocol,
        outside: u16,
        inside: u16,
    ) -> Result<(Opened, Ipv4Addr), Why> {
        let found = tokio::time::timeout(ANSWER, async {
            let gateway = self.gateway().await?;
            let Ok(IpAddr::V4(ip)) = gateway.get_external_ip().await else {
                return Err(Why::Closed);
            };
            if !super::list::public(ip.into()) {
                return Err(Why::Shared);
            }
            Ok((gateway, ip))
        });
        let (gateway, ip) = found.await.unwrap_or(Err(Why::Closed))?;
        let here = (self.here, inside).into();
        let ours =
            |rule: &&Rule| (rule.protocol, rule.outside, rule.here) == (protocol, outside, here);
        let left = self.left.iter().find(ours);
        let mut opened = Opened {
            gateway,
            entries: self.entries.clone(),
            protocol,
            outside,
            here,
            made: left.is_some(),
            name: left.map_or_else(|| Some(NAME.into()), |rule| rule.name.clone()),
        };
        // The time starts when it is this port's turn.
        let turn = self.entries.clone().lock_owned().await;
        let held = tokio::time::timeout(ANSWER, opened.hold(turn)).await;
        match held.unwrap_or(Err(Why::Closed)) {
            Ok(()) => Ok((opened, ip)),
            Err(why) => {
                if why != Why::Taken {
                    opened.close().await;
                }
                Err(why)
            }
        }
    }
}

/// Who gets what arrives at an outside port.
enum Holder {
    Nobody,
    /// This program, for so many seconds. 0 is without an end.
    Us(u32),
    /// It leads here, and no name was read since this run made an entry.
    Renamed(u32),
    Other,
}

/// An outside port that leads here.
pub struct Opened {
    gateway: Gateway<Tokio>,
    entries: Arc<tokio::sync::Mutex<()>>,
    protocol: PortMappingProtocol,
    outside: u16,
    here: SocketAddr,
    /// Whether this run made the entry, and so removes it.
    made: bool,
    /// What the router calls the entry, as some cut or drop the name they
    /// get. `None` from the moment it is made until it is read.
    name: Option<String>,
}

impl Opened {
    // A lease can outlive this machine's address on the network.
    fn still_here(&self) -> bool {
        let gateway = self.gateway.addr.ip();
        if gateway.is_loopback() {
            return self.here.ip() == gateway;
        }
        Route::find(self.here.ip()).is_some_and(|route| route.router.ip() == gateway)
    }

    /// A router that does not tell its entries gets no request either: some
    /// overwrite the entry of another device without a word.
    async fn holder(&mut self, just_made: bool) -> Result<Holder, Why> {
        for index in 0..ENTRIES {
            let entry = match self.gateway.get_generic_port_mapping_entry(index).await {
                Ok(entry) => entry,
                // Past the last one. Some routers say 714 for that.
                Err(
                    EntryError::SpecifiedArrayIndexInvalid
                    | EntryError::RequestError(RequestError::ErrorCode(714, _)),
                ) => return Ok(Holder::Nobody),
                Err(_) => return Err(Why::Closed),
            };
            if entry.external_port == self.outside && entry.protocol == self.protocol {
                let here = entry.enabled
                    && entry.remote_host.is_empty()
                    && entry.internal_client.parse() == Ok(self.here.ip())
                    && entry.internal_port == self.here.port();
                if !here {
                    return Ok(Holder::Other);
                }
                let shown = entry.port_mapping_description;
                // After a missed read, a longer name could be a replacement.
                let wrapped = just_made && shown.contains(NAME);
                if self.name.is_none() && !wrapped && !NAME.starts_with(&shown) {
                    return Ok(Holder::Renamed(entry.lease_duration));
                }
                let same = *self.name.get_or_insert_with(|| shown.clone()) == shown;
                return Ok(if same || (!self.made && entry.lease_duration == 0) {
                    Holder::Us(entry.lease_duration)
                } else {
                    Holder::Other
                });
            }
        }
        Err(Why::Closed)
    }

    async fn hold(&mut self, entries: OwnedMutexGuard<()>) -> Result<(), Why> {
        let new = match self.holder(false).await? {
            Holder::Other | Holder::Renamed(_) => return Err(Why::Taken),
            Holder::Us(0) => return Ok(()),
            Holder::Us(_) => {
                // Renewing an existing rule cannot remove it.
                drop(entries);
                false
            }
            Holder::Nobody => true,
        };
        self.made |= new;
        let add = |lease| {
            self.gateway
                .add_port(self.protocol, self.outside, self.here, lease, NAME)
        };
        let (added, requested) = match add(LEASE).await {
            Err(AddPortError::OnlyPermanentLeasesSupported) => (add(0).await, 0),
            added => (added, LEASE),
        };
        added.map_err(|error| match error {
            AddPortError::PortInUse => Why::Taken,
            _ => Why::Closed,
        })?;
        if new {
            self.name = None;
            return match self.holder(true).await? {
                Holder::Us(_) => Ok(()),
                Holder::Renamed(lease) => {
                    // The lease can only have counted down during this request.
                    if lease <= requested && u64::from(requested - lease) <= ANSWER.as_secs() {
                        let _ = self.gateway.remove_port(self.protocol, self.outside).await;
                    }
                    Err(Why::Taken)
                }
                Holder::Other => Err(Why::Taken),
                Holder::Nobody => Err(Why::Closed),
            };
        }
        Ok(())
    }

    /// Asks again before the lease ends. An error means that the port no
    /// longer leads here for sure.
    pub async fn renew(&mut self) -> Result<(), Why> {
        if !self.still_here() {
            return Err(Why::Closed);
        }
        let held = tokio::time::timeout(ANSWER, async {
            let turn = self.entries.clone().lock_owned().await;
            self.hold(turn).await
        })
        .await;
        held.unwrap_or(Err(Why::Closed))
    }

    /// The address that the router has outside now.
    pub async fn outside_address(&self) -> Option<Ipv4Addr> {
        let asked = tokio::time::timeout(ANSWER, self.gateway.get_external_ip()).await;
        match asked.ok()?.ok()? {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }
    }

    /// Removes the entry if this run made it and it still leads here.
    pub async fn close(&mut self) {
        if !self.made || !self.still_here() {
            return;
        }
        // A removal that hangs before this one takes none of its time.
        let _turn = self.entries.clone().lock_owned().await;
        let _ = tokio::time::timeout(ANSWER, async {
            self.made = match self.holder(false).await {
                Ok(Holder::Us(_)) => {
                    let removed = self.gateway.remove_port(self.protocol, self.outside);
                    removed.await.is_err()
                }
                Ok(Holder::Nobody | Holder::Other) => false,
                Ok(Holder::Renamed(_)) | Err(_) => true,
            };
        })
        .await;
    }

    /// The entry, if this run made it and did not see it go.
    pub fn left(&self) -> Option<Rule> {
        self.made.then(|| Rule {
            protocol: self.protocol,
            outside: self.outside,
            here: self.here,
            name: self.name.clone(),
        })
    }

    /// Whether both are for the same port of the router.
    pub fn is_for(&self, other: &Self) -> bool {
        (self.protocol, self.outside) == (other.protocol, other.outside)
    }

    /// Its port at the router, for a person.
    pub fn port(&self) -> String {
        format!("{} {}", self.protocol, self.outside)
    }
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use PortMappingProtocol::{TCP, UDP};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::super::{
        CLOSING, Mapping, any_port, close, keep, map_port, outside_port, renew_ports,
    };
    use super::*;

    const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const SERVICE: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";

    /// What a router holds for one outside port.
    #[derive(Debug, Clone, PartialEq)]
    pub(in crate::relay) struct Entry {
        protocol: String,
        outside: String,
        to: (String, String),
        lease: String,
        remote: String,
        enabled: bool,
        name: String,
    }

    fn entry(outside: u16, to: (&str, u16), lease: u32) -> Entry {
        Entry {
            protocol: "TCP".into(),
            outside: outside.to_string(),
            to: (to.0.into(), to.1.to_string()),
            lease: lease.to_string(),
            remote: String::new(),
            enabled: true,
            name: NAME.into(),
        }
    }

    struct Told {
        entries: Vec<Entry>,
        /// The address it has outside.
        ip: &'static str,
        /// The host of its control URL.
        control: String,
        permanent_only: bool,
        taken_on_add: bool,
        /// What it makes of an entry it is asked to add.
        keeps: fn(&mut Entry),
        /// Whether the first look at its entries after an addition fails.
        loses_read: bool,
        wait_for_both: Option<Arc<tokio::sync::Barrier>>,
        tells_entries: bool,
        changes: Vec<&'static str>,
        /// Keeps the entry of this protocol: says so, or never answers.
        clings: Option<(&'static str, bool)>,
        /// How long it takes to tell one entry.
        slow: Duration,
        /// Which requests get no answer, and whether one arrived.
        hangs: fn(&str) -> bool,
        left_open: bool,
        /// It restarted, and this device has another address since. The rules
        /// of before cannot be renewed until somebody searches for it again.
        restarted: bool,
    }

    /// A router on this computer.
    #[derive(Clone)]
    pub(in crate::relay) struct Fake {
        told: Arc<Mutex<Told>>,
        ssdp: SocketAddr,
    }

    fn field(text: &str, name: &str) -> String {
        let from = text.split(&format!("<{name}>")).nth(1).unwrap_or("");
        from.split("</").next().unwrap().to_owned()
    }

    impl Fake {
        pub(in crate::relay) async fn new(entries: Vec<Entry>) -> Self {
            Self::answering_from(HERE, entries).await.unwrap()
        }

        /// It hears searches here, and the device at `ip` answers them.
        async fn answering_from(ip: Ipv4Addr, entries: Vec<Entry>) -> std::io::Result<Self> {
            let ssdp = tokio::net::UdpSocket::bind((HERE, 0)).await?;
            let web = tokio::net::TcpListener::bind((ip, 0)).await?;
            let answers = tokio::net::UdpSocket::bind((ip, 0)).await?;
            let at = web.local_addr().unwrap();
            let fake = Self {
                told: Arc::new(Mutex::new(Told {
                    entries,
                    ip: "9.9.9.9",
                    control: at.to_string(),
                    permanent_only: false,
                    taken_on_add: false,
                    keeps: |_| (),
                    loses_read: false,
                    wait_for_both: None,
                    tells_entries: true,
                    changes: Vec::new(),
                    clings: None,
                    slow: Duration::ZERO,
                    hangs: |_| false,
                    left_open: false,
                    restarted: false,
                })),
                ssdp: ssdp.local_addr().unwrap(),
            };
            let searched = fake.told.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 2048];
                loop {
                    let (_, from) = ssdp.recv_from(&mut buffer).await.unwrap();
                    searched.lock().unwrap().restarted = false;
                    let answer = format!("HTTP/1.1 200 OK\r\nLOCATION: http://{at}/device\r\n\r\n");
                    answers.send_to(answer.as_bytes(), from).await.unwrap();
                }
            });
            let served = fake.clone();
            tokio::spawn(async move {
                loop {
                    let (stream, _) = web.accept().await.unwrap();
                    tokio::spawn(served.clone().serve(stream));
                }
            });
            Ok(fake)
        }

        async fn serve(self, mut stream: TcpStream) {
            let mut asked = String::new();
            loop {
                let mut buffer = [0; 4096];
                let n = stream.read(&mut buffer).await.unwrap();
                asked.push_str(std::str::from_utf8(&buffer[..n]).unwrap());
                let done = asked.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let head = head.to_lowercase();
                    let length = head.split("content-length: ").nth(1);
                    let length = length.map_or("0", |rest| rest.lines().next().unwrap());
                    body.len() >= length.parse().unwrap()
                });
                if n == 0 || done {
                    break;
                }
            }
            if asked.contains("#AddPortMapping") {
                let wait = self.told.lock().unwrap().wait_for_both.clone();
                if let Some(wait) = wait {
                    wait.wait().await;
                }
            }
            let (clings, slow, hangs) = {
                let mut told = self.told.lock().unwrap();
                let hangs = (told.hangs)(&asked);
                told.left_open |= hangs;
                (told.clings, told.slow, hangs)
            };
            if hangs {
                return std::future::pending().await;
            }
            if asked.contains("#GetGenericPortMappingEntry") {
                tokio::time::sleep(slow).await;
            }
            if asked.contains("#DeletePortMapping")
                && clings.is_some_and(|(kind, says)| !says && field(&asked, "NewProtocol") == kind)
            {
                return std::future::pending().await;
            }
            let answer = self.answer(&asked);
            let answer = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
        }

        fn answer(&self, asked: &str) -> String {
            let mut told = self.told.lock().unwrap();
            if asked.starts_with("GET /device") {
                return format!(
                    "<root><device><serviceList><service><serviceType>{SERVICE}</serviceType>\
                     <SCPDURL>/actions</SCPDURL><controlURL>http://{}/control</controlURL>\
                     </service></serviceList></device></root>",
                    told.control
                );
            }
            if asked.starts_with("GET /actions") {
                let action = |name: &str, arguments: &[&str]| {
                    let argument = |name: &&str| {
                        format!("<argument><name>{name}</name><direction>in</direction></argument>")
                    };
                    let arguments: String = arguments.iter().map(argument).collect();
                    format!(
                        "<action><name>{name}</name><argumentList>{arguments}</argumentList></action>"
                    )
                };
                let port = ["NewRemoteHost", "NewExternalPort", "NewProtocol"];
                let more = [
                    "NewInternalPort",
                    "NewInternalClient",
                    "NewLeaseDuration",
                    "NewEnabled",
                    "NewPortMappingDescription",
                ];
                let add = action("AddPortMapping", &[&port[..], &more[..]].concat());
                let delete = action("DeletePortMapping", &port);
                return format!("<scpd><actionList>{add}{delete}</actionList></scpd>");
            }
            let mut wanted = Entry {
                protocol: field(asked, "NewProtocol"),
                outside: field(asked, "NewExternalPort"),
                to: (
                    field(asked, "NewInternalClient"),
                    field(asked, "NewInternalPort"),
                ),
                lease: field(asked, "NewLeaseDuration"),
                remote: field(asked, "NewRemoteHost"),
                enabled: field(asked, "NewEnabled") == "1",
                name: field(asked, "NewPortMappingDescription"),
            };
            let same =
                |one: &Entry| (&one.protocol, &one.outside) == (&wanted.protocol, &wanted.outside);
            let place = told.entries.iter().position(same);
            let done = if asked.contains("#GetExternalIPAddress") {
                let ip = told.ip;
                Ok((
                    "GetExternalIPAddress",
                    format!("<NewExternalIPAddress>{ip}</NewExternalIPAddress>"),
                ))
            } else if asked.contains("#GetGenericPortMappingEntry") {
                let index: usize = field(asked, "NewPortMappingIndex").parse().unwrap();
                let lost = told.loses_read && told.changes.last() == Some(&"add");
                told.loses_read &= !lost;
                match told.entries.get(index) {
                    _ if lost || told.restarted || !told.tells_entries => Err(501),
                    None => Err(713),
                    Some(one) => Ok((
                        "GetGenericPortMappingEntry",
                        format!(
                            "<NewRemoteHost>{}</NewRemoteHost><NewExternalPort>{}</NewExternalPort>\
                             <NewProtocol>{}</NewProtocol><NewInternalPort>{}</NewInternalPort>\
                             <NewInternalClient>{}</NewInternalClient><NewEnabled>{}</NewEnabled>\
                             <NewPortMappingDescription>{}</NewPortMappingDescription><NewLeaseDuration>{}</NewLeaseDuration>",
                            one.remote,
                            one.outside,
                            one.protocol,
                            one.to.1,
                            one.to.0,
                            u8::from(one.enabled),
                            one.name,
                            one.lease
                        ),
                    )),
                }
            } else if asked.contains("#AddPortMapping") {
                if told.taken_on_add {
                    told.entries.push(wanted);
                    Err(718)
                } else if told.permanent_only && wanted.lease != "0" {
                    Err(725)
                } else {
                    // One that overwrites without a word, as some do.
                    told.changes.push("add");
                    (told.keeps)(&mut wanted);
                    match place {
                        Some(place) => told.entries[place] = wanted,
                        None => told.entries.push(wanted),
                    }
                    Ok(("AddPortMapping", String::new()))
                }
            } else if told.clings.is_some_and(|(kind, _)| kind == wanted.protocol) {
                Err(501)
            } else {
                told.changes.push("delete");
                told.entries.remove(place.unwrap());
                Ok(("DeletePortMapping", String::new()))
            };
            let body = match done {
                Ok((name, body)) => format!("<u:{name}Response>{body}</u:{name}Response>"),
                Err(code) => format!(
                    "<s:Fault><detail><UPnPError><errorCode>{code}</errorCode>\
                     <errorDescription>no</errorDescription></UPnPError></detail></s:Fault>"
                ),
            };
            format!("<s:Envelope xmlns:s=\"s\" xmlns:u=\"u\"><s:Body>{body}</s:Body></s:Envelope>")
        }

        /// It has another address outside from now on.
        pub(in crate::relay) fn moves_to(&self, ip: &'static str) {
            self.told.lock().unwrap().ip = ip;
        }

        /// It restarts with another address outside, and gives this device
        /// another one inside.
        pub(in crate::relay) fn restarts(&self, ip: &'static str) {
            let mut told = self.told.lock().unwrap();
            told.entries.clear();
            (told.ip, told.restarted) = (ip, true);
        }

        /// It calls every rule by a short name of its own.
        pub(in crate::relay) fn renames(&self) {
            self.told.lock().unwrap().keeps = |entry| entry.name.truncate(5);
        }

        pub(in crate::relay) fn clings(&self, kept: Option<(&'static str, bool)>) {
            self.told.lock().unwrap().clings = kept;
        }

        pub(in crate::relay) fn slow(&self, each: Duration) {
            self.told.lock().unwrap().slow = each;
        }

        pub(in crate::relay) fn hangs(&self, when: fn(&str) -> bool) {
            self.told.lock().unwrap().hangs = when;
        }

        pub(in crate::relay) fn left_open(&self) -> bool {
            self.told.lock().unwrap().left_open
        }

        pub(in crate::relay) fn route(&self) -> Route {
            Route {
                router: self.ssdp,
                here: HERE.into(),
                trusted: vec![HERE.into()],
                entries: Arc::default(),
                left: Vec::new(),
            }
        }

        pub(in crate::relay) fn entries(&self) -> Vec<Entry> {
            self.told.lock().unwrap().entries.clone()
        }

        /// The port here that the entry for `protocol` leads to.
        pub(in crate::relay) fn inside(&self, protocol: &str) -> Option<u16> {
            let entries = self.entries();
            let entry = entries.iter().find(|e| e.protocol == protocol)?;
            Some(entry.to.1.parse().unwrap())
        }

        pub(in crate::relay) fn changes(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.told.lock().unwrap().changes)
        }
    }

    const OTHER: (&str, u16) = ("192.168.1.9", 443);
    const US: (&str, u16) = ("127.0.0.1", 7443);

    #[tokio::test]
    async fn fallback_probes_before_asking_for_a_mapping() {
        // Gateway lookup itself can bind a wildcard socket.
        if std::env::var_os("PEERDROP_TEST_LOOPBACK").is_some() {
            return;
        }
        // Disable all three protocols so the probe sends no packets.
        let client = portmapper::Client::new(portmapper::Config {
            enable_upnp: false,
            enable_pcp: false,
            enable_nat_pmp: false,
            ..Default::default()
        });
        let found = tokio::time::timeout(ANSWER, any_port(&client, 7443, true)).await;
        assert_eq!(found.unwrap(), None);
        assert_eq!(client.metrics().probes_started.get(), 1);
        assert_eq!(client.metrics().mapping_attempts.get(), 0);
    }

    #[tokio::test]
    async fn both_renewals_share_one_wait() {
        let fake = Fake::new(vec![]).await;
        let route = fake.route();
        let (tcp, _) = route.open(TCP, 443, 7443).await.unwrap();
        let (udp, _) = route.open(UDP, 7842, 7842).await.unwrap();
        fake.told.lock().unwrap().wait_for_both = Some(Arc::new(tokio::sync::Barrier::new(2)));
        let (mut mapped, mut discovers) = ("lost", "not_mapped");
        renew_ports(
            &mut Some(Mapping::Chosen(tcp.into())),
            &mut Some(Mapping::Chosen(udp.into())),
            &mut mapped,
            &mut discovers,
        )
        .await;
        assert_eq!((mapped, discovers), ("router", "listening"));
    }

    #[tokio::test]
    async fn both_opens_can_roll_back_at_once() {
        let fake = Fake::new(vec![]).await;
        let route = fake.route();
        let (mut tcp, _) = route.open(TCP, 443, 7443).await.unwrap();
        let (mut udp, _) = route.open(UDP, 7842, 7842).await.unwrap();
        // Route::open calls close directly on a failed read, outside the relay's close.
        tokio::join!(tcp.close(), udp.close());
        assert!(fake.entries().is_empty());
    }

    #[tokio::test]
    async fn a_removal_that_hangs_takes_no_time_from_the_other_one() {
        let fake = Fake::new(vec![]).await;
        let route = fake.route();
        let (mut tcp, _) = route.open(TCP, 443, 7443).await.unwrap();
        let (mut udp, _) = route.open(UDP, 7842, 7842).await.unwrap();
        fake.told.lock().unwrap().clings = Some(("TCP", false));
        // The first one gets the first turn.
        tokio::join!(tcp.close(), udp.close());
        assert!(fake.inside("TCP").is_some() && fake.inside("UDP").is_none());
    }

    #[tokio::test]
    async fn a_slow_router_opens_both_ports() {
        let fake = Fake::new(vec![entry(80, OTHER, 0)]).await;
        // It tells 4 entries for the first port and 6 for the second: less
        // than 5 seconds for each, and more for both.
        fake.told.lock().unwrap().slow = Duration::from_millis(650);
        let route = fake.route();
        let (tcp, udp) = tokio::join!(route.open(TCP, 443, 7443), route.open(UDP, 7842, 7842));
        assert_eq!((tcp.err(), udp.err()), (None, None));
        assert_eq!(fake.entries().len(), 3);
    }

    #[tokio::test]
    async fn rejected_rules_are_removed_before_the_next_is_added() {
        let fake = Fake::new(vec![]).await;
        let route = fake.route();
        let (mut tcp, _) = route.open(TCP, 443, 7443).await.unwrap();
        let (mut udp, _) = route.open(UDP, 7842, 7842).await.unwrap();
        // After a reset the router forgets both rules and replaces their names.
        {
            let mut told = fake.told.lock().unwrap();
            told.entries.clear();
            told.changes.clear();
            told.keeps = |entry| entry.name = "UPnP".into();
        }
        let (a, b) = tokio::join!(tcp.renew(), udp.renew());
        assert_eq!((a, b), (Err(Why::Taken), Err(Why::Taken)));
        assert_eq!(fake.changes(), ["add", "delete", "add", "delete"]);
        assert!(fake.entries().is_empty());

        let (a, b) = tokio::join!(route.open(TCP, 443, 7443), route.open(UDP, 7842, 7842));
        assert_eq!((a.err(), b.err()), (Some(Why::Taken), Some(Why::Taken)));
        assert_eq!(fake.changes(), ["add", "delete", "add", "delete"]);
        assert!(fake.entries().is_empty());
    }

    #[tokio::test]
    async fn an_entry_that_stays_does_not_keep_the_other_one() {
        for says in [true, false] {
            let fake = Fake::new(vec![]).await;
            let route = fake.route();
            let (tcp, _) = route.open(TCP, 443, 7443).await.unwrap();
            let (udp, _) = route.open(UDP, 7842, 7842).await.unwrap();
            fake.told.lock().unwrap().clings = Some(("TCP", says));
            let start = std::time::Instant::now();
            close([Mapping::Chosen(tcp.into()), Mapping::Chosen(udp.into())]).await;
            assert!(start.elapsed() < CLOSING + Duration::from_secs(1));
            assert!(fake.inside("TCP").is_some() && fake.inside("UDP").is_none());
        }
    }

    #[tokio::test]
    async fn restricted_entries_are_never_opened_to_everyone() {
        let mut manual = entry(443, US, LEASE);
        manual.name = "manual".into();
        let fake = Fake::new(vec![manual]).await;
        assert_eq!(
            fake.route().open(TCP, 443, 7443).await.err(),
            Some(Why::Taken)
        );
        assert!(fake.changes().is_empty());
        for lease in [0, LEASE] {
            let mut disabled = entry(443, US, lease);
            disabled.enabled = false;
            let mut restricted = entry(443, US, lease);
            restricted.remote = "192.0.2.1".into();
            for existing in [disabled, restricted] {
                let fake = Fake::new(vec![existing.clone()]).await;
                let asked = fake.route().open(TCP, 443, 7443).await;
                assert_eq!(asked.err(), Some(Why::Taken));
                assert_eq!(fake.entries(), [existing]);
                assert!(fake.changes().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn a_replacement_to_the_same_destination_is_not_ours() {
        let fake = Fake::new(vec![]).await;
        fake.told.lock().unwrap().taken_on_add = true;
        let asked = fake.route().open(TCP, 443, 7443).await;
        assert_eq!(asked.err(), Some(Why::Taken));
        assert!(fake.changes().is_empty());
        assert_eq!(fake.entries(), [entry(443, US, LEASE)]);

        // The add succeeds, but a replacement is already there at the first read.
        let fake = Fake::new(vec![]).await;
        fake.told.lock().unwrap().keeps = |entry| {
            entry.name = "manual".into();
            entry.lease = "0".into();
        };
        let asked = fake.route().open(TCP, 443, 7443).await;
        assert_eq!(asked.err(), Some(Why::Taken));
        assert_eq!(fake.changes(), ["add"]);

        // A replacement can also have a temporary lease of its own.
        let fake = Fake::new(vec![]).await;
        fake.told.lock().unwrap().keeps = |entry| {
            entry.name = "backup".into();
            entry.lease = "600".into();
        };
        let asked = fake.route().open(TCP, 443, 7443).await;
        assert_eq!(asked.err(), Some(Why::Taken));
        assert_eq!(fake.changes(), ["add"]);

        let fake = Fake::new(vec![]).await;
        let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
        fake.told.lock().unwrap().entries[0].name = "manual".into();
        assert_eq!(opened.renew().await, Err(Why::Taken));
        opened.close().await;
        assert_eq!(fake.changes(), ["add"]);
    }

    #[tokio::test]
    async fn a_router_may_change_the_name_of_our_entry() {
        let routers: [fn(&mut Entry); 3] = [
            |entry| entry.name.clear(),
            |entry| entry.name.truncate(5),
            |entry| entry.name = format!("UPnP ({NAME})"),
        ];
        for (keeps, permanent_only) in routers.into_iter().flat_map(|r| [(r, false), (r, true)]) {
            let fake = Fake::new(vec![]).await;
            {
                let mut told = fake.told.lock().unwrap();
                told.keeps = keeps;
                told.permanent_only = permanent_only;
            }
            let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
            assert_eq!(opened.renew().await, Ok(()));
            // An entry of another program is still told apart.
            let ours = fake.entries();
            fake.told.lock().unwrap().entries[0].name = "manual".into();
            assert_eq!(opened.renew().await, Err(Why::Taken));
            fake.told.lock().unwrap().entries = ours;
            opened.close().await;
            assert_eq!(fake.entries(), []);
        }
        // A name without ours in it is refused at once, and our entry goes.
        for permanent_only in [false, true] {
            let fake = Fake::new(vec![]).await;
            {
                let mut told = fake.told.lock().unwrap();
                told.keeps = |entry| {
                    entry.name = "UPnP".into();
                    if entry.lease != "0" {
                        entry.lease = (LEASE - 1).to_string();
                    }
                };
                told.permanent_only = permanent_only;
            }
            let asked = fake.route().open(TCP, 443, 7443).await;
            assert_eq!(asked.err(), Some(Why::Taken));
            assert_eq!(fake.changes(), ["add", "delete"]);
        }
        // Without an addition of this run, only the whole name will do.
        for name in ["", "peerd"] {
            let mut found = entry(443, US, LEASE);
            found.name = name.into();
            let fake = Fake::new(vec![found]).await;
            let asked = fake.route().open(TCP, 443, 7443).await;
            assert_eq!(asked.err(), Some(Why::Taken));
            assert!(fake.changes().is_empty());
        }
    }

    #[tokio::test]
    async fn an_entry_is_read_back_after_it_is_made() {
        for permanent_only in [false, true] {
            let fake = Fake::new(vec![]).await;
            {
                let mut told = fake.told.lock().unwrap();
                told.keeps = |entry| entry.name.clear();
                told.permanent_only = permanent_only;
                told.loses_read = true;
            }
            let asked = fake.route().open(TCP, 443, 7443).await;
            assert_eq!(asked.err(), Some(Why::Closed));
            assert_eq!(fake.changes(), ["add", "delete"], "no orphan stays");
        }
        // A replacement can arrive before we get to read the new entry.
        for replacement in ["manual", "backup peerdrop relay"] {
            let fake = Fake::new(vec![]).await;
            let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
            assert_eq!(fake.changes(), ["add"]);
            {
                let mut told = fake.told.lock().unwrap();
                told.entries.clear();
                told.loses_read = true;
            }
            assert_eq!(opened.renew().await, Err(Why::Closed));
            fake.told.lock().unwrap().entries[0].name = replacement.into();
            opened.close().await;
            assert_eq!(fake.changes(), ["add"]);
        }

        let fake = Fake::new(vec![]).await;
        fake.told.lock().unwrap().keeps = |entry| entry.to.0 = OTHER.0.into();
        let asked = fake.route().open(TCP, 443, 7443).await;
        assert_eq!(asked.err(), Some(Why::Taken));
        assert_eq!(fake.changes(), ["add"]);
    }

    #[tokio::test]
    async fn a_stale_local_address_is_not_renewed_or_removed() {
        let fake = Fake::new(vec![]).await;
        let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
        opened.here.set_ip(std::net::Ipv6Addr::LOCALHOST.into());
        fake.told.lock().unwrap().entries[0].to.0 = "::1".into();
        assert_eq!(opened.renew().await, Err(Why::Closed));
        opened.close().await;
        assert_eq!(fake.changes(), ["add"]);
    }

    #[tokio::test]
    async fn the_router_sends_the_chosen_port_until_the_relay_stops() {
        let fake = Fake::new(vec![entry(80, OTHER, 0)]).await;
        let (mut opened, ip) = fake.route().open(TCP, 443, 7443).await.unwrap();
        assert_eq!(ip, Ipv4Addr::new(9, 9, 9, 9));
        let ours = entry(443, US, LEASE);
        assert_eq!(fake.entries(), [entry(80, OTHER, 0), ours.clone()]);
        // The lease goes on, also after the router forgot everything.
        fake.told.lock().unwrap().entries.clear();
        opened.renew().await.unwrap();
        opened.renew().await.unwrap();
        assert_eq!(fake.entries(), [ours]);
        let (mut udp, _) = fake.route().open(UDP, 443, 7443).await.unwrap();
        opened.close().await;
        assert_eq!(fake.entries()[0].protocol, "UDP", "a port of its own");
        udp.close().await;
        assert_eq!(fake.entries(), []);
    }

    #[tokio::test]
    async fn a_port_of_somebody_else_stays_as_it_is() {
        // Another device, and another program here.
        for to in [OTHER, ("127.0.0.1", 8443)] {
            let theirs = [entry(443, to, 0)];
            let fake = Fake::new(theirs.to_vec()).await;
            let asked = fake.route().open(TCP, 443, 7443).await;
            assert_eq!(asked.err(), Some(Why::Taken));
            assert_eq!((fake.entries(), fake.changes()), (theirs.to_vec(), vec![]));
        }
        // It got the port while the relay ran.
        let fake = Fake::new(vec![]).await;
        let (opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
        let mut mapping = Some(Mapping::Chosen(opened.into()));
        assert_eq!(keep(&mut mapping, "router", "lost").await, "router");
        fake.told.lock().unwrap().tells_entries = false;
        assert_eq!(keep(&mut mapping, "router", "lost").await, "lost");
        assert!(mapping.is_some(), "it is asked again");
        fake.told.lock().unwrap().tells_entries = true;
        fake.changes();
        let theirs = vec![entry(443, OTHER, 0)];
        fake.told.lock().unwrap().entries.clone_from(&theirs);
        let now = keep(&mut mapping, "router", "lost").await;
        assert_eq!(now, "router_port_taken");
        assert!(mapping.is_none(), "it is given up");
        assert_eq!((fake.entries(), fake.changes()), (theirs.clone(), vec![]));
        // Or just before it stops.
        fake.told.lock().unwrap().entries.clear();
        let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
        fake.changes();
        fake.told.lock().unwrap().entries.clone_from(&theirs);
        opened.close().await;
        assert_eq!((fake.entries(), fake.changes()), (theirs, vec![]));
    }

    /// The entry of a run that crashed is renewed. If this device has another
    /// address since, the old entry leads elsewhere, and a person removes it.
    #[tokio::test]
    async fn a_run_after_a_crash_goes_on_with_its_own_entry_only() {
        let fake = Fake::new(vec![]).await;
        drop(fake.route().open(TCP, 443, 7443).await.unwrap());
        let left = entry(443, US, LEASE);
        assert_eq!(fake.entries(), std::slice::from_ref(&left));
        fake.told.lock().unwrap().entries[0].lease = "9".into();
        fake.route().open(TCP, 443, 7443).await.unwrap();
        assert_eq!(fake.entries(), [left]);

        let moved = vec![entry(443, ("127.0.0.3", 7443), LEASE)];
        fake.told.lock().unwrap().entries.clone_from(&moved);
        let asked = map_port(Some(&fake.route()), Some(443), 7443, TCP).await;
        assert_eq!(fake.entries(), moved);
        let Err(reply) = outside_port(asked, 7443, Some(443)) else {
            panic!("it took the port");
        };
        assert_eq!(reply.reason(), Some("router_port_taken"));
        let message = reply.get("message").unwrap().to_string();
        assert!(message.contains("TCP port 443"), "{message}");
    }

    #[tokio::test]
    async fn an_entry_that_was_there_before_stays_after_it() {
        for lease in [0, 100] {
            let mut existing = entry(443, US, lease);
            if lease == 0 {
                existing.name = "manual".into();
            }
            let fake = Fake::new(vec![existing.clone()]).await;
            let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
            opened.close().await;
            if lease != 0 {
                existing.lease = LEASE.to_string();
            }
            assert_eq!(fake.entries(), [existing]);
        }
    }

    #[tokio::test]
    async fn an_entry_without_an_end_is_the_last_choice_and_removed() {
        let fake = Fake::new(vec![]).await;
        fake.told.lock().unwrap().permanent_only = true;
        let (mut opened, _) = fake.route().open(TCP, 443, 7443).await.unwrap();
        assert_eq!(fake.entries(), [entry(443, US, 0)]);
        opened.renew().await.unwrap();
        assert_eq!(fake.changes(), ["add"]);
        opened.close().await;
        assert_eq!(fake.entries(), []);
    }

    #[tokio::test]
    async fn a_router_that_cannot_be_trusted_is_asked_for_nothing() {
        let refused = async |change: fn(&mut Told), why| {
            let fake = Fake::new(vec![]).await;
            change(&mut fake.told.lock().unwrap());
            let asked = fake.route().open(TCP, 443, 7443).await;
            assert_eq!(asked.err(), Some(why));
            assert_eq!(fake.changes(), [""; 0]);
        };
        // One that never answers costs a bounded time.
        let never = async {
            let mut route = Fake::new(vec![]).await.route();
            let silent = UdpSocket::bind((HERE, 0)).unwrap();
            route.router = silent.local_addr().unwrap();
            let start = std::time::Instant::now();
            assert_eq!(route.open(TCP, 443, 7443).await.err(), Some(Why::Closed));
            assert!(start.elapsed() < ANSWER + Duration::from_secs(1));
        };
        tokio::join!(
            never,
            refused(|told| told.tells_entries = false, Why::Closed),
            refused(|told| told.ip = "100.64.1.2", Why::Shared),
        );
    }

    /// Everything else about it is right, and the address is one that igd-next
    /// trusts here. Only macOS has no second loopback address.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn another_device_that_answers_for_the_router_is_not_asked() {
        let other = Ipv4Addr::new(127, 0, 0, 2);
        let fake = Fake::answering_from(other, vec![]).await.unwrap();
        let mut route = fake.route();
        route.trusted.push(other.into());
        assert_eq!(route.open(TCP, 443, 7443).await.err(), Some(Why::Closed));
        assert_eq!(fake.changes(), [""; 0]);

        // The router answers itself, and its control URL leads to the other.
        let fake = Fake::new(vec![]).await;
        let web = std::net::TcpListener::bind((other, 0)).unwrap();
        web.set_nonblocking(true).unwrap();
        fake.told.lock().unwrap().control = web.local_addr().unwrap().to_string();
        let asked = fake.route().open(TCP, 443, 7443).await;
        assert_eq!(asked.err(), Some(Why::Closed));
        let came = web.accept().map_err(|error| error.kind());
        assert_eq!(came.err(), Some(std::io::ErrorKind::WouldBlock));
    }
}
