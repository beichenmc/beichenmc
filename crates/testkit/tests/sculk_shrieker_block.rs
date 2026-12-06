//! `SculkShriekerBlock` (`SculkShriekerBlock`) +
//! `SculkShriekerBlockEntity` (`SculkShriekerBlockEntity`).
//!
//! Covers:
//!   - a `SCULK_SENSOR_TENDRILS_CLICKING` event from a player within the
//!     8-block listener radius shrieks (`tryShriek` → `shriek`,
//!     `SculkShriekerBlockEntity`): SHRIEKING=true, then the
//!     90-tick schedule clears it (`SculkShriekerBlock.tick`);
//!   - the same event from a non-player source does not shriek
//!     (`canReceiveVibration`'s `tryGetPlayer` gate);
//!   - an event beyond the listener radius does not shriek.
//!
//! `#minecraft:shrieker_can_listen` is `SCULK_SENSOR_TENDRILS_CLICKING`
//! (`GameEventTagsProvider`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "ShriekBot";
/// Shrieker cell.
const SHRIEKER: BlockPos = BlockPos::new(0, 201, 0);
/// Event source cell, 3 blocks from the shrieker.
const NEAR: BlockPos = BlockPos::new(3, 201, 0);

/// The shrieker's listener needs its chunk neighbourhood ticking
/// (`requiresAdjacentChunksToBeTicking`), so a player is connected clear of
/// the shrieker cell.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let shrieker = Block::from_name("minecraft:sculk_shrieker").expect("shrieker").default_state();
        ctx.set_block(SHRIEKER, shrieker, flags::UPDATE_ALL);
    }
    (srv, c)
}

fn shrieking(srv: &TestServer) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(SHRIEKER)
        .property("shrieking")
        == Some("true")
}

/// Post the sensor-clicking event at `at` from `source` (a player eid, or
/// `None` for a sourceless emission).
fn post_clicking(srv: &mut TestServer, at: BlockPos, source: Option<i32>) {
    let center = beichen_world::game_event::center_of(at);
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(
        GameEvent::SCULK_SENSOR_TENDRILS_CLICKING,
        center,
        GameEventCtx::of_source(source),
    );
}

#[test]
fn player_clicking_in_range_shrieks_and_resets_after_ninety_ticks() {
    let (mut srv, _client) = boot();
    let eid = srv.eid(N);
    assert!(!shrieking(&srv));
    post_clicking(&mut srv, NEAR, Some(eid));
    let mut ticks = 0;
    while !shrieking(&srv) && ticks < 20 {
        srv.tick();
        ticks += 1;
    }
    assert!(shrieking(&srv), "player clicking within 8 blocks must shriek");
    let mut shriek_ticks = 0;
    while shrieking(&srv) && shriek_ticks < 120 {
        srv.tick();
        shriek_ticks += 1;
    }
    // SHRIEKING_TICKS = 90 (the scheduleTick at SculkShriekerBlockEntity).
    assert!((88..=95).contains(&shriek_ticks), "shriek lasted {shriek_ticks} ticks");
}

#[test]
fn non_player_source_does_not_shriek() {
    let (mut srv, _client) = boot();
    post_clicking(&mut srv, NEAR, None);
    for _ in 0..15 {
        srv.tick();
    }
    assert!(!shrieking(&srv), "a sourceless event is not a player: no shriek");
}

#[test]
fn player_clicking_beyond_listener_radius_does_not_shriek() {
    let (mut srv, _client) = boot();
    let eid = srv.eid(N);
    // 9 blocks away: beyond the shrieker's radius of 8.
    post_clicking(&mut srv, BlockPos::new(9, 201, 0), Some(eid));
    for _ in 0..15 {
        srv.tick();
    }
    assert!(!shrieking(&srv));
}
