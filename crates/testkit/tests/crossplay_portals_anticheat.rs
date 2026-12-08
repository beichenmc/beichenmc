//! Crossplay dimension/portal transitions and Bedrock PlayerAuthInput movement/anticheat checks.

use beichen_bedrock::mapping::PLAYER_EYE_HEIGHT;
use beichen_bedrock::proto::codec::{BedrockCodec, PROTOCOL_2225, PROTOCOL_944};
use beichen_bedrock::proto::io::{Vec2f, Vec3f};
use beichen_bedrock::proto::packets::{
    encode_player_auth_input, input_flags, PlayerAuthInputData,
};
use beichen_testkit::{FakeBedrockClient, TestServer};

#[test]
fn protocol_codec_944_and_2225_dispatch_and_auth_input_roundtrip() {
    let codec_2225 = BedrockCodec::for_protocol(PROTOCOL_2225).expect("codec for 2225");
    assert_eq!(codec_2225.wire_protocol(), PROTOCOL_2225);
    assert_eq!(codec_2225.version().default_game_version(), "1.26.66");

    let codec_944 = BedrockCodec::for_protocol(PROTOCOL_944).expect("codec for 944");
    let input = PlayerAuthInputData {
        pitch: 12.5,
        yaw: -45.0,
        position: Vec3f::new(10.5, 65.62, -22.25),
        move_vec: Vec2f { x: 0.0, y: 1.0 },
        head_yaw: -45.0,
        input_flags: input_flags::START_SPRINTING | input_flags::SPRINTING,
        input_mode: 1,
        play_mode: 0,
        interaction_model: 2,
        tick: 42,
        delta: Vec3f::new(0.0, 0.0, 0.25),
        ..PlayerAuthInputData::default()
    };
    let pkt = encode_player_auth_input(&input);
    let decoded = codec_944
        .decode_player_auth_input(&pkt.body)
        .expect("decode PlayerAuthInput");
    assert_eq!(decoded.tick, 42);
    assert_eq!(decoded.input_flags, input.input_flags);
    assert_eq!(decoded.interaction_model, 2);
}

#[test]
fn bedrock_walk_sprint_sneak_auth_input_causes_zero_false_kicks() {
    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "MoveBedrock", "2535400000005001")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 10).expect("pump spawn");
    let start_pos = mc_data::math::Vec3::new(0.5, 64.0, 0.5);

    // Walk, sprint, and sneak cleanly via PlayerAuthInput.
    let mut z = start_pos.z as f32;
    for tick in 1..=12u64 {
        let (flags, dz) = if (4..=8).contains(&tick) {
            (input_flags::START_SPRINTING | input_flags::SPRINTING, 0.25f32)
        } else if tick > 8 {
            (input_flags::START_SNEAKING | input_flags::SNEAKING, 0.08f32)
        } else {
            (0u64, 0.18f32)
        };
        z += dz;
        bedrock
            .send_auth_input(
                &srv,
                &PlayerAuthInputData {
                    pitch: 0.0,
                    yaw: 0.0,
                    position: Vec3f::new(
                        start_pos.x as f32,
                        start_pos.y as f32 + PLAYER_EYE_HEIGHT,
                        z,
                    ),
                    move_vec: Vec2f { x: 0.0, y: 1.0 },
                    head_yaw: 0.0,
                    input_flags: flags,
                    input_mode: 1,
                    play_mode: 0,
                    interaction_model: 0,
                    tick,
                    delta: Vec3f::new(0.0, 0.0, dz),
                    ..PlayerAuthInputData::default()
                },
            )
            .expect("send PlayerAuthInput");
        bedrock.pump(&mut srv, 1).expect("pump move tick");
    }

    assert_eq!(
        srv.server.players.conn_eid.len(),
        1,
        "Bedrock player must not be falsely kicked during normal walk/sprint/sneak"
    );

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}

#[test]
fn bedrock_teleport_across_dimensions_keeps_session_alive() {
    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "PortalBedrock", "2535400000005002")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 8).expect("pump spawn");
    srv.cmd("execute in minecraft:the_nether run tp B_PortalBedrock 0 70 0");
    bedrock.pump(&mut srv, 15).expect("pump nether tp");
    srv.cmd("execute in minecraft:overworld run tp B_PortalBedrock 0 70 0");
    bedrock.pump(&mut srv, 15).expect("pump overworld return");

    assert_eq!(
        srv.server.players.conn_eid.len(),
        1,
        "Bedrock player must survive Overworld <-> Nether dimension transitions"
    );

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}
