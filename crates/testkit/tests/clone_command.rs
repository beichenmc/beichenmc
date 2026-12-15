//! `/clone` through the server (`CloneCommands`): the plain copy,
//! `masked`, `filtered`, `move`/`force` overlap handling, the `strict` flag,
//! block-entity payloads and the `max_block_modifications` cap.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;
use beichen_world::brewing::BrewingStand;
use beichen_world::furnace::Furnace;
use mc_protocol::item::ItemStack;
use beichen_world::state::ChunkStatus;
use mc_data::block::Block;
use mc_data::math::ChunkPos;
use mc_world::chunk::{Chunk, HeightRange, SavedTick};

fn at(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

#[test]
fn clone_copies_a_region_and_counts_the_blocks() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    // A 2x1x2 source of stone at y 200 (the platform row).
    srv.cmd("setblock 0 205 0 minecraft:stone");
    srv.cmd("setblock 1 205 0 minecraft:stone");
    srv.cmd("setblock 0 205 1 minecraft:stone");
    srv.cmd("setblock 1 205 1 minecraft:stone");

    // `CloneCommands.clone` — the success line counts the copied positions
    // (`commands.clone.success`, `CloneCommands`).
    let out = srv.cmd("clone 0 205 0 1 205 1 10 205 10");
    assert!(out.contains("Successfully cloned 4 block(s)"), "{out}");
    for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        assert_eq!(
            srv.block_name(at(10 + dx, 205, 10 + dz)),
            "minecraft:stone",
            "clone target {dx},{dz}"
        );
    }

    // The source is untouched without `move`.
    assert_eq!(srv.block_name(at(0, 205, 0)), "minecraft:stone");
}

#[test]
fn masked_skips_air_and_filtered_takes_a_predicate() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    srv.cmd("setblock 0 210 0 minecraft:stone");
    srv.cmd("setblock 1 210 0 minecraft:glass");

    // `masked` — `FILTER_AIR` (`CloneCommands`): air cells are
    // not copied, so the count drops to the two non-air blocks.
    let out = srv.cmd("clone 0 210 0 1 210 1 20 210 20 masked");
    assert!(out.contains("Successfully cloned 2 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(20, 210, 20)), "minecraft:stone");
    assert_eq!(srv.block_name(at(21, 210, 20)), "minecraft:glass");
    // The air cell of the source left its destination alone.
    assert_eq!(srv.block_name(at(20, 210, 21)), "minecraft:air");

    // `filtered minecraft:glass` — only the glass block matches
    // (`BlockPredicateArgument.BlockPredicate.test`).
    let out = srv.cmd("clone 0 210 0 1 210 0 30 210 30 filtered minecraft:glass");
    assert!(out.contains("Successfully cloned 1 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(31, 210, 30)), "minecraft:glass");
    assert_eq!(srv.block_name(at(30, 210, 30)), "minecraft:air");
}

#[test]
fn move_clears_the_source_and_normal_refuses_an_overlap() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    srv.cmd("setblock 0 212 0 minecraft:stone");
    srv.cmd("setblock 1 212 0 minecraft:stone");

    // `clone … replace move` — the mode words hang off
    // `replace|masked|filtered` (`CloneCommands`); the source
    // becomes air (`CloneCommands`).
    let out = srv.cmd("clone 0 212 0 1 212 0 8 212 8 replace move");
    assert!(out.contains("Successfully cloned 2 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(8, 212, 8)), "minecraft:stone");
    assert_eq!(srv.block_name(at(0, 212, 0)), "minecraft:air");
    assert_eq!(srv.block_name(at(1, 212, 0)), "minecraft:air");

    // NORMAL refuses a source/destination overlap
    // (`commands.clone.overlap`, `CloneCommands`).
    let out = srv.cmd("clone 4 212 4 5 212 4 5 212 4");
    assert!(out.contains("The source and destination areas cannot overlap"), "{out}");
    // `force` allows it.
    let out = srv.cmd("setblock 4 212 4 minecraft:stone");
    assert!(out.contains("Changed the block"), "{out}");
    let out = srv.cmd("clone 4 212 4 5 212 4 5 212 4 replace force");
    assert!(out.contains("Successfully cloned 2 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(5, 212, 4)), "minecraft:stone");
}

#[test]
fn block_entity_payload_travels_with_the_copy() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    // A chest with an item, cloned: the destination must carry the container
    // contents (`CloneCommands`'s block-entity pass).
    srv.cmd("setblock 0 214 0 minecraft:chest");
    let out = srv.cmd("item replace block 0 214 0 container.0 with minecraft:diamond 3");
    assert!(!out.contains("not a container") && !out.contains("Unknown"), "{out}");
    let src = srv
        .server
        .overworld()
        .world
        .block_entity(at(0, 214, 0))
        .cloned()
        .expect("source chest block entity");
    assert!(
        beichen_world::items_nbt::items_from_be(&src, 27)[0].count == 3,
        "source chest contents: {src:?}"
    );
    let out = srv.cmd("clone 0 214 0 0 214 0 6 214 6");
    assert!(out.contains("Successfully cloned 1 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(6, 214, 6)), "minecraft:chest");
    let nbt = srv
        .server
        .overworld()
        .world
        .block_entity(at(6, 214, 6))
        .cloned()
        .expect("cloned chest block entity");
    let items = beichen_world::items_nbt::items_from_be(&nbt, 27);
    assert_eq!(items[0].count, 3, "cloned chest contents: {nbt:?}");
}

#[test]
fn the_gamerule_caps_the_area() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    let out = srv.cmd("gamerule max_block_modifications 4");
    assert!(out.contains("max_block_modifications"), "{out}");
    let out = srv.cmd("clone 0 200 0 2 200 1 9 200 9");
    assert!(
        out.contains("Too many blocks in the specified area"),
        "{out}"
    );
    // At the cap the copy proceeds.
    let out = srv.cmd("clone 0 200 0 1 200 1 9 200 9");
    assert!(out.contains("Successfully cloned 4 block(s)"), "{out}");
}

/// `(item, count)` of each slot, for comparing a copy against the live container.
fn slots(stacks: &[ItemStack]) -> Vec<(String, i32)> {
    stacks.iter().map(|s| (s.item.name().to_string(), s.count)).collect()
}

#[test]
fn clone_of_a_cooking_furnace_copies_the_live_contents() {
    // One cook completes in this window (200 ticks per iron ore). The tick changes the slots without writing the stored
    // compound, so a copy taken from the stored compound would still hold the three ore. The copy must hold the live slots.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:furnace[facing=north]");
    srv.cmd("item replace block 0 201 0 container.0 with minecraft:iron_ore 3");
    srv.cmd("item replace block 0 201 0 container.1 with minecraft:coal 2");
    srv.tick_n(260);

    let live = srv.server.overworld().world.furnace(at(0, 201, 0)).expect("live furnace").items.clone();
    assert_eq!(
        slots(&live),
        vec![
            ("minecraft:iron_ore".to_string(), 2),
            ("minecraft:coal".to_string(), 1),
            ("minecraft:iron_ingot".to_string(), 1),
        ],
        "one cook completed in the live furnace"
    );

    let out = srv.cmd("clone 0 201 0 0 201 0 4 201 0");
    assert!(out.contains("Successfully cloned 1 block(s)"), "{out}");
    let world = &srv.server.overworld().world;
    let copied = Furnace::from_nbt(world.block_entity(at(4, 201, 0)).expect("copied block entity"));
    assert_eq!(slots(&copied.items), slots(&live), "the copy holds the live slots, not the stored compound");
    let copy_live = world.furnace(at(4, 201, 0)).expect("the copy is a live furnace");
    assert_eq!(slots(&copy_live.items), slots(&live), "the copy's live furnace matches its compound");
}

#[test]
fn clone_of_a_brewing_stand_copies_the_live_brew() {
    // A brew in progress: the brew time counts down every tick, and the stored compound only holds the state from the
    // start. The copy must carry the live brew time and slots.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:brewing_stand");
    // `/give potion` alone is the empty potion, which does not brew (`PotionContents.EMPTY`); a water bottle names its potion.
    for slot in 0..3 {
        srv.cmd(&format!(
            "item replace block 0 201 0 container.{slot} with minecraft:potion[potion_contents={{potion:\"minecraft:water\"}}]"
        ));
    }
    srv.cmd("item replace block 0 201 0 container.3 with minecraft:nether_wart");
    srv.cmd("item replace block 0 201 0 container.4 with minecraft:blaze_powder");
    srv.tick_n(100);

    let live = srv.server.overworld().world.brewing_stand(at(0, 201, 0)).expect("live stand").clone();
    assert!(live.brew_time > 0 && live.brew_time < live.total_brew_time, "mid-brew: {}", live.brew_time);

    let out = srv.cmd("clone 0 201 0 0 201 0 4 201 0");
    assert!(out.contains("Successfully cloned 1 block(s)"), "{out}");
    let copied = BrewingStand::from_nbt(srv.server.overworld().world.block_entity(at(4, 201, 0)).expect("copied block entity"));
    assert_eq!(slots(&copied.items), slots(&live.items), "the copy holds the live slots");
    assert_eq!(copied.brew_time, live.brew_time, "the copy holds the live brew time");
}

/// `LevelTicks.copyAreaFrom` gathers `forContainersInArea` over the source (`LevelTicks`).
/// An unpromoted source chunk's queue is still the saved half (`LevelChunkTicks.block_ticks`); `/clone`
/// must copy those ticks too, not just the live `world_ticks` containers.
#[test]
fn clone_copies_a_dormant_tick_from_an_unpromoted_source() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let source = at(64, 205, 64);
    let destination = at(0, 205, 0);
    let cp = ChunkPos::new(4, 4);
    let stone = Block::from_name("minecraft:stone").expect("stone");
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    chunk.set_block(source, stone.default_state());
    chunk.set_block(at(65, 205, 64), stone.default_state());
    chunk.block_ticks.push(SavedTick { name: stone.name().to_string(), pos: source, delay: 100, priority: 0, extra: None });
    chunk.block_ticks.push(SavedTick {
        name: stone.name().to_string(),
        pos: at(65, 205, 64),
        delay: 100,
        priority: 0,
        extra: None,
    });
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cp).expect("source chunk").status = ChunkStatus::Decorated;

    let out = srv.cmd("clone 64 205 64 65 205 64 0 205 0");
    assert!(out.contains("Successfully cloned 2 block(s)"), "{out}");
    let (blocks, _) = srv.server.overworld().world_ticks.saved_ticks_of(ChunkPos::new(0, 0));
    let copied: Vec<_> = blocks.iter().filter(|t| t.name == "minecraft:stone").collect();
    assert_eq!(copied.len(), 2, "both dormant source ticks reach the destination: {copied:?}");
    assert_eq!(copied[0].pos, destination, "the source queue order survives the copy");
    assert_eq!(copied[1].pos, at(1, 205, 0));
    assert!((98..=100).contains(&copied[0].delay), "the relative deadline is preserved: {copied:?}");
}

/// A resident halo chunk reserves its saved tick keys before promotion.
/// `/clone` must not replace a dormant deadline with a live copied tick
/// (`LevelChunkTicks`,
/// `LevelTicks`).
#[test]
fn clone_cannot_overwrite_a_halo_chunks_dormant_tick() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let source = at(0, 205, 0);
    let target = at(32, 205, 32);
    let cp = ChunkPos::new(2, 2);
    let stone = Block::from_name("minecraft:stone").expect("stone");
    srv.cmd("setblock 0 205 0 minecraft:stone");
    srv.server.overworld_mut().world_ticks.schedule_block(source, stone, 5, 0, true);

    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    chunk.block_ticks.push(SavedTick {
        name: stone.name().to_string(),
        pos: target,
        delay: 100,
        priority: 0,
        extra: None,
    });
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cp).expect("halo chunk").status = ChunkStatus::Decorated;

    let out = srv.cmd("clone 0 205 0 0 205 0 32 205 32");
    assert!(out.contains("Successfully cloned 1 block(s)"), "{out}");
    let _ = srv.server.overworld_mut().world.on_promoted(cp);
    srv.server.overworld_mut().install_chunk_ticks();

    let (blocks, _) = srv.server.overworld().world_ticks.saved_ticks_of(cp);
    let saved = blocks.iter().find(|t| t.pos == target).expect("the dormant target tick survives promotion");
    assert_eq!(saved.delay, 100, "the clone must not replace the halo's saved deadline");
}
