#![no_main]

use beichen_bedrock::forms::FormResponse;
use beichen_bedrock::proto::packets::{
    decode_modal_form_response, decode_player_action, decode_player_auth_input,
    decode_player_auth_input_v2225,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 32_768 {
        return;
    }

    // 1. PlayerAuthInput v944 + v2225 (66-flag u128 + zigzag InteractionModel + optionals) + PlayerAction.
    let _ = decode_player_auth_input(data);
    let _ = decode_player_auth_input_v2225(data);
    let _ = decode_player_action(data);

    // 2. ModalFormResponse wire decoding + FormResponse JSON parser.
    if let Ok(resp) = decode_modal_form_response(data) {
        let _ = FormResponse::parse(resp.response_json.as_deref());
    }
    if let Ok(as_str) = std::str::from_utf8(data) {
        let _ = FormResponse::parse(Some(as_str));
    }
});
