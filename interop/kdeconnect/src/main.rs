//! One disposable peer per network namespace. Never point this at a real network.
use std::env;
use std::fs;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openssl::ssl::{Ssl, SslContext, SslFiletype, SslMethod, SslStream, SslVerifyMode};
use serde_json::{Value, json};

fn local() -> Ipv4Addr {
    if env::var_os("TRIAL_EMULATOR").is_some() {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    }
}
const SHARE: &str = "kdeconnect.share.request";
const SIZE: usize = 65553;
const LARGE: usize = 50 * 1024 * 1024;
type Link = BufReader<SslStream<TcpStream>>;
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
        assert!(
            cert.to_der()?.as_slice() == expected,
            "different certificate"
        );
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
    value
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

fn share_port(p: &Value, expected: usize) -> Option<u16> {
    if p["type"] != SHARE || p["body"]["filename"] != "kde.bin" || size(p) != Some(expected) {
        return None;
    }
    let port = u16::try_from(p["payloadTransferInfo"]["port"].as_u64()?).ok()?;
    (1716..=1764).contains(&port).then_some(port)
}

fn connect(id: &str, pin: Option<&[u8]>) -> Result<Link> {
    let listener = TcpListener::bind((local(), 1727))?;
    listener.set_nonblocking(true)?;
    let udp = UdpSocket::bind((local(), 1716))?;
    let target = if local().is_loopback() {
        ("127.0.0.1", 21716)
    } else {
        ("kde", 1716)
    };
    let identity = json!({"id":0,"type":"kdeconnect.identity","body":{
        "deviceId":id,"deviceName":"Rust Trial","deviceType":"desktop","protocolVersion":8,
        "tcpPort":1727,"incomingCapabilities":[SHARE],"outgoingCapabilities":[SHARE]}});
    println!("Announcing full UDP identity");
    let socket = loop {
        udp.send_to(format!("{identity}\n").as_bytes(), target)?;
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
    // Ubuntu's daemon can omit both target fields. Never accept a different target.
    if body.get("targetDeviceId").is_none() && body.get("targetProtocolVersion").is_none() {
        println!("No target fields");
    } else {
        assert!(body["targetDeviceId"] == id && body["targetProtocolVersion"] == 8);
    }
    let mut link = BufReader::new(tls(socket, false, pin)?);
    let cert = link.get_ref().ssl().peer_certificate().unwrap();

    let peer = body["deviceId"].as_str().ok_or("missing device ID")?;
    assert!(
        cert.subject_name()
            .entries_by_nid(openssl::nid::Nid::COMMONNAME)
            .any(|e| e.data().as_slice() == peer.as_bytes())
    );
    writeln!(link.get_mut(), "{identity}")?;
    println!("TLS established, awaiting encrypted identity");
    let remote = packet(&mut link)?;
    assert!(
        remote["type"] == "kdeconnect.identity"
            && remote["body"]["deviceId"] == peer
            && remote["body"]["protocolVersion"] == 8
    );
    println!("TLS identity matched");
    Ok(link)
}

fn pairing_digits(first: &[u8], second: &[u8], timestamp: &str) -> String {
    let mut digest = openssl::sha::Sha256::new();
    digest.update(first);
    digest.update(second);
    digest.update(timestamp.as_bytes());
    let [a, b, c, d, ..] = digest.finish();
    format!("{a:02X}{b:02X}{c:02X}{d:02X}")
}

fn verification_key(link: &Link, timestamp: &str) -> Result<String> {
    let session = link.get_ref().ssl();
    let mut keys = [
        session
            .certificate()
            .unwrap()
            .public_key()?
            .public_key_to_der()?,
        session
            .peer_certificate()
            .unwrap()
            .public_key()?
            .public_key_to_der()?,
    ];
    keys.sort();
    Ok(pairing_digits(&keys[1], &keys[0], timestamp))
}

fn encodings(
    key: openssl::pkey::PKey<openssl::pkey::Public>,
) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let der = key.public_key_to_der()?;
    let pem = key.public_key_to_pem()?;
    let base64 = openssl::base64::encode_block(&der);
    let hex: String = der.iter().map(|byte| format!("{byte:02x}")).collect();
    let bits = if let Ok(rsa) = key.rsa() {
        rsa.public_key_to_der_pkcs1()?
    } else {
        let ec = key.ec_key()?;
        let mut ctx = openssl::bn::BigNumContext::new()?;
        ec.public_key().to_bytes(
            ec.group(),
            openssl::ec::PointConversionForm::UNCOMPRESSED,
            &mut ctx,
        )?
    };
    Ok(vec![
        ("SPKI-DER", der),
        (
            "PEM-no-LF",
            pem.strip_suffix(b"\n")
                .ok_or("missing PEM newline")?
                .to_vec(),
        ),
        ("PEM", pem),
        ("base64", base64.into_bytes()),
        ("hex-upper", hex.to_ascii_uppercase().into_bytes()),
        ("hex-lower", hex.into_bytes()),
        ("key-bits", bits),
    ])
}

fn desktop_value(phase: &str) -> Result<String> {
    let status = Command::new("bash")
        .args(["/trial/compare-key.sh", phase])
        .status()?;
    if !status.success() {
        return Err("D-Bus verification value unavailable".into());
    }
    Ok(fs::read_to_string(phase)?.to_ascii_uppercase())
}

fn check_pairing(link: &Link, timestamp: &str, before: &str) -> Result<()> {
    let during = desktop_value("during")?;
    assert!(
        during.len() == 8 && during.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected eight hex digits"
    );
    assert!(during != before, "stale D-Bus value");
    let session = link.get_ref().ssl();
    let ours = encodings(session.certificate().unwrap().public_key()?)?;
    let theirs = encodings(session.peer_certificate().unwrap().public_key()?)?;
    let mut matches = Vec::new();
    for ((label, a), (_, b)) in ours.into_iter().zip(theirs) {
        let (low, high, order) = if a < b {
            (&a, &b, "local-smaller")
        } else {
            (&b, &a, "local-larger")
        };
        for (direction, first, second) in [("descending", high, low), ("ascending", low, high)] {
            if pairing_digits(first, second, timestamp) == during {
                matches.push((label, direction, order));
            }
        }
    }
    let [(label, direction, order)] = matches.as_slice() else {
        return Err("expected exactly one matching representation and order".into());
    };
    println!("Unique match {label} {direction} {order}");
    assert!(
        verification_key(link, timestamp)? == during,
        "fixed pairing rule differs from KDE"
    );
    Ok(())
}

fn main() -> Result<()> {
    let case = env::args().nth(1).unwrap();
    let id = env::var("TRIAL_ID")?;
    let mut link = connect(&id, None)?;
    let pin = link.get_ref().ssl().peer_certificate().unwrap().to_der()?;
    let expected = if case.starts_with("large-") {
        LARGE
    } else {
        SIZE
    };
    let emulator = local().is_loopback();
    let mut before = None;
    let request = if emulator {
        fs::write("ready", [])?;
        link.get_ref()
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(90)))?;
        None
    } else {
        wait_for(&id, "-l")?;
        println!("Listed by KDE");
        if case == "code" {
            before = Some(desktop_value("before")?);
        }
        Some(
            Command::new("kdeconnect-cli")
                .args(["-d", &id, "--pair"])
                .stdout(Stdio::null())
                .spawn()?,
        )
    };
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
    let decimal = timestamp.to_string();
    let timestamp = pair["body"]["timestamp"].as_str().unwrap_or(&decimal);
    if emulator {
        fs::write("expected-key", verification_key(&link, timestamp)?)?;
        for _ in 0..120 {
            if fs::exists("verified")? {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(fs::exists("verified")?, "No Android code match");
    } else if let Some(previous) = before {
        check_pairing(&link, timestamp, &previous)?;
    }
    let accept = case != "deny-pair" && case != "code";
    let reply = json!({"id":0,"type":"kdeconnect.pair","body":{"pair":accept}});
    writeln!(link.get_mut(), "{reply}")?;
    println!("Answered pairing request");
    if let Some(mut request) = request {
        request.wait()?;
    }
    if !accept {
        thread::sleep(Duration::from_secs(1));
        if emulator {
            return Ok(());
        }
        assert!(listed(&id, "-l")? && !listed(&id, "-a")?);
        println!("Pair rejected, still listed but unavailable");
        return Ok(());
    }
    if emulator {
        fs::write("accepted", [])?;
        thread::sleep(Duration::from_secs(2));
    } else {
        wait_for(&id, "-a")?;
    }
    println!("Paired");
    for kind in [
        "clipboard",
        "notification",
        "mousepad.request",
        "runcommand.request",
    ] {
        let request = json!({"type":format!("kdeconnect.{kind}"),"body":{"filename":"kde.bin"},
            "payloadSize":SIZE,"payloadTransferInfo":{"port":1741}});
        assert!(share_port(&request, SIZE).is_none());
    }
    println!("Ignored four synthetic non-share requests");
    if case == "reconnect" {
        drop(link);
        thread::sleep(Duration::from_secs(2));
        assert!(!listed(&id, "-a")?);
        link = connect(&id, Some(&pin))?;
        wait_for(&id, "-a")?;
        println!("Reconnected with pinned certificate without pairing again");
        drop(link);
        thread::sleep(Duration::from_secs(2));
        assert!(!listed(&id, "-a")?);
        for file in ["key.pem", "cert.pem"] {
            fs::rename(file, format!("original-{file}"))?;
            fs::rename(format!("other-{file}"), file)?;
        }
        match connect(&id, Some(&pin)) {
            Ok(_) => return Err("changed certificate reached encrypted identity".into()),
            Err(e) if e.is::<openssl::ssl::Error>() => {
                println!("TLS refused the changed certificate")
            }
            Err(e) if e.to_string() == "incomplete control packet" => {
                println!("Peer closed before encrypted identity with changed certificate")
            }
            Err(e) => return Err(e),
        }
        assert!(!listed(&id, "-a")?);
        for file in ["key.pem", "cert.pem"] {
            fs::rename(format!("original-{file}"), file)?;
        }
        thread::sleep(Duration::from_secs(1));
        link = connect(&id, Some(&pin))?;
        wait_for(&id, "-a")?;
        println!("Original certificate still accepted");
    }
    if matches!(
        case.as_str(),
        "send" | "large-send" | "batch" | "cut" | "reconnect"
    ) {
        let listener = TcpListener::bind((local(), 1741))?;
        let files = if case == "batch" {
            &["rust.bin", "two.bin", "three.bin"][..]
        } else {
            &["rust.bin"][..]
        };
        for name in files {
            let offer = json!({"id":0,"type":SHARE,"body":{"filename":name,
                "numberOfFiles":files.len(),"totalPayloadSize":expected*files.len()},"payloadSize":expected,
                "payloadTransferInfo":{"port":1741}});
            writeln!(link.get_mut(), "{offer}")?;
            println!("Offered file");
            let mut data = tls(listener.accept()?.0, true, Some(&pin))?;
            let mut source = File::open(name)?;
            assert_eq!(source.metadata()?.len(), expected as u64);
            if case == "cut" {
                std::io::copy(&mut source.take(4096), &mut data)?;
                println!("Dropped payload after 4096 bytes");
            } else {
                let sent = std::io::copy(&mut source, &mut data)?;
                assert_eq!(sent, expected as u64);
                data.shutdown()?;
                println!("Sent {sent} bytes");
            }
        }
        thread::sleep(Duration::from_secs(3));
    } else {
        let upload = if emulator {
            None
        } else {
            let path = env::current_dir()?.join("kde.bin");
            Some(
                Command::new("kdeconnect-cli")
                    .args(["-d", &id, "--share"])
                    .arg(path)
                    .stdout(Stdio::null())
                    .spawn()?,
            )
        };
        let port = loop {
            let p = packet(&mut link)?;
            if p["type"] == "kdeconnect.pair" {
                return Err("pair changed".into());
            }
            if let Some(port) = share_port(&p, expected) {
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
            let target = if emulator {
                let forward = Command::new("adb")
                    .args(["forward", "tcp:0", &format!("tcp:{port}")])
                    .output()?;
                assert!(forward.status.success());
                (
                    "127.0.0.1",
                    std::str::from_utf8(&forward.stdout)?.trim().parse()?,
                )
            } else {
                ("kde", port)
            };
            let data = tls(TcpStream::connect(target)?, false, Some(&pin))?;
            let mut out = File::create("partial")?;
            let n = std::io::copy(&mut data.take(expected as u64), &mut out)?;
            assert_eq!(n, expected as u64);
            fs::rename("partial", "received")?;
            println!("Received {n} bytes");
        }
        if let Some(mut upload) = upload {
            let _ = upload.kill();
            upload.wait()?;
        }
    }
    Ok(())
}
