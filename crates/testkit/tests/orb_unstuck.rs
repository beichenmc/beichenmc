//! `ExperienceOrb(level, x, y, z, value)` (`ExperienceOrb`): when the orb's box lands inside a block, the
//! constructor unsticks it to the nearest free centre (`ExperienceOrb.unstuckIfPossible`, `ExperienceOrb`).

use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};

#[test]
fn an_orb_spawned_inside_stone_is_unstuck_above_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let stone = Block::from_name("minecraft:stone").expect("stone").default_state();
    srv.server.overworld_mut().world.set_block(BlockPos::new(0, 201, 0), stone);

    // The feet point y 201.9 puts the 0.5 box (centre 202.15) at 201.9..202.4, inside the stone cell
    // (201..202). Air starts at y 202, so the nearest free centre lifts the box to a bottom of at least 202.
    let eid = entities::spawn_experience_orb_raw(&mut srv.server, LevelId::OVERWORLD, Vec3::new(0.5, 201.9, 0.5), 5);
    let centre = srv.server.entity_of(eid).expect("orb").pos.y;
    assert!(centre - 0.25 >= 202.0 - 1e-6, "the orb box clears the stone, centre {centre}");
    // `Level.findFreePosition` returns the closest free point: the stone's inflated top face at 202.0 + 0.25 (`CollisionGetter`).
    assert!((centre - 202.25).abs() < 1e-9, "the orb moves to the exact closest free centre, got {centre}");

    // An orb in open air keeps its spawn point: no unstuck search runs.
    let open = entities::spawn_experience_orb_raw(&mut srv.server, LevelId::OVERWORLD, Vec3::new(5.5, 201.0, 0.5), 5);
    let open_centre = srv.server.entity_of(open).expect("orb").pos.y;
    assert!((open_centre - 201.25).abs() < 1e-9, "a free orb stays where it spawned, got {open_centre}");
}
