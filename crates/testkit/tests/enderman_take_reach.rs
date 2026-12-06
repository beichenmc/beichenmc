//! `Enderman.EndermanTakeBlockGoal.tick` reach (`Enderman`): the
//! target is reachable when `level.clip(ClipContext(from, to, OUTLINE, NONE,
//! enderman))` misses (`BlockHitResult.miss(to, ..., BlockPos.containing(to))`)
//! or hits the target cell itself. The target block is never an obstruction to
//! its own pickup, so a grass block in open air next to the enderman is taken.
//! A block between the enderman and the target blocks the pickup.
//!
//! The second half covers `EndermanLeaveBlockGoal.canPlaceBlock` (`Enderman`): the cell below is
//! a full collision block, the carried block survives at the cell, and no living entity overlaps the cell.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "EndReach";

/// The carried block's name, or `None` when the enderman carries nothing.
fn carried(srv: &TestServer, eid: i32) -> Option<&'static str> {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Enderman { carried, .. } => carried.map(|s| s.block().name()),
            _ => panic!("not an enderman"),
        },
        _ => panic!("not a mob"),
    }
}

/// Holds the enderman on its spawn cell (feet at (0.5, 201, 0.5), the store's box centre at +1.45). Its
/// `WaterAvoidingRandomStrollGoal` (`Enderman`) would walk it off the 31-block platform within a few
/// hundred ticks, and a fall out of the world removes it. The take goal runs before the tick's movement,
/// so each tick's roll sees the cell.
fn pin_to_cell(srv: &mut TestServer, eid: i32) {
    let e = srv.server.entity_of_mut(eid).expect("enderman");
    e.pos = mc_data::math::Vec3::new(0.5, 201.0 + 1.45, 0.5);
    e.vel = mc_data::math::Vec3::new(0.0, 0.0, 0.0);
}

/// Sets the enderman's carried block as the take goal would (`EndermanTakeBlockGoal`'s write, `Enderman`).
fn carry(srv: &mut TestServer, eid: i32, block: &str) {
    let state = Block::from_name(block).expect("block").default_state();
    let e = srv.server.entity_of_mut(eid).expect("enderman");
    match &mut e.data {
        EntData::Mob(m) => {
            match &mut m.variant {
                MobVariant::Enderman { carried, .. } => *carried = Some(state),
                _ => panic!("not an enderman"),
            }
            m.ai.state.has_carried_block = true;
        }
        _ => panic!("not a mob"),
    }
}

/// The 3x2x3 cells the leave goal can pick around the enderman's cell (`Enderman`): x and z in
/// `floor(0.5 - 1 + 2r)` (-1..=1), y in `floor(201 + 2r)` (201..=202).
fn leave_cells() -> impl Iterator<Item = BlockPos> {
    (201..=202).flat_map(|y| (-1..=1).flat_map(move |x| (-1..=1).map(move |z| BlockPos::new(x, y, z))))
}

fn boot() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // No natural endermen while the test runs: the pickup must be ours.
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("gamerule mob_griefing true");
    // Midnight, with the clock frozen. From 600 ticks on, a daylit enderman under open sky
    // runs the bright-day teleport (`Enderman`), which would move it out of the
    // test cell and make the 6000-tick window measure the teleport instead of the pickup.
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    // Clear sky: an enderman in rain takes water damage each tick (`Enderman.isSensitiveToWater`,
    // `LivingEntity`) and dies under the open sky the test cell has.
    srv.cmd("gamerule advance_weather false");
    srv.cmd("weather clear 1000000");
    let mut c = FakeClient::connect(&mut srv, N);
    // Far from the enderman, so the enderman never stares at or targets the player.
    srv.tp(N, 12.5, 201.0, 12.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 8);
    let eid = srv.summon_plain("minecraft:enderman", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    (srv, c, eid)
}

#[test]
fn enderman_takes_an_adjacent_grass_block_in_open_air() {
    let (mut srv, _c, eid) = boot();
    let target = BlockPos::new(1, 201, 0);
    srv.cmd("setblock 1 201 0 minecraft:grass_block");
    assert_eq!(srv.block_name(target), "minecraft:grass_block", "the target is placed");

    // The enderman stands at feet y = 201 (the store keeps the box centre, 202.45). Per tick the goal
    // rolls 1 in `reducedTickDelay(20)` = 10 (`Enderman`), then picks the target with
    // probability 1/4 (x = floor(-1.5 + 4r) = 1) * 1/4 (z = floor(-1.5 + 4r) = 0) * 1/3 (y = 201) = 1/48:
    // 1/480 per tick, and 6000 ticks miss it with probability (479/480)^6000 ~ 4e-6.
    let mut picked = false;
    for _ in 0..6000 {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        if carried(&srv, eid).is_some() {
            picked = true;
            break;
        }
    }
    assert!(picked, "vanilla takes an adjacent grass block in open air (its own cell is no obstruction)");
    assert_eq!(carried(&srv, eid), Some("minecraft:grass_block"), "the carried state is the grass block");
    assert_eq!(srv.block_name(target), "minecraft:air", "the taken block is removed from the world");
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => assert!(m.ai.state.has_carried_block, "the carried flag is set"),
        _ => panic!("not a mob"),
    }
}

#[test]
fn enderman_does_not_take_a_block_behind_a_wall() {
    let (mut srv, _c, eid) = boot();
    // The ray from the enderman's cell (0,201,0) to the grass at (2,201,0) crosses the stone at (1,201,0), so the
    // clip hits the wall first and the grass is out of reach (`Enderman`). The grass is picked with
    // probability 1/8 * 1/4 * 1/3 / 10 = 1/960 per tick, so 12000 ticks would take it without the wall.
    srv.cmd("setblock 1 201 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:grass_block");
    for _ in 0..12000 {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        assert_eq!(carried(&srv, eid), None, "a block behind a wall is never taken");
    }
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 0)), "minecraft:grass_block", "the grass stays in place");
    assert_eq!(srv.block_name(BlockPos::new(1, 201, 0)), "minecraft:stone", "the wall stays in place");
}

// --- EndermanLeaveBlockGoal.canPlaceBlock (`Enderman`) ----------------------------------------------

/// Leave goal rolls 1 in `reducedTickDelay(2000)` = 1000 per tick (`Enderman`); a cell is picked
/// at the y=201 layer with probability 1/2. 20000 ticks give ~20 attempts, so a placement is near-certain
/// (miss probability e^-10).
const LEAVE_TICKS: u32 = 20000;

#[test]
fn enderman_leave_needs_a_full_collision_block_below() {
    let (mut srv, _c, eid) = boot();
    // Bottom slabs under every candidate cell: their collision shape is not a full block
    // (`BlockState.isCollisionShapeFullBlock`, `Enderman`).
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:oak_slab");
    carry(&mut srv, eid, "minecraft:grass_block");
    for _ in 0..LEAVE_TICKS {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        assert!(carried(&srv, eid).is_some(), "a slab is not a full collision block: nothing is placed");
    }
    assert!(
        leave_cells().all(|p| srv.block_name(p) == "minecraft:air"),
        "no candidate cell takes the grass"
    );
}

/// `Block.updateFromNeighbourShapes` (`Block`) runs before the gates: a dandelion on stone fails
/// `VegetationBlock.updateShape`'s `canSurvive` (`VegetationBlock`) and becomes air, so the cell takes air
/// and the enderman drops the flower (`setCarriedBlock(null)`, `Enderman`). No dandelion is placed.
#[test]
fn enderman_leave_drops_a_flower_that_cannot_survive_the_cell() {
    let (mut srv, _c, eid) = boot();
    carry(&mut srv, eid, "minecraft:dandelion");
    for _ in 0..LEAVE_TICKS {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        if carried(&srv, eid).is_none() {
            break;
        }
    }
    assert_eq!(carried(&srv, eid), None, "the flower is dropped at the first cell the gates reach");
    assert!(
        leave_cells().all(|p| srv.block_name(p) != "minecraft:dandelion"),
        "no dandelion is placed on stone"
    );
}

#[test]
fn enderman_leave_is_blocked_by_a_living_entity_in_the_cell() {
    let (mut srv, _c, eid) = boot();
    // A NoAI giant (3.6 x 12) overlaps every candidate cell; `level.getEntities(enderman, unitCube)` is then
    // non-empty (`Enderman`), so nothing is placed. The enderman itself is excluded (`except`).
    srv.summon_eid("minecraft:giant", 0.5, 201.0, 0.5, "{NoAI:1b}");
    carry(&mut srv, eid, "minecraft:grass_block");
    for _ in 0..LEAVE_TICKS {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        assert!(carried(&srv, eid).is_some(), "a giant overlaps every candidate cell: nothing is placed");
    }
    assert!(
        leave_cells().all(|p| srv.block_name(p) == "minecraft:air"),
        "no candidate cell takes the grass"
    );
}

#[test]
fn enderman_leave_places_the_carried_block_on_full_support() {
    let (mut srv, _c, eid) = boot();
    carry(&mut srv, eid, "minecraft:grass_block");
    for _ in 0..LEAVE_TICKS {
        pin_to_cell(&mut srv, eid);
        srv.tick_n(1);
        if carried(&srv, eid).is_none() {
            break;
        }
    }
    assert_eq!(carried(&srv, eid), None, "on full stone with a clear cell the grass is placed");
    let placed: Vec<BlockPos> = leave_cells().filter(|p| srv.block_name(*p) == "minecraft:grass_block").collect();
    assert_eq!(placed.len(), 1, "exactly one grass block is placed, got {placed:?}");
    assert_eq!(placed[0].y, 201, "the cell sits on the stone at y=200");
}
