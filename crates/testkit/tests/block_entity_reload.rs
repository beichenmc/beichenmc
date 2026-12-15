//! Furnace, campfire and shulker live projections are restored when a chunk starts ticking.
//!
//! Vanilla loads every saved block entity before `ChunkStatusTasks.full` calls
//! `LevelChunk.registerAllBlockEntitiesAfterLevelLoad` and installs its ticker
//! (`SerializableChunkData`, `ChunkStatusTasks`,
//! `LevelChunk`). The port's equivalent is `World::promote_subject`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TempWorld, TestServer};
use beichen_world::items_nbt::{items_from_be, items_to_be};
use beichen_world::state::ChunkStatus;
use mc_nbt::{Compound, Tag};
use mc_world::chunk::{Chunk, HeightRange};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::ItemStack;

const FURNACE: BlockPos = BlockPos::new(64, 201, 64);
const HOPPER: BlockPos = BlockPos::new(64, 202, 64);
const CHEST: BlockPos = BlockPos::new(64, 203, 64);
const CAMPFIRE: BlockPos = BlockPos::new(64, 201, 64);
const BOX: BlockPos = BlockPos::new(64, 201, 64);
const BOX_HOPPER: BlockPos = BlockPos::new(64, 200, 64);
const NAME: &str = "ReloadBot";

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).expect(name),
        count,
        patch: Default::default(),
    }
}

fn at(pos: BlockPos) -> String {
    format!("{} {} {}", pos.x, pos.y, pos.z)
}

fn chunk(pos: BlockPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 4, pos.z >> 4)
}

/// Keep spawn chunks forced so the level stays active while the remote test chunk unloads.
fn boot_remote() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(FURNACE, 1);
    srv.cmd("fill 60 199 60 68 199 68 minecraft:stone");
    srv.cmd("fill 60 200 60 68 203 68 minecraft:air");
    srv
}

fn reboot_remote(world: &TempWorld) -> TestServer {
    let mut srv = TestServer::over_world(world.path()).expect("reboot");
    // The first session's `/forceload` normally restores this ticket; keep the
    // activity gate independent of that file so the test measures BE reload only.
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(ChunkPos::new(0, 0));
    srv.ensure_chunks(FURNACE, 0);
    // The post-reload cook must run under a simulation ticket now that the
    // tickers correctly ignore loaded chunks outside block-ticking range.
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(chunk(FURNACE));
    srv
}

/// Age the remote chunk past the unload grace and tick until the housekeeping sweep evicts it.
///
/// The sweep (`World::tick_with_unload_budget`) evicts an unpinned chunk once
/// `unviewed_ticks > 200`, but the production `wants_housekeeping` gate is O(1):
/// it runs the full sweep only when the maintained `max_unviewed_ticks` upper
/// bound (plus the fast-tick age accumulator) reaches the grace, and only the
/// `cfg(test)` unit-test build still scans chunk ages directly. Poking the
/// counter ages the chunk without publishing that bound (it is private;
/// `tick_fast` republishes real ages every 20 ticks), so the ticks right after
/// the poke may take the countdown-only fast path. The chunk is unpinned and
/// outside every ticket, so one flush cycle publishes its age and the next
/// sweep evicts it — tick until that happens instead of assuming one tick.
/// The 60-tick bound covers the 20-tick flush cycle, the sweep tick itself,
/// and margin for a save queued before the sweep (which defers eviction until
/// its `Saved` answer lands).
fn force_unload(srv: &mut TestServer, pos: BlockPos) {
    let cp = chunk(pos);
    srv.server
        .overworld_mut()
        .world
        .chunks
        .get_mut(&cp)
        .expect("remote chunk resident")
        .unviewed_ticks = 200;
    srv.tick_until("the remote chunk unloads", 60, |s| {
        !s.overworld().world.chunks.contains_key(&cp)
    });
    // The unload queued its region write; do not let the following load race it.
    srv.cmd("save-all flush");
}

fn ground_count(srv: &TestServer, names: &[&str]) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if names.contains(&stack.item.name()) => Some(stack.count),
            _ => None,
        })
        .sum()
}

fn nbt_items(srv: &TestServer, pos: BlockPos, size: usize) -> Vec<ItemStack> {
    srv.server
        .overworld()
        .world
        .block_entity(pos)
        .map(|be| items_from_be(be, size))
        .unwrap_or_else(|| vec![beichen_world::items_nbt::empty_stack(); size])
}

fn furnace_items(srv: &TestServer) -> Vec<ItemStack> {
    let world = &srv.server.overworld().world;
    world
        .furnace(FURNACE)
        .map(|f| f.items.to_vec())
        .unwrap_or_else(|| nbt_items(srv, FURNACE, 3))
}

fn prime_furnace(srv: &mut TestServer) {
    srv.cmd(&format!(
        "setblock {} minecraft:furnace[facing=north,lit=false]",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "item replace block {} container.0 with minecraft:raw_iron 1",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "item replace block {} container.1 with minecraft:coal 1",
        at(FURNACE)
    ));
    // Prime the cook under a real simulation ticket, then release it so the
    // same chunk can exercise the unload path below.
    let cp = chunk(FURNACE);
    srv.server.overworld_mut().world.force_loaded.insert(cp);
    srv.tick_n(40);
    srv.server.overworld_mut().world.force_loaded.remove(&cp);
    let f = srv
        .server
        .overworld()
        .world
        .furnace(FURNACE)
        .expect("live furnace before unload");
    assert!(
        f.cooking_timer > 0 && f.cooking_timer < f.cooking_total_time,
        "mid-cook before unload"
    );
    assert!(f.lit_time_remaining > 0, "fuel still burning before unload");
}

fn finish_furnace_without_interaction(srv: &mut TestServer) {
    let saved = srv
        .server
        .overworld()
        .world
        .block_entity(FURNACE)
        .and_then(|be| be.get_int("cooking_time_spent"))
        .expect("saved furnace timer");
    let f = srv
        .server
        .overworld()
        .world
        .furnace(FURNACE)
        .expect("chunk promotion re-registers the furnace");
    assert!(
        f.cooking_timer >= saved,
        "the live timer resumes from saved progress ({saved}), got {}",
        f.cooking_timer
    );
    let budget = (200 - saved + 2).max(1) as u32;
    for _ in 0..budget {
        srv.tick();
        if !srv
            .server
            .overworld()
            .world
            .furnace(FURNACE)
            .expect("live furnace")
            .items[2]
            .is_empty()
        {
            return;
        }
    }
    panic!("the furnace did not finish its saved cook within {budget} ticks");
}

fn prime_campfire(srv: &mut TestServer) {
    let state = Block::from_name("minecraft:campfire")
        .expect("campfire")
        .default_state()
        .with_property("lit", "true")
        .expect("lit campfire")
        .with_property("facing", "north")
        .expect("north campfire");
    srv.server.overworld_mut().world.set_block(CAMPFIRE, state);
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_campfire(CAMPFIRE);
    let c = world.campfire_mut(CAMPFIRE).expect("live campfire");
    c.items[0] = stack("minecraft:beef", 1);
    c.cooking_progress[0] = 40;
    c.cooking_time[0] = 100;
    let c = world.campfire(CAMPFIRE).expect("campfire").clone();
    beichen_world::campfire::persist(world, CAMPFIRE, &c);
}

fn finish_campfire_without_interaction(srv: &mut TestServer) {
    let saved = srv
        .server
        .overworld()
        .world
        .block_entity(CAMPFIRE)
        .and_then(|be| be.get_int_array("CookingTimes"))
        .and_then(|v| v.first().copied())
        .expect("saved campfire progress");
    let c = srv
        .server
        .overworld()
        .world
        .campfire(CAMPFIRE)
        .expect("chunk promotion re-registers the campfire");
    assert!(
        c.cooking_progress[0] >= saved,
        "the live cook resumes from saved progress ({saved}), got {}",
        c.cooking_progress[0]
    );
    let budget = (100 - saved + 2).max(1) as u32;
    for _ in 0..budget {
        srv.tick();
        if srv
            .server
            .overworld()
            .world
            .campfire(CAMPFIRE)
            .expect("live campfire")
            .items[0]
            .is_empty()
            && ground_count(srv, &["minecraft:cooked_beef"]) == 1
        {
            return;
        }
    }
    panic!("the campfire did not finish its saved cook within {budget} ticks");
}

#[test]
fn furnace_resumes_smelting_after_a_forced_chunk_reload() {
    let mut srv = boot_remote();
    prime_furnace(&mut srv);
    force_unload(&mut srv, FURNACE);
    srv.ensure_chunks(FURNACE, 0);
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(chunk(FURNACE));
    finish_furnace_without_interaction(&mut srv);
}

#[test]
fn furnace_resumes_smelting_after_a_full_restart() {
    let world = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(world.path()).expect("boot restart world");
        srv.setup_platform();
        srv.ensure_chunks(FURNACE, 1);
        srv.cmd("fill 60 199 60 68 199 68 minecraft:stone");
        srv.cmd("fill 60 200 60 68 203 68 minecraft:air");
        prime_furnace(&mut srv);
        srv.server.save_all();
    }
    let mut srv = reboot_remote(&world);
    finish_furnace_without_interaction(&mut srv);
}

#[test]
fn campfire_finishes_cooking_after_a_forced_chunk_reload() {
    let mut srv = boot_remote();
    prime_campfire(&mut srv);
    force_unload(&mut srv, CAMPFIRE);
    srv.ensure_chunks(CAMPFIRE, 0);
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(chunk(CAMPFIRE));
    finish_campfire_without_interaction(&mut srv);
}

#[test]
fn campfire_finishes_cooking_after_a_full_restart() {
    let world = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(world.path()).expect("boot restart world");
        srv.setup_platform();
        srv.ensure_chunks(CAMPFIRE, 1);
        srv.cmd("fill 60 199 60 68 199 68 minecraft:stone");
        srv.cmd("fill 60 200 60 68 203 68 minecraft:air");
        prime_campfire(&mut srv);
        srv.server.save_all();
    }
    let mut srv = reboot_remote(&world);
    finish_campfire_without_interaction(&mut srv);
}

#[test]
fn hopper_feeding_a_reloaded_furnace_loses_and_duplicates_nothing() {
    let mut srv = boot_remote();
    srv.cmd(&format!(
        "setblock {} minecraft:furnace[facing=north,lit=false]",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "setblock {} minecraft:hopper[facing=down,enabled=true]",
        at(HOPPER)
    ));
    srv.cmd(&format!(
        "setblock {} minecraft:chest[facing=north,type=single,waterlogged=false]",
        at(CHEST)
    ));
    srv.cmd(&format!(
        "item replace block {} container.1 with minecraft:coal 2",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "data merge block {} {{Items:[{{id:\"minecraft:raw_iron\",count:3,Slot:0b}}]}}",
        at(CHEST)
    ));
    srv.tick_n(30);
    force_unload(&mut srv, FURNACE);
    srv.ensure_chunks(FURNACE, 0);
    // The conservation window is longer than the unload grace; pin only after
    // the measured unload/reload so the furnace cannot evict a second time.
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(chunk(FURNACE));
    srv.tick_n(800);

    let furnace = furnace_items(&srv);
    let hopper = nbt_items(&srv, HOPPER, 5);
    let chest = nbt_items(&srv, CHEST, 27);
    let smelted = [furnace, hopper, chest]
        .iter()
        .flatten()
        .filter(|s| {
            s.item.name() == "minecraft:raw_iron" || s.item.name() == "minecraft:iron_ingot"
        })
        .map(|s| s.count)
        .sum::<i32>()
        + ground_count(&srv, &["minecraft:raw_iron", "minecraft:iron_ingot"]);
    assert_eq!(
        smelted, 3,
        "all three raw iron remain accounted for as raw iron or ingots"
    );
    assert_eq!(
        furnace_items(&srv)[2].count,
        3,
        "all three ingots reach the furnace output"
    );
}

#[test]
fn reloaded_shulker_menu_and_hopper_read_the_same_items() {
    let mut srv = boot_remote();
    let box_state = Block::from_name("minecraft:shulker_box")
        .expect("shulker")
        .default_state()
        .with_property("facing", "up")
        .expect("up shulker");
    srv.server.overworld_mut().world.set_block(BOX, box_state);
    let hopper_state = Block::from_name("minecraft:hopper")
        .expect("hopper")
        .default_state()
        .with_property("facing", "down")
        .expect("down hopper")
        .with_property("enabled", "false")
        .expect("disabled hopper");
    srv.server
        .overworld_mut()
        .world
        .set_block(BOX_HOPPER, hopper_state);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.ensure_shulker_box(BOX);
        world.shulker_box_mut(BOX).expect("live shulker").items[0] = stack("minecraft:diamond", 3);
        let s = world.shulker_box(BOX).expect("shulker").clone();
        beichen_world::shulker::persist(world, BOX, &s);
    }

    force_unload(&mut srv, BOX);
    srv.ensure_chunks(BOX, 0);
    // Client setup can exceed the unload grace on a loaded host; the measured
    // unload/reload already happened, so keep this chunk resident for the menu check.
    srv.server
        .overworld_mut()
        .world
        .force_loaded
        .insert(chunk(BOX));
    assert_eq!(
        srv.server
            .overworld()
            .world
            .shulker_box(BOX)
            .expect("chunk promotion re-registers the shulker")
            .items[0]
            .count,
        3,
        "the restored live box starts with the saved contents"
    );

    let enabled = srv
        .server
        .overworld()
        .world
        .block_state(BOX_HOPPER)
        .with_property("enabled", "true")
        .expect("enabled hopper");
    srv.server
        .overworld_mut()
        .world
        .set_block(BOX_HOPPER, enabled);
    srv.tick_until(
        "the hopper pulls one diamond from the reloaded box",
        40,
        |s| {
            beichen_world::items_nbt::items_from_be(
                s.overworld()
                    .world
                    .block_entity(BOX_HOPPER)
                    .expect("hopper BE"),
                5,
            )
            .iter()
            .any(|s| s.item.name() == "minecraft:diamond")
        },
    );
    let disabled = srv
        .server
        .overworld()
        .world
        .block_state(BOX_HOPPER)
        .with_property("enabled", "false")
        .expect("disabled hopper");
    srv.server
        .overworld_mut()
        .world
        .set_block(BOX_HOPPER, disabled);

    assert_eq!(
        nbt_items(&srv, BOX, 27)[0].count,
        2,
        "the hopper write updates the saved box"
    );
    assert_eq!(
        srv.server
            .overworld()
            .world
            .shulker_box(BOX)
            .expect("live shulker")
            .items[0]
            .count,
        2,
        "the hopper write reloads the live box too"
    );

    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.wait_client_loaded(NAME);
    srv.tp(NAME, 64.5, 201.0, 65.5);
    c.sync(&mut srv, 8);
    let eid = srv.server.find_player(NAME).expect("player");
    assert!(
        beichen_server::gameplay::containers::open_shulker_menu(&mut srv.server, eid, BOX),
        "the restored shulker opens"
    );
    let menu_count = srv
        .player(NAME)
        .open_menu
        .as_ref()
        .and_then(|menu| menu.locals[0].0.as_ref())
        .map(|s| s.count);
    assert_eq!(
        menu_count,
        Some(2),
        "the server menu sees the post-hopper contents"
    );
    c.sync(&mut srv, 4);
    assert_ne!(
        c.open_id, 0,
        "the client receives the restored shulker menu"
    );
    assert_eq!(
        c.open_items[0].0.as_ref().map(|s| s.count),
        Some(2),
        "the client menu sees the post-hopper contents"
    );
    c.close_menu(&mut srv);
}

/// `Level.tickBlockEntities` visits registered tickers only, and each ticker must still pass
/// `shouldTickBlocksAt` (`Level`). A resident `Decorated` chunk registers no typed
/// furnace projection. Reading its NBT as a fallback and writing only the hopper compound
/// duplicates pulls and deletes pushes.
#[test]
fn hoppers_do_not_transfer_through_an_unpromoted_furnace() {
    let mut srv = boot_remote();
    let cp = ChunkPos::new(4, 4);
    let pull_hopper = BlockPos::new(64, 201, 64);
    let pull_furnace = BlockPos::new(64, 202, 64);
    let push_hopper = BlockPos::new(66, 202, 64);
    let push_furnace = BlockPos::new(66, 201, 64);
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    for (pos, name) in [
        (pull_hopper, "minecraft:hopper"),
        (pull_furnace, "minecraft:furnace"),
        (push_hopper, "minecraft:hopper"),
        (push_furnace, "minecraft:furnace"),
    ] {
        let state = Block::from_name(name).expect(name).default_state();
        chunk.set_block(pos, state);
        chunk.ensure_block_entity(pos, state);
    }
    let mut furnace = beichen_world::furnace::Furnace::empty();
    furnace.items[0] = stack("minecraft:raw_iron", 3);
    let source = beichen_world::furnace::saved_compound(None, pull_furnace, &furnace, "minecraft:furnace");
    chunk.set_block_entity(pull_furnace, source);
    let target = beichen_world::furnace::saved_compound(
        None, push_furnace, &beichen_world::furnace::Furnace::empty(), "minecraft:furnace",
    );
    chunk.set_block_entity(push_furnace, target);

    let mut pulling = Compound::new();
    pulling.insert("Items", Tag::List(items_to_be(&vec![beichen_world::items_nbt::empty_stack(); 5])));
    chunk.set_block_entity(pull_hopper, pulling);
    let mut pushing = Compound::new();
    pushing.insert("Items", Tag::List(items_to_be(&[stack("minecraft:stone", 3)])));
    chunk.set_block_entity(push_hopper, pushing);

    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cp).expect("offline chunk").status = ChunkStatus::Decorated;
    assert!(!world.is_ticking(cp), "the fixture is resident but unpromoted");
    assert!(
        world.furnace(pull_furnace).is_none() && world.furnace(push_furnace).is_none(),
        "no typed ticker is registered before promotion"
    );

    for _ in 0..30 {
        beichen_server::gameplay::hopper::tick(&mut srv.server);
    }

    assert_eq!(nbt_items(&srv, pull_hopper, 5).iter().map(|s| s.count).sum::<i32>(), 0, "an unpromoted source is not pulled from");
    assert_eq!(nbt_items(&srv, pull_furnace, 3)[0].count, 3, "the dormant furnace keeps every input");
    assert_eq!(nbt_items(&srv, push_hopper, 5).iter().map(|s| s.count).sum::<i32>(), 3, "an unpromoted target does not consume the hopper");
    assert_eq!(nbt_items(&srv, push_furnace, 3).iter().map(|s| s.count).sum::<i32>(), 0, "the dormant furnace receives nothing");
}

/// A generation-FULL furnace whose typed projection has not been registered is still a real BE to
/// `HopperBlockEntity.getBlockContainer` (`HopperBlockEntity`). The hopper must hydrate it,
/// pull through the same object and persist the decrement instead of reading NBT and losing the write.
#[test]
fn a_hopper_pulls_from_a_furnace_without_a_registered_typed_projection() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let furnace_pos = BlockPos::new(4, 203, 5);
    let hopper_pos = BlockPos::new(4, 202, 5);
    srv.cmd("setblock 4 203 5 minecraft:furnace[facing=north,lit=false]");
    srv.cmd("item replace block 4 203 5 container.1 with minecraft:bucket 3");
    srv.server.overworld_mut().world.remove_furnace(furnace_pos);
    assert!(srv.server.overworld().world.furnace(furnace_pos).is_none());
    assert_eq!(nbt_items(&srv, furnace_pos, 3)[1].count, 3);

    let simulation_distance = srv.server.core.config.simulation_distance;
    let world = &mut srv.server.overworld_mut().world;
    world.force_loaded.insert(ChunkPos::new(0, 0));
    world.chunk_mut(ChunkPos::new(0, 0)).expect("active chunk").status = ChunkStatus::Full;
    world.refresh_tickets(std::iter::empty(), simulation_distance);
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_until("the hopper hydrates and pulls from the furnace", 40, |s| {
        s.overworld().world.block_entity(hopper_pos)
            .map(|be| beichen_world::items_nbt::items_from_be(be, 5)[0].item.name() == "minecraft:bucket")
            .unwrap_or(false)
    });
    assert_eq!(nbt_items(&srv, furnace_pos, 3)[1].count, 2, "the furnace decrement is persisted");
    assert_eq!(nbt_items(&srv, hopper_pos, 5)[0].count, 1, "the hopper receives exactly one");
}

/// `HopperBlockEntity.getBlockContainer` calls `Level.getBlockEntity` for a generation-FULL chunk even when
/// its ticker is dormant (`HopperBlockEntity`, `Level`). A cold typed furnace must
/// still accept a transfer across the boundary, and the saved/live views must agree after promotion.
#[test]
fn a_hopper_transfers_through_a_cold_furnace_across_a_chunk_boundary() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let cold = ChunkPos::new(1, 0);
    let furnace_pos = BlockPos::new(16, 202, 0);
    let mut chunk = Chunk::new(cold, HeightRange::OVERWORLD);
    let furnace_state = Block::from_name("minecraft:furnace").expect("furnace").default_state();
    chunk.set_block(furnace_pos, furnace_state);
    chunk.ensure_block_entity(furnace_pos, furnace_state);
    chunk.set_block_entity(
        furnace_pos,
        beichen_world::furnace::saved_compound(
            None,
            furnace_pos,
            &beichen_world::furnace::Furnace::empty(),
            "minecraft:furnace",
        ),
    );
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Decorated;
    assert!(!world.is_ticking(cold) && world.furnace(furnace_pos).is_none());

    srv.cmd("setblock 15 202 0 minecraft:hopper[facing=east,enabled=true]");
    srv.cmd("item replace block 15 202 0 container.0 with minecraft:bucket 1");
    let simulation_distance = srv.server.core.config.simulation_distance;
    let world = &mut srv.server.overworld_mut().world;
    world.force_loaded.insert(ChunkPos::new(0, 0));
    world.chunk_mut(ChunkPos::new(0, 0)).expect("active chunk").status = ChunkStatus::Full;
    world.refresh_tickets(std::iter::empty(), simulation_distance);
    assert!(world.should_tick_block_entity_at(BlockPos::new(15, 202, 0)), "the source hopper is eligible");
    srv.tick_until("the active hopper pushes into the cold furnace", 40, |s| {
        s.overworld().world.block_entity(furnace_pos)
            .map(|be| beichen_world::items_nbt::items_from_be(be, 3)[1].count == 1)
            .unwrap_or(false)
    });
    assert_eq!(nbt_items(&srv, BlockPos::new(15, 202, 0), 5).iter().map(|s| s.count).sum::<i32>(), 0, "the hopper gave its bucket");
    assert_eq!(nbt_items(&srv, furnace_pos, 3)[1].count, 1, "the cold furnace stored the bucket in its fuel slot");

    srv.server.overworld_mut().world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Full;
    let _ = srv.server.overworld_mut().world.on_promoted(cold);
    assert_eq!(
        srv.server.overworld().world.furnace(furnace_pos).expect("promoted furnace").items[1].count,
        1,
        "promotion loads the transferred items"
    );

    srv.server.overworld_mut().world.force_loaded.insert(cold);
    srv.cmd("setblock 16 201 0 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_n(2);
    srv.tick_until("the hopper below pulls one item back", 40, |s| {
        s.overworld().world.block_entity(BlockPos::new(16, 201, 0))
            .map(|be| beichen_world::items_nbt::items_from_be(be, 5)[0].count == 1)
            .unwrap_or(false)
    });
    assert_eq!(nbt_items(&srv, furnace_pos, 3)[1].count, 0, "the pull removes exactly one bucket from the furnace");
    assert_eq!(nbt_items(&srv, BlockPos::new(16, 201, 0), 5)[0].count, 1, "the hopper receives exactly one");
}

#[test]
fn furnace_loaded_beyond_simulation_distance_waits_until_in_range() {
    let mut srv = boot_remote();
    srv.server.core.config.simulation_distance = 2;
    srv.server.core.config.view_distance = 5;
    srv.cmd(&format!(
        "setblock {} minecraft:furnace[facing=north,lit=false]",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "item replace block {} container.0 with minecraft:raw_iron 1",
        at(FURNACE)
    ));
    srv.cmd(&format!(
        "item replace block {} container.1 with minecraft:coal 1",
        at(FURNACE)
    ));
    let cp = chunk(FURNACE);
    assert!(
        srv.server.overworld().world.is_ticking(cp),
        "the remote chunk is Full and not halo"
    );
    assert!(
        !srv.server.overworld().world.should_tick_blocks_at(cp),
        "the loaded remote chunk starts outside the simulation range"
    );

    srv.tick_n(20);
    let f = srv
        .server
        .overworld()
        .world
        .furnace(FURNACE)
        .expect("live furnace");
    assert_eq!(
        f.cooking_timer, 0,
        "a loaded furnace outside block-ticking range does not cook"
    );
    assert_eq!(
        f.lit_time_remaining, 0,
        "it does not ignite fuel outside block-ticking range"
    );

    let _client = FakeClient::connect(&mut srv, NAME);
    srv.wait_client_loaded(NAME);
    srv.tp(NAME, 64.5, 201.0, 65.5);
    srv.tick_n(2);
    assert!(
        srv.server.overworld().world.should_tick_blocks_at(cp),
        "the player brings the chunk into range"
    );
    srv.tick_n(5);
    assert!(
        srv.server
            .overworld()
            .world
            .furnace(FURNACE)
            .expect("live furnace")
            .cooking_timer
            > 0,
        "the same loaded furnace resumes when block ticking returns"
    );
}

#[test]
fn campfire_loaded_beyond_simulation_distance_waits_until_in_range() {
    let mut srv = boot_remote();
    srv.server.core.config.simulation_distance = 2;
    srv.server.core.config.view_distance = 5;
    let state = Block::from_name("minecraft:campfire")
        .expect("campfire")
        .default_state()
        .with_property("lit", "true")
        .expect("lit campfire")
        .with_property("facing", "north")
        .expect("north campfire");
    srv.server.overworld_mut().world.set_block(CAMPFIRE, state);
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_campfire(CAMPFIRE);
    let c = world.campfire_mut(CAMPFIRE).expect("live campfire");
    c.items[0] = stack("minecraft:beef", 1);
    c.cooking_progress[0] = 0;
    c.cooking_time[0] = 100;
    let c = world.campfire(CAMPFIRE).expect("campfire").clone();
    beichen_world::campfire::persist(world, CAMPFIRE, &c);
    let cp = chunk(CAMPFIRE);
    assert!(
        srv.server.overworld().world.is_ticking(cp),
        "the remote chunk is Full and not halo"
    );
    assert!(
        !srv.server.overworld().world.should_tick_blocks_at(cp),
        "the loaded remote chunk starts outside the simulation range"
    );

    srv.tick_n(20);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .campfire(CAMPFIRE)
            .expect("live campfire")
            .cooking_progress[0],
        0,
        "a loaded campfire outside block-ticking range does not cook"
    );

    let _client = FakeClient::connect(&mut srv, NAME);
    srv.wait_client_loaded(NAME);
    srv.tp(NAME, 64.5, 201.0, 65.5);
    srv.tick_n(2);
    assert!(
        srv.server.overworld().world.should_tick_blocks_at(cp),
        "the player brings the chunk into range"
    );
    srv.tick_n(5);
    assert!(
        srv.server
            .overworld()
            .world
            .campfire(CAMPFIRE)
            .expect("live campfire")
            .cooking_progress[0]
            > 0,
        "the same loaded campfire resumes when block ticking returns"
    );
}
