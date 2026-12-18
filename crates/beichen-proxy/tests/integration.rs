//! End-to-end Rust integration tests for `beichenmc-proxy`:
//! - Velocity `deploy/proxy/velocity.toml` compatibility parsing
//! - Status ping + ping-passthrough + protocol advertising (769..=777)
//! - Online-mode RSA-1024 + AES-128/CFB8 encryption + mock Mojang `hasJoined`
//! - Velocity modern forwarding HMAC-SHA256 verification
//! - Zero-copy passthrough + cross-version 1.21.4 <-> 26.3 translation
//! - Linux kernel `TCP_INFO` bridge delivery & anti-spoofing
//! - Prometheus `/metrics` endpoint

use std::path::PathBuf;
use std::time::Duration;

use beichen_proxy::config::{AuthMode, ForwardingMode, ProxyConfig};
use beichen_proxy::framing::{McConn, PacketLimiter};
use beichen_proxy::telemetry_bridge::{
    decode_and_verify_client_meta, decode_and_verify_tcp_info, EdgeClientMeta, CLIENT_META_CHANNEL,
    TRANSLATOR_KIND_BEICHEN_VIA,
};
use beichen_proxy::RunningProxy;
use beichen_via::wire::{read_str, read_varint, write_str, write_varint};
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, PlayClientbound,
    PlayServerbound, ProtocolVersion, ViaMappings,
};
use mc_protocol::{Decode, Encode, VarInt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

macro_rules! require_via_mappings {
    () => {
        match ViaMappings::try_multi_version() {
            Ok(maps) => maps,
            Err(_) => {
                eprintln!(
                    "skipping test: optional runtime `via/mappings.bin.zlib` not present \
                     (generate locally via `python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib`)"
                );
                return;
            }
        }
    };
}

#[test]
fn parses_production_deploy_velocity_toml() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vel_path = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("deploy/proxy/velocity.toml");
    assert!(vel_path.exists(), "missing {}", vel_path.display());

    // [CB-H2]: missing forwarding.secret under modern forwarding must fail closed!
    assert!(
        ProxyConfig::load(&vel_path).is_err(),
        "deploy velocity.toml without forwarding.secret must fail closed"
    );

    let tmp = tempfile::tempdir().unwrap();
    let staged_vel = tmp.path().join("velocity.toml");
    std::fs::copy(&vel_path, &staged_vel).unwrap();
    std::fs::write(tmp.path().join("forwarding.secret"), "0123456789abcdef0123456789abcdef").unwrap();

    let cfg = ProxyConfig::load(&staged_vel).expect("velocity.toml with valid secret must parse cleanly");
    assert_eq!(cfg.bind, "0.0.0.0:25577");
    assert_eq!(cfg.show_max_players, 500);
    assert_eq!(cfg.player_info_forwarding_mode, ForwardingMode::Modern);
    assert!(cfg.servers.backends.contains_key("lobby"));
    assert!(cfg.servers.backends.contains_key("survival"));
    assert_eq!(cfg.servers.try_order, vec!["lobby", "survival"]);
    assert_eq!(cfg.route_for_host("play.example.com"), vec!["lobby"]);
    assert_eq!(cfg.route_for_host("unknown.example.com"), vec!["lobby", "survival"]);
}

#[tokio::test]
async fn status_ping_advertises_every_supported_protocol_up_to_26_4() {
    let _via_maps = require_via_mappings!();
    assert!(
        ProtocolVersion::ALL.contains(&ProtocolVersion::V26_4),
        "ProtocolVersion::ALL must include 26.4 (778)"
    );
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["main".into()];
    cfg.antibot.enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let addr = proxy.local_addr;

    for &ver in &ProtocolVersion::ALL {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(5), PacketLimiter::unlimited());

        // Handshake (Status)
        let mut hs = Vec::new();
        VarInt(ver.protocol()).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "play.beichen.test", 255);
        addr.port().encode(&mut hs);
        VarInt(1).encode(&mut hs);
        conn.write_packet(0, &hs).await.unwrap();
        conn.write_packet(0, &[]).await.unwrap();

        let resp = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(resp.id, 0);
        let mut r = resp.body.as_ref();
        let json_str = mc_protocol::read_utf8(&mut r, 32767).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(
            val["version"]["protocol"].as_i64(),
            Some(ver.protocol() as i64),
            "status ping should advertise matching protocol for {ver}"
        );

        // Ping/Pong
        let mut ping = Vec::new();
        123456789i64.encode(&mut ping);
        conn.write_packet(1, &ping).await.unwrap();
        let pong = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(pong.id, 1);
        let mut pr = pong.body.as_ref();
        assert_eq!(i64::decode(&mut pr).unwrap(), 123456789i64);
    }

    proxy.shutdown().await;
}

#[tokio::test]
async fn end_to_end_modern_forwarding_via_1_21_4_to_26_3_and_tcp_info_bridge() {
    let _via_maps = require_via_mappings!();
    let secret = "integration-test-velocity-secret-0123456789";

    // Start a mock 26.3 backend that verifies Velocity modern forwarding HMAC AND checks `beichen:tcp_info`!
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (got_tcp_info_tx, got_tcp_info_rx) = tokio::sync::oneshot::channel::<bool>();
    let (got_spoof_tx, got_spoof_rx) = tokio::sync::oneshot::channel::<bool>();
    let (got_client_meta_tx, got_client_meta_rx) =
        tokio::sync::oneshot::channel::<Option<EdgeClientMeta>>();
    let (got_client_meta_spoof_tx, got_client_meta_spoof_rx) =
        tokio::sync::oneshot::channel::<bool>();

    let secret_owned = secret.to_owned();
    let backend_task = tokio::spawn(async move {
        let (stream, _) = backend_listener.accept().await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;

        // 1. Handshake
        let hs = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(hs.id, 0);
        let mut r = hs.body.as_ref();
        assert_eq!(read_varint(&mut r).unwrap(), 777);

        // 2. Login Hello
        let hello = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(hello.id, maps.login_c2s(bver, LoginServerbound::Hello).unwrap());

        // 3. Send Velocity modern forwarding LoginPluginRequest (`velocity:player_info`)
        let qid = maps.login_s2c(bver, LoginClientbound::CustomQuery).unwrap();
        let mut q = Vec::new();
        write_varint(&mut q, 77); // tx id
        write_str(&mut q, "velocity:player_info");
        q.push(4); // MODERN_LAZY_SESSION
        conn.write_packet(qid, &q).await.unwrap();

        let ans = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(ans.id, maps.login_c2s(bver, LoginServerbound::CustomQueryAnswer).unwrap());
        let mut ar = ans.body.as_ref();
        assert_eq!(read_varint(&mut ar).unwrap(), 77);
        assert!(bool::decode(&mut ar).unwrap());
        // Verify HMAC-SHA256!
        assert!(ar.len() > 32);
        let (sig, data) = ar.split_at(32);
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret_owned.as_bytes()).unwrap();
        mac.update(data);
        mac.verify_slice(sig).expect("Velocity HMAC verification failed!");

        // 4. Send LoginFinished (26.3 includes session_id!)
        let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
        let mut fin = Vec::new();
        Uuid::nil().encode(&mut fin);
        write_str(&mut fin, "ViaTester");
        write_varint(&mut fin, 0);
        Uuid::new_v4().encode(&mut fin);
        conn.write_packet(fin_id, &fin).await.unwrap();

        // 5. Expect LoginAcknowledged
        let ack = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(ack.id, maps.login_c2s(bver, LoginServerbound::LoginAcknowledged).unwrap());

        // 6. Configuration: FinishConfiguration
        let cfin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
        conn.write_packet(cfin_s2c, &[]).await.unwrap();
        let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == cfin_c2s {
                break;
            }
        }

        // 7. Play: read clientbound packets, check `Attack` translated from 1.21.4 `Interact(ATTACK)`,
        // `beichen:tcp_info`, AND `beichen:client_meta`!
        let cp_c2s = maps.play_c2s(bver, PlayServerbound::CustomPayload).unwrap();
        let attack_c2s = maps.play_c2s(bver, PlayServerbound::Attack).unwrap();
        let mut saw_tcp_info = false;
        let mut saw_spoof = false;
        let mut saw_client_meta: Option<EdgeClientMeta> = None;
        let mut saw_client_meta_spoof = false;
        let mut saw_attack = false;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline
            && !(saw_tcp_info && saw_attack && saw_client_meta.is_some())
        {
            if let Ok(Ok(Some(p))) =
                tokio::time::timeout(Duration::from_millis(500), conn.read_packet()).await
            {
                if p.id == cp_c2s {
                    let mut pr = p.body.as_ref();
                    if let Ok(ch) = read_str(&mut pr) {
                        if ch == "beichen:tcp_info" {
                            if decode_and_verify_tcp_info(pr, secret_owned.as_bytes()).is_some() {
                                saw_tcp_info = true;
                            } else {
                                saw_spoof = true;
                            }
                        } else if ch == CLIENT_META_CHANNEL {
                            if let Some(meta) =
                                decode_and_verify_client_meta(pr, secret_owned.as_bytes())
                            {
                                saw_client_meta = Some(meta);
                            } else {
                                saw_client_meta_spoof = true;
                            }
                        }
                    }
                } else if p.id == attack_c2s {
                    let mut pr = p.body.as_ref();
                    if read_varint(&mut pr).unwrap_or(-1) == 555 {
                        saw_attack = true;
                    }
                }
            }
        }
        assert!(saw_attack, "backend must receive translated 26.3 Attack(555) from 1.21.4 client");
        let _ = got_tcp_info_tx.send(saw_tcp_info);
        let _ = got_spoof_tx.send(saw_spoof);
        let _ = got_client_meta_tx.send(saw_client_meta);
        let _ = got_client_meta_spoof_tx.send(saw_client_meta_spoof);
    });

    // Start proxy pointing at mock 26.3 backend
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.forwarding_secret = Some(secret.into());
    cfg.forwarding_secret_file = None;
    cfg.player_info_forwarding_mode = ForwardingMode::Modern;
    cfg.servers
        .backends
        .insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.telemetry.tcp_info_enabled = true;
    cfg.telemetry.tcp_info_interval_ms = 100;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let cver = ProtocolVersion::V1_21_4;

    // Connect as a 1.21.4 (proto 769) client!
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());

    // Handshake (proto 769, Login)
    let mut hs = Vec::new();
    VarInt(769).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    // Login Hello
    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "ViaTester", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    // Receive Compression + LoginFinished (1.21.4 format: NO session_id!)
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client
        .write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();

    // Complete Configuration
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // In Play: attempt to spoof `beichen:tcp_info` AND `beichen:client_meta` (must be stripped by proxy!)
    let cp_c2s_769 = maps.play_c2s(cver, PlayServerbound::CustomPayload).unwrap();
    let mut spoof = Vec::new();
    write_str(&mut spoof, "beichen:tcp_info");
    spoof.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    client.write_packet(cp_c2s_769, &spoof).await.unwrap();

    let mut spoof_meta = Vec::new();
    write_str(&mut spoof_meta, CLIENT_META_CHANNEL);
    spoof_meta.extend_from_slice(&[0xBA, 0xAD, 0xF0, 0x0D]);
    client.write_packet(cp_c2s_769, &spoof_meta).await.unwrap();

    // Send 1.21.4 `Interact(entity=555, mode=ATTACK=1, sneaking=false)` -> must arrive at 26.3 backend as `Attack(555)`!
    let interact_769 = maps.play_c2s(cver, PlayServerbound::Interact).unwrap();
    let mut atk = Vec::new();
    write_varint(&mut atk, 555);
    write_varint(&mut atk, 1); // ATTACK
    false.encode(&mut atk);
    client.write_packet(interact_769, &atk).await.unwrap();

    backend_task.await.unwrap();
    let saw_tcp_info = got_tcp_info_rx.await.unwrap();
    let saw_spoof = got_spoof_rx.await.unwrap();
    let saw_client_meta = got_client_meta_rx.await.unwrap();
    let saw_client_meta_spoof = got_client_meta_spoof_rx.await.unwrap();
    assert!(!saw_spoof, "client-spoofed beichen:tcp_info must NEVER reach backend");
    assert!(
        !saw_client_meta_spoof,
        "client-spoofed beichen:client_meta must NEVER reach backend"
    );
    assert_eq!(
        saw_client_meta,
        Some(EdgeClientMeta {
            protocol_version: 769,
            is_bedrock: false,
            translator_kind: TRANSLATOR_KIND_BEICHEN_VIA,
        }),
        "backend must receive HMAC-signed beichen:client_meta for 1.21.4 translated client"
    );
    #[cfg(target_os = "linux")]
    assert!(saw_tcp_info, "real Linux kernel TCP_INFO must reach backend");

    // Verify spoof counter incremented
    assert!(
        proxy
            .state
            .metrics
            .spoofed_tcp_info_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 1
    );

    proxy.shutdown().await;
}

#[tokio::test]
async fn online_mode_rsa_aes_cfb8_and_mock_mojang_has_joined() {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::{Pkcs1v15Encrypt, RsaPublicKey};

    // 1. Start mock Mojang `hasJoined` HTTP server
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let mojang_uuid = Uuid::new_v4();
    let mojang_uuid_nodash = mojang_uuid.simple().to_string();

    let http_task = tokio::spawn(async move {
        let (mut sock, _) = http_listener.accept().await.unwrap();
        let mut req = [0u8; 1024];
        let _ = sock.read(&mut req).await;
        let body = serde_json::json!({
            "id": mojang_uuid_nodash,
            "name": "PremiumHen",
            "properties": [{
                "name": "textures",
                "value": "dGVzdA==",
                "signature": "c2ln"
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    // 2. Start proxy in online-mode pointing at mock Mojang server (no backend needed — check LoginFinished!)
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.online_mode = true;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.auth.mojang_session_url = format!("http://{http_addr}/hasJoined");
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.servers.backends.insert("dummy".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["dummy".into()];

    let proxy = RunningProxy::start(cfg, None).await.unwrap();

    // 3. Connect as a 26.3 client and perform full RSA-1024 + AES-128/CFB8 encrypted login!
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let maps = ViaMappings::global();
    let cver = ProtocolVersion::V26_3;

    let mut hs = Vec::new();
    VarInt(777).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "PremiumHen", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    // Expect EncryptionRequest (id 1)
    let enc_req = client.read_packet().await.unwrap().unwrap();
    assert_eq!(enc_req.id, maps.login_s2c(cver, LoginClientbound::Hello).unwrap());
    let mut r = enc_req.body.as_ref();
    let _server_id = mc_protocol::read_utf8(&mut r, 20).unwrap();
    let pk_len = read_varint(&mut r).unwrap() as usize;
    let pk_der = mc_protocol::take(&mut r, pk_len).unwrap();
    let tok_len = read_varint(&mut r).unwrap() as usize;
    let tok = mc_protocol::take(&mut r, tok_len).unwrap();

    let pub_key = RsaPublicKey::from_public_key_der(pk_der).unwrap();
    let shared_secret = [0xABu8; 16];
    let mut rng = rsa::rand_core::OsRng;
    let enc_secret = pub_key.encrypt(&mut rng, Pkcs1v15Encrypt, &shared_secret).unwrap();
    let enc_tok = pub_key.encrypt(&mut rng, Pkcs1v15Encrypt, tok).unwrap();

    let mut key_resp = Vec::new();
    write_varint(&mut key_resp, enc_secret.len() as i32);
    key_resp.extend_from_slice(&enc_secret);
    write_varint(&mut key_resp, enc_tok.len() as i32);
    key_resp.extend_from_slice(&enc_tok);
    client
        .write_packet(maps.login_c2s(cver, LoginServerbound::Key).unwrap(), &key_resp)
        .await
        .unwrap();

    // Enable client-side AES-128/CFB8 immediately after sending Key!
    client.enable_encryption(&shared_secret);

    // Must receive encrypted LoginCompression + encrypted LoginFinished with Mojang UUID & signed textures!
    let verified_uuid;
    let mut saw_textures = false;
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            let mut fr = p.body.as_ref();
            verified_uuid = Uuid::decode(&mut fr).unwrap();
            let name = mc_protocol::read_utf8(&mut fr, 16).unwrap();
            assert_eq!(name, "PremiumHen");
            let nprops = read_varint(&mut fr).unwrap();
            for _ in 0..nprops {
                let pn = read_str(&mut fr).unwrap();
                let _pv = read_str(&mut fr).unwrap();
                if bool::decode(&mut fr).unwrap() {
                    let _sig = read_str(&mut fr).unwrap();
                }
                if pn == "textures" {
                    saw_textures = true;
                }
            }
            break;
        }
    }
    assert_eq!(verified_uuid, mojang_uuid);
    assert!(saw_textures);
    let _ = PlayClientbound::Login;

    http_task.await.unwrap();
    proxy.shutdown().await;
}

#[test]
fn parses_production_deploy_beichenmc_proxy_toml() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg_path = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("deploy/proxy/beichenmc-proxy.toml");
    assert!(cfg_path.exists(), "missing {}", cfg_path.display());
    // [CB-H2]: missing forwarding.secret under modern forwarding must fail closed!
    assert!(
        ProxyConfig::load(&cfg_path).is_err(),
        "deploy beichenmc-proxy.toml without forwarding.secret must fail closed"
    );
    let tmp = tempfile::tempdir().unwrap();
    let staged_cfg = tmp.path().join("beichenmc-proxy.toml");
    std::fs::copy(&cfg_path, &staged_cfg).unwrap();
    std::fs::write(tmp.path().join("forwarding.secret"), "0123456789abcdef0123456789abcdef").unwrap();

    let cfg = ProxyConfig::load(&staged_cfg).expect("beichenmc-proxy.toml with valid secret must parse cleanly");
    assert!(cfg.bans.enabled);
    assert!(cfg.bans.lockdown_on_error);
    assert!(cfg.bans.warn_actions.contains_key(&3));
    assert!(cfg.luckperms.sync_player_on_join);
    assert_eq!(cfg.luckperms.redis_channel, "luckperms:update");
    assert_eq!(cfg.auth.floodgate_policy, beichen_auth::FloodgatePolicy::RequireAuth);
    assert_eq!(cfg.via.min_protocol, 763);
    assert_eq!(cfg.via.max_protocol, 778);
}

#[tokio::test]
async fn local_server_icon_png_favicon_and_login_ratelimit_and_transfer_intent() {
    // 1. Write a minimal valid PNG header file into a temporary directory alongside a config path
    let tmp_dir = std::env::temp_dir().join(format!("beichen_proxy_test_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    // Minimal 1x1 PNG bytes (valid PNG signature + IHDR/IDAT/IEND)
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
        0x1F, 0x15, 0xC4, 0x89,
    ];
    std::fs::write(tmp_dir.join("server-icon.png"), png_bytes).unwrap();
    let cfg_path = tmp_dir.join("proxy.toml");

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["main".into()];
    cfg.antibot.enabled = false;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.advanced.accepts_transfers = false;
    cfg.advanced.login_ratelimit = 2_000;

    let proxy = RunningProxy::start(cfg, Some(cfg_path)).await.unwrap();
    let addr = proxy.local_addr;

    // 2. Verify Status ping serves `data:image/png;base64,...` from local `server-icon.png`
    {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(5), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(1).encode(&mut hs);
        conn.write_packet(0, &hs).await.unwrap();
        conn.write_packet(0, &[]).await.unwrap();
        let resp = conn.read_packet().await.unwrap().unwrap();
        let mut r = resp.body.as_ref();
        let val: serde_json::Value =
            serde_json::from_str(&mc_protocol::read_utf8(&mut r, 32767).unwrap()).unwrap();
        let fav = val["favicon"].as_str().expect("favicon must be present in status JSON");
        assert!(fav.starts_with("data:image/png;base64,"), "got {fav}");
    }

    // 3. Verify Transfer intent (`next_state = 3`) is rejected when `accepts_transfers = false`
    {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(5), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(3).encode(&mut hs); // Transfer intent!
        conn.write_packet(0, &hs).await.unwrap();
        let disc = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(disc.id, 0);
        let mut r = disc.body.as_ref();
        let txt = mc_protocol::read_utf8(&mut r, 32767).unwrap();
        assert!(txt.contains("transfer"), "expected transfer rejection, got: {txt}");
    }

    // 4. Verify `advanced.login-ratelimit` allows first login attempt and blocks immediate 2nd attempt
    {
        // First login consumes the rate-limit slot
        let s1 = TcpStream::connect(addr).await.unwrap();
        let mut c1 = McConn::new(s1, Duration::from_secs(5), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        c1.write_packet(0, &hs).await.unwrap();
        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, "RateTest1", 16);
        Uuid::nil().encode(&mut hello);
        c1.write_packet(0, &hello).await.unwrap();
        // Wait for LoginCompression or LoginFinished (confirms it passed login-ratelimit!)
        let p = c1.read_packet().await.unwrap().unwrap();
        assert_ne!(p.id, 0, "first login should not be disconnected by rate limit");

        // Second immediate login from same IP must be rejected with LoginCooldown!
        let s2 = TcpStream::connect(addr).await.unwrap();
        let mut c2 = McConn::new(s2, Duration::from_secs(5), PacketLimiter::unlimited());
        c2.write_packet(0, &hs).await.unwrap();
        let disc = c2.read_packet().await.unwrap().unwrap();
        assert_eq!(disc.id, 0, "second immediate login must get LoginDisconnect");
        let mut r = disc.body.as_ref();
        let txt = mc_protocol::read_utf8(&mut r, 32767).unwrap();
        assert!(
            txt.contains("too fast") || txt.contains("wait") || txt.contains("rápido"),
            "expected cooldown message, got: {txt}"
        );
    }

    proxy.shutdown().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn login_ban_gate_blocks_banned_player_and_allows_after_unban() {
    use beichen_bans::PunishmentType;

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["main".into()];
    cfg.antibot.enabled = false;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.bans.enabled = true;
    cfg.bans.database = "memory".into();

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let addr = proxy.local_addr;

    // Issue a ban for "BannedBob"
    let bob_uuid = beichen_proxy::crypto::offline_uuid("BannedBob");
    proxy
        .state
        .bans
        .punish(
            "BannedBob",
            &bob_uuid.simple().to_string(),
            "Console",
            PunishmentType::Ban,
            None,
            "KillAura detected",
            None,
            true,
        )
        .await
        .unwrap();

    // Connect as BannedBob -> must get LoginDisconnect with ban reason!
    {
        let s = TcpStream::connect(addr).await.unwrap();
        let mut c = McConn::new(s, Duration::from_secs(5), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        c.write_packet(0, &hs).await.unwrap();
        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, "BannedBob", 16);
        Uuid::nil().encode(&mut hello);
        c.write_packet(0, &hello).await.unwrap();

        let disc = c.read_packet().await.unwrap().unwrap();
        assert_eq!(disc.id, 0);
        let mut r = disc.body.as_ref();
        let txt = mc_protocol::read_utf8(&mut r, 32767).unwrap();
        assert!(txt.contains("KillAura detected"), "ban screen missing reason: {txt}");
        assert!(txt.contains("Console"), "ban screen missing operator: {txt}");
    }
    assert_eq!(
        proxy
            .state
            .metrics
            .bans_login_blocked
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // Unban BannedBob -> must pass login gate now!
    assert_eq!(proxy.state.bans.unban("BannedBob", Some(bob_uuid)).await.unwrap(), 1);
    {
        let s = TcpStream::connect(addr).await.unwrap();
        let mut c = McConn::new(s, Duration::from_secs(5), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        c.write_packet(0, &hs).await.unwrap();
        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, "BannedBob", 16);
        Uuid::nil().encode(&mut hello);
        c.write_packet(0, &hello).await.unwrap();

        let p = c.read_packet().await.unwrap().unwrap();
        assert_ne!(p.id, 0, "unbanned player should pass login gate");
    }

    proxy.shutdown().await;
}

#[tokio::test]
async fn resource_pack_pop_sent_before_start_configuration_on_switch_and_redis_lp_subscribes() {
    let maps = ViaMappings::try_global().unwrap_or_else(|_| ViaMappings::init_native_26_3_fallback());
    let ver = ProtocolVersion::V26_3;

    // 1. Mock Redis server to verify LuckPerms RESP2 AUTH + SUBSCRIBE!
    let redis_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redis_addr = redis_listener.local_addr().unwrap();
    let (redis_sub_tx, redis_sub_rx) = tokio::sync::oneshot::channel::<String>();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = redis_listener.accept().await {
            let mut buf = [0u8; 512];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = redis_sub_tx.send(req);
            // Send a RESP2 pub/sub message frame and keep open briefly
            let _ = sock.write_all(b"*3\r\n$7\r\nmessage\r\n$16\r\nluckperms:update\r\n$4\r\nping\r\n").await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // 2. Mock backend A (pushes a ResourcePackPush in Play!) and backend B (switch target)
    let b1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b1_addr = b1.local_addr().unwrap();
    let b2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b2_addr = b2.local_addr().unwrap();

    let spawn_mock_backend = |listener: TcpListener, push_pack: bool| {
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
            let maps = ViaMappings::global();
            let bver = ProtocolVersion::V26_3;
            let _hs = conn.read_packet().await.unwrap().unwrap();
            let _hello = conn.read_packet().await.unwrap().unwrap();
            let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
            let mut fin = Vec::new();
            Uuid::nil().encode(&mut fin);
            write_str(&mut fin, "PackTester");
            write_varint(&mut fin, 0);
            Uuid::new_v4().encode(&mut fin);
            conn.write_packet(fin_id, &fin).await.unwrap();
            let _ack = conn.read_packet().await.unwrap().unwrap();
            let cfin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
            conn.write_packet(cfin_s2c, &[]).await.unwrap();
            let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
            loop {
                let p = conn.read_packet().await.unwrap().unwrap();
                if p.id == cfin_c2s {
                    break;
                }
            }
            if push_pack {
                let push_id = maps.play_s2c(bver, PlayClientbound::ResourcePackPush).unwrap();
                let mut rp = Vec::new();
                Uuid::new_v4().encode(&mut rp);
                write_str(&mut rp, "https://example.invalid/pack.zip");
                write_str(&mut rp, "0000000000000000000000000000000000000000");
                false.encode(&mut rp);
                false.encode(&mut rp);
                conn.write_packet(push_id, &rp).await.unwrap();
            }
            // Keep open until client switches away
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.read_packet()).await;
        })
    };
    let h1 = spawn_mock_backend(b1, true);
    let h2 = spawn_mock_backend(b2, false);

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers.backends.insert("srv1".into(), b1_addr.to_string());
    cfg.servers.backends.insert("srv2".into(), b2_addr.to_string());
    cfg.servers.try_order = vec!["srv1".into(), "srv2".into()];
    cfg.via.backend_protocols.insert("srv1".into(), 777);
    cfg.via.backend_protocols.insert("srv2".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.luckperms.redis_url = Some(format!("redis://:secretpw@{redis_addr}"));
    cfg.luckperms.redis_channel = "luckperms:update".into();

    let proxy = RunningProxy::start(cfg, None).await.unwrap();

    // Verify Redis subscriber sent AUTH + SUBSCRIBE!
    let redis_req = tokio::time::timeout(Duration::from_secs(3), redis_sub_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(redis_req.contains("AUTH"), "missing Redis AUTH: {redis_req}");
    assert!(
        redis_req.contains("SUBSCRIBE") && redis_req.contains("luckperms:update"),
        "missing Redis SUBSCRIBE: {redis_req}"
    );

    // Connect 26.3 client -> enter srv1 -> receive ResourcePackPush -> run `/server srv2` -> must receive ResourcePackPop(None) BEFORE StartConfiguration!
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(777).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "PackTester", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client
        .write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();

    let cfin_s2c = maps.config_s2c(ver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(ver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Receive ResourcePackPush from srv1
    let push_id = maps.play_s2c(ver, PlayClientbound::ResourcePackPush).unwrap();
    let pop_id = maps.play_s2c(ver, PlayClientbound::ResourcePackPop).unwrap();
    let start_cfg_id = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();

    let p = client.read_packet().await.unwrap().unwrap();
    assert_eq!(p.id, push_id, "expected ResourcePackPush from srv1");

    // Issue `/server srv2`
    let cmd_id = maps.play_c2s(ver, PlayServerbound::ChatCommand).unwrap();
    let mut cb = Vec::new();
    write_str(&mut cb, "server srv2");
    client.write_packet(cmd_id, &cb).await.unwrap();

    let mut saw_pop_all = false;
    let mut saw_start_cfg = false;
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == pop_id {
            assert_eq!(p.body.as_ref(), &[0u8], "ResourcePackPop must pop all packs (None)");
            assert!(!saw_start_cfg, "ResourcePackPop must arrive BEFORE StartConfiguration");
            saw_pop_all = true;
        } else if p.id == start_cfg_id {
            saw_start_cfg = true;
            break;
        }
    }
    assert!(saw_pop_all && saw_start_cfg);

    // Acknowledge Configuration and finish switching to srv2!
    let cfg_ack = maps.play_c2s(ver, PlayServerbound::ConfigurationAcknowledged).unwrap();
    client.write_packet(cfg_ack, &[]).await.unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    let _ = h1.await;
    let _ = h2.await;
    proxy.shutdown().await;
}

#[tokio::test]
async fn strip_chat_signing_and_login_cookie_relay_and_bungee_forward_e2e() {
    let _via_maps = require_via_mappings!();
    use beichen_via::wire::{read_bool, read_i64, write_bool, write_nbt};
    use mc_nbt::Tag;

    let maps = ViaMappings::global();
    let cver = ProtocolVersion::V1_21_4;
    let bver = ProtocolVersion::V26_3;

    // Mock 26.3 Paper-like backend:
    // 1. Sends Login CookieRequest("beichen:tok") and asserts client's CookieResponse("abc")!
    // 2. Sends Login (enforces_secure_chat = true) + signed PlayerChat -> asserts ChatAck(1)!
    // 3. Asserts C2S ChatSessionUpdate is dropped, Chat arrives unsigned, ChatCommandSigned arrives as ChatCommand!
    // 4. Sends BungeeCord `ServerIP` + `ForwardToPlayer` and verifies both replies!
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let backend_task = tokio::spawn(async move {
        let (stream, _) = backend_listener.accept().await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let maps = ViaMappings::global();

        let _hs = conn.read_packet().await.unwrap().unwrap();
        let _hello = conn.read_packet().await.unwrap().unwrap();

        // 1. Login-phase CookieRequest -> CookieResponse relay!
        let lcreq = maps.login_s2c(bver, LoginClientbound::CookieRequest).unwrap();
        let mut creq_body = Vec::new();
        write_str(&mut creq_body, "beichen:tok");
        conn.write_packet(lcreq, &creq_body).await.unwrap();

        let lcresp = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(lcresp.id, maps.login_c2s(bver, LoginServerbound::CookieResponse).unwrap());
        let mut cr = lcresp.body.as_ref();
        assert_eq!(read_str(&mut cr).unwrap(), "beichen:tok");
        assert!(read_bool(&mut cr).unwrap());
        let cdata_len = read_varint(&mut cr).unwrap() as usize;
        assert_eq!(&cr[..cdata_len], b"cookie123");

        // Finish Login & Configuration
        let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
        let mut fin = Vec::new();
        Uuid::nil().encode(&mut fin);
        write_str(&mut fin, "ChatStripper");
        write_varint(&mut fin, 0);
        Uuid::new_v4().encode(&mut fin);
        conn.write_packet(fin_id, &fin).await.unwrap();
        let _ack = conn.read_packet().await.unwrap().unwrap();
        conn.write_packet(maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap(), &[]).await.unwrap();
        let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == cfin_c2s { break; }
        }

        // 2. Send Play Login with enforces_secure_chat = true!
        let mut login = Vec::new();
        1i32.encode(&mut login); // eid
        false.encode(&mut login); // hardcore
        write_varint(&mut login, 1);
        write_str(&mut login, "minecraft:overworld");
        write_varint(&mut login, 20);
        write_varint(&mut login, 4);
        write_varint(&mut login, 4);
        false.encode(&mut login);
        true.encode(&mut login);
        false.encode(&mut login);
        write_varint(&mut login, 0); // dim type
        write_str(&mut login, "minecraft:overworld");
        0i64.encode(&mut login);
        write_varint(&mut login, 0); // survival
        write_varint(&mut login, 0); // prev none
        false.encode(&mut login);
        false.encode(&mut login);
        false.encode(&mut login);
        write_varint(&mut login, 0);
        write_varint(&mut login, 63);
        false.encode(&mut login); // online_mode (26.2+)
        true.encode(&mut login); // enforces_secure_chat = TRUE!
        conn.write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login).await.unwrap();

        // 3. Send signed PlayerChat -> expect immediate ChatAck(1) back from proxy!
        let mut pchat = Vec::new();
        write_varint(&mut pchat, 1); // global_index (26.3)
        Uuid::new_v4().encode(&mut pchat);
        write_varint(&mut pchat, 0);
        write_bool(&mut pchat, true);
        pchat.extend_from_slice(&[0x55u8; 256]);
        write_str(&mut pchat, "SignedMsgFromPaper");
        1000i64.encode(&mut pchat);
        2000i64.encode(&mut pchat);
        write_varint(&mut pchat, 0); // last_seen
        write_bool(&mut pchat, false); // no unsigned_content
        write_varint(&mut pchat, 0); // PassThrough
        write_varint(&mut pchat, 1); // chat_type ref 0
        write_nbt(&mut pchat, &Tag::String("PaperPlayer".into()));
        write_bool(&mut pchat, false);
        conn.write_packet(maps.play_s2c(bver, PlayClientbound::PlayerChat).unwrap(), &pchat).await.unwrap();

        // 4. Send BungeeCord `ServerIP` and `ForwardToPlayer` (self) to verify full BungeeCord subchannels!
        let cp_s2c = maps.play_s2c(bver, PlayClientbound::CustomPayload).unwrap();
        let write_jutf = |out: &mut Vec<u8>, s: &str| {
            out.extend_from_slice(&(s.len() as u16).to_be_bytes());
            out.extend_from_slice(s.as_bytes());
        };
        let mut sip_body = Vec::new();
        write_str(&mut sip_body, "bungeecord:main");
        write_jutf(&mut sip_body, "ServerIP");
        write_jutf(&mut sip_body, "main");
        conn.write_packet(cp_s2c, &sip_body).await.unwrap();

        let mut fwd_body = Vec::new();
        write_str(&mut fwd_body, "bungeecord:main");
        write_jutf(&mut fwd_body, "ForwardToPlayer");
        write_jutf(&mut fwd_body, "ChatStripper");
        write_jutf(&mut fwd_body, "CustomSync");
        fwd_body.extend_from_slice(&4u16.to_be_bytes());
        fwd_body.extend_from_slice(b"PING");
        conn.write_packet(cp_s2c, &fwd_body).await.unwrap();

        // 5. Verify incoming packets on backend:
        let id_ack = maps.play_c2s(bver, PlayServerbound::ChatAck).unwrap();
        let id_sess = maps.play_c2s(bver, PlayServerbound::ChatSessionUpdate).unwrap();
        let id_chat = maps.play_c2s(bver, PlayServerbound::Chat).unwrap();
        let id_cmd = maps.play_c2s(bver, PlayServerbound::ChatCommand).unwrap();
        let id_scmd = maps.play_c2s(bver, PlayServerbound::ChatCommandSigned).unwrap();
        let id_cp = maps.play_c2s(bver, PlayServerbound::CustomPayload).unwrap();

        let mut saw_ack = false;
        let mut saw_unsigned_chat = false;
        let mut saw_unsigned_cmd = false;
        let mut saw_server_ip = false;
        let mut saw_fwd_payload = false;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline
            && !(saw_ack && saw_unsigned_chat && saw_unsigned_cmd && saw_server_ip && saw_fwd_payload)
        {
            if let Ok(Ok(Some(p))) = tokio::time::timeout(Duration::from_millis(400), conn.read_packet()).await {
                assert_ne!(p.id, id_sess, "ChatSessionUpdate must be dropped when strip_chat_signing=true");
                assert_ne!(p.id, id_scmd, "ChatCommandSigned must be downgraded to ChatCommand");
                if p.id == id_ack {
                    let mut r = p.body.as_ref();
                    assert_eq!(read_varint(&mut r).unwrap(), 1);
                    saw_ack = true;
                } else if p.id == id_chat {
                    let mut r = p.body.as_ref();
                    assert_eq!(read_str(&mut r).unwrap(), "hello unsigned");
                    let _ts = read_i64(&mut r).unwrap();
                    assert_eq!(read_i64(&mut r).unwrap(), 0, "salt must be zeroed");
                    assert!(!read_bool(&mut r).unwrap(), "signature must be stripped");
                    assert_eq!(read_varint(&mut r).unwrap(), 0, "offset must be zeroed");
                    assert_eq!(r, &[0, 0, 0, 0]);
                    saw_unsigned_chat = true;
                } else if p.id == id_cmd {
                    let mut r = p.body.as_ref();
                    assert_eq!(read_str(&mut r).unwrap(), "say hello from signed cmd");
                    saw_unsigned_cmd = true;
                } else if p.id == id_cp {
                    let mut r = p.body.as_ref();
                    if let Ok(ch) = read_str(&mut r) && ch == "bungeecord:main" && r.len() >= 2 {
                        let slen = u16::from_be_bytes([r[0], r[1]]) as usize;
                        let sub = std::str::from_utf8(&r[2..2 + slen]).unwrap_or("");
                        if sub == "ServerIP" {
                            saw_server_ip = true;
                        } else if sub == "CustomSync" && r.ends_with(b"PING") {
                            saw_fwd_payload = true;
                        }
                    }
                }
            }
        }
        assert!(saw_ack, "missing backend ChatAck(1)");
        assert!(saw_unsigned_chat, "missing stripped unsigned Chat");
        assert!(saw_unsigned_cmd, "missing downgraded unsigned ChatCommand");
        assert!(saw_server_ip, "missing BungeeCord ServerIP reply");
        assert!(saw_fwd_payload, "missing BungeeCord ForwardToPlayer payload");
        let _ = done_tx.send(());
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.advanced.strip_chat_signing = true;
    cfg.advanced.compression_level = 6;
    cfg.telemetry.tcp_info_enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();

    // Connect 1.21.4 client (tests cross-version + strip-chat-signing + Login Cookie relay!)
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(769).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "ChatStripper", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client.write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[]).await.unwrap();

    // During Configuration, answer the relayed Login CookieRequest AND FinishConfiguration!
    let c_creq = maps.config_s2c(cver, ConfigClientbound::CookieRequest).unwrap();
    let c_cresp = maps.config_c2s(cver, ConfigServerbound::CookieResponse).unwrap();
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    let mut answered_cookie = false;
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == c_creq {
            let mut r = p.body.as_ref();
            assert_eq!(read_str(&mut r).unwrap(), "beichen:tok");
            let mut resp = Vec::new();
            write_str(&mut resp, "beichen:tok");
            write_bool(&mut resp, true);
            write_varint(&mut resp, 9);
            resp.extend_from_slice(b"cookie123");
            client.write_packet(c_cresp, &resp).await.unwrap();
            answered_cookie = true;
        } else if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }
    assert!(answered_cookie, "client must receive relayed Login CookieRequest during Configuration");

    // In Play: expect Login with enforces_secure_chat == false AND DisguisedChat (NOT PlayerChat)!
    let c_login = maps.play_s2c(cver, PlayClientbound::Login).unwrap();
    let c_disguised = maps.play_s2c(cver, PlayClientbound::DisguisedChat).unwrap();
    let c_pchat = maps.play_s2c(cver, PlayClientbound::PlayerChat).unwrap();
    let mut saw_login = false;
    let mut saw_disguised = false;
    while !(saw_login && saw_disguised) {
        let p = client.read_packet().await.unwrap().unwrap();
        assert_ne!(p.id, c_pchat, "PlayerChat must be rewritten to DisguisedChat");
        if p.id == c_login {
            assert_eq!(p.body.last().copied(), Some(0), "Login enforces_secure_chat must be forced false");
            saw_login = true;
        } else if p.id == c_disguised {
            let mut r = p.body.as_ref();
            let msg = mc_nbt::read_network(&mut r).unwrap();
            assert_eq!(msg, Tag::String("SignedMsgFromPaper".into()));
            saw_disguised = true;
        }
    }

    // Send ChatSessionUpdate (dropped), signed Chat (stripped), and ChatCommandSigned (downgraded to ChatCommand)!
    client.write_packet(maps.play_c2s(cver, PlayServerbound::ChatSessionUpdate).unwrap(), &[0u8; 16]).await.unwrap();

    let mut chat_body = Vec::new();
    write_str(&mut chat_body, "hello unsigned");
    12345i64.encode(&mut chat_body);
    99999i64.encode(&mut chat_body);
    write_bool(&mut chat_body, true);
    chat_body.extend_from_slice(&[0xEEu8; 256]);
    write_varint(&mut chat_body, 5);
    chat_body.extend_from_slice(&[0x01, 0x02, 0x03]); // 1.21.4 has no checksum byte
    client.write_packet(maps.play_c2s(cver, PlayServerbound::Chat).unwrap(), &chat_body).await.unwrap();

    let mut scmd_body = Vec::new();
    write_str(&mut scmd_body, "say hello from signed cmd");
    12345i64.encode(&mut scmd_body);
    0i64.encode(&mut scmd_body);
    write_varint(&mut scmd_body, 0);
    write_varint(&mut scmd_body, 0);
    scmd_body.extend_from_slice(&[0, 0, 0]);
    client.write_packet(maps.play_c2s(cver, PlayServerbound::ChatCommandSigned).unwrap(), &scmd_body).await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), done_rx).await.unwrap().unwrap();
    backend_task.await.unwrap();
    proxy.shutdown().await;
}

#[tokio::test]
async fn haproxy_v2_local_healthchecks_bypass_antibot_rate_limit() {
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["main".into()];
    cfg.advanced.haproxy_protocol = true;
    cfg.advanced.haproxy_trusted_proxies = vec!["127.0.0.1/32".into()];
    cfg.antibot.enabled = true;
    cfg.antibot.connections_per_ip_per_minute = 2; // Very low cap!

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let addr = proxy.local_addr;

    // Fire 8 HAProxy v2 LOCAL health checks (`check-send-proxy`) -> must NOT trip anti-bot!
    let mut v2_local = Vec::with_capacity(16);
    v2_local.extend_from_slice(b"\r\n\r\n\0\r\nQUIT\n");
    v2_local.push(0x20); // v2 LOCAL
    v2_local.push(0x00); // UNSPEC
    v2_local.extend_from_slice(&0u16.to_be_bytes());

    for _ in 0..8 {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(&v2_local).await.unwrap();
        let _ = s.shutdown().await;
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        proxy.state.firewall.rejected_total(),
        0,
        "HAProxy v2 LOCAL health checks must never trigger anti-bot rate limits"
    );

    // Real proxied Status ping right after must succeed!
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut v2_proxy = Vec::new();
    v2_proxy.extend_from_slice(b"\r\n\r\n\0\r\nQUIT\n");
    v2_proxy.push(0x21); // v2 PROXY
    v2_proxy.push(0x11); // IPv4 TCP
    v2_proxy.extend_from_slice(&12u16.to_be_bytes());
    v2_proxy.extend_from_slice(&[203, 0, 113, 9]);
    v2_proxy.extend_from_slice(&[127, 0, 0, 1]);
    v2_proxy.extend_from_slice(&50000u16.to_be_bytes());
    v2_proxy.extend_from_slice(&25565u16.to_be_bytes());
    s.write_all(&v2_proxy).await.unwrap();

    let mut conn = McConn::new(s, Duration::from_secs(5), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(777).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "play.beichen.test", 255);
    25565u16.encode(&mut hs);
    VarInt(1).encode(&mut hs);
    conn.write_packet(0, &hs).await.unwrap();
    conn.write_packet(0, &[]).await.unwrap();
    let resp = conn.read_packet().await.unwrap().unwrap();
    assert_eq!(resp.id, 0);

    proxy.shutdown().await;
}

#[tokio::test]
async fn authme_welcome_messages_render_nbt_and_send_once_per_session() {
    use beichen_via::wire::write_nbt;
    use mc_nbt::Tag;
    use mc_protocol::text::{Text, TextColor};

    let maps = ViaMappings::try_global().unwrap_or_else(|_| ViaMappings::init_native_26_3_fallback());
    let ver = ProtocolVersion::V26_3;

    let spawn_mock_backend = |marker: &'static str| async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
            let maps = ViaMappings::global();
            let bver = ProtocolVersion::V26_3;

            let _hs = conn.read_packet().await.unwrap().unwrap();
            let _hello = conn.read_packet().await.unwrap().unwrap();

            let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
            let mut fin = Vec::new();
            Uuid::nil().encode(&mut fin);
            write_str(&mut fin, "WelcomeHero");
            write_varint(&mut fin, 0);
            Uuid::new_v4().encode(&mut fin);
            conn.write_packet(fin_id, &fin).await.unwrap();

            let _ack = conn.read_packet().await.unwrap().unwrap();
            conn.write_packet(
                maps.config_s2c(bver, ConfigClientbound::FinishConfiguration)
                    .unwrap(),
                &[],
            )
            .await
            .unwrap();
            let cfin_c2s = maps
                .config_c2s(bver, ConfigServerbound::FinishConfiguration)
                .unwrap();
            loop {
                let p = conn.read_packet().await.unwrap().unwrap();
                if p.id == cfin_c2s {
                    break;
                }
            }

            // Send Play Login (with enforces_secure_chat = true to exercise strip_chat_signing passthrough!)
            let mut login = Vec::new();
            1i32.encode(&mut login);
            false.encode(&mut login);
            write_varint(&mut login, 1);
            write_str(&mut login, "minecraft:overworld");
            write_varint(&mut login, 20);
            write_varint(&mut login, 4);
            write_varint(&mut login, 4);
            false.encode(&mut login);
            true.encode(&mut login);
            false.encode(&mut login);
            write_varint(&mut login, 0);
            write_str(&mut login, "minecraft:overworld");
            0i64.encode(&mut login);
            write_varint(&mut login, 0);
            write_varint(&mut login, 0);
            false.encode(&mut login);
            false.encode(&mut login);
            false.encode(&mut login);
            write_varint(&mut login, 0);
            write_varint(&mut login, 63);
            false.encode(&mut login);
            true.encode(&mut login);
            conn.write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login)
                .await
                .unwrap();

            // Send a marker SystemChat after Login so the client knows all post-login packets arrived
            let mut schat = Vec::new();
            write_nbt(&mut schat, &Tag::String(marker.to_owned()));
            false.encode(&mut schat);
            conn.write_packet(
                maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap(),
                &schat,
            )
            .await
            .unwrap();

            // Hold socket open until proxy switches or disconnects
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.read_packet()).await;
        });
        (addr, handle)
    };

    let (b1_addr, b1_task) = spawn_mock_backend("MARKER_LOBBY1").await;
    let (b2_addr, b2_task) = spawn_mock_backend("MARKER_LOBBY2").await;

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers.backends.insert("lobby1".into(), b1_addr.to_string());
    cfg.servers.backends.insert("lobby2".into(), b2_addr.to_string());
    cfg.servers.try_order = vec!["lobby1".into(), "lobby2".into()];
    cfg.via.backend_protocols.insert("lobby1".into(), 777);
    cfg.via.backend_protocols.insert("lobby2".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.auth.welcome_messages = vec![
        "&e&l¡Bienvenido a &6&lBEICHENMC&e&l, &f{PLAYER}&e&l!".to_owned(),
        "&7➤ Web: &bplay.example.com  &8|  &7Discord: &9discord.example.com ({SERVER})".to_owned(),
    ];
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.advanced.strip_chat_signing = true;
    cfg.telemetry.tcp_info_enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();

    // Connect 26.3 client
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(777).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "WelcomeHero", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client
        .write_packet(
            maps.login_c2s(ver, LoginServerbound::LoginAcknowledged)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();

    // Finish Configuration on lobby1
    let cfin_s2c = maps.config_s2c(ver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(ver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Receive Play Login + 2 formatted welcome SystemChat lines + MARKER_LOBBY1!
    let c_login = maps.play_s2c(ver, PlayClientbound::Login).unwrap();
    let c_schat = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();
    let mut saw_login = false;
    let mut chats: Vec<Text> = Vec::new();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == c_login {
            assert_eq!(p.body.last().copied(), Some(0));
            saw_login = true;
        } else if p.id == c_schat {
            let mut r = p.body.as_ref();
            let tag = mc_nbt::read_network(&mut r).unwrap();
            let txt = Text::from_nbt(&tag).unwrap();
            let plain = txt.to_plain();
            chats.push(txt);
            if plain == "MARKER_LOBBY1" {
                break;
            }
        }
    }
    assert!(saw_login);
    assert_eq!(chats.len(), 3, "expected 2 welcome lines + MARKER_LOBBY1, got {chats:?}");
    assert_eq!(chats[0].to_plain(), "¡Bienvenido a BEICHENMC, WelcomeHero!");
    assert_eq!(chats[0].extra[0].style.color, TextColor::named("yellow"));
    assert_eq!(chats[0].extra[0].style.bold, Some(true));
    assert_eq!(chats[0].extra[1].style.color, TextColor::named("gold"));
    assert_eq!(chats[0].extra[3].style.color, TextColor::named("white"));
    assert_eq!(chats[0].extra[3].style.bold, None);
    assert_eq!(
        chats[1].to_plain(),
        "➤ Web: play.example.com  |  Discord: discord.example.com (lobby1)"
    );

    // Switch to lobby2 via `/server lobby2` and confirm welcome messages do NOT fire a second time!
    let mut cmd_body = Vec::new();
    write_str(&mut cmd_body, "server lobby2");
    client
        .write_packet(maps.play_c2s(ver, PlayServerbound::ChatCommand).unwrap(), &cmd_body)
        .await
        .unwrap();

    let start_cfg = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();
    let ack_cfg = maps
        .play_c2s(ver, PlayServerbound::ConfigurationAcknowledged)
        .unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == start_cfg {
            client.write_packet(ack_cfg, &[]).await.unwrap();
            break;
        }
    }
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    let mut lobby2_chats: Vec<String> = Vec::new();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == c_schat {
            let mut r = p.body.as_ref();
            let tag = mc_nbt::read_network(&mut r).unwrap();
            let plain = Text::from_nbt(&tag).unwrap().to_plain();
            lobby2_chats.push(plain.clone());
            if plain == "MARKER_LOBBY2" {
                break;
            }
        }
    }
    assert_eq!(
        lobby2_chats,
        vec!["MARKER_LOBBY2"],
        "welcome-messages must NOT duplicate on /server switch!"
    );

    drop(client);
    let _ = b1_task.await;
    let _ = b2_task.await;
    proxy.shutdown().await;
}

#[tokio::test]
async fn authme_limbo_bossbar_blindness_bruteforce_totp_enroll_and_alt_alerts_e2e() {
    let _via_maps = require_via_mappings!();
    use beichen_via::wire::write_nbt;
    use mc_nbt::Tag;
    use mc_protocol::packets::play_clientbound_ui::{
        BossBarColor, BossBarOverlay, BossEvent, BossEventOperation,
    };
    use mc_protocol::text::Text;

    let maps = ViaMappings::global();

    // Mock 26.3 backend that accepts multiple clients sequentially and sends Login + stays open
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;
        while let Ok((stream, _)) = backend_listener.accept().await {
            tokio::spawn(async move {
                let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
                let Ok(Some(_hs)) = conn.read_packet().await else { return };
                let Ok(Some(hello)) = conn.read_packet().await else { return };
                let mut hr = hello.body.as_ref();
                let name = read_str(&mut hr).unwrap_or_else(|_| "Player".into());

                let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
                let mut fin = Vec::new();
                Uuid::nil().encode(&mut fin);
                write_str(&mut fin, &name);
                write_varint(&mut fin, 0);
                Uuid::new_v4().encode(&mut fin);
                if conn.write_packet(fin_id, &fin).await.is_err() { return; }

                let Ok(Some(_ack)) = conn.read_packet().await else { return };
                let _ = conn
                    .write_packet(
                        maps.config_s2c(bver, ConfigClientbound::FinishConfiguration)
                            .unwrap(),
                        &[],
                    )
                    .await;
                let cfin_c2s = maps
                    .config_c2s(bver, ConfigServerbound::FinishConfiguration)
                    .unwrap();
                while let Ok(Some(p)) = conn.read_packet().await {
                    if p.id == cfin_c2s {
                        break;
                    }
                }

                let mut login = Vec::new();
                1i32.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 1);
                write_str(&mut login, "minecraft:overworld");
                write_varint(&mut login, 20);
                write_varint(&mut login, 4);
                write_varint(&mut login, 4);
                false.encode(&mut login);
                true.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_str(&mut login, "minecraft:overworld");
                0i64.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 0);
                false.encode(&mut login);
                false.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 63);
                false.encode(&mut login);
                false.encode(&mut login);
                let _ = conn
                    .write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login)
                    .await;

                let mut schat = Vec::new();
                write_nbt(&mut schat, &Tag::String(format!("BACKEND_READY:{name}")));
                false.encode(&mut schat);
                let _ = conn
                    .write_packet(
                        maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap(),
                        &schat,
                    )
                    .await;

                // Keep socket alive until test disconnects
                while let Ok(Some(_)) = conn.read_packet().await {}
            });
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = "memory".into();
    cfg.auth.limbo_bossbar_enabled = true;
    cfg.auth.limbo_blindness = true;
    cfg.auth.bruteforce_max_attempts = 2;
    cfg.auth.bruteforce_tempban_secs = 300;
    cfg.auth.bruteforce_persist_to_bans = true;
    cfg.auth.allow_restricted_users = true;
    cfg.auth
        .restricted_users
        .insert("RestrictedBoss".into(), vec!["10.99.0.0/24".into()]);
    cfg.auth.require_totp_for_permission = Some("beichen.auth.require_totp".into());
    cfg.auth.display_other_accounts = true;
    cfg.auth.display_other_accounts_threshold = 2;
    cfg.bans.enabled = true;
    cfg.bans.database = "memory".into();
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.telemetry.tcp_info_enabled = false;

    // Grant StaffHero mandatory 2FA + alt-account alert permission via built-in LuckPerms config!
    cfg.luckperms.groups.insert(
        "staff".into(),
        vec![
            "beichen.auth.require_totp".into(),
            "beichen.auth.accounts".into(),
        ],
    );
    cfg.luckperms
        .users
        .insert("staffhero".into(), vec!["group.staff".into()]);

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let addr = proxy.local_addr;

    // Pre-register StaffHero (without TOTP yet) so we test brute-force AND mandatory 2FA enrollment!
    proxy
        .state
        .auth
        .register_cracked("StaffHero", "StaffPass99!", "198.51.100.1".parse().unwrap(), true)
        .await
        .unwrap();
    proxy.state.auth.logout("StaffHero").await.unwrap();

    // Helper: open Login -> Configuration for a client of version `cver`
    let connect_login = |ver: ProtocolVersion, name: &'static str| async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let mut hs = Vec::new();
        VarInt(ver.protocol()).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        client.write_packet(0, &hs).await.unwrap();

        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, name, 16);
        Uuid::nil().encode(&mut hello);
        client.write_packet(0, &hello).await.unwrap();
        client
    };

    // 1. Restricted Staff IP Lock rejects unauthorized IP right at Login phase!
    {
        let mut c = connect_login(ProtocolVersion::V26_3, "RestrictedBoss").await;
        let pkt = c.read_packet().await.unwrap().unwrap();
        assert_eq!(pkt.id, 0, "expected Login Disconnect");
        let mut r = pkt.body.as_ref();
        let json = mc_protocol::read_utf8(&mut r, 32767).unwrap();
        assert!(json.contains("restringido"), "unexpected disconnect: {json}");
    }

    // 2. Connect as 1.21.4 (769) client to verify cross-version Limbo Bossbar + Blindness + Brute-Force TempIPBan!
    {
        let cver = ProtocolVersion::V1_21_4;
        let mut c = connect_login(cver, "StaffHero").await;
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut cr = p.body.as_ref();
                let t = VarInt::decode(&mut cr).unwrap().0;
                c.set_compression((t >= 0).then_some(t as usize));
            } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
                break;
            }
        }
        c.write_packet(
            maps.login_c2s(cver, LoginServerbound::LoginAcknowledged)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();

        // Finish Limbo Configuration
        let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks).unwrap();
        let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks).unwrap();
        let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
        let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == skp_s2c {
                c.write_packet(skp_c2s, &[0]).await.unwrap();
            } else if p.id == cfin_s2c {
                c.write_packet(cfin_c2s, &[]).await.unwrap();
                break;
            }
        }

        // Verify Limbo Play delivers BOTH translated Blindness (`UpdateMobEffect`) AND `BossEvent::Add`!
        let id_effect = maps.play_s2c(cver, PlayClientbound::UpdateMobEffect).unwrap();
        let id_boss = maps.play_s2c(cver, PlayClientbound::BossEvent).unwrap();
        let id_disc = maps.play_s2c(cver, PlayClientbound::Disconnect).unwrap();
        let mut saw_blindness = false;
        let mut saw_bossbar = false;
        while !(saw_blindness && saw_bossbar) {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == id_effect {
                let mut r = p.body.as_ref();
                assert_eq!(read_varint(&mut r).unwrap(), 1, "entity_id must be 1");
                let eff_id = read_varint(&mut r).unwrap();
                assert_eq!(eff_id, 14, "blindness must map to 14 on 1.21.4");
                assert_eq!(read_varint(&mut r).unwrap(), 0, "amplifier 0");
                assert_eq!(read_varint(&mut r).unwrap(), -1, "infinite duration");
                saw_blindness = true;
            } else if p.id == id_boss {
                let mut r = p.body.as_ref();
                let ev = BossEvent::decode(&mut r).unwrap();
                if let BossEventOperation::Add { color, overlay, progress, name, .. } = ev.operation {
                    assert_eq!(color, BossBarColor::Red);
                    assert_eq!(overlay, BossBarOverlay::Notched20);
                    assert!((progress - 1.0).abs() < 0.01);
                    assert!(name.to_plain().contains("/login"));
                    saw_bossbar = true;
                }
            }
        }

        // Trigger brute-force tempban with 2 wrong passwords!
        let cmd_id = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
        for _ in 0..2 {
            let mut b = Vec::new();
            write_str(&mut b, "login WrongPass123");
            c.write_packet(cmd_id, &b).await.unwrap();
        }
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == id_disc {
                let mut r = p.body.as_ref();
                let tag = mc_nbt::read_network(&mut r).unwrap();
                let msg = Text::from_nbt(&tag).unwrap().to_plain();
                assert!(msg.contains("bloqueada temporalmente"), "expected bruteforce kick, got {msg}");
                break;
            }
        }
        assert_eq!(
            proxy
                .state
                .metrics
                .auth_bruteforce_bans
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        // Confirm TempIpBan was persisted into `beichen-bans` too!
        assert!(matches!(
            proxy
                .state
                .bans
                .check_login_ban("OtherUser", Uuid::new_v4(), "127.0.0.1".parse().unwrap())
                .await,
            beichen_bans::BanCheckResult::Banned(_)
        ));
    }

    // Lift brute-force block & persisted TempIpBan so StaffHero can complete mandatory 2FA enrollment!
    proxy
        .state
        .auth
        .unblock_bruteforce_ip("127.0.0.1".parse().unwrap());
    let _ = proxy.state.bans.unban("127.0.0.1", None).await;

    // 3. StaffHero logs in -> forced into in-Limbo mandatory `/2fa setup` + `/2fa confirm` -> enters backend!
    let cver = ProtocolVersion::V26_3;
    let mut staff = connect_login(cver, "StaffHero").await;
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            staff.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    staff
        .write_packet(
            maps.login_c2s(cver, LoginServerbound::LoginAcknowledged)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();

    let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks).unwrap();
    let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks).unwrap();
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == skp_s2c {
            staff.write_packet(skp_c2s, &[0]).await.unwrap();
        } else if p.id == cfin_s2c {
            staff.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    let cmd_id = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
    let id_schat = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
    let id_boss = maps.play_s2c(cver, PlayClientbound::BossEvent).unwrap();
    let start_cfg = maps.play_s2c(cver, PlayClientbound::StartConfiguration).unwrap();
    let ack_cfg = maps
        .play_c2s(cver, PlayServerbound::ConfigurationAcknowledged)
        .unwrap();

    // Log in with right password -> must stay in Limbo for mandatory 2FA enrollment!
    let mut lb = Vec::new();
    write_str(&mut lb, "login StaffPass99!");
    staff.write_packet(cmd_id, &lb).await.unwrap();
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                .unwrap()
                .to_plain();
            if plain.contains("2FA obligatorio") {
                break;
            }
        }
    }

    // Run `/2fa setup` right inside Auth Limbo and extract Base32 secret!
    let mut sb = Vec::new();
    write_str(&mut sb, "2fa setup");
    staff.write_packet(cmd_id, &sb).await.unwrap();
    let secret = loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                .unwrap()
                .to_plain();
            if let Some(pos) = plain.find("Clave secreta 2FA » ") {
                break plain[pos + "Clave secreta 2FA » ".len()..].trim().to_owned();
            }
        }
    };
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let code = beichen_auth::totp::totp_at(&secret, now_secs).unwrap();

    let mut cb = Vec::new();
    write_str(&mut cb, &format!("2fa confirm {code}"));
    staff.write_packet(cmd_id, &cb).await.unwrap();

    // Must receive BossEvent::Remove + StartConfiguration -> enter real backend!
    let mut saw_boss_remove = false;
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_boss {
            let mut r = p.body.as_ref();
            if matches!(BossEvent::decode(&mut r).unwrap().operation, BossEventOperation::Remove) {
                saw_boss_remove = true;
            }
        } else if p.id == start_cfg {
            staff.write_packet(ack_cfg, &[]).await.unwrap();
            break;
        }
    }
    assert!(saw_boss_remove, "bossbar must be removed before leaving Auth Limbo");
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            staff.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                .unwrap()
                .to_plain();
            if plain == "BACKEND_READY:StaffHero" {
                break;
            }
        }
    }

    // 4. Second account (`AltBuddy`) registers from the same IP -> online StaffHero receives `Alts de AltBuddy` alert!
    let mut alt = connect_login(cver, "AltBuddy").await;
    loop {
        let p = alt.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            alt.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    alt.write_packet(
        maps.login_c2s(cver, LoginServerbound::LoginAcknowledged)
            .unwrap(),
        &[],
    )
    .await
    .unwrap();
    loop {
        let p = alt.read_packet().await.unwrap().unwrap();
        if p.id == skp_s2c {
            alt.write_packet(skp_c2s, &[0]).await.unwrap();
        } else if p.id == cfin_s2c {
            alt.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }
    let mut rb = Vec::new();
    write_str(&mut rb, "register AltPass99! AltPass99!");
    alt.write_packet(cmd_id, &rb).await.unwrap();
    loop {
        let p = alt.read_packet().await.unwrap().unwrap();
        if p.id == start_cfg {
            alt.write_packet(ack_cfg, &[]).await.unwrap();
            break;
        }
    }
    loop {
        let p = alt.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            alt.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Verify online StaffHero receives the formatted `Alts de AltBuddy (2): ...` alert!
    let got_alt_alert = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let p = staff.read_packet().await.unwrap().unwrap();
            if p.id == id_schat {
                let mut r = p.body.as_ref();
                let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                    .unwrap()
                    .to_plain();
                if plain.contains("Alts de AltBuddy (2):")
                    && plain.contains("StaffHero")
                    && plain.contains("AltBuddy")
                {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(got_alt_alert);

    drop(alt);
    drop(staff);
    backend_task.abort();
    proxy.shutdown().await;
}

#[tokio::test]
async fn points_1_to_3_skins_tab_complete_message_raw_and_via_text_nbt_e2e() {
    let _via_maps = require_via_mappings!();
    use beichen_via::wire::write_nbt;
    use mc_nbt::{Compound, Tag};
    use mc_protocol::text::Text;

    // 1. Local mock MineSkin HTTP server (`/generate/url` returns signed texture property!)
    let mineskin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mineskin_addr = mineskin_listener.local_addr().unwrap();
    let mineskin_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = mineskin_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"data":{"texture":{"value":"MOCK_MINESKIN_B64_VALUE","signature":"MOCK_MINESKIN_SIG"}}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    // 2. Mock 26.3 backend that sends:
    //    - 1.21.5+ SystemChat NBT (`click_event` + `hover_event` + `show_dialog`)
    //    - `bungeecord:main` `MessageRaw` with rich JSON + `click_event`
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;
        while let Ok((stream, _)) = backend_listener.accept().await {
            tokio::spawn(async move {
                let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
                let Ok(Some(_hs)) = conn.read_packet().await else { return };
                let Ok(Some(hello)) = conn.read_packet().await else { return };
                let mut hr = hello.body.as_ref();
                let uname = read_str(&mut hr).unwrap();

                let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
                let mut fin = Vec::new();
                Uuid::nil().encode(&mut fin);
                write_str(&mut fin, &uname);
                write_varint(&mut fin, 0);
                Uuid::new_v4().encode(&mut fin);
                conn.write_packet(fin_id, &fin).await.unwrap();
                let _ack = conn.read_packet().await.unwrap().unwrap();

                conn.write_packet(maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap(), &[])
                    .await
                    .unwrap();
                let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
                while let Ok(Some(p)) = conn.read_packet().await {
                    if p.id == cfin_c2s {
                        break;
                    }
                }

                // Minimal 26.3 Play Login packet
                let mut login = Vec::new();
                1i32.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 1);
                write_str(&mut login, "minecraft:overworld");
                write_varint(&mut login, 20);
                write_varint(&mut login, 4);
                write_varint(&mut login, 4);
                false.encode(&mut login);
                true.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_str(&mut login, "minecraft:overworld");
                0i64.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 0);
                false.encode(&mut login);
                false.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 63);
                false.encode(&mut login);
                false.encode(&mut login);
                let _ = conn.write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login).await;

                // Send 26.3 SystemChat with 1.21.5+ snake_case `click_event`, `hover_event`, AND `show_dialog`!
                let mut click_ev = Compound::new();
                click_ev.insert("action", Tag::String("open_url".into()));
                click_ev.insert("url", Tag::String("https://beichen.example".into()));

                let mut hover_text = Compound::new();
                hover_text.insert("text", Tag::String("HoverTip26".into()));
                let mut hover_ev = Compound::new();
                hover_ev.insert("action", Tag::String("show_text".into()));
                hover_ev.insert("value", Tag::Compound(hover_text));

                let mut dialog_ce = Compound::new();
                dialog_ce.insert("action", Tag::String("show_dialog".into()));
                let mut dialog_child = Compound::new();
                dialog_child.insert("text", Tag::String("DialogBtn".into()));
                dialog_child.insert("click_event", Tag::Compound(dialog_ce));

                let mut root = Compound::new();
                root.insert("text", Tag::String("VIA_TEXT_CHECK".into()));
                root.insert("click_event", Tag::Compound(click_ev));
                root.insert("hover_event", Tag::Compound(hover_ev));
                root.insert("extra", Tag::List(vec![Tag::Compound(dialog_child)].into()));

                let mut chat_body = Vec::new();
                write_nbt(&mut chat_body, &Tag::Compound(root));
                chat_body.push(0); // overlay = false
                let _ = conn
                    .write_packet(maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap(), &chat_body)
                    .await;

                // Send BungeeCord `MessageRaw` preserving JSON formatting + 1.21.5+ `click_event`!
                let raw_json = r#"{"text":"RAW_JSON_OK","color":"gold","bold":true,"click_event":{"action":"suggest_command","command":"/glist"}}"#;
                let mut pm = Vec::new();
                write_str(&mut pm, "bungeecord:main");
                for s in ["MessageRaw", uname.as_str(), raw_json] {
                    pm.extend_from_slice(&(s.len() as u16).to_be_bytes());
                    pm.extend_from_slice(s.as_bytes());
                }
                let _ = conn
                    .write_packet(maps.play_s2c(bver, PlayClientbound::CustomPayload).unwrap(), &pm)
                    .await;

                while let Ok(Some(_)) = conn.read_packet().await {}
            });
        }
    });

    // 3. Seed a SQLite LuckPerms DB using `weight.<N>` + shorthand permission!
    let dir = tempfile::tempdir().unwrap();
    let lp_path = dir.path().join("lp.db");
    let lp_u = beichen_auth::offline_uuid("SkinTester");
    {
        let conn = rusqlite::Connection::open(&lp_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE luckperms_players (uuid TEXT PRIMARY KEY, username TEXT NOT NULL, primary_group TEXT NOT NULL);
             CREATE TABLE luckperms_groups (name TEXT PRIMARY KEY);
             CREATE TABLE luckperms_group_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE luckperms_user_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'skintester', 'vip')",
            [lp_u.hyphenated().to_string()],
        )
        .unwrap();
        // Membership is the group.vip parent row; primary_group alone grants nothing.
        conn.execute(
            "INSERT INTO luckperms_user_permissions (uuid, permission, value) VALUES (?1, 'group.vip', 1)",
            [lp_u.hyphenated().to_string()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO luckperms_groups VALUES ('default'), ('vip');
             INSERT INTO luckperms_group_permissions (name, permission, value) VALUES
               ('default', 'weight.10', 1),
               ('default', 'beichen.skin.url', 0),
               ('vip', 'weight.50', 1),
               ('vip', 'group.default', 1),
               ('vip', 'beichen.skin.(url|set)', 1),
               ('vip', 'beichen.bans.tempban', 1);",
        )
        .unwrap();
    }

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.auth.mode = AuthMode::Disabled;
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.backends.insert("meetups".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.via.backend_protocols.insert("meetups".into(), 777);
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.telemetry.tcp_info_enabled = false;
    cfg.plhide.enabled = true;
    cfg.plhide.commands = vec!["plugins".into(), "pl".into()];
    cfg.luckperms.enabled = true;
    cfg.luckperms.database = format!("sqlite:{}", lp_path.display());
    cfg.skins.enabled = true;
    cfg.skins.database = format!("sqlite:{}", dir.path().join("skins.db").display());
    cfg.skins.mineskin_url = format!("http://{mineskin_addr}/generate/url");
    cfg.skins.cooldown_secs = 30;
    cfg.skins.defer_refresh_servers = vec!["main".into()];
    cfg.bans.enabled = true;
    cfg.bans.database = "memory".into();

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let cver = ProtocolVersion::V1_21_4;

    // Connect 1.21.4 client to 26.3 backend!
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut c = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(cver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "play.beichen.test", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    c.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "SkinTester");
    lp_u.encode(&mut hello);
    c.write_packet(maps.login_c2s(cver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();

    loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            c.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    c.write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            c.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Verify BOTH translated SystemChat (Point 3) AND BungeeCord MessageRaw (Point 2) arrive with 1.21.4 camelCase NBT!
    let id_schat = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
    let mut saw_via_text = false;
    let mut saw_msg_raw = false;
    while !(saw_via_text && saw_msg_raw) {
        let p = tokio::time::timeout(Duration::from_secs(5), c.read_packet())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            let tag = mc_nbt::read_network(&mut r).unwrap();
            let Tag::Compound(fields) = &tag else { continue };
            let txt = fields
                .get("text")
                .and_then(|v| match v {
                    Tag::String(s) => Some(s.as_str()),
                    _ => None,
                })
                .unwrap_or("");
            if txt == "VIA_TEXT_CHECK" {
                assert!(fields.get("click_event").is_none() && fields.get("hover_event").is_none());
                let Tag::Compound(cef) = fields.get("clickEvent").expect("1.21.4 clickEvent") else {
                    panic!("expected compound clickEvent");
                };
                assert!(matches!(cef.get("value"), Some(Tag::String(s)) if s == "https://beichen.example"));
                let Tag::Compound(hef) = fields.get("hoverEvent").expect("1.21.4 hoverEvent") else {
                    panic!("expected compound hoverEvent");
                };
                assert!(hef.get("contents").is_some());
                // Verify unsupported `show_dialog` was stripped from child!
                if let Some(Tag::List(items)) = fields.get("extra")
                    && let Tag::Compound(cf) = &items.0[0]
                {
                    assert!(cf.get("clickEvent").is_none() && cf.get("click_event").is_none());
                }
                saw_via_text = true;
            } else if txt == "RAW_JSON_OK" {
                assert!(matches!(fields.get("color"), Some(Tag::String(s)) if s == "gold"));
                let Tag::Compound(cef) = fields.get("clickEvent").expect("MessageRaw normalized clickEvent") else {
                    panic!("expected compound");
                };
                assert!(matches!(cef.get("value"), Some(Tag::String(s)) if s == "/glist"));
                saw_msg_raw = true;
            }
        }
    }

    // Point 2: Live argument tab-completion (`CommandSuggestion` -> `CommandSuggestions`) + PlHide tab block!
    let tab_c2s = maps.play_c2s(cver, PlayServerbound::CommandSuggestion).unwrap();
    let tab_s2c = maps.play_s2c(cver, PlayClientbound::CommandSuggestions).unwrap();
    fn decode_suggestions(mut r: &[u8]) -> (i32, Vec<String>) {
        let tx = read_varint(&mut r).unwrap();
        let _start = read_varint(&mut r).unwrap();
        let _len = read_varint(&mut r).unwrap();
        let count = read_varint(&mut r).unwrap();
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let text = read_str(&mut r).unwrap();
            let has_tooltip = bool::decode(&mut r).unwrap();
            if has_tooltip {
                let _ = mc_nbt::read_network(&mut r).unwrap();
            }
            out.push(text);
        }
        (tx, out)
    }

    let mut req1 = Vec::new();
    VarInt(42).encode(&mut req1);
    write_str(&mut req1, "/server m");
    c.write_packet(tab_c2s, &req1).await.unwrap();
    let (tx1, m1) = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == tab_s2c {
            break decode_suggestions(&p.body);
        }
    };
    assert_eq!(tx1, 42);
    assert!(m1.iter().any(|s| s == "main") && m1.iter().any(|s| s == "meetups"), "got {m1:?}");

    let mut req2 = Vec::new();
    VarInt(43).encode(&mut req2);
    write_str(&mut req2, "/tempban Foo 1");
    c.write_packet(tab_c2s, &req2).await.unwrap();
    let (tx2, m2) = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == tab_s2c {
            break decode_suggestions(&p.body);
        }
    };
    assert_eq!(tx2, 43);
    assert!(m2.iter().any(|s| s == "1h"), "got {m2:?}");

    // [LOW-05]: Unprivileged player must NOT receive admin suggestions for `/beichenauth `!
    let mut req_unauth = Vec::new();
    VarInt(430).encode(&mut req_unauth);
    write_str(&mut req_unauth, "/beichenauth ");
    c.write_packet(tab_c2s, &req_unauth).await.unwrap();
    let (tx_u, m_u) = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == tab_s2c {
            break decode_suggestions(&p.body);
        }
    };
    assert_eq!(tx_u, 430);
    assert!(m_u.is_empty(), "unauthorized /beichenauth tab-complete must be empty, got {m_u:?}");

    // PlHide blocks tab-complete for `/plugins ` -> empty suggestions!
    let mut req3 = Vec::new();
    VarInt(44).encode(&mut req3);
    write_str(&mut req3, "/plugins ");
    c.write_packet(tab_c2s, &req3).await.unwrap();
    let (tx3, m3) = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == tab_s2c {
            break decode_suggestions(&p.body);
        }
    };
    assert_eq!(tx3, 44);
    assert!(m3.is_empty(), "PlHide must return empty suggestions");

    // Point 1: `/skin url` SSRF block + valid MineSkin URL + `defer-refresh-servers` (no mid-match rejoin!) + cooldown!
    let cmd_c2s = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
    let mut ssrf_cmd = Vec::new();
    write_str(&mut ssrf_cmd, "skin url http://127.0.0.1/secret.png");
    c.write_packet(cmd_c2s, &ssrf_cmd).await.unwrap();
    let ssrf_reply = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            break Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
        }
    };
    assert!(ssrf_reply.contains("IP privada o local"), "expected SSRF block, got {ssrf_reply}");

    let mut url_cmd = Vec::new();
    write_str(&mut url_cmd, "skin url https://textures.minecraft.net/demo.png slim");
    c.write_packet(cmd_c2s, &url_cmd).await.unwrap();
    let url_reply = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            break Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
        }
    };
    assert!(
        url_reply.contains("Skin URL (slim) guardada") && url_reply.contains("cambiar de servidor"),
        "expected deferred URL skin apply, got {url_reply}"
    );
    // Verify texture was stored and resolved for `SkinTester`!
    let props = proxy.state.skins.resolve_properties("SkinTester", Some(lp_u), vec![]).await;
    assert_eq!(props[0].value, "MOCK_MINESKIN_B64_VALUE");

    // Immediate second `/skin` hits cooldown!
    let mut cd_cmd = Vec::new();
    write_str(&mut cd_cmd, "skin Notch");
    c.write_packet(cmd_c2s, &cd_cmd).await.unwrap();
    let cd_reply = loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            break Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
        }
    };
    assert!(cd_reply.contains("Espera"), "expected cooldown reply, got {cd_reply}");

    drop(c);
    backend_task.abort();
    mineskin_task.abort();
    proxy.shutdown().await;
}

#[tokio::test]
async fn points_5_and_6_bot_verify_limbo_cidr_ban_evasion_notes_alts_and_plhide_groups_e2e() {
    let _via_maps = require_via_mappings!();
    use beichen_proxy::config::{BotVerifyMode, PlHideGroupRule};
    use beichen_via::wire::write_nbt;
    use mc_nbt::Tag;
    use mc_protocol::text::Text;

    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_task = tokio::spawn(async move {
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;
        while let Ok((stream, _)) = backend_listener.accept().await {
            tokio::spawn(async move {
                let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
                let Ok(Some(_hs)) = conn.read_packet().await else { return };
                let Ok(Some(hello)) = conn.read_packet().await else { return };
                let mut hr = hello.body.as_ref();
                let uname = read_str(&mut hr).unwrap();

                let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
                let mut fin = Vec::new();
                Uuid::nil().encode(&mut fin);
                write_str(&mut fin, &uname);
                write_varint(&mut fin, 0);
                Uuid::new_v4().encode(&mut fin);
                conn.write_packet(fin_id, &fin).await.unwrap();
                let _ack = conn.read_packet().await.unwrap().unwrap();

                conn.write_packet(maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap(), &[])
                    .await
                    .unwrap();
                let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
                while let Ok(Some(p)) = conn.read_packet().await {
                    if p.id == cfin_c2s {
                        break;
                    }
                }

                // Minimal 26.3 Play Login packet
                let mut login = Vec::new();
                1i32.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 1);
                write_str(&mut login, "minecraft:overworld");
                write_varint(&mut login, 20);
                write_varint(&mut login, 4);
                write_varint(&mut login, 4);
                false.encode(&mut login);
                true.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_str(&mut login, "minecraft:overworld");
                0i64.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 0);
                false.encode(&mut login);
                false.encode(&mut login);
                false.encode(&mut login);
                write_varint(&mut login, 0);
                write_varint(&mut login, 63);
                false.encode(&mut login);
                false.encode(&mut login);
                let _ = conn.write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login).await;

                let mut chat = Vec::new();
                write_nbt(&mut chat, &Tag::String(format!("BACKEND_OK:{uname}")));
                chat.push(0);
                let _ = conn
                    .write_packet(maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap(), &chat)
                    .await;

                while let Ok(Some(_)) = conn.read_packet().await {}
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let lp_path = dir.path().join("lp_p56.db");
    let staff_u = beichen_auth::offline_uuid("StaffMod");
    {
        let conn = rusqlite::Connection::open(&lp_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE luckperms_players (uuid TEXT PRIMARY KEY, username TEXT NOT NULL, primary_group TEXT NOT NULL);
             CREATE TABLE luckperms_groups (name TEXT PRIMARY KEY);
             CREATE TABLE luckperms_group_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE luckperms_user_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'staffmod', 'mod')",
            [staff_u.hyphenated().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO luckperms_user_permissions (uuid, permission, value) VALUES (?1, 'group.mod', 1)",
            [staff_u.hyphenated().to_string()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO luckperms_groups VALUES ('default'), ('mod');
             INSERT INTO luckperms_group_permissions (name, permission, value) VALUES
               ('mod', 'weight.50', 1),
               ('mod', 'beichen.bans.*', 1),
               ('mod', 'beichen.auth.accounts', 1);",
        )
        .unwrap();
    }

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.advanced.login_ratelimit = 0;
    cfg.telemetry.tcp_info_enabled = false;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = true;
    cfg.antibot.max_connections_per_ip = 20;
    cfg.antibot.connections_per_ip_per_minute = 100;
    cfg.antibot.verify_bot_challenge = BotVerifyMode::Always;
    cfg.antibot.verify_timeout_secs = 8;
    cfg.antibot.verify_cache_ttl_secs = 300;
    cfg.luckperms.enabled = true;
    cfg.luckperms.database = format!("sqlite:{}", lp_path.display());
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = format!("sqlite:{}", dir.path().join("auth.db").display());
    cfg.auth.session_ttl_secs = 3600;
    cfg.auth.display_other_accounts = false;
    cfg.bans.enabled = true;
    cfg.bans.database = format!("sqlite:{}", dir.path().join("bans.db").display());
    cfg.bans.ban_evasion_block = true;
    cfg.bans.exempt_players = vec!["StaffMod".into()];
    cfg.plhide.enabled = true;
    cfg.plhide.commands = vec!["plugins".into()];
    cfg.plhide.groups.insert(
        "mod".into(),
        PlHideGroupRule {
            mode: "blacklist".into(),
            commands: vec!["bukkit:*".into(), "help plugins".into()],
        },
    );

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    // Pre-register StaffMod, CachedIpUser, BannedMain, AltEvader on 127.0.0.1 (with active session so StaffMod & CachedIpUser auto-resume!)
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let banned_main_u = beichen_auth::offline_uuid("BannedMain");
    for name in ["StaffMod", "CachedIpUser", "BannedMain", "AltEvader"] {
        proxy.state.auth.register_cracked(name, "Pass1234!", ip, true).await.unwrap();
    }

    let maps = ViaMappings::global();
    let cver = ProtocolVersion::V1_21_4;
    let connect_login = |name: &str| {
        let addr = proxy.local_addr;
        let name = name.to_owned();
        async move {
            let stream = TcpStream::connect(addr).await.unwrap();
            let mut c = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
            let mut hs = Vec::new();
            VarInt(cver.protocol()).encode(&mut hs);
            mc_protocol::write_utf8(&mut hs, "play.beichen.test", 255);
            addr.port().encode(&mut hs);
            VarInt(2).encode(&mut hs);
            c.write_packet(0, &hs).await.unwrap();
            let mut hello = Vec::new();
            write_str(&mut hello, &name);
            beichen_auth::offline_uuid(&name).encode(&mut hello);
            c.write_packet(maps.login_c2s(cver, LoginServerbound::Hello).unwrap(), &hello)
                .await
                .unwrap();
            c
        }
    };

    // 1. First join (`StaffMod`) MUST pass Sonar-style Bot-Verification Limbo (`AcceptTeleportation(1)` + `KeepAlive` echo)!
    let mut staff = connect_login("StaffMod").await;
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            staff.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    staff.write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();

    let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks).unwrap();
    let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks).unwrap();
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    // Enter Limbo Config -> Play
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == skp_s2c {
            staff.write_packet(skp_c2s, &[0]).await.unwrap();
        } else if p.id == cfin_s2c {
            staff.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }
    // Wait for Limbo PlayerPosition (randomized teleport_id) + KeepAlive challenge and echo BOTH exact tokens!
    let pos_s2c = maps.play_s2c(cver, PlayClientbound::PlayerPosition).unwrap();
    let ka_s2c = maps.play_s2c(cver, PlayClientbound::KeepAlive).unwrap();
    let ka_c2s = maps.play_c2s(cver, PlayServerbound::KeepAlive).unwrap();
    let tp_c2s = maps.play_c2s(cver, PlayServerbound::AcceptTeleportation).unwrap();
    let start_cfg = maps.play_s2c(cver, PlayClientbound::StartConfiguration).unwrap();
    let ack_cfg = maps.play_c2s(cver, PlayServerbound::ConfigurationAcknowledged).unwrap();
    let mut challenge_tp_id: Option<i32> = None;
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == pos_s2c {
            let mut r = p.body.as_ref();
            let tp_id = read_varint(&mut r).unwrap();
            assert!(tp_id >= 1000, "anti-bot teleport_id must be randomized (>=1000), got {tp_id}");
            challenge_tp_id = Some(tp_id);
        } else if p.id == ka_s2c {
            let mut r = p.body.as_ref();
            let token = i64::decode(&mut r).unwrap();
            let tp_id = challenge_tp_id.expect("PlayerPosition must precede KeepAlive");
            let mut tpb = Vec::new();
            write_varint(&mut tpb, tp_id);
            staff.write_packet(tp_c2s, &tpb).await.unwrap();
            let mut kab = Vec::new();
            token.encode(&mut kab);
            staff.write_packet(ka_c2s, &kab).await.unwrap();
        } else if p.id == start_cfg {
            staff.write_packet(ack_cfg, &[]).await.unwrap();
            break;
        }
    }
    // Finish backend Configuration -> Play!
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            staff.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }
    let id_schat = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
    loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            if plain == "BACKEND_OK:StaffMod" {
                break;
            }
        }
    }

    // 2. Second join (`CachedIpUser`) skips Bot-Verification Limbo completely because IP is cached!
    {
        let mut c2 = connect_login("CachedIpUser").await;
        loop {
            let p = c2.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut cr = p.body.as_ref();
                let t = VarInt::decode(&mut cr).unwrap().0;
                c2.set_compression((t >= 0).then_some(t as usize));
            } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
                break;
            }
        }
        c2.write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
            .await
            .unwrap();
        // Goes straight to backend FinishConfiguration without SelectKnownPacks (Limbo)!
        loop {
            let p = c2.read_packet().await.unwrap().unwrap();
            assert_ne!(p.id, skp_s2c, "verified IP should skip bot-verify Limbo!");
            if p.id == cfin_s2c {
                c2.write_packet(cfin_c2s, &[]).await.unwrap();
                break;
            }
        }
        loop {
            let p = c2.read_packet().await.unwrap().unwrap();
            if p.id == id_schat {
                let mut r = p.body.as_ref();
                let plain = Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
                if plain == "BACKEND_OK:CachedIpUser" {
                    break;
                }
            }
        }
    }

    // 3. Now ban `BannedMain` -> `ban-evasion-block` rejects `AltEvader` at Login because it shares IP 127.0.0.1!
    proxy
        .state
        .bans
        .punish(
            "BannedMain",
            &banned_main_u.to_string(),
            "Console",
            beichen_bans::PunishmentType::Ban,
            None,
            "KillAura",
            None,
            true,
        )
        .await
        .unwrap();
    {
        let mut alt = connect_login("AltEvader").await;
        let disc_id = maps.login_s2c(cver, LoginClientbound::LoginDisconnect).unwrap();
        let reason = loop {
            let p = alt.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut cr = p.body.as_ref();
                let t = VarInt::decode(&mut cr).unwrap().0;
                alt.set_compression((t >= 0).then_some(t as usize));
            } else if p.id == disc_id {
                let mut r = p.body.as_ref();
                break read_str(&mut r).unwrap();
            }
        };
        assert!(reason.contains("evasión") || reason.contains("BannedMain"), "expected ban evasion block, got {reason}");
    }
    // Verify online `StaffMod` ALSO received the live ban-evasion alert!
    let evasion_alert = loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            break Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
        }
    };
    assert!(
        evasion_alert.contains("Evasión de ban bloqueada") && evasion_alert.contains("AltEvader"),
        "expected live staff evasion alert, got {evasion_alert}"
    );

    // 4. Staff runs `/note`, `/notes`, `/delnote`, `/alts`, PlHide per-group blocked subcommand & wildcard, AND CIDR `/ipban`!
    let cmd_c2s = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
    async fn send_and_read(conn: &mut McConn, cmd_c2s: i32, id_schat: i32, cmd: &str) -> String {
        let mut b = Vec::new();
        write_str(&mut b, cmd);
        conn.write_packet(cmd_c2s, &b).await.unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == id_schat {
                let mut r = p.body.as_ref();
                return Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                    .unwrap()
                    .to_plain();
            }
        }
    }

    // PlHide per-group subcommand (`help plugins`) + namespace wildcard (`bukkit:*`)!
    assert_eq!(
        send_and_read(&mut staff, cmd_c2s, id_schat, "help plugins").await,
        "Unknown or incomplete command."
    );
    assert_eq!(
        send_and_read(&mut staff, cmd_c2s, id_schat, "bukkit:version").await,
        "Unknown or incomplete command."
    );

    // `/note` + `/notes` + `/delnote`
    let add_msg = send_and_read(&mut staff, cmd_c2s, id_schat, "note TargetGuy Suspected xray").await;
    assert!(add_msg.contains("Nota #"), "got {add_msg}");
    let note_id: i64 = add_msg
        .split("Nota #")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let list_msg = send_and_read(&mut staff, cmd_c2s, id_schat, "notes TargetGuy").await;
    assert!(list_msg.contains("Notas de TargetGuy"), "got {list_msg}");
    let note_line = loop {
        let p = staff.read_packet().await.unwrap().unwrap();
        if p.id == id_schat {
            let mut r = p.body.as_ref();
            break Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
        }
    };
    assert!(note_line.contains("Suspected xray"), "got {note_line}");
    let del_msg = send_and_read(&mut staff, cmd_c2s, id_schat, &format!("delnote {note_id}")).await;
    assert!(del_msg.contains("eliminada"), "got {del_msg}");

    // `/alts AltEvader` displays `[BANEADO]` badge for `BannedMain`!
    let alts_msg = send_and_read(&mut staff, cmd_c2s, id_schat, "alts AltEvader").await;
    assert!(alts_msg.contains("BannedMain [BANEADO]"), "got {alts_msg}");

    // CIDR `/ipban 127.0.0.0/24 Network raid` blocks next login from 127.0.0.1!
    let ipban_msg = send_and_read(&mut staff, cmd_c2s, id_schat, "ipban -s 127.0.0.0/24 Network raid").await;
    assert!(ipban_msg.contains("127.0.0.0/24"), "got {ipban_msg}");
    {
        let mut fresh = connect_login("FreshInnocent").await;
        let disc_id = maps.login_s2c(cver, LoginClientbound::LoginDisconnect).unwrap();
        let reason = loop {
            let p = fresh.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut cr = p.body.as_ref();
                let t = VarInt::decode(&mut cr).unwrap().0;
                fresh.set_compression((t >= 0).then_some(t as usize));
            } else if p.id == disc_id {
                let mut r = p.body.as_ref();
                break read_str(&mut r).unwrap();
            }
        };
        assert!(reason.contains("Network raid"), "expected CIDR IP ban kick, got {reason}");
    }

    drop(staff);
    backend_task.abort();
    proxy.shutdown().await;
}

#[tokio::test]
async fn auth_limbo_replays_client_brand_and_timeout_skips_failover_e2e() {
    let _via_maps = require_via_mappings!();
    use beichen_via::wire::write_nbt;
    use mc_nbt::Tag;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let maps = ViaMappings::global();
    let observed_brand: Arc<tokio::sync::Mutex<Option<String>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let observed_brand_clone = Arc::clone(&observed_brand);

    // Primary backend (26.3): captures `minecraft:brand` during Config, completes Play Login,
    // then kicks with `"Timed out"` to simulate a silent client keepalive drop.
    let main_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let main_addr = main_listener.local_addr().unwrap();
    let main_task = tokio::spawn(async move {
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;
        let Ok((stream, _)) = main_listener.accept().await else { return };
        let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let Ok(Some(_hs)) = conn.read_packet().await else { return };
        let Ok(Some(hello)) = conn.read_packet().await else { return };
        let mut hr = hello.body.as_ref();
        let name = read_str(&mut hr).unwrap_or_else(|_| "Player".into());

        let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
        let mut fin = Vec::new();
        Uuid::nil().encode(&mut fin);
        write_str(&mut fin, &name);
        write_varint(&mut fin, 0);
        Uuid::new_v4().encode(&mut fin);
        if conn.write_packet(fin_id, &fin).await.is_err() {
            return;
        }
        let Ok(Some(_ack)) = conn.read_packet().await else { return };

        let _ = conn
            .write_packet(
                maps.config_s2c(bver, ConfigClientbound::FinishConfiguration)
                    .unwrap(),
                &[],
            )
            .await;
        let cp_c2s = maps.config_c2s(bver, ConfigServerbound::CustomPayload).unwrap();
        let cfin_c2s = maps
            .config_c2s(bver, ConfigServerbound::FinishConfiguration)
            .unwrap();
        while let Ok(Some(p)) = conn.read_packet().await {
            if p.id == cp_c2s {
                let mut r = p.body.as_ref();
                if let Ok(ch) = read_str(&mut r)
                    && ch == "minecraft:brand"
                    && let Ok(brand) = read_str(&mut r)
                {
                    *observed_brand_clone.lock().await = Some(brand);
                }
            } else if p.id == cfin_c2s {
                break;
            }
        }

        // Send minimal 26.3 Play Login, then immediately Disconnect("Timed out")
        let mut login = Vec::new();
        1i32.encode(&mut login);
        false.encode(&mut login);
        write_varint(&mut login, 1);
        write_str(&mut login, "minecraft:overworld");
        write_varint(&mut login, 20);
        write_varint(&mut login, 4);
        write_varint(&mut login, 4);
        false.encode(&mut login);
        true.encode(&mut login);
        false.encode(&mut login);
        write_varint(&mut login, 0);
        write_str(&mut login, "minecraft:overworld");
        0i64.encode(&mut login);
        write_varint(&mut login, 0);
        write_varint(&mut login, 0);
        false.encode(&mut login);
        false.encode(&mut login);
        false.encode(&mut login);
        write_varint(&mut login, 0);
        write_varint(&mut login, 63);
        false.encode(&mut login);
        false.encode(&mut login);
        let _ = conn
            .write_packet(maps.play_s2c(bver, PlayClientbound::Login).unwrap(), &login)
            .await;

        let mut disc = Vec::new();
        write_nbt(&mut disc, &Tag::String("Timed out".into()));
        let _ = conn
            .write_packet(
                maps.play_s2c(bver, PlayClientbound::Disconnect).unwrap(),
                &disc,
            )
            .await;
    });

    // Reachable fallback server that MUST NOT receive any connection on a client timeout!
    let backup_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backup_addr = backup_listener.local_addr().unwrap();
    let backup_hits = Arc::new(AtomicUsize::new(0));
    let backup_hits_clone = Arc::clone(&backup_hits);
    let backup_task = tokio::spawn(async move {
        while let Ok((_s, _)) = backup_listener.accept().await {
            backup_hits_clone.fetch_add(1, Ordering::Relaxed);
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers.backends.insert("main".into(), main_addr.to_string());
    cfg.servers.backends.insert("backup".into(), backup_addr.to_string());
    cfg.servers.try_order = vec!["main".into(), "backup".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.via.backend_protocols.insert("backup".into(), 777);
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = "memory".into();
    cfg.auth.register_require_confirm = false;
    cfg.bans.enabled = false;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.advanced.failover_on_unexpected_server_disconnect = true;
    cfg.telemetry.tcp_info_enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let addr = proxy.local_addr;

    // Connect as 1.21.11 (774) cracked client
    let cver = ProtocolVersion::V1_21_11;
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let mut hs = Vec::new();
    VarInt(cver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "BrandTester", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut cr = p.body.as_ref();
            let t = VarInt::decode(&mut cr).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client
        .write_packet(
            maps.login_c2s(cver, LoginServerbound::LoginAcknowledged)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();

    // Send `minecraft:brand` = "fabric" ONLY during initial Limbo Configuration!
    let cp_c2s = maps.config_c2s(cver, ConfigServerbound::CustomPayload).unwrap();
    let mut brand_body = Vec::new();
    write_str(&mut brand_body, "minecraft:brand");
    write_str(&mut brand_body, "fabric");
    client.write_packet(cp_c2s, &brand_body).await.unwrap();

    // Complete Limbo Configuration
    let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks).unwrap();
    let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks).unwrap();
    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == skp_s2c {
            client.write_packet(skp_c2s, &[0]).await.unwrap();
        } else if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Register in Auth Limbo, wait for StartConfiguration, ack WITHOUT resending brand!
    let cmd_c2s = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
    let mut reg_body = Vec::new();
    write_str(&mut reg_body, "register SecretPass123");
    client.write_packet(cmd_c2s, &reg_body).await.unwrap();

    let start_cfg_s2c = maps.play_s2c(cver, PlayClientbound::StartConfiguration).unwrap();
    let cfg_ack_c2s = maps
        .play_c2s(cver, PlayServerbound::ConfigurationAcknowledged)
        .unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == start_cfg_s2c {
            client.write_packet(cfg_ack_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Complete backend Configuration WITHOUT sending minecraft:brand again
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    // Verify client receives Play Disconnect("Timed out") instead of StartConfiguration failover!
    let play_disc_s2c = maps.play_s2c(cver, PlayClientbound::Disconnect).unwrap();
    let mut saw_timeout_disconnect = false;
    let mut saw_failover_start_cfg = false;
    while let Ok(Some(p)) = tokio::time::timeout(Duration::from_secs(3), client.read_packet())
        .await
        .unwrap()
    {
        if p.id == start_cfg_s2c {
            saw_failover_start_cfg = true;
            break;
        }
        if p.id == play_disc_s2c {
            saw_timeout_disconnect = true;
            break;
        }
    }

    assert_eq!(
        observed_brand.lock().await.as_deref(),
        Some("fabric"),
        "backend must receive replayed minecraft:brand after Auth Limbo"
    );
    assert!(
        saw_timeout_disconnect,
        "client should receive Play Disconnect on backend timeout"
    );
    assert!(
        !saw_failover_start_cfg,
        "timeout must NOT trigger StartConfiguration failover"
    );
    assert_eq!(
        backup_hits.load(Ordering::Relaxed),
        0,
        "fallback server must NOT be probed on client timeout"
    );

    drop(client);
    main_task.abort();
    backup_task.abort();
    proxy.shutdown().await;
}

// ===========================================================================
// Restart-Limbo World end-to-end integration tests (UHC WASM + proxy)
// ===========================================================================

/// Complete Status-ping or Login+Config handshake on a mock 26.3 backend socket.
/// Returns `Some(McConn)` in Play phase for Login connections, or `None` if it was a Status ping.
async fn accept_mock_backend_conn(
    stream: TcpStream,
    status_counter: Option<&std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    play_greeting: &str,
) -> Option<McConn> {
    let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let maps = ViaMappings::global();
    let bver = ProtocolVersion::V26_3;

    let hs = conn.read_packet().await.ok()??;
    if hs.id != 0 {
        return None;
    }
    let mut r = hs.body.as_ref();
    let _proto = read_varint(&mut r).ok()?;
    let _host = read_str(&mut r).ok()?;
    let _port = u16::decode(&mut r).ok()?;
    let next_state = read_varint(&mut r).ok()?;

    if next_state == 1 {
        // Status ping
        if let Some(c) = status_counter {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let _req = conn.read_packet().await.ok()??;
        let json = r#"{"version":{"name":"26.3","protocol":777},"players":{"max":100,"online":0},"description":{"text":"UHC Ready"}}"#;
        let mut body = Vec::new();
        mc_protocol::write_utf8(&mut body, json, 32767);
        let _ = conn.write_packet(0, &body).await;
        return None;
    }

    // Login (ForwardingMode::None for compact mock tests)
    let hello = conn.read_packet().await.ok()??;
    assert_eq!(hello.id, maps.login_c2s(bver, LoginServerbound::Hello).unwrap());
    let mut hr = hello.body.as_ref();
    let username = mc_protocol::read_utf8(&mut hr, 16).unwrap();

    let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
    let mut fin = Vec::new();
    Uuid::new_v4().encode(&mut fin);
    write_str(&mut fin, &username);
    write_varint(&mut fin, 0);
    Uuid::new_v4().encode(&mut fin);
    conn.write_packet(fin_id, &fin).await.ok()?;

    let ack = conn.read_packet().await.ok()??;
    assert_eq!(
        ack.id,
        maps.login_c2s(bver, LoginServerbound::LoginAcknowledged).unwrap()
    );

    // Configuration: FinishConfiguration
    let cfg_fin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
    conn.write_packet(cfg_fin_s2c, &[]).await.ok()?;
    let cfg_fin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = conn.read_packet().await.ok()??;
        if p.id == cfg_fin_c2s {
            break;
        }
    }

    // Send a Play SystemChat marker identifying this backend boot generation
    let schat_id = maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap();
    let mut sb = Vec::new();
    beichen_via::wire::write_nbt(&mut sb, &mc_nbt::Tag::String(play_greeting.to_owned()));
    false.encode(&mut sb);
    conn.write_packet(schat_id, &sb).await.ok()?;

    Some(conn)
}

/// Drive a mock Minecraft client (`cver`) through Handshake + Login + first Configuration ack.
async fn mock_client_login_to_config(
    proxy_addr: std::net::SocketAddr,
    cver: ProtocolVersion,
    username: &str,
) -> McConn {
    let maps = ViaMappings::global();
    let stream = TcpStream::connect(proxy_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(15), PacketLimiter::unlimited());

    let mut hs = Vec::new();
    VarInt(cver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "play.example.com", 255);
    proxy_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    let hello_id = maps.login_c2s(cver, LoginServerbound::Hello).unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, username);
    Uuid::new_v4().encode(&mut hello);
    client.write_packet(hello_id, &hello).await.unwrap();

    let comp_id = maps.login_s2c(cver, LoginClientbound::LoginCompression);
    let fin_id = maps.login_s2c(cver, LoginClientbound::LoginFinished).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == comp_id {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if p.id == fin_id {
            break;
        }
    }
    let login_ack = maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap();
    client.write_packet(login_ack, &[]).await.unwrap();
    client
}

/// Complete one Configuration phase on a mock client (answering SelectKnownPacks + FinishConfiguration).
async fn mock_client_complete_config(client: &mut McConn, cver: ProtocolVersion) {
    let maps = ViaMappings::global();
    let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks);
    let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks);
    let fin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let fin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == skp_s2c
            && let Some(reply_id) = skp_c2s
        {
            let mut b = Vec::new();
            write_varint(&mut b, 1);
            write_str(&mut b, "minecraft");
            write_str(&mut b, "core");
            write_str(&mut b, cver.pack_version());
            client.write_packet(reply_id, &b).await.unwrap();
        } else if p.id == fin_s2c {
            client.write_packet(fin_c2s, &[]).await.unwrap();
            break;
        }
    }
}

#[tokio::test]
async fn restart_limbo_catches_abrupt_crash_and_auto_rejoins_with_uhc_title_across_1_21_4() {
    let _via_maps = require_via_mappings!();
    use beichen_proxy::config::ForwardingMode;
    use beichen_proxy::limbo::RESTART_LIMBO_CHANNEL;

    // 1. Reserve a UHC port and also run a dummy live `meetups` server in `try` to prove UHC
    //    players are NEVER stolen onto `meetups` when UHC crashes!
    let uhc_listener_1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uhc_addr = uhc_listener_1.local_addr().unwrap();
    let meetups_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let meetups_addr = meetups_listener.local_addr().unwrap();
    let _meetups_guard = tokio::spawn(async move {
        loop {
            let Ok((s, _)) = meetups_listener.accept().await else { break };
            let _ = s;
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("uhc".into(), uhc_addr.to_string());
    cfg.servers.backends.insert("meetups".into(), meetups_addr.to_string());
    cfg.servers.try_order = vec!["uhc".into(), "meetups".into()];
    cfg.advanced.failover_on_unexpected_server_disconnect = true;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.via.backend_protocols.insert("uhc".into(), 777);
    cfg.limbo.enabled = true;
    cfg.limbo.reconnect_on_backend_drop = true;
    cfg.limbo.restart_servers = vec!["uhc".into()];
    cfg.limbo.reconnect_poll_ms = 100;
    cfg.limbo.reconnect_min_wait_ms = 120;
    cfg.limbo.reconnect_ready_delay_ms = 0;
    cfg.limbo.reconnect_max_wait_secs = 20;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    // Test cross-version 1.21.4 client -> 26.3 UHC backend -> Restart-Limbo -> 26.3 UHC backend!
    let cver = ProtocolVersion::V1_21_4;
    let bver = ProtocolVersion::V26_3;

    // Spawn UHC backend boot #1: sends `ARM|&c&lReiniciando servidor UHC...`, then crashes (abrupt drop)!
    let (crash_go_tx, crash_go_rx) = tokio::sync::oneshot::channel::<()>();
    let backend1 = tokio::spawn(async move {
        let (stream, _) = uhc_listener_1.accept().await.unwrap();
        let mut bconn = accept_mock_backend_conn(stream, None, "UHC_BOOT_1").await.unwrap();
        // Send UHC WASM `beichen:restart_limbo` ARM packet
        let cp_id = maps.play_s2c(bver, PlayClientbound::CustomPayload).unwrap();
        let mut body = Vec::new();
        mc_protocol::write_utf8(&mut body, RESTART_LIMBO_CHANNEL, 32767);
        body.extend_from_slice(b"ARM|&c&lReiniciando servidor UHC...");
        bconn.write_packet(cp_id, &body).await.unwrap();
        // Wait for test signal, then abruptly crash (drop socket + listener)!
        let _ = crash_go_rx.await;
        drop(bconn);
        drop(uhc_listener_1);
    });

    // Connect 1.21.4 client -> reaches Play on UHC boot #1
    let mut client = mock_client_login_to_config(proxy.local_addr, cver, "CrashSurvivor").await;
    mock_client_complete_config(&mut client, cver).await;

    let schat_c = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
    let cp_c = maps.play_s2c(cver, PlayClientbound::CustomPayload).unwrap();
    let start_cfg_c = maps.play_s2c(cver, PlayClientbound::StartConfiguration).unwrap();
    let cfg_ack_c = maps.play_c2s(cver, PlayServerbound::ConfigurationAcknowledged).unwrap();
    let chunk_c = maps.play_s2c(cver, PlayClientbound::LevelChunkWithLight).unwrap();
    let title_c = maps.play_s2c(cver, PlayClientbound::SetTitleText).unwrap();
    let title_anim_c = maps.play_s2c(cver, PlayClientbound::SetTitlesAnimation).unwrap();
    let pos_c = maps.play_s2c(cver, PlayClientbound::PlayerPosition).unwrap();
    let clear_titles_c = maps.play_s2c(cver, PlayClientbound::ClearTitles).unwrap();
    let move_pos_c = maps.play_c2s(cver, PlayServerbound::MovePlayerPos).unwrap();

    // Confirm boot #1 greeting arrives and internal `beichen:restart_limbo` was NOT leaked!
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cp_c {
            let mut r = p.body.as_ref();
            let ch = mc_protocol::read_utf8(&mut r, 32767).unwrap_or_default();
            assert_ne!(ch, RESTART_LIMBO_CHANNEL, "internal channel must never leak to client");
        } else if p.id == schat_c {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            if txt == "UHC_BOOT_1" {
                break;
            }
        }
    }

    // Trigger abrupt UHC crash!
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = crash_go_tx.send(());
    backend1.await.unwrap();

    // Client MUST receive StartConfiguration (NOT Play Disconnect!) and enter Restart-Limbo!
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        assert_ne!(
            Some(p.id),
            maps.play_s2c(cver, PlayClientbound::Disconnect),
            "client must NEVER be booted to multiplayer menu on UHC crash!"
        );
        if p.id == start_cfg_c {
            client.write_packet(cfg_ack_c, &[]).await.unwrap();
            break;
        }
    }
    mock_client_complete_config(&mut client, cver).await;

    // Inspect Restart-Limbo Play packets: 9 End platform chunks + Title `Reiniciando servidor UHC...` + persistent stay!
    let mut limbo_chunks = 0usize;
    let mut saw_uhc_title = false;
    let mut saw_persistent_stay = false;
    while !(limbo_chunks >= 9 && saw_uhc_title && saw_persistent_stay) {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == chunk_c {
            limbo_chunks += 1;
        } else if p.id == title_anim_c {
            let mut r = p.body.as_ref();
            let _fade_in = i32::decode(&mut r).unwrap();
            let stay = i32::decode(&mut r).unwrap();
            if stay >= 60_000 {
                saw_persistent_stay = true;
            }
        } else if p.id == title_c {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            assert_eq!(txt, "Reiniciando servidor UHC...");
            saw_uhc_title = true;
        }
    }

    // Verify void-fall safety net on the floating sanctuary platform: walking off (y=50) bounces back to (8.5, 64.0, 8.5)!
    let mut mv = Vec::new();
    8.5f64.encode(&mut mv);
    50.0f64.encode(&mut mv);
    8.5f64.encode(&mut mv);
    0u8.encode(&mut mv);
    client.write_packet(move_pos_c, &mv).await.unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == pos_c {
            let mut r = p.body.as_ref();
            let tp_id = read_varint(&mut r).unwrap();
            let x = f64::decode(&mut r).unwrap();
            let y = f64::decode(&mut r).unwrap();
            let z = f64::decode(&mut r).unwrap();
            assert!(tp_id >= 2, "expected safety-net teleport");
            assert!((x - 8.5).abs() < 0.01 && (y - 64.0).abs() < 0.01 && (z - 8.5).abs() < 0.01);
            break;
        }
    }

    // Bring UHC backend boot #2 back online on the exact same port!
    let uhc_listener_2 = TcpListener::bind(uhc_addr).await.unwrap();
    let backend2 = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = uhc_listener_2.accept().await else { break };
            if let Some(_bconn) = accept_mock_backend_conn(stream, None, "UHC_BOOT_2").await {
                tokio::time::sleep(Duration::from_millis(500)).await;
                break;
            }
        }
    });

    // Proxy must clear titles, send StartConfiguration, and auto-rejoin client onto UHC boot #2!
    let mut saw_clear = false;
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == clear_titles_c {
            saw_clear = true;
        } else if p.id == start_cfg_c {
            client.write_packet(cfg_ack_c, &[]).await.unwrap();
            break;
        }
    }
    assert!(saw_clear, "Restart-Limbo should clear titles before rejoining UHC");
    mock_client_complete_config(&mut client, cver).await;

    // Verify we landed cleanly on UHC boot #2!
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == schat_c {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            if txt == "UHC_BOOT_2" {
                break;
            }
        }
    }

    drop(client);
    backend2.await.unwrap();
    proxy.shutdown().await;
}

#[tokio::test]
async fn restart_limbo_handles_uhc_wasm_enter_shutdown_kick_vs_ban_and_initial_offline() {
    let _via_maps = require_via_mappings!();
    use beichen_proxy::config::ForwardingMode;
    use beichen_proxy::limbo::RESTART_LIMBO_CHANNEL;

    let uhc_listener_1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uhc_addr = uhc_listener_1.local_addr().unwrap();

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("uhc".into(), uhc_addr.to_string());
    cfg.servers.try_order = vec!["uhc".into()];
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.via.backend_protocols.insert("uhc".into(), 777);
    cfg.limbo.enabled = true;
    cfg.limbo.reconnect_on_backend_drop = true;
    cfg.limbo.restart_servers = vec!["uhc".into()];
    cfg.limbo.reconnect_on_initial_offline = true;
    cfg.limbo.reconnect_poll_ms = 100;
    cfg.limbo.reconnect_min_wait_ms = 100;
    cfg.limbo.reconnect_ready_delay_ms = 0;
    cfg.limbo.reconnect_max_wait_secs = 20;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;

    // Boot #1 serves 2 players:
    // - Player "Graceful": receives UHC WASM `ENTER|&c&lReiniciando servidor UHC...`
    // - Player "BannedGuy": receives explicit Play Disconnect("Has sido expulsado por un moderador")
    let backend1 = tokio::spawn(async move {
        let mut conns = Vec::new();
        for _ in 0..2 {
            let (stream, _) = uhc_listener_1.accept().await.unwrap();
            if let Some(c) = accept_mock_backend_conn(stream, None, "BOOT_1").await {
                conns.push(c);
            }
        }
        // First connection -> explicit kick (must pass through, NOT limbo!)
        let disc_id = maps.play_s2c(ver, PlayClientbound::Disconnect).unwrap();
        let mut db = Vec::new();
        beichen_via::wire::write_nbt(
            &mut db,
            &mc_nbt::Tag::String("Has sido expulsado por un moderador".to_owned()),
        );
        conns[0].write_packet(disc_id, &db).await.unwrap();

        // Second connection -> UHC WASM `ENTER` handoff (must enter Restart-Limbo!)
        let cp_id = maps.play_s2c(ver, PlayClientbound::CustomPayload).unwrap();
        let mut cb = Vec::new();
        mc_protocol::write_utf8(&mut cb, RESTART_LIMBO_CHANNEL, 32767);
        cb.extend_from_slice(b"ENTER|&c&lReiniciando servidor UHC...");
        conns[1].write_packet(cp_id, &cb).await.unwrap();

        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(conns);
        drop(uhc_listener_1);
    });

    let mut kicked_client = mock_client_login_to_config(proxy.local_addr, ver, "BannedGuy").await;
    mock_client_complete_config(&mut kicked_client, ver).await;

    let mut graceful_client = mock_client_login_to_config(proxy.local_addr, ver, "Graceful").await;
    mock_client_complete_config(&mut graceful_client, ver).await;

    // 1. "BannedGuy" receives the real Play Disconnect (NOT trapped in limbo!)
    let disc_id = maps.play_s2c(ver, PlayClientbound::Disconnect).unwrap();
    loop {
        let p = kicked_client.read_packet().await.unwrap().unwrap();
        if p.id == disc_id {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            assert!(txt.contains("Has sido expulsado"), "unexpected kick text: {txt}");
            break;
        }
    }
    drop(kicked_client);

    // 2. "Graceful" transitions straight to Restart-Limbo with title `Reiniciando servidor UHC...`!
    let start_cfg = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();
    let cfg_ack = maps.play_c2s(ver, PlayServerbound::ConfigurationAcknowledged).unwrap();
    let title_id = maps.play_s2c(ver, PlayClientbound::SetTitleText).unwrap();
    let schat_id = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();

    loop {
        let p = graceful_client.read_packet().await.unwrap().unwrap();
        if p.id == start_cfg {
            graceful_client.write_packet(cfg_ack, &[]).await.unwrap();
            break;
        }
    }
    mock_client_complete_config(&mut graceful_client, ver).await;
    loop {
        let p = graceful_client.read_packet().await.unwrap().unwrap();
        if p.id == title_id {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            assert_eq!(txt, "Reiniciando servidor UHC...");
            break;
        }
    }
    backend1.await.unwrap();

    // 3. While UHC is STILL offline, a brand-new player ("FreshJoiner") connects -> caught in Restart-Limbo from Config!
    let mut fresh_client = mock_client_login_to_config(proxy.local_addr, ver, "FreshJoiner").await;
    mock_client_complete_config(&mut fresh_client, ver).await;
    loop {
        let p = fresh_client.read_packet().await.unwrap().unwrap();
        if p.id == title_id {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
            assert_eq!(txt, "Reiniciando servidor UHC...");
            break;
        }
    }

    // 4. Bring UHC boot #2 online and verify BOTH "Graceful" and "FreshJoiner" auto-rejoin via ONE shared probe!
    let status_probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probes_clone = std::sync::Arc::clone(&status_probes);
    let uhc_listener_2 = TcpListener::bind(uhc_addr).await.unwrap();
    let backend2 = tokio::spawn(async move {
        let mut joined = 0usize;
        while joined < 2 {
            let Ok((stream, _)) = uhc_listener_2.accept().await else { break };
            if accept_mock_backend_conn(stream, Some(&probes_clone), "BOOT_2").await.is_some() {
                joined += 1;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    for c in [&mut graceful_client, &mut fresh_client] {
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == start_cfg {
                c.write_packet(cfg_ack, &[]).await.unwrap();
                break;
            }
        }
        mock_client_complete_config(c, ver).await;
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == schat_id {
                let mut r = p.body.as_ref();
                let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
                if txt == "BOOT_2" {
                    break;
                }
            }
        }
    }

    backend2.await.unwrap();
    let probe_count = status_probes.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        (1..=3).contains(&probe_count),
        "shared coordinator should run O(1) probes, saw {probe_count}"
    );

    drop(graceful_client);
    drop(fresh_client);
    proxy.shutdown().await;
}

#[tokio::test]
async fn restart_limbo_shared_probe_and_staggered_reconnect_for_12_players() {
    let _via_maps = require_via_mappings!();
    use beichen_proxy::config::ForwardingMode;

    // Start with UHC offline so all 12 players park simultaneously in Restart-Limbo!
    let probe_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uhc_addr = probe_listener.local_addr().unwrap();
    drop(probe_listener);

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("uhc".into(), uhc_addr.to_string());
    cfg.servers.try_order = vec!["uhc".into()];
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.via.backend_protocols.insert("uhc".into(), 777);
    cfg.limbo.enabled = true;
    cfg.limbo.reconnect_on_backend_drop = true;
    cfg.limbo.restart_servers = vec!["uhc".into()];
    cfg.limbo.reconnect_on_initial_offline = true;
    cfg.limbo.reconnect_poll_ms = 120;
    cfg.limbo.reconnect_min_wait_ms = 100;
    cfg.limbo.reconnect_ready_delay_ms = 0;
    cfg.limbo.reconnect_batch_size = 4;
    cfg.limbo.reconnect_batch_interval_ms = 60;
    cfg.limbo.reconnect_max_wait_secs = 20;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;
    let title_id = maps.play_s2c(ver, PlayClientbound::SetTitleText).unwrap();
    let start_cfg = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();
    let cfg_ack = maps.play_c2s(ver, PlayServerbound::ConfigurationAcknowledged).unwrap();
    let schat_id = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();

    // Park 12 players in Restart-Limbo simultaneously
    let mut clients = Vec::with_capacity(12);
    for i in 0..12 {
        let mut c = mock_client_login_to_config(proxy.local_addr, ver, &format!("UhcP{i}")).await;
        mock_client_complete_config(&mut c, ver).await;
        loop {
            let p = c.read_packet().await.unwrap().unwrap();
            if p.id == title_id {
                break;
            }
        }
        clients.push(c);
    }

    // Bring UHC back up and count Status probes + logins!
    let status_probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probes_clone = std::sync::Arc::clone(&status_probes);
    let joined_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let joined_clone = std::sync::Arc::clone(&joined_count);
    let uhc_listener = TcpListener::bind(uhc_addr).await.unwrap();
    let backend = tokio::spawn(async move {
        let mut conn_tasks = Vec::new();
        while joined_clone.load(std::sync::atomic::Ordering::SeqCst) < 12 {
            let accept_res = tokio::time::timeout(Duration::from_secs(5), uhc_listener.accept()).await;
            let Ok(Ok((stream, _))) = accept_res else { break };
            let pclone = std::sync::Arc::clone(&probes_clone);
            let jclone = std::sync::Arc::clone(&joined_clone);
            conn_tasks.push(tokio::spawn(async move {
                if let Some(_conn) = accept_mock_backend_conn(stream, Some(&pclone), "CROWD_OK").await {
                    jclone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            }));
        }
        for t in conn_tasks {
            let _ = t.await;
        }
    });

    // Drive all 12 clients concurrently through auto-rejoin
    let mut handles = Vec::with_capacity(12);
    for mut c in clients {
        handles.push(tokio::spawn(async move {
            loop {
                let p = c.read_packet().await.unwrap().unwrap();
                if p.id == start_cfg {
                    c.write_packet(cfg_ack, &[]).await.unwrap();
                    break;
                }
            }
            mock_client_complete_config(&mut c, ver).await;
            loop {
                let p = c.read_packet().await.unwrap().unwrap();
                if p.id == schat_id {
                    let mut r = p.body.as_ref();
                    let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap()).unwrap().to_plain();
                    if txt == "CROWD_OK" {
                        break;
                    }
                }
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }
    backend.await.unwrap();

    let probe_count = status_probes.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        (1..=4).contains(&probe_count),
        "12 waiting players must share 1 O(1) probe, saw {probe_count} status pings!"
    );

    proxy.shutdown().await;
}

// =============================================================================
// Security Regression E2E Tests
// =============================================================================

#[tokio::test]
async fn security_bp_c1_auth_limbo_duplicate_and_dropped_forcelogin_never_authenticates() {
    let _via_maps = require_via_mappings!();
    let dir = tempfile::tempdir().unwrap();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let backend_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let backend_hits_c = backend_hits.clone();
    let backend_task = tokio::spawn(async move {
        while let Ok((stream, _)) = backend_listener.accept().await {
            backend_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = accept_mock_backend_conn(stream, None, "BACKEND_AUTHENTICATED").await;
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("lobby".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["lobby".into()];
    cfg.antibot.enabled = false;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = format!("sqlite:{}", dir.path().join("auth.db").display());
    cfg.auth.auth_timeout_secs = 30;
    cfg.auth.session_ttl_secs = 0;
    cfg.auth.bruteforce_max_attempts = 5;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    // Pre-register VictimAdmin so they must authenticate in Auth Limbo
    let _ = proxy
        .state
        .auth
        .register_cracked("VictimAdmin", "SuperSecret123!", ip, true)
        .await;

    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;

    // 1. Client 1 connects and enters Auth Limbo
    let mut c1 = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    let mut hs = Vec::new();
    VarInt(ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    c1.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "VictimAdmin");
    beichen_proxy::crypto::offline_uuid("VictimAdmin").encode(&mut hello);
    c1.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();

    loop {
        let p = c1.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            c1.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    c1.write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    mock_client_complete_config(&mut c1, ver).await;

    // Wait until Client 1 is registered in Auth Limbo
    tokio::time::timeout(Duration::from_secs(3), async {
        while !proxy.state.is_in_auth_limbo("VictimAdmin") {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("Client 1 must register in Auth Limbo");

    // 2. Concurrent Client 2 connects with the SAME username -> must be rejected at Login
    let mut c2 = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    c2.write_packet(0, &hs).await.unwrap();
    c2.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();
    let p2 = c2.read_packet().await.unwrap().expect("Client 2 must receive LoginDisconnect");
    assert_eq!(
        Some(p2.id),
        maps.login_s2c(ver, LoginClientbound::LoginDisconnect),
        "duplicate connection during Auth Limbo must receive LoginDisconnect"
    );
    assert!(
        proxy.state.is_in_auth_limbo("VictimAdmin"),
        "Client 1 must remain safely in Auth Limbo after duplicate attempt"
    );
    assert_eq!(backend_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 3. Explicitly drop Client 1's oneshot forcelogin sender -> Client 1 MUST disconnect, NEVER authenticate!
    {
        let dropped = proxy.state.limbo_forcelogin.lock().remove("victimadmin");
        assert!(dropped.is_some(), "expected active limbo_forcelogin entry");
        drop(dropped);
    }

    let play_disc = maps.play_s2c(ver, PlayClientbound::Disconnect);
    let disconnected = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match c1.read_packet().await {
                Ok(None) | Err(_) => return true,
                Ok(Some(pkt)) if Some(pkt.id) == play_disc => return true,
                Ok(Some(_)) => continue,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(disconnected, "dropping forcelogin sender must disconnect Client 1");

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        backend_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "[BP-C1] dropped forcelogin sender must NEVER authenticate client to backend!"
    );

    backend_task.abort();
    proxy.shutdown().await;
}

#[tokio::test]
async fn security_cb_h1_and_cb_m2_strips_spoofed_c2s_reserved_channels_in_config_and_play() {
    let _via_maps = require_via_mappings!();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<(Vec<String>, Vec<String>)>();
    let backend_task = tokio::spawn(async move {
        let maps = ViaMappings::global();
        let bver = ProtocolVersion::V26_3;
        let mut conn = loop {
            let (stream, _) = backend_listener.accept().await.unwrap();
            let mut c = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
            let Some(hs) = c.read_packet().await.unwrap() else { continue };
            let mut hr = hs.body.as_ref();
            let _proto = read_varint(&mut hr).unwrap();
            let _host = read_str(&mut hr).unwrap();
            let _port = u16::decode(&mut hr).unwrap();
            let next_state = read_varint(&mut hr).unwrap();
            if next_state == 1 {
                let _ = c.read_packet().await;
                let mut sb = Vec::new();
                mc_protocol::write_utf8(&mut sb, r#"{"version":{"name":"26.3","protocol":777},"players":{"max":10,"online":0},"description":{"text":"OK"}}"#, 32767);
                let _ = c.write_packet(0, &sb).await;
                continue;
            }
            break c;
        };

        // Hello
        let hello = conn.read_packet().await.unwrap().unwrap();
        let mut r = hello.body.as_ref();
        let uname = read_str(&mut r).unwrap();
        let uuid = Uuid::decode(&mut r).unwrap();
        let mut fin = Vec::new();
        uuid.encode(&mut fin);
        write_str(&mut fin, &uname);
        write_varint(&mut fin, 0);
        Uuid::new_v4().encode(&mut fin); // 26.2+ session_id
        conn.write_packet(maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap(), &fin)
            .await
            .unwrap();
        let _ack = conn.read_packet().await.unwrap().unwrap();

        // Configuration: collect client C2S CustomPayloads until FinishConfiguration ack
        let cfg_cp_c2s = maps.config_c2s(bver, ConfigServerbound::CustomPayload).unwrap();
        let cfg_fin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
        let cfg_fin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
        // Wait briefly for client config payloads before finishing config
        let mut cfg_channels = Vec::new();
        let cfg_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        while let Ok(Ok(Some(p))) =
            tokio::time::timeout_at(cfg_deadline, conn.read_packet()).await
        {
            if p.id == cfg_cp_c2s {
                let mut pr = p.body.as_ref();
                if let Ok(ch) = read_str(&mut pr) {
                    cfg_channels.push(ch);
                }
            }
        }
        conn.write_packet(cfg_fin_s2c, &[]).await.unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == cfg_cp_c2s {
                let mut pr = p.body.as_ref();
                if let Ok(ch) = read_str(&mut pr) {
                    cfg_channels.push(ch);
                }
            } else if p.id == cfg_fin_c2s {
                break;
            }
        }

        // Send minimal SystemChat marker to let client know backend is in Play
        let schat = maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap();
        let mut sb = Vec::new();
        mc_nbt::write_network(&mc_protocol::text::Text::literal("PLAY_READY").to_nbt(), &mut sb).unwrap();
        false.encode(&mut sb);
        conn.write_packet(schat, &sb).await.unwrap();

        let play_cp_c2s = maps.play_c2s(bver, PlayServerbound::CustomPayload).unwrap();
        let mut play_channels = Vec::new();
        let play_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while let Ok(Ok(Some(p))) =
            tokio::time::timeout_at(play_deadline, conn.read_packet()).await
        {
            if p.id == play_cp_c2s {
                let mut pr = p.body.as_ref();
                if let Ok(ch) = read_str(&mut pr) {
                    let done = ch == "custom:sentinel_done";
                    play_channels.push(ch);
                    if done {
                        break;
                    }
                }
            }
        }
        let _ = seen_tx.send((cfg_channels, play_channels));
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.antibot.enabled = false;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.telemetry.tcp_info_enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;

    let mut c = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    let mut hs = Vec::new();
    VarInt(ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    c.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "Spoofer");
    beichen_proxy::crypto::offline_uuid("Spoofer").encode(&mut hello);
    c.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();

    loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            c.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    c.write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();

    // Send spoofed reserved channels + 1 legit channel during Configuration!
    let cfg_cp_c2s = maps.config_c2s(ver, ConfigServerbound::CustomPayload).unwrap();
    for ch in ["sr:messagechannel", "beichen:tcp_info", "BungeeCord", "bungeecord:main", "minecraft:brand"] {
        let mut b = Vec::new();
        write_str(&mut b, ch);
        b.extend_from_slice(b"payload");
        c.write_packet(cfg_cp_c2s, &b).await.unwrap();
    }
    mock_client_complete_config(&mut c, ver).await;

    // Wait for backend PLAY_READY
    let schat = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();
    loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if p.id == schat {
            break;
        }
    }

    // Send spoofed reserved channels + 1 legit sentinel during Play!
    let play_cp_c2s = maps.play_c2s(ver, PlayServerbound::CustomPayload).unwrap();
    for ch in [
        "sr:messagechannel",
        "SR:MessageChannel",
        "beichen:tcp_info",
        "BungeeCord",
        "bungeecord:main",
        "velocity:player_info",
        "beichen:restart_limbo",
        "custom:sentinel_done",
    ] {
        let mut b = Vec::new();
        write_str(&mut b, ch);
        b.extend_from_slice(b"spoof");
        c.write_packet(play_cp_c2s, &b).await.unwrap();
    }

    let (cfg_channels, play_channels) = tokio::time::timeout(Duration::from_secs(5), seen_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(cfg_channels.iter().any(|ch| ch == "minecraft:brand"), "legit brand must pass: {cfg_channels:?}");
    for forbidden in ["sr:messagechannel", "beichen:tcp_info", "bungeecord", "bungeecord:main"] {
        assert!(
            !cfg_channels.iter().any(|ch| ch.eq_ignore_ascii_case(forbidden)),
            "[CB-H1/CB-M2] config phase leaked reserved channel {forbidden}: {cfg_channels:?}"
        );
        assert!(
            !play_channels.iter().any(|ch| ch.eq_ignore_ascii_case(forbidden)),
            "[CB-H1/CB-M2] play phase leaked reserved channel {forbidden}: {play_channels:?}"
        );
    }
    assert!(play_channels.iter().any(|ch| ch == "custom:sentinel_done"), "legit play channel must pass: {play_channels:?}");

    drop(c);
    backend_task.await.unwrap();
    proxy.shutdown().await;
}

#[tokio::test]
async fn security_bp_h4_restart_limbo_enforces_server_and_hub_permissions() {
    let _via_maps = require_via_mappings!();
    let dir = tempfile::tempdir().unwrap();
    let lp_path = dir.path().join("lp.db");
    let user_u = beichen_proxy::crypto::offline_uuid("NoSwitchUser");
    {
        let conn = rusqlite::Connection::open(&lp_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE luckperms_players (uuid TEXT PRIMARY KEY, username TEXT NOT NULL, primary_group TEXT NOT NULL);
             CREATE TABLE luckperms_groups (name TEXT PRIMARY KEY);
             CREATE TABLE luckperms_group_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE luckperms_user_permissions (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL, permission TEXT NOT NULL, value INTEGER NOT NULL, server TEXT NOT NULL DEFAULT 'global', world TEXT NOT NULL DEFAULT 'global', expiry INTEGER NOT NULL DEFAULT 0, contexts TEXT NOT NULL DEFAULT '{}');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'noswitchuser', 'restricted')",
            [user_u.hyphenated().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO luckperms_user_permissions (uuid, permission, value) VALUES (?1, 'group.restricted', 1)",
            [user_u.hyphenated().to_string()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO luckperms_groups VALUES ('restricted');
             INSERT INTO luckperms_group_permissions (name, permission, value) VALUES
               ('restricted', 'beichen.proxy.server', 0),
               ('restricted', 'velocity.command.server', 0),
               ('restricted', 'beichen.proxy.hub', 0);",
        )
        .unwrap();
    }

    // Reserve a dead port for `uhc` so initial join enters Restart-Limbo, and listen on `hub`
    let dead_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_l.local_addr().unwrap();
    drop(dead_l);

    let hub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    let hub_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hub_hits_c = hub_hits.clone();
    let hub_task = tokio::spawn(async move {
        while let Ok((stream, _)) = hub_listener.accept().await {
            hub_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = accept_mock_backend_conn(stream, None, "HUB_REACHED").await;
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("uhc".into(), dead_addr.to_string());
    cfg.servers.backends.insert("hub".into(), hub_addr.to_string());
    cfg.servers.try_order = vec!["uhc".into()];
    cfg.antibot.enabled = false;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.luckperms.enabled = true;
    cfg.luckperms.database = format!("sqlite:{}", lp_path.display());
    cfg.limbo.reconnect_on_initial_offline = true;
    cfg.limbo.reconnect_max_wait_secs = 20;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;

    let mut c = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    let mut hs = Vec::new();
    VarInt(ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    c.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "NoSwitchUser");
    user_u.encode(&mut hello);
    c.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();

    loop {
        let p = c.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            c.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    c.write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    mock_client_complete_config(&mut c, ver).await;

    let cmd_c2s = maps.play_c2s(ver, PlayServerbound::ChatCommand).unwrap();
    let schat = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();

    for cmd in ["server hub", "hub"] {
        let mut b = Vec::new();
        write_str(&mut b, cmd);
        c.write_packet(cmd_c2s, &b).await.unwrap();

        let reply = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let p = c.read_packet().await.unwrap().unwrap();
                if p.id == schat {
                    let mut r = p.body.as_ref();
                    let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                        .unwrap()
                        .to_plain();
                    if txt.contains("No tienes permiso") || txt.contains("bloqueado") {
                        return txt;
                    }
                }
            }
        })
        .await
        .expect("Restart-Limbo must send permission denial message");
        assert!(reply.contains("No tienes permiso"), "unexpected reply for /{cmd}: {reply}");
    }

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        hub_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "[BP-H4] unauthorized player must NOT switch to hub from Restart-Limbo!"
    );

    drop(c);
    hub_task.abort();
    proxy.shutdown().await;
}

#[tokio::test]
async fn security_bp_m2_deferred_kick_existing_and_bp_h8_untrusted_haproxy_rejected() {
    let _via_maps = require_via_mappings!();
    // Part A ([BP-M2]): With kick_existing_players = true, an unauthenticated / banned second
    // connection for an online player MUST NOT kick the legitimate already-authenticated session!
    let dir = tempfile::tempdir().unwrap();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (keep_tx, mut keep_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let backend_task = tokio::spawn(async move {
        while let Ok((stream, _)) = backend_listener.accept().await {
            if let Some(mut bconn) = accept_mock_backend_conn(stream, None, "ONLINE_VIP_READY").await
            {
                let maps = ViaMappings::global();
                let schat = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SystemChat).unwrap();
                if keep_rx.recv().await.is_some() {
                    let mut sb = Vec::new();
                    mc_nbt::write_network(&mc_protocol::text::Text::literal("STILL_ALIVE").to_nbt(), &mut sb).unwrap();
                    false.encode(&mut sb);
                    let _ = bconn.write_packet(schat, &sb).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                break;
            }
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("lobby".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["lobby".into()];
    cfg.antibot.enabled = false;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.kick_existing_players = true;
    cfg.auth.force_single_session = false;
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = format!("sqlite:{}", dir.path().join("auth.db").display());
    cfg.auth.auth_timeout_secs = 20;
    cfg.auth.session_ttl_secs = 0;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let _ = proxy
        .state
        .auth
        .register_cracked("OnlineVip", "RealPass123!", ip, true)
        .await;

    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;
    let schat = maps.play_s2c(ver, PlayClientbound::SystemChat).unwrap();
    let cmd_c2s = maps.play_c2s(ver, PlayServerbound::ChatCommand).unwrap();
    let start_cfg = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();
    let ack_cfg = maps.play_c2s(ver, PlayServerbound::ConfigurationAcknowledged).unwrap();

    // Legitimate OnlineVip logs in and reaches backend Play
    let mut vip = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    let mut hs = Vec::new();
    VarInt(ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    vip.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "OnlineVip");
    beichen_proxy::crypto::offline_uuid("OnlineVip").encode(&mut hello);
    vip.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();
    loop {
        let p = vip.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            vip.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    vip.write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    mock_client_complete_config(&mut vip, ver).await;

    let mut login_cmd = Vec::new();
    write_str(&mut login_cmd, "login RealPass123!");
    vip.write_packet(cmd_c2s, &login_cmd).await.unwrap();
    loop {
        let p = vip.read_packet().await.unwrap().unwrap();
        if p.id == start_cfg {
            vip.write_packet(ack_cfg, &[]).await.unwrap();
            break;
        }
    }
    mock_client_complete_config(&mut vip, ver).await;
    loop {
        let p = vip.read_packet().await.unwrap().unwrap();
        if p.id == schat {
            let mut r = p.body.as_ref();
            let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                .unwrap()
                .to_plain();
            if txt == "ONLINE_VIP_READY" {
                break;
            }
        }
    }

    // Attacker connects as OnlineVip, enters Auth Limbo, sends WRONG password, then disconnects
    let mut attacker = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    attacker.write_packet(0, &hs).await.unwrap();
    attacker
        .write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();
    loop {
        let p = attacker.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            attacker.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    attacker
        .write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    mock_client_complete_config(&mut attacker, ver).await;
    let mut bad_cmd = Vec::new();
    write_str(&mut bad_cmd, "login WrongPassword!");
    attacker.write_packet(cmd_c2s, &bad_cmd).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    drop(attacker);

    // OnlineVip MUST still be connected and receive STILL_ALIVE from the backend!
    keep_tx.send(()).unwrap();
    let got_alive = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let Some(p) = vip.read_packet().await.unwrap() else {
                return false;
            };
            if p.id == schat {
                let mut r = p.body.as_ref();
                let txt = mc_protocol::text::Text::from_nbt(&mc_nbt::read_network(&mut r).unwrap())
                    .unwrap()
                    .to_plain();
                if txt == "STILL_ALIVE" {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        got_alive,
        "[BP-M2] unauthenticated attacker must NOT kick online player before clearing auth!"
    );

    drop(vip);
    backend_task.await.unwrap();
    proxy.shutdown().await;

    // Part B ([BP-H8]): Untrusted peer attempting HAProxy PROXY protocol spoofing is rejected immediately!
    let mut hcfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    hcfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    hcfg.servers.try_order = vec!["main".into()];
    hcfg.advanced.haproxy_protocol = true;
    hcfg.advanced.haproxy_trusted_proxies = vec!["10.99.0.1/32".into()]; // 127.0.0.1 is NOT trusted!
    hcfg.antibot.enabled = false;
    hcfg.auth.mode = AuthMode::Disabled;
    hcfg.skins.enabled = false;

    let hproxy = RunningProxy::start(hcfg, None).await.unwrap();
    let mut spoof_stream = TcpStream::connect(hproxy.local_addr).await.unwrap();
    // Send valid HAProxy v1 header claiming client IP 1.2.3.4 from untrusted peer 127.0.0.1
    spoof_stream
        .write_all(b"PROXY TCP4 1.2.3.4 127.0.0.1 55555 25577\r\n")
        .await
        .unwrap();
    let mut probe_buf = [0u8; 16];
    let res = tokio::time::timeout(Duration::from_secs(2), spoof_stream.read(&mut probe_buf))
        .await
        .expect("untrusted HAProxy peer must be closed promptly");
    assert!(
        matches!(res, Ok(0) | Err(_)),
        "[BP-H8] untrusted HAProxy peer must be immediately closed (EOF or RST), got {res:?}"
    );
    hproxy.shutdown().await;
}

#[tokio::test]
async fn security_bp_m3_antibot_rejects_static_tp1_and_bp_h5_bruteforce_isolation_and_unblock() {
    let _via_maps = require_via_mappings!();
    // Part A ([BP-M3]): Anti-bot Limbo rejects bots sending static AcceptTeleportation(1) + MovePlayerPos!
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("lobby".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["lobby".into()];
    cfg.antibot.enabled = true;
    cfg.antibot.verify_bot_challenge = beichen_proxy::config::BotVerifyMode::Always;
    cfg.antibot.verify_timeout_secs = 1;
    cfg.antibot.connections_per_ip_per_minute = 50;
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.advanced.login_ratelimit = 0;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();
    let ver = ProtocolVersion::V26_3;

    let mut bot = McConn::new(
        TcpStream::connect(proxy.local_addr).await.unwrap(),
        Duration::from_secs(5),
        PacketLimiter::unlimited(),
    );
    let mut hs = Vec::new();
    VarInt(ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    bot.write_packet(0, &hs).await.unwrap();
    let mut hello = Vec::new();
    write_str(&mut hello, "FakeBot");
    beichen_proxy::crypto::offline_uuid("FakeBot").encode(&mut hello);
    bot.write_packet(maps.login_c2s(ver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();
    loop {
        let p = bot.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            bot.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(ver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    bot.write_packet(maps.login_c2s(ver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();
    mock_client_complete_config(&mut bot, ver).await;

    // Send legacy static AcceptTeleportation(1) + MovePlayerPos(0.5, 64.0, 0.5) (NO matching randomized tp_id / KeepAlive!)
    let mut static_tp = Vec::new();
    write_varint(&mut static_tp, 1);
    bot.write_packet(maps.play_c2s(ver, PlayServerbound::AcceptTeleportation).unwrap(), &static_tp)
        .await
        .unwrap();
    let mut mv = Vec::new();
    0.5f64.encode(&mut mv);
    64.0f64.encode(&mut mv);
    0.5f64.encode(&mut mv);
    0u8.encode(&mut mv);
    bot.write_packet(maps.play_c2s(ver, PlayServerbound::MovePlayerPos).unwrap(), &mv)
        .await
        .unwrap();

    let start_cfg = maps.play_s2c(ver, PlayClientbound::StartConfiguration).unwrap();
    let play_disc = maps.play_s2c(ver, PlayClientbound::Disconnect);
    let rejected = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            match bot.read_packet().await {
                Ok(None) | Err(_) => return true,
                Ok(Some(p)) if Some(p.id) == play_disc => return true,
                Ok(Some(p)) if p.id == start_cfg => return false,
                Ok(Some(_)) => continue,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(rejected, "[BP-M3] static tp_id=1 + MovePlayerPos must NOT pass anti-bot Limbo!");
    assert!(proxy.state.firewall.needs_bot_verification("127.0.0.1".parse().unwrap()));
    proxy.shutdown().await;

    // Part B ([BP-H5]): Brute-force TempIpBan must NOT lock out victim username from another IP,
    // AND `/beichenauth unblock <ip>` must revoke BOTH in-memory block and persisted TempIpBan!
    let dir = tempfile::tempdir().unwrap();
    let mut bcfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    bcfg.servers.backends.insert("lobby".into(), "127.0.0.1:1".into());
    bcfg.servers.try_order = vec!["lobby".into()];
    bcfg.antibot.enabled = false;
    bcfg.skins.enabled = false;
    bcfg.bans.enabled = true;
    bcfg.bans.database = "memory".into();
    bcfg.auth.mode = AuthMode::Offline;
    bcfg.auth.database = format!("sqlite:{}", dir.path().join("auth.db").display());
    bcfg.auth.bruteforce_max_attempts = 2;
    bcfg.auth.bruteforce_tempban_secs = 300;

    let bproxy = RunningProxy::start(bcfg, None).await.unwrap();
    let attacker_ip: std::net::IpAddr = "198.51.100.77".parse().unwrap();
    let victim_ip: std::net::IpAddr = "203.0.113.42".parse().unwrap();
    let victim_uuid = beichen_proxy::crypto::offline_uuid("InnocentPlayer");

    // Issue the same TempIpBan created by Auth Limbo brute-force handler
    bproxy
        .state
        .bans
        .punish(
            "[bruteforce]",
            &attacker_ip.to_string(),
            "Auto-IPBan brute force targeting InnocentPlayer",
            beichen_bans::PunishmentType::TempIpBan,
            Some(300_000),
            "BeichenAuth",
            None,
            false,
        )
        .await
        .unwrap();

    // Attacker IP is banned (both IPv4 and IPv4-mapped IPv6 [BP-H6])
    let attacker_v6_mapped: std::net::IpAddr = "::ffff:198.51.100.77".parse().unwrap();
    assert!(
        matches!(
            bproxy
                .state
                .bans
                .check_login_ban("OtherName", victim_uuid, attacker_ip)
                .await,
            beichen_bans::BanCheckResult::Banned(_)
        ),
        "attacker IP must be banned"
    );
    assert!(
        matches!(
            bproxy
                .state
                .bans
                .check_login_ban("OtherName", victim_uuid, attacker_v6_mapped)
                .await,
            beichen_bans::BanCheckResult::Banned(_)
        ),
        "[BP-H6] IPv4-mapped IPv6 attacker address must also match TempIpBan"
    );

    // InnocentPlayer from their own IP is NOT locked out!
    assert!(
        matches!(
            bproxy
                .state
                .bans
                .check_login_ban("InnocentPlayer", victim_uuid, victim_ip)
                .await,
            beichen_bans::BanCheckResult::Allowed
        ),
        "[BP-H5] brute-force TempIpBan must NOT lock out victim username on legitimate IP!"
    );

    // Console `/beichenauth unblock 198.51.100.77` clears BOTH in-memory block and persisted TempIpBan!
    let console = beichen_proxy::commands::CommandSender {
        uuid: None,
        name: "CONSOLE",
        peer_ip: "127.0.0.1".parse().unwrap(),
        current_server: None,
        is_console: true,
    };
    let _ = beichen_proxy::commands::execute_command(
        &bproxy.state,
        console,
        "beichenauth unblock 198.51.100.77",
    )
    .await;
    assert!(
        matches!(
            bproxy
                .state
                .bans
                .check_login_ban("OtherName", victim_uuid, attacker_ip)
                .await,
            beichen_bans::BanCheckResult::Allowed
        ),
        "[BP-H5] `/beichenauth unblock <ip>` must revoke persisted brute-force TempIpBan!"
    );

    bproxy.shutdown().await;
}

// =============================================================================
// Fleet-profile S2C frame-cache stats (`fleet-profile` builds only)
// =============================================================================

#[cfg(feature = "fleet-profile")]
#[tokio::test]
async fn fleet_cache_stats_respect_the_selected_limit() {
    let mib = match std::env::var("BEICHEN_BENCH_CACHE_MIB").as_deref() {
        Ok("16") => 16,
        _ => 8,
    };

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        online_mode: false,
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), "127.0.0.1:1".into());
    cfg.servers.try_order = vec!["main".into()];
    cfg.antibot.enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let stats = proxy.state.fleet_cache_stats();
    let stat = |key: &str| {
        stats
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("missing fleet cache stat {key}"))
    };
    assert_eq!(stat("s2c_cache_max_bytes"), mib * 1024 * 1024);
    assert_eq!(stat("s2c_cache_max_entries"), 256);
    assert_eq!(stat("s2c_cache_hits"), 0);
    assert_eq!(stat("s2c_cache_misses"), 0);
    assert_eq!(stat("s2c_cache_bypasses"), 0);
    assert_eq!(stat("s2c_cache_evictions"), 0);
    assert_eq!(stat("s2c_cache_entries"), 0);
    assert_eq!(stat("s2c_cache_total_accounted_bytes"), 0);
    assert_eq!(stat("s2c_cache_in_flight_bytes"), 0);

    proxy.shutdown().await;
}

#[tokio::test]
async fn backend_login_26_4_pre_cookie_client_fallback_and_client_meta() {
    let maps = require_via_mappings!();

    let secret = "beichen-26-4-cookie-meta-secret";
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (got_cookie_tx, got_cookie_rx) = tokio::sync::oneshot::channel::<(String, bool)>();
    let (got_meta_tx, got_meta_rx) = tokio::sync::oneshot::channel::<Option<EdgeClientMeta>>();
    let secret_owned = secret.to_owned();

    // Mock 26.4 (proto 778) backend that sends SetupCompression + ApplyOptions + Login CookieRequest
    // + LoginFinished, then verifies empty CookieResponse and HMAC-signed `beichen:client_meta`!
    let backend_task = tokio::spawn(async move {
        let (stream, _) = backend_listener.accept().await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let bver = ProtocolVersion::V26_4;

        // 1. Handshake (26.4) + Login Hello
        let hs = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(hs.id, 0);
        let mut r = hs.body.as_ref();
        assert_eq!(VarInt::decode(&mut r).unwrap().0, 778);
        let _hello = conn.read_packet().await.unwrap().unwrap();

        // 2. 26.4 SetupCompression(256) + ApplyOptions(FLAG_COMPRESSION) -> expect OptionsApplied
        let setup_comp = maps
            .login_s2c(bver, LoginClientbound::SetupCompression)
            .unwrap();
        let apply_opt = maps
            .login_s2c(bver, LoginClientbound::ApplyOptions)
            .unwrap();
        let opt_applied = maps
            .login_c2s(bver, LoginServerbound::OptionsApplied)
            .unwrap();

        let mut comp_body = Vec::new();
        VarInt(256).encode(&mut comp_body);
        conn.write_packet(setup_comp, &comp_body).await.unwrap();
        conn.write_packet(
            apply_opt,
            &[mc_protocol::packets::login::connection_options::FLAG_COMPRESSION],
        )
        .await
        .unwrap();

        let ack = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(ack.id, opt_applied);
        conn.set_compression(Some(256));

        // 3. Login CookieRequest -> pre-1.20.5 client cannot handle cookies, so proxy MUST reply
        // immediately with CookieResponse(key, has_payload = false) instead of hanging!
        let cookie_req_id = maps
            .login_s2c(bver, LoginClientbound::CookieRequest)
            .unwrap();
        let cookie_resp_id = maps
            .login_c2s(bver, LoginServerbound::CookieResponse)
            .unwrap();
        let mut creq = Vec::new();
        mc_protocol::write_utf8(&mut creq, "beichen:test_cookie", 32767);
        conn.write_packet(cookie_req_id, &creq).await.unwrap();

        let cresp = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(cresp.id, cookie_resp_id);
        let mut cr = cresp.body.as_ref();
        let key = mc_protocol::read_utf8(&mut cr, 32767).unwrap();
        let has_payload = bool::decode(&mut cr).unwrap();
        let _ = got_cookie_tx.send((key, has_payload));

        // 4. Send 26.4 LoginFinished (with session_id + connection_options)
        let mut fin = Vec::new();
        Uuid::new_v4().encode(&mut fin);
        mc_protocol::write_utf8(&mut fin, "Legacy1204", 16);
        VarInt(0).encode(&mut fin);
        Uuid::nil().encode(&mut fin);
        0u8.encode(&mut fin);
        conn.write_packet(
            maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap(),
            &fin,
        )
        .await
        .unwrap();

        // 5. Expect LoginAcknowledged
        let lack = conn.read_packet().await.unwrap().unwrap();
        assert_eq!(
            lack.id,
            maps.login_c2s(bver, LoginServerbound::LoginAcknowledged)
                .unwrap()
        );

        // 6. Configuration -> FinishConfiguration
        conn.write_packet(
            maps.config_s2c(bver, ConfigClientbound::FinishConfiguration)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();
        let cfin_c2s = maps
            .config_c2s(bver, ConfigServerbound::FinishConfiguration)
            .unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == cfin_c2s {
                break;
            }
        }

        // 7. Play: expect HMAC-signed `beichen:client_meta` with proto 764 (1.20.2) & translator_kind 2!
        let cp_c2s = maps.play_c2s(bver, PlayServerbound::CustomPayload).unwrap();
        let mut saw_meta = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && saw_meta.is_none() {
            if let Ok(Ok(Some(p))) =
                tokio::time::timeout(Duration::from_millis(500), conn.read_packet()).await
                && p.id == cp_c2s
            {
                let mut pr = p.body.as_ref();
                if let Ok(ch) = read_str(&mut pr)
                    && ch == CLIENT_META_CHANNEL
                {
                    saw_meta = decode_and_verify_client_meta(pr, secret_owned.as_bytes());
                }
            }
        }
        let _ = got_meta_tx.send(saw_meta);
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        ..Default::default()
    };
    cfg.forwarding_secret = Some(secret.into());
    cfg.forwarding_secret_file = None;
    cfg.player_info_forwarding_mode = ForwardingMode::None;
    cfg.servers
        .backends
        .insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 778);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.telemetry.tcp_info_enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let cver = ProtocolVersion::V1_20_2;

    // Connect as a 1.20.2 (proto 764, pre-cookie) client
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());

    let mut hs = Vec::new();
    VarInt(764).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, "localhost", 255);
    proxy.local_addr.port().encode(&mut hs);
    VarInt(2).encode(&mut hs);
    client.write_packet(0, &hs).await.unwrap();

    let mut hello = Vec::new();
    mc_protocol::write_utf8(&mut hello, "Legacy1202", 16);
    Uuid::nil().encode(&mut hello);
    client.write_packet(0, &hello).await.unwrap();

    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
            let mut r = p.body.as_ref();
            let t = VarInt::decode(&mut r).unwrap().0;
            client.set_compression((t >= 0).then_some(t as usize));
        } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
            break;
        }
    }
    client
        .write_packet(
            maps.login_c2s(cver, LoginServerbound::LoginAcknowledged)
                .unwrap(),
            &[],
        )
        .await
        .unwrap();

    let cfin_s2c = maps
        .config_s2c(cver, ConfigClientbound::FinishConfiguration)
        .unwrap();
    let cfin_c2s = maps
        .config_c2s(cver, ConfigServerbound::FinishConfiguration)
        .unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    backend_task.await.unwrap();
    assert_eq!(
        got_cookie_rx.await.unwrap(),
        ("beichen:test_cookie".to_owned(), false),
        "proxy must reply empty CookieResponse for pre-1.20.5 clients"
    );
    assert_eq!(
        got_meta_rx.await.unwrap(),
        Some(EdgeClientMeta {
            protocol_version: 764,
            is_bedrock: false,
            translator_kind: TRANSLATOR_KIND_BEICHEN_VIA,
        }),
        "26.4 backend must receive HMAC-signed beichen:client_meta even when tcp_info_enabled=false"
    );

    proxy.shutdown().await;
}
