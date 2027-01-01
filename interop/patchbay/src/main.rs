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
async fn transferring(child: &mut Child, trace: &str, threshold: u64) -> Result<()> {
    loop {
        let text = fs::read_to_string(trace).unwrap_or_default();
        if child.try_wait()?.is_some() {
            anyhow::bail!("send ended before fault injection\n{text}");
        }
        let mut direct = false;
        for event in text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if event["event"] == "path" {
                direct = event["way"] == "public";
            }
            if direct
                && event["event"] == "progress"
                && event["done"].as_u64().is_some_and(|n| n >= threshold)
            {
                println!("trigger {event}");
                return Ok(());
            }
        }
        sleep(Duration::from_millis(50)).await;
    }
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
        "home" | "cut" | "burst" | "expire" | "blocked" => Nat::Moderate,
        "strict" | "no-relay" => Nat::Strict,
        _ => anyhow::bail!("unknown case"),
    };
    let retry = matches!(case, "cut" | "burst" | "expire");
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
    send.args(["--attempts", "1", "--timeout", deadline, "--max-rate", "1M"])
        .args(["--trace-out", "sender.jsonl"]);
    let mut sender = tx.spawn_command(send)?;
    if retry {
        transferring(&mut sender, "sender.jsonl", 2 << 20).await?;
        disturb(case, &tx, &a, &b).await?;
        ensure!(sender.try_wait()?.is_none(), "send ended before healing");
    }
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
                && !Path::new("inbox/payload").exists()
                && matches!(
                    end["reason"].as_str(),
                    Some("no_route" | "timeout" | "unconfirmed")
                ),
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
        let mut relay_ms = 0;
        let mut direct = false;
        for (path, next) in paths.iter().zip(paths.iter().copied().skip(1).chain([end])) {
            direct |= path["way"] == "public";
            if direct && path["way"] == "relay" {
                relay_ms += next["at_ms"].as_u64().context("end time")?
                    - path["at_ms"].as_u64().context("start time")?;
            }
        }
        println!("PASS {case} SHA-256 after retry, relay after direct = {relay_ms} ms");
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
