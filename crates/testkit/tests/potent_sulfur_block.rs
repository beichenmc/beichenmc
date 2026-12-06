//! Potent sulfur geyser (B4 C3) — `block
//! PotentSulfurBlock` + `entity
//! PotentSulfurBlockEntity` (26.2).
//! Coverage: the wet-state machine (`validBlockState`) over the
//! water column and the cell below, the countdown reset on entering the
//! geyser regime, the eruption launch
//! (`LAUNCH_ENTITY_TICKER`) with `checkFallDistanceAccumulation`
//! (`Entity`) and the `GEYSER_LAUNCH_FORCE` impulse, and the
//! BE save/load round trip (`saveAdditional`/`loadAdditional`,
//! `countdown` only).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::potent_sulfur as ps;
use beichen_world::potent_sulfur::PotentSulfurState;
use mc_data::block::{state_from_name_and_props, Block, BlockState};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "GeyserBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn water_source() -> BlockState {
    state_from_name_and_props("minecraft:water", &[("level", "0")]).expect("water")
}

fn lava_source() -> BlockState {
    state_from_name_and_props("minecraft:lava", &[("level", "0")]).expect("lava")
}

fn sulfur_state_at(srv: &TestServer, pos: BlockPos) -> PotentSulfurState {
    ps::sulfur_state(state_at(srv, pos))
}

/// Re-run the wet-state machine for `pos` through the `updateShape`
/// dispatch (`PotentSulfurBlock.updateShape`).
fn revalidate(srv: &mut TestServer, pos: BlockPos) {
    let level = srv.server.overworld().id;
    let state = srv.server.overworld().world.block_state(pos);
    let next = {
        let ctx = &mut srv.server.level_ctx(level);
        beichen_world::blocks::update_shape(ctx, pos, state, 4, pos, state)
    };
    set(srv, pos, next);
}

/// The geyser scene: `below` under the sulfur at y=201, water above at
/// y=202. Returns the sulfur cell.
fn geyser_scene(srv: &mut TestServer, below: BlockState) -> BlockPos {
    let sulfur = BlockPos::new(2, 201, 0);
    set(srv, BlockPos::new(2, 200, 0), below);
    set(srv, sulfur, named("minecraft:potent_sulfur"));
    set(srv, BlockPos::new(2, 202, 0), water_source());
    revalidate(srv, sulfur);
    sulfur
}

#[test]
fn wet_state_machine_follows_the_water_column_and_the_cell_below() {
    let (mut srv, _c) = boot();
    let sulfur = BlockPos::new(2, 201, 0);
    set(&mut srv, sulfur, named("minecraft:potent_sulfur"));

    // No water source above — `DRY`.
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Dry, "dry with no water above");

    // Water above + stone below — `WET`.
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:stone"));
    set(&mut srv, BlockPos::new(2, 202, 0), water_source());
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Wet, "wet over stone");

    // Water above + `#causes_continuous_geyser_eruptions` (lava) below —
    // `CONTINUOUS`.
    set(&mut srv, BlockPos::new(2, 200, 0), lava_source());
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Continuous, "continuous over lava");

    // Water above + `#causes_periodic_geyser_eruptions` (magma) below —
    // `DORMANT`.
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:magma_block"));
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Dormant, "dormant over magma");

    // Losing the water column drops back to `DRY`.
    set(&mut srv, BlockPos::new(2, 202, 0), named("minecraft:stone"));
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Dry, "dry once the water is gone");
}

#[test]
fn entering_the_geyser_regime_resets_the_countdown_and_erupting_survives() {
    let (mut srv, _c) = boot();
    let sulfur = geyser_scene(&mut srv, named("minecraft:magma_block"));
    let level = srv.server.overworld().id;

    // `resetCountdown` on the way in: arm a countdown, then
    // re-enter the regime from `WET`.
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:stone"));
    revalidate(&mut srv, sulfur);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.ensure_potent_sulfur(sulfur);
        world.potent_sulfur_mut(sulfur).expect("BE").waiting_countdown = 17;
    }
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:magma_block"));
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Dormant, "dormant again");
    let countdown = srv.server.overworld().world.potent_sulfur(sulfur).expect("BE").waiting_countdown;
    assert_eq!(countdown, -1, "entering the geyser regime resets the countdown");

    // `ERUPTING` survives a revalidation over the periodic tag.
    let erupting = ps::PotentSulfurState::Erupting.as_str();
    let state = beichen_world::blocks::set(state_at(&srv, sulfur), "potent_sulfur_state", erupting);
    set(&mut srv, sulfur, state);
    revalidate(&mut srv, sulfur);
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Erupting, "ERUPTING is preserved");
    let _ = level;
}

#[test]
fn eruption_launches_entities_above_with_the_vanilla_impulse() {
    let (mut srv, mut c) = boot();
    // `CONTINUOUS` — lava source below, water source above.
    let sulfur = geyser_scene(&mut srv, lava_source());
    assert_eq!(sulfur_state_at(&srv, sulfur), PotentSulfurState::Continuous);
    let level = srv.server.overworld().id;
    c.sync(&mut srv, 2);

    // A resting mob in the plume. Take the eid from the summon: the world copy
    // carries its own cave population, so indexing a store-wide zombie list
    // would pick a bystander on the boots that spawned one.
    // `{}` skips `finalizeSpawn`: a baby zombie carries the +0.5 speed modifier
    // (`Zombie.setBaby`), which this launch-speed comparison measures.
    let slow = srv.summon("minecraft:zombie", 2.5, 203.0, 0.5, "{}");
    // A mob already rising faster than `GEYSER_BASE_LAUNCH_SPEED +
    // waterBlocks * 0.1` — 1 water block → cap 0.4.
    let fast = srv.summon("minecraft:zombie", 2.5, 204.0, 0.5, "{}");
    {
        let e = srv.server.entity_of_mut(fast).expect("fast zombie");
        e.vel = Vec3::new(0.0, 0.5, 0.0);
        e.fall_distance = 3.0;
    }
    {
        let e = srv.server.entity_of_mut(slow).expect("slow zombie");
        e.vel = Vec3::new(0.0, -0.3, 0.0);
        e.fall_distance = 3.0;
    }

    beichen_server::gameplay::potent_sulfur::launch_entities(&mut srv.server, level, sulfur);

    let slow_e = srv.server.entity_of(slow).expect("slow zombie");
    assert!(
        (slow_e.vel.y - (-0.3 + beichen_world::potent_sulfur::GEYSER_LAUNCH_FORCE)).abs() < 1e-9,
        "the resting entity takes the +0.2 impulse, got {}",
        slow_e.vel.y
    );
    assert_eq!(slow_e.fall_distance, 1.0, "checkFallDistanceAccumulation clamps the fall to 1.0");
    let fast_e = srv.server.entity_of(fast).expect("fast zombie");
    assert_eq!(fast_e.vel.y, 0.5, "an entity above the speed cap takes no impulse");
}

#[test]
fn nbt_roundtrip_restores_the_countdown() {
    let (mut srv, _c) = boot();
    let sulfur = geyser_scene(&mut srv, named("minecraft:magma_block"));
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_potent_sulfur(sulfur);
    {
        let ps_be = world.potent_sulfur_mut(sulfur).expect("BE");
        ps_be.waiting_countdown = 42;
        ps_be.on_level_attach(1234);
    }
    // `saveAdditional` then a reload.
    let saved = world.potent_sulfur(sulfur).expect("BE").clone();
    ps::persist(world, sulfur, &saved, "minecraft:potent_sulfur");
    world.potent_sulfurs.clear();
    let cp = mc_data::math::ChunkPos::new(sulfur.x >> 4, sulfur.z >> 4);
    world.register_potent_sulfurs_in_chunk(cp);
    let re = world.potent_sulfur(sulfur).expect("reloaded BE");
    assert_eq!(re.waiting_countdown, 42, "`countdown` round-trips");
    assert_eq!(re.eruption_tick, -1, "`eruptionTick` is transient (`setLevel`)");
}
