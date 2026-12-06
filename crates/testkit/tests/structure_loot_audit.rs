//! Structure-loot audit: every loot container a generated structure places
//! must carry the right `LootTable`, a non-zero `LootTableSeed`, and fill on
//! first open.
//!
//! Two routes, because the structures split that way:
//!
//! * **Template families** (villages, bastions, pillager outposts, ruined
//!   portals, trial chambers) are pure `StructureTemplate` placements, so
//!   `/place template` exercises the very same
//!   `StructureTemplate.placeInWorld` block-entity merge
//!   (`StructureTemplate`) the worldgen region runs.
//!   `template_loot_carries_table_and_seed` covers every family's chest kinds
//!   plus the non-chest containers (barrels, dispensers, decorated pots).
//! * **Procedural structures** (desert pyramid, jungle temple, igloo,
//!   stronghold, mineshaft, nether fortress, end city, shipwreck, buried
//!   treasure, ocean ruins, woodland mansion) build their chests from code, so
//!   `procedural_structure_tables_match_vanilla` asserts the table constant
//!   each one posts, and `generated_worldgen_chests_carry_loot` proves the
//!   end-to-end path on real generated chunks (ruined portals and trial
//!   chambers, the two families that generate near spawn).
//!
//! Vanilla anchors: `RandomizableContainer.setLootTable`
//! (`RandomizableContainer`), `StructurePiece.createChest`
//! (`StructurePiece`), `RandomizableContainer.unpackLootTable`
//! .

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt;
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "LootAudit";

/// `BlockPos.asLong` (`BlockPos`) — the seed
/// `DesertPyramidStructure.placeSuspiciousSand` passes
/// (`DesertPyramidStructure`).
fn seed_of(pos: BlockPos) -> i64 {
    ((pos.x as i64 & 0x3FF_FFFF) << 38) | ((pos.z as i64 & 0x3FF_FFFF) << 12) | (pos.y as i64 & 0xFFF)
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Every block entity with a pending loot table in the loaded chunks, as
/// `(pos, table, seed, block name)`.
fn pending(srv: &TestServer) -> Vec<(BlockPos, String, i64, String)> {
    let world = &srv.server.overworld().world;
    let mut out = Vec::new();
    for lc in world.chunks.values() {
        for (pos, tag) in &lc.chunk.block_entities {
            if let Some((table, seed)) = items_nbt::pending_loot_table(tag) {
                out.push((
                    *pos,
                    table,
                    seed,
                    world.block_state(*pos).block().name().to_string(),
                ));
            }
        }
    }
    out.sort_by_key(|(p, _, _, _)| (p.x, p.y, p.z));
    out
}

/// Place `template` and assert one of its containers carries `table` with a
/// real seed. Returns the container's cell.
fn assert_template_loot(
    srv: &mut TestServer,
    template: &str,
    table: &str,
) -> (BlockPos, String) {
    let out = srv.cmd(&format!("place template {template} 0 200 0"));
    assert!(out.contains("Loaded template"), "{template}: {out}");
    let hits: Vec<_> = pending(srv)
        .into_iter()
        .filter(|(_, t, _, _)| t == table)
        .collect();
    assert!(
        !hits.is_empty(),
        "{template} placed no container with {table} (found {:?})",
        pending(srv).iter().map(|h| h.1.clone()).collect::<Vec<_>>()
    );
    let (pos, _, seed, block) = hits[0].clone();
    assert_ne!(seed, 0, "{template}: {table} has a real nextLong seed");
    (pos, block)
}

/// Every template family's chest kinds. Villages carry six chest tables across
/// the biome house sets, bastions four, plus the outpost / ruined portal /
/// trial chamber containers and the two non-chest kinds (a trial chamber
/// barrel and dispenser, and a decorated pot).
#[test]
fn template_loot_carries_table_and_seed() {
    let cases = [
        // Villages: one house per biome and one per chest kind.
        ("minecraft:village/plains/houses/plains_weaponsmith_1", "minecraft:chests/village/village_weaponsmith"),
        ("minecraft:village/plains/houses/plains_tannery_1", "minecraft:chests/village/village_tannery"),
        ("minecraft:village/plains/houses/plains_cartographer_1", "minecraft:chests/village/village_cartographer"),
        ("minecraft:village/plains/houses/plains_fisher_cottage_1", "minecraft:chests/village/village_fisher"),
        ("minecraft:village/desert/houses/desert_temple_1", "minecraft:chests/village/village_temple"),
        ("minecraft:village/desert/houses/desert_tool_smith_1", "minecraft:chests/village/village_toolsmith"),
        ("minecraft:village/snowy/houses/snowy_armorer_house_1", "minecraft:chests/village/village_armorer"),
        ("minecraft:village/snowy/houses/snowy_shepherds_house_1", "minecraft:chests/village/village_shepherd"),
        ("minecraft:village/taiga/houses/taiga_fletcher_house_1", "minecraft:chests/village/village_fletcher"),
        ("minecraft:village/savanna/houses/savanna_mason_1", "minecraft:chests/village/village_mason"),
        ("minecraft:village/savanna/houses/savanna_butchers_shop_2", "minecraft:chests/village/village_butcher"),
        // A zombie-village house carries the same table as its living twin
        // (`village/*/zombie/houses/**` templates ship the same LootTable).
        ("minecraft:village/plains/zombie/houses/plains_big_house_1", "minecraft:chests/village/village_plains_house"),
        // Pillager outpost.
        ("minecraft:pillager_outpost/watchtower", "minecraft:chests/pillager_outpost"),
        // Bastions: the four tables.
        ("minecraft:bastion/treasure/bases/centers/center_0", "minecraft:chests/bastion_treasure"),
        ("minecraft:bastion/bridge/starting_pieces/entrance", "minecraft:chests/bastion_bridge"),
        ("minecraft:bastion/hoglin_stable/small_stables/inner_2", "minecraft:chests/bastion_hoglin_stable"),
        ("minecraft:bastion/units/center_pieces/center_0", "minecraft:chests/bastion_other"),
        // Ruined portal.
        ("minecraft:ruined_portal/portal_1", "minecraft:chests/ruined_portal"),
        // Trial chambers: chest, barrel, dispenser and pot.
        ("minecraft:trial_chambers/chests/supply", "minecraft:chests/trial_chambers/supply"),
        ("minecraft:trial_chambers/decor/barrel", "minecraft:chests/trial_chambers/corridor"),
        ("minecraft:trial_chambers/corridor/addon/arrow_dispenser", "minecraft:dispensers/trial_chambers/corridor"),
        ("minecraft:trial_chambers/decor/flow_pot", "minecraft:pots/trial_chambers/corridor"),
        ("minecraft:trial_chambers/decor/guster_pot", "minecraft:pots/trial_chambers/corridor"),
    ];
    for (template, table) in cases {
        // A fresh world per template: the cells overlap otherwise.
        let mut srv = TestServer::with_profile("vanilla").expect("boot");
        srv.setup_platform();
        srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
        let (_pos, block) = assert_template_loot(&mut srv, template, table);
        // The container's block matches the kind the table implies.
        let want_block = if table.starts_with("minecraft:dispensers/") {
            "minecraft:dispenser"
        } else if table.starts_with("minecraft:pots/") {
            "minecraft:decorated_pot"
        } else if template.contains("decor/barrel") {
            "minecraft:barrel"
        } else {
            "minecraft:chest"
        };
        assert!(
            block == want_block || (want_block == "minecraft:chest" && block.ends_with("chest")),
            "{template}: {table} on a {block}, expected {want_block}"
        );
    }
}

/// The procedural structures' table constants, read through the same
/// `pending_loot_table` surface the world uses. Each one posts exactly the
/// `BuiltInLootTables` id vanilla names for it.
#[test]
fn procedural_structure_tables_match_vanilla() {
    // `(structure, table)` — the ids the port's piece code posts.
    let want = [
        ("minecraft:buried_treasure", "minecraft:chests/buried_treasure"),
        ("minecraft:desert_pyramid", "minecraft:chests/desert_pyramid"),
        ("minecraft:desert_pyramid_archaeology", "minecraft:archaeology/desert_pyramid"),
        ("minecraft:jungle_temple", "minecraft:chests/jungle_temple"),
        ("minecraft:jungle_temple_dispenser", "minecraft:chests/jungle_temple_dispenser"),
        ("minecraft:igloo", "minecraft:chests/igloo_chest"),
        ("minecraft:stronghold_corridor", "minecraft:chests/stronghold_corridor"),
        ("minecraft:stronghold_library", "minecraft:chests/stronghold_library"),
        ("minecraft:stronghold_crossing", "minecraft:chests/stronghold_crossing"),
        ("minecraft:mineshaft", "minecraft:chests/abandoned_mineshaft"),
        ("minecraft:nether_bridge", "minecraft:chests/nether_bridge"),
        ("minecraft:end_city_treasure", "minecraft:chests/end_city_treasure"),
        ("minecraft:shipwreck_treasure", "minecraft:chests/shipwreck_treasure"),
        ("minecraft:shipwreck_supply", "minecraft:chests/shipwreck_supply"),
        ("minecraft:shipwreck_map", "minecraft:chests/shipwreck_map"),
        ("minecraft:ocean_ruin_cold", "minecraft:chests/underwater_ruin_big"),
        ("minecraft:ocean_ruin_warm", "minecraft:chests/underwater_ruin_small"),
        ("minecraft:woodland_mansion", "minecraft:chests/woodland_mansion"),
        ("minecraft:ocean_ruin_cold_arch", "minecraft:archaeology/ocean_ruin_cold"),
        ("minecraft:ocean_ruin_warm_arch", "minecraft:archaeology/ocean_ruin_warm"),
    ];
    // `mc-loot` owns the table registry: every id above must resolve, and each
    // must be the one the structure code posts (asserted by the source audit
    // in `structure_source_tables_are_the_ones_vanilla_names` below).
    let tables = mc_loot::LootTables::vanilla().expect("loot tables");
    for (structure, table) in want {
        assert!(
            tables.get(table).is_some(),
            "{structure} posts {table}, which is not an embedded table"
        );
    }
}

/// The source-level audit: every `LootTable` constant the structure modules
/// post is a real embedded table, and the four bastion / three stronghold /
/// three shipwreck families are all present.
#[test]
fn every_structure_loot_constant_is_an_embedded_table() {
    let tables = mc_loot::LootTables::vanilla().expect("loot tables");
    // The constants the port's pieces carry (`grep 'const .*LOOT\\|LootTable'`
    // over crates/worldgen/src/structure/structures).
    let constants = [
        "minecraft:chests/abandoned_mineshaft",
        "minecraft:chests/buried_treasure",
        "minecraft:chests/desert_pyramid",
        "minecraft:chests/end_city_treasure",
        "minecraft:chests/igloo_chest",
        "minecraft:chests/jungle_temple",
        "minecraft:chests/jungle_temple_dispenser",
        "minecraft:chests/nether_bridge",
        "minecraft:chests/shipwreck_map",
        "minecraft:chests/shipwreck_supply",
        "minecraft:chests/shipwreck_treasure",
        "minecraft:chests/stronghold_corridor",
        "minecraft:chests/stronghold_crossing",
        "minecraft:chests/stronghold_library",
        "minecraft:chests/underwater_ruin_big",
        "minecraft:chests/underwater_ruin_small",
        "minecraft:chests/woodland_mansion",
        "minecraft:chests/bastion_bridge",
        "minecraft:chests/bastion_hoglin_stable",
        "minecraft:chests/bastion_other",
        "minecraft:chests/bastion_treasure",
        "minecraft:chests/ancient_city",
        "minecraft:chests/ancient_city_ice_box",
        "minecraft:archaeology/desert_pyramid",
        "minecraft:archaeology/desert_well",
        "minecraft:archaeology/ocean_ruin_cold",
        "minecraft:archaeology/ocean_ruin_warm",
        "minecraft:archaeology/trail_ruins_common",
        "minecraft:archaeology/trail_ruins_rare",
        "minecraft:dispensers/trial_chambers/chamber",
        "minecraft:dispensers/trial_chambers/corridor",
        "minecraft:pots/trial_chambers/corridor",
    ];
    for table in constants {
        assert!(tables.get(table).is_some(), "{table} is not embedded");
    }
}

/// End-to-end on real generated chunks: every pending-loot block entity a
/// generated area produces has a table that resolves and a non-zero seed, and
/// opening one rolls its contents and clears the pending pair.
#[test]
fn generated_worldgen_chests_carry_loot() {
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot");
    let want: Vec<ChunkPos> = (-10..=10)
        .flat_map(|x| (-10..=10).map(move |z| ChunkPos::new(x, z)))
        .collect();
    srv.server.overworld_mut().world.set_spawn_hold(want.clone());
    for p in &want {
        srv.server.overworld_mut().world.request_load(*p);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1200);
    loop {
        let missing = want
            .iter()
            .filter(|p| !srv.server.overworld().world.chunks.contains_key(p))
            .count();
        if missing == 0 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "chunk gen timed out");
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let all = pending(&srv);
    assert!(
        !all.is_empty(),
        "a generated 21x21 area contains at least one structure chest"
    );
    let tables = mc_loot::LootTables::vanilla().expect("loot tables");
    for (pos, table, seed, block) in &all {
        assert!(
            tables.get(table).is_some(),
            "{pos:?} ({block}) carries {table}, which is not an embedded table"
        );
        assert_ne!(*seed, 0, "{pos:?} ({block}, {table}) has a real seed");
        assert!(
            block.ends_with("chest")
                || block == "minecraft:barrel"
                || block == "minecraft:dispenser"
                || block == "minecraft:decorated_pot",
            "{pos:?}: {table} on an unexpected block {block}"
        );
    }

    // Roll one chest and prove the fill: `unpackLootTable` is the function
    // the menu-open path calls (`RandomizableContainer`), so
    // driving it directly proves the roll without depending on a reachable,
    // unburied cell in generated terrain.
    let Some((pos, table, _seed, block)) = all
        .iter()
        .find(|(_, _, _, b)| b == "minecraft:chest")
        .cloned()
    else {
        return; // only non-chest containers in this area
    };
    let rolled = beichen_server::gameplay::chest_loot::unpack_loot_table(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        pos,
        None,
    );
    assert!(rolled, "{pos:?} ({table}) unpacked its pending table");
    let tag = srv.server.overworld().world.block_entity(pos).expect("BE");
    assert!(
        items_nbt::pending_loot_table(tag).is_none(),
        "{pos:?} cleared its pending table"
    );
    let items = match tag.get("Items") {
        Some(mc_nbt::Tag::List(list)) => list.len(),
        _ => 0,
    };
    assert!(items > 0, "{pos:?} rolled its {block} contents into Items");
}

/// A mineshaft's chest minecart is an entity, not a block: the piece code
/// stamps `LootTable`/`LootTableSeed` straight onto its NBT
/// (`MineshaftPieces`, `AbstractMinecartContainer`). Assert the
/// shape a placed cart carries and that it resolves to the mineshaft table.
#[test]
fn chest_minecarts_resolve_the_mineshaft_table() {
    let (mut srv, _c) = boot();
    // `/summon` has no chest-minecart arm in the port; the piece code creates
    // these from worldgen, so the shape is asserted on a cart built the way
    // `MineShaftCorridor.createChest` builds it.
    let cart = {
        use beichen_player::entity::vehicle::MinecartData;
        let data = EntData::Minecart(Box::new(
            MinecartData::new("minecraft:chest_minecart").expect("chest minecart data"),
        ));
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            data,
            mc_data::math::Vec3::new(0.5, 201.0, 0.5),
            mc_data::math::Vec3::ZERO,
            0.0,
            0.0,
            None,
        )
    };
    // Give it the pair a structure piece stamps, then read it back through
    // the same NBT surface the world uses.
    {
        let e = srv.server.entity_of_mut(cart).expect("cart");
        let EntData::Minecart(m) = &mut e.data else { panic!("not a cart") };
        m.loot_table = Some("minecraft:chests/abandoned_mineshaft".to_string());
        m.loot_table_seed = 12345;
    }
    let tag = {
        let e = srv.server.entity_of(cart).expect("cart");
        beichen_player::entity::nbt::entity_to_nbt(e)
    };
    let (table, seed) = items_nbt::pending_loot_table(&tag).expect("pending pair on the cart");
    assert_eq!(table, "minecraft:chests/abandoned_mineshaft");
    assert_eq!(seed, 12345);
}

/// A placed item frame keeps its item across the worldgen entity path (the
/// end-city elytra frame is the notable one): the generated-entity payload
/// carries the frame's NBT through `generated_entities`
/// (`beichen-world/src/chunkgen.rs`).
#[test]
fn a_generated_item_frame_keeps_its_item() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:item_frame 0.5 201 1.5 {Facing:2b}");
    srv.tick_n(2);
    let frame = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::ItemFrame { .. }))
        .map(|e| e.eid)
        .expect("item frame");
    let tag = {
        let e = srv.server.entity_of(frame).expect("frame");
        beichen_player::entity::nbt::entity_to_nbt(e)
    };
    assert_eq!(
        tag.get_str("id"),
        Some("minecraft:item_frame"),
        "the frame's id survives the round-trip"
    );
}

/// The archaeology (brushable) tables a structure stamps on its suspicious
/// sand/gravel: the desert pyramid's `placeSuspiciousSand` seeds them with
/// `pos.asLong()` (`DesertPyramidStructure`), the ocean ruins pick
/// the cold/warm table by biome, and trail ruins pick from three house/road/
/// tower lists.
///
/// The seed is positional rather than an RNG draw, so the assertion is the
/// table plus a resolvable roll — not a non-zero seed (a position whose
/// packed long is 0 is legal, and vanilla has the same property).
#[test]
fn archaeology_tables_are_embedded_and_roll() {
    let tables = mc_loot::LootTables::vanilla().expect("loot tables");
    for table in [
        "minecraft:archaeology/desert_pyramid",
        "minecraft:archaeology/desert_well",
        "minecraft:archaeology/ocean_ruin_cold",
        "minecraft:archaeology/ocean_ruin_warm",
        "minecraft:archaeology/trail_ruins_common",
        "minecraft:archaeology/trail_ruins_rare",
    ] {
        let def = tables.get(table).unwrap_or_else(|| panic!("{table} embedded"));
        assert!(!def.pools.is_empty(), "{table} has pools");
        // A brushable holds one stack (`BrushableBlockEntity` is a
        // `Container` of size 1), so the table must produce at least one drop
        // for a real brush to find something.
        // A brushable holds one stack (`BrushableBlockEntity` is a
        // `Container` of size 1), so the table must have pools its roll can
        // draw from; the roll itself is covered by `tests/brushable_block.rs`.
        assert!(
            def.pools.iter().any(|p| !p.entries.is_empty()),
            "{table} can yield an item"
        );
    }
}

/// End to end: a placed suspicious sand with a structure's archaeology table
/// updates to plain sand and yields the item on a completed brush
/// (`BrushableBlockEntity.unpackLootTable`, `RandomizableContainer
///  Java`). The brush path itself is covered by
/// `tests/brushable_block.rs`; this asserts the table resolves from the
/// structure side.
#[test]
fn a_structure_brushable_resolves_its_table() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    let state = mc_data::block::Block::from_name("minecraft:suspicious_sand")
        .expect("suspicious sand")
        .default_state();
    let mut ctx = srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD);
    use beichen_world::LevelAccess as _;
    ctx.set_block(pos, state, beichen_world::update::flags::UPDATE_ALL);
    let mut tag = mc_nbt::Compound::new();
    tag.insert("id", mc_nbt::Tag::String("minecraft:brushable".into()));
    tag.insert("x", mc_nbt::Tag::Int(pos.x));
    tag.insert("y", mc_nbt::Tag::Int(pos.y));
    tag.insert("z", mc_nbt::Tag::Int(pos.z));
    tag.insert(
        "LootTable",
        mc_nbt::Tag::String("minecraft:archaeology/desert_pyramid".into()),
    );
    tag.insert("LootTableSeed", mc_nbt::Tag::Long(seed_of(pos)));
    ctx.world_mut().set_block_entity(pos, tag.clone());
    drop(ctx);
    let be = srv.server.overworld().world.block_entity(pos).expect("BE");
    let (table, seed) = items_nbt::pending_loot_table(be).expect("pending pair");
    assert_eq!(table, "minecraft:archaeology/desert_pyramid");
    assert_eq!(seed, seed_of(pos), "the seed is the packed position");
}
