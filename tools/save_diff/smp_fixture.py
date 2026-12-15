#!/usr/bin/env python3
"""Kitchen-sink SMP fixture definition for the live save round-trip gate.

This module is pure data + assertions: it knows which blocks, block entities,
entities, player state, scoreboard/world-border/POI/map state the fixture
must contain, and how to check a dumped world for each piece.  The gate in
`smp_gate.py` generates the fixture on a vanilla server with console
commands (plus one short bot session for player-only state), then re-checks
every assertion below after each hop:

    vanilla fixture  ->  BeichenMC 1000 ticks + interactions + save-all
                      ->  BeichenMC restart + save-all
                      ->  vanilla reload + ticks + save-all

Assertions are deliberately format-tolerant about *where* inside an NBT
compound a value lives (an item id is searched recursively), but strict
about presence: a missing block entity, a dropped nested item, a lost
villager trade or a reset score is a gate failure on any hop.
"""
from datetime import datetime
import hashlib
import json
import struct
import uuid as _uuid
from pathlib import Path

# --------------------------------------------------------------------------
# Constants shared with the gate.
# --------------------------------------------------------------------------

BOT_NAME = "SmpFixture"


def offline_uuid(name: str) -> _uuid.UUID:
    """The offline-mode player UUID vanilla derives from a name.

    Same construction the server uses: MD5 of "OfflinePlayer:<name>" with
    the version/variant bits forced (Java's name-based UUID).
    """
    digest = hashlib.md5(("OfflinePlayer:" + name).encode("utf-8")).digest()
    return _uuid.UUID(bytes=digest, version=3)


BOT_UUID = offline_uuid(BOT_NAME)
BOT_UUID_STR = str(BOT_UUID)
BOT_UUID_INTS = list(struct.unpack(">4i", BOT_UUID.bytes))


def _ints(u: _uuid.UUID) -> str:
    vals = struct.unpack(">4i", u.bytes)
    return "[I;" + ",".join(str(v) for v in vals) + "]"


BOT_UUID_SNBT = _ints(BOT_UUID)

# Platform the fixture is built on in the overworld.  Everything sits on a
# stone slab at y=64 (top surface y=65) so terrain height cannot interfere.
OW = (100, 64, 100)          # slab corner (x, y, z)
OW_X1, OW_Z1 = 183, 183
NETHER = (48, 64, 48)        # slab corner in the nether
NETHER_X1, NETHER_Z1 = 79, 79
END = (108, 63, 108)         # obsidian slab corner in the end
END_X1, END_Z1 = 143, 143

# Interaction (Beichen-side) expected values.  Phase-aware assertions use
# these: before the interaction hop the world must hold the fixture value,
# afterwards the interacted value.
CHEST_COUNT_FIXTURE = 3
CHEST_COUNT_INTERACTED = 7
SCORE_FIXTURE = 1111
SCORE_INTERACTED = 4242
BORDER_FIXTURE = 999
BORDER_INTERACTED = 1234
COW_NAME_FIXTURE = "SmpCow"
COW_NAME_INTERACTED = "SmpCowRenamed"
CLONE_POS = (180, 65, 104)
EMERALD_POS = (300, 65, 300)
GOLD_FILL = (190, 65, 100)   # (192, 65, 102) is the far corner
NETHER_ORE_POS = (58, 65, 58)
END_DIAMOND_POS = (132, 64, 120)


def placed_columns(dimension, cx, cz):
    """Return local column -> (placement Y, expected final block) for height raises."""
    if dimension == "overworld":
        x, y, z = GOLD_FILL
        edits = {(x + dx, y, z + dz): "minecraft:gold_block" for dx in range(3) for dz in range(3)}
        edits[CLONE_POS] = "minecraft:chest"
    elif dimension == "the_end":
        edits = {END_DIAMOND_POS: "minecraft:diamond_block"}
    else:
        return {}
    return {(z & 15) * 16 + (x & 15): (y, block)
            for (x, y, z), block in edits.items() if x // 16 == cx and z // 16 == cz}

BEE_POS = None  # filled below, after the grid is defined


def _grid(i: int):
    """Block-entity grid slot i on the overworld platform (rows of 26)."""
    return (104 + (i % 26) * 3, 65, 104 + (i // 26) * 3)


# --------------------------------------------------------------------------
# Block-entity fixture.  Each entry: (key, block-with-states, NBT or None).
# The key is a stable label used in assertion ids and reports.
# --------------------------------------------------------------------------

_SWORD_NBT = (
    '{Slot:1b,id:"minecraft:diamond_sword",count:1,components:{'
    '"minecraft:enchantments":{"minecraft:sharpness":5},'
    '"minecraft:custom_name":\'{"text":"SmpBlade"}\'}}'
)

BE_SPECS = [
    ("chest", "minecraft:chest[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:diamond",count:3},' + _SWORD_NBT + "]}"),
    ("trapped_chest", "minecraft:trapped_chest[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:emerald",count:5}]}'),
    ("barrel", "minecraft:barrel[facing=up]",
     '{Items:[{Slot:0b,id:"minecraft:apple",count:8}]}'),
    ("shulker_box", "minecraft:shulker_box[facing=up]",
     '{Items:[{Slot:0b,id:"minecraft:netherite_ingot",count:2},'
     '{Slot:1b,id:"minecraft:shulker_box",count:1,components:{'
     '"minecraft:container":[{slot:8,item:{id:"minecraft:dirt",count:64}}]}}]}'),
    ("chest_nested", "minecraft:chest[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:shulker_box",count:1,components:{'
     '"minecraft:container":[{slot:1,item:{id:"minecraft:emerald",count:7}}],'
     '"minecraft:block_entity_data":{id:"minecraft:shulker_box"}}},'
     '{Slot:1b,id:"minecraft:bundle",count:1,components:{'
     '"minecraft:bundle_contents":[{id:"minecraft:gold_ingot",count:4}]}}]}'),
    ("furnace", "minecraft:furnace[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:cobblestone",count:64},'
     '{Slot:1b,id:"minecraft:iron_ore",count:4},'
     '{Slot:2b,id:"minecraft:charcoal",count:8}]}'),
    ("blast_furnace", "minecraft:blast_furnace[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:raw_iron",count:4},'
     '{Slot:2b,id:"minecraft:coal",count:2}]}'),
    ("smoker", "minecraft:smoker[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:beef",count:3}]}'),
    ("dropper", "minecraft:dropper[facing=up]",
     '{Items:[{Slot:0b,id:"minecraft:arrow",count:16}]}'),
    ("dispenser", "minecraft:dispenser[facing=up]",
     '{Items:[{Slot:0b,id:"minecraft:snowball",count:8},'
     '{Slot:1b,id:"minecraft:water_bucket",count:1}]}'),
    ("hopper", "minecraft:hopper[facing=down]",
     '{Items:[{Slot:0b,id:"minecraft:iron_ingot",count:3}]}'),
    ("crafter", "minecraft:crafter[orientation=south_up]",
     '{Items:[{Slot:0b,id:"minecraft:crafting_table",count:1},'
     '{Slot:1b,id:"minecraft:stick",count:2}]}'),
    ("brewing_stand", "minecraft:brewing_stand",
     '{Items:[{Slot:0b,id:"minecraft:potion",count:1,components:{'
     '"minecraft:potion_contents":{potion:"minecraft:healing"}}}],Fuel:2}'),
    ("lectern", "minecraft:lectern[facing=south,has_book=true]",
     '{Book:{id:"minecraft:written_book",count:1,components:{'
     '"minecraft:written_book_content":{title:"SmpBook",author:"SmpFixture",'
     "pages:['{\"text\":\"smp page\"}'],resolved:1b}}},page:0}"),
    ("jukebox", "minecraft:jukebox",
     '{RecordItem:{id:"minecraft:music_disc_cat",count:1}}'),
    ("decorated_pot", "minecraft:decorated_pot[facing=south]",
     '{sherds:{back:{id:"minecraft:arms_up_pottery_sherd",count:1},'
     'left:{id:"minecraft:archer_pottery_sherd",count:1}}}'),
     ("sign", "minecraft:oak_sign[rotation=4]",
     '{front_text:{messages:[\'{"text":"SMP-SIGN"}\',\'{"text":"L2"}\',\'{"text":""}\',\'{"text":""}\'],'
     'color:"black",has_glowing_text:0b},is_waxed:1b}'),
    ("banner", "minecraft:white_banner[rotation=4]",
     '{patterns:[{pattern:"minecraft:stripe_top",color:"black"}]}'),
    ("bed", "minecraft:white_bed[facing=south,part=foot]", None),
    ("beacon", "minecraft:beacon",
     '{primary_effect:"minecraft:speed"}'),
     ("bell", "minecraft:bell[facing=south,attachment=floor]", None),
    ("campfire", "minecraft:campfire[facing=south,lit=false]",
     '{Items:[{Slot:0b,id:"minecraft:cooked_beef",count:2,'
     "CookingTime:10,CookingTotalTime:600}]}"),
    ("chiseled_bookshelf", "minecraft:chiseled_bookshelf[facing=south]",
     '{Items:[{Slot:0b,id:"minecraft:written_book",count:1},'
     '{Slot:1b,id:"minecraft:enchanted_book",count:1}]}'),
    ("conduit", "minecraft:conduit", None),
    ("enchanting_table", "minecraft:enchanting_table", None),
    ("ender_chest", "minecraft:ender_chest[facing=south]", None),
    ("calibrated_sculk_sensor", "minecraft:calibrated_sculk_sensor", None),
    ("skull", "minecraft:player_head[rotation=4]",
     '{profile:{name:"SmpFixture"}}'),
    ("comparator", "minecraft:comparator", None),
    ("beehive", "minecraft:bee_nest[facing=south]",
     '{bees:[{entity_data:{id:"minecraft:bee",Tags:["smp_bee"]},'
     'ticks_in_hive:100,min_ticks_in_hive:12000}]}'),
    ("spawner", "minecraft:spawner",
     '{SpawnData:{entity:{id:"minecraft:zombie",Tags:["smp_spawner_zombie"],'
     "PersistenceRequired:1b}},"
     "SpawnPotentials:[{data:{entity:{id:\"minecraft:skeleton\"}},weight:1},"
     "{data:{entity:{id:\"minecraft:creeper\"}},weight:2}],"
     "Delay:1000,MinSpawnDelay:200,MaxSpawnDelay:800,SpawnCount:4,"
     "MaxNearbyEntities:6,RequiredPlayerRange:16,SpawnRange:4}"),
    ("trial_spawner", "minecraft:trial_spawner", '{state:"inactive"}'),
    ("vault", "minecraft:vault[facing=south]",
     '{config:{key:{id:"minecraft:trial_key"},'
     'loot_table:"minecraft:chests/trial_chambers/reward"},'
     'server_data:{state:"inactive",rewarded_players:[[I;-1,2,3,4]]}}'),
    ("sculk_catalyst", "minecraft:sculk_catalyst", "{cursor:9}"),
    ("sculk_sensor", "minecraft:sculk_sensor",
     "{last_vibration_frequency:7}"),
    ("sculk_shrieker", "minecraft:sculk_shrieker[can_summon=true]",
     "{warning_level:2}"),
    ("structure_block", "minecraft:structure_block[mode=save]",
     '{name:"smp:fixture",mode:"SAVE",showboundingbox:1b,ignoreEntities:0b}'),
    ("jigsaw", "minecraft:jigsaw[orientation=up_south]",
     '{name:"smp:fixture",target:"minecraft:empty",pool:"minecraft:empty",'
     'joint:"rollable"}'),
    ("command_block", "minecraft:command_block[facing=south,conditional=false]",
     '{Command:"say smp-fixture-cmd",TrackOutput:1b,auto:1b}'),
    ("chain_command_block",
     "minecraft:chain_command_block[facing=south,conditional=false]",
     '{Command:"say smp-chain",TrackOutput:1b}'),
    ("repeating_command_block",
     "minecraft:repeating_command_block[facing=south,conditional=false]",
     '{Command:"say smp-repeat",TrackOutput:1b,auto:0b}'),
    ("daylight_detector", "minecraft:daylight_detector", None),
    ("brushable", "minecraft:suspicious_sand",
     '{LootTable:"minecraft:archaeology/ocean_ruin_warm",LootTableSeed:42L}'),
    ("copper_golem_statue", "minecraft:copper_golem_statue", None),
    ("creaking_heart", "minecraft:creaking_heart", None),
    ("potent_sulfur", "minecraft:potent_sulfur", None),
    ("shelf", "minecraft:oak_shelf", None),
    ("test_instance_block", "minecraft:test_instance_block", None),
]

BE_POS = {}
for _i, (_key, _block, _nbt) in enumerate(BE_SPECS):
    BE_POS[_key] = _grid(_i)
BEE_POS = BE_POS["beehive"]

# Block entities that need bespoke placement (supports, gravity, portals).
SPECIAL_BE_POS = {
    "hanging_sign": (104, 66, 112),
    "wall_sign": (108, 66, 112),
    "end_gateway": (112, 65, 112),
    "end_portal": (116, 65, 112),
}
# The beacon needs a 5x5 diamond pyramid in the slab under it.
BEACON_POS = BE_POS["beacon"]

# Experimental blocks: attempted, but a vanilla that refuses them records a
# skip instead of failing fixture construction (see smp_gate.SKIPPED notes).
OPTIONAL_BE_SPECS = [
    ("test_block", "minecraft:test_block", None),
]

# The persistent block-entity type ids the grid + specials must cover, one
# assertion each is generated from BE_SPECS/SPECIAL_BE_POS at check time.
EXPECTED_BE_IDS = {
    "banner", "beacon", "beehive", "bell", "blast_furnace",
    "brewing_stand", "brushable_block", "campfire", "chest",
    "chiseled_bookshelf", "command_block", "conduit", "crafter",
    "decorated_pot", "dispenser", "dropper", "enchanting_table",
    "end_portal", "ender_chest", "furnace", "hopper", "barrel", "daylight_detector",
    "jigsaw", "jukebox", "lectern", "calibrated_sculk_sensor", "comparator", "hanging_sign",
    "copper_golem_statue", "creaking_heart", "potent_sulfur", "shelf", "test_instance_block", "end_gateway",
    "sculk_catalyst", "sculk_sensor", "sculk_shrieker", "shulker_box",
    "sign", "skull", "smoker", "mob_spawner", "structure_block", "trial_spawner",
    "trapped_chest", "vault",
}

BE_ID_BY_KEY = {
    "chest": "minecraft:chest", "trapped_chest": "minecraft:trapped_chest",
    "barrel": "minecraft:barrel", "shulker_box": "minecraft:shulker_box",
    "chest_nested": "minecraft:chest", "furnace": "minecraft:furnace",
    "blast_furnace": "minecraft:blast_furnace", "smoker": "minecraft:smoker",
    "dropper": "minecraft:dropper", "dispenser": "minecraft:dispenser",
    "hopper": "minecraft:hopper", "crafter": "minecraft:crafter",
    "brewing_stand": "minecraft:brewing_stand", "lectern": "minecraft:lectern",
    "jukebox": "minecraft:jukebox", "decorated_pot": "minecraft:decorated_pot",
    "sign": "minecraft:sign", "banner": "minecraft:banner",
    "beacon": "minecraft:beacon",
    "bell": "minecraft:bell", "campfire": "minecraft:campfire",
    "chiseled_bookshelf": "minecraft:chiseled_bookshelf",
    "conduit": "minecraft:conduit",
    "enchanting_table": "minecraft:enchanting_table",
    "ender_chest": "minecraft:ender_chest",
    "calibrated_sculk_sensor": "minecraft:calibrated_sculk_sensor", "skull": "minecraft:skull",
    "comparator": "minecraft:comparator", "beehive": "minecraft:beehive",
    "spawner": "minecraft:mob_spawner", "trial_spawner": "minecraft:trial_spawner",
    "vault": "minecraft:vault",
    "sculk_catalyst": "minecraft:sculk_catalyst",
    "sculk_sensor": "minecraft:sculk_sensor",
    "sculk_shrieker": "minecraft:sculk_shrieker",
    "structure_block": "minecraft:structure_block",
    "jigsaw": "minecraft:jigsaw", "command_block": "minecraft:command_block",
    "chain_command_block": "minecraft:command_block",
    "repeating_command_block": "minecraft:command_block",
    "daylight_detector": "minecraft:daylight_detector", "brushable": "minecraft:brushable_block",
    "hanging_sign": "minecraft:hanging_sign", "wall_sign": "minecraft:sign",
    "end_gateway": "minecraft:end_gateway",
    "copper_golem_statue": "minecraft:copper_golem_statue",
    "creaking_heart": "minecraft:creaking_heart",
    "potent_sulfur": "minecraft:potent_sulfur",
    "shelf": "minecraft:shelf", "test_instance_block": "minecraft:test_instance_block",
    "end_portal": "minecraft:end_portal",
    "test_block": "minecraft:test_block",
}

# EXPECTED_BE_IDS above is written bare ("chest"); BE_ID_BY_KEY values are
# full ids ("minecraft:chest").  Normalize once so coverage compares equal.
EXPECTED_BE_IDS = {"minecraft:" + x for x in EXPECTED_BE_IDS}


def _pos_cmd(pos):
    return f"{pos[0]} {pos[1]} {pos[2]}"


def platform_commands():
    """Vanilla commands that lay the three dimension platforms + forceloads.

    The sky over each platform is cleared so structures never fight terrain,
    and the fixture chunks are forceloaded so POI and entities are saved even
    though nobody stands there.
    """
    cmds = [
        f"fill {OW[0]} {OW[1]} {OW[2]} {OW_X1} {OW[1]} {OW_Z1} minecraft:stone",
        *(f"fill {OW[0]} {y} {OW[2]} {OW_X1} {y + 3} {OW_Z1} minecraft:air"
          for y in range(65, 93, 4)),
        f"execute in minecraft:the_nether run fill {NETHER[0]} {NETHER[1]} {NETHER[2]} "
        f"{NETHER_X1} {NETHER[1]} {NETHER_Z1} minecraft:netherrack",
        f"execute in minecraft:the_nether run fill {NETHER[0]} 65 {NETHER[2]} "
        f"{NETHER_X1} 90 {NETHER_Z1} minecraft:air",
        f"execute in minecraft:the_end run fill {END[0]} {END[1]} {END[2]} "
        f"{END_X1} {END[1]} {END_Z1} minecraft:obsidian",
        *(f"execute in minecraft:the_end run fill {END[0]} {y0} {END[2]} "
          f"{END_X1} {y1} {END_Z1} minecraft:air"
          for y0, y1 in ((64, 76), (77, 90))),
        "setblock 152 64 107 minecraft:bedrock",
        # Beacon pyramid replaces the slab under the beacon.
        f"fill {BEACON_POS[0] - 2} {OW[1]} {BEACON_POS[2] - 2} "
        f"{BEACON_POS[0] + 2} {OW[1]} {BEACON_POS[2] + 2} minecraft:diamond_block",
        # End-portal patch: an obsidian frame so the portal blocks stick.
        f"fill {SPECIAL_BE_POS['end_portal'][0] - 1} 64 {SPECIAL_BE_POS['end_portal'][2] - 1} "
        f"{SPECIAL_BE_POS['end_portal'][0] + 3} 64 {SPECIAL_BE_POS['end_portal'][2] + 3} "
        "minecraft:obsidian",
        f"fill {SPECIAL_BE_POS['end_portal'][0]} 65 {SPECIAL_BE_POS['end_portal'][2]} "
        f"{SPECIAL_BE_POS['end_portal'][0] + 2} 65 {SPECIAL_BE_POS['end_portal'][2] + 2} "
        "minecraft:end_portal",
        "setblock 112 65 112 minecraft:end_gateway",
        # Hanging + wall signs need a support block behind/above.
        f"setblock 104 67 112 minecraft:stone",
        f"setblock {SPECIAL_BE_POS['wall_sign'][0]} 66 111 minecraft:stone",
        # Minecart rails, flat so the cart stays put.
        "fill 104 65 128 118 65 128 minecraft:rail[shape=east_west]",
        # Spawn on the platform so the fixture chunks load on every boot.
        "setworldspawn 120 66 120",
        "forceload add 190 100 193 102",
        "forceload add 300 300",
        "forceload add 100 100 183 183",
        "execute in minecraft:the_nether run forceload add 48 48 79 79",
        "execute in minecraft:the_end run forceload add 108 108 143 143",
        "execute in minecraft:the_end run forceload add -16 -16 16 16",
    ]
    return cmds


def block_entity_commands():
    # Keep the saved sensor a persistence sentinel, not a detector for footsteps
    # or mobs during the four boots. The wool shell fits inside its grid slot.
    x, y, z = BE_POS["sculk_sensor"]
    cmds = [f"fill {x-1} {y-1} {z-1} {x+1} {y+1} {z+1} minecraft:white_wool"]
    for key, block, nbt in BE_SPECS:
        if key == "bed":
            continue  # both halves placed with strict updates below
        pos = _pos_cmd(BE_POS[key])
        suffix = nbt or ""
        cmds.append(f"setblock {pos} {block}{suffix}")
    cmds += [
        "setblock 104 66 112 minecraft:oak_hanging_sign"
        '{front_text:{messages:[\'{"text":"SMP-HANGING"}\',\'{"text":""}\',\'{"text":""}\',\'{"text":""}\'],'
        'color:"black",has_glowing_text:0b},is_waxed:1b}',
        "setblock 108 66 112 minecraft:oak_wall_sign[facing=south]"
        '{front_text:{messages:[\'{"text":"SMP-WALL"}\',\'{"text":""}\',\'{"text":""}\',\'{"text":""}\'],'
        'color:"black",has_glowing_text:0b},is_waxed:1b}',
    ]
    return cmds


def other_dimension_commands():
    """Block entities + POI anchors in the nether and the end."""
    npos = (52, 65, 52)
    return [
        # Nether: chest, furnace, spawner so each dimension has persistent BEs.
        "execute in minecraft:the_nether run setblock 52 65 52 minecraft:chest[facing=south]"
        '{Items:[{Slot:0b,id:"minecraft:obsidian",count:9}]}',
        "execute in minecraft:the_nether run setblock 56 65 52 minecraft:furnace[facing=south]"
        '{Items:[{Slot:0b,id:"minecraft:netherrack",count:20}]}',
        "execute in minecraft:the_nether run setblock 60 65 52 minecraft:spawner"
        '{SpawnData:{entity:{id:"minecraft:blaze",Tags:["smp_blaze_spawner"]}},'
        "Delay:400,MinSpawnDelay:200,MaxSpawnDelay:800,SpawnCount:4,"
        "MaxNearbyEntities:6,RequiredPlayerRange:16,SpawnRange:4}",
        "execute in minecraft:the_nether run setblock 64 65 52 minecraft:soul_campfire[lit=true]"
        '{Items:[{Slot:0b,id:"minecraft:ghast_tear",count:1}]}',
        # End: chest, shulker, gateway portal block, dragon egg.
        "execute in minecraft:the_end run setblock 112 64 112 minecraft:chest[facing=south]"
        '{Items:[{Slot:0b,id:"minecraft:ender_pearl",count:16}]}',
        "execute in minecraft:the_end run setblock 116 64 112 minecraft:shulker_box[facing=up]"
        '{Items:[{Slot:0b,id:"minecraft:chorus_fruit",count:4}]}',
        "execute in minecraft:the_end run setblock 124 64 112 minecraft:end_gateway",
        "execute in minecraft:the_end run setblock 128 64 112 minecraft:dragon_egg",
        # POI anchors next to the overworld grid: beds, a lectern and a bell
        # are already in the grid; add a composter + blast-furnace job site.
        "setblock 180 65 116 minecraft:composter",
        "setblock 180 65 118 minecraft:bedrock",  # POI-free filler, keeps rows apart
    ]


def _summon(pos, entity, nbt):
    return f"summon {entity} {pos[0]} {pos[1]} {pos[2]} {{{nbt}}}"


def _named(tag, text, extra=""):
    return (f'Tags:["{tag}"],CustomName:\'{{"text":"{text}"}}\','
            f"PersistenceRequired:1b,Invulnerable:1b{extra}")


ARMOR_IRON = ('equipment:{feet:{id:"minecraft:iron_boots"},legs:{id:"minecraft:iron_leggings"},'
              'chest:{id:"minecraft:iron_chestplate"},head:{id:"minecraft:iron_helmet"}}')
ARMOR_LEATHER_HEAD_DIAMOND = ('equipment:{feet:{id:"minecraft:leather_boots"},legs:{id:"minecraft:leather_leggings"},'
                              'chest:{id:"minecraft:leather_chestplate"},head:{id:"minecraft:diamond_helmet"}}')

ENTITY_SPECS = [
    # (tag, summon command, entity id searched in dumps)
    ("smp_husk", _summon((104, 65, 120), "minecraft:husk",
                         _named("smp_husk", "SmpHusk", ",NoAI:1b," + ARMOR_IRON +
                                ',HandItems:[{id:"minecraft:diamond_sword",count:1}]')),
     "minecraft:husk"),
    ("smp_stray", _summon((108, 65, 120), "minecraft:stray",
                          _named("smp_stray", "SmpStray", ",NoAI:1b,"
                                 'HandItems:[{id:"minecraft:bow",count:1}]')),
     "minecraft:stray"),
    ("smp_zombie", _summon((112, 65, 120), "minecraft:zombie",
                           _named("smp_zombie", "SmpZombie", ",NoAI:1b,"
                                  'HandItems:[{id:"minecraft:iron_sword",count:1}]')),
     "minecraft:zombie"),
    ("smp_villager", _summon((116, 65, 120), "minecraft:villager",
                             _named("smp_villager", "SmpVillager",
                                    ',NoAI:1b,VillagerData:{profession:"minecraft:armorer",'
                                    'type:"minecraft:plains",level:5},Xp:70,'
                                    'Gossips:[{Target:' + BOT_UUID_SNBT + ',Type:"major_positive",Value:20}],'
                                    'Brain:{memories:{"minecraft:last_slept":{value:77L},'
                                    '"minecraft:last_woken":{value:78L},"minecraft:home":'
                                    '{value:{dimension:"minecraft:overworld",pos:[I;158,65,105]}}}},'
                                    'Offers:{Recipes:[{buy:{id:"minecraft:emerald",count:1},'
                                    'sell:{id:"minecraft:diamond",count:3},uses:2,maxUses:12,'
                                    "demand:0,specialPrice:0,priceMultiple:0.0,xp:12,rewardExp:1b}]}")),
     "minecraft:villager"),
    ("smp_wolf", _summon((124, 65, 120), "minecraft:wolf",
                         _named("smp_wolf", "SmpWolf",
                                f",Sitting:1b,Owner:{BOT_UUID_SNBT},CollarColor:14b")),
     "minecraft:wolf"),
    ("smp_cat", _summon((128, 65, 120), "minecraft:cat",
                        _named("smp_cat", "SmpCat",
                               f",Sitting:1b,Owner:{BOT_UUID_SNBT},cat_type:0")),
     "minecraft:cat"),
    ("smp_parrot", _summon((129, 65, 122), "minecraft:parrot",
                          _named("smp_parrot", "SmpParrot", f",Sitting:1b,Owner:{BOT_UUID_SNBT}")), "minecraft:parrot"),
    ("smp_camel", _summon((138, 65, 125), "minecraft:camel",
                         _named("smp_camel", "SmpCamel", ',NoAI:1b,equipment:{saddle:{id:"minecraft:saddle"}}')), "minecraft:camel"),
    ("smp_chest_boat", _summon((174, 65, 130), "minecraft:oak_chest_boat",
                              _named("smp_chest_boat", "SmpChestBoat", ',Items:[{Slot:0b,id:"minecraft:quartz",count:19}]')), "minecraft:oak_chest_boat"),
    ("smp_horse", _summon((132, 65, 120), "minecraft:horse",
                          _named("smp_horse", "SmpHorse",
                                 f",Owner:{BOT_UUID_SNBT},"
                                 'Tame:1b,equipment:{saddle:{id:"minecraft:saddle",count:1}}')),
     "minecraft:horse"),
    ("smp_donkey", _summon((136, 65, 120), "minecraft:donkey",
                           _named("smp_donkey", "SmpDonkey",
                                  f",ChestedHorse:1b,Tame:1b,Owner:{BOT_UUID_SNBT},"
                                  'Items:[{Slot:14b,id:"minecraft:emerald",count:9},'
                                  '{Slot:1b,id:"minecraft:diamond",count:5}]')),
     "minecraft:donkey"),
    ("smp_llama", _summon((140, 65, 120), "minecraft:llama",
                          _named("smp_llama", "SmpLlama", ',ChestedHorse:1b,Strength:2,Variant:2,Temper:50,'
                                 'Items:[{Slot:5b,id:"minecraft:gold_ingot",count:7}]')),
     "minecraft:llama"),
    ("smp_pig", _summon((144, 65, 120), "minecraft:pig",
                        _named("smp_pig", "SmpPig", ",Saddle:1b")), "minecraft:pig"),
    ("smp_cow", _summon((148, 65, 120), "minecraft:cow",
                        _named("smp_cow", COW_NAME_FIXTURE)), "minecraft:cow"),
    ("smp_sacrifice", _summon((152, 65, 120), "minecraft:chicken",
                              _named("smp_sacrifice", "SmpSacrifice")),
     "minecraft:chicken"),
    ("smp_chicken", _summon((156, 65, 120), "minecraft:chicken",
                            _named("smp_chicken", "SmpChicken")), "minecraft:chicken"),
    ("smp_piglin", _summon((160, 65, 120), "minecraft:zombified_piglin",
                           _named("smp_piglin", "SmpPiglin", ",NoAI:1b,"
                                  'HandItems:[{id:"minecraft:golden_sword",count:1}]')),
     "minecraft:zombified_piglin"),
    ("smp_golem", _summon((164, 65, 120), "minecraft:iron_golem",
                          _named("smp_golem", "SmpGolem")), "minecraft:iron_golem"),
    ("smp_painting", _summon((109, 66, 116), "minecraft:painting",
                            _named("smp_painting", "SmpPainting", ',Pos:[109.5d,66.5d,116.03125d],block_pos:[I;109,66,116],facing:0b,variant:"minecraft:kebab"')), "minecraft:painting"),
    ("smp_stand", _summon((168, 65, 120), "minecraft:armor_stand",
                          _named("smp_stand", "SmpStand",
                                 "," + ARMOR_LEATHER_HEAD_DIAMOND +
                                 ",ShowArms:1b,Pose:{RightArm:[0.5f,0.0f,0.0f]}")),
     "minecraft:armor_stand"),
    ("smp_boat", _summon((172, 65, 124), "minecraft:oak_boat",
                         _named("smp_boat", "SmpBoat", ",Passengers:[{"
                                'id:"minecraft:zombie",Tags:["smp_boat_rider"],'
                                "PersistenceRequired:1b,NoAI:1b,Invulnerable:1b,IsBaby:1b}]")),
     "minecraft:oak_boat"),
    ("smp_minecart", _summon((108, 66, 128), "minecraft:chest_minecart",
                             _named("smp_minecart", "SmpMinecart",
                                    ',Items:[{Slot:0b,id:"minecraft:diamond",count:6}]')),
     "minecraft:chest_minecart"),
    ("smp_item", _summon((120, 66, 132), "minecraft:item",
                         'Tags:["smp_item"],Age:-30000,'
                         'Item:{id:"minecraft:diamond_sword",count:1,components:{'
                         '"minecraft:custom_name":\'{"text":"SmpDrop"}\'}}'),
     "minecraft:item"),
    ("smp_nether_piglin", "execute in minecraft:the_nether run summon "
     "minecraft:zombified_piglin 56 65 56 {"
     + _named("smp_nether_piglin", "SmpNetherPiglin", ",NoAI:1b,"
              'HandItems:[{id:"minecraft:golden_sword",count:1}]') + "}",
     "minecraft:zombified_piglin"),
    ("smp_ghast", "execute in minecraft:the_nether run summon minecraft:ghast "
     "60 68 54 {" + _named("smp_ghast", "SmpGhast", ",NoAI:1b,NoGravity:1b") + "}",
     "minecraft:ghast"),
    ("smp_crystal_a", "execute in minecraft:the_end run summon minecraft:end_crystal "
     "116 64 116 {" + _named("smp_crystal_a", "SmpCrystalA", ",ShowBottom:1b") + "}",
     "minecraft:end_crystal"),
    ("smp_crystal_b", "execute in minecraft:the_end run summon minecraft:end_crystal "
     "124 64 124 {" + _named("smp_crystal_b", "SmpCrystalB", ",ShowBottom:1b") + "}",
     "minecraft:end_crystal"),
]

ENTITY_POS = {
    "smp_husk": (104, 65, 120), "smp_stray": (108, 65, 120),
    "smp_zombie": (112, 65, 120), "smp_villager": (116, 65, 120),
    "smp_wolf": (124, 65, 120), "smp_cat": (128, 65, 120),
    "smp_horse": (132, 65, 120), "smp_donkey": (136, 65, 120),
    "smp_llama": (140, 65, 120), "smp_pig": (144, 65, 120),
    "smp_cow": (148, 65, 120), "smp_sacrifice": (152, 65, 120),
    "smp_chicken": (156, 65, 120), "smp_piglin": (160, 65, 120),
    "smp_golem": (164, 65, 120), "smp_stand": (168, 65, 120),
    "smp_boat": (172, 65, 124), "smp_minecart": (108, 66, 128),
    "smp_item": (120, 66, 132),
}


def entity_commands():
    cmds = []
    cmds.append("fill 108 65 115 111 68 115 minecraft:stone")
    for _tag, cmd, _eid in ENTITY_SPECS:
        cmds.append(cmd)
    cmds += [
        # Roof over the zombie pen so it does not burn in daylight.
        "fill 103 68 119 114 68 121 minecraft:stone",
        # Support blocks for the item frames (phase B adds the frames).
        "setblock 104 66 115 minecraft:stone",
        # A dirt block in front of the bot teleport point, for the dig stat.
        "setblock 122 65 120 minecraft:dirt",
        "setblock 158 65 105 minecraft:white_bed[facing=south,part=head] strict",
        "setblock 158 65 104 minecraft:white_bed[facing=south,part=foot] strict",
    ]
    return cmds


def world_state_commands():
    return [
        "time set day",
        "weather clear",
        "gamerule minecraft:advance_time true",
        "gamerule minecraft:keep_inventory true",
        "difficulty normal",
        "worldborder center 0 0",
        f"worldborder set {BORDER_FIXTURE}",
        "scoreboard objectives add smp_obj dummy",
        "scoreboard objectives add smp_kills playerKillCount",
        f"scoreboard players set #smp_marker smp_obj {SCORE_FIXTURE}",
        "team add smp_team",
        "team modify smp_team color gold",
        "scoreboard objectives setdisplay sidebar smp_obj",
    ]


def phase_b_commands(map_id):
    """Commands that need the filled map id the bot produced in phase A."""
    return [
        "execute in minecraft:the_end run summon minecraft:end_crystal 132 64 124 {"
        + _named("smp_crystal_c", "SmpCrystalC", ",ShowBottom:1b") + "}",
        "summon minecraft:item_frame 104 66 116 {"
        + _named("smp_frame", "SmpFrame",
                 ',Pos:[104.5d,66.5d,116.03125d],block_pos:[I;104,66,116],Facing:3b,Fixed:1b,Item:{id:"minecraft:filled_map",count:1,components:{'
                 f'"minecraft:map_id":{map_id}}}' + "}}"),
        "summon minecraft:glow_item_frame 108 66 116 {"
        + _named("smp_glow_frame", "SmpGlowFrame", ",Pos:[108.5d,66.5d,116.03125d],block_pos:[I;108,66,116],Facing:3b,Fixed:1b") + "}",
        "execute in minecraft:the_end unless entity @e[type=minecraft:ender_dragon] run summon minecraft:ender_dragon 0 96 0 {NoAI:1b,PersistenceRequired:1b}",
        "execute in minecraft:the_end as @e[type=minecraft:ender_dragon] run data merge entity @s {Tags:[\"smp_dragon\"],NoAI:1b,PersistenceRequired:1b}",
        # A filled map as a chest item, next to the grid chest.
        "setblock %d %d %d minecraft:chest[facing=south]"
        '{Items:[{Slot:0b,id:"minecraft:filled_map",count:1,components:{'
        '"minecraft:map_id":%d}}]}' % (BE_POS["chest"][0], BE_POS["chest"][1],
                                   BE_POS["chest"][2] + 6, map_id),
    ]


# Commands run while the fixture bot is online (player-only state).
PLAYER_COMMANDS = [
    "tp SmpFixture 121 65 120",
    "clear SmpFixture",
    "item replace entity SmpFixture hotbar.8 with minecraft:diamond_sword[minecraft:enchantments={"
    '"minecraft:sharpness":5},minecraft:custom_name=\'{"text":"SmpBlade"}\'] 1',
    "give SmpFixture minecraft:cooked_beef 16",
    "give SmpFixture minecraft:shield 1",
    "item replace entity SmpFixture armor.head with minecraft:diamond_helmet",
    "item replace entity SmpFixture armor.chest with minecraft:diamond_chestplate",
    "item replace entity SmpFixture armor.legs with minecraft:diamond_leggings",
    "item replace entity SmpFixture armor.feet with minecraft:diamond_boots",
    "item replace entity SmpFixture weapon.offhand with minecraft:shield",
    "item replace entity SmpFixture hotbar.7 with minecraft:diamond_pickaxe[minecraft:enchantments={\"minecraft:efficiency\":4}]",
    "item replace entity SmpFixture weapon.mainhand with minecraft:map",
    "item replace entity SmpFixture enderchest.0 with minecraft:netherite_ingot 3",
    "recipe give SmpFixture *",
    "advancement grant SmpFixture everything",
    "experience set SmpFixture 17 levels",
    "team join smp_team SmpFixture",
    "scoreboard players set SmpFixture smp_obj 5",
]


# Interactions applied on BeichenMC during the 1000-tick hop.  Each entry is
# (evidence id, command).  Evidence ids are asserted on every later dump.
INTERACTION_COMMANDS = [
    ("chest_count", f"data modify block {_pos_cmd(BE_POS['chest'])} "
     f"Items[0].count set value {CHEST_COUNT_INTERACTED}"),
    ("score", f"scoreboard players set #smp_marker smp_obj {SCORE_INTERACTED}"),
    ("border", f"worldborder set {BORDER_INTERACTED}"),
    ("daylight", "gamerule minecraft:advance_time false"),
    ("clone_chest", f"clone {_pos_cmd(BE_POS['chest'])} {_pos_cmd(BE_POS['chest'])} "
     f"{_pos_cmd(CLONE_POS)}"),
    ("emerald_block", f"setblock {_pos_cmd(EMERALD_POS)} minecraft:emerald_block"),
    ("gold_fill", f"fill {GOLD_FILL[0]} {GOLD_FILL[1]} {GOLD_FILL[2]} "
     f"{GOLD_FILL[0] + 2} {GOLD_FILL[1]} {GOLD_FILL[2] + 2} minecraft:gold_block"),
    ("nether_ore", "execute in minecraft:the_nether run setblock "
     f"{_pos_cmd(NETHER_ORE_POS)} minecraft:emerald_ore"),
    ("end_diamond", "execute in minecraft:the_end run setblock "
     f"{_pos_cmd(END_DIAMOND_POS)} minecraft:diamond_block"),
    ("summon_cow", "summon minecraft:cow 176 65 120 {NoAI:1b,"
     + _named("smp_interact_cow", "SmpInteractCow") + "}"),
    ("kill_sacrifice", "kill @e[tag=smp_sacrifice]"),
    ("rename_cow", "data modify entity @e[tag=smp_cow,limit=1] CustomName set value "
     '\'{"text":"' + COW_NAME_INTERACTED + '"}\''),
    ("teleport_pig", "tp @e[tag=smp_pig] 145 65 121"),
    ("weather", "weather clear"),
    ("time_set", "time set day"),
]


# --------------------------------------------------------------------------
# WorldView: structured access to one dumped world directory.
# --------------------------------------------------------------------------

def entity_tree(entities):
    """Entities move between chunk roots and Passengers when they ride."""
    for entity in entities:
        yield entity
        if isinstance(entity, dict) and isinstance(entity.get("Passengers"), list):
            yield from entity_tree(entity["Passengers"])


class WorldView:
    """Reads one world copy: .dat files, block entities, entities, POI."""

    def __init__(self, root, anvil):
        self.root = Path(root)
        self.anvil = anvil
        self._dat_cache = {}
        self._text_cache = {}
        self._bes = None
        self._ents = None
        self._chunks_cache = {}

    # -- raw helpers ------------------------------------------------------
    def files_named(self, basename):
        return sorted(self.root.rglob(basename))

    def read_text(self, path) -> str:
        path = Path(path)
        if path not in self._text_cache:
            self._text_cache[path] = path.read_text(encoding="utf-8", errors="replace")
        return self._text_cache[path]

    def dat_by_basename(self, basename):
        """Plain dicts for every .dat with this basename (any dimension)."""
        out = []
        for f in self.files_named(basename):
            key = str(f)
            if key not in self._dat_cache:
                try:
                    self._dat_cache[key] = self.anvil.plain(
                        self.anvil.read_dat(f), True)
                except Exception as exc:  # corrupt is reported by the gate too
                    self._dat_cache[key] = {"__error__": str(exc)}
            out.append(self._dat_cache[key])
        return out

    def dat_json(self, basename):
        """Parsed JSON for files with this basename (stats/advancements)."""
        out = []
        for f in self.files_named(basename):
            try:
                out.append((f, json.loads(self.read_text(f))))
            except Exception as exc:
                out.append((f, {"__error__": str(exc)}))
        return out

    def dim_root(self, dim):
        name = dim.split(":")[-1]
        cand = self.root / "dimensions" / "minecraft" / name
        if cand.is_dir():
            return cand
        if dim == "minecraft:overworld":
            return self.root
        legacy = {"the_nether": "DIM-1", "the_end": "DIM1"}.get(name)
        if legacy and (self.root / legacy).is_dir():
            return self.root / legacy
        for hit in self.root.rglob(name):
            if hit.is_dir() and (hit / "region").is_dir():
                return hit
        return cand

    def _region_chunks(self, dim, subdir):
        """Yield (pos, chunk-plain) for region/entities/poi of a dimension."""
        base = self.dim_root(dim) / subdir
        if not base.is_dir():
            return
        for f in sorted(base.glob("*.mca")):
            for _, pos, chunk in self.anvil.iter_region_chunks(f):
                yield pos, self.anvil.plain(chunk, True)

    def block_entities(self):
        if self._bes is None:
            bes = []
            for dim in ("minecraft:overworld", "minecraft:the_nether",
                        "minecraft:the_end"):
                for pos, chunk in self._region_chunks(dim, "region"):
                    for be in chunk.get("block_entities") or []:
                        if isinstance(be, dict):
                            bes.append((dim, pos, be))
            self._bes = bes
        return self._bes

    def entities(self):
        if self._ents is None:
            ents = []
            for dim in ("minecraft:overworld", "minecraft:the_nether",
                        "minecraft:the_end"):
                for pos, chunk in self._region_chunks(dim, "entities"):
                    for ent in entity_tree(chunk.get("Entities") or []):
                        if isinstance(ent, dict):
                            ents.append((dim, pos, ent))
            self._ents = ents
        return self._ents

    def poi_at(self, pos):
        """Return all records at this coordinate in its own POI section."""
        x, y, z = pos
        for chunk_pos, chunk in self._region_chunks("minecraft:overworld", "poi"):
            if chunk_pos == (x // 16, z // 16):
                section = chunk.get("Sections", {}).get(str(y // 16), {})
                return [r for r in section.get("Records", []) if r.get("pos") == list(pos)]
        return []

    def be_at(self, dim, pos_tuple):
        for d, _cpos, be in self.block_entities():
            if d == dim and (be.get("x"), be.get("y"), be.get("z")) == tuple(pos_tuple):
                return be
        return None

    def entity_by_tag(self, tag):
        for _d, _p, ent in self.entities():
            if tag in (ent.get("Tags") or []):
                return ent
        return None

    def entity_by_id(self, entity_id):
        return [e for _d, _p, e in self.entities() if e.get("id") == entity_id]

    def block_at_contains(self, dim, pos, block_id, **properties):
        """Read the exact block, not just the presence of its palette entry."""
        x, y, z = pos
        cx, cz = x // 16, z // 16
        key = (dim, cx, cz)
        if key not in self._chunks_cache:
            path = self.dim_root(dim) / 'region' / f'r.{cx // 32}.{cz // 32}.mca'
            if not path.is_file():
                return False
            self._chunks_cache[key] = next((self.anvil.plain(chunk, True)
                for _, at, chunk in self.anvil.iter_region_chunks(path) if at == (cx, cz)), {})
        chunk = self._chunks_cache[key]
        for section in chunk.get('sections', []):
            if section.get('Y') != y // 16:
                continue
            states = section.get('block_states', {})
            palette = states.get('palette', [])
            if not palette:
                return False
            index = 0
            if len(palette) > 1:
                bits = max(4, (len(palette) - 1).bit_length())
                offset = ((y & 15) << 8) | ((z & 15) << 4) | (x & 15)
                word, slot = divmod(offset, 64 // bits)
                index = (states['data'][word] >> (slot * bits)) & ((1 << bits) - 1)
            entry = palette[index]
            attrs = {}
            if isinstance(entry, dict):
                attrs = entry.get('properties', entry.get('Properties', {}))
                entry = entry.get('id', entry.get('Name', entry.get('')))
            return entry == block_id and all(attrs.get(k) == v for k, v in properties.items())
        return False


# --------------------------------------------------------------------------
# Recursive search helpers over plain NBT values.
# --------------------------------------------------------------------------

def _stringify(value) -> str:
    return json.dumps(value, default=str)


def contains_item(value, item_id, min_count=None):
    """(found, count) for any {id: item_id, count: n} compound nested inside."""
    if isinstance(value, dict):
        if value.get("id") == item_id:
            count = value.get("count", 1)
            if min_count is None or (isinstance(count, int) and count >= min_count):
                return True, count if isinstance(count, int) else 1
        for v in value.values():
            found, count = contains_item(v, item_id, min_count)
            if found:
                return True, count
    elif isinstance(value, list):
        for v in value:
            found, count = contains_item(v, item_id, min_count)
            if found:
                return True, count
    return False, 0


def find_key(value, key):
    """First value stored under key anywhere inside value, else None."""
    if isinstance(value, dict):
        if key in value:
            return value[key]
        for v in value.values():
            hit = find_key(v, key)
            if hit is not None:
                return hit
    elif isinstance(value, list):
        for v in value:
            hit = find_key(v, key)
            if hit is not None:
                return hit
    return None


def text_of(value) -> str:
    """Text content of a CustomName-ish value across schema variants."""
    if value is None:
        return ""
    if isinstance(value, str):
        try:
            parsed = json.loads(value)
            return text_of(parsed)
        except Exception:
            return value
    if isinstance(value, dict):
        parts = [text_of(value[k]) for k in ("text", "extra") if k in value]
        return "".join(parts)
    if isinstance(value, list):
        return "".join(text_of(v) for v in value)
    return str(value)


# --------------------------------------------------------------------------
# Assertions.  Each returns None on success or an error string.
# ctx keys: phase ("v0"|"b1"|"b2"|"v1"), interacted (bool), map_ids (list).
# --------------------------------------------------------------------------

def _check_be(view, ctx, key):
    dim = "minecraft:overworld"
    pos = BE_POS.get(key) or SPECIAL_BE_POS.get(key)
    be = view.be_at(dim, pos)
    want = BE_ID_BY_KEY[key]
    if be is None:
        return f"missing block entity {key} ({want}) at {pos}"
    if be.get("id") != want:
        return f"block entity {key} at {pos} has id {be.get('id')!r}, want {want!r}"
    return None


def _be_content(view, ctx, key, item_id, min_count, desc):
    dim = "minecraft:overworld"
    pos = BE_POS.get(key) or SPECIAL_BE_POS.get(key)
    be = view.be_at(dim, pos)
    if be is None:
        return f"{desc}: block entity {key} missing at {pos}"
    found, count = contains_item(be, item_id, min_count)
    if not found:
        return f"{desc}: {item_id} (count>={min_count}) not found inside {key} at {pos}"
    return None


def player_progress(view):
    """Retain every earned criterion (same instant across JVM time zones)
    and every stat, not just a threshold count of completed advancements."""
    progress = {}
    for path, data in view.dat_json(BOT_UUID_STR + ".json"):
        if path.parent.name == "stats":
            progress["stats"] = data["stats"]
        elif path.parent.name == "advancements":
            entries = {}
            for key, entry in data.items():
                if key == "DataVersion":
                    continue
                criteria = {name: datetime.strptime(stamp, "%Y-%m-%d %H:%M:%S %z")
                            for name, stamp in entry.get("criteria", {}).items()}
                entries[key] = {**entry, "criteria": criteria}
            progress["advancements"] = entries
    return progress


def compare_progress(before, after, joined):
    for name, old in before["advancements"].items():
        new = after["advancements"].get(name)
        if not new or (old.get("done") and not new.get("done")):
            return f"lost advancement {name}"
        for criterion, instant in old["criteria"].items():
            if new["criteria"].get(criterion) != instant:
                return f"lost or retimed criterion {name}/{criterion}"
    for group, stats in before["stats"].items():
        for key, count in stats.items():
            current = after["stats"].get(group, {}).get(key)
            if current is None or current < count:
                return f"lost statistic {group}/{key}: {count} -> {current}"
    if joined:
        old = before["stats"].get("minecraft:custom", {})
        new = after["stats"].get("minecraft:custom", {})
        for key in ("minecraft:play_time", "minecraft:total_world_time", "minecraft:leave_game"):
            if new.get(key, 0) <= old.get(key, 0):
                return f"session did not advance {key}: {old.get(key)} -> {new.get(key)}"


def build_assertions():
    """[(id, description, fn(view, ctx) -> error|None)] for every hop."""
    checks = []

    def add(cid, desc, fn):
        checks.append((cid, desc, fn))

    # In 26.4 neither bed half is a block entity. Check both actual states.
    add("block.bed", "both south-facing bed halves survive",
        lambda v, c: None if all(v.block_at_contains(
            "minecraft:overworld", (158, 65, z), "minecraft:white_bed", facing="south", part=part)
            for z, part in ((104, "foot"), (105, "head"))) else "bed halves missing or changed")
    for key in BE_POS:
        if key == "bed":
            continue
        add(f"be.{key}", f"block entity {key} present with right id",
            (lambda k: lambda v, c: _check_be(v, c, k))(key))
    for key in SPECIAL_BE_POS:
        add(f"be.{key}", f"special block entity {key} present with right id",
            (lambda k: lambda v, c: _check_be(v, c, k))(key))
    def coverage(view, ctx):
        present = {be.get("id") for _, _, be in view.block_entities()}
        missing = EXPECTED_BE_IDS - present
        return f"missing block entity types: {sorted(missing)}" if missing else None

    add("be.coverage", "every expected persistent BE type is present on disk", coverage)

    def chest_count(v, c):
        be = v.be_at("minecraft:overworld", BE_POS["chest"])
        if be is None:
            return "chest missing (count check)"
        want = CHEST_COUNT_INTERACTED if c["interacted"] else CHEST_COUNT_FIXTURE
        found, count = contains_item(be, "minecraft:diamond")
        if not found:
            return "chest lost its diamonds"
        if count != want:
            return f"chest diamond count {count}, want {want} " \
                   f"(interacted={c['interacted']})"
        return None
    add("be.chest.count", "chest diamond count (fixture 3, interacted 7)", chest_count)
    add("be.chest.sword", "enchanted named sword survives inside chest",
        lambda v, c: _be_content(v, c, "chest", "minecraft:diamond_sword", 1, "chest sword"))
    add("be.nested.shulker", "nested shulker emerald x7 inside chest",
        lambda v, c: _be_content(v, c, "chest_nested", "minecraft:emerald", 7, "nested shulker"))
    add("be.nested.bundle", "bundle gold inside chest",
        lambda v, c: _be_content(v, c, "chest_nested", "minecraft:gold_ingot", 4, "nested bundle"))
    add("be.shulker.inner", "shulker-in-shulker dirt x64 survives",
        lambda v, c: _be_content(v, c, "shulker_box", "minecraft:dirt", 64, "shulker inner"))
    add("be.sign.text", "sign front text SMP-SIGN survives",
        lambda v, c: (None if "SMP-SIGN" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["sign"]) or {}))
            else "sign text SMP-SIGN missing"))
    add("be.hanging_sign.text", "hanging sign text SMP-HANGING survives",
        lambda v, c: (None if "SMP-HANGING" in _stringify(
            (v.be_at("minecraft:overworld", SPECIAL_BE_POS["hanging_sign"]) or {}))
            else "hanging sign text missing"))
    add("be.banner.pattern", "banner stripe_top pattern survives",
        lambda v, c: (None if "stripe_top" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["banner"]) or {}))
            else "banner pattern missing"))
    add("be.lectern.book", "lectern book written_book_content survives",
        lambda v, c: _be_content(v, c, "lectern", "minecraft:written_book", 1, "lectern book"))
    add("be.jukebox.record", "jukebox record survives",
        lambda v, c: _be_content(v, c, "jukebox", "minecraft:music_disc_cat", 1, "jukebox"))
    add("be.campfire.item", "campfire food item survives",
        lambda v, c: _be_content(v, c, "campfire", "minecraft:cooked_beef", 2, "campfire"))
    add("be.bookshelf.books", "chiseled bookshelf books survive",
        lambda v, c: _be_content(v, c, "chiseled_bookshelf", "minecraft:enchanted_book", 1, "bookshelf"))
    add("be.decorated_pot.sherds", "decorated pot sherds survive",
        lambda v, c: (None if "arms_up_pottery_sherd" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["decorated_pot"]) or {}))
            else "decorated pot sherds missing"))
    add("be.spawner.potentials", "spawner SpawnPotentials skeleton survives",
        lambda v, c: (None if "minecraft:skeleton" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["spawner"]) or {}))
            else "spawner potentials missing"))
    add("be.vault.rewarded", "vault rewarded_players history survives",
        lambda v, c: (None if find_key(
            v.be_at("minecraft:overworld", BE_POS["vault"]) or {}, "rewarded_players") == [[-1, 2, 3, 4]]
            else "vault rewarded_players missing"))
    add("be.beehive.or_bee", "beehive occupants or released tagged bee survives",
        lambda v, c: (None if (find_key(
            v.be_at("minecraft:overworld", BE_POS["beehive"]) or {}, "bees")
            or v.entity_by_tag("smp_bee"))
            else "beehive has neither occupants nor a tagged bee"))
    add("be.structure.name", "structure block name survives",
        lambda v, c: (None if "smp:fixture" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["structure_block"]) or {}))
            else "structure block name missing"))
    add("be.command.text", "command block Command text survives",
        lambda v, c: (None if "smp-fixture-cmd" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["command_block"]) or {}))
            else "command block text missing"))
    add("be.jigsaw.name", "jigsaw name survives",
        lambda v, c: (None if "smp:fixture" in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["jigsaw"]) or {}))
            else "jigsaw name missing"))
    add("be.shrieker.state", "shrieker vibration listener survives",
        lambda v, c: (None if "listener" in (
            v.be_at("minecraft:overworld", BE_POS["sculk_shrieker"]) or {})
            and find_key(v.be_at("minecraft:overworld", BE_POS["sculk_shrieker"]), "warning_level") == 2
            else "shrieker listener or warning level missing"))
    add("be.sensor.freq", "sculk sensor frequency survives",
        lambda v, c: (None if find_key(
            v.be_at("minecraft:overworld", BE_POS["sculk_sensor"]) or {},
            "last_vibration_frequency") == c["sensor_frequency"] and c["sensor_frequency"] in range(1, 16)
            else "sensor frequency absent or changed from the saved Vanilla value"))
    add("be.catalyst.cursors", "catalyst cursor list survives",
        lambda v, c: (None if "cursors" in (
            v.be_at("minecraft:overworld", BE_POS["sculk_catalyst"]) or {})
            else "catalyst cursor list missing"))
    add("be.brushable.loot", "suspicious sand loot survives",
        lambda v, c: (None if "archaeology/ocean_ruin_warm" in _stringify(
            v.be_at("minecraft:overworld", BE_POS["brushable"]) or {})
            else "brushable loot table missing"))
    add("be.skull.owner", "player head owner name survives",
        lambda v, c: (None if BOT_NAME in _stringify(
            (v.be_at("minecraft:overworld", BE_POS["skull"]) or {}))
            else "skull owner missing"))
    add("dim.nether.chest", "nether chest block entity survives",
        lambda v, c: (None if v.be_at("minecraft:the_nether", (52, 65, 52))
                      and v.be_at("minecraft:the_nether", (52, 65, 52)).get("id") == "minecraft:chest"
                      else "nether chest missing"))
    add("dim.nether.spawner", "nether spawner (blaze) survives",
        lambda v, c: (None if "minecraft:blaze" in _stringify(
            v.be_at("minecraft:the_nether", (60, 65, 52)) or {})
            else "nether spawner blaze missing"))
    add("dim.end.chest", "end chest block entity survives",
        lambda v, c: (None if v.be_at("minecraft:the_end", (112, 64, 112))
                      and v.be_at("minecraft:the_end", (112, 64, 112)).get("id") == "minecraft:chest"
                      else "end chest missing"))
    add("dim.end.gateway", "end gateway block entity survives",
        lambda v, c: (None if v.be_at("minecraft:the_end", (124, 64, 112))
                      and v.be_at("minecraft:the_end", (124, 64, 112)).get("id") == "minecraft:end_gateway"
                      else "end gateway missing"))
    add("dim.dragon_fight_dat", "dragon_fight.dat present",
        lambda v, c: None if v.files_named("ender_dragon_fight.dat") else "dragon_fight.dat missing")
    add("dim.dragon_entity", "ender dragon entity present in the end",
        lambda v, c: None if v.entity_by_id("minecraft:ender_dragon")
                      else "no ender_dragon entity saved")
    add("dim.dragon_flags", "the fixture dragon retains NoAI and PersistenceRequired",
        lambda v, c: None if any("smp_dragon" in e.get("Tags", []) and e.get("NoAI") == 1
                                 and e.get("PersistenceRequired") == 1
                                 for e in v.entity_by_id("minecraft:ender_dragon"))
                     else "the saved dragon or its AI/persistence flags changed")
    def check_home(v, c):
        records = v.poi_at((158, 65, 105))
        if len(records) != 1 or records[0].get("type") != "minecraft:home":
            return f"expected exactly one home POI at the bed head, found {records!r}"
        if records[0].get("free_tickets") != c["home_tickets"]:
            return f"bed POI availability changed: {records[0]!r}"
    add("poi.ow", "home POI at the bed head keeps its free tickets", check_home)
    add("be.beacon.power", "beacon keeps its selected primary effect",
        lambda v, c: None if (v.be_at("minecraft:overworld", BEACON_POS) or {}).get("primary_effect")
        == "minecraft:speed" else "beacon lost primary speed effect")

    for tag, _cmd, eid in ENTITY_SPECS:
        def _ent_check(v, c, t=tag, e=eid):
            if t == "smp_sacrifice" and c["interacted"]:
                return None  # absence is checked by interact.sacrifice_gone
            ent = v.entity_by_tag(t)
            if ent is None:
                return f"entity {t} ({e}) missing"
            if ent.get("id") != e:
                return f"entity {t} id {ent.get('id')!r}, want {e!r}"
            return None
        add(f"ent.{tag}", f"persistent entity {tag} survives", _ent_check)

    add("ent.villager.offer", "villager trade sells diamond survives",
        lambda v, c: (None if contains_item(v.entity_by_tag("smp_villager") or {},
                                             "minecraft:diamond", 3)[0]
                      else "villager diamond offer missing"))
    add("ent.villager.profession", "villager profession armorer survives",
        lambda v, c: (None if "armorer" in _stringify(v.entity_by_tag("smp_villager") or {})
                      else "villager profession missing"))
    def _villager(v):
        return v.entity_by_tag("smp_villager") or {}
    add("ent.villager.xp", "villager retains 70 XP",
        lambda v, c: None if _villager(v).get("Xp") == 70 else "villager XP changed")
    add("ent.villager.gossip", "villager remembers the bot's positive reputation",
        lambda v, c: None if any(g.get("Target") == BOT_UUID_INTS and g.get("Type") == "major_positive"
                                 and g.get("Value") == 20 for g in _villager(v).get("Gossips", []))
        else "villager reputation lost")
    def _villager_memories(v, c):
        memories = _villager(v).get("Brain", {}).get("memories", {})
        for key, value in (("last_slept", 77), ("last_woken", 78),
                           ("home", {"dimension": "minecraft:overworld", "pos": [158, 65, 105]})):
            if memories.get("minecraft:" + key, {}).get("value") != value:
                return f"villager memory {key} changed"
        return None
    add("ent.villager.memories", "villager sleep, wake and home memories survive", _villager_memories)
    add("ent.wolf.owner", "tamed wolf owner is the bot",
        lambda v, c: (None if _has_uuid_ints((v.entity_by_tag("smp_wolf") or {}).get("Owner"), BOT_UUID_INTS)
                      else "wolf owner missing"))
    add("ent.cat.owner", "tamed cat owner is the bot",
        lambda v, c: (None if _has_uuid_ints(v.entity_by_tag("smp_cat") or {}, BOT_UUID_INTS)
                      else "cat owner missing"))
    def mount_slots(view, tag, expected):
        cargo = (view.entity_by_tag(tag) or {}).get("Items", [])
        actual = [(s.get("Slot"), s.get("id"), s.get("count", 1)) for s in cargo]
        if len(actual) != len(expected) or not all(item in actual for item in expected):
            return f"{tag} cargo shifted or changed: {actual}"
        return None
    add("ent.donkey.cargo", "donkey keeps both sparse cargo slots",
        lambda v, c: mount_slots(v, "smp_donkey", [(1, "minecraft:diamond", 5), (14, "minecraft:emerald", 9)]))
    add("ent.llama.cargo", "llama keeps cargo in last slot for its strength",
        lambda v, c: mount_slots(v, "smp_llama", [(5, "minecraft:gold_ingot", 7)]))
    add("ent.llama.variant", "brown llama keeps its numeric coat",
        lambda v, c: None if (v.entity_by_tag("smp_llama") or {}).get("Variant") == 2
                     else "llama coat missing or changed")
    add("ent.parrot.owner", "tamed parrot owner is the bot",
        lambda v, c: None if _has_uuid_ints((v.entity_by_tag("smp_parrot") or {}).get("Owner"), BOT_UUID_INTS)
                     else "parrot owner missing")
    add("ent.camel.saddle", "camel saddle survives",
        lambda v, c: None if contains_item(v.entity_by_tag("smp_camel") or {}, "minecraft:saddle", 1)[0]
                     else "camel saddle missing")
    add("ent.chest_boat.items", "chest boat cargo survives",
        lambda v, c: None if contains_item(v.entity_by_tag("smp_chest_boat") or {}, "minecraft:quartz", 19)[0]
                     else "chest boat cargo missing")
    add("ent.horse.saddle", "horse saddle item survives",
        lambda v, c: (None if contains_item(v.entity_by_tag("smp_horse") or {},
                                             "minecraft:saddle", 1)[0]
                      else "horse saddle missing"))
    add("ent.husk.armor", "husk iron armor survives",
        lambda v, c: (None if contains_item(v.entity_by_tag("smp_husk") or {},
                                             "minecraft:iron_chestplate", 1)[0]
                      else "husk chestplate missing"))
    add("ent.stand.attributes", "armor stand retains its saved living attributes",
        lambda v, c: None if {"minecraft:armor", "minecraft:armor_toughness", "minecraft:movement_speed"}
                     <= {a["id"] for a in (v.entity_by_tag("smp_stand") or {}).get("attributes", [])}
                     else "the armor stand lost its living attributes")
    add("ent.stand.helmet", "armor stand diamond helmet survives",
        lambda v, c: (None if contains_item(v.entity_by_tag("smp_stand") or {},
                                             "minecraft:diamond_helmet", 1)[0]
                      else "armor stand helmet missing"))
    add("ent.boat.rider", "boat passenger baby zombie survives",
        lambda v, c: (None if "smp_boat_rider" in _stringify((v.entity_by_tag("smp_boat") or {}).get("Passengers"))
                      else "boat rider missing"))
    add("ent.minecart.items", "chest minecart diamond x6 survives",
        lambda v, c: (None if contains_item(v.entity_by_tag("smp_minecart") or {},
                                             "minecraft:diamond", 6)[0]
                      else "minecart diamonds missing"))
    add("ent.frame.map_item", "phase-B item frame with filled map survives",
        lambda v, c: (None if v.entity_by_tag("smp_frame")
                      and contains_item(v.entity_by_tag("smp_frame"),
                                        "minecraft:filled_map", 1)[0]
                      else "item frame / its map missing"))
    add("ent.cow.name", "smp_cow CustomName phase-aware",
        lambda v, c: (None if (COW_NAME_INTERACTED if c["interacted"] else COW_NAME_FIXTURE)
                      in text_of((v.entity_by_tag("smp_cow") or {}).get("CustomName"))
                      else "cow CustomName wrong/missing"))

    # -- player state -----------------------------------------------------
    def player_dat(v):
        # A different player's file must never stand in for the fixture bot.
        return next(iter(v.dat_by_basename(BOT_UUID_STR + ".dat")), None)

    def player_check(v, c):
        dat = player_dat(v)
        if dat is None:
            return "fixture player .dat missing"
        if "__error__" in dat:
            return f"player .dat corrupt: {dat['__error__']}"
        return None

    add("player.dat", "fixture player data file present and parses", player_check)
    add("player.inv.sword", "player inventory keeps named diamond sword",
        lambda v, c: (None if contains_item(player_dat(v) or {}, "minecraft:diamond_sword", 1)[0]
                      and "SmpBlade" in _stringify(player_dat(v) or {})
                      else "player diamond sword / SmpBlade missing"))
    add("player.inv.armor", "player armor keeps diamond helmet",
        lambda v, c: (None if contains_item(player_dat(v) or {}, "minecraft:diamond_helmet", 1)[0]
                      else "player diamond helmet missing"))
    add("player.ender", "ender chest netherite_ingot x3 survives",
        lambda v, c: (None if contains_item(find_key(player_dat(v) or {}, "EnderItems") or {},
                                             "minecraft:netherite_ingot", 3)[0]
                      else "EnderItems netherite missing"))
    add("player.xp", "player XpLevel 17 survives",
        lambda v, c: (None if find_key(player_dat(v) or {}, "XpLevel") == 17
                      else "XpLevel missing/not 17"))
    add("player.recipes", "recipe book state present in player data",
        lambda v, c: (None if _has_recipe_state(player_dat(v) or {})
                      else "no recipe state found in player data"))

    def stats_check(v, c):
        for _f, data in v.dat_json(BOT_UUID_STR + ".json"):
            mined = (data.get("stats") or {}).get("minecraft:mined") or {}
            if mined.get("minecraft:dirt", 0) > 0:
                return None
        return "stats file missing or all-zero (dig stat not recorded)"
    add("player.stats", "stats recorded (mined block)", stats_check)

    def adv_check(v, c):
        for _f, data in v.dat_json(BOT_UUID_STR + ".json"):
            if not isinstance(data, dict):
                continue
            done = sum(1 for e in data.values()
                       if isinstance(e, dict) and e.get("done") is True)
            if done >= 10:
                return None
        return "advancements file missing or <10 completed"
    # stats and advancements share the <uuid>.json basename in different
    # folders; dat_json returns both, each check scans for its own shape.
    add("player.advancements", "advancements granted (everything)", adv_check)
    def progress_check(v, c):
        current = player_progress(v)
        if not current.get("stats") or not current.get("advancements"):
            return "missing player progress"
        c["progress"] = current
        if c["previous_progress"] is not None:
            return compare_progress(c["previous_progress"], current, c["joined"])
    add("player.progress", "all criteria, award times and player statistics persist", progress_check)

    def score_check(v, c):
        for dat in v.dat_by_basename("scoreboard.dat"):
            want = SCORE_INTERACTED if c["interacted"] else SCORE_FIXTURE
            if _score_value(dat, "smp_obj", "#smp_marker") == want:
                return None
        return "scoreboard marker value wrong/missing"
    add("score.marker", "scoreboard #smp_marker phase-aware", score_check)
    add("score.team", "scoreboard team smp_team present",
        lambda v, c: (None if any("smp_team" in _stringify(d)
                                   for d in v.dat_by_basename("scoreboard.dat"))
                      else "smp_team missing from scoreboard.dat"))
    add("score.objective", "scoreboard objectives present",
        lambda v, c: (None if any("smp_kills" in _stringify(d)
                                   for d in v.dat_by_basename("scoreboard.dat"))
                      else "smp_kills objective missing"))

    def border_check(v, c):
        want = BORDER_INTERACTED if c["interacted"] else BORDER_FIXTURE
        if _overworld_border(v).get("size") != want:
            return f"overworld border size wrong/missing (want {want})"
    add("worldborder.size", "world border size phase-aware", border_check)
    add("worldborder.center", "world border center present",
        lambda v, c: (None if _overworld_border(v).get("center_x") == 0.5
                      and _overworld_border(v).get("center_z") == 0.5
                      else "overworld border center changed"))
    add("gamerule.keep_inventory", "keepInventory=true persists",
        lambda v, c: (None if _gamerule(v, "keepInventory") == "true"
                      else "keepInventory not true"))
    add("gamerule.daylight", "doDaylightCycle phase-aware",
        lambda v, c: (None if _gamerule(v, "doDaylightCycle") ==
                      ("false" if c["interacted"] else "true")
                      else "doDaylightCycle wrong/missing"))
    add("maps.dat", "filled map data files present",
        lambda v, c: (None if _map_dats(v, c) else "no data/minecraft/maps/<id>.dat files"))
    add("maps.frame_id", "item frame references a surviving map id",
        lambda v, c: (None if _frame_map_ok(v, c) else "frame map id has no map data"))

    # -- interaction-only expectations (checked when interacted) ----------
    def interacted_only(fn):
        def wrapped(v, c):
            if not c["interacted"]:
                return None
            return fn(v, c)
        return wrapped

    add("interact.emerald_block", "interact setblock emerald_block persisted",
        interacted_only(lambda v, c: None if v.block_at_contains(
            "minecraft:overworld", EMERALD_POS, "minecraft:emerald_block")
            else "emerald_block missing at interact pos"))
    def gold_fill(v, c):
        x, y, z = GOLD_FILL
        for dx in range(3):
            for dz in range(3):
                pos = (x + dx, y, z + dz)
                if not v.block_at_contains("minecraft:overworld", pos, "minecraft:gold_block"):
                    return f"gold fill missing at {pos}"
    add("interact.gold_fill", "all nine cross-chunk gold blocks persisted", interacted_only(gold_fill))

    def clone_chest(v, c):
        src = v.be_at("minecraft:overworld", BE_POS["chest"])
        cloned = v.be_at("minecraft:overworld", CLONE_POS)
        if not src or not cloned or cloned.get("id") != "minecraft:chest":
            return "source or cloned chest is missing"
        if not src.get("Items") or cloned.get("Items") != src["Items"]:
            return "cloned chest differs from source slots, counts or components"
    add("interact.clone_chest", "clone preserves every stack and component", interacted_only(clone_chest))
    add("interact.nether_ore", "nether emerald_ore persisted",
        interacted_only(lambda v, c: None if v.block_at_contains(
            "minecraft:the_nether", NETHER_ORE_POS, "minecraft:emerald_ore")
            else "nether emerald_ore missing"))
    add("interact.end_diamond", "end diamond_block persisted",
        interacted_only(lambda v, c: None if v.block_at_contains(
            "minecraft:the_end", END_DIAMOND_POS, "minecraft:diamond_block")
            else "end diamond_block missing"))
    add("interact.summon_cow", "interact-summoned cow persisted",
        interacted_only(lambda v, c: None if v.entity_by_tag("smp_interact_cow")
                        else "interact cow missing"))
    add("interact.sacrifice_gone", "killed sacrifice chicken stays gone",
        interacted_only(lambda v, c: "sacrifice chicken still present"
                        if v.entity_by_tag("smp_sacrifice") else None))
    add("interact.crystal_c", "phase-B end crystal C persisted",
        lambda v, c: None if v.entity_by_tag("smp_crystal_c")
                      else "crystal C missing")
    return checks


def _has_uuid_ints(value, ints):
    """True if the int array [I; ints...] appears anywhere inside value."""
    def walk(v):
        if isinstance(v, list):
            plain = [x[1] if isinstance(x, tuple) and len(x) == 2 else x for x in v]
            if plain == ints:
                return True
            return any(walk(x) for x in v)
        if isinstance(v, dict):
            return any(walk(x) for x in v.values())
        return False
    return walk(value)


def _has_recipe_state(playerdat):
    """Recipe-unlock state exists and is non-empty somewhere in player NBT."""
    def walk(v, key_hint=False):
        if isinstance(v, dict):
            for k, val in v.items():
                hint = key_hint or "recipe" in str(k).lower()
                if hint and val:
                    return True
                if walk(val, hint):
                    return True
            return False
        if isinstance(v, list):
            return any(walk(x, key_hint) for x in v)
        return False
    return walk(playerdat)


def _score_value(scoreboard_dat, objective, fake_player):
    """Scoreboard.dat value for a fake player, across schema variants.

    Vanilla 26.x stores a list of entries
    [{Name|name, objective, score|value}]; older shapes nest by player.
    """
    entries = find_key(scoreboard_dat, "PlayerScores") or find_key(scoreboard_dat, "entries")
    if isinstance(entries, list):
        for e in entries:
            if isinstance(e, dict):
                name = e.get("Name") or e.get("name")
                obj = e.get("Objective", e.get("objective"))
                if name == fake_player and obj == objective:
                    val = e.get("Score", e.get("score", e.get("value")))
                    return val if isinstance(val, int) else None
    # Nested shape fallback: {"#smp_marker": {"smp_obj": 4242}}
    def walk(v):
        if isinstance(v, dict):
            if fake_player in v:
                sub = v[fake_player]
                if isinstance(sub, dict) and isinstance(sub.get(objective), int):
                    return sub[objective]
                if isinstance(sub, int):
                    return sub
            for x in v.values():
                hit = walk(x)
                if hit is not None:
                    return hit
        elif isinstance(v, list):
            for x in v:
                hit = walk(x)
                if hit is not None:
                    return hit
        return None
    return walk(scoreboard_dat)


def _overworld_border(view):
    for f in view.files_named("world_border.dat"):
        if "overworld" in f.parts:
            return view.anvil.plain(view.anvil.read_dat(f), True)["data"]
    return {}


def _gamerule(view, name):
    key = {"keepInventory": "minecraft:keep_inventory", "doDaylightCycle": "minecraft:advance_time"}[name]
    for dat in view.dat_by_basename("game_rules.dat"):
        value = find_key(dat, key)
        if value in (0, 1):
            return str(bool(value)).lower()


def map_ids(world):
    return sorted(int(f.stem) for f in (world / "data/minecraft/maps").glob("*.dat")
                  if f.stem.isdigit())


def _map_dats(view, ctx):
    want = ctx.get("map_ids") or []
    return [n for n in map_ids(view.root) if not want or n in want]


def _frame_map_ok(view, ctx):
    frame = view.entity_by_tag("smp_frame")
    if frame is None:
        return False
    item = find_key(frame, "Item") or {}
    map_id = item.get("id")
    comp = item.get("components") or {}
    mid = comp.get("minecraft:map_id") if isinstance(comp, dict) else None
    return map_id == "minecraft:filled_map" and mid in _map_dats(view, ctx)
