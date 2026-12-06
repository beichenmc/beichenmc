//! `MovingPistonBlock.getDrops` (`MovingPistonBlock`): breaking a moving piston
//! drops the block it carries, read through the moving-piston entity at the origin.
//!
//! Layout: the platform floor is stone at y=200 (top 201). A piston at `(8,201,8)` facing
//! up pushes the dirt at `(8,202,8)`; the push runs two ticks and the dirt's moving piston
//! sits at `(8,203,8)` while it runs.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "Piston";
const CARRIED: BlockPos = BlockPos::new(8, 203, 8);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Item names on the ground near `(8,203,8)`.
fn drops_near(srv: &TestServer) -> Vec<String> {
    let mut v: Vec<String> = srv
        .item_entities()
        .iter()
        .filter(|(_, pos)| (pos.x - 8.5).abs() < 1.5 && (pos.z - 8.5).abs() < 1.5)
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

#[test]
fn breaking_a_moving_piston_drops_the_block_it_carries() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    srv.cmd("setblock 8 202 8 minecraft:dirt");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    srv.tick_n(1);
    assert_eq!(
        srv.block_name(CARRIED),
        "minecraft:moving_piston",
        "the dirt is mid-push"
    );

    beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, CARRIED);
    assert_eq!(srv.block_name(CARRIED), "minecraft:air", "the carried dirt is not left in the world");

    let names = drops_near(&srv);
    assert!(
        names.contains(&"minecraft:dirt".to_string()),
        "the carried dirt's drop is a dirt item: {names:?}"
    );
}

/// `LevelChunk` replaces the state before calling
/// `PistonMovingBlockEntity.finalTick` (`PistonMovingBlockEntity`).
/// Its moving-piston guard is then false: only the block entity is removed.
#[test]
fn replacing_a_moving_piston_does_not_place_the_carried_block() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 8 202 8 minecraft:dirt");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    srv.tick_n(1);
    assert_eq!(
        srv.block_name(CARRIED),
        "minecraft:moving_piston",
        "the dirt is mid-push"
    );
    let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
    srv.server.set_block(
        beichen_server::level::LevelId::OVERWORLD,
        CARRIED,
        stone,
        beichen_server::world::update::flags::UPDATE_ALL,
    );
    assert_eq!(
        srv.block_name(CARRIED),
        "minecraft:stone",
        "the outer write wins; the carried block is not placed"
    );
    assert!(drops_near(&srv).is_empty(), "plain replacement does not drop the carried block");
    assert!(srv.server.overworld().world.moving_piston(CARRIED).is_none());
}

/// `Level.tickBlockEntities` only visits ticking chunks in block-ticking range
/// (`Level`); an installed-but-unpromoted chunk registers no
/// ticker. A moving piston there must not advance.
#[test]
fn a_moving_piston_in_an_unpromoted_chunk_does_not_advance() {
    let mut srv = TestServer::new().expect("boot");
    let cp = ChunkPos::new(4, 4);
    let pos = BlockPos::new(64, 201, 64);
    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    let mut chunk = mc_world::Chunk::new(cp, mc_world::chunk::HeightRange::OVERWORLD);
    chunk.set_block(pos, stone);
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cp).expect("offline chunk").status = beichen_world::state::ChunkStatus::Decorated;
    world.set_moving_piston(
        pos,
        beichen_world::piston_moving::MovingPiston::new(
            stone,
            beichen_world::blocks::dir::UP,
            true,
            false,
        ),
    );
    assert!(!world.is_ticking(cp), "the fixture is resident but unpromoted");

    {
        let mut ctx = srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD);
        beichen_world::piston_moving::tick_level(&mut ctx);
    }
    assert_eq!(
        srv.server.overworld().world.moving_piston(pos).map(|m| m.progress),
        Some(0.0),
        "an unpromoted moving piston does not advance"
    );
}
