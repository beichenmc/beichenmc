//! Punching out `minecraft:fire` or `minecraft:soul_fire` (survival or
//! creative) emits level event `2001` (block break, excluding the Java breaker),
//! not `1009`, matching vanilla 26.4 / 26.4.1.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const BREAKER: &str = "FirePunch";
const WATCHER: &str = "FireWatch";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let mut o = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    o.sync(&mut srv, 8);
    (srv, c, o)
}

fn events_of(c: &FakeClient, event_type: i32, pos: BlockPos) -> Vec<wp::LevelEvent> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type && e.pos == pos)
        .collect()
}

#[test]
fn punching_fire_and_soul_fire_emits_2001_to_watcher_without_1009() {
    let (mut srv, mut c, mut o) = boot();
    let fire_pos = BlockPos::new(2, 201, 0);
    let soul_pos = BlockPos::new(3, 201, 0);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:soul_sand",
        soul_pos.x,
        soul_pos.y - 1,
        soul_pos.z
    ));

    for (block, pos, gamemode) in [
        ("minecraft:fire", fire_pos, beichen_player::GAMEMODE_SURVIVAL),
        ("minecraft:soul_fire", soul_pos, beichen_player::GAMEMODE_SURVIVAL),
        ("minecraft:fire", fire_pos, beichen_player::GAMEMODE_CREATIVE),
        ("minecraft:soul_fire", soul_pos, beichen_player::GAMEMODE_CREATIVE),
    ] {
        srv.player_mut(BREAKER).gamemode = gamemode;
        srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
        c.sync(&mut srv, 4);
        o.sync(&mut srv, 4);
        let state_id = srv.server.overworld().world.block_state(pos).0 as i32;
        assert_eq!(
            srv.block_name(pos),
            block,
            "{block} should still be present before dig (gm {gamemode})"
        );
        assert!(
            srv.server.overworld().world.block_state(pos).is_in_tag("minecraft:fire"),
            "{block} must be in minecraft:fire tag"
        );
        c.clear_journal();
        o.clear_journal();

        c.dig(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        o.sync(&mut srv, 4);

        assert!(
            srv.server.overworld().world.block_state(pos).is_air(),
            "{block} at {pos:?} (gm {gamemode}) should be broken"
        );
        assert!(
            events_of(&c, 1009, pos).is_empty() && events_of(&o, 1009, pos).is_empty(),
            "punching {block} (gm {gamemode}) must not emit 1009"
        );
        assert!(
            events_of(&c, 2001, pos).is_empty(),
            "Java breaker predicts 2001 locally for {block} (gm {gamemode})"
        );
        let watcher_evs = events_of(&o, 2001, pos);
        assert_eq!(
            watcher_evs.len(),
            1,
            "watcher must receive one 2001 level event for {block} (gm {gamemode}), got {watcher_evs:?}"
        );
        assert_eq!(watcher_evs[0].data, state_id);
    }
}
