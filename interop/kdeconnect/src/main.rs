//! One disposable peer per network namespace. Never point this at a real network.
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openssl::ssl::{Ssl, SslContext, SslFiletype, SslMethod, SslStream, SslVerifyMode};
use serde_json::{Value, json};

const LOCAL: Ipv4Addr = Ipv4Addr::UNSPECIFIED;
const SHARE: &str = "kdeconnect.share.request";
const SIZE: usize = 65553;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn packet(input: &mut impl BufRead) -> Result<Value> {
    let mut line = String::new();
    input.take(16384).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err("incomplete control packet".into());
    }
    Ok(serde_json::from_str(&line)?)
}

fn tls(socket: TcpStream, server: bool, pin: Option<&[u8]>) -> Result<SslStream<TcpStream>> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut ctx = SslContext::builder(SslMethod::tls())?;
    ctx.set_certificate_file("cert.pem", SslFiletype::PEM)?;
    ctx.set_private_key_file("key.pem", SslFiletype::PEM)?;
    // First contact is untrusted. Require the same leaf on each payload connection.
    ctx.set_verify_callback(
        SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT,
        |_, _| true,
    );
    let mut stream = SslStream::new(Ssl::new(&ctx.build())?, socket)?;
    if server {
        stream.accept()?;
    } else {
        stream.connect()?;
    }
    let cert = stream
        .ssl()
        .peer_certificate()
        .ok_or("missing certificate")?;
    if let Some(expected) = pin {
        assert!(cert.to_der()?.as_slice() == expected, "different certificate");
    }
    Ok(stream)
}

fn listed(id: &str, flag: &str) -> Result<bool> {
    let out = Command::new("kdeconnect-cli")
        .args([flag, "--id-only"])
        .output()?;
    Ok(out.status.success() && std::str::from_utf8(&out.stdout)?.lines().any(|s| s == id))
}

fn wait_for(id: &str, flag: &str) -> Result<()> {
    for _ in 0..30 {
        if listed(id, flag)? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err("not listed by KDE Connect".into())
}

fn size(p: &Value) -> Option<usize> {
    let value = &p["payloadSize"];
    value.as_u64().and_then(|v| usize::try_from(v).ok()).or_else(|| value.as_str()?.parse().ok())
}

fn share_port(p: &Value) -> Option<u16> {
    if p["type"] != SHARE || p["body"]["filename"] != "kde.bin" || size(p) != Some(SIZE) {
        return None;
    }
    let port = u16::try_from(p["payloadTransferInfo"]["port"].as_u64()?).ok()?;
    (1716..=1764).contains(&port).then_some(port)
}

fn main() -> Result<()> {
    let case = env::args().nth(1).unwrap();
    let id = env::var("TRIAL_ID")?;
    let listener = TcpListener::bind((LOCAL, 1727))?;
    listener.set_nonblocking(true)?;
    let udp = UdpSocket::bind((LOCAL, 1716))?;
    let mut hello = json!({"id":0,"type":"kdeconnect.identity","body":{
        "deviceId":id,"protocolVersion":8,"tcpPort":1727}});
    println!("Announcing UDP identity");
    let mut attempts = 0;
    let socket = loop {
        attempts += 1;
        if attempts == 6 {
            println!("Retrying with full identity");
            hello["body"]["deviceName"] = json!("Rust Trial");
            hello["body"]["deviceType"] = json!("desktop");
            hello["body"]["incomingCapabilities"] = json!([SHARE]);
            hello["body"]["outgoingCapabilities"] = json!([SHARE]);
        }
        udp.send_to(format!("{hello}\n").as_bytes(), ("kde", 1716))?;
        thread::sleep(Duration::from_millis(500));
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let first = packet(&mut BufReader::new(&socket))?;
    let body = &first["body"];
    println!(
        "TCP identity, protocol {}",
        body["protocolVersion"].as_u64().unwrap_or_default()
    );
    assert!(first["type"] == "kdeconnect.identity" && body["protocolVersion"] == 8);
    println!("Target ID matched: {}, target version matched: {}", body["targetDeviceId"] == id, body["targetProtocolVersion"] == 8);
    assert!(body["targetDeviceId"] == id && body["targetProtocolVersion"] == 8);
    let mut link = BufReader::new(tls(socket, false, None)?);
    let cert = link.get_ref().ssl().peer_certificate().unwrap();
    let pin = cert.to_der()?;
    let peer = body["deviceId"].as_str().ok_or("missing device ID")?;
    assert!(
        cert.subject_name()
            .entries_by_nid(openssl::nid::Nid::COMMONNAME)
            .any(|e| e.data().as_slice() == peer.as_bytes())
    );
    let identity = json!({"id":0,"type":"kdeconnect.identity","body":{
        "deviceId":id,"deviceName":"Rust Trial","deviceType":"desktop","protocolVersion":8,
        "incomingCapabilities":[SHARE],"outgoingCapabilities":[SHARE]}});
    writeln!(link.get_mut(), "{identity}")?;
    let remote = packet(&mut link)?;
    assert!(
        remote["type"] == "kdeconnect.identity"
            && remote["body"]["deviceId"] == peer
            && remote["body"]["protocolVersion"] == 8
    );
    println!("TLS identity matched, asking KDE to pair");
    wait_for(&id, "-l")?;
    let mut request = Command::new("kdeconnect-cli")
        .args(["-d", &id, "--pair"])
        .stdout(Stdio::null())
        .spawn()?;
    let pair = packet(&mut link)?;
    assert!(pair["type"] == "kdeconnect.pair" && pair["body"]["pair"] == true);
    let timestamp = pair["body"]["timestamp"]
        .as_u64()
        .or_else(|| pair["body"]["timestamp"].as_str()?.parse().ok())
        .ok_or("no pair timestamp")?;
    assert!(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .abs_diff(timestamp)
            <= 1800
    );
    let accept = case != "deny-pair";
    let reply = json!({"id":0,"type":"kdeconnect.pair","body":{"pair":accept}});
    writeln!(link.get_mut(), "{reply}")?;
    request.wait()?;
    if !accept {
        thread::sleep(Duration::from_secs(1));
        assert!(listed(&id, "-l")? && !listed(&id, "-a")?);
        println!("Pair rejected, still listed but unavailable");
        return Ok(());
    }
    wait_for(&id, "-a")?;
    println!("Paired");
    for kind in [
        "clipboard",
        "notification",
        "mousepad.request",
        "runcommand.request",
    ] {
        let request = json!({"type":format!("kdeconnect.{kind}"),"body":{"filename":"kde.bin"},
            "payloadSize":SIZE,"payloadTransferInfo":{"port":1741}});
        assert!(share_port(&request).is_none());
    }
    println!("Ignored four synthetic non-share requests");
    if case == "send" || case == "cut" {
        let listener = TcpListener::bind((LOCAL, 1741))?;
        let offer = json!({"id":0,"type":SHARE,"body":{"filename":"rust.bin",
            "numberOfFiles":1,"totalPayloadSize":SIZE},"payloadSize":SIZE,
            "payloadTransferInfo":{"port":1741}});
        writeln!(link.get_mut(), "{offer}")?;
        println!("Offered file");
        let mut data = tls(listener.accept()?.0, true, Some(&pin))?;
        let bytes = fs::read("source")?;
        assert_eq!(bytes.len(), SIZE);
        if case == "cut" {
            data.write_all(&bytes[..4096])?;
            drop(data);
            println!("Dropped payload after 4096 bytes");
        } else {
            data.write_all(&bytes)?;
            data.shutdown()?;
            println!("Sent all bytes");
        }
        thread::sleep(Duration::from_secs(3));
    } else {
        let path = env::current_dir()?.join("kde.bin");
        let mut upload = Command::new("kdeconnect-cli")
            .args(["-d", &id, "--share"])
            .arg(path)
            .stdout(Stdio::null())
            .spawn()?;
        let port = loop {
            let p = packet(&mut link)?;
            if p["type"] == "kdeconnect.pair" {
                return Err("pair changed".into());
            }
            if let Some(port) = share_port(&p) {
                break port;
            }
            if p["type"] == SHARE {
                println!(
                    "Unexpected share, size {:?}, port {:?}",
                    p["payloadSize"].as_u64(),
                    p["payloadTransferInfo"]["port"].as_u64()
                );
                return Err("invalid offer".into());
            }
        };
        if case == "deny-file" {
            println!("Declined offer without opening a payload socket");
            thread::sleep(Duration::from_secs(2));
        } else {
            println!("Fetching payload");
            let mut data = tls(TcpStream::connect(("kde", port))?, false, Some(&pin))?;
            let mut bytes = [0; SIZE];
            data.read_exact(&mut bytes)?;
            fs::write("received", bytes)?;
            println!("Received all bytes");
        }
        let _ = upload.kill();
        upload.wait()?;
    }
    Ok(())
}
