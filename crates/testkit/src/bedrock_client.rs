//! `FakeBedrockClient` — in-process RakNet v11 + P-384 ECDH/AES-256-CTR + Bedrock `0xFE` batch
//! client for mixed Java + Bedrock crossplay tests inside `beichen-testkit`.
//!
//! Powered directly by `beichen-bedrock` (`BedrockCodec` for protocol `2225` & `944`, real
//! `client_complete_handshake`, `encode_batch_with_cipher` / `decode_batch_with_cipher`).
//! Supports BOTH direct UDP connections to a native `beichenmc` `[bedrock]` listener
//! (`FakeBedrockClient::connect_native`) AND an embedded `BedrockBridge` pointed at `TestServer::addr()`.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use beichen_bedrock::auth::build_signed_test_login_packet_with_key;
use beichen_bedrock::config::{
    BedrockAuthType, CompressionAlgo, GeyserConfig, JavaForwardingMode, TransportMode,
};
use beichen_bedrock::crypto::{client_complete_handshake, BedrockCipher};
use beichen_bedrock::proto::batch::{
    decode_batch_with_cipher, encode_batch_with_cipher, RawBedrockPacket,
};
use beichen_bedrock::proto::codec::{BedrockCodec, PROTOCOL_2225, PROTOCOL_944};
use beichen_bedrock::proto::io::{BedrockReader, BedrockWriter};
use beichen_bedrock::proto::packets::{
    encode_client_to_server_handshake, encode_command_request, encode_player_auth_input,
    encode_request_network_settings, encode_text,
    BedrockTextType, PlayerAuthInputData, ResourcePackResponseStatus,
    PKT_CLIENT_TO_SERVER_HANDSHAKE, PKT_NETWORK_SETTINGS, PKT_PLAY_STATUS,
    PKT_RESOURCE_PACKS_INFO, PKT_RESOURCE_PACK_STACK, PKT_SERVER_TO_CLIENT_HANDSHAKE,
    PKT_START_GAME,
};
pub use beichen_bedrock::proto::packets::{
    PKT_ITEM_STACK_REQUEST, PKT_ITEM_STACK_RESPONSE, PKT_MODAL_FORM_REQUEST,
    PKT_MODAL_FORM_RESPONSE, PKT_PLAYER_ACTION,
};
use beichen_bedrock::raknet::client::RakNetTestClient;
use beichen_geyser::RunningGeyser;
use uuid::Uuid;

use crate::harness::TestServer;

/// Default native Bedrock protocol (BDS `1.26.66.1`, live-verified protocol `2225`).
pub const DEFAULT_BEDROCK_PROTOCOL: i32 = PROTOCOL_2225;
/// Legacy bridge protocol (`26.10`, protocol `944`).
pub const LEGACY_BRIDGE_PROTOCOL: i32 = PROTOCOL_944;

/// Tracks Bedrock ECDH P-384 / AES-256-CTR encryption state when a server sends
/// `ServerToClientHandshake` (`0x03`).
#[derive(Debug, Default, Clone)]
pub struct BedrockEncryptionState {
    pub enabled: bool,
    pub server_jwt: Option<String>,
}

/// Embedded `RunningGeyser` bridge targeting a `TestServer`'s loopback TCP port.
pub struct BedrockBridge {
    pub running: Option<RunningGeyser>,
    pub raknet_addr: SocketAddr,
    pub test_root_key_b64: String,
    pub protocol: i32,
}

impl BedrockBridge {
    /// Start a RakNet v11 bridge bound to `127.0.0.1:0` pointing at `srv.addr()`.
    pub fn start_for(srv: &TestServer) -> Result<Self> {
        let (_, root_key, _) = build_signed_test_login_packet_with_key(
            LEGACY_BRIDGE_PROTOCOL,
            "Bootstrap",
            "2535400000000001",
            Uuid::new_v4(),
        );
        let cfg = GeyserConfig {
            enabled: true,
            bind: "127.0.0.1:0".to_string(),
            transport: TransportMode::RakNet,
            java_backend: srv.addr().to_string(),
            forwarding_mode: JavaForwardingMode::None,
            auth_type: BedrockAuthType::Floodgate,
            username_prefix: "B_".to_string(),
            replace_spaces: "_".to_string(),
            motd_line1: "BeichenMC Crossplay QA".to_string(),
            motd_line2: "Testkit".to_string(),
            compression: CompressionAlgo::Zlib,
            compression_threshold: 64,
            test_root_key_b64: Some(root_key.clone()),
            ..GeyserConfig::default()
        };
        let running = srv.rt().block_on(RunningGeyser::start(cfg))?;
        let raknet_addr = running
            .raknet_addr
            .ok_or_else(|| anyhow!("BedrockBridge missing RakNet addr"))?;
        Ok(Self {
            running: Some(running),
            raknet_addr,
            test_root_key_b64: root_key,
            protocol: LEGACY_BRIDGE_PROTOCOL,
        })
    }

    pub fn shutdown(mut self, srv: &TestServer) {
        if let Some(running) = self.running.take() {
            srv.rt().block_on(running.shutdown());
        }
    }
}

type HandshakeCompleter = Box<dyn Fn(&str) -> Result<BedrockCipher> + Send>;

/// Deterministic / async Bedrock RakNet v11 test client with real P-384 ECDH + AES-256-CTR
/// encryption support and rolling `BedrockCodec` (`2225` / `944`).
pub struct FakeBedrockClient {
    raknet: RakNetTestClient,
    codec: BedrockCodec,
    compression: CompressionAlgo,
    compression_threshold: u16,
    cipher: Option<BedrockCipher>,
    handshake_completer: Option<HandshakeCompleter>,
    pub username: String,
    pub xuid: String,
    pub encryption: BedrockEncryptionState,
    pub inbox: Vec<RawBedrockPacket>,
    pub seen_ids: HashSet<u32>,
}

impl FakeBedrockClient {
    /// Send a RakNet v11 `UnconnectedPing` and return the decoded `MCPE;...` MOTD string.
    pub fn ping(srv: &TestServer, addr: SocketAddr) -> Result<String> {
        srv.rt().block_on(RakNetTestClient::ping(addr))
    }

    /// Connect directly to a native `beichenmc` `[bedrock]` UDP endpoint speaking protocol `2225`
    /// (or `944`), completing RakNet v11 + `RequestNetworkSettings` + `Login` + optional P-384
    /// ECDH/AES-256-CTR encryption handshake + `ResourcePacks` -> `StartGame`.
    pub fn connect_native(
        srv: &mut TestServer,
        addr: SocketAddr,
        protocol: i32,
        username: &str,
        xuid: &str,
    ) -> Result<(Self, String)> {
        let (login_pkt, root_key, leaf_sk) =
            build_signed_test_login_packet_with_key(protocol, username, xuid, Uuid::new_v4());
        let completer: HandshakeCompleter =
            Box::new(move |jwt: &str| client_complete_handshake(&leaf_sk, jwt));
        let client = Self::join_internal(
            srv,
            addr,
            protocol,
            username,
            xuid,
            login_pkt,
            Some(completer),
        )?;
        Ok((client, root_key))
    }

    /// Connect to a Bedrock endpoint with a pre-built login packet (without client ECDH key).
    pub fn join_with_root_key(
        srv: &mut TestServer,
        addr: SocketAddr,
        protocol: i32,
        username: &str,
        xuid: &str,
        login_pkt: RawBedrockPacket,
    ) -> Result<Self> {
        Self::join_internal(srv, addr, protocol, username, xuid, login_pkt, None)
    }

    fn join_internal(
        srv: &mut TestServer,
        addr: SocketAddr,
        protocol: i32,
        username: &str,
        xuid: &str,
        login_pkt: RawBedrockPacket,
        handshake_completer: Option<HandshakeCompleter>,
    ) -> Result<Self> {
        let codec = BedrockCodec::for_protocol(protocol)
            .ok_or_else(|| anyhow!("unsupported Bedrock protocol {protocol}"))?;
        let mut raknet = srv.rt().block_on(RakNetTestClient::connect(addr))?;

        // 1. RequestNetworkSettings (uncompressed pre-settings batch)
        let rns = encode_batch_with_cipher(
            &[encode_request_network_settings(protocol)],
            false,
            CompressionAlgo::None,
            0,
            None,
        )?;
        srv.rt().block_on(raknet.send_reliable(rns))?;
        let ns_raw = srv
            .rt()
            .block_on(raknet.recv_payload(Duration::from_secs(3)))?;
        let ns_pkts = decode_batch_with_cipher(&ns_raw, false, None)?;
        if !ns_pkts.iter().any(|p| p.id == PKT_NETWORK_SETTINGS) {
            bail!("expected NetworkSettings, got {:?}", ns_pkts);
        }

        // 2. Login (compressed batch)
        let compression = CompressionAlgo::Zlib;
        let compression_threshold = 64;
        let login_batch =
            encode_batch_with_cipher(&[login_pkt], true, compression, compression_threshold, None)?;
        srv.rt().block_on(raknet.send_reliable(login_batch))?;

        let mut client = Self {
            raknet,
            codec,
            compression,
            compression_threshold,
            cipher: None,
            handshake_completer,
            username: username.to_string(),
            xuid: xuid.to_string(),
            encryption: BedrockEncryptionState::default(),
            inbox: Vec::new(),
            seen_ids: HashSet::new(),
        };

        // 3. Drive ticks + optional ServerToClientHandshake + ResourcePacks -> StartGame
        let mut sent_have_all = false;
        let mut sent_completed = false;
        let deadline = Instant::now() + Duration::from_secs(10);

        while Instant::now() < deadline {
            srv.tick();
            client.drain_once(srv, Duration::from_millis(15))?;

            if !sent_have_all && client.seen_ids.contains(&PKT_RESOURCE_PACKS_INFO) {
                let pkt = client
                    .codec
                    .encode_resource_pack_client_response(ResourcePackResponseStatus::HaveAllPacks);
                client.send_packet(srv, pkt)?;
                sent_have_all = true;
            }
            if sent_have_all
                && !sent_completed
                && client.seen_ids.contains(&PKT_RESOURCE_PACK_STACK)
            {
                let pkt = client
                    .codec
                    .encode_resource_pack_client_response(ResourcePackResponseStatus::Completed);
                client.send_packet(srv, pkt)?;
                sent_completed = true;
            }
            if client.seen_ids.contains(&PKT_START_GAME)
                && client.seen_ids.contains(&PKT_PLAY_STATUS)
            {
                break;
            }
        }

        if !client.seen_ids.contains(&PKT_START_GAME) {
            bail!(
                "Bedrock client {username} timed out waiting for StartGame; seen={:?}",
                client.seen_ids
            );
        }

        Ok(client)
    }

    /// Convenience helper that boots an embedded `BedrockBridge` for `srv` and joins one client.
    pub fn join_single(
        srv: &mut TestServer,
        username: &str,
        xuid: &str,
    ) -> Result<(BedrockBridge, Self)> {
        let (login_pkt, root_key, leaf_sk) = build_signed_test_login_packet_with_key(
            LEGACY_BRIDGE_PROTOCOL,
            username,
            xuid,
            Uuid::new_v4(),
        );
        let cfg = GeyserConfig {
            enabled: true,
            bind: "127.0.0.1:0".to_string(),
            transport: TransportMode::RakNet,
            java_backend: srv.addr().to_string(),
            forwarding_mode: JavaForwardingMode::None,
            auth_type: BedrockAuthType::Floodgate,
            username_prefix: "B_".to_string(),
            replace_spaces: "_".to_string(),
            motd_line1: "BeichenMC Crossplay QA".to_string(),
            motd_line2: "Testkit".to_string(),
            compression: CompressionAlgo::Zlib,
            compression_threshold: 64,
            test_root_key_b64: Some(root_key.clone()),
            ..GeyserConfig::default()
        };
        let running = srv.rt().block_on(RunningGeyser::start(cfg))?;
        let raknet_addr = running
            .raknet_addr
            .ok_or_else(|| anyhow!("BedrockBridge missing RakNet addr"))?;
        let bridge = BedrockBridge {
            running: Some(running),
            raknet_addr,
            test_root_key_b64: root_key,
            protocol: LEGACY_BRIDGE_PROTOCOL,
        };
        let completer: HandshakeCompleter =
            Box::new(move |jwt: &str| client_complete_handshake(&leaf_sk, jwt));
        let client = Self::join_internal(
            srv,
            bridge.raknet_addr,
            bridge.protocol,
            username,
            xuid,
            login_pkt,
            Some(completer),
        )?;
        Ok((bridge, client))
    }

    /// Active rolling `BedrockCodec` bound to this client's negotiated protocol version.
    pub fn codec(&self) -> BedrockCodec {
        self.codec
    }

    /// Drain any immediately available Bedrock batches into `self.inbox`, transparently
    /// completing P-384 ECDH + AES-256-CTR encryption when `ServerToClientHandshake` arrives.
    pub fn drain_once(&mut self, srv: &TestServer, wait: Duration) -> Result<usize> {
        let mut count = 0;
        let mut timeout = wait;
        for _ in 0..16 {
            let Ok(raw) = srv.rt().block_on(self.raknet.recv_payload(timeout)) else {
                break;
            };
            timeout = Duration::from_millis(2);
            if let Ok(pkts) = decode_batch_with_cipher(&raw, true, self.cipher.as_mut()) {
                for p in pkts {
                    if p.id == PKT_SERVER_TO_CLIENT_HANDSHAKE {
                        let mut r = BedrockReader::new(&p.body);
                        if let Ok(jwt) = r.read_string(32767) {
                            self.encryption.server_jwt = Some(jwt.clone());
                            if let Some(ref completer) = self.handshake_completer
                                && let Ok(cipher) = completer(&jwt)
                            {
                                self.cipher = Some(cipher);
                                self.encryption.enabled = true;
                            }
                        }
                        let _ = self.send_packet(srv, encode_client_to_server_handshake());
                        let _ = PKT_CLIENT_TO_SERVER_HANDSHAKE;
                    }
                    self.seen_ids.insert(p.id);
                    self.inbox.push(p);
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// Tick `srv` `ticks` times, draining Bedrock packets after each tick.
    pub fn pump(&mut self, srv: &mut TestServer, ticks: u32) -> Result<()> {
        for _ in 0..ticks {
            srv.tick();
            self.drain_once(srv, Duration::from_millis(5))?;
        }
        Ok(())
    }

    pub fn send_packet(&mut self, srv: &TestServer, pkt: RawBedrockPacket) -> Result<()> {
        let batch = encode_batch_with_cipher(
            &[pkt],
            true,
            self.compression,
            self.compression_threshold,
            self.cipher.as_mut(),
        )?;
        srv.rt().block_on(self.raknet.send_reliable(batch))
    }

    pub fn send_auth_input(
        &mut self,
        srv: &TestServer,
        data: &PlayerAuthInputData,
    ) -> Result<()> {
        self.send_packet(srv, encode_player_auth_input(data))
    }

    pub fn send_chat(&mut self, srv: &TestServer, msg: &str) -> Result<()> {
        let pkt = encode_text(BedrockTextType::Chat, &self.username, msg);
        self.send_packet(srv, pkt)
    }

    pub fn send_command(&mut self, srv: &TestServer, cmd: &str) -> Result<()> {
        self.send_packet(srv, encode_command_request(cmd))
    }

    pub fn send_player_action(
        &mut self,
        srv: &TestServer,
        entity_runtime_id: u64,
        action_type: i32,
        x: i32,
        y: i32,
        z: i32,
        face: i32,
    ) -> Result<()> {
        let mut w = BedrockWriter::with_capacity(32);
        w.write_var_u64(entity_runtime_id);
        w.write_var_i32(action_type);
        w.write_var_i32(x);
        w.write_var_i32(y);
        w.write_var_i32(z);
        w.write_var_i32(x);
        w.write_var_i32(y);
        w.write_var_i32(z);
        w.write_var_i32(face);
        self.send_packet(srv, RawBedrockPacket::new(PKT_PLAYER_ACTION, w.into_bytes()))
    }

    pub fn send_modal_form_response(
        &mut self,
        srv: &TestServer,
        form_id: u32,
        json_response: Option<&str>,
    ) -> Result<()> {
        let mut w = BedrockWriter::with_capacity(64);
        w.write_var_u32(form_id);
        match json_response {
            Some(resp) => {
                w.write_bool(true);
                w.write_string(resp);
                w.write_bool(false);
            }
            None => {
                w.write_bool(false);
                w.write_bool(true);
                w.write_u8(0); // UserClosed
            }
        }
        self.send_packet(
            srv,
            RawBedrockPacket::new(PKT_MODAL_FORM_RESPONSE, w.into_bytes()),
        )
    }

    pub fn send_item_stack_request(&mut self, srv: &TestServer, payload: Vec<u8>) -> Result<()> {
        self.send_packet(srv, RawBedrockPacket::new(PKT_ITEM_STACK_REQUEST, payload))
    }

    pub fn has_packet(&self, id: u32) -> bool {
        self.seen_ids.contains(&id)
    }

    pub fn packets(&self, id: u32) -> Vec<&RawBedrockPacket> {
        self.inbox.iter().filter(|p| p.id == id).collect()
    }

    pub fn clear_inbox(&mut self) {
        self.inbox.clear();
    }

    pub fn disconnect(mut self, srv: &TestServer) {
        srv.rt().block_on(self.raknet.disconnect());
    }
}
