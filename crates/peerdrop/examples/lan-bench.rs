//! Direct Rust-to-Python benchmark. See docs/benchmarks/transfer-performance.md.
//! Exchange only the two public setup lines over an authenticated channel.
//! Each job uses fresh synthetic files in a temporary directory.
use std::io::{self, BufRead, Read, Write};
use std::net::IpAddr;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use peerdrop::link::{Link, Mode};
use peerdrop::v2::{self, RoutePolicy, capability};
use peerdrop::{ActivePath, Node, NodeOptions, SendEnd, SendOptions};
use serde::Deserialize;
use serde_json::json;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: String,
    port: u16,
}

fn sent(node: &Node) -> u64 {
    let socket = &node.endpoint().metrics().socket;
    socket.send_ipv4.get() + socket.send_ipv6.get()
}

fn samples(size: usize) -> [Vec<u8>; 3] {
    let mut random = vec![0; size];
    blake3::Hasher::new().finalize_xof().fill(&mut random);
    let event = b"{\"task\":\"export\",\"status\":\"completed\",\"items\":42}\n";
    let mut events = event.repeat(size.div_ceil(event.len()));
    events.truncate(size);
    let mut records = Vec::with_capacity(size);
    for i in 0.. {
        writeln!(
            records,
            "{{\"task\":\"export\",\"status\":\"completed\",\"items\":{},\"part\":{i}}}",
            i % 113
        )
        .expect("writing into a Vec");
        if records.len() >= size {
            records.truncate(size);
            break;
        }
    }
    [events, records, random]
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let ip: IpAddr = args
        .next()
        .ok_or("usage: lan-bench IP [ROUNDS [MiB [MiB/s [random-first]]]]")?
        .parse()?;
    let rounds = args.next().as_deref().unwrap_or("6").parse::<usize>()?;
    let mib = args.next().as_deref().unwrap_or("16").parse::<usize>()?;
    let rate = args.next().as_deref().unwrap_or("0").parse::<u32>()?;
    let random_first = match args.next().as_deref() {
        None => false,
        Some("random-first") => true,
        Some(_) => return Err("the only optional order is random-first".into()),
    };
    if !(1..=6).contains(&rounds) || !(1..=32).contains(&mib) || args.next().is_some() {
        return Err("use 1–6 rounds and 1–32 MiB per file".into());
    }
    let max_rate = NonZeroU64::new(u64::from(rate) << 20);
    let work = tempfile::tempdir()?;
    let [events, records, random] = samples(mib << 20);
    let mut nodes = Vec::new();
    for compress in [false, true] {
        nodes.push(
            Node::start(NodeOptions {
                compress,
                route_policy: RoutePolicy::LocalOnly,
                ..NodeOptions::default()
            })
            .await?,
        );
    }
    println!(
        "{}",
        json!({"ids": [nodes[0].id(), nodes[1].id()], "rounds": rounds, "mib": mib})
    );
    io::stdout().flush()?;
    let mut reply = String::new();
    io::stdin().lock().take(2048).read_line(&mut reply)?;
    let target: Target = serde_json::from_str(&reply)?;
    let mut link = Link::new(target.id, Mode::Push);
    link.addrs = vec![(ip, target.port).into()];

    for round in 0..rounds {
        // Alternate mode order and exercise all six permutations of bulk
        // traffic. Previous sends on the connection can affect the next one.
        let mut large = [
            ("events", &events[..]),
            ("records", &records),
            ("random", &random),
        ];
        if random_first {
            // Give the random file the same preceding traffic in both modes.
            large.rotate_right(1);
            if round % 2 != 0 {
                large.swap(1, 2);
            }
        } else {
            large.rotate_left(round % 3);
            if round >= 3 {
                large.reverse();
            }
        }
        for turn in 0..2 {
            let mode = (round + turn) % 2;
            let node = &nodes[mode];
            let before = sent(node);
            let start = Instant::now();
            let session = node
                .connect_v2(&link, Duration::from_secs(15), None)
                .await?;
            let connect_us = start.elapsed().as_micros();
            let setup_udp = sent(node) - before;
            let compression = session.negotiated().has(capability::X_COMPRESS_ZSTD);
            if compression != (mode == 1) {
                return Err("unexpected compression negotiation".into());
            }
            let session = session.keep_outbound()?;
            println!(
                "{}",
                json!({ "round": round, "compression": compression, "connect_us": connect_us, "setup_udp": setup_udp, "rate_mib_s": rate })
            );
            let small = ["small0", "small1", "small2", "small3", "small4"];
            for (kind, data) in small.map(|k| (k, &random[..1024])).into_iter().chain(large) {
                let path = work.path().join(format!("{round}-{mode}-{kind}.dat"));
                std::fs::write(&path, data)?;
                let items = v2::from_paths(std::slice::from_ref(&path))?.items;
                let options = SendOptions {
                    max_rate,
                    ..SendOptions::default()
                };
                let before = sent(node);
                let start = Instant::now();
                let report = tokio::time::timeout(
                    Duration::from_secs(90),
                    session.send(items, None, options),
                )
                .await??;
                let micros = start.elapsed().as_micros();
                let bytes = sent(node) - before;
                if report.declined.is_some() {
                    return Err("receiver declined the test offer".into());
                }
                if report.items.len() != 1 || report.items[0].end != SendEnd::Saved {
                    return Err("missing saved receipt".into());
                }
                let Some(ActivePath::Direct(at)) = report.path else {
                    return Err("expected a direct route".into());
                };
                // QUIC may select another local interface on the same peer.
                // Record this without logging either address.
                let same_address = at.ip().to_canonical() == ip.to_canonical();
                println!(
                    "{}",
                    json!({ "round": round, "kind": kind, "compression": compression,
                    "bytes": data.len(), "udp_bytes": bytes, "micros": micros, "direct": true,
                    "same_address": same_address, "saved": true })
                );
                std::fs::remove_file(path)?;
            }
            session.end().await;
        }
    }
    for node in nodes {
        node.close().await;
    }
    Ok(())
}
