//! Both ends here, over 127.0.0.1 only.

use super::*;

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn how(route: RoutePolicy, binds: &[IpAddr]) -> How {
    str0m::crypto::from_feature_flags().install_process_default();
    How {
        route,
        binds: binds.to_vec(),
    }
}

/// Sends `mib` from one to the other. The results of both, if the bytes are right.
async fn exchange(
    mib: usize,
    sends: How,
    receives: How,
) -> (Result<Value, Failed>, Result<Value, Failed>) {
    let (_server, url) = relay().await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("generated.bin");
    let bytes: Vec<u8> = (0..mib << 20)
        .map(|i: usize| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(&file, &bytes).unwrap();
    let there = relayed(&url).await.unwrap();
    let to = there.id();
    // The receiver names its one sender, so that id has to be known first.
    let from = relayed(&url).await.unwrap();
    let root = folder.path().join("to");
    let both = async {
        tokio::join!(
            send_from(from.clone(), &url, to, file, &sends),
            timeout(
                Duration::from_secs(40),
                receive(there, from.id(), &root, &receives)
            ),
        )
    };
    let (sent, received) = both.await;
    let received = received.unwrap_or_else(|_| Err("the receiver waited in vain".into()));
    if sent.is_ok() {
        assert!(std::fs::read(root.join("inbox/generated.bin")).unwrap() == bytes);
    }
    (sent, received)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_crosses_the_data_channel_and_no_relay() {
    let auto = || how(RoutePolicy::Auto, &[HERE]);
    let (sent, received) = exchange(8, auto(), auto()).await;
    let (sent, received) = (sent.unwrap(), received.unwrap());
    println!("{sent} {received}");
    assert_eq!(
        (&sent["arrived"], &sent["paths"]),
        (&true.into(), &json!(["custom"]))
    );
    assert_eq!(
        (&received["saved"], &received["paths"]),
        (&true.into(), &json!(["custom"]))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_control_goes_through_the_relay() {
    let (sent, received) =
        exchange(1, how(RoutePolicy::Auto, &[]), how(RoutePolicy::Auto, &[])).await;
    assert_eq!(sent.unwrap()["paths"], json!(["relay"]));
    assert_eq!(received.unwrap()["saved"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_falls_back_to_the_relay() {
    let on = || how(RoutePolicy::Auto, &[HERE]);
    for (receives, why) in [
        (how(RoutePolicy::Auto, &[]), "did not switch"),
        (how(RoutePolicy::DirectOnly, &[HERE]), "policy"),
        (how(RoutePolicy::PrivateOnly, &[HERE]), "policy"),
    ] {
        let (sent, received) = exchange(1, on(), receives).await;
        let error = sent.unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
        assert!(received.is_err());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_with_another_policy_calls_nobody() {
    let (_server, url) = relay().await.unwrap();
    let endpoint = relayed(&url).await.unwrap();
    for route in [
        RoutePolicy::DirectOnly,
        RoutePolicy::PrivateOnly,
        RoutePolicy::LocalOnly,
    ] {
        // Nobody has this id: a call would end in another error, and later.
        let nobody = iroh::SecretKey::generate().public();
        let error = dial(&endpoint, &url, nobody, &how(route, &[HERE]))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("policy"), "{error}");
    }
}
