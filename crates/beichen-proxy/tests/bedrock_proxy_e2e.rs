//! Integration test verifying `beichenmc-proxy` embedded Bedrock (`[geyser]`)
//! RakNet v11 MOTD ping, NetherNet built-in HTTP signaling (`GET /status` +
//! `POST /signal CONNECTREQUEST`), and protocol 2225 `RequestNetworkSettings` handshake.

use std::time::Duration;

use beichen_geyser::config::{CompressionAlgo, GeyserConfig, SignalingConfig, TransportMode};
use beichen_geyser::proto::batch::{decode_batch, encode_batch};
use beichen_geyser::proto::packets::{encode_request_network_settings, PKT_NETWORK_SETTINGS};
use beichen_geyser::raknet::client::RakNetTestClient;
use beichen_proxy::config::ProxyConfig;
use beichen_proxy::RunningProxy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test]
async fn proxy_embedded_bedrock_raknet_and_nethernet_protocol_2225_handshake() {
    let mut cfg = ProxyConfig::default();
    cfg.bind = "127.0.0.1:0".to_string();
    cfg.forwarding_secret = Some("beichen-proxy-qa-secret".to_string());
    cfg.auth.mode = beichen_proxy::config::AuthMode::Disabled;
    cfg.bans.enabled = false;
    cfg.telemetry.tcp_info_enabled = false;
    cfg.geyser = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::Both,
        signaling: SignalingConfig {
            mode: "builtin".to_string(),
            advertise_addresses: vec!["127.0.0.1".to_string()],
            http_bind: Some("127.0.0.1:0".to_string()),
            ..SignalingConfig::default()
        },
        motd_line1: "BeichenProxy Bedrock QA".to_string(),
        motd_line2: "Crossplay".to_string(),
        compression: CompressionAlgo::Zlib,
        compression_threshold: 64,
        ..GeyserConfig::default()
    };

    let proxy = RunningProxy::start(cfg, None)
        .await
        .expect("start proxy with embedded bedrock");
    let geyser = proxy
        .geyser
        .as_ref()
        .expect("embedded geyser listener must be active");
    let raknet_addr = geyser.raknet_addr.expect("raknet UDP addr");
    let signaling_addr = geyser.signaling_addr.expect("nethernet signaling addr");

    // 1. RakNet v11 UnconnectedPing MOTD verification.
    let motd = RakNetTestClient::ping(raknet_addr)
        .await
        .expect("raknet ping");
    assert!(
        motd.starts_with("MCPE;BeichenProxy Bedrock QA;"),
        "unexpected proxy Bedrock MOTD: {motd}"
    );

    // 2. NetherNet built-in HTTP signaling (`GET /status` + `POST /signal`).
    {
        let mut http = TcpStream::connect(signaling_addr).await.unwrap();
        http.write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        http.read_to_end(&mut resp).await.unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(
            text.contains("200 OK") && text.contains("BeichenProxy Bedrock QA"),
            "unexpected /status response: {text}"
        );

        let mut http2 = TcpStream::connect(signaling_addr).await.unwrap();
        let offer = "CONNECTREQUEST 424242 v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n";
        let req = format!(
            "POST /signal HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{offer}",
            offer.len()
        );
        http2.write_all(req.as_bytes()).await.unwrap();
        let mut resp2 = Vec::new();
        http2.read_to_end(&mut resp2).await.unwrap();
        let text2 = String::from_utf8_lossy(&resp2);
        assert!(
            text2.contains("CONNECTRESPONSE 424242") && text2.contains("a=ice-ufrag:"),
            "unexpected /signal answer: {text2}"
        );
    }

    // 3. RakNet connected handshake + RequestNetworkSettings(2225) -> NetworkSettings.
    let mut client = RakNetTestClient::connect(raknet_addr)
        .await
        .expect("raknet connect");
    let rns = encode_batch(
        &[encode_request_network_settings(2225)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    client.send_reliable(rns).await.unwrap();
    let ns_raw = client
        .recv_payload(Duration::from_secs(3))
        .await
        .expect("recv NetworkSettings");
    let ns_pkts = decode_batch(&ns_raw, false).unwrap();
    assert!(
        ns_pkts.iter().any(|p| p.id == PKT_NETWORK_SETTINGS),
        "expected NetworkSettings (0x8F), got {ns_pkts:?}"
    );

    client.disconnect().await;
    proxy.shutdown().await;
}
