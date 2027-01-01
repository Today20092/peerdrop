//! One transfer per process, inside a fresh Linux network namespace.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use patchbay::{Device, IpSupport, Lab, LinkCondition, LinkDirection, Nat, Router, RouterPreset};
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

fn peer(bin: &Path, home: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(["--home", home])
        .kill_on_drop(true)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

async fn ready(device: &Device, mut cmd: Command, log: &str) -> Result<Child> {
    cmd.stdout(File::create(log)?);
    let mut child = device.spawn_command(cmd)?;
    timeout(Duration::from_secs(20), async {
        loop {
            ensure!(child.try_wait()?.is_none(), "{log} exited before ready");
            if fs::read_to_string(log)?.lines().any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| v["event"] == "ready")
            }) {
                return Ok(child);
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("waiting for ready")?
}

async fn digest(path: &str) -> Result<Vec<u8>> {
    let out = Command::new("sha256sum").arg(path).output().await?;
    ensure!(out.status.success(), "missing {path}");
    Ok(out.stdout[..64].to_vec())
}

// Only interrupt a live, direct transfer. The trace throttles progress to once per two seconds.
async fn transferring(child: &mut Child, trace: &str, threshold: u64) -> Result<u64> {
    loop {
        let text = match fs::read_to_string(trace) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        if child.try_wait()?.is_some() {
            anyhow::bail!("send ended before fault injection\n{text}");
        }
        if let Some(event) = trigger(&text, threshold)? {
            println!("trigger {event}");
            return event["at_ms"].as_u64().context("trigger time");
        }
        sleep(Duration::from_millis(50)).await;
    }
}

fn trigger(text: &str, threshold: u64) -> Result<Option<Value>> {
    let mut progress = None;
    let mut direct = false;
    for event in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match event["event"].as_str() {
            Some("path") => {
                direct = event["way"] == "public";
                progress = None;
            }
            Some("progress")
                if direct && event["done"].as_u64().is_some_and(|n| n >= threshold) =>
            {
                progress = Some(event);
            }
            Some("all_sent" | "packets" | "ended") => {
                anyhow::bail!("send finished before fault injection\n{text}");
            }
            _ => {}
        }
    }
    Ok(progress)
}

#[test]
fn only_trigger_while_still_sending_directly() -> Result<()> {
    use serde_json::json;
    let live = r#"{"event":"path","way":"public"}
{"event":"progress","done":2}"#;
    assert!(trigger(live, 3)?.is_none());
    assert!(trigger(live, 2)?.is_some());
    let relayed = format!("{live}\n{}", json!({"event":"path","way":"relay"}));
    assert!(trigger(&relayed, 2)?.is_none());
    for event in ["all_sent", "packets", "ended"] {
        let finished = format!("{live}\n{}", json!({"event":event}));
        assert!(trigger(&finished, 2).is_err());
    }
    Ok(())
}

fn failed_to_route(events: &[Value]) -> bool {
    events
        .last()
        .is_some_and(|end| matches!(end["reason"].as_str(), Some("no_route" | "timeout")))
        && !events
            .iter()
            .any(|e| matches!(e["event"].as_str(), Some("path" | "offered")))
}

#[test]
fn no_relay_requires_failure_before_connecting() {
    use serde_json::json;
    let end = |reason: &str| json!({"event":"ended","reason":reason});
    assert!(failed_to_route(&[end("timeout")]));
    assert!(failed_to_route(&[end("no_route")]));
    assert!(!failed_to_route(&[end("unconfirmed")]));
    for event in ["path", "offered"] {
        assert!(!failed_to_route(&[json!({"event":event}), end("timeout")]));
    }
}

// Ignore the initial relay connection. A final relay interval stops at the last observation.
fn longest_relay(paths: &[&Value], end: &Value, after: u64) -> Result<u64> {
    let mut longest = 0;
    for (path, next) in paths.iter().zip(paths.iter().copied().skip(1).chain([end])) {
        let start = path["at_ms"].as_u64().context("start time")?;
        if start >= after && path["way"] == "relay" {
            let until = next["at_ms"].as_u64().context("end time")?;
            longest = longest.max(
                until
                    .checked_sub(start)
                    .context("trace time went backwards")?,
            );
        }
    }
    Ok(longest)
}

#[test]
fn relay_clock_excludes_startup_and_stops_at_recovery_or_end() -> Result<()> {
    let start = serde_json::json!({"at_ms": 0, "way": "relay"});
    let direct = serde_json::json!({"at_ms": 100, "way": "public"});
    let fallback = serde_json::json!({"at_ms": 130, "way": "relay"});
    let back = serde_json::json!({"at_ms": 150, "way": "public"});
    let end = serde_json::json!({"at_ms": 160});
    let mut paths = vec![&start, &direct];
    assert_eq!(longest_relay(&paths, &end, 110)?, 0);
    paths.push(&fallback);
    assert_eq!(longest_relay(&paths, &end, 110)?, 30);
    paths.push(&back);
    assert_eq!(longest_relay(&paths, &end, 110)?, 20);
    Ok(())
}

async fn disturb(case: &str, tx: &Device, router: &Router, other: &Router) -> Result<()> {
    let target = other.uplink_ip().context("receiver router IPv4")?;
    let execute = async |program: &str, args: &[&str]| -> Result<()> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::null());
        ensure!(
            router.spawn_command(cmd)?.wait().await?.success(),
            "{program} failed"
        );
        Ok(())
    };
    match case {
        "cut" => {
            // Only peer UDP. The relay and its address discovery stay reachable.
            let rules = format!(
                "add table ip trial; add chain ip trial cut {{ type filter hook forward priority -10; }}; \
                add rule ip trial cut ip daddr {target} meta l4proto udp drop; \
                add rule ip trial cut ip saddr {target} meta l4proto udp drop"
            );
            execute("nft", &[&rules]).await?;
            sleep(Duration::from_secs(17)).await;
            execute("nft", &["delete table ip trial"]).await?;
        }
        "burst" => {
            let link = tx.iface("eth0").context("sender interface")?;
            link.set_condition(
                LinkCondition::new().bursty_loss(10.0),
                LinkDirection::Egress,
            )
            .await?;
            sleep(Duration::from_secs(3)).await;
            link.clear_condition(LinkDirection::Egress).await?;
        }
        "expire" => {
            // Expire just the direct UDP mapping. A new mapping may reuse its port.
            execute("conntrack", &["-D", "-p", "udp", "-d", &target.to_string()]).await?;
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn run(bin: &Path, case: &str) -> Result<()> {
    println!("case={case}");
    let nat = match case {
        "home" | "resume" | "cut" | "burst" | "expire" | "move" | "blocked" => Nat::Moderate,
        "strict" | "no-relay" => Nat::Strict,
        _ => anyhow::bail!("unknown case"),
    };
    let retry = matches!(case, "resume" | "cut" | "burst" | "expire" | "move");
    let lab = Lab::new().await?;
    let dc = lab
        .add_router("dc")
        .preset(RouterPreset::PublicV4)
        .build()
        .await?;
    let relay = lab
        .add_device("relay")
        .iface("eth0", dc.id())
        .build()
        .await?;
    let ip = relay.ip().context("missing relay IPv4")?.to_string();
    let home = |name| {
        lab.add_router(name)
            .preset(RouterPreset::Home)
            .ip_support(IpSupport::V4Only)
            .nat(nat)
    };
    let mut left = home("left");
    if case == "blocked" {
        left = left.firewall_custom(|fw| fw.block_inbound().block_udp());
    }
    let a = left.build().await?;
    let b = home("right").build().await?;
    let tx = lab
        .add_device("sender")
        .iface("eth0", a.id())
        .build()
        .await?;
    let rx = lab
        .add_device("receiver")
        .iface("eth0", b.id())
        .build()
        .await?;

    let cert = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
        ])
        .args(["-nodes", "-days", "1", "-subj", "/CN=relay"])
        .args(["-addext", &format!("subjectAltName=IP:{ip}")])
        .args(["-addext", "basicConstraints=CA:FALSE"])
        .args(["-keyout", "key.pem", "-out", "ca.pem"])
        .status()
        .await?;
    ensure!(cert.success(), "certificate generation failed");
    let mut server = peer(bin, "relay-home");
    server
        .args(["relay", "run", "--address", &ip, "--no-port-mapping"])
        .args(["--cert", "ca.pem", "--cert-key", "key.pem"]);
    if retry {
        server.args(["--device-rate", "96K"]);
    }
    let mut server = ready(&relay, server, "relay.log").await?;
    let report: Value = serde_json::from_str(&fs::read_to_string("relay.log")?)?;
    ensure!(
        report["address_discovery"]["state"] == "listening",
        "relay did not start UDP address discovery"
    );

    let route = [
        "--route-policy",
        "private_only",
        "--relay",
        &format!("https://{ip}:7443/"),
        "--ca",
        "ca.pem",
    ];
    let mut serve = peer(bin, "rx");
    serve.arg("serve").args(route);
    let _receiver = ready(&rx, serve, "serve.log").await?;
    let mut grant = peer(bin, "rx");
    grant
        .args(["token", "create", "--into", "inbox"])
        .args(["--link-file", "ticket"]);
    ensure!(
        rx.spawn_command(grant)?.wait().await?.success(),
        "token create failed"
    );

    if case == "no-relay" {
        server.kill().await?;
    }
    let bytes = if retry { 16 << 20 } else { 4 << 20 };
    let written = io::copy(
        &mut File::open("/dev/urandom")?.take(bytes),
        &mut File::create("payload")?,
    )?;
    ensure!(written == bytes, "short generated file");
    let mut send = peer(bin, "tx");
    send.args(["send", "payload", "--to", "ticket", "--protocol", "2"])
        .args(route);
    if retry {
        send.args([
            "--id",
            "trial",
            "--max-rate",
            "2M",
            "--trace-out",
            "first.jsonl",
        ]);
        let mut first = tx.spawn_command(send)?;
        transferring(&mut first, "first.jsonl", 7 << 20).await?;
        first.kill().await?;
        send = peer(bin, "tx");
        send.args(["retry", "trial"]);
    }
    let deadline = if retry { "120s" } else { "12s" };
    let rate = if case == "resume" { "320K" } else { "1M" };
    send.args(["--attempts", "1", "--timeout", deadline, "--max-rate", rate])
        .args(["--trace-out", "sender.jsonl"]);
    let mut sender = tx.spawn_command(send)?;
    let trigger = if retry && case != "resume" {
        let at = transferring(&mut sender, "sender.jsonl", 2 << 20).await?;
        let started = std::time::Instant::now();
        if case == "move" {
            let next = home("next").build().await?;
            tx.iface("eth0")
                .context("sender interface")?
                .replug(next.id())
                .await?;
        } else {
            disturb(case, &tx, &a, &b).await?;
        }
        println!(
            "fault finished {} ms after trigger observed",
            started.elapsed().as_millis()
        );
        ensure!(
            sender.try_wait()?.is_none(),
            "send ended before fault finished"
        );
        Some(at)
    } else {
        None
    };
    let status = sender.wait().await?;
    let trace = fs::read_to_string("sender.jsonl")?;
    print!("{trace}");
    let events = trace
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let end = events.last().context("empty trace")?;
    ensure!(end["event"] == "ended", "no outcome");
    if case == "no-relay" {
        ensure!(
            !status.success()
                && !Path::new("inbox/payload").try_exists()?
                && failed_to_route(&events),
            "expected a routing failure"
        );
        println!("PASS strict send failed without relay");
        return Ok(());
    }
    ensure!(status.success(), "send failed");
    ensure!(
        digest("payload").await? == digest("inbox/payload").await?,
        "SHA-256 mismatch"
    );
    let paths: Vec<_> = events.iter().filter(|e| e["event"] == "path").collect();
    if retry {
        ensure!(
            end["resumed_bytes"]
                .as_u64()
                .is_some_and(|n| n > 0 && n < bytes),
            "no partial retry"
        );
    }
    if case == "resume" {
        let first = paths
            .iter()
            .position(|p| p["way"] == "public")
            .context("no direct path")?;
        let start = paths[first]["at_ms"].as_u64().context("direct time")?;
        let sent = events
            .iter()
            .find(|e| e["event"] == "all_sent")
            .and_then(|e| e["at_ms"].as_u64())
            .context("send time")?;
        ensure!(
            sent >= start + 16_000,
            "retry too short to test path expiry"
        );
        ensure!(
            paths[first..].iter().all(|p| p["way"] == "public") && end["way"] == "public",
            "undisturbed retry lost its direct path"
        );
        println!("PASS resume SHA-256 and direct past the 15 second idle timeout");
        return Ok(());
    }
    if let Some(at) = trigger {
        let relay_ms = longest_relay(&paths, end, at)?;
        println!(
            "PASS {case} SHA-256 after retry, longest observed relay after trigger = {relay_ms} ms"
        );
        return Ok(());
    }
    let expected = if case == "home" { "public" } else { "relay" };
    ensure!(
        paths.iter().any(|e| e["way"] == expected) && end["way"] == expected,
        "expected {expected}"
    );
    if expected == "relay" {
        ensure!(
            paths.iter().all(|e| e["way"] == "relay"),
            "unexpected direct path"
        );
    }
    println!("PASS {case} SHA-256 and path");
    Ok(())
}

fn main() -> Result<()> {
    let case = std::env::args().nth(1).context("missing case")?;
    let dir = tempfile::tempdir()?;
    // The mapped uid may not be able to traverse the runner's home.
    let bin = dir.path().join("peerdrop");
    fs::copy("target/debug/peerdrop", &bin).context("stage CLI")?;
    std::env::set_current_dir(dir.path())?;
    patchbay::init_userns()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(&bin, &case))
}
