//! End-to-end verification of native `.zip` datapacks and datapack loot tables:
//! - `.zip` discovery, `/datapack list|enable|disable` (including `file/` alias), `/reload`,
//!   and dynamic tab completion for `/datapack` and `/loot`.
//! - Block break, `/loot mine`, mob death, and chest container unpack against `.zip` loot
//!   tables, `pack.mcmeta` `overlays` + `filter.block`, nested pack subtables, pack
//!   `context_int_provider`, bare-string item modifier refs, and custom predicates with
//!   `weather_check` / `time_check` / `entity_scores`.
//! - Inline JSON and SNBT loot tables in `/loot`.
//! - `execute if predicate` and `@e[predicate=...]` evaluating weather/time/score predicates
//!   loaded from a `.zip` datapack.
//! - Worldgen `.zip` datapack loading through `RegistrySet` and `WorldgenData`.

use std::fs;
use std::path::Path;

use beichen_player::entity::store::EntData;
use beichen_server::command::suggest::suggest;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_data::pack::zip::build_zip;

const PLAYER: &str = "ZipLootPlayer";

fn write_zip_pack(world: &Path, filename: &str, entries: &[(&str, &str)]) {
    let dir = world.join("datapacks");
    fs::create_dir_all(&dir).expect("datapacks dir");
    let raw: Vec<(&str, &[u8], bool)> = entries
        .iter()
        .map(|(path, body)| (*path, body.as_bytes(), true))
        .collect();
    let bytes = build_zip(&raw);
    fs::write(dir.join(filename), bytes).expect("write zip pack");
}

fn boot_with_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, PLAYER);
    srv.tp(PLAYER, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn suggestions(srv: &TestServer, cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = suggest(&srv.server, cmd, 1)
        .map(|s| s.suggestions.into_iter().map(|e| e.text).collect())
        .unwrap_or_default();
    out.sort();
    out
}

fn count_item_in_inv(srv: &TestServer, player: &str, item_id: &str) -> i32 {
    srv.player(player)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .filter(|s| s.item.name() == item_id)
        .map(|s| s.count)
        .sum()
}

fn ground_drops(srv: &TestServer) -> Vec<(String, i32)> {
    let mut drops: Vec<(String, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
            _ => None,
        })
        .collect();
    drops.sort();
    drops
}

#[test]
fn zip_datapack_lifecycle_commands_alias_and_tab_completion() {
    let (mut srv, _c) = boot_with_player();
    let world = srv.server.core.config.world_dir.clone();

    write_zip_pack(
        &world,
        "zpack.zip",
        &[
            (
                "pack.mcmeta",
                r#"{"pack":{"min_format":1,"max_format":200,"description":"zip test pack"}}"#,
            ),
            (
                "data/ztest/function/ping.mcfunction",
                "data modify storage ztest:out ok set value 1\n",
            ),
            (
                "data/ztest/predicate/always.json",
                r#"{"condition":"minecraft:random_chance","chance":1.0}"#,
            ),
            (
                "data/ztest/item_modifier/five.json",
                r#"{"function":"minecraft:set_count","count":5}"#,
            ),
            (
                "data/ztest/loot_table/chests/reward.json",
                r#"{"type":"minecraft:chest","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","functions":[{"function":"minecraft:set_count","count":3}]}]}]}"#,
            ),
            (
                "data/ztest/enchantment/strike.json",
                r##"{"description":"Strike","supported_items":"#minecraft:enchantable/weapon","weight":1,"max_level":1,"min_cost":{"base":1,"per_level_above_first":0},"max_cost":{"base":1,"per_level_above_first":0},"anvil_cost":1,"slots":["mainhand"]}"##,
            ),
        ],
    );

    srv.cmd("reload");

    // All registries loaded from the `.zip` archive.
    assert!(srv.server.core.functions.has(&"ztest:ping".parse().unwrap()));
    assert!(srv.server.core.predicates.get(&"ztest:always".parse().unwrap()).is_some());
    assert!(srv.server.core.item_modifiers.get(&"ztest:five".parse().unwrap()).is_some());
    assert!(srv.server.core.loot_tables.get("ztest:chests/reward").is_some());
    assert!(srv.server.core.enchantments.get("ztest:strike").is_some());

    // `/datapack list` reports the zip pack as enabled.
    let listed = srv.cmd("datapack list enabled");
    assert!(listed.contains("zpack.zip"), "expected zpack.zip in enabled list: {listed}");

    // Tab completion suggests the custom loot table and filters `/datapack` by state.
    let loot_sugs = suggestions(&srv, &format!("loot give {PLAYER} loot ztest:"));
    assert!(
        loot_sugs.contains(&"ztest:chests/reward".to_string()),
        "expected ztest:chests/reward in loot suggestions: {loot_sugs:?}"
    );
    let disable_sugs = suggestions(&srv, "datapack disable ");
    assert!(disable_sugs.contains(&"zpack.zip".to_string()), "{disable_sugs:?}");
    let enable_sugs = suggestions(&srv, "datapack enable ");
    assert!(!enable_sugs.contains(&"zpack.zip".to_string()), "{enable_sugs:?}");

    // Rolling the custom `.zip` loot table gives 3 diamonds.
    let before = count_item_in_inv(&srv, PLAYER, "minecraft:diamond");
    let out = srv.cmd(&format!("loot give {PLAYER} loot ztest:chests/reward"));
    assert!(out.contains("Dropped 3 "), "{out}");
    assert_eq!(count_item_in_inv(&srv, PLAYER, "minecraft:diamond"), before + 3);

    // Disable using the `file/` alias -> everything unloads cleanly.
    let disabled = srv.cmd("datapack disable file/zpack.zip");
    assert_eq!(disabled, "Disabling data pack zpack.zip\nReloading!");
    assert!(!srv.server.core.functions.has(&"ztest:ping".parse().unwrap()));
    assert!(srv.server.core.predicates.get(&"ztest:always".parse().unwrap()).is_none());
    assert!(srv.server.core.item_modifiers.get(&"ztest:five".parse().unwrap()).is_none());
    assert!(srv.server.core.loot_tables.get("ztest:chests/reward").is_none());
    assert!(srv.server.core.enchantments.get("ztest:strike").is_none());

    // Tab completion flips to suggest `zpack.zip` for `enable`, not `disable`.
    assert!(suggestions(&srv, "datapack enable ").contains(&"zpack.zip".to_string()));
    assert!(!suggestions(&srv, "datapack disable ").contains(&"zpack.zip".to_string()));
    assert!(
        !suggestions(&srv, &format!("loot give {PLAYER} loot ztest:"))
            .contains(&"ztest:chests/reward".to_string())
    );

    // Re-enable using the `file/` alias -> everything reloads cleanly.
    let enabled = srv.cmd("datapack enable file/zpack.zip");
    assert_eq!(enabled, "Enabling data pack zpack.zip\nReloading!");
    assert!(srv.server.core.loot_tables.get("ztest:chests/reward").is_some());
    assert!(srv.server.core.functions.has(&"ztest:ping".parse().unwrap()));
}

#[test]
fn zip_loot_overrides_blocks_mobs_chests_overlays_and_filters() {
    let (mut srv, mut c) = boot_with_player();
    let world = srv.server.core.config.world_dir.clone();

    write_zip_pack(
        &world,
        "overhaul.zip",
        &[
            (
                "pack.mcmeta",
                r#"{
                    "pack": {"min_format": 1, "max_format": 200, "description": "loot overhaul"},
                    "overlays": {
                        "entries": [
                            {"directory": "overlay_26", "min_format": 100, "max_format": 200}
                        ]
                    },
                    "filter": {
                        "block": [
                            {"namespace": "minecraft", "path": "loot_table/blocks/dirt\\.json"}
                        ]
                    }
                }"#,
            ),
            // Base stone table (superseded by overlay_26 -> emerald).
            (
                "data/minecraft/loot_table/blocks/stone.json",
                r#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:iron_ingot"}]}]}"#,
            ),
            // Overlay stone table -> drops emerald.
            (
                "overlay_26/data/minecraft/loot_table/blocks/stone.json",
                r#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:emerald"}]}]}"#,
            ),
            // Pack-defined context_int_provider -> constant 2.
            (
                "data/custom/context_int_provider/two.json",
                r#"{"type":"minecraft:constant","value":2}"#,
            ),
            // Nested custom subtable referenced from zombie death table.
            (
                "data/custom/loot_table/sub/bonus.json",
                r#"{"type":"minecraft:entity","pools":[{"rolls":"custom:two","entries":[{"type":"minecraft:item","name":"minecraft:gold_ingot"}]}]}"#,
            ),
            // Custom predicate checking weather, time, and entity score.
            (
                "data/custom/predicate/storm_bonus.json",
                r#"{
                    "condition": "minecraft:all_of",
                    "terms": [
                        {"condition": "minecraft:weather_check", "raining": true},
                        {"condition": "minecraft:time_check", "value": {"min": 1000, "max": 5000}, "period": 24000},
                        {"condition": "minecraft:entity_scores", "entity": "this", "scores": {"tier": {"min": 3}}}
                    ]
                }"#,
            ),
            // Override zombie table: always drops 1 netherite_scrap + conditional nested subtable.
            (
                "data/minecraft/loot_table/entities/zombie.json",
                r#"{
                    "type": "minecraft:entity",
                    "pools": [
                        {"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:netherite_scrap"}]},
                        {
                            "rolls": 1,
                            "conditions": [{"condition": "minecraft:reference", "name": "custom:storm_bonus"}],
                            "entries": [{"type": "minecraft:loot_table", "value": "custom:sub/bonus"}]
                        }
                    ]
                }"#,
            ),
            // Bare-string item modifier ref used by custom chest table.
            (
                "data/custom/item_modifier/plus_one.json",
                r#"{"function":"minecraft:set_count","count":1,"add":true}"#,
            ),
            // Custom chest table: 4 amethyst_shard + bare-string modifier ref -> 5 amethyst_shard.
            (
                "data/custom/loot_table/chests/vault_stash.json",
                r#"{
                    "type": "minecraft:chest",
                    "pools": [{
                        "rolls": 1,
                        "entries": [{
                            "type": "minecraft:item",
                            "name": "minecraft:amethyst_shard",
                            "functions": [
                                {"function": "minecraft:set_count", "count": 4},
                                "custom:plus_one"
                            ]
                        }]
                    }]
                }"#,
            ),
        ],
    );

    srv.cmd("reload");

    // 1. Survival block break uses the `.zip` overlay (`minecraft:blocks/stone` -> emerald).
    srv.player_mut(PLAYER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(PLAYER, "wooden_pickaxe", 1);
    c.hold(&mut srv, "wooden_pickaxe");
    let stone_pos = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    c.dig(&mut srv, stone_pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(c.block_at(stone_pos), Some("minecraft:air"));
    let drops = ground_drops(&srv);
    assert!(
        drops.iter().any(|(n, _)| n == "minecraft:emerald"),
        "expected overlay emerald drop from stone, got {drops:?}"
    );
    assert!(
        !drops.iter().any(|(n, _)| n == "minecraft:cobblestone" || n == "minecraft:iron_ingot"),
        "base/vanilla stone drop should be overridden by overlay, got {drops:?}"
    );

    // 2. `/loot mine` reads the same overridden stone table.
    srv.cmd("setblock 2 201 0 minecraft:stone");
    let before_emeralds = count_item_in_inv(&srv, PLAYER, "minecraft:emerald");
    let out = srv.cmd(&format!("loot give {PLAYER} mine 2 201 0"));
    assert!(out.contains("from loot table minecraft:blocks/stone"), "{out}");
    assert_eq!(count_item_in_inv(&srv, PLAYER, "minecraft:emerald"), before_emeralds + 1);

    // 3. `filter.block` masked `minecraft:blocks/dirt`: breaking dirt drops nothing,
    //    and `/loot` rejects the filtered table ID.
    let dirt_pos = BlockPos::new(2, 201, 1);
    srv.cmd("setblock 2 201 1 minecraft:dirt");
    c.sync(&mut srv, 2);
    let drops_before_dirt = ground_drops(&srv).len();
    c.dig(&mut srv, dirt_pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(c.block_at(dirt_pos), Some("minecraft:air"));
    assert_eq!(
        ground_drops(&srv).len(),
        drops_before_dirt,
        "filtered dirt table should drop nothing"
    );
    let filtered_err = srv.cmd(&format!("loot give {PLAYER} loot minecraft:blocks/dirt"));
    assert!(
        filtered_err.contains("Can't find element 'minecraft:blocks/dirt'"),
        "expected filtered table rejection: {filtered_err}"
    );
    assert!(
        !suggestions(&srv, &format!("loot give {PLAYER} loot minecraft:blocks/di"))
            .contains(&"minecraft:blocks/dirt".to_string())
    );

    // 4. Mob death: clear weather & time 0 -> only base netherite_scrap (no bonus gold_ingot).
    srv.cmd("scoreboard objectives add tier dummy");
    srv.cmd("weather clear");
    srv.cmd("time set 0");
    srv.tick_n(2);
    let kill_zombie = |srv: &mut TestServer, set_tier: Option<i32>| -> Vec<(String, i32)> {
        let before_z: Vec<i32> = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
            .map(|e| e.eid)
            .collect();
        srv.cmd("summon minecraft:zombie 1.5 201 1.5 {NoAI:1b,PersistenceRequired:1b}");
        srv.tick_n(2);
        let z_eid = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| !e.removed && e.kind.type_name() == "minecraft:zombie" && !before_z.contains(&e.eid))
            .map(|e| e.eid)
            .expect("zombie spawned");
        if let Some(score) = set_tier {
            let uuid = srv.server.entity_of(z_eid).unwrap().uuid.to_string();
            srv.cmd(&format!("scoreboard players set {uuid} tier {score}"));
        }
        let before_items: Vec<i32> = srv.item_entities().into_iter().map(|(e, _)| e).collect();
        let player_eid = srv.eid(PLAYER);
        hurt_mob(
            &mut srv.server,
            z_eid,
            &mk_simple_source("minecraft:player_attack"),
            1000.0,
            Some(player_eid),
        );
        srv.tick_n(2);
        let mut out: Vec<(String, i32)> = srv
            .item_entities()
            .into_iter()
            .filter(|(e, _)| !before_items.contains(e))
            .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
                EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
                _ => None,
            })
            .collect();
        out.sort();
        out
    };

    let clear_drops = kill_zombie(&mut srv, Some(5));
    assert!(
        clear_drops.iter().any(|(n, _)| n == "minecraft:netherite_scrap"),
        "overridden zombie table must drop netherite_scrap: {clear_drops:?}"
    );
    assert!(
        !clear_drops.iter().any(|(n, _)| n == "minecraft:gold_ingot"),
        "bonus subtable must not trigger in clear weather at time 0: {clear_drops:?}"
    );

    // Now set rain + time 2000 + zombie tier=5 -> nested subtable triggers and rolls `custom:two` = 2 gold_ingot!
    srv.cmd("weather rain");
    srv.cmd("time set 2000");
    srv.tick_n(2);
    let storm_drops = kill_zombie(&mut srv, Some(5));
    let gold_total: i32 = storm_drops
        .iter()
        .filter(|(n, _)| n == "minecraft:gold_ingot")
        .map(|(_, c)| *c)
        .sum();
    assert_eq!(
        gold_total, 2,
        "expected 2 gold_ingot from nested subtable + context_int_provider: {storm_drops:?}"
    );

    // 5. Chest container with `LootTable:"custom:chests/vault_stash"` unpacks on open.
    let chest_pos = BlockPos::new(0, 201, 2);
    srv.cmd(r#"setblock 0 201 2 minecraft:chest{LootTable:"custom:chests/vault_stash"}"#);
    c.sync(&mut srv, 2);
    c.place(&mut srv, chest_pos, 1);
    c.sync(&mut srv, 2);
    let be = srv
        .server
        .overworld()
        .world
        .block_entity(chest_pos)
        .expect("chest block entity");
    let chest_stacks = beichen_world::items_nbt::items_from_be(be, 27);
    let amethyst_total: i32 = chest_stacks
        .iter()
        .filter(|s| !s.is_empty() && s.item.name() == "minecraft:amethyst_shard")
        .map(|s| s.count)
        .sum();
    assert_eq!(
        amethyst_total, 5,
        "expected 5 amethyst_shard (4 + bare-string modifier +1), got {chest_stacks:?}"
    );
}

#[test]
fn inline_loot_tables_json_and_snbt_in_loot_command() {
    let (mut srv, _c) = boot_with_player();

    // SNBT inline loot table (unquoted keys + spaces).
    let before_dia = count_item_in_inv(&srv, PLAYER, "minecraft:diamond");
    let out_snbt = srv.cmd(&format!(
        r#"loot give {PLAYER} loot {{pools:[{{rolls: 1, entries: [{{type: "minecraft:item", name: "minecraft:diamond"}}]}}]}}"#
    ));
    assert!(out_snbt.contains("Dropped 1 "), "{out_snbt}");
    assert_eq!(count_item_in_inv(&srv, PLAYER, "minecraft:diamond"), before_dia + 1);

    // JSON inline loot table (quoted keys + spaces).
    let before_em = count_item_in_inv(&srv, PLAYER, "minecraft:emerald");
    let out_json = srv.cmd(&format!(
        r#"loot give {PLAYER} loot {{"pools": [{{"rolls": 2, "entries": [{{"type": "minecraft:item", "name": "minecraft:emerald"}}]}}]}}"#
    ));
    assert!(out_json.contains("Dropped 2 "), "{out_json}");
    assert_eq!(count_item_in_inv(&srv, PLAYER, "minecraft:emerald"), before_em + 2);
}

#[test]
fn execute_if_predicate_and_selector_evaluate_weather_time_scores_from_zip() {
    let (mut srv, _c) = boot_with_player();
    let world = srv.server.core.config.world_dir.clone();

    write_zip_pack(
        &world,
        "conds.zip",
        &[
            (
                "pack.mcmeta",
                r#"{"pack":{"min_format":1,"max_format":200,"description":"predicates"}}"#,
            ),
            (
                "data/ctest/predicate/is_raining.json",
                r#"{"condition":"minecraft:weather_check","raining":true}"#,
            ),
            (
                "data/ctest/predicate/noon.json",
                r#"{"condition":"minecraft:time_check","value":{"min":5500,"max":6500},"period":24000}"#,
            ),
            (
                "data/ctest/predicate/high_score.json",
                r#"{"condition":"minecraft:entity_scores","entity":"this","scores":{"pts":{"min":10}}}"#,
            ),
        ],
    );

    srv.cmd("reload");
    srv.cmd("weather clear");
    srv.cmd("time set 1000");
    srv.tick_n(2);
    assert_eq!(srv.cmd("execute if predicate ctest:is_raining"), "Test failed");
    assert_eq!(srv.cmd("execute if predicate ctest:noon"), "Test failed");

    srv.cmd("weather rain");
    srv.cmd("time set 6000");
    srv.tick_n(2);
    assert_eq!(srv.cmd("execute if predicate ctest:is_raining"), "Test passed");
    assert_eq!(srv.cmd("execute if predicate ctest:noon"), "Test passed");

    // Score predicate via both `execute as` and `@e[predicate=...]`.
    srv.cmd("scoreboard objectives add pts dummy");
    srv.cmd(&format!("scoreboard players set {PLAYER} pts 5"));
    // `execute as` is a forking modifier: failed conditional branch emits no message.
    assert_eq!(
        srv.cmd(&format!("execute as {PLAYER} if predicate ctest:high_score")),
        ""
    );
    assert_eq!(
        srv.cmd("execute if entity @e[predicate=ctest:high_score]"),
        "Test failed"
    );

    srv.cmd(&format!("scoreboard players set {PLAYER} pts 12"));
    assert_eq!(
        srv.cmd(&format!("execute as {PLAYER} if predicate ctest:high_score")),
        "Test passed"
    );
    assert!(
        srv.cmd("execute if entity @e[predicate=ctest:high_score]").starts_with("Test passed"),
        "selector predicate should match player with pts=12"
    );
}

#[test]
fn worldgen_zip_datapack_loads_through_registry_and_worldgen() {
    let dir = std::env::temp_dir().join(format!(
        "beichen-zip-wg-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    let zip_path = dir.join("wg_pack.zip");
    let bytes = build_zip(&[
        (
            "pack.mcmeta",
            br#"{"pack":{"min_format":1,"max_format":200,"description":"wg zip"},"overlays":{"entries":[{"directory":"ov","min_format":100,"max_format":200}]}}"#,
            true,
        ),
        (
            "data/wgtest/worldgen/noise/custom_noise.json",
            br#"{"firstOctave":-4,"amplitudes":[1.0]}"#,
            true,
        ),
        (
            "ov/data/wgtest/worldgen/noise/overlay_noise.json",
            br#"{"firstOctave":-5,"amplitudes":[1.0,0.5]}"#,
            true,
        ),
    ]);
    fs::write(&zip_path, bytes).expect("write wg_pack.zip");

    let reg = mc_data::registry_set::RegistrySet::load(&[zip_path.clone()], |_| Vec::new())
        .expect("RegistrySet loads zip worldgen pack");
    assert!(reg.json("worldgen/noise", "wgtest:custom_noise").is_some());
    assert!(reg.json("worldgen/noise", "wgtest:overlay_noise").is_some());

    let _ = fs::remove_dir_all(&dir);
}
