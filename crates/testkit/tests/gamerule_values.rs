//! `ServerboundClientCommandPacket.Action.REQUEST_GAMERULE_VALUES`
//! (`ServerGamePacketListenerImpl`): a gamemaster
//! (`COMMANDS_GAMEMASTER`, op level 2) gets one `ClientboundGameRuleValuesPacket`
//! holding every rule of the registry with its current value; a player below
//! that level gets nothing (vanilla only logs a warning).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::gamerules::VANILLA_RULES;
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "GameRuleVals";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    (srv, c)
}

/// Every `(rule, value)` pair of the last `ClientboundGameRuleValuesPacket`.
fn last_values(c: &FakeClient) -> Option<Vec<(String, String)>> {
    c.all::<up::GameRuleValues>()
        .pop()
        .map(|p| p.values.into_iter().map(|(rule, value)| (rule.to_string(), value)).collect())
}

/// A gamemaster's request is answered with the whole registry in registry
/// order, each value its current one: `keep_inventory` set on (a `false`
/// default), `random_tick_speed` moved off its default of 3 (an int rule).
#[test]
fn an_op_gets_every_rule_with_its_current_value() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().op_level = 2;
    srv.cmd("gamerule keep_inventory true");
    srv.cmd("gamerule random_tick_speed 7");

    c.request_gamerule_values(&mut srv);

    let values = last_values(&c).expect("a gamemaster gets a gamerule reply");
    let expected_rules: Vec<String> = VANILLA_RULES.iter().map(|(rule, _)| format!("minecraft:{rule}")).collect();
    let got_rules: Vec<String> = values.iter().map(|(rule, _)| rule.clone()).collect();
    assert_eq!(got_rules, expected_rules, "every registry rule, in registry order");

    let value_of = |rule: &str| {
        values
            .iter()
            .find(|(r, _)| r == rule)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("{rule} missing from the reply"))
    };
    assert_eq!(value_of("minecraft:keep_inventory"), "true", "a bool rule serializes as true/false");
    assert_eq!(value_of("minecraft:random_tick_speed"), "7", "an int rule serializes as its number");
    assert_eq!(value_of("minecraft:advance_time"), "true", "an untouched rule carries its default");
}

/// A player below gamemaster level gets no reply, at level 0 and level 1 alike.
#[test]
fn a_player_below_gamemaster_gets_no_gamerule_values() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    for level in [0u8, 1] {
        srv.server.players.players.get_mut(&eid).unwrap().op_level = level;
        c.request_gamerule_values(&mut srv);
    }
    assert!(
        c.all::<up::GameRuleValues>().is_empty(),
        "a non-gamemaster gets no ClientboundGameRuleValuesPacket"
    );
}
