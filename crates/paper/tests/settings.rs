//! `beichenmc.yml` settings-layer tests (plan B1):
//! every leaf of the five reference YAML files exists in
//! `default_tree(Purpur)` under its section; `tree → knobs → tree`
//! round-trips for all three bases; wrong types, unknown keys, per-world
//! sections and changed unwired keys produce the specified outcomes;
//! `render_file` output loads back to the same tree.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use beichen_paper::{
    KnobBase, Knobs, SECTIONS, WIRED, default_tree, load_settings, render_file, schema,
};
use serde_yaml::{Mapping, Value};

/// The single subdirectory of `crates/paper/reference/` (e.g. purpur-26.3).
fn reference_dir() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("reference");
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .expect("reference dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    assert_eq!(dirs.len(), 1, "expected exactly one reference dir");
    dirs.remove(0)
}

fn temp_file(name: &str, contents: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("beichen_settings_test_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

fn yaml_doc(text: &str) -> Mapping {
    match serde_yaml::from_str::<Value>(text).expect("reference yaml parses") {
        Value::Mapping(m) => m,
        other => panic!("top level is not a mapping: {other:?}"),
    }
}

/// Whether a reference-file mapping is a data-keyed `map` leaf, mirroring
/// the schema generator: an explicit schema `map` entry at this path, or
/// keys that look like registry ids / numbers.
fn is_data_keyed(section: &str, path: &[String], m: &Mapping) -> bool {
    if m.is_empty() {
        return true;
    }
    if schema()
        .iter()
        .any(|e| e.section == section && e.path == path && e.kind == "map")
    {
        return true;
    }
    m.keys().any(|k| {
        let s = key_text_of(k);
        s.contains(':') || s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok()
    })
}

fn key_text_of(k: &Value) -> String {
    match k {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => panic!("unexpected reference key {other:?}"),
    }
}

/// Flatten a reference file's tree into (path, leaf-value) pairs the same
/// way the schema generator does.
fn flatten(section: &str, path: &mut Vec<String>, v: &Value, out: &mut Vec<(Vec<String>, Value)>) {
    match v {
        Value::Tagged(t) => flatten(section, path, &t.value, out),
        Value::Mapping(m) if !is_data_keyed(section, path, m) => {
            for (k, child) in m {
                path.push(key_text_of(k));
                flatten(section, path, child, out);
                path.pop();
            }
        }
        _ => out.push((path.clone(), v.clone())),
    }
}

fn tree_get<'a>(tree: &'a Mapping, section: &str, path: &[String]) -> Option<&'a Value> {
    let mut cur = tree.get(section)?;
    for seg in path {
        cur = cur.get(seg.as_str())?;
    }
    Some(cur)
}

fn is_wired(section: &str, path: &[String]) -> bool {
    WIRED.iter().any(|w| {
        w.path.0 == section
            && w.path.1.len() == path.len()
            && w.path
                .1
                .iter()
                .zip(path.iter())
                .all(|(a, b)| *a == b.as_str())
    })
}

#[test]
fn every_reference_leaf_exists_in_default_tree() {
    let dir = reference_dir();
    let files = [
        ("bukkit", "bukkit.yml"),
        ("spigot", "spigot.yml"),
        ("paper-global", "paper-global.yml"),
        ("paper-world", "paper-world-defaults.yml"),
        ("purpur", "purpur.yml"),
    ];
    let tree = default_tree(KnobBase::Purpur);
    let mut leaves = 0usize;
    let mut missing = Vec::new();
    let mut wrong = Vec::new();

    for (section, file) in files {
        let text = fs::read_to_string(dir.join(file)).expect("reference file");
        let doc = yaml_doc(&text);
        let mut leaves_of_file: Vec<(Vec<String>, Value)> = Vec::new();
        for (k, v) in &doc {
            let key = key_text_of(k);
            if key == "_version" || key == "config-version" {
                continue;
            }
            let mut path = vec![key];
            let value = match v {
                Value::Tagged(t) => &t.value,
                other => other,
            };
            flatten(section, &mut path, value, &mut leaves_of_file);
        }
        for (path, want) in &leaves_of_file {
            leaves += 1;
            match tree_get(&tree, section, path) {
                None => missing.push(format!("{section}/{}", path.join("/"))),
                Some(got) => {
                    if got != want && !is_wired(section, path) {
                        wrong.push(format!(
                            "{section}/{}: tree {got:?} != reference {want:?}",
                            path.join("/")
                        ));
                    }
                }
            }
        }
    }

    assert!(leaves > 0, "no reference leaves walked");
    assert!(missing.is_empty(), "missing leaves: {missing:?}");
    assert!(wrong.is_empty(), "mismatched leaves: {wrong:?}");
}

#[test]
fn tree_knobs_tree_round_trips_for_each_base() {
    for base in [KnobBase::Vanilla, KnobBase::Paper, KnobBase::Purpur] {
        let tree = default_tree(base);
        let text = serde_yaml::to_string(&Value::Mapping(tree.clone())).unwrap();
        let file = temp_file(&format!("rt-{}.yml", base.name()), &text);
        let settings = load_settings(None, Some(&file)).expect("load rendered tree");
        assert_eq!(
            settings.knobs,
            Knobs::base(base),
            "knobs changed across round-trip for {}",
            base.name()
        );
        assert_eq!(settings.tree, tree, "tree changed across round-trip");
        assert!(
            settings.warnings.is_empty(),
            "warnings: {:?}",
            settings.warnings
        );
    }
}

#[test]
fn wrong_type_is_an_error_naming_the_path() {
    let file = temp_file(
        "bad-type.yml",
        "base: vanilla\nspigot:\n  world-settings:\n    default:\n      mob-spawn-range: nope\n",
    );
    let err = load_settings(None, Some(&file)).unwrap_err();
    assert!(
        err.contains("mob-spawn-range") && err.contains("expected int"),
        "unexpected error: {err}"
    );
}

#[test]
fn unknown_key_is_a_warning_not_an_error() {
    let file = temp_file(
        "unknown.yml",
        "base: vanilla\nspigot:\n  world-settings:\n    default:\n      no-such-key: 42\n",
    );
    let s = load_settings(None, Some(&file)).expect("unknown keys are warnings");
    assert!(
        s.warnings
            .iter()
            .any(|w| w.contains("unknown key") && w.contains("no-such-key")),
        "warnings: {:?}",
        s.warnings
    );
}

#[test]
fn java_world_settings_name_is_an_error_pointing_at_worlds() {
    let file = temp_file(
        "per-world.yml",
        "base: purpur\nspigot:\n  world-settings:\n    mars:\n      mob-spawn-range: 3\n",
    );
    let err = load_settings(None, Some(&file)).unwrap_err();
    assert!(err.contains("worlds.mars.spigot"), "unexpected error: {err}");
}

#[test]
fn changed_unwired_key_warns_but_loads() {
    let file = temp_file(
        "unwired.yml",
        "base: purpur\nbukkit:\n  ticks-per:\n    autosave: 1\n",
    );
    let s = load_settings(None, Some(&file)).expect("unwired change only warns");
    assert!(
        s.warnings
            .iter()
            .any(|w| w.contains("ticks-per/autosave") && w.contains("not wired")),
        "warnings: {:?}",
        s.warnings
    );
}

/// A Spigot attribute cap and a CraftBukkit spawn cadence reach the tick thread unvalidated on
/// Java: `SpigotConfig.attributeMaxes` writes the value straight onto the `RangedAttribute`
/// maximum (`SpigotConfig`) and `CraftServer` substitutes the category
/// default for a negative `ticks-per`. The loader corrects both with a warning, so a document
/// cannot panic the tick thread or invert the spawn dose.
/// Fail-before: `.nan` / `-3.0` / `-1` reached `Knobs` unchanged (and `f64::clamp` panicked on
/// the cap at the next attribute recompute).
#[test]
fn unusable_spigot_caps_and_negative_spawn_cadence_are_corrected() {
    let file = temp_file(
        "invalid-knobs.yml",
        "base: vanilla\n\
         spigot:\n\
         \x20 settings:\n\
         \x20   attribute:\n\
         \x20     maxHealth:\n\
         \x20       max: .nan\n\
         \x20     attackDamage:\n\
         \x20       max: -3.0\n\
         \x20 world-settings:\n\
         \x20   default:\n\
         \x20     mob-spawn-range: -4\n\
         bukkit:\n\
         \x20 ticks-per:\n\
         \x20   animal-spawns: -1\n\
         \x20   monster-spawns: 0\n",
    );
    let s = load_settings(None, Some(&file)).expect("an unusable value warns, it does not fail the load");
    assert_eq!(s.knobs.spigot.max_health, 1024.0, "a NaN cap falls back to Spigot's default");
    assert_eq!(s.knobs.spigot.attack_damage, 2048.0, "a cap below the minimum falls back to Spigot's default");
    assert_eq!(s.knobs.spigot.max_absorption, 2048.0, "the untouched cap keeps its default");
    assert_eq!(s.knobs.bukkit.ticks_per.animal_spawns, 400, "CraftBukkit's default for a negative value");
    assert_eq!(s.knobs.bukkit.ticks_per.monster_spawns, 0, "0 stays: it disables the category");
    assert_eq!(s.knobs.spigot.mob_spawn_range, -4, "Paper squares the range, so a negative stays as |n|");
    for key in [
        "settings.attribute.maxHealth.max",
        "settings.attribute.attackDamage.max",
        "ticks-per.animal-spawns",
        "mob-spawn-range",
    ] {
        assert!(
            s.warnings.iter().any(|w| w.contains(key)),
            "no warning names {key}: {:?}",
            s.warnings
        );
    }
}

#[test]
fn server_properties_in_file_is_an_error() {
    let file = temp_file(
        "props-in-file.yml",
        "base: vanilla\nserver-properties:\n  view-distance: '7'\n",
    );
    let err = load_settings(None, Some(&file)).unwrap_err();
    assert!(
        err.contains("server-properties belongs in server.properties"),
        "unexpected error: {err}"
    );
}

#[test]
fn seed_server_properties_apply_to_knobs_and_seed_map() {
    let seed = temp_file(
        "seed-props.yml",
        "base: purpur\nserver-properties:\n  view-distance: '7'\n  difficulty: hard\n",
    );
    let s = load_settings(Some(&seed), None).expect("seed loads");
    assert_eq!(s.knobs.server.view_distance, 7);
    assert_eq!(s.knobs.server.difficulty, beichen_paper::Difficulty::Hard);
    assert_eq!(
        s.server_props_seed.get("view-distance").map(String::as_str),
        Some("7")
    );
}

#[test]
fn existing_file_is_whole_truth_and_seed_is_ignored() {
    let seed = temp_file(
        "seed.yml",
        "base: vanilla\nspigot:\n  world-settings:\n    default:\n      mob-spawn-range: 4\n",
    );
    let file = temp_file(
        "file.yml",
        "base: purpur\nspigot:\n  world-settings:\n    default:\n      mob-spawn-range: 3\n",
    );
    let s = load_settings(Some(&seed), Some(&file)).expect("file wins");
    assert_eq!(s.knobs.base, KnobBase::Purpur);
    assert_eq!(s.knobs.spigot.mob_spawn_range, 3);
}

#[test]
fn render_file_round_trips_through_yaml() {
    for base in [KnobBase::Vanilla, KnobBase::Paper, KnobBase::Purpur] {
        let tree = default_tree(base);
        let rendered = render_file(&tree);
        assert!(rendered.contains("not wired"), "unwired marks missing");
        let parsed: Value = serde_yaml::from_str(&rendered).expect("rendered yaml parses");
        let Value::Mapping(parsed) = parsed else {
            panic!("rendered file is not a mapping");
        };
        assert_eq!(
            parsed,
            tree,
            "render → parse changed the tree for {}",
            base.name()
        );
    }
}

#[test]
fn schema_is_sorted_and_non_empty() {
    let s = schema();
    assert!(s.len() > 500, "schema suspiciously small: {}", s.len());
    let order = |sec: &str| SECTIONS.iter().position(|x| *x == sec).unwrap_or(99);
    let mut seen = BTreeSet::new();
    let mut last_section_ord = 0usize;
    for e in s {
        let ord = order(&e.section);
        assert!(ord != 99, "unexpected section {} in schema", e.section);
        assert!(
            ord >= last_section_ord,
            "entries out of section order at {}/{}",
            e.section,
            e.path.join("/")
        );
        last_section_ord = ord;
        assert!(
            seen.insert((e.section.clone(), e.path.clone())),
            "duplicate schema entry {}/{}",
            e.section,
            e.path.join("/")
        );
    }
}

#[test]
fn pregen_defaults_are_safe_and_every_setting_is_wired() {
    let settings = load_settings(None, None).unwrap();
    let p = &settings.knobs.beichen.pregen;
    assert_eq!(p.shape, "square");
    assert_eq!((p.center_x, p.center_z, p.radius), (0.0, 0.0, 0));
    assert_eq!((p.worker_threads, p.chunks_per_tick, p.progress_interval_seconds), (1, 4, 1));
    assert!(!p.resume_on_boot);
    assert_eq!(p.pause_at_players, 0);
    assert!(p.fast_when_empty);
    assert_eq!(p.fast_max_players, 1);
    let path = temp_file("pregen-settings.yml", "base: vanilla
beichen:
  pregen:
    shape: circle
    center-x: 32.5
    center-z: -48.25
    radius: 64
    worker-threads: 2
    chunks-per-tick: 3
    progress-interval-seconds: 5
    resume-on-boot: true
    pause-at-players: 50
    fast-when-empty: false
    fast-max-players: 0
");
    let changed = load_settings(None, Some(&path)).unwrap();
    assert!(changed.warnings.is_empty(), "{:?}", changed.warnings);
    let p = &changed.knobs.beichen.pregen;
    assert_eq!(p.shape, "circle");
    assert_eq!((p.center_x, p.center_z, p.radius), (32.5, -48.25, 64));
    assert_eq!((p.worker_threads, p.chunks_per_tick, p.progress_interval_seconds), (2, 3, 5));
    assert!(p.resume_on_boot);
    assert_eq!(p.pause_at_players, 50);
    assert!(!p.fast_when_empty);
    assert_eq!(p.fast_max_players, 0);
    let rendered = render_file(&changed.tree);
    assert!(!rendered.split("  pregen:").nth(1).unwrap().split("  villagers:").next().unwrap().contains("# not wired"));
    fs::write(&path, rendered).unwrap();
    assert_eq!(load_settings(None, Some(&path)).unwrap().knobs, changed.knobs);
}

#[test]
fn pregen_invalid_values_are_rejected_instead_of_silently_clamped() {
    for (key, value) in [("shape", "triangle"), ("center-x", ".nan"), ("center-z", "30000000"), ("radius", "30001"), ("radius", "-1"), ("worker-threads", "0"), ("worker-threads", "257"), ("chunks-per-tick", "0"), ("pause-at-players", "-1"), ("fast-max-players", "-1")] {
        let path = temp_file("pregen-invalid.yml", &format!("beichen:
  pregen:
    {key}: {value}
"));
        assert!(load_settings(None, Some(&path)).is_err(), "{key}: {value}");
    }
}

/// Per-world overrides under `worlds:` (Bukkit world names), used by the
/// tests below.
const WORLDS_YAML: &str = r#"base: paper
spigot:
  world-settings:
    default:
      item-despawn-rate: 6000
worlds:
  world_nether:
    spigot:
      item-despawn-rate: 300
    paper-world:
      environment:
        optimize-explosions: true
"#;

/// `worlds.<name>` resolves per world: the named entry wins over the global
/// value on each shared leaf, and a world without an entry keeps the global
/// knobs.
#[test]
fn worlds_overlay_resolves_per_world_with_precedence_over_global() {
    let file = temp_file("worlds-ok.yml", WORLDS_YAML);
    let s = load_settings(None, Some(&file)).expect("worlds block loads");
    assert_eq!(s.knobs.spigot.item_despawn_rate, 6000);
    assert!(!s.knobs.paper_world.optimize_explosions);
    assert_eq!(s.worlds.len(), 1);
    assert!(s.worlds.contains_key("world_nether"));

    let nether = s.knobs_for("world_nether").expect("nether resolves");
    assert_eq!(nether.spigot.item_despawn_rate, 300, "the world entry wins over the global");
    assert!(nether.paper_world.optimize_explosions);
    assert_eq!(nether.base, KnobBase::Paper, "the base is not a per-world key");

    let overworld = s.knobs_for("world").expect("overworld resolves");
    assert_eq!(overworld.spigot.item_despawn_rate, 6000);
    assert!(!overworld.paper_world.optimize_explosions);
}

/// Only world-scoped sections may appear under a world; server-wide ones are
/// refused at the `worlds:` parse.
#[test]
fn worlds_rejects_server_wide_sections() {
    for section in ["bukkit", "paper-global", "beichen"] {
        let file = temp_file(
            &format!("worlds-{section}.yml"),
            &format!("base: paper\nworlds:\n  world:\n    {section}:\n      x: 1\n"),
        );
        let err = load_settings(None, Some(&file)).unwrap_err();
        assert!(
            err.contains("not world-scoped") && err.contains(section),
            "{section}: unexpected error: {err}"
        );
    }
}

#[test]
fn worlds_rejects_a_bad_leaf_type() {
    let file = temp_file(
        "worlds-bad-type.yml",
        "base: paper\nworlds:\n  world_nether:\n    spigot:\n      item-despawn-rate: nope\n",
    );
    let err = load_settings(None, Some(&file)).unwrap_err();
    assert!(
        err.contains("item-despawn-rate") && err.contains("expected int"),
        "unexpected error: {err}"
    );
}

#[test]
fn worlds_must_be_a_mapping_of_world_entries() {
    let file = temp_file("worlds-scalar.yml", "base: paper\nworlds: 3\n");
    let err = load_settings(None, Some(&file)).unwrap_err();
    assert!(err.contains("worlds must be a mapping"), "unexpected error: {err}");
}

/// The `worlds:` block is part of the tree, so a rendered file reloads to the
/// same per-world overrides.
#[test]
fn worlds_block_survives_render_and_reload() {
    let file = temp_file("worlds-render.yml", WORLDS_YAML);
    let first = load_settings(None, Some(&file)).expect("loads");
    let again = temp_file("worlds-render-again.yml", &render_file(&first.tree));
    let second = load_settings(None, Some(&again)).expect("rendered file reloads");
    assert_eq!(second.worlds, first.worlds);
    assert_eq!(
        second.knobs_for("world_nether").unwrap().spigot.item_despawn_rate,
        300
    );
}

#[test]
fn paper_spigot_bukkit_purpur_parity_knobs_load_and_round_trip_without_warnings() {
    let yaml = r#"base: purpur
bukkit:
  chunk-gc:
    period-in-ticks: 400
  ticks-per:
    animal-spawns: 15
    monster-spawns: 15
    water-spawns: 400
    water-ambient-spawns: 400
    water-underground-creature-spawns: 400
    axolotl-spawns: 10
    ambient-spawns: 20
spigot:
  settings:
    save-user-cache-on-stop-only: true
  commands:
    enable-spam-exclusions: true
    spam-exclusions:
      - /skill
      - /fill
      - /setblock
paper-global:
  chunk-loading-basic:
    player-max-chunk-load-rate: 30.0
    player-max-chunk-send-rate: 40.0
  misc:
    region-file-cache-size: 512
paper-world:
  chunks:
    max-auto-save-chunks-per-tick: 100
    prevent-moving-into-unloaded-chunks: true
    entity-per-chunk-save-limit:
      area_effect_cloud: 8
      arrow: 16
      breeze_wind_charge: 8
      dragon_fireball: 3
      egg: 8
      ender_pearl: 8
      experience_bottle: 3
      experience_orb: 16
      eye_of_ender: 8
      fireball: 8
      firework_rocket: 8
      lingering_potion: 8
      llama_spit: 3
      shulker_bullet: 8
      small_fireball: 8
      snowball: 8
      spectral_arrow: 16
      splash_potion: 8
      trident: 16
      wind_charge: 8
      wither_skull: 4
  collisions:
    allow-player-cramming-damage: false
    fix-climbing-bypassing-cramming-rule: true
    max-entity-collisions: 4
  entities:
    armor-stands:
      do-collision-entity-lookups: false
      tick: false
    behavior:
      pillager-patrols:
        disable: true
      zombies-target-turtle-eggs: false
    spawning:
      despawn-ranges:
        ambient:
          soft: 30
          hard: 72
        axolotls:
          soft: default
          hard: 72
        creature:
          soft: 30
          hard: 72
        misc:
          soft: 30
          hard: 72
        monster:
          soft: 30
          hard: 72
        underground_water_creature:
          soft: 30
          hard: 72
        water_ambient:
          soft: 30
          hard: 72
        water_creature:
          soft: 30
          hard: 72
      spawn-limits:
        ambient: 1
        axolotls: 1
        creature: 8
        monster: 8
        underground_water_creature: 1
        water_ambient: 1
        water_creature: 1
      ticks-per-spawn:
        ambient: 400
        axolotls: 400
        creature: 15
        monster: 15
        underground_water_creature: 400
        water_ambient: 400
        water_creature: 400
  environment:
    treasure-maps:
      find-already-discovered:
        loot-tables: "true"
        villager-trade: true
  misc:
    disable-end-credits: true
    update-pathfinding-on-block-update: false
  tick-rates:
    behavior:
      villager:
        acquirepoi: 120
        validatenearbypoi: 60
    container-update: 3
    dry-farmland: 4
    grass-spread: 4
    mob-spawner: 3
    sensor:
      villager:
        nearestbedsensor: 80
        nearestlivingentitysensor: 40
        playersensor: 40
        secondarypoisensor: 80
        villagerbabiessensor: 40
    wet-farmland: 1
purpur:
  settings:
    enchantment:
      clamp-levels: false
  world-settings:
    default:
      gameplay-mechanics:
        player:
          burp-delay: 10
      mobs:
        dolphin:
          disable-treasure-searching: true
        zombie:
          aggressive-towards-villager-when-lagging: false
        zombified_piglin:
          count-as-player-kill-when-angry: true
"#;
    let file = temp_file("full-parity.yml", yaml);
    let first = load_settings(None, Some(&file)).expect("full parity config loads");
    assert!(first.warnings.is_empty(), "unexpected warnings: {:?}", first.warnings);

    let k = &first.knobs;
    assert_eq!(k.bukkit.chunk_gc_period_in_ticks, 400);
    assert_eq!(k.bukkit.ticks_per.water_spawns, 400);
    assert!(k.spigot.save_user_cache_on_stop_only);
    assert!(k.spigot.enable_spam_exclusions);
    assert_eq!(k.spigot.spam_exclusions, vec!["/skill", "/fill", "/setblock"]);
    assert_eq!(k.paper_global.player_max_chunk_load_rate, 30.0);
    assert_eq!(k.paper_global.player_max_chunk_send_rate, 40.0);
    assert_eq!(k.paper_global.region_file_cache_size, 512);
    assert_eq!(k.paper_world.max_auto_save_chunks_per_tick, 100);
    assert!(k.paper_world.prevent_moving_into_unloaded_chunks);
    assert_eq!(k.paper_world.entity_per_chunk_save_limit.len(), 21);
    assert_eq!(k.paper_world.entity_per_chunk_save_limit.get("trident"), Some(&16));
    assert!(!k.paper_world.allow_player_cramming_damage);
    assert!(k.paper_world.fix_climbing_bypassing_cramming_rule);
    assert_eq!(k.paper_world.max_entity_collisions, 4);
    assert!(!k.paper_world.armor_stands_tick);
    assert!(!k.paper_world.armor_stands_do_collision_entity_lookups);
    assert!(k.paper_world.disable_pillager_patrols);
    assert!(!k.paper_world.zombies_target_turtle_eggs);
    assert_eq!(k.paper_world.despawn_ranges.monster.soft, Some(30));
    assert_eq!(k.paper_world.despawn_ranges.monster.hard, Some(72));
    assert_eq!(k.paper_world.despawn_ranges.axolotls.soft, None);
    assert_eq!(k.paper_world.spawn_limits.monster, 8);
    assert_eq!(k.paper_world.ticks_per_spawn.monster, 15);
    assert_eq!(k.paper_world.treasure_maps_find_already_discovered_loot_tables, Some(true));
    assert!(k.paper_world.treasure_maps_find_already_discovered_villager_trade);
    assert!(k.paper_world.disable_end_credits);
    assert!(!k.paper_world.update_pathfinding_on_block_update);
    assert_eq!(k.paper_world.tick_rates.grass_spread, 4);
    assert_eq!(k.paper_world.tick_rates.dry_farmland, 4);
    assert_eq!(k.paper_world.tick_rates.mob_spawner, 3);
    assert_eq!(k.paper_world.tick_rates.container_update, 3);
    assert_eq!(k.paper_world.tick_rates.behavior_rate("villager", "acquirepoi"), Some(120));
    assert_eq!(k.paper_world.tick_rates.sensor_rate("villager", "secondarypoisensor"), Some(80));
    assert!(!k.purpur.enchantment_clamp_levels);
    assert_eq!(k.purpur.player_burp_delay, 10);
    assert!(k.purpur.dolphin_disable_treasure_searching);
    assert!(!k.purpur.zombie_aggressive_towards_villager_when_lagging);
    assert!(k.purpur.zombified_piglin_count_as_player_kill_when_angry);

    // Render and reload: every wired key stays clean and identical.
    let rendered = render_file(&first.tree);
    let again = temp_file("full-parity-roundtrip.yml", &rendered);
    let second = load_settings(None, Some(&again)).expect("rendered full parity reloads");
    assert!(second.warnings.is_empty(), "round-trip warnings: {:?}", second.warnings);
    assert_eq!(second.knobs, first.knobs);
}

#[test]
fn view_distance_max_defaults_to_12_and_validates_bounds() {
    let defaults = load_settings(None, None).expect("default settings load");
    assert_eq!(defaults.knobs.beichen.view_distance.max, 12);

    let ok_path = temp_file(
        "vd-max-ok.yml",
        "base: purpur\nbeichen:\n  view-distance:\n    max: 16\n",
    );
    let ok = load_settings(None, Some(&ok_path)).expect("valid max loads");
    assert!(ok.warnings.is_empty(), "warnings: {:?}", ok.warnings);
    assert_eq!(ok.knobs.beichen.view_distance.max, 16);

    let rendered = render_file(&ok.tree);
    let beichen_sec = rendered
        .split("\nbeichen:\n")
        .nth(1)
        .expect("beichen section rendered");
    assert!(
        !beichen_sec
            .split("  view-distance:")
            .nth(1)
            .expect("beichen.view-distance section rendered")
            .lines()
            .take(2)
            .any(|l| l.contains("# not wired")),
        "beichen.view-distance.max must be wired"
    );
    let again = temp_file("vd-max-roundtrip.yml", &rendered);
    let reloaded = load_settings(None, Some(&again)).expect("rendered file reloads");
    assert_eq!(reloaded.knobs.beichen.view_distance.max, 16);

    for bad in ["1", "0", "-4", "33", "64"] {
        let bad_path = temp_file(
            &format!("vd-max-bad-{bad}.yml"),
            &format!("beichen:\n  view-distance:\n    max: {bad}\n"),
        );
        let err = load_settings(None, Some(&bad_path)).unwrap_err();
        assert!(
            err.contains("beichen.view-distance.max"),
            "bad value {bad} should name key, got: {err}"
        );
    }
}

#[test]
fn paper_delay_chunk_unloads_by_parses_durations_and_roundtrips() {
    assert_eq!(Knobs::base(KnobBase::Vanilla).paper_world.delay_chunk_unloads_by_ticks, 0);
    assert_eq!(Knobs::base(KnobBase::Paper).paper_world.delay_chunk_unloads_by_ticks, 200);
    assert_eq!(Knobs::base(KnobBase::Purpur).paper_world.delay_chunk_unloads_by_ticks, 200);

    for (raw, want_ticks) in [("0s", 0), ("10s", 200), ("5s", 100), ("45t", 45), ("2m", 2400)] {
        let path = temp_file(
            &format!("delay-unload-{raw}.yml"),
            &format!("base: paper\npaper-world:\n  chunks:\n    delay-chunk-unloads-by: {raw}\n"),
        );
        let settings = load_settings(None, Some(&path)).expect("load delay-chunk-unloads-by");
        assert_eq!(
            settings.knobs.paper_world.delay_chunk_unloads_by_ticks,
            want_ticks,
            "duration {raw}"
        );
        assert!(settings.warnings.is_empty(), "warnings: {:?}", settings.warnings);
    }
}
