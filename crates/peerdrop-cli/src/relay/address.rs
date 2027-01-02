//! A relay by address that gets its own certificate: the person's yes to
//! publishing the address, and the place that the yes is for.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use peerdrop::relay_server::certificate::{AddressCertificate, Authority, CertificateProblem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::router::Route;
use super::{Files, RENEW_EVERY};
use crate::reply::{APPROVAL, Exit, Reply, Result};

/// Prints one line for one event.
type Say = Arc<dyn Fn(&str, &Reply) + Send + Sync>;

/// What a relay finds around it. Only tests have another one.
pub struct Around {
    /// In place of Let's Encrypt.
    pub authority: Option<Authority>,
    /// In place of the router of this network.
    pub route: Option<Route>,
    /// What tells this router from every other one.
    pub router: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// How often the router is asked again, in seconds.
    pub renew_every: u64,
    /// How it tells an event.
    pub say: Say,
}

impl Default for Around {
    fn default() -> Self {
        Self {
            authority: None,
            route: None,
            router: Arc::new(router),
            renew_every: RENEW_EVERY,
            say: Arc::new(crate::serve::say),
        }
    }
}

/// The yes of the person, kept in a file that only this user can read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Yes {
    /// The address that the person read and agreed to.
    asked: Ipv4Addr,
    /// The address now. It can change at the same place.
    now: Ipv4Addr,
    /// The router of the place. Never shown.
    router: String,
    /// Whether a certificate was given since.
    issued: bool,
}

/// What a person reads before the address is published.
pub fn question(ip: Ipv4Addr, staging: bool) -> Reply {
    let again = publish(ip, staging);
    let message = format!(
        "Let's Encrypt can give this relay a certificate for {ip}. The address then stays in a \
         public log for good, and nobody can remove it. Anyone can see that it had a certificate, \
         and when. If your address changes later at this router, each new one is published for good \
         too. This also opens TCP port 443 to the internet, and UDP port 7842 unless you turn \
         address discovery off, and accepts Let's Encrypt's terms: https://letsencrypt.org/repository/. \
         To agree, run `{again}` with your other options. Only the person whose address it is \
         can agree: an agent or a script must ask them first and not add the option by itself. \
         Without Let's Encrypt, bring a certificate with --cert and --cert-key"
    );
    Reply::fail(Exit::Usage, "usage", message).next_with(again, &[APPROVAL])
}

fn publish(ip: impl std::fmt::Display, staging: bool) -> String {
    let test = if staging { " --acme-staging" } else { "" };
    format!("peerdrop relay run --address {ip} --publish-address{test}")
}

fn new_yes(why: &str, staging: bool) -> Reply {
    let again = publish("IPV4", staging);
    let message = format!(
        "{why}. The yes to publish an address counts for one place, so the relay stopped and \
         published nothing new. To run it here, the person whose address it is has to agree \
         again. Run `{again}` with the address of this place and your other options. An agent \
         or a script must not add --publish-address by itself"
    );
    Reply::fail(Exit::Failed, "new_yes_needed", message).next_with(again, &["IPV4", APPROVAL])
}

/// Without knowing the router, nothing tells this place from another.
fn unknown_router() -> Reply {
    let message = "the router of this place cannot be recognised, so the relay stopped and \
                   published nothing new. If the router was off, start the relay again when it is \
                   back: a yes for it still counts. Otherwise this place cannot use \
                   --publish-address. Bring a certificate with --cert and --cert-key. An agent or \
                   a script must not add --publish-address by itself";
    Reply::fail(Exit::Failed, "new_yes_needed", message)
}

/// The certificate of a relay by address, with the yes it rests on.
pub struct Own {
    yes: Yes,
    file: PathBuf,
    folder: PathBuf,
    authority: Authority,
    staging: bool,
    router: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub certificate: Arc<AddressCertificate>,
    /// How often the address changed in this run.
    changes: u32,
}

impl Own {
    fn place(files: &Files, staging: bool) -> (PathBuf, PathBuf) {
        let folder = files.0.join("address-acme");
        // A yes to the test service is none to the real one.
        let name = if staging {
            "yes-staging.json"
        } else {
            "yes.json"
        };
        (folder.join(name), folder)
    }

    fn read(file: &Path) -> Option<Yes> {
        serde_json::from_slice(&std::fs::read(file).ok()?).ok()
    }

    /// The address that a relay with these settings has now.
    pub fn address(files: &Files, staging: bool, asked: Ipv4Addr) -> Ipv4Addr {
        let yes = Self::read(&Self::place(files, staging).0);
        yes.filter(|yes| yes.asked == asked)
            .map_or(asked, |yes| yes.now)
    }

    /// Finds the yes for `ip`, or takes the one that was given just now. Asks
    /// nobody outside, and refuses before a port is open.
    pub async fn begin(
        files: &Files,
        ip: Ipv4Addr,
        given_now: bool,
        staging: bool,
        around: &Around,
    ) -> Result<Self> {
        let (file, folder) = Self::place(files, staging);
        let Some(here) = ask(&around.router).await else {
            return Err(unknown_router());
        };
        peerdrop::owner_only::create_dir(&folder)?;
        let kept = Self::read(&file).filter(|yes| yes.asked == ip);
        let yes = match kept {
            Some(yes) if yes.router == here => yes,
            _ if given_now => Yes {
                asked: ip,
                now: ip,
                router: here,
                issued: false,
            },
            Some(_) => return Err(new_yes("the router no longer matches", staging)),
            None => return Err(question(ip, staging)),
        };
        let authority = around.authority.clone().unwrap_or(match staging {
            true => Authority::LetsEncryptStaging,
            false => Authority::LetsEncrypt,
        });
        let certificate = AddressCertificate::open(yes.now, authority.clone(), &folder)?;
        let own = Self {
            yes,
            file,
            folder,
            authority,
            staging,
            router: around.router.clone(),
            certificate: Arc::new(certificate),
            changes: 0,
        };
        own.save()?;
        // One that starts again and again opens no port in the meantime.
        let status = own.certificate.status();
        if let (false, None, Some(problem), Some(1..)) = (
            own.yes.issued,
            status.expires_in,
            status.problem,
            status.retry_in,
        ) {
            return Err(own.failed(problem));
        }
        Ok(own)
    }

    fn save(&self) -> Result<()> {
        crate::home::replace(&self.file, &self.yes)
    }

    pub fn now(&self) -> Ipv4Addr {
        self.yes.now
    }

    /// Takes the address that the router has outside. Whether it is a new one.
    pub async fn found(&mut self, outside: Ipv4Addr) -> Result<bool> {
        if outside == self.yes.now {
            return Ok(false);
        }
        if !self.yes.issued {
            let message = format!(
                "the router has the address {outside} outside, and not {}. Nothing was \
                 published. Is that the address of this place? Then the person whose address it \
                 is can agree to publish that one",
                self.yes.now
            );
            let again = publish(outside, self.staging);
            return Err(
                Reply::fail(Exit::Failed, "other_address", message).next_with(again, &[APPROVAL])
            );
        }
        self.still_here().await?;
        let certificate = AddressCertificate::open(outside, self.authority.clone(), &self.folder)?;
        self.certificate = Arc::new(certificate);
        self.yes.now = outside;
        self.changes += 1;
        self.save()?;
        Ok(true)
    }

    /// Refuses if this is another router, or if nobody can tell.
    pub async fn still_here(&self) -> Result<()> {
        match ask(&self.router).await {
            Some(here) if here == self.yes.router => Ok(()),
            Some(_) => Err(new_yes("the router no longer matches", self.staging)),
            None => Err(unknown_router()),
        }
    }

    /// Gets the certificate before the relay says that it is ready. Without
    /// any since the yes, a failure ends the relay. Later it runs on and tries
    /// again.
    pub async fn first(&mut self) -> Result<()> {
        let got = self.certificate.obtain().await;
        if self.yes.issued {
            return Ok(());
        }
        // A crash can leave a good certificate and still the note of a failure.
        if self.certificate.status().expires_in.is_none() {
            return Err(self.failed(got.err().unwrap_or(CertificateProblem::Refused)));
        }
        self.yes.issued = true;
        self.save()
    }

    fn failed(&self, problem: CertificateProblem) -> Reply {
        let why = match problem {
            CertificateProblem::NotProven => {
                "Let's Encrypt could not reach this relay at TCP port 443 of its address. Does \
                 the router send that port to this computer?"
            }
            CertificateProblem::Unreachable => "Let's Encrypt did not answer",
            CertificateProblem::RateLimited => {
                "Let's Encrypt gives no more certificates for this address for now"
            }
            CertificateProblem::Storage => {
                "the files of the certificate could not be read or written"
            }
            _ => "Let's Encrypt refused the certificate",
        };
        let status = self.certificate.status();
        let wait = status.retry_in.unwrap_or(0);
        let message = if status.starts_in.is_some() {
            "the certificate is not valid at this computer's time. Check the clock".into()
        } else {
            format!(
                "{why}. The relay stopped and its ports are closed. Before {wait} seconds have \
                 passed, `relay run` asks for nothing, as Let's Encrypt limits the attempts"
            )
        };
        Reply::fail(Exit::Failed, "certificate_failed", message)
            .with("problem", problem.word())
            .with("retry_in_s", wait)
    }

    /// For the status: numbers and fixed words.
    pub fn shown(&self) -> Value {
        let status = self.certificate.status();
        let state = match (status.expires_in, status.problem) {
            (None, _) => "missing",
            (Some(_), Some(_)) => "renewal_failed",
            (Some(_), None) => "valid",
        };
        json!({
            "state": state,
            "expires_in_s": status.expires_in,
            "problem": status.problem.map(CertificateProblem::word),
            "retry_in_s": status.retry_in,
            "address_changes": self.changes,
        })
    }
}

async fn ask(router: &Arc<dyn Fn() -> Option<String> + Send + Sync>) -> Option<String> {
    let router = router.clone();
    let asked = tokio::task::spawn_blocking(move || router());
    asked.await.ok().flatten()
}

/// The hardware address of the router, as its address in the network is the
/// same in many homes. `None` if that says nothing for sure.
fn router() -> Option<String> {
    let IpAddr::V4(gateway) = netwatch::interfaces::HomeRouter::new()?.gateway else {
        return None;
    };
    // The system learns the hardware address before it sends anything there.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _ = socket.send_to(&[0], (gateway, 9));
    for _ in 0..10 {
        if let Some(found) = neighbours(gateway).and_then(|text| hardware(&text, gateway)) {
            return telling(found);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

#[cfg(target_os = "linux")]
fn neighbours(_: Ipv4Addr) -> Option<String> {
    std::fs::read_to_string("/proc/net/arp").ok()
}

#[cfg(not(target_os = "linux"))]
fn neighbours(gateway: Ipv4Addr) -> Option<String> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot")?;
        let mut command = std::process::Command::new(Path::new(&root).join("System32/arp.exe"));
        command.arg("-a").creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = std::process::Command::new("/usr/sbin/arp");
        command.arg("-n");
        command
    };
    let output = command.arg(gateway.to_string()).output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The hardware address on the line of `ip`, in the form of each system.
fn hardware(text: &str, ip: Ipv4Addr) -> Option<[u8; 6]> {
    let ip = ip.to_string();
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if !words.any(|word| word.trim_matches(['(', ')']) == ip) {
            return None;
        }
        // Linux lists neighbours awaiting a reply with the complete flag clear.
        if let Some(flags) = words
            .clone()
            .nth(1)
            .and_then(|word| word.strip_prefix("0x"))
            && u32::from_str_radix(flags, 16).ok()? & 2 == 0
        {
            return None;
        }
        words.find_map(parse).filter(|mac| *mac != [0; 6])
    })
}

fn parse(word: &str) -> Option<[u8; 6]> {
    let parts: Vec<_> = word.split([':', '-']).collect();
    let parts: [&str; 6] = parts.try_into().ok()?;
    let mut all = [0; 6];
    for (byte, part) in all.iter_mut().zip(parts) {
        if part.len() > 2 {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    Some(all)
}

/// Leaves out the addresses that routers of several places can share: those
/// that somebody chose, and those of a group of routers (VRRP, HSRP, GLBP).
fn telling(found: [u8; 6]) -> Option<String> {
    let shared: [&[u8]; 4] = [
        &[0x00, 0x00, 0x5e],
        &[0x00, 0x00, 0x0c, 0x07, 0xac],
        &[0x00, 0x00, 0x0c, 0x9f],
        &[0x00, 0x07, 0xb4],
    ];
    let chosen = found[0] & 0b11 != 0;
    if chosen || found == [0; 6] || shared.iter().any(|start| found.starts_with(start)) {
        return None;
    }
    Some(found.map(|byte| format!("{byte:02x}")).join(":"))
}

#[cfg(test)]
mod tests;
