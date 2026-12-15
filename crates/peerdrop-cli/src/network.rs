//! Where a transfer may go, as the person sets it, and the peer that keeps to it.

use std::io;
use std::path::PathBuf;

use peerdrop::v2::RoutePolicy;
use peerdrop::{Lookup, Node, NodeOptions, Private};
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};

use crate::reply::{Exit, Reply, Result};

/// Where a transfer may go.
#[derive(Debug, Clone, Default, clap::Args, Serialize, Deserialize)]
pub struct Network {
    /// Use no relay and no lookup: only the addresses in the link
    #[arg(long)]
    pub local: bool,
    /// Which routes to allow. `direct_only`: never over a relay. `local_only`:
    /// only on this local network, not over a VPN. `private_only`: no public
    /// relay or lookup, but those given with --relay and --lookup
    #[arg(
        long = "route-policy",
        value_name = "POLICY",
        default_value = "auto",
        value_parser = route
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
}

impl Network {
    fn options(&self, key: [u8; 32], port: Option<u16>) -> Result<NodeOptions> {
        let invalid = |e: peerdrop::Error| Reply::fail(Exit::Usage, "usage", e.to_string());
        let lookup = self.lookup.iter().map(|text| text.parse());
        let authorities = match &self.ca {
            Some(path) => std::fs::read(path)
                .map_err(|e| Reply::fail(Exit::Usage, "io", format!("{}: {e}", path.display())))?,
            None => Vec::new(),
        };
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
                authorities,
            },
            compress: false,
        };
        options.check().map_err(invalid)?;
        Ok(options)
    }

    /// Whether a peer can start with these and keep to them.
    pub fn check(&self) -> Result<()> {
        self.options([0; 32], None).map(drop)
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

fn route(text: &str) -> std::result::Result<RoutePolicy, String> {
    RoutePolicy::deserialize(IntoDeserializer::<ValueError>::into_deserializer(text))
        .map_err(|_| "one of auto, direct_only, local_only, private_only".into())
}

/// Starts a peer.
pub async fn start(key: [u8; 32], network: &Network, port: Option<u16>) -> Result<Node> {
    Ok(Node::start(network.options(key, port)?).await?)
}
