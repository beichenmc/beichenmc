//! `CoralFanBlock` (`CoralFanBlock`) — the five live floor fans over
//! `BaseCoralPlantTypeBlock` (`BaseCoralPlantTypeBlock`): `onPlace`
//! arms the `60 + nextInt(40)` die tick out of water, `tick` writes
//! the dead fan with `WATERLOGGED` forced off (flag 2), and `updateShape:
//! 42-58` pops the fan on a DOWN support loss, re-arms the die tick and
//! schedules the water retick while waterlogged. `canSurvive` is the
//! BaseCoralPlantTypeBlock sturdy-up rule.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::fluid::FluidKind;
use mc_data::math::BlockPos;

const N: &str = "CoralFanBot";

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
fn dry_fan_arms_the_die_tick_on_write_and_dies_unwaterlogged() {
    let (mut srv, mut c) = boot();
    // `onPlace` runs on every write: a dry, unwaterlogged fan is
    // alive for the 60-tick minimum and dead by 99.
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 4 201 0 minecraft:tube_coral_fan[waterlogged=false]");
    // `sync` ticks twice, so 2 + 57 = 59 ticks after the write: still inside the 60-tick minimum.
    c.sync(&mut srv, 2);
    srv.tick_n(57);
    assert_eq!(state_at(&srv, BlockPos::new(4, 201, 0)).block().name(), "minecraft:tube_coral_fan", "alive at 59");
    srv.tick_n(45);
    let st = state_at(&srv, BlockPos::new(4, 201, 0));
    assert_eq!(st.block().name(), "minecraft:dead_tube_coral_fan", "dead after 60..=99 ticks");
    assert_eq!(st.property("waterlogged"), Some("false"), "tick:37 forces WATERLOGGED off");
    assert_eq!(count_drops(&srv, "minecraft:tube_coral_fan"), 0, "the die write drops nothing");
}

#[test]
fn self_waterlogged_fan_never_dies() {
    let (mut srv, mut c) = boot();
    // `scanForWater` reads the fan's own WATERLOGGED first, so the
    // `tryScheduleDieTick` in onPlace never arms.
    srv.cmd("setblock 6 200 0 minecraft:stone");
    srv.cmd("setblock 6 201 0 minecraft:brain_coral_fan[waterlogged=true]");
    c.sync(&mut srv, 2);
    srv.tick_n(150);
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 201, 0)).block().name(),
        "minecraft:brain_coral_fan",
        "a waterlogged fan never dies"
    );
}

#[test]
fn support_loss_pops_the_fan_and_waterlogged_fans_retick_water() {
    let (mut srv, mut c) = boot();
    // canSurvive — stone below is sturdy UP.
    srv.cmd("setblock 8 200 0 minecraft:stone");
    srv.cmd("setblock 8 201 0 minecraft:bubble_coral_fan[waterlogged=true]");
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, BlockPos::new(8, 201, 0)).block().name(), "minecraft:bubble_coral_fan", "supported");

    // `updateShape` — the DOWN neighbour change that breaks
    // `canSurvive` returns AIR inline (no scheduled tick); the
    // `destroyBlock(pos, true)` behind it refills a waterlogged cell with its
    // fluid (`Level.destroyBlock` → `createLegacyBlock`), so water remains.
    srv.cmd("setblock 8 200 0 minecraft:air");
    assert_eq!(
        state_at(&srv, BlockPos::new(8, 201, 0)).block().name(),
        "minecraft:water",
        "DOWN support loss pops the fan into its water"
    );
    c.sync(&mut srv, 2);
    // `blocks/bubble_coral_fan.json`: the fan only drops itself under
    // silk touch — a plain bare-hand pop pays nothing.
    assert_eq!(count_drops(&srv, "minecraft:bubble_coral_fan"), 0, "silk-touch-only loot");

    // `updateShape` — a waterlogged fan schedules the Fluids.WATER
    // retick on every shape update (a neighbour change that keeps it).
    srv.cmd("setblock 10 200 0 minecraft:stone");
    srv.cmd("setblock 10 201 0 minecraft:fire_coral_fan[waterlogged=true]");
    c.sync(&mut srv, 2);
    srv.cmd("setblock 11 201 0 minecraft:stone");
    assert!(water_tick_scheduled(&srv, BlockPos::new(10, 201, 0)), "waterlogged fan reticks water");
}

#[test]
fn fan_cannot_survive_without_a_sturdy_top() {
    // canSurvive via the generic survival dispatch: air below = no.
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let fan = mc_data::block::Block::from_name("minecraft:horn_coral_fan")
        .unwrap()
        .default_state()
        .with_property("waterlogged", "false")
        .unwrap();
    srv.cmd("setblock 14 200 0 minecraft:air");
    let ok = beichen_world::behavior::can_survive(&srv.server.level_ctx(level), fan, BlockPos::new(14, 201, 0));
    assert!(!ok, "air below cannot hold a coral fan");
    srv.cmd("setblock 14 200 0 minecraft:stone");
    let ok = beichen_world::behavior::can_survive(&srv.server.level_ctx(level), fan, BlockPos::new(14, 201, 0));
    assert!(ok, "a sturdy top holds it");
}
