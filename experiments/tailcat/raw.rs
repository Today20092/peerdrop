use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{RelayMode, presets},
};
use std::io::{Read, Write};

const ALPN: &[u8] = b"bench97";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    let mut buf = [0; 65536];
    if let Some(target) = std::env::args().nth(1) {
        let (id, addr) = target.split_once('@').unwrap();
        let to = EndpointAddr::new(id.parse()?).with_ip_addr(addr.parse()?);
        let conn = ep.connect(to, ALPN).await?;
        let mut tx = conn.open_uni().await?;
        loop {
            let n = std::io::stdin().read(&mut buf)?;
            if n == 0 {
                break;
            }
            tx.write_all(&buf[..n]).await?;
        }
        tx.finish()?;
        tx.stopped().await?;
    } else {
        let port = ep
            .bound_sockets()
            .iter()
            .find(|s| s.is_ipv4())
            .unwrap()
            .port();
        println!("{}@{}", ep.id(), port);
        let conn = ep.accept().await.unwrap().await?;
        let mut rx = conn.accept_uni().await?;
        let mut out = std::io::stdout().lock();
        while let Some(n) = rx.read(&mut buf).await? {
            out.write_all(&buf[..n])?;
            out.flush()?;
        }
    }
    ep.close().await;
    Ok(())
}
