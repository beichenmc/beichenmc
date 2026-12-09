//! Phase 3B T12 fault-injection integration tests for NetherNet edge signaling,
//! persistent ES384 identity keys, RakNet NACK amplification defense, and
//! Mojang OIDC JWKS outage fallback.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use beichen_bedrock::auth::{
    build_oidc_es384_test_login_packet, parse_login_identity_full, JwksCache,
    MOJANG_BEDROCK_ROOT_KEY_B64,
};
use beichen_bedrock::config::{BedrockAuthType, GeyserConfig};
use beichen_bedrock::crypto::{encode_spki_b64, generate_p384_secret_key};
use beichen_bedrock::nethernet::signaling::{
    load_or_create_identity_key, spawn_nethernet_signaling, verify_sdp_client_identity,
    SignalingState,
};
use beichen_bedrock::nethernet::webrtc::{ensure_crypto_provider, NetherNetMediaHub};
use beichen_bedrock::proto::packets::decode_login;
use beichen_bedrock::raknet::codec::{
    decode_frame_set, encode_ack_or_nack, encode_frame_set, Frame, FrameSet, Reliability,
    ID_CONNECTION_REQUEST, ID_CONNECTION_REQUEST_ACCEPTED, ID_NACK,
};
use beichen_bedrock::raknet::session::RakNetPeer;
use p384::ecdsa::signature::Signer;
use p384::ecdsa::{Signature, SigningKey};
use p384::pkcs8::{EncodePrivateKey, EncodePublicKey};
use p384::SecretKey;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use uuid::Uuid;

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = body.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(body);
    out
}

fn encode_pem_block(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = String::with_capacity(b64.len() + label.len() * 2 + 48);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

/// Build an ephemeral self-signed P-384 CA + leaf X.509v3 certificate for `localhost`/`127.0.0.1`
/// using pure-Rust ASN.1 DER without extra dependencies.
fn build_self_signed_localhost_p384_cert() -> (String, String, CertificateDer<'static>) {
    // OID 1.2.840.10045.4.3.3 = ecdsa-with-SHA384
    let sig_alg = der_tlv(
        0x30,
        &der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x03]),
    );
    let mk_name = |cn: &[u8]| {
        let cn_attr = der_tlv(
            0x30,
            &[der_tlv(0x06, &[0x55, 0x04, 0x03]), der_tlv(0x0C, cn)].concat(),
        );
        der_tlv(0x30, &der_tlv(0x31, &cn_attr))
    };
    let validity = der_tlv(
        0x30,
        &[
            der_tlv(0x17, b"250101000000Z"),
            der_tlv(0x17, b"491231235959Z"),
        ]
        .concat(),
    );

    let sign_cert = |serial: u8,
                     issuer: &[u8],
                     subject: &[u8],
                     subject_spki: &[u8],
                     exts: &[Vec<u8>],
                     signer_sk: &SecretKey|
     -> Vec<u8> {
        let extensions = der_tlv(0xA3, &der_tlv(0x30, &exts.concat()));
        let tbs = der_tlv(
            0x30,
            &[
                der_tlv(0xA0, &der_tlv(0x02, &[0x02])), // v3
                der_tlv(0x02, &[serial]),
                sig_alg.clone(),
                issuer.to_vec(),
                validity.clone(),
                subject.to_vec(),
                subject_spki.to_vec(),
                extensions,
            ]
            .concat(),
        );
        let sig: Signature = SigningKey::from(signer_sk).sign(&tbs);
        let sig_der = sig.to_der();
        let mut sig_bits = Vec::with_capacity(1 + sig_der.as_bytes().len());
        sig_bits.push(0x00);
        sig_bits.extend_from_slice(sig_der.as_bytes());
        der_tlv(
            0x30,
            &[tbs, sig_alg.clone(), der_tlv(0x03, &sig_bits)].concat(),
        )
    };

    let ca_sk = generate_p384_secret_key();
    let ca_spki = ca_sk.public_key().to_public_key_der().unwrap();
    let ca_name = mk_name(b"Beichen T12 Test CA");
    let ca_bc = der_tlv(
        0x30,
        &[
            der_tlv(0x06, &[0x55, 0x1D, 0x13]),
            der_tlv(0x01, &[0xFF]),
            der_tlv(0x04, &der_tlv(0x30, &der_tlv(0x01, &[0xFF]))),
        ]
        .concat(),
    );
    let ca_ku = der_tlv(
        0x30,
        &[
            der_tlv(0x06, &[0x55, 0x1D, 0x0F]),
            der_tlv(0x01, &[0xFF]),
            der_tlv(0x04, &der_tlv(0x03, &[0x02, 0x04])),
        ]
        .concat(),
    );
    let ca_der = sign_cert(
        1,
        &ca_name,
        &ca_name,
        ca_spki.as_bytes(),
        &[ca_bc, ca_ku],
        &ca_sk,
    );

    let leaf_sk = generate_p384_secret_key();
    let leaf_spki = leaf_sk.public_key().to_public_key_der().unwrap();
    let leaf_pkcs8 = leaf_sk.to_pkcs8_der().unwrap();
    let leaf_name = mk_name(b"localhost");
    let leaf_bc = der_tlv(
        0x30,
        &[
            der_tlv(0x06, &[0x55, 0x1D, 0x13]),
            der_tlv(0x01, &[0xFF]),
            der_tlv(0x04, &der_tlv(0x30, &[])),
        ]
        .concat(),
    );
    let leaf_ku = der_tlv(
        0x30,
        &[
            der_tlv(0x06, &[0x55, 0x1D, 0x0F]),
            der_tlv(0x01, &[0xFF]),
            der_tlv(0x04, &der_tlv(0x03, &[0x07, 0x80])),
        ]
        .concat(),
    );
    let san_val = der_tlv(
        0x30,
        &[der_tlv(0x82, b"localhost"), der_tlv(0x87, &[127, 0, 0, 1])].concat(),
    );
    let leaf_san = der_tlv(
        0x30,
        &[der_tlv(0x06, &[0x55, 0x1D, 0x11]), der_tlv(0x04, &san_val)].concat(),
    );
    let leaf_der = sign_cert(
        2,
        &ca_name,
        &leaf_name,
        leaf_spki.as_bytes(),
        &[leaf_bc, leaf_ku, leaf_san],
        &ca_sk,
    );

    let cert_pem = encode_pem_block("CERTIFICATE", &leaf_der);
    let key_pem = encode_pem_block("PRIVATE KEY", leaf_pkcs8.as_bytes());
    (cert_pem, key_pem, CertificateDer::from(ca_der))
}

fn make_real_str0m_offer_sdp() -> String {
    ensure_crypto_provider();
    let mut rtc = str0m::Rtc::new(Instant::now());
    rtc.add_local_candidate(
        str0m::Candidate::host(
            "127.0.0.1:45556".parse().unwrap(),
            str0m::net::Protocol::Udp,
        )
        .unwrap(),
    );
    let mut api = rtc.sdp_api();
    api.add_channel("ReliableDataChannel".to_string());
    let (offer, _) = api.apply().expect("generate str0m SDP offer");
    offer.to_sdp_string()
}

fn build_tls_client_connector(ca_cert: CertificateDer<'static>) -> tokio_rustls::TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert).expect("add test CA cert");
    let mut client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS protocol versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    tokio_rustls::TlsConnector::from(Arc::new(client_cfg))
}

async fn send_https_request(
    connector: &tokio_rustls::TlsConnector,
    addr: SocketAddr,
    raw_http_req: &str,
) -> (Option<Vec<u8>>, String) {
    let tcp = TcpStream::connect(addr).await.expect("connect TLS socket");
    let server_name = ServerName::try_from("localhost").expect("localhost SNI");
    let mut tls = connector
        .connect(server_name, tcp)
        .await
        .expect("TLS handshake must succeed");
    let negotiated_alpn = tls.get_ref().1.alpn_protocol().map(|p| p.to_vec());
    tls.write_all(raw_http_req.as_bytes())
        .await
        .expect("write HTTPS request");
    let mut resp = Vec::new();
    tls.read_to_end(&mut resp)
        .await
        .expect("read HTTPS response");
    (negotiated_alpn, String::from_utf8_lossy(&resp).into_owned())
}

#[tokio::test]
async fn t12_https_v1_join_tls_alpn_and_forged_identity_401() {
    let (cert_pem, key_pem, ca_der) = build_self_signed_localhost_p384_cert();
    let id = Uuid::new_v4();
    let cert_path = std::env::temp_dir().join(format!("beichen-t12-cert-{id}.pem"));
    let key_path = std::env::temp_dir().join(format!("beichen-t12-key-{id}.pem"));
    std::fs::write(&cert_path, &cert_pem).expect("write TLS cert PEM");
    std::fs::write(&key_path, &key_pem).expect("write TLS key PEM");

    let hub = Arc::new(NetherNetMediaHub::new(
        "127.0.0.1:19132".parse().unwrap(),
        &["127.0.0.1".to_string()],
    ));
    let mut cfg = GeyserConfig::default();
    cfg.motd_line1 = "Beichen T12 TLS Edge".to_string();
    cfg.signaling.tls_cert = Some(cert_path.to_string_lossy().into_owned());
    cfg.signaling.tls_key = Some(key_path.to_string_lossy().into_owned());

    let state = Arc::new(SignalingState::new(
        Arc::new(cfg),
        121212,
        19132,
        Arc::new(AtomicU32::new(2)),
        Some(Arc::clone(&hub)),
    ));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (sig_addr, task) = spawn_nethernet_signaling(
        Arc::clone(&state),
        "127.0.0.1:0".parse().unwrap(),
        shutdown_rx,
    )
    .await
    .expect("spawn TLS NetherNet signaling");

    let connector = build_tls_client_connector(ca_der);

    // 1. Real TLS handshake + ALPN `http/1.1` negotiation on GET /v1/join.
    let (alpn, status_resp) = send_https_request(
        &connector,
        sig_addr,
        "GET /v1/join HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(
        alpn.as_deref(),
        Some(b"http/1.1".as_slice()),
        "HTTPS signaling must negotiate http/1.1 ALPN"
    );
    assert!(
        status_resp.starts_with("HTTP/1.1 200 OK"),
        "HTTPS GET /v1/join expected 200 OK, got: {status_resp}"
    );
    assert!(status_resp.contains("\"Beichen T12 TLS Edge\""));

    // 2. Forged `a=identity` over HTTPS POST /v1/join/42 -> HTTP 401 and ZERO allocated str0m peers!
    let raw_offer = make_real_str0m_offer_sdp();
    let valid_signed_offer = state
        .sign_sdp_answer_with_identity(&raw_offer)
        .expect("sign offer");
    let forged_offer =
        valid_signed_offer.replacen("a=fingerprint:sha-256 ", "a=fingerprint:sha-256 00", 1);

    let forged_req = format!(
        "POST /v1/join/42 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{forged_offer}",
        forged_offer.len()
    );
    let (alpn_forged, forged_resp) = send_https_request(&connector, sig_addr, &forged_req).await;
    assert_eq!(alpn_forged.as_deref(), Some(b"http/1.1".as_slice()));
    assert!(
        forged_resp.starts_with("HTTP/1.1 401 Unauthorized"),
        "forged a=identity over HTTPS must return 401 Unauthorized, got: {forged_resp}"
    );
    assert_eq!(
        hub.peer_count(),
        0,
        "forged a=identity MUST be rejected before allocating any str0m peer"
    );

    // 3. Valid signed offer over HTTPS succeeds with HTTP 200 and allocates exactly 1 str0m peer.
    let valid_req = format!(
        "POST /v1/join/42 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{valid_signed_offer}",
        valid_signed_offer.len()
    );
    let (_alpn_ok, valid_resp) = send_https_request(&connector, sig_addr, &valid_req).await;
    assert!(
        valid_resp.starts_with("HTTP/1.1 200 OK"),
        "valid signed HTTPS offer must succeed, got: {valid_resp}"
    );
    assert!(
        valid_resp.contains("a=identity:"),
        "HTTPS SDP answer must carry server a=identity signature"
    );
    assert_eq!(hub.peer_count(), 1);

    let _ = shutdown_tx.send(true);
    task.abort();
    let _ = std::fs::remove_file(&cert_path);
    let _ = std::fs::remove_file(&key_path);
}

#[tokio::test]
async fn t12_persistent_es384_identity_key_survives_restart() {
    let key_path = std::env::temp_dir().join(format!(
        "beichen-t12-persist-es384-{}.pem",
        Uuid::new_v4()
    ));
    let key_path_str = key_path.to_str().expect("utf8 key path").to_string();

    // Create and persist key on disk via load_or_create_identity_key.
    let created_sk =
        load_or_create_identity_key(Some(&key_path_str)).expect("create persistent ES384 key");
    let expected_spki_b64 = encode_spki_b64(&created_sk.public_key()).expect("encode SPKI b64");
    let expected_spki_der = STANDARD
        .decode(&expected_spki_b64)
        .expect("decode expected SPKI DER");

    let run_boot_and_extract_spki_der = |key_file: String| async move {
        let hub = Arc::new(NetherNetMediaHub::new(
            "127.0.0.1:19132".parse().unwrap(),
            &["127.0.0.1".to_string()],
        ));
        let mut cfg = GeyserConfig::default();
        cfg.signaling.identity_key_path = Some(key_file);
        let state = Arc::new(SignalingState::new(
            Arc::new(cfg),
            5551,
            19132,
            Arc::new(AtomicU32::new(0)),
            Some(hub),
        ));
        let (stx, srx) = watch::channel(false);
        let (addr, task) = spawn_nethernet_signaling(
            Arc::clone(&state),
            "127.0.0.1:0".parse().unwrap(),
            srx,
        )
        .await
        .expect("spawn signaling");

        let offer = make_real_str0m_offer_sdp();
        let req = format!(
            "POST /v1/join/99 HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{offer}",
            offer.len()
        );
        let mut s = TcpStream::connect(addr).await.expect("connect signaling");
        s.write_all(req.as_bytes()).await.expect("write offer");
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.expect("read answer");
        let resp_str = String::from_utf8_lossy(&resp).into_owned();
        assert!(
            resp_str.starts_with("HTTP/1.1 200 OK"),
            "POST /v1/join/99 must succeed, got: {resp_str}"
        );

        let body_start = resp_str
            .find("\r\n\r\n")
            .map(|i| i + 4)
            .expect("HTTP response body delimiter");
        let answer_sdp = &resp_str[body_start..];
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_secs() as i64;
        let verified = verify_sdp_client_identity(answer_sdp, None, now_secs)
            .expect("server SDP answer a=identity must cryptographically verify")
            .expect("server SDP answer must contain a=identity");

        let spki_der = STANDARD
            .decode(&verified.cpk_spki_b64)
            .expect("decode verified SPKI DER");

        let _ = stx.send(true);
        task.abort();
        (verified.cpk_spki_b64, spki_der)
    };

    // Boot 1 -> extract served P-384 SPKI DER.
    let (spki_b64_boot1, spki_der_boot1) = run_boot_and_extract_spki_der(key_path_str.clone()).await;
    // Boot 2 (simulated restart against the exact same identity_key_path) -> extract served P-384 SPKI DER.
    let (spki_b64_boot2, spki_der_boot2) = run_boot_and_extract_spki_der(key_path_str.clone()).await;

    assert_eq!(spki_b64_boot1, expected_spki_b64);
    assert_eq!(spki_b64_boot2, expected_spki_b64);
    assert_eq!(
        spki_der_boot1, expected_spki_der,
        "boot 1 served SPKI DER must match persisted key"
    );
    assert_eq!(
        spki_der_boot1, spki_der_boot2,
        "restarted signaling server must serve the exact same P-384 public key SPKI DER"
    );

    let _ = std::fs::remove_file(&key_path);
}

#[test]
fn t12_raknet_connection_request_accepted_is_unreliable_on_wire() {
    let client_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234);
    let mut peer = RakNetPeer::new(client_addr, 1200);

    // Construct a real RakNet ConnectionRequest (0x09) inside a ReliableOrdered FrameSet.
    let mut cr_payload = Vec::with_capacity(18);
    cr_payload.push(ID_CONNECTION_REQUEST);
    cr_payload.extend_from_slice(&0xCAFE_BABE_1234_5678u64.to_be_bytes());
    cr_payload.extend_from_slice(&987_654i64.to_be_bytes());
    cr_payload.push(0); // use_security = false

    let cr_wire = encode_frame_set(&FrameSet {
        sequence_number: 0,
        frames: vec![Frame {
            reliability: Reliability::ReliableOrdered,
            reliable_index: Some(0),
            sequenced_index: None,
            ordered_index: Some(0),
            order_channel: 0,
            split: None,
            payload: cr_payload,
        }],
    });

    let (replies, new_conn) = peer.on_datagram(&cr_wire);
    assert!(
        new_conn.is_none(),
        "ConnectionRequest must not open session before NewIncomingConnection"
    );

    // Find the raw UDP datagram carrying ConnectionRequestAccepted (0x10).
    let (raw_wire, accepted_fs) = replies
        .iter()
        .filter_map(|pkt| decode_frame_set(pkt).ok().map(|fs| (pkt, fs)))
        .find(|(_, fs)| {
            fs.frames
                .iter()
                .any(|f| f.payload.first().copied() == Some(ID_CONNECTION_REQUEST_ACCEPTED))
        })
        .expect("RakNetPeer must emit ConnectionRequestAccepted FrameSet");

    // 1. Inspect raw wire header bytes:
    //    byte 0 = FrameSet flag (0x80..=0x8F)
    //    bytes 1..4 = 24-bit LE sequence number
    //    byte 4 = frame header where bits 5..7 encode Reliability (0 == Unreliable).
    assert!(
        raw_wire.len() > 7,
        "ConnectionRequestAccepted datagram unexpectedly short"
    );
    assert_ne!(raw_wire[0] & 0x80, 0, "expected FrameSet datagram header");
    let wire_reliability_bits = (raw_wire[4] >> 5) & 0x07;
    assert_eq!(
        wire_reliability_bits, 0,
        "ConnectionRequestAccepted frame header reliability bits on wire must be 0 (Unreliable), got {wire_reliability_bits}"
    );
    assert_eq!(accepted_fs.frames.len(), 1);
    assert_eq!(accepted_fs.frames[0].reliability, Reliability::Unreliable);
    assert!(accepted_fs.frames[0].reliable_index.is_none());
    assert!(accepted_fs.frames[0].ordered_index.is_none());

    // 2. Forged ID_NACK replay storm targeting its sequence number must produce ZERO replays
    //    (proving ConnectionRequestAccepted is NOT stored in sent_history).
    let nack = encode_ack_or_nack(ID_NACK, vec![accepted_fs.sequence_number]);
    let (nack_replies, _) = peer.on_datagram(&nack);
    assert!(
        nack_replies.is_empty(),
        "ID_NACK for ConnectionRequestAccepted seq={} must emit 0 replayed datagrams (got {})",
        accepted_fs.sequence_number,
        nack_replies.len()
    );

    // 3. Periodic poll_tick must also emit 0 retransmissions for ConnectionRequestAccepted.
    let tick_out = peer.poll_tick();
    assert!(
        tick_out.is_empty(),
        "poll_tick must not retransmit Unreliable ConnectionRequestAccepted"
    );
}

#[tokio::test]
async fn t12_jwks_stale_cache_fallback_during_outage() {
    // 1. Build a real ES384-signed OIDC MultiplayerToken Login packet and matching JWKS.
    let (raw_login, seeded_jwks, _client_sk) =
        build_oidc_es384_test_login_packet(2225, "OutageSurvivor", "2535400000009999");
    let login = decode_login(&raw_login.body).expect("decode OIDC login packet");

    // 2. Persist the JWKS cache to disk as a last-known-good snapshot.
    let cache_path = std::env::temp_dir().join(format!(
        "beichen-t12-jwks-outage-{}.json",
        Uuid::new_v4()
    ));
    std::fs::write(&cache_path, seeded_jwks.to_json().expect("serialize JWKS"))
        .expect("write seeded JWKS disk cache");

    // 3. Allocate a guaranteed-refused local port (bind ephemeral port and close immediately).
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        listener.local_addr().expect("local addr").port()
    };

    // 4. Cold-boot JwksCache pointing at the unreachable upstream with our seeded disk cache.
    let cache = JwksCache::with_options(
        format!("http://127.0.0.1:{closed_port}/.well-known/keys"),
        Some(cache_path.clone()),
        Duration::from_secs(3600),
        Duration::from_secs(30),
    );

    let fallback_ks = cache
        .get_or_fetch()
        .await
        .expect("JwksCache must fall back to disk-seeded stale keys when upstream is unreachable");
    assert_eq!(fallback_ks.keys.len(), 1);
    assert_eq!(cache.refresh_attempts(), 1);

    // 5. Verify the real OIDC MultiplayerToken Login succeeds seamlessly using fallback keys!
    let cfg = GeyserConfig {
        auth_type: BedrockAuthType::Floodgate,
        ..GeyserConfig::default()
    };
    let identity = parse_login_identity_full(
        &login,
        &cfg,
        MOJANG_BEDROCK_ROOT_KEY_B64,
        Some(&fallback_ks),
    )
    .expect("valid OIDC token must verify cleanly using stale cached JWKS during upstream outage");
    assert!(identity.authenticated_via_oidc);
    assert_eq!(identity.bedrock_name, "OutageSurvivor");
    assert_eq!(identity.xuid, "2535400000009999");
    assert!(!identity.client_public_key_b64.is_empty());

    // 6. Repeated unknown-kid lookups within cooldown must stay non-blocking and rate-limited.
    for _ in 0..3 {
        let ks = cache
            .get_or_fetch_for_kid("unknown-kid-during-outage")
            .await
            .expect("must serve cached keys without blocking during outage cooldown");
        assert_eq!(ks.keys.len(), 1);
    }
    assert_eq!(
        cache.refresh_attempts(),
        1,
        "outage cooldown must suppress repeated failing upstream fetches"
    );

    let _ = std::fs::remove_file(&cache_path);
}
