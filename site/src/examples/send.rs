use peerdrop::{Node, NodeOptions, SendOptions, v2};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let link = v2::link::parse(&std::fs::read_to_string("inbox.secret")?)?;
    let items = v2::from_paths(&["report.pdf".into()])?.items;

    let node = Node::start(NodeOptions::default()).await?;
    let session = node.connect_v2(&link, Duration::from_secs(20), None).await?;
    let options = SendOptions::default();
    let report = session.send(items, link.token.as_ref(), options).await?;
    node.close().await;

    println!("arrived: {}", report.arrived());
    Ok(())
}
