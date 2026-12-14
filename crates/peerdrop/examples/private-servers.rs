//! A relay, a pkarr server and a DNS server on one address, for trying out
//! `private_only`. Not for real use: run iroh's own servers for that.
//!
//! `cargo run --example private-servers -- 192.168.50.1 4443 ca.pem`

#![allow(clippy::unwrap_used, clippy::print_stdout)]

#[path = "../tests/common/private.rs"]
mod servers;

use servers::{Answer, PrivateServers};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [ip, port, certificate] = &args[..] else {
        panic!("needs an address, the first of four ports, and a file for the certificate");
    };
    let std::net::IpAddr::V4(ip) = ip.parse().unwrap() else {
        panic!("needs an IPv4 address");
    };
    let servers = PrivateServers::start(ip.into(), Some(port.parse().unwrap())).await;
    let here = Answer::Address(ip.octets());
    let names = servers.names.clone();
    names.lock().unwrap().insert("relay.example".into(), here);
    std::fs::write(certificate, &servers.certificate).unwrap();
    println!("--relay {}", servers.relay);
    println!("--relay https://relay.example:{port}/, with the DNS server");
    println!("--lookup {}", servers.pkarr);
    println!("--lookup dns://{}", servers.dns);
    std::future::pending::<()>().await;
}
