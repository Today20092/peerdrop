//! QUIC flow control in isolation. See docs/benchmarks/windows.md.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, QuicTransportConfig, RelayMode, presets};
use iroh::{Endpoint, EndpointAddr};
use n0_future::{FuturesUnordered, StreamExt};
use noq_proto::congestion::Bbr3Config;

const ALPN: &[u8] = b"peerdrop-window-bench";
const MIB: u32 = 1 << 20;

#[derive(Clone, Copy)]
struct Case {
    send: u32,
    receive: u32,
    stream: u32,
    parallel: usize,
}

const ONE: Case = Case {
    send: 2,
    receive: 8,
    stream: 2,
    parallel: 1,
};
const FOUR: Case = Case { parallel: 4, ..ONE };
const CASES: [Case; 7] = [
    ONE,
    Case { send: 1, ..ONE },
    Case { stream: 1, ..ONE },
    FOUR,
    Case { send: 8, ..FOUR },
    Case { receive: 1, ..FOUR },
    Case { stream: 1, ..FOUR },
];

async fn endpoint(case: Case) -> Endpoint {
    // Never enlarge the per-stream reassembly budget (noq#891).
    assert!(case.stream <= 2);
    let config = QuicTransportConfig::builder()
        .send_window(u64::from(case.send * MIB))
        .receive_window((case.receive * MIB).into())
        .stream_receive_window((case.stream * MIB).into())
        .congestion_controller_factory(Arc::new(Bbr3Config::default()))
        .build();
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .transport_config(config)
        .bind()
        .await
        .unwrap()
}

async fn transfer(tx: &Connection, rx: &Connection, streams: usize, bytes: usize) {
    let send = async {
        let mut jobs = FuturesUnordered::new();
        for index in 0..streams {
            jobs.push(async move {
                let mut out = tx.open_uni().await.unwrap();
                let block = vec![index as u8; 65536];
                for _ in 0..bytes / streams / block.len() {
                    out.write_all(&block).await.unwrap();
                }
                out.finish().unwrap();
            });
        }
        while jobs.next().await.is_some() {}
    };
    let receive = async {
        let mut jobs = FuturesUnordered::new();
        for _ in 0..streams {
            jobs.push(async {
                let mut input = rx.accept_uni().await.unwrap();
                let mut block = vec![0; 65536];
                let mut count = 0;
                let mut value = None;
                while let Some(n) = input.read(&mut block).await.unwrap() {
                    let expected = *value.get_or_insert(block[0]);
                    assert!(block[..n].iter().all(|&byte| byte == expected));
                    count += n;
                }
                assert_eq!(count, bytes / streams);
                value.unwrap()
            });
        }
        let mut seen = vec![false; streams];
        while let Some(index) = jobs.next().await {
            assert!(!std::mem::replace(&mut seen[index as usize], true));
        }
        assert!(seen.into_iter().all(|received| received));
    };
    tokio::join!(send, receive);
}

async fn sample(case: Case, bytes: usize) -> Duration {
    let (a, b) = tokio::join!(endpoint(case), endpoint(case));
    let port = b
        .bound_sockets()
        .iter()
        .find(|s| s.is_ipv4())
        .unwrap()
        .port();
    let to = EndpointAddr::new(b.id()).with_ip_addr(([127, 0, 0, 1], port).into());
    let (tx, rx) = tokio::join!(a.connect(to, ALPN), async {
        b.accept().await.unwrap().await.unwrap()
    });
    let tx = tx.unwrap();
    transfer(&tx, &rx, case.parallel, MIB as usize).await;
    let start = Instant::now();
    transfer(&tx, &rx, case.parallel, bytes).await;
    let elapsed = start.elapsed();
    tokio::join!(a.close(), b.close());
    elapsed
}

#[tokio::main]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let full = args.iter().any(|arg| arg == "--bench");
    // Nextest lists harness-free benchmarks before scripts/check.py runs them.
    let named = args.iter().find(|arg| !arg.starts_with('-'));
    if args.iter().any(|arg| arg == "--list")
        || (!full && named.is_some_and(|name| !"windows".contains(name.as_str())))
    {
        return;
    }
    let bytes = if full { 16 } else { 1 } * MIB as usize;
    println!("round,send_mib,receive_mib,stream_mib,streams,bytes,elapsed_us");
    for round in 0..if full { 4 } else { 1 } {
        for i in 0..CASES.len() {
            let c = CASES[if round % 2 == 0 {
                i
            } else {
                CASES.len() - 1 - i
            }];
            let elapsed = tokio::time::timeout(Duration::from_secs(90), sample(c, bytes))
                .await
                .expect("window trial timed out");
            println!(
                "{round},{},{},{},{},{bytes},{}",
                c.send,
                c.receive,
                c.stream,
                c.parallel,
                elapsed.as_micros()
            );
        }
    }
}
