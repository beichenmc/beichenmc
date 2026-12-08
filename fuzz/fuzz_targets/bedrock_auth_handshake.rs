#![no_main]

use beichen_bedrock::auth::{
    floodgate_uuid_from_xuid, make_java_username, parse_login_identity_full,
};
use beichen_bedrock::config::{BedrockAuthType, GeyserConfig};
use beichen_bedrock::crypto::{decode_spki_public_key, server_initiate_handshake};
use beichen_bedrock::proto::batch::decode_batch_with_cipher;
use beichen_bedrock::proto::packets::{decode_login, LoginPacketData};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 65_536 {
        return;
    }

    // 1. Wire Login packet decode + OIDC/XBL/legacy identity validation across all auth modes.
    let mut cfg_floodgate = GeyserConfig::default();
    cfg_floodgate.auth_type = BedrockAuthType::Floodgate;

    let mut cfg_offline = GeyserConfig::default();
    cfg_offline.auth_type = BedrockAuthType::Offline;

    let mut cfg_online = GeyserConfig::default();
    cfg_online.auth_type = BedrockAuthType::Online;

    if let Ok(login) = decode_login(data) {
        let _ = parse_login_identity_full(&login, &cfg_floodgate, None, None);
        let _ = parse_login_identity_full(&login, &cfg_offline, None, None);
        let _ = parse_login_identity_full(&login, &cfg_online, None, None);
    }

    // 2. Direct JWT/OIDC chain & client_data_jwt parsing + ECDH SPKI key decode.
    if let Ok(as_str) = std::str::from_utf8(data) {
        let mid = as_str.len() / 2;
        let split = as_str.floor_char_boundary(mid);
        let synthetic = LoginPacketData {
            protocol_version: 2225,
            chain_json: as_str[..split].to_string(),
            client_data_jwt: as_str[split..].to_string(),
        };
        let _ = parse_login_identity_full(&synthetic, &cfg_floodgate, None, None);
        let _ = parse_login_identity_full(&synthetic, &cfg_offline, None, None);
        let _ = parse_login_identity_full(&synthetic, &cfg_online, None, None);

        let _ = decode_spki_public_key(as_str);
        let _ = server_initiate_handshake(as_str);
        let _ = floodgate_uuid_from_xuid(as_str);
        let _ = make_java_username(as_str, "B_", "_");
    }

    // 3. Batch framing decoder (unencrypted + compressed paths).
    let _ = decode_batch_with_cipher(data, false, None);
    let _ = decode_batch_with_cipher(data, true, None);
});
