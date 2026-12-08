//! End-to-end compatibility test between `beichen-vanilla-extract extract-bedrock`
//! (`./vanilla-data/bedrock/mappings.bin.zlib`) and `beichen_bedrock::mapping::BedrockMappings`.

use std::path::PathBuf;

use beichen_bedrock::mapping::BedrockMappings;
use beichen_bedrock::proto::nbt::bedrock_block_state_hash;
use mc_data::block::{Block, BlockState};
use mc_data::entity::EntityType;
use mc_data::item::Item;
use mc_nbt::Tag;

fn workspace_data_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("vanilla-data")
}

fn find_state(block_name: &str, wanted: &[(&str, &str)]) -> BlockState {
    let block = Block::from_name(block_name)
        .unwrap_or_else(|| panic!("missing Java 26.3 block {block_name}"));
    for raw in block.states() {
        let state = BlockState(raw);
        let ok = wanted
            .iter()
            .all(|&(k, v)| state.property(k) == Some(v));
        if ok {
            return state;
        }
    }
    panic!("no state matching {block_name} {wanted:?}");
}

#[test]
fn loads_real_bds_1_26_66_1_mappings_archive_end_to_end() {
    let data_dir = workspace_data_dir();
    let archive_path = data_dir.join("bedrock").join("mappings.bin.zlib");
    if !archive_path.is_file() {
        eprintln!(
            "skipping live archive assertions: {} not present (run `cargo xtask extract-bedrock --accept-eula`)",
            archive_path.display()
        );
        return;
    }

    // Ensure mc-data runtime tables are initialized from ./vanilla-data before lookups.
    mc_data::set_data_dir(&data_dir);

    let m = BedrockMappings::load_from_archive(&archive_path)
        .expect("decode ./vanilla-data/bedrock/mappings.bin.zlib");
    assert!(m.loaded_from_archive);
    assert_eq!(m.bedrock_protocol, 2225);
    assert_eq!(m.bedrock_version, "1.26.66");
    assert_eq!(m.java_protocol, 778);

    // 1. Key Java 26.3 block states + waterlogging + exact FNV-1a hashes
    let air = find_state("minecraft:air", &[]);
    let (air_rid, air_wl) = m.java_block_state_to_bedrock_full(i32::from(air.0));
    assert_eq!(air_rid, bedrock_block_state_hash("minecraft:air", &[]) as u32);
    assert!(!air_wl);

    let stone = find_state("minecraft:stone", &[]);
    let (stone_rid, stone_wl) = m.java_block_state_to_bedrock_full(i32::from(stone.0));
    assert_eq!(stone_rid, bedrock_block_state_hash("minecraft:stone", &[]) as u32);
    assert!(!stone_wl);

    let water = find_state("minecraft:water", &[("level", "0")]);
    let (water_rid, water_wl) = m.java_block_state_to_bedrock_full(i32::from(water.0));
    assert_eq!(
        water_rid,
        bedrock_block_state_hash("minecraft:water", &[("liquid_depth", Tag::Int(0))]) as u32
    );
    assert!(!water_wl);

    let wl_stairs = find_state(
        "minecraft:oak_stairs",
        &[
            ("facing", "north"),
            ("half", "top"),
            ("shape", "straight"),
            ("waterlogged", "true"),
        ],
    );
    let (stairs_rid, stairs_wl) = m.java_block_state_to_bedrock_full(i32::from(wl_stairs.0));
    let expected_stairs = bedrock_block_state_hash(
        "minecraft:oak_stairs",
        &[
            ("minecraft:corner", Tag::String("none".into())),
            ("upside_down_bit", Tag::Byte(1)),
            ("weirdo_direction", Tag::Int(3)),
        ],
    ) as u32;
    assert_eq!(stairs_rid, expected_stairs);
    assert!(stairs_wl, "waterlogged oak_stairs must set is_waterlogged");

    // Live BDS 1.26.66.1 verified FNV-1a regression assertions (bedrock, tnt, double slab, stairs, anvil)
    let bedrock_bs = find_state("minecraft:bedrock", &[]);
    assert_eq!(
        m.java_block_state_to_bedrock(i32::from(bedrock_bs.0)),
        0xf5ac_7cfb
    );
    let tnt_bs = find_state("minecraft:tnt", &[("unstable", "false")]);
    assert_eq!(
        m.java_block_state_to_bedrock(i32::from(tnt_bs.0)),
        0x251f_f305
    );
    let dbl_slab = find_state(
        "minecraft:oak_slab",
        &[("type", "double"), ("waterlogged", "false")],
    );
    assert_eq!(
        m.java_block_state_to_bedrock(i32::from(dbl_slab.0)),
        0x0a53_c99b
    );
    let oak_stairs_nb = find_state(
        "minecraft:oak_stairs",
        &[
            ("facing", "north"),
            ("half", "bottom"),
            ("shape", "straight"),
            ("waterlogged", "false"),
        ],
    );
    assert_eq!(
        m.java_block_state_to_bedrock(i32::from(oak_stairs_nb.0)),
        0x03b1_2208
    );
    let anvil_n = find_state("minecraft:anvil", &[("facing", "north")]);
    assert_eq!(
        m.java_block_state_to_bedrock(i32::from(anvil_n.0)),
        0x59f5_10cb
    );
    // Extended 150-family live BDS 1.26.66.1 FNV-1a regression assertions
    for (name, props, expected_bds_hash) in [
        ("minecraft:observer", &[("facing", "north"), ("powered", "false")][..], 0x3d54_4a2c_u32),
        ("minecraft:oak_sign", &[("rotation", "0"), ("waterlogged", "false")][..], 0xc1ed_52a9),
        ("minecraft:spruce_sign", &[("rotation", "4"), ("waterlogged", "false")][..], 0xf8a2_a90d),
        ("minecraft:composter", &[("level", "0")][..], 0x2eea_0b72),
        ("minecraft:cauldron", &[][..], 0x4c1d_b70e),
        (
            "minecraft:brewing_stand",
            &[("has_bottle_0", "false"), ("has_bottle_1", "false"), ("has_bottle_2", "false")][..],
            0x67d6_5a73,
        ),
        ("minecraft:stonecutter", &[("facing", "north")][..], 0x8c11_2e59),
        ("minecraft:shulker_box", &[("facing", "up")][..], 0x9dc6_2b9f),
        ("minecraft:oak_sapling", &[("stage", "0")][..], 0xf882_6d1b),
        ("minecraft:cactus", &[("age", "0")][..], 0x1011_8237),
        ("minecraft:hay_block", &[("axis", "y")][..], 0x5a4a_90ab),
        ("minecraft:bone_block", &[("axis", "y")][..], 0x10a7_19d6),
        ("minecraft:bee_nest", &[("facing", "north"), ("honey_level", "0")][..], 0xeb03_da1b),
        (
            "minecraft:scaffolding",
            &[("bottom", "false"), ("distance", "0"), ("waterlogged", "false")][..],
            0x94e6_5d0f,
        ),
        // Final modern/structural/redstone/decorative live BDS 1.26.66.1 FNV-1a sweep
        (
            "minecraft:oak_wall_sign",
            &[("facing", "north"), ("waterlogged", "false")][..],
            0x118b_2d51,
        ),
        (
            "minecraft:spruce_wall_sign",
            &[("facing", "south"), ("waterlogged", "false")][..],
            0xb531_f2d8,
        ),
        (
            "minecraft:copper_bulb",
            &[("lit", "false"), ("powered", "false")][..],
            0x026f_7626,
        ),
        (
            "minecraft:copper_bulb",
            &[("lit", "true"), ("powered", "true")][..],
            0x0a5b_e3ec,
        ),
        (
            "minecraft:oxidized_copper_bulb",
            &[("lit", "false"), ("powered", "false")][..],
            0x00f4_c83e,
        ),
        (
            "minecraft:vault",
            &[("facing", "south"), ("ominous", "false"), ("vault_state", "inactive")][..],
            0xbffe_f3eb,
        ),
        (
            "minecraft:creaking_heart",
            &[("axis", "y"), ("creaking_heart_state", "uprooted"), ("natural", "false")][..],
            0xcfc1_d3d1,
        ),
        (
            "minecraft:chiseled_bookshelf",
            &[
                ("facing", "south"),
                ("slot_0_occupied", "false"),
                ("slot_1_occupied", "false"),
                ("slot_2_occupied", "false"),
                ("slot_3_occupied", "false"),
                ("slot_4_occupied", "false"),
                ("slot_5_occupied", "false"),
            ][..],
            0x92b7_6b8a,
        ),
        (
            "minecraft:decorated_pot",
            &[("cracked", "false"), ("facing", "south"), ("waterlogged", "false")][..],
            0x1445_be70,
        ),
        (
            "minecraft:red_glazed_terracotta",
            &[("facing", "north")][..],
            0x2879_11d4,
        ),
        (
            "minecraft:light_gray_glazed_terracotta",
            &[("facing", "north")][..],
            0x8a60_e1eb,
        ),
        ("minecraft:end_rod", &[("facing", "up")][..], 0x2125_702f),
        (
            "minecraft:end_portal_frame",
            &[("eye", "true"), ("facing", "south")][..],
            0xba7f_e5d0,
        ),
        ("minecraft:respawn_anchor", &[("charges", "4")][..], 0x5a73_f37e),
        (
            "minecraft:amethyst_cluster",
            &[("facing", "up"), ("waterlogged", "false")][..],
            0xc6c3_3c82,
        ),
        (
            "minecraft:sculk_sensor",
            &[("power", "0"), ("sculk_sensor_phase", "inactive"), ("waterlogged", "false")][..],
            0xf758_f6b8,
        ),
        ("minecraft:sculk_catalyst", &[("bloom", "false")][..], 0xffa7_9d30),
        (
            "minecraft:sculk_shrieker",
            &[("can_summon", "false"), ("shrieking", "false"), ("waterlogged", "false")][..],
            0x3468_aac5,
        ),
        ("minecraft:purpur_block", &[][..], 0x85fb_9960),
        (
            "minecraft:lightning_rod",
            &[("facing", "up"), ("powered", "false"), ("waterlogged", "false")][..],
            0xdde7_52c6,
        ),
    ] {
        let bs = find_state(name, props);
        assert_eq!(
            m.java_block_state_to_bedrock(i32::from(bs.0)),
            expected_bds_hash,
            "live BDS 1.26.66.1 FNV-1a mismatch for {name} {props:?}"
        );
    }

    let wl_slab = find_state(
        "minecraft:oak_slab",
        &[("type", "top"), ("waterlogged", "true")],
    );
    let (slab_rid, slab_wl) = m.java_block_state_to_bedrock_full(i32::from(wl_slab.0));
    assert_eq!(
        slab_rid,
        bedrock_block_state_hash(
            "minecraft:oak_slab",
            &[("minecraft:vertical_half", Tag::String("top".into()))],
        ) as u32
    );
    assert!(slab_wl);

    let door = find_state(
        "minecraft:spruce_door",
        &[
            ("facing", "east"),
            ("half", "upper"),
            ("hinge", "right"),
            ("open", "true"),
        ],
    );
    let (door_rid, door_wl) = m.java_block_state_to_bedrock_full(i32::from(door.0));
    assert_eq!(
        door_rid,
        bedrock_block_state_hash(
            "minecraft:spruce_door",
            &[
                ("door_hinge_bit", Tag::Byte(1)),
                ("minecraft:cardinal_direction", Tag::String("east".into())),
                ("open_bit", Tag::Byte(1)),
                ("upper_block_bit", Tag::Byte(1)),
            ],
        ) as u32
    );
    assert!(!door_wl);

    let chest = find_state(
        "minecraft:chest",
        &[("facing", "south"), ("waterlogged", "false")],
    );
    let (chest_rid, _) = m.java_block_state_to_bedrock_full(i32::from(chest.0));
    assert_eq!(
        chest_rid,
        bedrock_block_state_hash(
            "minecraft:chest",
            &[("minecraft:cardinal_direction", Tag::String("south".into()))],
        ) as u32
    );

    let wire = find_state("minecraft:redstone_wire", &[("power", "15")]);
    let (wire_rid, _) = m.java_block_state_to_bedrock_full(i32::from(wire.0));
    assert_eq!(
        wire_rid,
        bedrock_block_state_hash("minecraft:redstone_wire", &[("redstone_signal", Tag::Int(15))])
            as u32
    );

    let snowy_grass = find_state("minecraft:grass_block", &[("snowy", "true")]);
    let (grass_rid, _) = m.java_block_state_to_bedrock_full(i32::from(snowy_grass.0));
    assert_eq!(
        grass_rid,
        bedrock_block_state_hash("minecraft:grass_block", &[]) as u32
    );

    // 2. Key Java 26.3 items matched against live BDS 1.26.66.1 ItemRegistry
    assert!(
        m.item_registry.len() >= 2000,
        "expected >=2000 BDS ItemRegistry entries, got {}",
        m.item_registry.len()
    );
    for item_name in [
        "minecraft:diamond_sword",
        "minecraft:shield",
        "minecraft:totem_of_undying",
        "minecraft:golden_apple",
        "minecraft:splash_potion",
        "minecraft:bow",
    ] {
        let item = Item::from_name(item_name)
            .unwrap_or_else(|| panic!("missing Java 26.3 item {item_name}"));
        let entry = m
            .java_item_entry(i32::from(item.0))
            .unwrap_or_else(|| panic!("missing Bedrock mapping for {item_name}"));
        assert_ne!(entry.network_id, 0, "{item_name} must have non-zero BDS runtime_id");
        assert_eq!(entry.name, item_name);
    }

    // 3. Key entities (no lazy pig fallback)
    for (java_ent, expected_bds) in [
        ("minecraft:player", "minecraft:player"),
        ("minecraft:zombie", "minecraft:zombie"),
        ("minecraft:villager", "minecraft:villager_v2"),
        ("minecraft:creeper", "minecraft:creeper"),
        ("minecraft:item", "minecraft:item"),
        ("minecraft:arrow", "minecraft:arrow"),
        ("minecraft:warden", "minecraft:warden"),
    ] {
        let et = EntityType::from_name(java_ent)
            .unwrap_or_else(|| panic!("missing Java 26.3 entity {java_ent}"));
        assert_eq!(m.java_entity_to_bedrock(i32::from(et.0)), expected_bds);
    }

    // 4. Biomes (including 26.3 sulfur_caves & dappled_forest)
    assert_eq!(m.java_biome_name_to_bedrock("minecraft:plains"), 1);
    assert_eq!(m.java_biome_name_to_bedrock("minecraft:nether_wastes"), 8);
    assert_eq!(m.java_biome_name_to_bedrock("minecraft:the_end"), 9);
    assert_eq!(m.java_biome_name_to_bedrock("minecraft:sulfur_caves"), 194);
    assert_eq!(m.java_biome_name_to_bedrock("minecraft:dappled_forest"), 195);

    // 5. Sounds, particles, mob effects, block entities
    assert_eq!(
        m.java_sound_to_bedrock("minecraft:entity.player.hurt"),
        "game.player.hurt"
    );
    assert_eq!(
        m.java_particle_to_bedrock("minecraft:flame"),
        "minecraft:basic_flame_particle"
    );
    assert_eq!(m.java_effect_name_to_bedrock("minecraft:speed"), Some(1));
    assert_eq!(
        m.java_block_entity_to_bedrock("minecraft:chest"),
        Some("Chest")
    );

    // 6. All 3 raw BDS 1.26.66.1 blobs present and non-trivial
    assert!(
        m.biome_definitions_blob.len() > 1000,
        "BiomeDefinitionList blob too small: {}",
        m.biome_definitions_blob.len()
    );
    assert!(
        m.creative_content_blob.len() > 10_000,
        "CreativeContent blob too small: {}",
        m.creative_content_blob.len()
    );
    assert!(
        m.available_actor_identifiers_blob.len() > 1000,
        "AvailableActorIdentifiers blob too small: {}",
        m.available_actor_identifiers_blob.len()
    );

    // 7. Global OnceLock init_from_data_dir also succeeds
    let global = BedrockMappings::init_from_data_dir(&data_dir);
    assert!(global.loaded_from_archive);
    assert_eq!(global.bedrock_protocol, 2225);

    // 8. Roundtrip encode_archive -> decode_archive
    let reencoded = m.encode_archive().expect("re-encode BCBM v1");
    let redecoded = BedrockMappings::decode_archive(&reencoded).expect("re-decode BCBM v1");
    assert_eq!(redecoded.bedrock_protocol, 2225);
    assert_eq!(redecoded.bedrock_version, "1.26.66");
    assert_eq!(redecoded.biome_definitions_blob, m.biome_definitions_blob);
    assert_eq!(redecoded.creative_content_blob, m.creative_content_blob);
    assert_eq!(
        redecoded.available_actor_identifiers_blob,
        m.available_actor_identifiers_blob
    );
}
