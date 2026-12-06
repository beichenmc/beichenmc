//! `TallFlowerBlock.performBonemeal` (`TallFlowerBlock`) → `Block.popResource` (`Block:
//! 428-433`): the flower drops as an item only while the `block_drops` game rule is on, and a
//! bone-meal use that fails the rule still counts as a successful use (the target stays a flower).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::bonemeal;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn sunflowers_dropped(srv: &TestServer) -> usize {
    srv.item_entities()
        .iter()
        .filter(|(eid, _)| srv.item_entity_name(*eid).as_deref() == Some("minecraft:sunflower"))
        .count()
}

fn place_sunflower(srv: &mut TestServer, x: i32, z: i32) -> BlockPos {
    // `DoublePlantBlock.canSurvive` needs `supports_vegetation` below (`VegetationBlock`); the platform
    // floor is stone, so the soil is grass.
    srv.cmd(&format!("setblock {x} 200 {z} minecraft:grass_block"));
    srv.cmd(&format!("setblock {x} 201 {z} minecraft:sunflower[half=lower]"));
    srv.cmd(&format!("setblock {x} 202 {z} minecraft:sunflower[half=upper]"));
    BlockPos::new(x, 201, z)
}

#[test]
fn bonemeal_on_a_tall_flower_drops_it_while_block_drops_is_on() {
    let mut srv = boot();
    let pos = place_sunflower(&mut srv, 2, 2);
    srv.tick_n(2);
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, pos), "a sunflower is a bone-meal target");
    srv.tick_n(2);
    assert_eq!(sunflowers_dropped(&srv), 1, "popResource drops the flower under block_drops true");
}

#[test]
fn bonemeal_on_a_tall_flower_drops_nothing_when_block_drops_is_off() {
    let mut srv = boot();
    srv.cmd("gamerule block_drops false");
    let pos = place_sunflower(&mut srv, 5, 5);
    srv.tick_n(2);
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, pos));
    srv.tick_n(2);
    assert_eq!(sunflowers_dropped(&srv), 0, "Block.popResource is gated by the block_drops rule (Block)");
}

/// `Block.popResource` (`Block`): the dropped flower is scattered `±0.25` around the block centre,
/// not left on the centre.
#[test]
fn the_dropped_flower_is_scattered_around_the_block_centre() {
    let mut srv = boot();
    let pos = place_sunflower(&mut srv, 3, 3);
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, pos));
    let flower = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:sunflower"))
        .expect("a sunflower dropped");
    let (dx, dz) = (flower.pos.x - (pos.x as f64 + 0.5), flower.pos.z - (pos.z as f64 + 0.5));
    assert!(dx.abs() <= 0.25 + 1e-9 && dz.abs() <= 0.25 + 1e-9, "scatter is within 0.25 of the centre (got {dx}, {dz})");
    assert!(dx != 0.0 || dz != 0.0, "the drop is not left exactly on the centre");
}
