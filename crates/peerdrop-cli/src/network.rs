//! Where a transfer may go, as the person sets it, and the peer that keeps to it.

use std::io;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use peerdrop::v2::RoutePolicy;
use peerdrop::v2::capability::X_EXEC_MODE;
use peerdrop::{Folder, Lookup, Node, NodeOptions, Private};
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use crate::reply::{Exit, Reply, Result, unreadable};

/// Payload options belong to transfers, not to discovery, pairing or diagnosis.
#[derive(Debug, clap::Args)]
pub struct Compression {
    /// Try Zstandard on files that shrink, only when both v2 peers enable it.
    /// This trades CPU for fewer bytes on the network
    #[arg(long)]
    pub experimental_compress: bool,
}

#[derive(Debug, clap::Args)]
pub struct Reuse {
    /// Let a v2 sender learn that you still have a file it sent to this path.
    /// Copy and verify it locally so only missing bytes need to travel
    #[arg(long)]
    pub experimental_reuse: bool,
}

#[derive(Debug, clap::Args)]
pub struct Ranges {
    /// Prepare v2 file digests before the first offer so a receiver with a
    /// previous copy can request changed ranges. May delay the first byte
    #[arg(long)]
    pub experimental_ranges: bool,
}

#[derive(Debug, clap::Args)]
pub struct Exec {
    /// Keep the execute bit of files, so that a script can run where it
    /// arrives. An experiment (x-exec-mode): both sides need this option, and
    /// neither can be on Windows. Without it on the other side, the files
    /// arrive without the bit
    #[arg(long)]
    pub experimental_exec: bool,
}

impl Exec {
    /// Whether it was asked for. An error where the system has no execute bits.
    pub fn on(&self) -> Result<bool> {
        if self.experimental_exec && !Folder::metadata().contains(&X_EXEC_MODE) {
            let message = "this system has no execute bits, so leave --experimental-exec out";
            return Err(Reply::fail(Exit::Usage, "usage", message));
        }
        Ok(self.experimental_exec)
    }
}

/// Where a transfer may go.
#[derive(Debug, Clone, Default, clap::Args, Serialize, Deserialize)]
pub struct Network {
    /// Saved with a transfer so a retry makes the same offer.
    #[arg(skip)]
    #[serde(default)]
    pub compress: bool,
    /// A delivery which omitted optional greeting labels keeps omitting them.
    #[arg(skip)]
    #[serde(default)]
    pub no_labels: bool,
    /// Use only the link's IP addresses, which can be public or on a VPN.
    /// Skips relays, address lookup and router port mapping. For a LAN
    /// restriction use --route-policy local_only on both peers.
    #[arg(long)]
    pub local: bool,
    /// Which routes to allow. `direct_only`: never over a relay. `local_only`:
    /// only on this local network, not over a VPN. `private_only`: no public
    /// relay or lookup, but those given with --relay and --lookup
    #[arg(
        long = "route-policy",
        value_name = "POLICY",
        default_value = "auto",
        value_parser = route()
    )]
    #[serde(default)]
    pub route: RoutePolicy,
    /// A relay for `--route-policy private_only`, such as https://relay.example. Can
    /// be given more than once
    #[arg(long = "relay", value_name = "URL")]
    #[serde(default)]
    pub relays: Vec<String>,
    /// A lookup service for `--route-policy private_only`: the address of a pkarr
    /// server, dns://IP:PORT/DOMAIN, dns://IP for names only, or dht, which is
    /// public. Can be given more than once
    #[arg(long, value_name = "SERVICE", value_parser = lookup)]
    #[serde(default)]
    pub lookup: Vec<String>,
    /// Certificates in PEM to trust for these servers, beside the well-known
    /// authorities
    #[arg(long, value_name = "FILE", value_parser = file)]
    #[serde(default)]
    pub ca: Option<PathBuf>,
    /// Read one HTTP(S) proxy URL for private relay transfers and web lookups.
    /// UDP address checks can still reach listed relays directly.
    /// Only with `--route-policy private_only`. Retry reads the file again
    #[arg(long, value_name = "FILE", value_parser = file)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_proxy_file: Option<PathBuf>,
    /// Use relays that volunteers run, in place of the public ones, when there
    /// is no direct way. Only with `--route-policy auto`. Such a relay sees
    /// this device's IP address, its id and how much it sends, never what is
    /// in a file. An experiment (x-relay-list): its signing has had no outside
    /// review
    #[arg(long)]
    #[serde(default)]
    pub experimental_volunteer_relays: bool,
    /// The relays and files to ask first for the list of volunteer relays, in
    /// place of those built in
    #[arg(long, value_name = "FILE", value_parser = file, requires = "experimental_volunteer_relays")]
    #[serde(default)]
    pub relay_seed: Option<PathBuf>,
    /// Also listen for TCP on this local network, and try it if the other
    /// device does not answer soon: some networks block UDP. Both devices need
    /// this option, and a link, code or pairing made with it. An experiment (x-lan-tcp): it has
    /// had no outside review
    #[arg(long)]
    #[serde(default)]
    pub experimental_lan_tcp: bool,
}

impl Network {
    /// Older commands must stop before retrying without the owner's proxy.
    pub fn requirements(&self) -> Vec<String> {
        if self.private_proxy_file.is_some() {
            vec!["private_proxy_file".into()]
        } else {
            Vec::new()
        }
    }

    /// With no route arguments, a repeat of --id keeps the saved route.
    /// Never silently ignore a new restriction or use another private server.
    pub fn accepts_saved_route(&self, saved: &Self) -> bool {
        let unspecified = !self.local
            && self.route == RoutePolicy::Auto
            && self.relays.is_empty()
            && self.lookup.is_empty()
            && self.ca.is_none()
            && self.private_proxy_file.is_none()
            && !self.experimental_volunteer_relays
            && !self.experimental_lan_tcp;
        unspecified
            || (self.local == saved.local
                && self.route == saved.route
                && self.relays == saved.relays
                && self.lookup == saved.lookup
                && self.ca == saved.ca
                && self.private_proxy_file == saved.private_proxy_file
                && self.experimental_volunteer_relays == saved.experimental_volunteer_relays
                && self.relay_seed == saved.relay_seed
                && self.experimental_lan_tcp == saved.experimental_lan_tcp)
    }

    /// Whether a link leaves out one of these relays.
    pub fn has_secret_relay(&self) -> bool {
        let read = self.relays.iter().filter_map(|url| url.parse().ok());
        read.into_iter().any(|url| !peerdrop::link::may_share(&url))
    }

    fn private_proxy(&self) -> Result<Option<String>> {
        let Some(path) = &self.private_proxy_file else {
            return Ok(None);
        };
        if self.local || self.route != RoutePolicy::PrivateOnly {
            return Err(Reply::fail(
                Exit::Usage,
                "usage",
                "--private-proxy-file requires --route-policy private_only without --local",
            ));
        }
        let text = std::fs::read_to_string(path).map_err(|e| unreadable(path, &e))?;
        Ok(Some(text))
    }

    fn options(
        &self,
        key: [u8; 32],
        port: Option<u16>,
        proxy: Option<&str>,
    ) -> Result<NodeOptions> {
        let invalid = |e: peerdrop::Error| Reply::fail(Exit::Usage, "usage", e.to_string());
        let lookup = self.lookup.iter().map(|text| text.parse());
        let authorities = match &self.ca {
            Some(path) => std::fs::read(path).map_err(|e| unreadable(path, &e))?,
            None => Vec::new(),
        };
        let volunteers = self.experimental_volunteer_relays;
        if volunteers && (self.local || self.route != RoutePolicy::Auto) {
            let message = "relays of volunteers go with `--route-policy auto` only: any other \
                           policy names its own relays or has none";
            return Err(Reply::fail(Exit::Usage, "usage", message));
        }
        let options = NodeOptions {
            key: Some(key),
            internet: !self.local,
            port,
            route_policy: self.route,
            private: Private {
                relays: self.relays.clone(),
                lookup: lookup
                    .collect::<std::result::Result<_, _>>()
                    .map_err(invalid)?,
                // With volunteers they are for the relays that get chosen.
                authorities: if volunteers { Vec::new() } else { authorities },
            },
            compress: self.compress,
            lan_tcp: self.experimental_lan_tcp,
            ..NodeOptions::default()
        };
        options
            .check_with_private_proxy(proxy)
            .map_err(|e| match &self.private_proxy_file {
                Some(path) => Reply::fail(Exit::Usage, "usage", format!("{}: {e}", path.display())),
                None => invalid(e),
            })?;
        Ok(options)
    }

    /// Whether a peer can start with these and keep to them.
    pub fn check(&self) -> Result<()> {
        let proxy = self.private_proxy()?;
        self.options([0; 32], None, proxy.as_deref().map(str::trim))
            .map(drop)
    }
}

fn lookup(text: &str) -> std::result::Result<String, String> {
    let read = text.parse::<Lookup>().map_err(|e| e.to_string())?;
    Ok(read.to_string())
}

/// Whole, as a retry may run in another folder.
fn file(text: &str) -> io::Result<PathBuf> {
    std::path::absolute(text)
}

fn route() -> impl TypedValueParser<Value = RoutePolicy> {
    let names = ["auto", "direct_only", "local_only", "private_only"];
    PossibleValuesParser::new(names).try_map(|name| {
        RoutePolicy::deserialize(IntoDeserializer::<ValueError>::into_deserializer(&*name))
    })
}

/// Starts a peer. One that uses relays of volunteers first chooses and
/// reaches some; if none answers, it starts as any other peer.
pub async fn start(key: [u8; 32], network: &Network, port: Option<u16>) -> Result<Node> {
    let text = network.private_proxy()?;
    let proxy = text.as_deref().map(str::trim);
    let mut options = network.options(key, port, proxy)?;
    if network.experimental_volunteer_relays
        && let Some(dir) = crate::volunteer::DIR.get()
    {
        let read = |path: &PathBuf| std::fs::read(path).map_err(|e| unreadable(path, &e));
        let authorities = network
            .ca
            .as_ref()
            .map(read)
            .transpose()?
            .unwrap_or_default();
        let seed = match &network.relay_seed {
            Some(file) => read(file)?,
            None => crate::relay::BUILT_IN_SEED.into(),
        };
        let store = crate::volunteer::Store::open(dir, &authorities, &seed)?;
        // On the heap, so that every command that starts a peer stays small.
        let chosen = Box::pin(store.candidates(crate::home::now_ms() / 1000)).await;
        if !chosen.is_empty() {
            options.volunteers.clone_from(&chosen);
            options.private.authorities = authorities;
        }
        crate::volunteer::chose(store, chosen);
    }
    Ok(Node::start_with_private_proxy(options, proxy).await?)
}
