//! Deterministic property-based fuzzing & exhaustive mapping invariant tests for
//! `beichen-bedrock`.
//!
//! Uses a seeded `SplitMix64` PRNG with zero external fuzzing crates so every CI run
//! is 100% deterministic and offline-compatible.

use std::path::PathBuf;

use beichen_bedrock::bridge::java_slot_to_bedrock;
use beichen_bedrock::bridge::recipes::{build_core_survival_recipes, build_vanilla_recipe_book};
use beichen_bedrock::bridge::tables::{
    is_vanilla_trim_material, is_vanilla_trim_pattern, java_banner_pattern_to_bedrock_code,
    java_potion_id_to_bedrock_aux, java_potion_name_to_bedrock_aux, VANILLA_TRIM_MATERIALS,
    VANILLA_TRIM_PATTERNS,
};
use beichen_bedrock::mapping::BedrockMappings;
use beichen_bedrock::proto::batch::decode_batch_with_cipher;
use beichen_bedrock::proto::codec::{BedrockCodec, PROTOCOL_2225, PROTOCOL_2259, PROTOCOL_944};
use beichen_bedrock::proto::io::{BedrockBlockPos, BedrockWriter};
use beichen_bedrock::proto::packets::{
    decode_client_movement_prediction_sync, decode_emote, decode_item_stack_request,
    decode_lectern_update, decode_modal_form_response, decode_packet_violation_warning,
    decode_position_tracking_db_client_request, encode_emote, encode_item_stack_request,
    encode_modal_form_response, encode_trim_data, BedrockEmote, ItemStackRequestAction,
    ItemStackRequestEntry, ModalFormResponseData, StackRequestSlotInfo, PKT_CRAFTING_DATA,
    PKT_TRIM_DATA,
};
use beichen_bedrock::proto::spec::{
    CanonicalActorEvent, CanonicalContainerEnum, CanonicalPacketId, EnumMap, ProtocolSpec,
    SPEC_2225, SPEC_944, SUPPORTED_SPECS,
};
use mc_data::block::{block_count, Block, BlockState};
use mc_data::item::Item;
use mc_protocol::item::{
    comp as item_comp, ArmorTrim, DataComponent, DataComponentPatch, Filterable, FireworkExplosion,
    Fireworks, InlineTrim, ItemStack, ItemStackTemplate, PotionContents, RegistryHolder, Slot,
    TrimMaterialValue, TrimPatternValue, WrittenBookContent,
};
use mc_protocol::text::Text;
use mc_protocol::Identifier;

/// Deterministic 64-bit SplitMix64 PRNG for reproducible property-based fuzzing.
#[derive(Debug, Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        let mut i = 0;
        while i < dst.len() {
            let chunk = self.next_u64().to_le_bytes();
            let take = (dst.len() - i).min(8);
            dst[i..i + take].copy_from_slice(&chunk[..take]);
            i += take;
        }
    }
}

fn workspace_data_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("vanilla-data")
}

fn make_inline_trim(pattern_ns: &str, pattern_id: &str, mat_ns: &str, mat_id: &str) -> ArmorTrim {
    ArmorTrim {
        material: RegistryHolder { holder_id: 0 },
        pattern: RegistryHolder { holder_id: 0 },
        inline: Some(Box::new(InlineTrim {
            material: Some(TrimMaterialValue {
                palette_id: Identifier::new(mat_ns, mat_id),
                description: Text::literal(mat_id),
            }),
            pattern: Some(TrimPatternValue {
                asset_id: Identifier::new(pattern_ns, pattern_id),
                description: Text::literal(pattern_id),
                decal: false,
            }),
        })),
    }
}

fn count_subslice(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn protocol_specs_and_enum_maps_are_strictly_bijective_and_roundtrip() {
    assert!(SUPPORTED_SPECS.len() >= 3);
    assert_eq!(ProtocolSpec::latest().protocol, PROTOCOL_2259);
    assert_eq!(SPEC_2225.protocol, PROTOCOL_2225);
    assert_eq!(SPEC_944.protocol, PROTOCOL_944);

    // Negative bijectivity checks on synthetic maps.
    let bad_dup_key: EnumMap<u8, u16> = EnumMap(&[(1, 100), (1, 101)]);
    assert!(bad_dup_key.validate_bijective().is_err());
    let bad_dup_wire: EnumMap<u8, u16> = EnumMap(&[(1, 100), (2, 100)]);
    assert!(bad_dup_wire.validate_bijective().is_err());

    for &spec in SUPPORTED_SPECS {
        assert!(
            spec.min_protocol <= spec.protocol && spec.protocol <= spec.max_protocol,
            "spec protocol {} outside [{}, {}]",
            spec.protocol,
            spec.min_protocol,
            spec.max_protocol
        );
        assert!(!spec.default_game_version.is_empty());
        assert!(spec.mapping_archive_filename.ends_with(".bin.zlib"));

        // 1. Validate strict bijectivity of every EnumMap.
        spec.actor_events
            .validate_bijective()
            .unwrap_or_else(|e| panic!("proto {} actor_events not bijective: {e}", spec.protocol));
        spec.container_enums.validate_bijective().unwrap_or_else(|e| {
            panic!("proto {} container_enums not bijective: {e}", spec.protocol)
        });
        spec.level_events
            .validate_bijective()
            .unwrap_or_else(|e| panic!("proto {} level_events not bijective: {e}", spec.protocol));
        spec.packet_ids
            .validate_bijective()
            .unwrap_or_else(|e| panic!("proto {} packet_ids not bijective: {e}", spec.protocol));

        // 2. Roundtrip every mapped (canonical, wire) pair in both directions.
        assert!(!spec.actor_events.is_empty());
        for &(k, w) in spec.actor_events.entries() {
            assert_eq!(spec.actor_events.to_wire(k), Some(w));
            assert_eq!(spec.actor_events.from_wire(w), Some(k));
        }
        assert!(!spec.container_enums.is_empty());
        for &(k, w) in spec.container_enums.entries() {
            assert_eq!(spec.container_enums.to_wire(k), Some(w));
            assert_eq!(spec.container_enums.from_wire(w), Some(k));
        }
        assert!(!spec.level_events.is_empty());
        for &(k, w) in spec.level_events.entries() {
            assert_eq!(spec.level_events.to_wire(k), Some(w));
            assert_eq!(spec.level_events.from_wire(w), Some(k));
        }
        assert!(!spec.packet_ids.is_empty());
        for &(k, w) in spec.packet_ids.entries() {
            assert_eq!(spec.packet_ids.to_wire(k), Some(w));
            assert_eq!(spec.packet_ids.from_wire(w), Some(k));
        }

        // 3. Verify `ProtocolSpec::for_protocol` and `BedrockCodec::for_protocol` agree.
        let resolved = ProtocolSpec::for_protocol(spec.protocol).expect("resolve spec");
        assert_eq!(resolved.protocol, spec.protocol);

        let codec = BedrockCodec::for_protocol(spec.protocol).expect("resolve codec");
        assert_eq!(codec.spec().protocol, spec.protocol);
        assert_eq!(codec.spec().default_game_version, spec.default_game_version);
        assert_eq!(codec.spec().signed_block_pos, spec.signed_block_pos);
        assert_eq!(
            codec.spec().actor_event_fire_at_pos,
            spec.actor_event_fire_at_pos
        );
        assert_eq!(
            codec.spec().lectern_has_drop_book,
            spec.lectern_has_drop_book
        );

        // 4. Canonical actor events encode cleanly through the codec for every supported entry.
        let expected_actor_pkt = spec
            .packet_ids
            .to_wire(CanonicalPacketId::ActorEvent)
            .expect("ActorEvent packet id");
        for &(ev, _) in spec.actor_events.entries() {
            let pkt = codec
                .encode_canonical_actor_event(42, ev, 0)
                .expect("canonical actor event encodes");
            assert_eq!(pkt.id, expected_actor_pkt);
            assert!(!pkt.body.is_empty());
        }
    }

    // Verify known rolling protocol shifts between SPEC_944 and SPEC_2225.
    assert_eq!(
        SPEC_944
            .container_enums
            .to_wire(CanonicalContainerEnum::Hotbar),
        Some(27)
    );
    assert_eq!(
        SPEC_2225
            .container_enums
            .to_wire(CanonicalContainerEnum::Hotbar),
        Some(28)
    );
    assert_eq!(
        SPEC_2225
            .container_enums
            .to_wire(CanonicalContainerEnum::Dynamic),
        Some(63)
    );
    assert_eq!(
        SPEC_2225
            .actor_events
            .to_wire(CanonicalActorEvent::HurtWithoutReceivingDamage),
        Some(81)
    );
    assert_eq!(
        SPEC_944
            .actor_events
            .to_wire(CanonicalActorEvent::HurtWithoutReceivingDamage),
        None
    );
}

#[test]
fn exhaustive_264_item_block_recipe_and_trim_mapping_sweep() {
    let data_dir = workspace_data_dir();
    if data_dir.is_dir() {
        mc_data::set_data_dir(&data_dir);
    }

    let maps = BedrockMappings::load_for_protocol(&data_dir, PROTOCOL_2225)
        .unwrap_or_else(|_| BedrockMappings::build_fallback());

    let mut rng = SplitMix64::new(0xB31C_4E11_2640_2225);

    let potion_count = mc_data::registry::registry_table("minecraft:potion")
        .map(|t| t.entries_by_id.len())
        .unwrap_or(0);
    let banner_pattern_table = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:banner_pattern");
    let banner_pattern_count = banner_pattern_table.map(|t| t.entries.len()).unwrap_or(0);
    let arrow_item = Item::from_name("minecraft:arrow").unwrap_or(Item(1));

    // 1. Exhaustive sweep over EVERY Java 26.4 item with randomized component patches.
    let total_items = Item::count();
    assert!(total_items > 1000, "expected full 26.4 item registry, got {total_items}");

    for raw_id in 0..total_items {
        let item = Item(raw_id as u16);
        let mut patch = DataComponentPatch::default();

        if raw_id > 0 {
            if rng.next_bool() {
                patch.set(
                    item_comp::CUSTOM_NAME,
                    DataComponent::Component(Box::new(Text::literal(format!("Item #{raw_id}")))),
                );
            }
            if rng.next_usize(3) == 0 {
                patch.set(
                    item_comp::LORE,
                    DataComponent::Lore(vec![
                        Text::literal("Line A"),
                        Text::literal(format!("Tag {}", rng.next_u32() % 1000)),
                    ]),
                );
            }
            if rng.next_usize(4) == 0 {
                patch.set(
                    item_comp::DAMAGE,
                    DataComponent::Int((rng.next_u32() % 200) as i32),
                );
            }
            if rng.next_usize(4) == 0 {
                patch.set(
                    item_comp::REPAIR_COST,
                    DataComponent::Int((rng.next_u32() % 40) as i32),
                );
            }
            if rng.next_usize(4) == 0 {
                let eid = (rng.next_u32() % 43) as i32;
                let lvl = ((rng.next_u32() % 5) + 1) as i32;
                patch.set(item_comp::ENCHANTMENTS, DataComponent::Enchantments(vec![(eid, lvl)]));
            }
            if rng.next_usize(5) == 0 {
                let rgb = (rng.next_u32() & 0x00FF_FFFF) as i32;
                patch.set(item_comp::DYED_COLOR, DataComponent::DyedColor(rgb));
            }
            if potion_count > 0 && rng.next_usize(6) == 0 {
                let pid = rng.next_usize(potion_count) as i32;
                patch.set(
                    item_comp::POTION_CONTENTS,
                    DataComponent::PotionContents(PotionContents {
                        potion: Some(pid),
                        custom_color: None,
                        custom_effects: Vec::new(),
                        custom_name: None,
                    }),
                );
            }
            if rng.next_usize(5) == 0 {
                let trim = if rng.next_bool() {
                    let pat = VANILLA_TRIM_PATTERNS[rng.next_usize(VANILLA_TRIM_PATTERNS.len())];
                    let mat = VANILLA_TRIM_MATERIALS[rng.next_usize(VANILLA_TRIM_MATERIALS.len())];
                    make_inline_trim("minecraft", pat.pattern_id, "minecraft", mat.material_id)
                } else {
                    make_inline_trim("custom", "nonvanilla_pat", "custom", "nonvanilla_mat")
                };
                patch.set(item_comp::TRIM, DataComponent::ArmorTrim(trim));
            }
            if banner_pattern_count > 0 && rng.next_usize(6) == 0 {
                let layer_cnt = 7 + rng.next_usize(5); // >6 layers to verify cap
                let mut layers = Vec::with_capacity(layer_cnt);
                for _ in 0..layer_cnt {
                    layers.push((
                        rng.next_usize(banner_pattern_count) as i32,
                        (rng.next_u32() % 16) as i32,
                    ));
                }
                patch.set(item_comp::BANNER_PATTERNS, DataComponent::BannerPatterns(layers));
            }
            if rng.next_usize(7) == 0 {
                patch.set(
                    item_comp::WRITTEN_BOOK_CONTENT,
                    DataComponent::WrittenBookContent(WrittenBookContent {
                        title: Filterable::raw("Chronicle".to_string()),
                        author: "Archivist".to_string(),
                        generation: (rng.next_u32() % 4) as i32,
                        pages: vec![
                            Filterable::raw(Text::literal("Page 1")),
                            Filterable::raw(Text::literal("Page 2")),
                        ],
                        resolved: true,
                    }),
                );
            }
            if rng.next_usize(7) == 0 {
                patch.set(
                    item_comp::FIREWORKS,
                    DataComponent::Fireworks(Fireworks {
                        flight_duration: ((rng.next_u32() % 3) + 1) as i32,
                        explosions: vec![FireworkExplosion {
                            shape: (rng.next_u32() % 5) as i32,
                            colors: vec![0xFF0000, 0x00FF00],
                            fade_colors: vec![0x0000FF],
                            has_trail: rng.next_bool(),
                            has_twinkle: rng.next_bool(),
                        }],
                    }),
                );
            }
            if item.name() == "minecraft:crossbow" || rng.next_usize(11) == 0 {
                patch.set(
                    item_comp::CHARGED_PROJECTILES,
                    DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
                        item: i32::from(arrow_item.0),
                        count: 1,
                        patch: DataComponentPatch::default(),
                    }]),
                );
            }
        }

        let slot = Slot(Some(ItemStack {
            item,
            count: ((rng.next_u32() % 64) + 1) as i32,
            patch,
        }));
        let out = java_slot_to_bedrock(&slot, &maps);
        if raw_id == 0 {
            assert_eq!(out.network_id, 0);
        } else {
            assert!(out.count >= 1 && out.count <= 255);
        }
    }

    // 1b. Explicitly assert banner layers >6 are capped to 6 in Bedrock NBT.
    if banner_pattern_count > 0 {
        let banner_item = Item::from_name("minecraft:white_banner").expect("white_banner");
        let mut layers = Vec::new();
        for i in 0..10 {
            layers.push(((i % banner_pattern_count) as i32, (i % 16) as i32));
        }
        let mut patch = DataComponentPatch::default();
        patch.set(item_comp::BANNER_PATTERNS, DataComponent::BannerPatterns(layers));
        let slot = Slot(Some(ItemStack {
            item: banner_item,
            count: 1,
            patch,
        }));
        let out = java_slot_to_bedrock(&slot, &maps);
        // Disk LE-NBT TAG_String key "Pattern" appears once per emitted banner layer.
        let pattern_key = [8u8, 7, 0, b'P', b'a', b't', b't', b'e', b'r', b'n'];
        assert_eq!(
            count_subslice(&out.extra_data, &pattern_key),
            6,
            "Bedrock banner NBT must cap >6 layers strictly to 6"
        );
    }

    // 1c. Explicitly assert written books emit `"photoname": ""` for every page.
    {
        let book_item = Item::from_name("minecraft:written_book").expect("written_book");
        let mut patch = DataComponentPatch::default();
        patch.set(
            item_comp::WRITTEN_BOOK_CONTENT,
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("Manual".to_string()),
                author: "Author".to_string(),
                generation: 0,
                pages: vec![
                    Filterable::raw(Text::literal("One")),
                    Filterable::raw(Text::literal("Two")),
                    Filterable::raw(Text::literal("Three")),
                ],
                resolved: true,
            }),
        );
        let slot = Slot(Some(ItemStack {
            item: book_item,
            count: 1,
            patch,
        }));
        let out = java_slot_to_bedrock(&slot, &maps);
        // Disk LE-NBT TAG_String("photoname") with empty u16_le string length 0.
        let empty_photoname = [
            8u8, 9, 0, b'p', b'h', b'o', b't', b'o', b'n', b'a', b'm', b'e', 0, 0,
        ];
        assert_eq!(
            count_subslice(&out.extra_data, &empty_photoname),
            3,
            "written book must emit empty photoname string on every page"
        );
    }

    // 2. Exhaustive sweep over EVERY 26.4 block and every block state.
    let total_blocks = block_count();
    assert!(total_blocks > 800, "expected full 26.4 block registry, got {total_blocks}");
    let mut visited_states = 0usize;
    for raw_b in 0..total_blocks {
        let block = Block(raw_b as u16);
        let def = block.default_state();
        let (def_rid, _) = maps.java_block_state_to_bedrock_full(i32::from(def.0));
        if block.name() == "minecraft:air" {
            assert_eq!(def_rid, maps.air_runtime_id);
        }
        for raw_s in block.states() {
            let state = BlockState(raw_s);
            let _ = maps.java_block_state_to_bedrock_full(i32::from(state.0));
            visited_states += 1;
        }
    }
    assert!(visited_states > 20_000, "expected >20k block states, got {visited_states}");

    // 3. Exhaustive sweep over EVERY 26.4 potion.
    if let Some(potion_table) = mc_data::registry::registry_table("minecraft:potion") {
        assert!(!potion_table.entries_by_id.is_empty());
        for (id, &name) in potion_table.entries_by_id.iter().enumerate() {
            let aux = java_potion_name_to_bedrock_aux(name)
                .unwrap_or_else(|| panic!("unmapped Java 26.4 potion {name}"));
            assert!(aux <= 46, "potion {name} mapped to out-of-range BDS aux {aux}");
            assert_eq!(java_potion_id_to_bedrock_aux(id as i32), aux);
        }
    }

    // 4. Exhaustive sweep over EVERY 26.4 banner pattern.
    if let Some(bp_table) = banner_pattern_table {
        assert!(!bp_table.entries.is_empty());
        for &name in bp_table.entries {
            let code = java_banner_pattern_to_bedrock_code(name)
                .unwrap_or_else(|| panic!("unmapped Java 26.4 banner pattern {name}"));
            assert!(!code.is_empty());
        }
    }

    // 5. Core block-backed items must have non-zero block_runtime_id when live archive is loaded.
    if maps.loaded_from_archive {
        for name in [
            "minecraft:stone",
            "minecraft:oak_planks",
            "minecraft:crafting_table",
            "minecraft:chest",
            "minecraft:furnace",
            "minecraft:torch",
            "minecraft:oak_stairs",
            "minecraft:oak_log",
            "minecraft:dirt",
            "minecraft:cobblestone",
        ] {
            let item = Item::from_name(name).unwrap_or_else(|| panic!("missing item {name}"));
            let entry = maps
                .java_item_entry(i32::from(item.0))
                .unwrap_or_else(|| panic!("missing Bedrock mapping for {name}"));
            assert_ne!(
                entry.block_runtime_id, 0,
                "live archive block-backed item {name} must have non-zero block_runtime_id"
            );
            let stack = java_slot_to_bedrock(
                &Slot(Some(ItemStack {
                    item,
                    count: 1,
                    patch: DataComponentPatch::default(),
                })),
                &maps,
            );
            assert_ne!(
                stack.block_runtime_id, 0,
                "java_slot_to_bedrock({name}) lost non-zero block_runtime_id"
            );
        }
    }

    // 6. Projected survival recipe book encodes cleanly with zero empty outputs.
    let core_book = build_core_survival_recipes(&maps);
    assert!(core_book.total_recipes() > 0);
    for r in &core_book.shaped {
        assert!(!r.outputs.is_empty());
        assert!(r.outputs.iter().all(|o| o.network_id != 0 && o.count > 0));
    }
    for r in &core_book.shapeless {
        assert!(!r.outputs.is_empty());
        assert!(r.outputs.iter().all(|o| o.network_id != 0 && o.count > 0));
    }
    let core_pkt = core_book.encode_v2225_with_shield_id(true, maps.shield_network_id());
    assert_eq!(core_pkt.id, PKT_CRAFTING_DATA);
    assert!(!core_pkt.body.is_empty());

    let vanilla_book = build_vanilla_recipe_book(&maps);
    if vanilla_book.total_recipes() > 0 {
        let vanilla_pkt = vanilla_book.encode_v2225_with_shield_id(true, maps.shield_network_id());
        assert_eq!(vanilla_pkt.id, PKT_CRAFTING_DATA);
        assert!(!vanilla_pkt.body.is_empty());
    }

    // 7. TrimData encoding + vanilla trim whitelist + 500 randomized custom trim strippings.
    let trim_pkt = encode_trim_data(VANILLA_TRIM_PATTERNS, VANILLA_TRIM_MATERIALS);
    assert_eq!(trim_pkt.id, PKT_TRIM_DATA);
    assert!(!trim_pkt.body.is_empty());

    let chestplate = Item::from_name("minecraft:diamond_chestplate").expect("diamond_chestplate");
    let trim_key = [10u8, 4, 0, b'T', b'r', b'i', b'm'];

    for pat in VANILLA_TRIM_PATTERNS {
        assert!(is_vanilla_trim_pattern(pat.pattern_id));
        for mat in VANILLA_TRIM_MATERIALS {
            assert!(is_vanilla_trim_material(mat.material_id));
            let mut patch = DataComponentPatch::default();
            patch.set(
                item_comp::TRIM,
                DataComponent::ArmorTrim(make_inline_trim(
                    "minecraft",
                    pat.pattern_id,
                    "minecraft",
                    mat.material_id,
                )),
            );
            let out = java_slot_to_bedrock(
                &Slot(Some(ItemStack {
                    item: chestplate,
                    count: 1,
                    patch,
                })),
                &maps,
            );
            assert_eq!(
                count_subslice(&out.extra_data, &trim_key),
                1,
                "vanilla trim ({}, {}) must emit Bedrock Trim compound",
                pat.pattern_id,
                mat.material_id
            );
        }
    }

    for i in 0..500usize {
        let custom_pat = format!("custom_pattern_{}_{:x}", i, rng.next_u32());
        let custom_mat = format!("custom_material_{}_{:x}", i, rng.next_u32());
        assert!(!is_vanilla_trim_pattern(&custom_pat));
        assert!(!is_vanilla_trim_material(&custom_mat));

        let trim = match i % 3 {
            // Custom pattern + vanilla material
            0 => {
                let mat = VANILLA_TRIM_MATERIALS[rng.next_usize(VANILLA_TRIM_MATERIALS.len())];
                make_inline_trim("datapack", &custom_pat, "minecraft", mat.material_id)
            }
            // Vanilla pattern + custom material
            1 => {
                let pat = VANILLA_TRIM_PATTERNS[rng.next_usize(VANILLA_TRIM_PATTERNS.len())];
                make_inline_trim("minecraft", pat.pattern_id, "datapack", &custom_mat)
            }
            // Both custom (even under minecraft: namespace)
            _ => make_inline_trim("minecraft", &custom_pat, "minecraft", &custom_mat),
        };
        let mut patch = DataComponentPatch::default();
        patch.set(item_comp::TRIM, DataComponent::ArmorTrim(trim));
        let out = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: chestplate,
                count: 1,
                patch,
            })),
            &maps,
        );
        assert_eq!(
            count_subslice(&out.extra_data, &trim_key),
            0,
            "non-vanilla trim case {i} MUST be stripped (PS5-safe whitelist)"
        );
    }
}

#[test]
fn fuzz_packet_decoders_never_panic_on_arbitrary_bytes() {
    let codec_2225 = BedrockCodec::for_protocol(PROTOCOL_2225).expect("v2225 codec");
    let codec_944 = BedrockCodec::for_protocol(PROTOCOL_944).expect("v944 codec");

    // Seed corpus of valid encoded packets to mutate alongside purely random inputs.
    let valid_isr = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 1,
        actions: vec![ItemStackRequestAction::Take {
            count: 4,
            source: StackRequestSlotInfo {
                container_id: 28,
                dynamic_id: None,
                slot: 0,
                stack_network_id: 7,
            },
            destination: StackRequestSlotInfo {
                container_id: 59,
                dynamic_id: None,
                slot: 0,
                stack_network_id: 0,
            },
        }],
        filter_strings: vec!["ok".to_string()],
        filter_cause: 0,
    }])
    .body;

    let valid_emote = encode_emote(&BedrockEmote {
        entity_runtime_id: 9,
        emote_id: "00000000-0000-0000-0000-000000000001".to_string(),
        emote_length: 20,
        xuid: "123456".to_string(),
        platform_id: String::new(),
        flags: 1,
    })
    .body;

    let mut valid_lectern = BedrockWriter::with_capacity(16);
    valid_lectern.write_u8(2);
    valid_lectern.write_u8(10);
    valid_lectern.write_s_block_pos(BedrockBlockPos::new(1, 64, -3));
    valid_lectern.write_bool(true);
    let valid_lectern = valid_lectern.into_bytes();

    let valid_form = encode_modal_form_response(&ModalFormResponseData {
        form_id: 5,
        response_json: Some("0".to_string()),
        cancel_reason: None,
    })
    .body;

    let corpus: &[&[u8]] = &[
        &[],
        &[0xFF; 64],
        &[0x80; 64],
        // Snappy length bomb prefix (2 GiB declared)
        &[0xFE, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x07],
        // Raw deflate garbage batch
        &[0xFE, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF],
        // Uncompressed batch with absurd varint length
        &[0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F],
        &valid_isr,
        &valid_emote,
        &valid_lectern,
        &valid_form,
    ];

    let mut rng = SplitMix64::new(0xF022_DECA_DE50_2000);
    let mut buf = Vec::with_capacity(512);

    for iter in 0..2000usize {
        buf.clear();
        if iter < corpus.len() {
            buf.extend_from_slice(corpus[iter]);
        } else if iter % 3 == 0 {
            // Mutate a corpus sample (truncate, extend, and flip random bits).
            let base = corpus[rng.next_usize(corpus.len())];
            buf.extend_from_slice(base);
            if !buf.is_empty() && rng.next_bool() {
                let new_len = rng.next_usize(buf.len() + 1);
                buf.truncate(new_len);
            }
            let extra = rng.next_usize(32);
            let old_len = buf.len();
            buf.resize(old_len + extra, 0);
            rng.fill_bytes(&mut buf[old_len..]);
            let flips = 1 + rng.next_usize(6);
            for _ in 0..flips {
                if !buf.is_empty() {
                    let idx = rng.next_usize(buf.len());
                    buf[idx] ^= 1u8 << (rng.next_u32() % 8);
                }
            }
        } else {
            // Pure pseudorandom bytes of length 0..=512, with occasional 0xFE batch prefix.
            let len = rng.next_usize(513);
            buf.resize(len, 0);
            rng.fill_bytes(&mut buf);
            if len >= 2 && iter % 5 == 0 {
                buf[0] = 0xFE;
                buf[1] = match iter % 15 {
                    0 => 0x00, // Zlib
                    5 => 0x01, // Snappy
                    _ => 0xFF, // Uncompressed
                };
            }
        }

        if let Ok(reqs) = decode_item_stack_request(&buf) {
            assert!(reqs.len() <= 64, "unbounded ItemStackRequest list: {}", reqs.len());
        }
        if let Ok(emote) = decode_emote(&buf) {
            assert!(emote.emote_id.len() <= 256);
            assert!(emote.xuid.len() <= 64);
            assert!(emote.platform_id.len() <= 128);
        }
        let _ = decode_lectern_update(&buf);
        let _ = codec_2225.decode_lectern_update(&buf);
        let _ = codec_944.decode_lectern_update(&buf);
        let _ = decode_position_tracking_db_client_request(&buf);
        let _ = decode_client_movement_prediction_sync(&buf);
        if let Ok(form) = decode_modal_form_response(&buf) {
            if let Some(json) = form.response_json {
                assert!(json.len() <= 65_536);
            }
        }
        if let Ok(pvw) = decode_packet_violation_warning(&buf) {
            assert!(pvw.context.len() <= 4096);
        }
        if let Ok(pkts) = decode_batch_with_cipher(&buf, false, None) {
            assert!(pkts.len() <= 4096, "unbounded batch packet count");
        }
        if let Ok(pkts) = decode_batch_with_cipher(&buf, true, None) {
            assert!(pkts.len() <= 4096, "unbounded compressed batch packet count");
        }
    }
}
