//! What rain does to the world: the per-position precipitation predicate
//! (`Level.precipitationAt`, `Level`), fire being rained out
//! (`FireBlock.tick`, `FireBlock`), and the sky gate that makes both
//! indoor rain impossible.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "WxE";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

/// `isRainingAt` needs all three gates: the level raining, sky access at the
/// position, and a precipitation-bearing biome. A cell under a roof has no
/// rain even in a downpour — the same predicate that stops fire from being
/// rained out indoors.
#[test]
fn rain_only_reaches_cells_that_can_see_the_sky() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 400");
    srv.cmd("gamerule fire_spread_radius_around_player 128");
    // Two DISTINCT columns: one with nothing above it, one with a stone roof
    // five blocks up. (The roof has to be in a different column, or it
    // shadows the "open" cell too — `canSeeSky` reads the MOTION_BLOCKING
    // height of the whole column.)
    let open = BlockPos::new(2, 201, 0);
    srv.cmd("fill 2 201 0 2 215 0 minecraft:air");
    let roofed = BlockPos::new(5, 201, 0);
    srv.cmd("fill 5 201 0 5 215 0 minecraft:air");
    srv.cmd("fill 5 205 0 5 205 0 minecraft:stone");
    srv.tick_n(4);
    let lvl = srv.server.overworld();
    let sea = srv.server.level(lvl_id(&srv)).spec.sea_level;
    let raining = lvl.world.weather.raining;
    assert!(raining, "the world is raining");
    let open_precip = beichen_world::weather::precipitation_at(
        &srv.server.level_ctx(lvl_id(&srv)),
        raining,
        open,
        sea,
    );
    let roofed_precip = beichen_world::weather::precipitation_at(
        &srv.server.level_ctx(lvl_id(&srv)),
        raining,
        roofed,
        sea,
    );
    assert_ne!(
        open_precip,
        beichen_world::weather::Precipitation::None,
        "an open cell gets precipitation in the rain"
    );
    assert_eq!(
        roofed_precip,
        beichen_world::weather::Precipitation::None,
        "a roofed cell never does"
    );
}

fn lvl_id(srv: &TestServer) -> beichen_server::level::LevelId {
    srv.server.player_level(srv.eid(N))
}

/// With the weather clear, no cell has precipitation regardless of sky access.
#[test]
fn a_clear_sky_produces_no_precipitation() {
    let (mut srv, _c) = boot();
    srv.cmd("weather clear 400");
    srv.tick_n(4);
    let level = lvl_id(&srv);
    let sea = srv.server.level(level).spec.sea_level;
    let open = BlockPos::new(2, 205, 0);
    let raining = srv.server.overworld().world.weather.raining;
    let p = beichen_world::weather::precipitation_at(
        &srv.server.level_ctx(level),
        raining,
        open,
        sea,
    );
    assert_eq!(p, beichen_world::weather::Precipitation::None);
}

/// Rain extinguishes an exposed fire on a non-infiniburn block, and the same
/// fire on netherrack (an infiniburn block) keeps burning
/// (`FireBlock`'s `!infiniBurn` guard).
///
/// The extinguish is a per-tick roll — `random.nextFloat() < 0.2F + age * 0.03F`
/// with `getFireTickDelay` up to 40 ticks between attempts (`FireBlock`)
/// — so the test drives `fire::tick` directly until the fire is gone rather than
/// betting a fixed tick budget on it. The infiniburn cell is driven the same
/// number of times and must still be burning: that is the assertion the roll
/// cannot flake.
#[test]
fn rain_puts_out_an_exposed_fire_but_not_on_netherrack() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 600");
    srv.cmd("gamerule fire_spread_radius_around_player 128");
    srv.cmd("gamerule random_tick_speed 30");
    // Open platform cells: fire on stone (burnable-adjacent) and on netherrack.
    // The air column runs to the build ceiling: `canSeeSky` is the SKY LIGHT at
    // the cell (`BlockAndLightGetter`), so a tree or terrain block
    // left above the fire would genuinely roof it — and vanilla would then keep
    // the fire alight too.
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 312 4 minecraft:air");
    let on_stone = BlockPos::new(0, 201, 0);
    let on_netherrack = BlockPos::new(3, 201, 0);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:netherrack",
        on_netherrack.x, on_netherrack.y - 1, on_netherrack.z
    ));
    srv.cmd(&format!("setblock {} {} {} minecraft:fire", on_stone.x, on_stone.y, on_stone.z));
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:fire",
        on_netherrack.x, on_netherrack.y, on_netherrack.z
    ));
    srv.tick_n(2);
    let lid = lvl_id(&srv);
    // Vanilla runs `FireBlock.tick` on its own scheduled cadence; call it the
    // same number of times on both cells so the ONLY difference between them is
    // the infiniburn base. 200 attempts drives the 0.2 roll to ~0 failure
    // probability (0.8^200) without flaking.
    for _ in 0..200 {
        for pos in [on_stone, on_netherrack] {
            let mut ctx = srv.server.level_ctx(lid);
            let state = beichen_world::blocks::at(&ctx, pos);
            if state.block().name() == "minecraft:fire" {
                beichen_world::fire::tick(&mut ctx, pos, state);
            }
        }
    }
    let stone_fire = srv.block_name(on_stone);
    let netherrack_fire = srv.block_name(on_netherrack);
    assert!(
        netherrack_fire == "minecraft:fire",
        "an infiniburn base keeps its fire burning in the rain (got {netherrack_fire})"
    );
    assert!(
        stone_fire != "minecraft:fire",
        "the exposed fire on stone is rained out (got {stone_fire})"
    );
}

#[test]
fn burning_player_is_extinguished_in_open_rain_but_not_under_roof() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather rain 400");
    srv.cmd("fill 2 201 0 2 220 0 minecraft:air");
    srv.cmd("fill 5 201 0 5 220 0 minecraft:air");
    srv.cmd("fill 5 205 0 5 205 0 minecraft:stone");
    srv.tick_n(4);

    let level = lvl_id(&srv);
    let sea = srv.server.level(level).spec.sea_level;
    let raining = srv.server.overworld().world.weather.raining;
    assert!(raining);

    // Direct bare-World helper agrees with LevelAccess helper on open vs roofed cells.
    let open = BlockPos::new(2, 201, 0);
    let roofed = BlockPos::new(5, 201, 0);
    assert!(beichen_world::weather::is_raining_at_world(
        &srv.server.level(level).world,
        raining,
        open,
        sea,
    ));
    assert!(!beichen_world::weather::is_raining_at_world(
        &srv.server.level(level).world,
        raining,
        roofed,
        sea,
    ));

    // Burning player under roof stays on fire.
    let eid = srv.eid(N);
    srv.tp(N, 5.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).fire_ticks = 120;
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert!(
        srv.player(N).fire_ticks > 0,
        "player under stone roof stays on fire in rain"
    );

    // Burning player under open sky is extinguished by rain without populating probe_scratch.
    srv.tp(N, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).fire_ticks = 120;
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(
        srv.player(N).fire_ticks,
        0,
        "burning player in open rain is extinguished"
    );
    assert!(srv.server.0.worlds.probe_scratch.is_empty());
}
