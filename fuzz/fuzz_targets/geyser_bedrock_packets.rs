#![no_main]

use beichen_geyser::auth::{
    floodgate_uuid_from_xuid, make_java_username, parse_login_identity, BedrockIdentity,
};
use beichen_geyser::config::GeyserConfig;
use beichen_geyser::proto::batch::RawBedrockPacket;
use beichen_geyser::proto::packets::{
    decode_command_request, decode_container_close, decode_inventory_transaction, decode_login,
    decode_mob_equipment_hotbar, decode_player_action, decode_player_auth_input,
    decode_request_chunk_radius, decode_request_network_settings,
    decode_resource_pack_client_response, decode_text,
};
use beichen_geyser::translator::SessionTranslator;
use libfuzzer_sys::fuzz_target;
use uuid::Uuid;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 65_536 {
        return;
    }
    let cfg = GeyserConfig::default();

    // 1. Targeted serverbound Bedrock packet decoders.
    let (&sel, body) = data.split_first().unwrap();
    match sel % 11 {
        0 => {
            let _ = decode_request_network_settings(body);
        }
        1 => {
            if let Ok(login) = decode_login(body) {
                let _ = parse_login_identity(&login, &cfg);
            }
        }
        2 => {
            let _ = decode_resource_pack_client_response(body);
        }
        3 => {
            let _ = decode_player_auth_input(body);
        }
        4 => {
            let _ = decode_text(body);
        }
        5 => {
            let _ = decode_command_request(body);
        }
        6 => {
            let _ = decode_request_chunk_radius(body);
        }
        7 => {
            let _ = decode_player_action(body);
        }
        8 => {
            let _ = decode_mob_equipment_hotbar(body);
        }
        9 => {
            let _ = decode_inventory_transaction(body);
        }
        _ => {
            let _ = decode_container_close(body);
        }
    }

    // 2. Identity helper fuzzing.
    if let Ok(s) = std::str::from_utf8(body) {
        let _ = floodgate_uuid_from_xuid(s);
        let _ = make_java_username(s, "B_", "_");
    }

    // 3. Full SessionTranslator::on_bedrock_packet dispatch.
    if body.len() >= 2 {
        let pkt_id = u32::from(u16::from_le_bytes([body[0], body[1]])) & 0x3FF;
        let pkt = RawBedrockPacket::new(pkt_id, body[2..].to_vec());
        let identity = BedrockIdentity {
            bedrock_name: "FuzzPlayer".to_string(),
            java_username: "B_FuzzPlayer".to_string(),
            java_uuid: Uuid::nil(),
            xuid: "2535412345678901".to_string(),
            device_os: 7,
            language_code: "en_US".to_string(),
            game_version: "26.10".to_string(),
            skin_id: String::new(),
        };
        let mut tr = SessionTranslator::new(identity, &cfg);
        let _ = tr.on_bedrock_packet(&pkt);
    }
});
