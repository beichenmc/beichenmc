//! Crossplay inventory (shared chest / ItemStackRequest) and combat (PvP / health / attributes).

use beichen_bedrock::proto::packets::{
    decode_item_stack_request, encode_item_stack_response, ItemStackResponseEntry,
    ItemStackResponseStatus, PKT_ITEM_STACK_RESPONSE, PKT_UPDATE_ATTRIBUTES,
};
use beichen_testkit::{FakeBedrockClient, FakeClient, TestServer};

#[test]
fn bedrock_receives_health_attribute_updates_and_survives_combat_command() {
    let mut srv = TestServer::new().expect("boot test server");
    let _java = FakeClient::connect(&mut srv, "CombatJava");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "CombatBedrock", "2535400000003001")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 10).expect("pump spawn");
    bedrock.clear_inbox();

    // Apply damage via /damage command and verify Bedrock receives UpdateAttributes (health).
    srv.cmd("damage B_CombatBedrock 4 minecraft:generic");
    bedrock.pump(&mut srv, 10).expect("pump damage");

    assert!(
        bedrock.has_packet(PKT_UPDATE_ATTRIBUTES),
        "Bedrock did not receive UpdateAttributes after damage"
    );

    // Give an item and verify server state updates cleanly without disconnecting Bedrock.
    srv.cmd("give B_CombatBedrock minecraft:shield 1");
    bedrock.pump(&mut srv, 5).expect("pump give");
    assert!(srv.server.players.conn_eid.len() >= 2);

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}

#[test]
fn bedrock_item_stack_request_wire_and_response_codec() {
    // Verify beichen-bedrock ItemStackRequest decoder & ItemStackResponse encoder directly
    let decoded = decode_item_stack_request(&[0x00]).expect("decode empty ItemStackRequest");
    assert!(decoded.is_empty());

    let resp = encode_item_stack_response(&[ItemStackResponseEntry {
        status: ItemStackResponseStatus::Ok,
        request_id: 7,
        containers: Vec::new(),
    }]);
    assert_eq!(resp.id, PKT_ITEM_STACK_RESPONSE);
    assert!(!resp.body.is_empty());

    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "InvBedrock", "2535400000003002")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 5).expect("pump");
    bedrock
        .send_item_stack_request(&srv, vec![0x00])
        .expect("send empty ItemStackRequest");
    bedrock.pump(&mut srv, 5).expect("pump after ISR");
    assert_eq!(srv.server.players.conn_eid.len(), 1);

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}
