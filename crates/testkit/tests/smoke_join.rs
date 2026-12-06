//! smoke-join.js in-process: two clients join, see each other as player
//! entities, chat reaches the peer. Assertions mirror the vanilla
//! baseline (tools/bots/results/baseline-vanilla has no smoke-join.json;
//! smoke-join.js's own PASS conditions are the oracle).

use beichen_testkit::{FakeClient, TestServer};

#[test]
fn two_clients_join_see_each_other_and_chat() {
    let mut srv = TestServer::new().expect("boot test server");
    srv.setup_platform();

    let mut a = FakeClient::connect(&mut srv, "SmokeA");
    assert!(a.joined, "A did not reach play state: {:?}", a.kicked);
    assert!(a.eid >= 0, "A has no entity id");
    assert_eq!(srv.block_name(mc_data::math::BlockPos::new(0, 200, 0)), "minecraft:stone");

    let mut b = FakeClient::connect(&mut srv, "SmokeB");
    assert!(b.joined, "B did not reach play state: {:?}", b.kicked);

    // A sees B's entity (add_entity + player_info have been pumped).
    a.sync(&mut srv, 5);
    let seen = a.sees("SmokeB");
    assert!(seen.is_some(), "A does not track SmokeB: {:?}", a.players);

    // Chat A -> B arrives as a player-chat packet with the message text.
    a.chat_send(&mut srv, "hola desde A");
    b.sync(&mut srv, 10);
    let got = b.chat.iter().any(|(who, msg)| who == "SmokeA" && msg == "hola desde A");
    assert!(got, "B did not receive A's chat: {:?}", b.chat);

    // Every receiver's globalIndex counts 0, 1, 2… on its own connection —
    // the vanilla client disconnects on a gap. B sends too, so both see two.
    b.chat_send(&mut srv, "hola desde B");
    a.sync(&mut srv, 10);
    b.sync(&mut srv, 10);
    assert!(a.chat_index_errors.is_empty(), "A chat index gaps: {:?}", a.chat_index_errors);
    assert!(b.chat_index_errors.is_empty(), "B chat index gaps: {:?}", b.chat_index_errors);
    assert!(a.chat.iter().any(|(who, msg)| who == "SmokeB" && msg == "hola desde B"), "{:?}", a.chat);
}
