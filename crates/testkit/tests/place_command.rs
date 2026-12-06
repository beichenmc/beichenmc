//! `/place feature` through the server (`PlaceCommand`).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

#[test]
fn place_feature_reports_the_placed_feature_and_position() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // Ore features replace stone in their own y range and always report success.
    let out = srv.cmd("place feature minecraft:ore_coal 0 200 0");
    assert!(out.contains("Placed \"minecraft:ore_coal\" at 0, 200, 0"), "{out}");
}

#[test]
fn place_feature_refuses_an_unknown_feature() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd("place feature minecraft:not_a_feature 0 200 0");
    assert!(!out.contains("Placed"), "{out}");
    // `ResourceOrIdArgument.feature` (PlaceCommand): `ERROR_NO_SUCH_ELEMENT` at parse time.
    assert!(out.contains("Can't find element 'minecraft:not_a_feature' in registry 'minecraft:worldgen/feature'"), "{out}");
}

#[test]
fn place_feature_at_an_unloaded_position_is_refused() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // Far outside any loaded chunk: the BlockPosArgument.getLoadedBlockPos gate.
    let out = srv.cmd("place feature minecraft:ore_coal 100000 200 100000");
    assert!(!out.contains("Placed"), "{out}");
}

/// `ResourceOrIdArgument.FeatureArgument` inline form (ResourceOrIdArgument): a `{…}` feature
/// placed at the position, reported without a name (`commands.place.feature.success.inline`).
#[test]
fn place_feature_accepts_an_inline_document() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd(
        r#"place feature {type:"minecraft:simple_block",config:{to_place:{type:"minecraft:simple_state_provider",state:{Name:"minecraft:gold_block"}}}} 0 201 0"#,
    );
    assert!(out.contains("Placed feature at 0, 201, 0"), "{out}");
    let world = &srv.server.overworld().world;
    assert_eq!(world.block_state(BlockPos::new(0, 201, 0)).block().name(), "minecraft:gold_block");
}

/// A `{…}` that is not a feature document is `argument.resource_or_id.failed_to_parse` (Failed to parse structure).
#[test]
fn place_feature_refuses_an_inline_document_of_an_unknown_type() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd(r#"place feature {type:"minecraft:not_a_feature",config:{}} 0 201 0"#);
    assert!(out.contains("Failed to parse structure:"), "{out}");
    assert!(!out.contains("Placed"), "{out}");
}

#[test]
fn place_template_loads_the_embedded_template_at_the_position() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let id = "minecraft:ancient_city/city/entrance/entrance_path_1";
    // The template's chunk box must be loaded (PlaceCommand.placeTemplate's checkLoaded).
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    let out = srv.cmd(&format!("place template {id} 0 200 0"));
    assert!(out.contains(&format!("Loaded template \"{id}\" at 0, 200, 0")), "{out}");
    // The platform is stone at y=200 and air above it, so any solid block in the column
    // above is the template's.
    let world = &srv.server.overworld().world;
    let mut placed = 0;
    for x in 0..16 {
        for z in 0..16 {
            for y in 201..=215 {
                if world.block_state(BlockPos::new(x, y, z)).block().name() != "minecraft:air" {
                    placed += 1;
                }
            }
        }
    }
    assert!(placed > 0, "the template put blocks above the platform");
}

#[test]
fn place_template_refuses_an_unknown_id() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd("place template minecraft:not_a_template 0 200 0");
    assert!(out.contains("There is no template with ID \"minecraft:not_a_template\""), "{out}");
}

#[test]
fn place_jigsaw_generates_the_pool_at_the_position() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    let out = srv.cmd("place jigsaw minecraft:village/desert/town_centers minecraft:bottom 5 0 200 0");
    assert!(out.contains("Generated jigsaw at 0, 200, 0"), "{out}");
    let world = &srv.server.overworld().world;
    let mut placed = 0;
    for x in -16..16 {
        for z in -16..16 {
            for y in 201..=215 {
                if world.block_state(BlockPos::new(x, y, z)).block().name() != "minecraft:air" {
                    placed += 1;
                }
            }
        }
    }
    assert!(placed > 0, "the pool's pieces put blocks above the platform");
}

#[test]
fn place_jigsaw_refuses_an_unknown_pool_and_a_depth_out_of_range() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd("place jigsaw minecraft:not_a_pool minecraft:bottom 5 0 200 0");
    assert!(out.contains("minecraft:not_a_pool"), "{out}");
    let out = srv.cmd("place jigsaw minecraft:village/desert/town_centers minecraft:bottom 0 0 200 0");
    // `IntegerArgumentType.integer(1, 20)` is a parse error; vanilla 26.2 text (2026-10-25).
    assert_eq!(out, "Integer must not be less than 1: found 0...ft:bottom 0 0 200 0<--[HERE]");
    let out = srv.cmd("place jigsaw minecraft:village/desert/town_centers minecraft:bottom 21 0 200 0");
    assert_eq!(out, "Integer must not be more than 20: found 21...ft:bottom 21 0 200 0<--[HERE]");
}

#[test]
fn place_structure_generates_a_valid_start_at_the_position() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // An igloo's start is one chunk, so the platform's loaded area covers it
    // (`PlaceCommand.placeStructure`'s checkLoaded over the start's box).
    let out = srv.cmd("place structure minecraft:igloo 0 200 0");
    assert!(out.contains("Generated structure \"minecraft:igloo\" at 0, 200, 0"), "{out}");
    // The igloo is a hollow box of snow/ice blocks over the placement point, so the
    // platform's air layer gains solid blocks.
    let world = &srv.server.overworld().world;
    let mut placed = 0;
    for x in -8..8 {
        for z in -8..8 {
            for y in 201..=212 {
                if world.block_state(BlockPos::new(x, y, z)).block().name() != "minecraft:air" {
                    placed += 1;
                }
            }
        }
    }
    assert!(placed > 0, "the structure put blocks above the platform");
}

#[test]
fn place_structure_refuses_an_invalid_start_and_an_unknown_id() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // A desert pyramid's start needs a desert biome; the flat platform's start is invalid
    // ("Failed to place structure").
    let out = srv.cmd("place structure minecraft:desert_pyramid 0 200 0");
    assert!(out.contains("Failed to place structure"), "{out}");
    let out = srv.cmd("place structure minecraft:not_a_structure 0 200 0");
    assert!(!out.contains("Generated structure"), "{out}");
    assert!(out.contains("not_a_structure"), "{out}");
}
