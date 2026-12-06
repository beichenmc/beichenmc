//! Support rules for buttons, pressure plates and carpets, each against the
//! vanilla `canSurvive` of its class:
//! - `ButtonBlock` extends `FaceAttachedHorizontalDirectionalBlock`:
//!   `canSurvive` = `canAttach(pos, connected.opposite())`
//!   (`FaceAttachedHorizontalDirectionalBlock`), a FULL-sturdy wall,
//!   floor or ceiling behind the button. The button classifies `FaceAttached`,
//!   never `BelowSturdy`.
//! - `BasePressurePlateBlock.canSurvive` (`BasePressurePlateBlock`) =
//!   `canSupportRigidBlock(below) || canSupportCenter(below, UP)`
//!   (`Block`): a fence top (CENTER support only) holds a plate.
//! - `CarpetBlock.canSurvive` (`CarpetBlock`) = `!isEmptyBlock(below)`:
//!   any non-air block holds a carpet. `MossyCarpetBlock.canSurvive`
//!   (`MossyCarpetBlock`) keeps the same rule for a base
//!   `pale_moss_carpet`.

use beichen_testkit::TestServer;
use beichen_world::blocks::Kind;
use mc_data::block::Block;
use mc_data::math::BlockPos;

/// Full-stone plate (FULL support short-circuits `SupportType.RIGID`).
const STONE_PLATE: BlockPos = BlockPos::new(8, 201, 6);

/// Wall button facing east: wall at x=1, button at x=2, air below.
const WALL: BlockPos = BlockPos::new(2, 202, 3);
/// Floor button on the platform stone.
const FLOOR: BlockPos = BlockPos::new(4, 201, 3);
/// Pressure plate on a fence top (fence at y=201, plate at y=202).
const PLATE: BlockPos = BlockPos::new(2, 202, 6);
/// Wool, moss and pale moss carpets over fences (x = 2, 4, 6; z = 9).
const WOOL: BlockPos = BlockPos::new(2, 202, 9);
const MOSS: BlockPos = BlockPos::new(4, 202, 9);
const PALE: BlockPos = BlockPos::new(6, 202, 9);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// Drop the support under `pos` and let the neighbour shape update run.
fn remove(srv: &mut TestServer, pos: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:air", pos.x, pos.y, pos.z));
    srv.tick_n(3);
}

#[test]
fn button_classifies_face_attached_and_plates_carpets_below_sturdy() {
    let srv = boot();
    let kind = |n: &str| srv.server.core.behaviors.kind(Block::from_name(n).expect(n));
    for n in ["minecraft:stone_button", "minecraft:oak_button", "minecraft:polished_blackstone_button"] {
        assert_eq!(kind(n), Kind::FaceAttached, "{n} is a FaceAttachedHorizontalDirectionalBlock");
    }
    for n in [
        "minecraft:stone_pressure_plate",
        "minecraft:oak_pressure_plate",
        "minecraft:heavy_weighted_pressure_plate",
        "minecraft:light_weighted_pressure_plate",
        "minecraft:white_carpet",
        "minecraft:moss_carpet",
        "minecraft:pale_moss_carpet",
    ] {
        assert_eq!(kind(n), Kind::BelowSturdy, "{n} keeps its own canSurvive under BelowSturdy");
    }
}

#[test]
fn wall_button_holds_its_wall_not_the_floor() {
    let mut srv = boot();
    // Stone wall at x=1, button facing east at x=2, air underneath.
    srv.cmd("setblock 1 202 3 minecraft:stone");
    srv.cmd("setblock 2 202 3 minecraft:stone_button[face=wall,facing=east,powered=false]");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, WALL), "minecraft:stone_button", "FULL wall behind the button holds it over air");

    // The wall goes: `FaceAttachedHorizontalDirectionalBlock.updateShape` pops it.
    srv.cmd("setblock 1 202 3 minecraft:air");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, WALL), "minecraft:air", "losing the attached wall pops the button");

    // Floor button on the stone platform (`face=floor` attaches UP).
    srv.cmd("setblock 4 201 3 minecraft:stone_button[face=floor,facing=north,powered=false]");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, FLOOR), "minecraft:stone_button", "floor button holds on the stone floor");
}

#[test]
fn pressure_plate_holds_on_a_fence_top_center_support() {
    let mut srv = boot();
    // Plate first over air, then the fence under it: the fence's neighbour
    // shape update must keep the plate (`canSupportCenter(below, UP)`), not pop
    // it as a FULL-only support would.
    srv.cmd("setblock 2 202 6 minecraft:stone_pressure_plate[powered=false]");
    srv.cmd("setblock 2 201 6 minecraft:oak_fence");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, PLATE), "minecraft:stone_pressure_plate", "fence top is CENTER support");

    remove(&mut srv, BlockPos::new(2, 201, 6));
    assert_eq!(name_at(&srv, PLATE), "minecraft:air", "losing the fence pops the plate");

    // A plate on the full stone platform holds (the FULL face covers the RIGID frame).
    srv.cmd("setblock 8 201 6 minecraft:stone_pressure_plate[powered=false]");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, STONE_PLATE), "minecraft:stone_pressure_plate", "full stone holds a plate");
}

#[test]
fn carpets_hold_on_any_non_air_block() {
    let mut srv = boot();
    // `CarpetBlock.canSurvive` = `!isEmptyBlock(below)`: a fence top is not a
    // FULL face, but it is not air either.
    for (carpet, fence_x, state) in [
        (WOOL, 2, "minecraft:white_carpet"),
        (MOSS, 4, "minecraft:moss_carpet"),
        (PALE, 6, "minecraft:pale_moss_carpet[bottom=true]"),
    ] {
        srv.cmd(&format!("setblock {} {} {} {state}", carpet.x, carpet.y, carpet.z));
        srv.cmd(&format!("setblock {fence_x} 201 9 minecraft:oak_fence"));
        srv.tick_n(3);
        assert_eq!(name_at(&srv, carpet), state.split('[').next().unwrap(), "{state} holds on a fence");
    }
    // Pulling the fences: the carpets have nothing under them and pop.
    for (carpet, fence_x) in [(WOOL, 2), (MOSS, 4), (PALE, 6)] {
        remove(&mut srv, BlockPos::new(fence_x, 201, 9));
        assert_eq!(name_at(&srv, carpet), "minecraft:air", "carpet over air pops");
    }
}
