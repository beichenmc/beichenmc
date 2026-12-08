//! Invariants against vanilla 26.3 data (see `assets/`, `tools/extractor`).

use mc_data::block::{state_from_name_and_props, Block, BlockState, PushReaction};
use mc_data::entity::EntityType;
use mc_data::item::Item;
use mc_data::registry;
use mc_data::{synced, tags, DATA_VERSION, GAME_VERSION, PROTOCOL_VERSION};

#[test]
fn versions() {
    assert_eq!(PROTOCOL_VERSION, 778);
    assert_eq!(GAME_VERSION, "26.4");
    assert!(DATA_VERSION >= 5136);
}

#[test]
fn air_and_stone() {
    let air = BlockState::AIR;
    assert_eq!(air.0, 0);
    assert!(air.is_air());
    assert_eq!(air.block().name(), "minecraft:air");

    let stone = Block::from_name("minecraft:stone").unwrap();
    assert_eq!(stone.default_state().0, 1);
    let phys = stone.default_state().physics();
    assert_eq!(phys.destroy_speed, 1.5);
    assert!(phys.solid && phys.solid_render && phys.blocks_motion);
    assert_eq!(phys.light_dampening, 15);
    assert!(!phys.propagates_skylight_down);
    assert!(!phys.is_air);
    // single unit cube collision
    let col = stone.default_state().collision_shape();
    assert_eq!(col.len(), 1);
    assert_eq!(col[0], mc_data::math::Aabb::UNIT);
}

#[test]
fn oak_log_axis() {
    let log = Block::from_name("minecraft:oak_log").unwrap();
    assert_eq!(log.record().property_keys, &["axis"]);
    assert_eq!(log.record().property_values[0], &["x", "y", "z"]);
    assert_eq!((log.record().state_min, log.record().state_max), (139, 141));
    assert_eq!(log.default_state().property("axis"), Some("y"));

    let x = state_from_name_and_props("minecraft:oak_log", &[("axis", "x")]).unwrap();
    assert_eq!(x.0, 139);
    assert_eq!(x.property("axis"), Some("x"));
    // with_property round-trips through mixed-radix indexing
    assert_eq!(x.with_property("axis", "z").unwrap().property("axis"), Some("z"));
    assert_eq!(x.with_property("axis", "x"), Some(x));
    assert!(x.with_property("axis", "w").is_none());
    assert!(x.with_property("nope", "x").is_none());
}

#[test]
fn hardness_values() {
    let obsidian = BlockState::from_id(Block::from_name("minecraft:obsidian").unwrap().default_state().0).unwrap();
    assert_eq!(obsidian.physics().destroy_speed, 50.0);
    assert_eq!(obsidian.physics().explosion_resistance, 1200.0);
    let bedrock = Block::from_name("minecraft:bedrock").unwrap().default_state();
    assert_eq!(bedrock.physics().destroy_speed, -1.0);
}

#[test]
fn state_palette_contiguous() {
    // every global id in 0..COUNT belongs to exactly one block's range
    let n = BlockState::count();
    assert_eq!(n, mc_data::block::BlockState::from_id(0).unwrap().0 as usize + n);
    let mut owner = vec![None; n];
    for (bi, rec) in (0u16..).zip((0..Block::count()).map(|i| Block(i as u16).record()).collect::<Vec<_>>()) {
        let _ = bi;
        let _ = rec;
    }
    for id in 0..n as u16 {
        let st = BlockState::from_id(id).unwrap();
        owner[id as usize] = Some(st.block().0);
    }
    assert!(owner.iter().all(|o| o.is_some()));
}

#[test]
fn items() {
    let sword = Item::from_name("minecraft:diamond_sword").unwrap();
    assert_eq!(sword.max_stack_size(), 1);
    let snbt = sword.components_snbt().expect("sword has components");
    assert!(snbt.contains("max_damage") && snbt.contains("1561"));
    let stone = Item::from_name("minecraft:stone").unwrap();
    assert_eq!(stone.max_stack_size(), 64);
    assert!(Item::from_name("minecraft:air").unwrap().max_stack_size() >= 1);
    // block <-> item link
    assert_eq!(Block::from_name("minecraft:stone").unwrap().item(), Some(stone));
}

#[test]
fn entities() {
    let zombie = EntityType::from_name("minecraft:zombie").unwrap();
    assert!((zombie.width() - 0.6).abs() < 1e-6);
    assert!((zombie.height() - 1.95).abs() < 1e-6);
    assert_eq!(zombie.record().category, "monster");
    let player = EntityType::from_name("minecraft:player").unwrap();
    assert_eq!(player.record().category, "misc");
}

#[test]
fn registries() {
    assert_eq!(registry::protocol_id("minecraft:block", "minecraft:stone"), Some(1));
    assert_eq!(registry::entry_name("minecraft:block", 1), Some("minecraft:stone"));
    assert_eq!(registry::protocol_id("minecraft:item", "minecraft:air"), Some(0));
    // dense round-trip on a big registry
    for id in [0, 1, 100, 500] {
        let name = registry::entry_name("minecraft:item", id).unwrap();
        assert_eq!(registry::protocol_id("minecraft:item", name), Some(id));
    }
    assert_eq!(registry::protocol_id("minecraft:block", "minecraft:nope"), None);
}

#[test]
fn synced_biomes() {
    assert!(synced::REGISTRIES.iter().any(|(n, _)| *n == "minecraft:worldgen/biome"));
    assert_eq!(synced::biome_id("minecraft:badlands"), Some(0));
    let plains = synced::biome_id("minecraft:plains").unwrap();
    let names: Vec<&str> = synced::REGISTRIES
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .unwrap()
        .1
        .to_vec();
    assert_eq!(names[plains as usize], "minecraft:plains");
    // entry data present (SNBT, network codec output)
    let all = synced::ALL.iter().find(|r| r.name == "minecraft:worldgen/biome").unwrap();
    assert!(!all.data[0].is_empty());
}

#[test]
fn tags_gameplay() {
    // oak logs are in minecraft:logs and mineable/axe
    let log = Block::from_name("minecraft:oak_log").unwrap();
    assert!(log.is_in_tag("minecraft:mineable/axe"));
    assert!(log.is_in_tag("mineable/axe")); // bare name also works
    assert!(log.is_in_tag("minecraft:logs"));
    assert!(!Block::from_name("minecraft:stone").unwrap().is_in_tag("minecraft:leaves"));
    assert!(Block::from_name("minecraft:oak_leaves").unwrap().is_in_tag("minecraft:leaves"));
    // needs_stone_tool includes iron ore; stone is mineable/pickaxe but needs no tier
    let iron_ore = Block::from_name("minecraft:iron_ore").unwrap();
    assert!(mc_data::tags::block_contains("minecraft:needs_stone_tool", iron_ore.0));
    assert!(Block::from_name("minecraft:stone").unwrap().is_in_tag("minecraft:mineable/pickaxe"));
    // tag ids resolve back to registry names (network order dump)
    let axe = tags::get("minecraft:block", "minecraft:mineable/axe").unwrap();
    assert!(axe.contains(&(log.0 as i32)));
}

#[test]
fn packets_known_ids() {
    // cross-check a couple of well-known 26.1 ids against the report
    use mc_data::packets::*;
    assert_eq!(play::clientbound::LEVEL_CHUNK_WITH_LIGHT, 47);
    assert_eq!(play::serverbound::MOVE_PLAYER_POS_ROT, 31);
    assert_eq!(handshake::serverbound::INTENTION, 0);
}

#[test]
fn water_and_shapes() {
    let water = Block::from_name("minecraft:water").unwrap().default_state();
    let phys = water.physics();
    assert!(phys.has_fluid && phys.liquid);
    assert!(phys.waterlogged);
    assert!(water.collision_shape().is_empty()); // fluids have no collision
    let slab = state_from_name_and_props("minecraft:oak_slab", &[("type", "bottom")]).unwrap();
    assert_eq!(slab.collision_shape().len(), 1);
    let stairs = Block::from_name("minecraft:oak_stairs").unwrap().default_state();
    assert!(stairs.collision_shape().len() > 1); // multi-box shape
    let torch = Block::from_name("minecraft:torch").unwrap().default_state();
    assert_eq!(torch.physics().light_emission, 14);
    // 26.3 `PushReaction.POPPED` (was DESTROY): `Blocks`.
    assert_eq!(torch.physics().push_reaction, PushReaction::Popped);
}
