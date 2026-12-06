//! `data/minecraft/game_rules.dat` persistence (`GameRuleMap` saved data).
//!
//! Vanilla keeps rule values in a `SavedData` file, not in `level.dat`:
//! `GameRuleMap.TYPE` has the id `minecraft:game_rules`
//! (`GameRuleMap`) and `MinecraftServer` builds its `GameRules`
//! from `savedDataStorage.computeIfAbsent(GameRuleMap.TYPE)`
//! (`MinecraftServer`). `SavedDataStorage` resolves the id against
//! the world's `data/` folder, so the file is
//! `<world>/data/minecraft/game_rules.dat` wrapped as
//! `{data: <codec>, DataVersion: <current>}`.
//!
//! Before this existed a `/gamerule` write lived only in memory and reverted
//! on the next boot.

use beichen_testkit::TestServer;

fn temp_world(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "beichen-gamerule-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `save-all` writes the file, and a second server booted over the same world
/// answers the rule with the saved value.
///
/// Fails before the fix: the file did not exist and the rule reverted to its
/// default on the reboot.
#[test]
fn a_non_default_gamerule_survives_a_reboot() {
    let dir = temp_world("reboot");

    let mut srv = TestServer::over_world(&dir).expect("boot 1");
    // A non-default value with an observable, non-boolean shape: the rule
    // table stores `random_tick_speed` as an int (`GameRules`,
    // default 3), so a plain `/gamerule <bool>` would read the same 0 for
    // "false" and "absent".
    assert_eq!(srv.server.core.gamerules.get("random_tick_speed").copied(), Some(3));
    srv.cmd("gamerule random_tick_speed 17");
    assert_eq!(srv.server.core.gamerules.get("random_tick_speed").copied(), Some(17));
    // `keep_inventory` is a boolean rule; its NBT is a TAG_Byte (`Codec.BOOL`).
    srv.cmd("gamerule keep_inventory true");
    assert_eq!(srv.server.core.gamerules.get("keep_inventory").copied(), Some(1));

    srv.cmd("save-all flush");

    let file = dir.join("data/minecraft/game_rules.dat");
    assert!(
        file.is_file(),
        "save-all must write {} (GameRuleMap.TYPE)",
        file.display()
    );
    // The wrapper is `SavedDataStorage`'s: `data` holds the codec output and
    // `DataVersion` sits beside it (`readTagFromDisk` reads `tag.get("data")`).
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    // Typed exactly as vanilla's codec writes them: an int rule is TAG_Int,
    // a boolean rule is TAG_Byte (`GameRuleMap.CODEC` ->
    // `GameRule::valueCodec`, `Codec.BOOL`).
    // Keys are REGISTRY ids (`minecraft:<rule>`) — the shape the oracle's own
    // file has (`GameRuleMap`, `BuiltInRegistries.GAME_RULE.byNameCodec`).
    assert_eq!(
        data.get_int("minecraft:random_tick_speed"),
        Some(17),
        "an integer rule is TAG_Int under its registry id (GameRules)"
    );
    assert_eq!(
        data.get_byte("minecraft:keep_inventory"),
        Some(1),
        "a boolean rule is TAG_Byte 0/1 under its registry id (Codec.BOOL)"
    );
    // The file carries the WHOLE 26.2 rule set, not just the port's subset:
    // a vanilla boot of this world must not see rules vanish.
    for rule in [
        "spawn_monsters",
        "spectators_generate_chunks",
        "universal_anger",
        "log_admin_commands",
    ] {
        assert!(
            data.get(&format!("minecraft:{rule}")).is_some(),
            "game_rules.dat must carry the 26.2 rule `minecraft:{rule}`"
        );
    }
    drop(srv);

    // Reboot over the SAME directory: the values come back from the file.
    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    assert_eq!(
        srv2.server.core.gamerules.get("random_tick_speed").copied(),
        Some(17),
        "random_tick_speed must survive the reboot (`GameRuleMap` saved data)"
    );
    assert_eq!(
        srv2.server.core.gamerules.get("keep_inventory").copied(),
        Some(1),
        "keep_inventory must survive the reboot"
    );
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rule the file does not carry keeps its **default**, not 0 —
/// `new GameRules(enabledFeatures, map)` fills a missing rule from its own
/// default (`GameRules`).
#[test]
fn a_missing_rule_keeps_its_default_on_load() {
    let dir = temp_world("partial");
    std::fs::create_dir_all(dir.join("data/minecraft")).unwrap();
    // A hand-written file holding only one rule, as an older or trimmed
    // save might.
    let mut data = mc_nbt::Compound::new();
    data.put_int("minecraft:random_tick_speed", 9);
    let mut root = mc_nbt::Compound::new();
    root.insert("data", mc_nbt::Tag::Compound(data));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    std::fs::write(
        dir.join("data/minecraft/game_rules.dat"),
        mc_nbt::write_gzip_named("", &root).expect("encode"),
    )
    .unwrap();

    let srv = TestServer::over_world(&dir).expect("boot");
    assert_eq!(srv.server.core.gamerules.get("random_tick_speed").copied(), Some(9));
    // Absent from the file -> the rule's own default (`GameRules`,
    // `pvp` is a boolean defaulting to true), never 0.
    assert_eq!(srv.server.core.gamerules.get("pvp").copied(), Some(1));
    // `fire_spread_radius_around_player` defaults to 128, not 0 — the
    // distinction a `unwrap_or(0)` would have lost.
    assert_eq!(
        srv.server.core.gamerules.get("fire_spread_radius_around_player").copied(),
        Some(128)
    );
    drop(srv);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The codec itself round-trips every rule it knows, values and NBT types
/// both, through `to_nbt`/`from_nbt`.
#[test]
fn the_game_rule_codec_round_trips_the_vanilla_set() {
    let mut values = beichen_world::gamerules::defaults();
    values.insert("random_tick_speed".into(), 42);
    values.insert("keep_inventory".into(), 1);
    values.insert("universal_anger".into(), 1);
    let nbt = beichen_world::gamerules::to_nbt(&values);
    let back = beichen_world::gamerules::from_nbt(&nbt);
    for (rule, _ty) in beichen_world::gamerules::VANILLA_RULES {
        // `max_minecart_speed` is gated behind the `minecart_improvements`
        // feature flag (`GameRules`), which `DEFAULT_FLAGS` does
        // not enable, so a default value set has no such key and the writer
        // correctly omits it.
        if *rule == "max_minecart_speed" {
            assert!(back.get(*rule).is_none(), "the gated rule is not written");
            continue;
        }
        assert_eq!(
            back.get(*rule).copied(),
            Some(values.get(*rule).copied().unwrap_or_else(|| {
                beichen_world::gamerules::vanilla_default(rule)
            })),
            "rule `{rule}` must round-trip through the NBT codec"
        );
    }
    assert_eq!(nbt.get_int("minecraft:random_tick_speed"), Some(42));
    assert_eq!(nbt.get_byte("minecraft:universal_anger"), Some(1));
    // Every ungated 26.2 rule is present exactly once. `max_minecart_speed` is
    // gated behind `minecart_improvements` (`GameRules`) and
    // `DEFAULT_FLAGS` does not enable it, so a default world has no such key.
    assert_eq!(
        nbt.len(),
        beichen_world::gamerules::VANILLA_RULES.len() - 1,
        "all rules except the feature-gated one"
    );
    assert!(
        nbt.get("minecraft:max_minecart_speed").is_none(),
        "a gated rule is not written when the world does not enable its flag"
    );
}

/// `max_minecart_speed` is gated behind `minecart_improvements`
/// (`GameRules`), which `DEFAULT_FLAGS = VANILLA_SET`
/// (`FeatureFlags`) does not include, and `new
/// GameRules(enabledFeatures, map)` REMOVES a rule whose flag is off
/// (`GameRules`). So a default world has no such key — the oracle's
/// own `game_rules.dat` does not contain it.
///
/// Fails before the fix: `load_file` filled the default for EVERY rule in
/// `VANILLA_RULES`, including the gated one, so a world whose file has no
/// `max_minecart_speed` (correctly) came back holding 8 and the next save wrote
/// it — the one remaining divergent value in the rich-world recount.
#[test]
fn a_feature_gated_rule_is_not_filled_in_on_load() {
    let dir = temp_world("gated");
    // A file exactly like the oracle's: no `max_minecart_speed` key.
    let mut values = beichen_world::gamerules::defaults();
    values.remove("max_minecart_speed");
    beichen_world::gamerules::save_file(&dir, &values);

    let mut loaded = beichen_world::gamerules::defaults();
    loaded.remove("max_minecart_speed");
    beichen_world::gamerules::load_file(&dir, &mut loaded);
    assert!(
        loaded.get("max_minecart_speed").is_none(),
        "the gated rule must stay absent: vanilla removes it when its feature \
         flag is off (GameRules), so writing it is a divergence"
    );
    // An ungated rule IS filled in, so `/gamerule` answers the default.
    assert_eq!(loaded.get("random_tick_speed"), Some(&3));

    // And the save that follows does not invent it.
    beichen_world::gamerules::save_file(&dir, &loaded);
    beichen_world::fswriter::drain();
    let raw = std::fs::read(dir.join("data/minecraft/game_rules.dat")).unwrap();
    let (_, root) = mc_nbt::read_gzip_named(&raw).unwrap();
    assert!(
        root.get_compound("data").unwrap().get_int("minecraft:max_minecart_speed").is_none(),
        "the saved file must not carry the gated rule"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R6-69: 26.3 registers no `do_fire_tick` rule (`GameRules` lists only `fire_damage` and
/// `fire_spread_radius_around_player`). The command tree already rejects the id (its argument is the registry's
/// rules); the store's own `is_rule` / `parse_set` (the plugin and internal write paths) accepted it as a rule
/// that was stored and never read.
#[test]
fn do_fire_tick_is_not_a_rule() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let out = srv.cmd("gamerule do_fire_tick false");
    assert!(out.starts_with("Incorrect argument for command"), "{out}");
    assert!(srv.server.core.gamerules.get("do_fire_tick").is_none());
    assert!(!beichen_world::gamerules::is_rule("do_fire_tick"));
    let mut store = beichen_world::gamerules::defaults();
    assert!(beichen_world::gamerules::parse_set(&mut store, "do_fire_tick", "false").is_none());
}

/// R6-69: a pre-26.1 `level.dat` keeps its rules in the string-valued `GameRules` compound. Vanilla's
/// `GameRuleRegistryFix` (4658) renames them to registry ids and folds `doFireTick` / `allowFireTicksAwayFromPlayer`
/// into `fire_spread_radius_around_player` (`GameRuleRegistryFix`); `LevelDatToSavedDataFileFix` (4772)
/// then moves them to `data/minecraft/game_rules.dat`. The port read neither, so `doFireTick=false` was lost.
#[test]
fn a_legacy_level_dat_game_rules_compound_is_migrated() {
    let dir = temp_world("legacy");
    std::fs::create_dir_all(&dir).unwrap();
    let mut rules = mc_nbt::Compound::new();
    rules.put_str("doFireTick", "false");
    rules.put_str("keepInventory", "true");
    rules.put_str("randomTickSpeed", "9");
    rules.put_str("doDaylightCycle", "false");
    rules.put_str("disableRaids", "true");
    let mut data = mc_nbt::Compound::new();
    data.put_int("DataVersion", 4400);
    data.insert("GameRules", mc_nbt::Tag::Compound(rules));
    let mut root = mc_nbt::Compound::new();
    root.insert("Data", mc_nbt::Tag::Compound(data));
    std::fs::write(dir.join("level.dat"), mc_nbt::write_gzip_named("", &root).expect("encode")).unwrap();

    let srv = TestServer::over_world(&dir).expect("boot");
    let get = |rule: &str| srv.server.core.gamerules.get(rule).copied();
    assert_eq!(get("fire_spread_radius_around_player"), Some(0), "doFireTick=false is radius 0");
    assert_eq!(get("keep_inventory"), Some(1));
    assert_eq!(get("random_tick_speed"), Some(9));
    assert_eq!(get("advance_time"), Some(0));
    assert_eq!(get("raids"), Some(0), "disableRaids=true inverts to raids=false");
    drop(srv);
    let _ = std::fs::remove_dir_all(&dir);
}
