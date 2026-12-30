//! A sender on loopback, for the tests of this crate and of the command.

use iroh::Endpoint;
use iroh::endpoint::{RelayMode, presets};
use iroh::protocol::Router;
use iroh_blobs::format::collection::Collection;
use iroh_blobs::store::mem::MemStore;
use iroh_blobs::ticket::BlobTicket;
use iroh_blobs::{BlobFormat, BlobsProtocol};

pub async fn endpoint() -> Endpoint {
    let builder = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![iroh_blobs::ALPN.to_vec()]);
    let builder = builder.clear_ip_transports();
    builder
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// What `sendme send` does with these files, by the same library.
pub async fn share(files: &[(&str, Vec<u8>)]) -> (Router, BlobTicket) {
    let store = MemStore::new();
    let mut collection = Collection::default();
    for (name, bytes) in files {
        let added = store.add_bytes(bytes.clone()).await.unwrap();
        collection.push((*name).to_owned(), added.hash);
    }
    let root = collection.store(&store).await.unwrap();
    let endpoint = endpoint().await;
    let ticket = BlobTicket::new(endpoint.addr(), root.hash(), BlobFormat::HashSeq);
    std::mem::forget(root);
    let blobs = BlobsProtocol::new(&store, None);
    let router = Router::builder(endpoint)
        .accept(iroh_blobs::ALPN, blobs)
        .spawn();
    (router, ticket)
}
