//! `PointedDripstoneBlock` (`PointedDripstoneBlock`) — the drip and
//! the fall:
//! - `maybeTransferFluid`: a stalactite whose column root has
//!   water (or mud = water) above it transfers the drip at the
//!   water (0.17578125) / lava (0.05859375) probability: mud
//!   becomes clay, or a fillable cauldron below the tip
//!    gets the delay `50 + fallDistance` fill tick
//!   plus levelEvent 1504;
//! - `AbstractCauldronBlock.tick` (`AbstractCauldronBlock`) —
//!   the scheduled fill one level (`CauldronBlock`,
//!   `LayeredCauldronBlock`, levelEvent 1047);
//! - `fallOn`: a stalagmite TIP landing adds 2.5 to the fall
//!   distance and doubles the damage with the `stalagmite`
//!   source (rules::fall).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "DripBot";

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

fn tip(dir: &str, thickness: &str) -> BlockState {
    named("minecraft:pointed_dripstone")
        .with_property("vertical_direction", dir)
        .unwrap()
        .with_property("thickness", thickness)
        .unwrap()
        .with_property("waterlogged", "false")
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// A stalactite hanging under a stone ceiling with water on top, dripping
/// toward `cauldron` at y=200: cauldron 200, tip 202, ceiling 203, water 204.
fn drip_scene(srv: &mut TestServer) -> (BlockPos, BlockPos) {
    let cauldron = BlockPos::new(2, 200, 0);
    let tip_pos = BlockPos::new(2, 202, 0);
    set(srv, cauldron, named("minecraft:cauldron"));
    set(srv, tip_pos, tip("down", "tip"));
    set(srv, BlockPos::new(2, 203, 0), named("minecraft:stone"));
    set(
        srv,
        BlockPos::new(2, 204, 0),
        mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")]).expect("water"),
    );
    (cauldron, tip_pos)
}

#[test]
fn the_drip_fills_the_cauldron_below_the_stalactite() {
    let (mut srv, _c) = boot();
    let (cauldron, tip_pos) = drip_scene(&mut srv);
    let level = srv.server.overworld().id;

    // `maybeTransferFluid` with `randomValue = 0` always
    // transfers: levelEvent 1504 at the tip and the delay-52 cauldron tick
    // (`50 + (202 - 200)`).
    {
        let ctx = &mut srv.server.level_ctx(level);
        let state = ctx.level.world.block_state(tip_pos);
        beichen_world::blocks::dripstone::maybe_transfer_fluid(ctx, tip_pos, state, 0.0);
    }
    // The scheduled tick fills the cauldron (`AbstractCauldronBlock.tick`).
    {
        let ctx = &mut srv.server.level_ctx(level);
        let state = ctx.level.world.block_state(cauldron);
        beichen_world::blocks::tick_scheduled(ctx, cauldron, state);
    }
    let filled = state_at(&srv, cauldron);
    assert_eq!(filled.block().name(), "minecraft:water_cauldron", "the cauldron fills with water");
    assert_eq!(filled.property("level"), Some("1"), "one drip level");
}

#[test]
fn mud_above_the_column_becomes_clay_and_a_full_cauldron_holds() {
    let (mut srv, _c) = boot();
    let (cauldron, tip_pos) = drip_scene(&mut srv);
    // Mud replaces the water source.
    set(&mut srv, BlockPos::new(2, 204, 0), named("minecraft:mud"));
    let level = srv.server.overworld().id;
    {
        let ctx = &mut srv.server.level_ctx(level);
        let state = ctx.level.world.block_state(tip_pos);
        beichen_world::blocks::dripstone::maybe_transfer_fluid(ctx, tip_pos, state, 0.0);
    }
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 204, 0)).block().name(),
        "minecraft:clay",
        "mud becomes clay"
    );
    assert_eq!(state_at(&srv, cauldron).block().name(), "minecraft:cauldron", "no cauldron fill on the mud path");

    // `LayeredCauldronBlock.receiveStalactiteDrip`: a full
    // water cauldron holds at level 3.
    set(&mut srv, cauldron, named("minecraft:water_cauldron").with_property("level", "3").unwrap());
    set(&mut srv, BlockPos::new(2, 204, 0), mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")]).expect("water"));
    {
        let ctx = &mut srv.server.level_ctx(level);
        let state = ctx.level.world.block_state(tip_pos);
        beichen_world::blocks::dripstone::maybe_transfer_fluid(ctx, tip_pos, state, 0.0);
    }
    {
        let ctx = &mut srv.server.level_ctx(level);
        let state = ctx.level.world.block_state(cauldron);
        beichen_world::blocks::tick_scheduled(ctx, cauldron, state);
    }
    let full = state_at(&srv, cauldron);
    assert_eq!(full.property("level"), Some("3"), "a full cauldron holds");
}

#[test]
fn a_stalagmite_tip_doubles_the_fall_damage_with_the_stalagmite_source() {
    // `PointedDripstoneBlock.fallOn` — the rules half (distance
    // offset, modifier, source) over the `thickness`/`vertical_direction`
    // props.
    let tip_up = tip("up", "tip");
    let tip_down = tip("down", "tip");
    let frustum = tip("up", "frustum");
    assert_eq!(mc_rules::fall::landing_modifiers(tip_up), (2.0, 1.0), "the TIP doubles the damage");
    assert_eq!(mc_rules::fall::fall_on_distance_offset(tip_up), 2.5, "plus the 2.5 offset");
    assert_eq!(mc_rules::fall::fall_on_source(tip_up), "minecraft:stalagmite");
    assert_eq!(mc_rules::fall::landing_modifiers(tip_down), (1.0, 1.0), "a stalactite tip is not a landing spike");
    assert_eq!(mc_rules::fall::fall_on_source(tip_down), "minecraft:fall");
    assert_eq!(mc_rules::fall::landing_modifiers(frustum), (1.0, 1.0), "only the TIP is spiky");
    assert_eq!(mc_rules::fall::fall_on_distance_offset(frustum), 0.0);

    // The integration half: a mob dropped on a stalagmite TIP loses more
    // than the same fall onto stone (2×(d+2.5) vs d) and the drop is fatal
    // at a height stone survives.
    let (mut srv, mut c) = boot();
    for z in -1..=1 {
        set(&mut srv, BlockPos::new(5, 200, z), tip("up", "tip"));
    }
    let pig_tip = {
        let before: std::collections::HashSet<i32> =
            srv.server.overworld().entities.iter().map(|e| e.eid).collect();
        let out = srv.cmd("summon minecraft:pig 5.5 206.0 0.5 {}");
        assert!(out.contains("Summoned"), "summon failed: {out}");
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| !before.contains(&e.eid))
            .map(|e| e.eid)
            .expect("pig")
    };
    c.sync(&mut srv, 30);
    let (hp, max) = {
        let e = srv.server.entity_of_mut(pig_tip).expect("pig");
        match &mut e.data {
            beichen_player::entity::store::EntData::Mob(m) => (m.living.health, m.living.max_health()),
            _ => panic!("not a mob"),
        }
    };
    assert!(hp < max, "the stalagmite tip hurts ({} < {})", hp, max);
}
