//! `DriedGhastBlock` (`DriedGhastBlock`): hydration, the ghastling spawn
//! and waterlogging.
//! - `randomTick` arms the 5000-tick delay on a hydrated or waterlogged
//!   block; a dry, empty block arms nothing.
//! - `tick`: a dry block with hydration above 0 loses one level.
//! - `tickWaterlogged` / `spawnGhastling`: a waterlogged block
//!   gains a level per tick up to 3, then the cell reverts to its water and a
//!   baby happy ghast spawns at the bottom centre, facing the block's yaw.
//! - `getStateForPlacement` faces the placer and waterlogs from the
//!   replaced fluid; `placeLiquid` waterlogs a dry block in place.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{state_for_placement, PlaceContext};
use beichen_world::fluid;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;

const N: &str = "GhastBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn dried(hydration: u8, waterlogged: bool, facing: &str) -> BlockState {
    Block::from_name("minecraft:dried_ghast")
        .expect("dried_ghast")
        .default_state()
        .with_property("facing", facing)
        .unwrap()
        .with_property("hydration", &hydration.to_string())
        .unwrap()
        .with_property("waterlogged", if waterlogged { "true" } else { "false" })
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn hydration_at(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    let st = state_at(srv, pos);
    if st.block().name() != "minecraft:dried_ghast" {
        return None;
    }
    st.property("hydration").and_then(|v| v.parse().ok())
}

fn armed(srv: &TestServer, pos: BlockPos) -> bool {
    let block = state_at(srv, pos).block();
    srv.server.overworld().world_ticks.blocks.has_scheduled(pos, block)
}

/// Run the random-tick dispatch once at `pos` (`BlockState.randomTick`).
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let level = srv.server.overworld().id;
    let state = state_at(srv, pos);
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// Pull the armed scheduled tick forward to the next tick (the 5000-tick delay
/// is not waited out). `clear_area` drops the armed entry first, since the
/// scheduler dedupes per `(pos, block)`.
fn hurry(srv: &mut TestServer, pos: BlockPos) {
    let block = state_at(srv, pos).block();
    let wt = &mut srv.server.overworld_mut().world_ticks;
    wt.blocks.clear_area(pos, pos);
    wt.schedule_block(pos, block, 1, 0, true);
}

/// `(age, yaw)` of every live happy ghast in the overworld.
fn ghasts(srv: &TestServer) -> Vec<(i32, f32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:happy_ghast" && !e.removed)
        .map(|e| {
            let age = match &e.data {
                EntData::Mob(m) => m.age,
                _ => 0,
            };
            (age, e.y_rot)
        })
        .collect()
}

#[test]
fn random_tick_arms_the_delay_only_for_hydrated_or_waterlogged_blocks() {
    let (mut srv, _c) = boot();
    let dry_empty = BlockPos::new(2, 201, 0);
    let dry_wet = BlockPos::new(3, 201, 0);
    let wet = BlockPos::new(4, 201, 0);

    set(&mut srv, dry_empty, dried(0, false, "north"));
    set(&mut srv, dry_wet, dried(2, false, "north"));
    set(&mut srv, wet, dried(0, true, "north"));

    random_tick(&mut srv, dry_empty);
    assert!(!armed(&srv, dry_empty), "a dry block at hydration 0 arms nothing");

    random_tick(&mut srv, dry_wet);
    assert!(armed(&srv, dry_wet), "a hydrated block arms the hydration tick");

    random_tick(&mut srv, wet);
    assert!(armed(&srv, wet), "a waterlogged block arms the hydration tick");
}

#[test]
fn a_dry_hydrated_block_loses_one_level_per_scheduled_tick() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, dried(2, false, "north"));

    hurry(&mut srv, pos);
    srv.tick_n(2);
    assert_eq!(hydration_at(&srv, pos), Some(1), "the dry tick drops hydration by one");

    hurry(&mut srv, pos);
    srv.tick_n(2);
    assert_eq!(hydration_at(&srv, pos), Some(0), "the next dry tick reaches zero");
}

#[test]
fn a_waterlogged_block_hydrates_to_three_then_spawns_a_baby_ghastling() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, dried(0, true, "north"));

    // Three hydration steps (`tickWaterlogged`: 0 -> 1 -> 2 -> 3).
    for want in 1..=3 {
        hurry(&mut srv, pos);
        srv.tick_n(2);
        assert_eq!(hydration_at(&srv, pos), Some(want), "hydration steps to {want}");
        assert_eq!(state_at(&srv, pos).property("waterlogged"), Some("true"), "still waterlogged");
    }
    assert!(ghasts(&srv).is_empty(), "no ghastling before the spawn tick");

    // The tick at hydration 3 spawns the ghastling (`spawnGhastling`).
    hurry(&mut srv, pos);
    srv.tick_n(1);
    assert_eq!(
        state_at(&srv, pos).block().name(),
        "minecraft:water",
        "the spawn removes the block and leaves the water it was in"
    );
    let found = ghasts(&srv);
    assert_eq!(found.len(), 1, "exactly one happy ghast spawned: {found:?}");
    let (age, yaw) = found[0];
    // `setBaby(true)` → `AgeableMob.getBabyStartAge` = -24000 (`AgeableMob`);
    // a few ticks have passed since the spawn, so the baby is still under age 0.
    assert!((-24000..0).contains(&age), "the ghastling is a baby (age {age})");
    // `Direction.getYRot(NORTH)` = 180 (`DriedGhastBlock`).
    assert_eq!(yaw, 180.0, "the ghastling faces the block's yaw");
    let ghast = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:happy_ghast" && !e.removed)
        .expect("ghastling entity");
    // `add_mob` puts the box centre at feet + half the baby box
    // (`BABY_SCALE` 0.2375, `HappyGhast`); `feet_pos` now reads the
    // mob's real dims, so the feet land on the block's bottom centre.
    let feet = ghast.feet_pos();
    assert!(
        (feet.x - 2.5).abs() < 1e-9 && (feet.y - 201.0).abs() < 1e-9 && (feet.z - 0.5).abs() < 1e-9,
        "the ghastling spawns at the bottom centre of the block, got {feet:?}"
    );
}

#[test]
fn a_dry_block_at_full_hydration_never_spawns() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, dried(3, false, "north"));
    hurry(&mut srv, pos);
    srv.tick_n(3);
    assert_eq!(hydration_at(&srv, pos), Some(2), "a dry block drains rather than spawns");
    assert!(ghasts(&srv).is_empty(), "only the waterlogged tick spawns");
}

#[test]
fn placement_faces_the_placer_and_waterlogs_from_the_replaced_water() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(5, 201, 0);
    let ctx = PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: 1,
        cursor: (0.5, 1.0, 0.5),
        // A placer looking south (yaw 0) places a block facing north
        // (`getHorizontalDirection().getOpposite()`).
        yaw: 0.0,
        x_rot: 0.0,
        item: Item::from_name("minecraft:dried_ghast").expect("dried_ghast item"),
        block: Block::from_name("minecraft:dried_ghast").expect("dried_ghast"),
        secondary_use: false,
    };

    // Dry placement: not waterlogged.
    set(&mut srv, pos, Block::from_name("minecraft:air").unwrap().default_state());
    {
        let mut ctx_level = srv.server.level_ctx(level);
        let placed = state_for_placement(&mut ctx_level, &ctx).expect("placement");
        assert_eq!(placed.property("facing"), Some("north"));
        assert_eq!(placed.property("waterlogged"), Some("false"));
    }

    // Placed into a water source: waterlogged (`isWaterSource`).
    set(&mut srv, pos, Block::from_name("minecraft:water").unwrap().default_state());
    {
        let mut ctx_level = srv.server.level_ctx(level);
        let placed = state_for_placement(&mut ctx_level, &ctx).expect("placement");
        assert_eq!(placed.property("waterlogged"), Some("true"), "placed into water");
    }
}

#[test]
fn a_bucket_of_water_waterlogs_a_dry_block_in_place() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(6, 201, 0);
    set(&mut srv, pos, dried(1, false, "east"));
    {
        let mut ctx_level = srv.server.level_ctx(level);
        assert!(fluid::waterlog_container(&mut ctx_level, pos), "placeLiquid accepts water");
    }
    let st = state_at(&srv, pos);
    assert_eq!(st.block().name(), "minecraft:dried_ghast", "the block stays a dried ghast");
    assert_eq!(st.property("waterlogged"), Some("true"));
    assert_eq!(st.property("hydration"), Some("1"), "hydration is kept");
    assert_eq!(st.property("facing"), Some("east"), "facing is kept");
}
