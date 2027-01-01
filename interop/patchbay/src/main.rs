//! One transfer per process, inside a fresh Linux network namespace.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use patchbay::{Device, IpSupport, Lab, Nat, RouterPreset};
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

async fn run(bin: &Path, case: &str) -> Result<()> {
    println!("case={case}");
    let nat = match case {
        "home" => Nat::Moderate,
        "strict" | "no-relay" => Nat::Strict,
        _ => anyhow::bail!("unknown case"),
    };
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
    let a = home("left").build().await?;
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
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=relay",
            "-addext",
            &format!("subjectAltName=IP:{ip}"),
            "-addext",
            "basicConstraints=CA:FALSE",
            "-keyout",
            "key.pem",
            "-out",
            "ca.pem",
        ])
        .status()
        .await?;
    ensure!(cert.success(), "certificate generation failed");
    let mut server = peer(bin, "relay-home");
    server.args([
        "relay",
        "run",
        "--address",
        &ip,
        "--no-port-mapping",
        "--cert",
        "ca.pem",
        "--cert-key",
        "key.pem",
    ]);
    let mut server = ready(&relay, server, "relay.log").await?;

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
    grant.args([
        "token",
        "create",
        "--into",
        "inbox",
        "--link-file",
        "ticket",
    ]);
    ensure!(
        rx.spawn_command(grant)?.wait().await?.success(),
        "token create failed"
    );

    if case == "no-relay" {
        server.kill().await?;
    }
    let bytes = 4 << 20;
    io::copy(
        &mut File::open("/dev/urandom")?.take(bytes),
        &mut File::create("payload")?,
    )?;
    let mut send = peer(bin, "tx");
    send.args([
        "send",
        "payload",
        "--to",
        "ticket",
        "--protocol",
        "2",
        "--attempts",
        "1",
        "--timeout",
        "30s",
        "--max-rate",
        "1M",
        "--trace-out",
        "sender.jsonl",
    ])
    .args(route);
    let status = tx.spawn_command(send)?.wait().await?;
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
    let expected = if case == "home" { "public" } else { "relay" };
    let paths: Vec<_> = events.iter().filter(|e| e["event"] == "path").collect();
    ensure!(
        paths.iter().any(|e| e["way"] == expected) && end["way"] == expected,
        "expected {expected}"
    );
    if case == "strict" {
        ensure!(
            paths.iter().all(|e| e["way"] == "relay"),
            "strict routers went direct"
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
