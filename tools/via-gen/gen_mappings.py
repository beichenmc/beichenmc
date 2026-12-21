#!/usr/bin/env python3
"""
Generate runtime multi-version mapping archive `vanilla-data/via/mappings.bin.zlib`
(and optionally `crates/beichen-via/src/generated.rs`) locally from official Mojang
server JAR `--reports --server` outputs for protocols 763 (1.20) ..= 779 (26.4.1).

Minecraft EULA Notice:
  The generated `mappings.bin.zlib` archive contains Mojang-derived registry tables
  and MUST stay local (gitignored under `vanilla-data/via/mappings.bin.zlib` — never
  commit it to git). Acceptance of the Minecraft EULA (https://aka.ms/MinecraftEULA)
  is required via `--accept-eula`, `BEICHEN_ACCEPT_EULA=1`, or `eula=true` in `eula.txt`.

Usage:
    python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib
"""

from __future__ import annotations

import argparse
import json
import os
import re
import struct
import zlib
from pathlib import Path
from typing import Dict, List, Optional, Tuple

# Ordered protocol versions covered by `beichen-via` (17 versions: 763..=779).
# (rust_variant, proto_num, report_dir, display_name, pack_version, prismarine_ver_if_no_packets_json)
VERSIONS: List[Tuple[str, int, str, str, str, Optional[str]]] = [
    ("V1_20",    763, "1.20.1",    "1.20.1",    "1.20.1",    "1.20"),
    ("V1_20_2",  764, "1.20.2",    "1.20.2",    "1.20.2",    "1.20.2"),
    ("V1_20_3",  765, "1.20.4",    "1.20.4",    "1.20.4",    "1.20.3"),
    ("V1_20_5",  766, "1.20.6",    "1.20.6",    "1.20.6",    "1.20.5"),
    ("V1_21",    767, "1.21.1",    "1.21.1",    "1.21.1",    None),
    ("V1_21_2",  768, "1.21.3",    "1.21.3",    "1.21.3",    None),
    ("V1_21_4",  769, "1.21.4",    "1.21.4",    "1.21.4",    None),
    ("V1_21_5",  770, "1.21.5",    "1.21.5",    "1.21.5",    None),
    ("V1_21_6",  771, "1.21.6",    "1.21.6",    "1.21.6",    None),
    ("V1_21_7",  772, "1.21.8",    "1.21.8",    "1.21.8",    None),
    ("V1_21_9",  773, "1.21.10",   "1.21.10",   "1.21.10",   None),
    ("V1_21_11", 774, "1.21.11",   "1.21.11",   "1.21.11",   None),
    ("V26_1",    775, "26.1.2",    "26.1.2",    "26.1.2",    None),
    ("V26_2",    776, "26.2",      "26.2",      "26.2",      None),
    ("V26_3",    777, "26.3",      "26.3",      "26.3",      None),
    ("V26_4",    778, "26.4",      "26.4",      "26.4",      None),
    ("V26_4_1",  779, "26.4.1",    "26.4.1",    "26.4.1",    None),
]

STATIC_REGISTRIES: List[Tuple[str, str]] = [
    ("Block", "minecraft:block"),
    ("Item", "minecraft:item"),
    ("EntityType", "minecraft:entity_type"),
    ("SoundEvent", "minecraft:sound_event"),
    ("ParticleType", "minecraft:particle_type"),
    ("Menu", "minecraft:menu"),
    ("Attribute", "minecraft:attribute"),
    ("DataComponentType", "minecraft:data_component_type"),
    ("MobEffect", "minecraft:mob_effect"),
    ("BlockEntityType", "minecraft:block_entity_type"),
    ("CommandArgumentType", "minecraft:command_argument_type"),
    ("StatType", "minecraft:stat_type"),
    ("CustomStat", "minecraft:custom_stat"),
    ("Potion", "minecraft:potion"),
    ("SlotDisplay", "minecraft:slot_display"),
    ("RecipeDisplay", "minecraft:recipe_display"),
    ("ConsumeEffectType", "minecraft:consume_effect_type"),
    ("MapDecorationType", "minecraft:map_decoration_type"),
    ("Enchantment", "minecraft:enchantment"),
]

# Registries whose per-version ID <-> resource name tables are stored in `mappings.bin.zlib`.
NAMED_REGISTRIES: List[str] = [
    "minecraft:entity_type",
    "minecraft:particle_type",
    "minecraft:menu",
    "minecraft:attribute",
    "minecraft:data_component_type",
    "minecraft:block_entity_type",
    "minecraft:command_argument_type",
    "minecraft:slot_display",
    "minecraft:item",
    "minecraft:block",
    "minecraft:mob_effect",
    "minecraft:potion",
    "minecraft:enchantment",
]

# Exact synced registry order per protocol version.
SYNCED_REGISTRIES_BY_PROTO: Dict[int, List[str]] = {
    763: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:dimension_type",
        "minecraft:damage_type",
    ],
    764: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:dimension_type",
        "minecraft:damage_type",
    ],
    765: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:dimension_type",
        "minecraft:damage_type",
    ],
    766: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
    ],
    767: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
    ],
    768: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
    ],
    769: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
    ],
    770: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
    ],
    771: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
    ],
    772: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
    ],
    773: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
    ],
    774: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_variant",
        "minecraft:zombie_nautilus_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
        "minecraft:timeline",
    ],
    775: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:pig_sound_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cat_sound_variant",
        "minecraft:cow_sound_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_sound_variant",
        "minecraft:chicken_variant",
        "minecraft:zombie_nautilus_variant",
        "minecraft:painting_variant",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
        "minecraft:world_clock",
        "minecraft:timeline",
    ],
    776: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:pig_sound_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cat_sound_variant",
        "minecraft:cow_sound_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_sound_variant",
        "minecraft:chicken_variant",
        "minecraft:zombie_nautilus_variant",
        "minecraft:painting_variant",
        "minecraft:sulfur_cube_archetype",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
        "minecraft:world_clock",
        "minecraft:timeline",
    ],
    777: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:pig_sound_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cat_sound_variant",
        "minecraft:cow_sound_variant",
        "minecraft:cow_variant",
        "minecraft:chicken_sound_variant",
        "minecraft:chicken_variant",
        "minecraft:zombie_nautilus_variant",
        "minecraft:painting_variant",
        "minecraft:sulfur_cube_archetype",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
        "minecraft:world_clock",
        "minecraft:timeline",
        "minecraft:decorated_pot_pattern",
        "minecraft:block_transformer",
        "minecraft:worldgen/block_state_provider",
    ],
    778: [
        "minecraft:worldgen/biome",
        "minecraft:chat_type",
        "minecraft:trim_pattern",
        "minecraft:trim_material",
        "minecraft:wolf_variant",
        "minecraft:wolf_sound_variant",
        "minecraft:pig_variant",
        "minecraft:pig_sound_variant",
        "minecraft:frog_variant",
        "minecraft:cat_variant",
        "minecraft:cat_sound_variant",
        "minecraft:cow_variant",
        "minecraft:cow_sound_variant",
        "minecraft:chicken_variant",
        "minecraft:chicken_sound_variant",
        "minecraft:zombie_nautilus_variant",
        "minecraft:painting_variant",
        "minecraft:sulfur_cube_archetype",
        "minecraft:dimension_type",
        "minecraft:damage_type",
        "minecraft:banner_pattern",
        "minecraft:enchantment",
        "minecraft:jukebox_song",
        "minecraft:instrument",
        "minecraft:test_environment",
        "minecraft:test_instance",
        "minecraft:dialog",
        "minecraft:world_clock",
        "minecraft:timeline",
        "minecraft:decorated_pot_pattern",
        "minecraft:block_transformer",
        "minecraft:worldgen/block_state_provider",
        "minecraft:block_sound_set",
        "minecraft:dispense_behavior",
    ],
}
SYNCED_REGISTRIES_BY_PROTO[779] = list(SYNCED_REGISTRIES_BY_PROTO[778])

# Packet resource renames unified to a single canonical resource name across versions.
PACKET_RENAMES: Dict[Tuple[str, str, str], str] = {
    ("login", "clientbound", "minecraft:game_profile"): "minecraft:login_finished",
    ("play", "clientbound", "minecraft:set_carried_item"): "minecraft:set_held_slot",
}

# Explicit bidirectional registry renames (old_name -> new_name).
EXPLICIT_RENAMES: Dict[str, List[Tuple[str, str]]] = {
    "minecraft:block": [
        ("minecraft:grass", "minecraft:short_grass"),
        ("minecraft:chain", "minecraft:iron_chain"),
    ],
    "minecraft:item": [
        ("minecraft:grass", "minecraft:short_grass"),
        ("minecraft:scute", "minecraft:turtle_scute"),
        ("minecraft:chain", "minecraft:iron_chain"),
    ],
    "minecraft:entity_type": [
        ("minecraft:boat", "minecraft:oak_boat"),
        ("minecraft:chest_boat", "minecraft:oak_chest_boat"),
        ("minecraft:creaking_transient", "minecraft:creaking"),
    ],
    "minecraft:attribute": [
        ("minecraft:horse.jump_strength", "minecraft:generic.jump_strength"),
    ],
    "minecraft:particle_type": [
        ("minecraft:ambient_entity_effect", "minecraft:entity_effect"),
        ("minecraft:gust_dust", "minecraft:gust"),
        ("minecraft:gust_emitter", "minecraft:gust_emitter_large"),
    ],
    "minecraft:potion": [
        ("minecraft:empty", "minecraft:water"),
    ],
    "minecraft:command_argument_type": [
        ("minecraft:color", "minecraft:team_color"),
    ],
}

# Semantic downgrade fallbacks when a newer entry doesn't exist in an older version.
BLOCK_FALLBACK_RULES: List[Tuple[str, str]] = [
    # Pale oak -> birch equivalents
    ("pale_oak_", "birch_"),
    ("pale_hanging_moss", "vine"),
    ("pale_moss_carpet", "moss_carpet"),
    ("pale_moss_block", "moss_block"),
    ("creaking_heart", "oak_log"),
    ("open_eyeblossom", "orange_tulip"),
    ("closed_eyeblossom", "oxeye_daisy"),
    ("potted_open_eyeblossom", "potted_orange_tulip"),
    ("potted_closed_eyeblossom", "potted_oxeye_daisy"),
    ("potted_pale_oak_sapling", "potted_birch_sapling"),
    # 26.3 poplar wood set -> oak (before the generic `_shelf` fallback so
    # `poplar_shelf` becomes `oak_shelf` where 1.21.10+ has shelves)
    ("poplar_", "oak_"),
    # Resin -> orange/red terracotta / bricks
    ("resin_clump", "glow_lichen"),
    ("resin_brick_stairs", "brick_stairs"),
    ("resin_brick_slab", "brick_slab"),
    ("resin_brick_wall", "brick_wall"),
    ("resin_bricks", "bricks"),
    ("chiseled_resin_bricks", "chiseled_red_sandstone"),
    ("resin_block", "orange_terracotta"),
    # 1.20.3 / 1.20.5 / 1.21 trial chambers & copper/tuff
    ("crafter", "dropper"),
    ("trial_spawner", "spawner"),
    ("vault", "iron_block"),
    ("heavy_core", "iron_block"),
    ("tuff_brick_stairs", "stone_brick_stairs"),
    ("tuff_brick_slab", "stone_brick_slab"),
    ("tuff_brick_wall", "stone_brick_wall"),
    ("tuff_bricks", "stone_bricks"),
    ("chiseled_tuff_bricks", "chiseled_stone_bricks"),
    ("chiseled_tuff", "chiseled_stone_bricks"),
    ("polished_tuff_stairs", "polished_andesite_stairs"),
    ("polished_tuff_slab", "polished_andesite_slab"),
    ("polished_tuff_wall", "andesite_wall"),
    ("polished_tuff", "polished_andesite"),
    ("tuff_stairs", "andesite_stairs"),
    ("tuff_slab", "andesite_slab"),
    ("tuff_wall", "andesite_wall"),
    ("copper_door", "iron_door"),
    ("copper_trapdoor", "iron_trapdoor"),
    ("copper_grate", "copper_block"),
    ("copper_bulb", "redstone_lamp"),
    ("chiseled_copper", "cut_copper"),
    # 1.21.5+ flora & 1.21.9+ copper age & 26.x
    ("bush", "short_grass"),
    ("firefly_bush", "short_grass"),
    ("short_dry_grass", "dead_bush"),
    ("tall_dry_grass", "dead_bush"),
    ("cactus_flower", "pink_tulip"),
    ("leaf_litter", "pink_petals"),
    ("wildflowers", "pink_petals"),
    ("dried_ghast", "bone_block"),
    ("copper_chest", "chest"),
    ("copper_bars", "iron_bars"),
    ("copper_chain", "iron_chain"),
    ("copper_lantern", "lantern"),
    ("copper_torch", "torch"),
    ("copper_wall_torch", "wall_torch"),
    ("copper_golem_statue", "copper_block"),
    ("lightning_rod", "lightning_rod"),
    ("_shelf", "oak_planks"),
    ("golden_dandelion", "dandelion"),
    ("potted_golden_dandelion", "potted_dandelion"),
    ("straw_bed", "yellow_bed"),
    ("test_block", "structure_block"),
    ("test_instance_block", "structure_block"),
    # 26.2 cinnabar -> red sandstone family (every target exists in 1.20.1..=26.4)
    ("chiseled_cinnabar", "chiseled_red_sandstone"),
    ("cinnabar_brick_slab", "red_sandstone_slab"),
    ("cinnabar_brick_stairs", "red_sandstone_stairs"),
    ("cinnabar_brick_wall", "red_sandstone_wall"),
    ("cinnabar_bricks", "red_sandstone"),
    ("polished_cinnabar_slab", "smooth_red_sandstone_slab"),
    ("polished_cinnabar_stairs", "smooth_red_sandstone_stairs"),
    ("polished_cinnabar_wall", "red_sandstone_wall"),
    ("polished_cinnabar", "smooth_red_sandstone"),
    ("cinnabar_slab", "red_sandstone_slab"),
    ("cinnabar_stairs", "red_sandstone_stairs"),
    ("cinnabar_wall", "red_sandstone_wall"),
    ("cinnabar", "red_sandstone"),
    # 26.2 sulfur -> sandstone family (explicit shape rules before the generic fallback)
    ("potent_sulfur", "sandstone"),
    ("chiseled_sulfur", "chiseled_sandstone"),
    ("polished_sulfur_slab", "smooth_sandstone_slab"),
    ("polished_sulfur_stairs", "smooth_sandstone_stairs"),
    ("polished_sulfur_wall", "sandstone_wall"),
    ("polished_sulfur", "smooth_sandstone"),
    ("sulfur_brick_slab", "sandstone_slab"),
    ("sulfur_brick_stairs", "sandstone_stairs"),
    ("sulfur_brick_wall", "sandstone_wall"),
    ("sulfur_bricks", "sandstone"),
    ("sulfur_spike", "pointed_dripstone"),
    ("sulfur_slab", "sandstone_slab"),
    ("sulfur_stairs", "sandstone_stairs"),
    ("sulfur_wall", "sandstone_wall"),
    ("sulfur", "sandstone"),
    ("sulfur_", "sandstone"),
    # 26.3 wool/concrete stairs & slabs -> their colored wool/concrete block
    ("_wool_stairs", "_wool"),
    ("_wool_slab", "_wool"),
    ("_concrete_stairs", "_concrete"),
    ("_concrete_slab", "_concrete"),
    # 26.3 flora / cushion item / camp bedding
    ("red_shrub", "crimson_roots"),
    ("shelf_mushroom", "brown_mushroom"),
    ("_cushion", "_wool"),
    # 26.4 ice/calcite/snow/soulshale blocks (shape-preserving variants before full-cube fallbacks)
    ("snow_brick_slab", "quartz_slab"),
    ("snow_brick_stairs", "quartz_stairs"),
    ("snow_brick_wall", "diorite_wall"),
    ("snow_bricks", "snow_block"),
    ("packed_ice_brick_slab", "prismarine_brick_slab"),
    ("packed_ice_brick_stairs", "prismarine_brick_stairs"),
    ("packed_ice_brick_wall", "prismarine_wall"),
    ("packed_ice_bricks", "packed_ice"),
    ("chiseled_packed_ice", "packed_ice"),
    ("brittle_ice", "frosted_ice"),
    ("ice_crystal", "amethyst_cluster"),
    ("icicle", "pointed_dripstone"),
    ("calcite_pillar", "quartz_pillar"),
    ("polished_calcite_brick_slab", "polished_diorite_slab"),
    ("polished_calcite_brick_stairs", "polished_diorite_stairs"),
    ("polished_calcite_brick_wall", "diorite_wall"),
    ("polished_calcite_slab", "polished_diorite_slab"),
    ("polished_calcite_stairs", "polished_diorite_stairs"),
    ("polished_calcite_wall", "diorite_wall"),
    ("polished_calcite", "calcite"),
    ("calcite_slab", "diorite_slab"),
    ("calcite_stairs", "diorite_stairs"),
    ("calcite_wall", "diorite_wall"),
    ("calcite_", "calcite"),
    ("chiseled_soulshale", "soul_soil"),
]

ENTITY_DOWNGRADE_FALLBACKS: Dict[str, str] = {
    "minecraft:breeze": "minecraft:blaze",
    "minecraft:breeze_wind_charge": "minecraft:snowball",
    "minecraft:wind_charge": "minecraft:snowball",
    "minecraft:bogged": "minecraft:stray",
    "minecraft:armadillo": "minecraft:pig",
    "minecraft:ominous_item_spawner": "minecraft:armor_stand",
    "minecraft:creaking": "minecraft:iron_golem",
    "minecraft:creaking_transient": "minecraft:iron_golem",
    "minecraft:happy_ghast": "minecraft:ghast",
    "minecraft:copper_golem": "minecraft:iron_golem",
    "minecraft:mannequin": "minecraft:armor_stand",
    "minecraft:nautilus": "minecraft:squid",
    "minecraft:zombie_nautilus": "minecraft:squid",
    "minecraft:camel_husk": "minecraft:camel",
    "minecraft:parched": "minecraft:skeleton",
    "minecraft:sulfur_cube": "minecraft:slime",
    "minecraft:cushion": "minecraft:armor_stand",
    "minecraft:frostbite": "minecraft:stray",
    "minecraft:ice_ball": "minecraft:snowball",
    "minecraft:splash_potion": "minecraft:potion",
    "minecraft:lingering_potion": "minecraft:potion",
}


def snake_to_pascal(name: str) -> str:
    short = name.split(":", 1)[-1]
    parts = re.split(r"[/_.-]+", short)
    return "".join(p.capitalize() for p in parts if p)


def strip_attr_prefix(name: str) -> str:
    for p in ("minecraft:generic.", "minecraft:player.", "minecraft:zombie.", "minecraft:horse."):
        if name.startswith(p):
            return "minecraft:" + name[len(p):]
    return name


def load_prismarine_p2m(cache: Path) -> Dict[Tuple[str, str, str], str]:
    """Build verified Prismarine -> Mojang canonical packet name map from 1.21.1/1.21.3/1.21.4."""
    pdir = cache / "prismarine"
    p2m: Dict[Tuple[str, str, str], str] = {}
    for pv, mv in [("1.21.1", "1.21.1"), ("1.21.3", "1.21.3"), ("1.21.4", "1.21.4")]:
        pd = json.loads((pdir / f"{pv}.json").read_text())
        md = json.loads((cache / mv / "generated/reports/packets.json").read_text())
        for phase in ("login", "configuration", "play"):
            if phase not in md:
                continue
            for pdir_key, mdir_key in (("toClient", "clientbound"), ("toServer", "serverbound")):
                if mdir_key not in md[phase]:
                    continue
                pmap = pd[phase][pdir_key]["types"]["packet"][1][0]["type"][1]["mappings"]
                p_by_id = {int(k, 16): v for k, v in pmap.items()}
                for mname, info in md[phase][mdir_key].items():
                    pid = info["protocol_id"]
                    pname = p_by_id[pid]
                    canon = PACKET_RENAMES.get((phase, mdir_key, mname), mname)
                    p2m[(phase, mdir_key, pname)] = canon
    # Legacy 1.20 / 1.20.2 packets removed before 1.20.3
    p2m[("play", "clientbound", "named_entity_spawn")] = "minecraft:add_player"
    p2m[("play", "clientbound", "resource_pack_send")] = "minecraft:resource_pack"
    p2m[("play", "clientbound", "feature_flags")] = "minecraft:update_enabled_features"
    p2m[("configuration", "clientbound", "resource_pack_send")] = "minecraft:resource_pack"
    return p2m


def load_packets_for_version(
    cache: Path,
    rep_ver: str,
    prismarine_ver: Optional[str],
    p2m: Dict[Tuple[str, str, str], str],
) -> Dict[Tuple[str, str], Dict[str, int]]:
    """Return `{(phase, direction): {canonical_name: raw_id}}`."""
    pkt_path = cache / rep_ver / "generated/reports/packets.json"
    out: Dict[Tuple[str, str], Dict[str, int]] = {}
    if pkt_path.is_file():
        md = json.loads(pkt_path.read_text())
        for phase in ("login", "configuration", "play"):
            if phase not in md:
                continue
            for mdir in ("clientbound", "serverbound"):
                if mdir not in md[phase]:
                    continue
                tbl: Dict[str, int] = {}
                for mname, info in md[phase][mdir].items():
                    canon = PACKET_RENAMES.get((phase, mdir, mname), mname)
                    tbl[canon] = int(info["protocol_id"])
                out[(phase, mdir)] = tbl
        return out

    assert prismarine_ver is not None, f"Missing packets.json and prismarine fallback for {rep_ver}"
    pd = json.loads((cache / "prismarine" / f"{prismarine_ver}.json").read_text())
    for phase in ("login", "configuration", "play"):
        if phase not in pd:
            continue
        for pdir_key, mdir_key in (("toClient", "clientbound"), ("toServer", "serverbound")):
            if pdir_key not in pd[phase]:
                continue
            pmap = pd[phase][pdir_key]["types"]["packet"][1][0]["type"][1]["mappings"]
            tbl = {}
            for hex_id, pname in pmap.items():
                canon = p2m[(phase, mdir_key, pname)]
                tbl[canon] = int(hex_id, 16)
            out[(phase, mdir_key)] = tbl
    return out


def parse_blocks_json(path: Path) -> Tuple[List[Tuple[str, Tuple[Tuple[str, str], ...]]], Dict[str, Tuple[int, Dict[Tuple[Tuple[str, str], ...], int]]]]:
    """
    Returns:
      states_by_id: list indexed by block_state_id -> (block_name, sorted_props_tuple)
      by_block: block_name -> (default_state_id, {sorted_props_tuple: state_id})
    """
    data = json.loads(path.read_text())
    max_id = -1
    entries: List[Tuple[int, str, Tuple[Tuple[str, str], ...]]] = []
    by_block: Dict[str, Tuple[int, Dict[Tuple[Tuple[str, str], ...], int]]] = {}
    for bname, binfo in data.items():
        default_id = None
        pmap: Dict[Tuple[Tuple[str, str], ...], int] = {}
        for st in binfo["states"]:
            sid = int(st["id"])
            if sid > max_id:
                max_id = sid
            props = tuple(sorted((str(k), str(v)) for k, v in st.get("properties", {}).items()))
            entries.append((sid, bname, props))
            pmap[props] = sid
            if st.get("default"):
                default_id = sid
        if default_id is None:
            default_id = int(binfo["states"][0]["id"])
        by_block[bname] = (default_id, pmap)
    states_by_id: List[Tuple[str, Tuple[Tuple[str, str], ...]]] = [("minecraft:air", ())] * (max_id + 1)
    for sid, bname, props in entries:
        states_by_id[sid] = (bname, props)
    return states_by_id, by_block


def resolve_block_name(bname: str, dst_blocks: Dict[str, object], direction: str) -> str:
    if bname in dst_blocks:
        return bname
    # Explicit renames
    for old, new in EXPLICIT_RENAMES["minecraft:block"]:
        if direction == "up" and bname == old and new in dst_blocks:
            return new
        if direction == "down" and bname == new and old in dst_blocks:
            return old
    short = bname.removeprefix("minecraft:")
    # Strip weathering/waxed prefixes iteratively for copper blocks
    for pref in ("waxed_oxidized_", "waxed_weathered_", "waxed_exposed_", "waxed_", "oxidized_", "weathered_", "exposed_"):
        if short.startswith(pref):
            base = short[len(pref):]
            cand = f"minecraft:{base}"
            if cand in dst_blocks:
                return cand
            for pat, repl in BLOCK_FALLBACK_RULES:
                if pat in base:
                    c2 = "minecraft:" + base.replace(pat, repl)
                    if c2 in dst_blocks:
                        return c2
                    if f"minecraft:{repl}" in dst_blocks:
                        return f"minecraft:{repl}"
    # Pattern rules
    for pat, repl in BLOCK_FALLBACK_RULES:
        if pat in short:
            c1 = "minecraft:" + short.replace(pat, repl)
            if c1 in dst_blocks:
                return c1
            c2 = f"minecraft:{repl}"
            if c2 in dst_blocks:
                return c2
    # Suffix-based generic geometric fallback
    for suf, fb in (
        ("_stairs", "minecraft:stone_stairs"),
        ("_slab", "minecraft:stone_slab"),
        ("_wall", "minecraft:cobblestone_wall"),
        ("_fence_gate", "minecraft:oak_fence_gate"),
        ("_fence", "minecraft:oak_fence"),
        ("_door", "minecraft:oak_door"),
        ("_trapdoor", "minecraft:oak_trapdoor"),
        ("_button", "minecraft:oak_button"),
        ("_pressure_plate", "minecraft:oak_pressure_plate"),
        ("_hanging_sign", "minecraft:oak_hanging_sign"),
        ("_wall_sign", "minecraft:oak_wall_sign"),
        ("_sign", "minecraft:oak_sign"),
        ("_leaves", "minecraft:oak_leaves"),
        ("_log", "minecraft:oak_log"),
        ("_wood", "minecraft:oak_wood"),
        ("_planks", "minecraft:oak_planks"),
        ("_sapling", "minecraft:oak_sapling"),
        ("_carpet", "minecraft:moss_carpet"),
        ("_lantern", "minecraft:lantern"),
        ("_torch", "minecraft:torch"),
        ("_chest", "minecraft:chest"),
        ("_bars", "minecraft:iron_bars"),
        ("_chain", "minecraft:chain"),
        ("_grass", "minecraft:short_grass"),
    ):
        if short.endswith(suf) and fb in dst_blocks:
            return fb
    return "minecraft:stone" if "minecraft:stone" in dst_blocks else "minecraft:air"


def build_block_state_hop(
    src_states: List[Tuple[str, Tuple[Tuple[str, str], ...]]],
    dst_by_block: Dict[str, Tuple[int, Dict[Tuple[Tuple[str, str], ...], int]]],
    direction: str,
) -> List[int]:
    out: List[int] = []
    for bname, props in src_states:
        if bname == "minecraft:air":
            out.append(0)
            continue
        target_name = resolve_block_name(bname, dst_by_block, direction)
        default_id, pmap = dst_by_block[target_name]
        if props in pmap:
            out.append(pmap[props])
            continue
        if not props or not pmap:
            out.append(default_id)
            continue
        # Best property overlap match
        src_dict = dict(props)
        best_id = default_id
        best_score = -1
        for dprops, dsid in pmap.items():
            score = sum(1 for k, v in dprops if src_dict.get(k) == v)
            if score > best_score:
                best_score = score
                best_id = dsid
        out.append(best_id)
    return out


def resolve_registry_entry(
    reg_name: str,
    entry_name: str,
    dst_map: Dict[str, int],
    direction: str,
) -> int:
    if not dst_map:
        return -1
    if entry_name in dst_map:
        return dst_map[entry_name]

    # Explicit renames
    for old, new in EXPLICIT_RENAMES.get(reg_name, ()):
        if direction == "up" and entry_name == old and new in dst_map:
            return dst_map[new]
        if direction == "down" and entry_name == new and old in dst_map:
            return dst_map[old]

    # Attribute prefix strip/add (`minecraft:generic.x` <-> `minecraft:x`)
    if reg_name == "minecraft:attribute":
        stripped = strip_attr_prefix(entry_name)
        if stripped in dst_map:
            return dst_map[stripped]
        short = stripped.removeprefix("minecraft:")
        for pref in ("generic.", "player.", "zombie.", "horse."):
            cand = f"minecraft:{pref}{short}"
            if cand in dst_map:
                return dst_map[cand]
        return -1

    # Entity types: split boats & downgrade fallbacks
    if reg_name == "minecraft:entity_type":
        if entry_name.endswith("_chest_boat") or entry_name.endswith("_chest_raft"):
            if "minecraft:chest_boat" in dst_map:
                return dst_map["minecraft:chest_boat"]
            if "minecraft:oak_chest_boat" in dst_map:
                return dst_map["minecraft:oak_chest_boat"]
        if entry_name.endswith("_boat") or entry_name.endswith("_raft"):
            if "minecraft:boat" in dst_map:
                return dst_map["minecraft:boat"]
            if "minecraft:oak_boat" in dst_map:
                return dst_map["minecraft:oak_boat"]
        fb = ENTITY_DOWNGRADE_FALLBACKS.get(entry_name)
        if fb and fb in dst_map:
            return dst_map[fb]
        return dst_map.get("minecraft:pig", -1)

    # Blocks & Items: reuse block semantic fallbacks + common item fallbacks
    if reg_name in ("minecraft:block", "minecraft:item"):
        short = entry_name.removeprefix("minecraft:")
        if reg_name == "minecraft:item":
            # 26.3 explorer maps -> filled_map (never stone). `map` / `empty_map` /
            # `filled_map` already exist in every version and hit the early return above.
            if short.endswith("_map") and short not in ("map", "empty_map", "filled_map") \
                    and "minecraft:filled_map" in dst_map:
                return dst_map["minecraft:filled_map"]
            # 26.3 colored cushions are items only -> matching colored wool.
            if short.endswith("_cushion"):
                color = short[: -len("_cushion")]
                wool = f"minecraft:{color}_wool"
                if wool in dst_map:
                    return dst_map[wool]
            # 26.2 sulfur cube bucket / spawn egg are items, not sandstone blocks.
            if short == "sulfur_cube_bucket" and "minecraft:bucket" in dst_map:
                return dst_map["minecraft:bucket"]
            if short == "sulfur_cube_spawn_egg" and "minecraft:pig_spawn_egg" in dst_map:
                return dst_map["minecraft:pig_spawn_egg"]
            # Check exact-match item fallbacks before resolve_block_name so block
            # substring rules (e.g. ("copper_chest", "chest")) cannot override
            # equipment items like copper_chestplate.
            item_fallbacks = {
                "mace": "minecraft:iron_axe",
                "breeze_rod": "minecraft:blaze_rod",
                "wind_charge": "minecraft:snowball",
                "heavy_core": "minecraft:iron_block",
                "wolf_armor": "minecraft:leather_horse_armor",
                "armadillo_scute": "minecraft:scute",
                "trial_key": "minecraft:tripwire_hook",
                "ominous_trial_key": "minecraft:tripwire_hook",
                "ominous_bottle": "minecraft:glass_bottle",
                "resin_brick": "minecraft:brick",
                "resin_clump": "minecraft:honeycomb",
                "blue_egg": "minecraft:egg",
                "brown_egg": "minecraft:egg",
                "brittle_ice": "minecraft:packed_ice",
                "ice_ball": "minecraft:snowball",
                "frostbite_spawn_egg": "minecraft:stray_spawn_egg",
                "copper_helmet": "minecraft:iron_helmet",
                "copper_chestplate": "minecraft:iron_chestplate",
                "copper_leggings": "minecraft:iron_leggings",
                "copper_boots": "minecraft:iron_boots",
                "copper_sword": "minecraft:iron_sword",
                "copper_pickaxe": "minecraft:iron_pickaxe",
                "copper_axe": "minecraft:iron_axe",
                "copper_shovel": "minecraft:iron_shovel",
                "copper_hoe": "minecraft:iron_hoe",
                "copper_horse_armor": "minecraft:iron_horse_armor",
                "netherite_horse_armor": "minecraft:diamond_horse_armor",
                "copper_nugget": "minecraft:iron_nugget",
            }
            if short in item_fallbacks and item_fallbacks[short] in dst_map:
                return dst_map[item_fallbacks[short]]
        target = resolve_block_name(entry_name, dst_map, direction)
        if target in dst_map and target != "minecraft:stone":
            return dst_map[target]
        if reg_name == "minecraft:item":
            for suf, fb in (
                ("_spawn_egg", "minecraft:pig_spawn_egg"),
                ("_harness", "minecraft:saddle"),
                ("_spear", "minecraft:trident"),
                ("_nautilus_armor", "minecraft:iron_horse_armor"),
                ("_pottery_sherd", "minecraft:brick"),
                ("_smithing_template", "minecraft:paper"),
                ("_banner_pattern", "minecraft:paper"),
                ("_bundle", "minecraft:bundle"),
                ("_chest_boat", "minecraft:oak_chest_boat"),
                ("_boat", "minecraft:oak_boat"),
                ("music_disc_", "minecraft:music_disc_13"),
            ):
                if (short.endswith(suf) or short.startswith(suf)) and fb in dst_map:
                    return dst_map[fb]
            # Fallback to stone for unknown newer items so inventory slots stay visible
            return dst_map.get("minecraft:stone", 1)
        return dst_map.get(target, 1)

    # Particle fallbacks
    if reg_name == "minecraft:particle_type":
        if "gust" in entry_name and "minecraft:cloud" in dst_map:
            return dst_map["minecraft:cloud"]
        return dst_map.get("minecraft:cloud", 0)

    # Potion fallbacks
    if reg_name == "minecraft:potion":
        return dst_map.get("minecraft:water", 0)

    # Sound fallbacks (semantic family mapping; return -1 if no clean equivalent so runtime drops cleanly)
    if reg_name == "minecraft:sound_event":
        short = entry_name.removeprefix("minecraft:")
        candidates: List[str] = []

        # 1. Mob variant & baby mob sounds (26.1..=26.4 -> older)
        if short.startswith("entity."):
            parts = short.split(".", 2)
            if len(parts) == 3:
                _, mob, action = parts
                mob_fallbacks = {
                    "cow_moody": ("cow",),
                    "pig_big": ("pig",),
                    "pig_mini": ("pig",),
                    "chicken_picky": ("chicken",),
                    "cat_royal": ("cat",),
                    "frostbite": ("stray", "skeleton"),
                    "sulfur_cube": ("slime",),
                    "parched": ("skeleton",),
                    "camel_husk": ("camel",),
                    "nautilus": ("squid", "glow_squid"),
                    "zombie_nautilus": ("squid", "glow_squid"),
                    "baby_nautilus": ("nautilus", "squid", "glow_squid"),
                    "copper_golem": ("iron_golem",),
                    "happy_ghast": ("ghast",),
                    "ghastling": ("ghast",),
                }
                if mob in mob_fallbacks:
                    for fb_mob in mob_fallbacks[mob]:
                        candidates.append(f"minecraft:entity.{fb_mob}.{action}")
                if mob.startswith("baby_"):
                    base_mob = mob.removeprefix("baby_")
                    candidates.append(f"minecraft:entity.{base_mob}.{action}")
                    for fb_mob in mob_fallbacks.get(base_mob, ()):
                        candidates.append(f"minecraft:entity.{fb_mob}.{action}")
                if mob == "cushion":
                    cushion_map = {
                        "place": "minecraft:block.wool.place",
                        "break": "minecraft:block.wool.break",
                        "sit": "minecraft:block.wool.step",
                        "get_up": "minecraft:block.wool.step",
                    }
                    if action in cushion_map:
                        candidates.append(cushion_map[action])
                if mob == "parrot" and action.startswith("imitate."):
                    im_mob = action.removeprefix("imitate.")
                    for fb_mob in mob_fallbacks.get(im_mob, ()):
                        candidates.append(f"minecraft:entity.parrot.imitate.{fb_mob}")
                if short == "entity.zombie.converted_to_frostbite":
                    candidates.append("minecraft:entity.skeleton.converted_to_stray")

        # 2. Block sounds (ice -> glass, poplar -> azalea/grass, sulfur/calcite -> stone)
        elif short.startswith("block."):
            parts = short.split(".", 2)
            if len(parts) == 3:
                _, blk, action = parts
                if "ice" in blk:
                    glass_act = "hit" if action == "crack" else action
                    candidates.append(f"minecraft:block.glass.{glass_act}")
                elif "poplar_leaves" in blk:
                    candidates.append(f"minecraft:block.azalea_leaves.{action}")
                    candidates.append(f"minecraft:block.grass.{action}")
                elif "sulfur" in blk:
                    if "geyser" in action or "eruption" in action or "noxious" in action:
                        candidates.append("minecraft:block.lava.pop")
                        candidates.append("minecraft:block.bubble_column.upwards_ambient")
                    else:
                        candidates.append(f"minecraft:block.stone.{action}")
                elif "calcite" in blk:
                    candidates.append(f"minecraft:block.calcite.{action}")
                    candidates.append(f"minecraft:block.stone.{action}")
                elif "snow_brick" in blk:
                    candidates.append(f"minecraft:block.snow.{action}")
                    candidates.append(f"minecraft:block.stone.{action}")

        # 3. Item sounds (spear -> trident, newer armor equip -> iron/generic)
        elif short.startswith("item."):
            if short.startswith("item.spear"):
                if short.endswith(".hit"):
                    candidates.append("minecraft:item.trident.hit")
                elif ".lunge" in short:
                    candidates.append("minecraft:entity.player.attack.sweep")
                else:
                    candidates.append("minecraft:item.trident.throw")
            elif short in ("item.armor.equip_nautilus", "item.armor.equip_copper"):
                candidates.append("minecraft:item.armor.equip_iron")
            elif short.endswith(".unequip"):
                candidates.append("minecraft:item.armor.equip_generic")

        for cand in candidates:
            if cand in dst_map:
                return dst_map[cand]
        return -1

    # Data components, mob effects, block entities, command args, enchantments, map decorations, etc.:
    # return -1 so caller cleanly omits unsupported entries!
    return -1


def load_synced_registries(cache: Path, rep_ver: str, proto: int) -> List[Tuple[str, List[Tuple[str, str]]]]:
    """Load all synced registry entries for `rep_ver` in deterministic alphabetical key order."""
    base = cache / rep_ver / "generated/data/minecraft"
    result: List[Tuple[str, List[Tuple[str, str]]]] = []
    for reg_name in SYNCED_REGISTRIES_BY_PROTO[proto]:
        rel = reg_name.removeprefix("minecraft:")
        rdir = base / rel
        if not rdir.is_dir():
            raise FileNotFoundError(f"Missing synced registry dir {rdir} for {rep_ver}")
        entries: List[Tuple[str, str]] = []
        for jpath in sorted(rdir.rglob("*.json")):
            sub = jpath.relative_to(rdir).with_suffix("").as_posix()
            key = f"minecraft:{sub}"
            obj = json.loads(jpath.read_text())
            if reg_name == "minecraft:worldgen/biome":
                # Vanilla network biome codec omits server-only worldgen fields
                for srv_key in ("carvers", "features", "spawners", "spawn_costs"):
                    obj.pop(srv_key, None)
            compact = json.dumps(obj, separators=(",", ":"), sort_keys=True, ensure_ascii=False)
            entries.append((key, compact))
        result.append((reg_name, entries))
    return result


def write_u16(buf: bytearray, v: int) -> None:
    buf.extend(struct.pack("<H", v))


def write_i16(buf: bytearray, v: int) -> None:
    buf.extend(struct.pack("<h", v))


def write_u32(buf: bytearray, v: int) -> None:
    buf.extend(struct.pack("<I", v))


def write_str(buf: bytearray, s: str) -> None:
    b = s.encode("utf-8")
    write_u32(buf, len(b))
    buf.extend(b)


def generate_rust(
    packet_enums: List[Tuple[str, int, List[str]]],
) -> str:
    lines: List[str] = []
    lines.append("// @generated by tools/via-gen/gen_mappings.py — DO NOT EDIT BY HAND.")
    lines.append("// Source: official Mojang server.jar --reports for 1.20.1 (763) .. 26.4.1 (779).")
    lines.append("")
    lines.append("#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]")
    lines.append("#[repr(u8)]")
    lines.append("pub enum ProtocolVersion {")
    for idx, (var, _proto, _rep, _name, _pack, _pv) in enumerate(VERSIONS):
        lines.append(f"    {var} = {idx},")
    lines.append("}")
    lines.append("")
    lines.append("impl ProtocolVersion {")
    lines.append(f"    pub const COUNT: usize = {len(VERSIONS)};")
    lines.append("    pub const ALL: [ProtocolVersion; Self::COUNT] = [")
    for var, *_ in VERSIONS:
        lines.append(f"        Self::{var},")
    lines.append("    ];")
    lines.append(f"    pub const MIN: ProtocolVersion = Self::{VERSIONS[0][0]};")
    lines.append(f"    pub const MAX: ProtocolVersion = Self::{VERSIONS[-1][0]};")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn from_protocol(proto: i32) -> Option<Self> {")
    lines.append("        match proto {")
    for var, proto, *_ in VERSIONS:
        lines.append(f"            {proto} => Some(Self::{var}),")
    lines.append("            _ => None,")
    lines.append("        }")
    lines.append("    }")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn protocol(self) -> i32 {")
    lines.append("        match self {")
    for var, proto, *_ in VERSIONS:
        lines.append(f"            Self::{var} => {proto},")
    lines.append("        }")
    lines.append("    }")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn idx(self) -> usize { self as usize }")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn from_idx(i: usize) -> Option<Self> {")
    lines.append("        if i < Self::COUNT { Some(Self::ALL[i]) } else { None }")
    lines.append("    }")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn name(self) -> &'static str {")
    lines.append("        match self {")
    for var, _p, _r, disp, _pk, _pv in VERSIONS:
        lines.append(f'            Self::{var} => "{disp}",')
    lines.append("        }")
    lines.append("    }")
    lines.append("")
    lines.append("    #[inline]")
    lines.append("    pub const fn pack_version(self) -> &'static str {")
    lines.append("        match self {")
    for var, _p, _r, _disp, pack, _pv in VERSIONS:
        lines.append(f'            Self::{var} => "{pack}",')
    lines.append("        }")
    lines.append("    }")
    lines.append("")
    lines.append("    /// True when this protocol has a dedicated Configuration phase (`1.20.2 / 764` and newer).")
    lines.append("    #[inline]")
    lines.append("    pub const fn has_configuration_phase(self) -> bool {")
    lines.append("        self.protocol() >= 764")
    lines.append("    }")
    lines.append("")
    lines.append("    /// True when wire NBT omits the root tag name (`1.20.2 / 764` and newer; `1.20.1 / 763` uses named root).")
    lines.append("    #[inline]")
    lines.append("    pub const fn has_nameless_nbt(self) -> bool {")
    lines.append("        self.protocol() >= 764")
    lines.append("    }")
    lines.append("")
    lines.append("    /// True when text components use Network NBT (`1.20.3 / 765` and newer; `763..=764` use JSON strings).")
    lines.append("    #[inline]")
    lines.append("    pub const fn has_nbt_text(self) -> bool {")
    lines.append("        self.protocol() >= 765")
    lines.append("    }")
    lines.append("")
    lines.append("    /// True when item stacks use structured Data Components (`1.20.5 / 766` and newer; `763..=765` use legacy NBT).")
    lines.append("    #[inline]")
    lines.append("    pub const fn has_data_components(self) -> bool {")
    lines.append("        self.protocol() >= 766")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append("impl std::fmt::Display for ProtocolVersion {")
    lines.append("    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {")
    lines.append('        write!(f, "{} (proto {})", self.name(), self.protocol())')
    lines.append("    }")
    lines.append("}")
    lines.append("")

    # RegistryKind
    lines.append("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]")
    lines.append("#[repr(u8)]")
    lines.append("pub enum RegistryKind {")
    for idx, (var, _rname) in enumerate(STATIC_REGISTRIES):
        lines.append(f"    {var} = {idx},")
    lines.append("}")
    lines.append("")
    lines.append("impl RegistryKind {")
    lines.append(f"    pub const COUNT: usize = {len(STATIC_REGISTRIES)};")
    lines.append("    pub fn from_name(name: &str) -> Option<Self> {")
    lines.append("        match name {")
    for var, rname in STATIC_REGISTRIES:
        short = rname.removeprefix("minecraft:")
        lines.append(f'            "{rname}" | "{short}" => Some(Self::{var}),')
    lines.append("            _ => None,")
    lines.append("        }")
    lines.append("    }")
    lines.append("    pub const fn name(self) -> &'static str {")
    lines.append("        match self {")
    for var, rname in STATIC_REGISTRIES:
        lines.append(f'            Self::{var} => "{rname}",')
    lines.append("        }")
    lines.append("    }")
    lines.append("}")
    lines.append("")

    # Packet enums
    for enum_name, table_idx, canon_names in packet_enums:
        lines.append("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]")
        lines.append("#[repr(u16)]")
        lines.append(f"pub enum {enum_name} {{")
        variants = [snake_to_pascal(n) for n in canon_names]
        for idx, var in enumerate(variants):
            lines.append(f"    {var} = {idx},")
        lines.append("}")
        lines.append("")
        lines.append(f"impl {enum_name} {{")
        lines.append(f"    pub const TABLE_IDX: usize = {table_idx};")
        lines.append(f"    pub const COUNT: usize = {len(variants)};")
        lines.append("    #[inline]")
        lines.append("    pub const fn from_u16(v: u16) -> Option<Self> {")
        lines.append("        match v {")
        for idx, var in enumerate(variants):
            lines.append(f"            {idx} => Some(Self::{var}),")
        lines.append("            _ => None,")
        lines.append("        }")
        lines.append("    }")
        lines.append("    #[inline]")
        lines.append("    pub const fn resource_name(self) -> &'static str {")
        lines.append("        match self {")
        for var, res in zip(variants, canon_names):
            lines.append(f'            Self::{var} => "{res}",')
        lines.append("        }")
        lines.append("    }")
        lines.append("}")
        lines.append("")

    return "\n".join(lines)


def is_eula_accepted(repo: Path, flag: bool) -> bool:
    if flag:
        return True
    env_val = os.environ.get("BEICHEN_ACCEPT_EULA", "").strip().lower()
    if env_val in ("1", "true", "yes"):
        return True
    for candidate in (Path("eula.txt"), repo / "eula.txt"):
        if candidate.is_file():
            for raw_line in candidate.read_text(encoding="utf-8", errors="ignore").splitlines():
                line = raw_line.split("#", 1)[0].strip()
                if "=" in line:
                    k, v = line.split("=", 1)
                    if k.strip().lower() == "eula" and v.strip().lower() == "true":
                        return True
    return False


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate local EULA-gated runtime via/mappings.bin.zlib from Mojang server reports."
    )
    parser.add_argument("--cache", default=".vanilla-cache/via-gen")
    parser.add_argument("--repo", default=".")
    parser.add_argument(
        "--out",
        default="vanilla-data/via/mappings.bin.zlib",
        help="Output path for runtime mappings archive (default: vanilla-data/via/mappings.bin.zlib; never commit).",
    )
    parser.add_argument(
        "--accept-eula",
        action="store_true",
        help="Confirm agreement to the Minecraft EULA (https://aka.ms/MinecraftEULA).",
    )
    parser.add_argument(
        "--write-generated-rs",
        action="store_true",
        help="Also regenerate crates/beichen-via/src/generated.rs (pure Rust enum definitions).",
    )
    args = parser.parse_args()

    repo = Path(args.repo).resolve()
    if not is_eula_accepted(repo, args.accept_eula):
        raise SystemExit(
            "Minecraft EULA acceptance is required (https://aka.ms/MinecraftEULA) before generating "
            "local Mojang-derived mapping tables.\n"
            "Pass `--accept-eula`, set `BEICHEN_ACCEPT_EULA=1`, or set `eula=true` in `eula.txt`."
        )
    cache = (repo / args.cache).resolve()

    p2m = load_prismarine_p2m(cache)

    # 1. Load packet tables for all 15 versions
    pkt_by_ver = [
        load_packets_for_version(cache, rep, pv, p2m)
        for (_var, _proto, rep, _disp, _pk, pv) in VERSIONS
    ]

    table_specs = [
        ("LoginClientbound", 0, "login", "clientbound"),
        ("LoginServerbound", 1, "login", "serverbound"),
        ("ConfigClientbound", 2, "configuration", "clientbound"),
        ("ConfigServerbound", 3, "configuration", "serverbound"),
        ("PlayClientbound", 4, "play", "clientbound"),
        ("PlayServerbound", 5, "play", "serverbound"),
    ]

    packet_enums: List[Tuple[str, int, List[str]]] = []
    pkt_matrices: List[List[List[int]]] = []
    for enum_name, tidx, phase, direction in table_specs:
        all_names = sorted({
            nm
            for vpkts in pkt_by_ver
            for nm in vpkts.get((phase, direction), {}).keys()
        })
        packet_enums.append((enum_name, tidx, all_names))
        per_ver: List[List[int]] = []
        for vpkts in pkt_by_ver:
            tbl = vpkts.get((phase, direction), {})
            per_ver.append([tbl.get(nm, -1) for nm in all_names])
        pkt_matrices.append(per_ver)
        print(f"Table {enum_name:20s}: {len(all_names)} canonical packets")

    # 2. Load block states & build 14 adjacent hops
    parsed_blocks = [
        parse_blocks_json(cache / rep / "generated/reports/blocks.json")
        for (_var, _proto, rep, *_rest) in VERSIONS
    ]
    block_hops: List[Tuple[List[int], List[int]]] = []
    for i in range(len(VERSIONS) - 1):
        up = build_block_state_hop(parsed_blocks[i][0], parsed_blocks[i + 1][1], "up")
        dn = build_block_state_hop(parsed_blocks[i + 1][0], parsed_blocks[i][1], "down")
        assert up[0] == 0 and dn[0] == 0, f"air != 0 on hop {i}"
        block_hops.append((up, dn))
        print(f"Block hop {VERSIONS[i][2]:7s} <-> {VERSIONS[i+1][2]:7s}: {len(up)} <-> {len(dn)} states")

    # 3. Load static registries & build 19 x 14 adjacent hops
    all_regs_json = [
        json.loads((cache / rep / "generated/reports/registries.json").read_text())
        for (_var, _proto, rep, *_rest) in VERSIONS
    ]

    # Precompute per-version ordered entry arrays and name->id dicts
    reg_entries_by_ver: Dict[str, List[Tuple[List[str], Dict[str, int]]]] = {}
    for _var, rname in STATIC_REGISTRIES:
        per_v: List[Tuple[List[str], Dict[str, int]]] = []
        for rj in all_regs_json:
            if rname not in rj:
                per_v.append(([], {}))
                continue
            ents = rj[rname]["entries"]
            max_id = max((int(v["protocol_id"]) for v in ents.values()), default=-1)
            arr = [""] * (max_id + 1)
            nmap: Dict[str, int] = {}
            for k, v in ents.items():
                pid = int(v["protocol_id"])
                arr[pid] = k
                nmap[k] = pid
            per_v.append((arr, nmap))
        reg_entries_by_ver[rname] = per_v

    reg_hops: List[List[Tuple[List[int], List[int]]]] = []
    for _var, rname in STATIC_REGISTRIES:
        per_v = reg_entries_by_ver[rname]
        hops: List[Tuple[List[int], List[int]]] = []
        for i in range(len(VERSIONS) - 1):
            a_arr, a_map = per_v[i]
            b_arr, b_map = per_v[i + 1]
            up = [
                resolve_registry_entry(rname, nm, b_map, "up") if nm else -1
                for nm in a_arr
            ]
            dn = [
                resolve_registry_entry(rname, nm, a_map, "down") if nm else -1
                for nm in b_arr
            ]
            hops.append((up, dn))
        reg_hops.append(hops)

    # 4. Load synced registries + deduplicated JSON pool
    json_pool: List[str] = []
    json_pool_idx: Dict[str, int] = {}
    synced_encoded: List[List[Tuple[str, List[Tuple[str, int]]]]] = []
    for _var, proto, rep, *_rest in VERSIONS:
        sregs = load_synced_registries(cache, rep, proto)
        enc_regs: List[Tuple[str, List[Tuple[str, int]]]] = []
        for rname, entries in sregs:
            enc_ents: List[Tuple[str, int]] = []
            for key, compact in entries:
                pidx = json_pool_idx.get(compact)
                if pidx is None:
                    pidx = len(json_pool)
                    json_pool.append(compact)
                    json_pool_idx[compact] = pidx
                enc_ents.append((key, pidx))
            enc_regs.append((rname, enc_ents))
        synced_encoded.append(enc_regs)
        print(f"Synced {rep:7s} (proto {proto}): {len(enc_regs)} registries")

    # 5. Encode BVIA0002 binary archive
    buf = bytearray()
    buf.extend(b"BVIA0002")
    write_u32(buf, len(VERSIONS))
    write_u32(buf, len(pkt_matrices))
    for per_ver in pkt_matrices:
        n_canon = len(per_ver[0])
        write_u32(buf, n_canon)
        for row in per_ver:
            assert len(row) == n_canon
            for raw_id in row:
                write_i16(buf, raw_id)

    for up, dn in block_hops:
        write_u32(buf, len(up))
        for sid in up:
            write_u16(buf, sid)
        write_u32(buf, len(dn))
        for sid in dn:
            write_u16(buf, sid)

    write_u32(buf, len(reg_hops))
    for hops in reg_hops:
        for up, dn in hops:
            write_u32(buf, len(up))
            for mid in up:
                write_i16(buf, mid)
            write_u32(buf, len(dn))
            for mid in dn:
                write_i16(buf, mid)

    write_u32(buf, len(NAMED_REGISTRIES))
    for rname in NAMED_REGISTRIES:
        write_str(buf, rname)
        for arr, _nmap in reg_entries_by_ver[rname]:
            write_u32(buf, len(arr))
            for s in arr:
                write_str(buf, s)

    write_u32(buf, len(json_pool))
    for js in json_pool:
        write_str(buf, js)

    for enc_regs in synced_encoded:
        write_u32(buf, len(enc_regs))
        for rname, enc_ents in enc_regs:
            write_str(buf, rname)
            write_u32(buf, len(enc_ents))
            for key, pidx in enc_ents:
                write_str(buf, key)
                write_u32(buf, pidx)

    compressed = zlib.compress(bytes(buf), level=9)
    out_arg = Path(args.out)
    out_bin = out_arg if out_arg.is_absolute() else (repo / out_arg)
    out_bin.parent.mkdir(parents=True, exist_ok=True)
    out_bin.write_bytes(compressed)
    print(f"\nWrote {out_bin} ({len(compressed)} bytes compressed, {len(buf)} bytes raw, json_pool={len(json_pool)})")
    if args.write_generated_rs:
        out_rs = repo / "crates/beichen-via/src/generated.rs"
        out_rs.write_text(generate_rust(packet_enums))
        print(f"Wrote {out_rs} ({out_rs.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
