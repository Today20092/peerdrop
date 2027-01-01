//! Disposable test build only. Handles are weak between observations.
use iroh::endpoint::{Connection, PathEvent};
use n0_future::StreamExt;
use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

pub fn emit(line: &str) {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let stamp = START.get_or_init(Instant::now).elapsed().as_millis();
    let path = std::env::var("LAB_CLOCK").unwrap();
    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .unwrap();
    let row = format!("{path} {stamp} {line}\n");
    out.write_all(row.as_bytes()).unwrap();
}

pub fn label(id: usize) -> usize {
    static IDS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let mut ids = IDS.lock().unwrap();
    if let Some(pos) = ids.iter().position(|&i| i == id) {
        return pos + 1;
    }
    ids.push(id);
    ids.len()
}

pub fn observe(conn: &Connection) {
    if std::env::var_os("LAB_CLOCK").is_none() {
        return;
    }
    static PEERS: Mutex<Vec<iroh::EndpointId>> = Mutex::new(Vec::new());
    let peer = conn.remote_id();
    let mut peers = PEERS.lock().unwrap();
    if !peers.contains(&peer) {
        peers.push(peer);
    }
    let other = peers.iter().position(|p| *p == peer).unwrap() + 1;
    let id = label(conn.stable_id());
    emit(&format!("conn={id} peer={other} start"));
    let mut events = conn.path_events();
    let weak = conn.weak_handle();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        loop {
            tokio::select! {
                _=tick.tick()=>{},
                ev=events.next()=>match ev{
                    None=>break,
                    Some(PathEvent::Closed {remote_addr,last_stats,..})=>{
                        let way=if remote_addr.is_ip() {"direct"} else {"relay"};
                        emit(&format!("conn={id} final {way} rx={} tx={}",last_stats.udp_rx.datagrams,last_stats.udp_tx.datagrams));
                    }
                    _=>{}
                }
            }
            let Some(c) = weak.upgrade() else { break };
            let mut row = format!("conn={id}");
            for path in c.paths().iter() {
                let kind = if path.is_ip() { "direct" } else { "relay" };
                let sel = if path.is_selected() { "*" } else { "" };
                let stats = path.stats();
                row.push_str(&format!(
                    " {kind}{sel} rx={} tx={}",
                    stats.udp_rx.datagrams, stats.udp_tx.datagrams
                ));
            }
            emit(&row);
        }
        emit(&format!("conn={id} end"));
    });
}
