//! An ancient city's chests: the real city templates carry
//! `minecraft:chests/ancient_city` on their chest block entities, and
//! placing one through `/place template` (the live
//! `StructureTemplate.placeInWorld` path) must keep the pending
//! `LootTable`/`LootTableSeed` pair so the chest rolls on first open.
//!
//! Vanilla anchors: `StructureTemplate.placeInWorld`'s block-entity merge
//! (`StructureTemplate` — the `RandomizableContainer` gate that
//! draws `LootTableSeed`, then `BlockEntity.loadWithComponents`),
//! `RandomizableContainer.setLootTable` (`RandomizableContainer`)
//! and `RandomizableContainer.unpackLootTable` (the first-open
//! roll).
//!
//! Regression: the live feature level used to answer `block_entity(pos)` with
//! `None` and drop `set_loot_block_entity`, so every chest a template placed
//! came out with no loot table at all (`chamber_1`'s ancient-city chest was
//! plain-empty).

use beichen_testkit::TestServer;
use beichen_world::items_nbt;
use mc_data::math::BlockPos;

const TEMPLATE: &str = "minecraft:ancient_city/structures/chamber_1";

/// The cell the template's `minecraft:chests/ancient_city` chest lands on
/// (template-local `14, 3, 11` placed at the world origin `0, 200, 0`).
const CHEST: BlockPos = BlockPos::new(14, 203, 11);

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv
}

/// The template's own NBT names `minecraft:chests/ancient_city` on that
/// chest, so placing it yields a pending table — and the chest is a real
/// `minecraft:chest` block with its BE id.
#[test]
fn a_placed_ancient_city_chest_keeps_its_loot_table() {
    let mut srv = boot();
    let out = srv.cmd(&format!("place template {TEMPLATE} 0 200 0"));
    assert!(out.contains("Loaded template"), "{out}");
    assert_eq!(srv.block_name(CHEST), "minecraft:chest", "the chest block");
    let tag = srv
        .server
        .overworld()
        .world
        .block_entity(CHEST)
        .expect("the chest has a block entity");
    assert_eq!(tag.get_str("id"), Some("minecraft:chest"));
    let (table, _seed) = items_nbt::pending_loot_table(tag).expect("a pending loot table");
    assert_eq!(table, "minecraft:chests/ancient_city", "the city chest table");
}

/// `StructureTemplate`: a template cell with NBT first places
/// a barrier with flag 820, discarding the destination chest without spilling.
#[test]
fn placing_a_template_chest_does_not_spill_the_destination_chest() {
    let mut srv = boot();
    srv.cmd("setblock 14 203 11 minecraft:chest{Items:[{Slot:0b,id:\"minecraft:apple\",count:3}]}");
    assert!(srv.server.overworld().world.block_entity(CHEST).unwrap().get_list("Items").is_some());
    let out = srv.cmd(&format!("place template {TEMPLATE} 0 200 0"));
    assert!(out.contains("Loaded template"), "{out}");
    let tag = srv.server.overworld().world.block_entity(CHEST).expect("the template chest");
    assert_eq!(tag.get_str("LootTable"), Some("minecraft:chests/ancient_city"));
    srv.tick_n(1);
    assert_eq!(srv.item_entities().len(), 0, "the destination contents do not spill");
}

/// Strict mode forwards flag 818 even at ordinary cells with no barrier
/// pass (`PlaceCommand`; `StructureTemplate`).
#[test]
fn strictly_placing_a_template_does_not_spill_chests_at_ordinary_cells() {
    let mut srv = boot();
    let plain = format!("place template {TEMPLATE} 0 200 0");
    assert!(srv.cmd(&plain).contains("Loaded template"));
    let ordinary = (0..16)
        .flat_map(|x| (0..16).map(move |z| BlockPos::new(x, 202, z)))
        .find(|&pos| {
            let state = srv.server.overworld().world.block_state(pos);
            !state.is_air() && !state.physics().has_block_entity
        })
        .expect("the city template places an ordinary block above the platform");
    let expected = srv.server.overworld().world.block_state(ordinary);
    let BlockPos { x, y, z } = ordinary;
    srv.cmd(&format!("setblock {x} {y} {z} minecraft:chest{{Items:[{{Slot:0b,id:\"minecraft:apple\",count:3}}]}}"));
    assert!(srv.server.overworld().world.block_entity(ordinary).unwrap().get_list("Items").is_some());
    let out = srv.cmd(&format!("{plain} none none 1 1 strict"));
    assert!(out.contains("Loaded template"), "{out}");
    assert_eq!(srv.server.overworld().world.block_state(ordinary).block(), expected.block());
    srv.tick_n(1);
    assert_eq!(srv.item_entities().len(), 0, "the destination contents do not spill");
}

/// `StructureTemplate.placeInWorld` draws one `random.nextLong()` per
/// `RandomizableContainer` cell (`StructureTemplate`), so the
/// seed is present and non-zero for the placement seed the command used.
#[test]
fn the_placed_city_chest_carries_a_loot_seed() {
    let mut srv = boot();
    srv.cmd(&format!("place template {TEMPLATE} 0 200 0"));
    let tag = srv.server.overworld().world.block_entity(CHEST).expect("BE");
    let seed = tag.get_long("LootTableSeed").expect("LootTableSeed written");
    // The command's template random starts from `Level.getSeed()` mixed with
    // the command position, so the draw is a real long rather than 0.
    assert_ne!(seed, 0, "a nextLong() draw, not a default 0");
}

/// The chest rolls once on first open and the pending pair clears
/// (`RandomizableContainer.unpackLootTable`): opening it through the
/// container path leaves `Items` behind and no `LootTable`.
#[test]
fn opening_the_city_chest_rolls_and_clears_the_pending_table() {
    use beichen_testkit::FakeClient;
    let mut srv = boot();
    srv.cmd(&format!("place template {TEMPLATE} 0 200 0"));
    let mut c = FakeClient::connect(&mut srv, "AcLoot");
    srv.tp("AcLoot", 14.5, 202.0, 12.5);
    c.sync(&mut srv, 4);
    c.place(&mut srv, CHEST, 0);
    c.sync(&mut srv, 6);
    assert_ne!(c.open_id, 0, "the city chest opened its menu");
    let tag = srv
        .server
        .overworld()
        .world
        .block_entity(CHEST)
        .expect("the chest block entity");
    assert!(
        items_nbt::pending_loot_table(tag).is_none(),
        "the pending table cleared on the first open"
    );
    let items = match tag.get("Items") {
        Some(mc_nbt::Tag::List(list)) => list.len(),
        _ => 0,
    };
    assert!(
        items > 0,
        "the uniform 5..10 roll of minecraft:chests/ancient_city left items in the chest"
    );
}
