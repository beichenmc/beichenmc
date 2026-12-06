//! `CoralPlantBlock` (`CoralPlantBlock`) — the five live floor plants
//! over `BaseCoralPlantTypeBlock` (`BaseCoralPlantTypeBlock`):
//! `onPlace` arms the `60 + nextInt(40)` die tick out of water,
//! `tick` writes the dead plant with `WATERLOGGED` forced off (flag 2),
//! and `updateShape` pops the plant on a DOWN support loss, re-arms the
//! die tick and schedules the water retick while waterlogged. `canSurvive` is
//! the BaseCoralPlantTypeBlock sturdy-up rule, and `scanForWater`
//!  counts the plant's own WATERLOGGED flag and any neighbour water.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::fluid::FluidKind;
use mc_data::math::BlockPos;

const N: &str = "CoralPlantBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

fn water_tick_scheduled(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world_ticks.fluids.has_scheduled(pos, FluidKind::WATER)
}

#[test]
fn dry_plant_arms_the_die_tick_on_write_and_dies_unwaterlogged() {
    let (mut srv, mut c) = boot();
    // `onPlace` runs on every write: the die tick is 60..=99 ticks
    // out, so the plant is alive at +50 and dead by +110 (setup ticks
    // only push both checks later, never earlier).
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 4 201 0 minecraft:brain_coral[waterlogged=false]");
    c.sync(&mut srv, 2);
    srv.tick_n(50);
    assert_eq!(state_at(&srv, BlockPos::new(4, 201, 0)).block().name(), "minecraft:brain_coral", "alive at +50");
    srv.tick_n(60);
    let st = state_at(&srv, BlockPos::new(4, 201, 0));
    assert_eq!(st.block().name(), "minecraft:dead_brain_coral", "dead after 60..=99 ticks");
    assert_eq!(st.property("waterlogged"), Some("false"), "tick:43 forces WATERLOGGED off");
    c.sync(&mut srv, 2);
    assert_eq!(count_drops(&srv, "minecraft:brain_coral"), 0, "the die write drops nothing");
}

#[test]
fn self_waterlogged_and_neighbour_wet_plants_never_die() {
    let (mut srv, mut c) = boot();
    // `scanForWater` reads the plant's own WATERLOGGED first, so the
    // `tryScheduleDieTick` in onPlace never arms.
    srv.cmd("setblock 6 200 0 minecraft:stone");
    srv.cmd("setblock 6 201 0 minecraft:tube_coral[waterlogged=true]");
    // A dry plant with a water neighbour: `scanForWater` finds the
    // neighbour's `FluidTags.WATER`, so the die tick never arms either.
    srv.cmd("setblock 8 200 0 minecraft:stone");
    srv.cmd("setblock 8 201 0 minecraft:horn_coral[waterlogged=false]");
    srv.cmd("setblock 9 201 0 minecraft:water");
    c.sync(&mut srv, 2);
    srv.tick_n(150);
    assert_eq!(state_at(&srv, BlockPos::new(6, 201, 0)).block().name(), "minecraft:tube_coral", "self-waterlogged never dies");
    assert_eq!(state_at(&srv, BlockPos::new(8, 201, 0)).block().name(), "minecraft:horn_coral", "wet neighbour keeps it alive");
}

#[test]
fn support_loss_pops_the_plant_and_waterlogged_plants_retick_water() {
    let (mut srv, mut c) = boot();
    // canSurvive — stone below is sturdy UP.
    srv.cmd("setblock 10 200 0 minecraft:stone");
    srv.cmd("setblock 10 201 0 minecraft:bubble_coral[waterlogged=true]");
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, BlockPos::new(10, 201, 0)).block().name(), "minecraft:bubble_coral", "supported");

    // `updateShape` — the DOWN neighbour change that breaks
    // `canSurvive` returns AIR inline; the `destroyBlock(pos, true)` behind it
    // refills a waterlogged cell with its fluid, so water remains.
    srv.cmd("setblock 10 200 0 minecraft:air");
    assert_eq!(
        state_at(&srv, BlockPos::new(10, 201, 0)).block().name(),
        "minecraft:water",
        "DOWN support loss pops the plant into its water"
    );
    c.sync(&mut srv, 2);
    // `blocks/bubble_coral.json`: silk-touch-only self drop.
    assert_eq!(count_drops(&srv, "minecraft:bubble_coral"), 0, "silk-touch-only loot");

    // `updateShape` — a waterlogged plant schedules the Fluids.WATER
    // retick on every shape update (a horizontal neighbour change keeps it).
    srv.cmd("setblock 12 200 0 minecraft:stone");
    srv.cmd("setblock 12 201 0 minecraft:fire_coral[waterlogged=true]");
    c.sync(&mut srv, 2);
    srv.cmd("setblock 13 201 0 minecraft:stone");
    assert!(water_tick_scheduled(&srv, BlockPos::new(12, 201, 0)), "waterlogged plant reticks water");
}

#[test]
fn plant_cannot_survive_without_a_sturdy_top() {
    // canSurvive via the generic survival dispatch: air below = no.
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let plant = mc_data::block::Block::from_name("minecraft:tube_coral")
        .unwrap()
        .default_state()
        .with_property("waterlogged", "false")
        .unwrap();
    srv.cmd("setblock 16 200 0 minecraft:air");
    let ok = beichen_world::behavior::can_survive(&srv.server.level_ctx(level), plant, BlockPos::new(16, 201, 0));
    assert!(!ok, "air below cannot hold a coral plant");
    srv.cmd("setblock 16 200 0 minecraft:stone");
    let ok = beichen_world::behavior::can_survive(&srv.server.level_ctx(level), plant, BlockPos::new(16, 201, 0));
    assert!(ok, "a sturdy top holds it");
}
