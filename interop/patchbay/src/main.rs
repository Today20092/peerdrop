use anyhow::{Context, Result};
use patchbay::{Lab, RouterPreset};

async fn run() -> Result<()> {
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
    let ip = relay.ip().context("missing relay IPv4")?;
    println!("lab relay at {ip}");
    Ok(())
}

fn main() -> Result<()> {
    patchbay::init_userns()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run())
}
