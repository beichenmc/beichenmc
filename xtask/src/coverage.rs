//! Coverage matrix: `cargo xtask coverage {sync,seed,report}`.
//!
//! Files: `coverage/{blocks,items,entities}.toml` at the repo root.
//! `sync` appends new registry ids without a `status` line and never drops
//! entries. `seed` fills `status` (and `rust` when ported) only when absent.
//! Statuses: `ported` (behaviour exists, `rust` lists where), `inert`,
//! `accepted` (consciously outside the survival bar; requires a non-empty
//! `note`). `accepted` counts neither as ported nor as missing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use beichen_world::blocks::Kind;
use mc_data::block::Block;
use mc_data::entity::EntityType;
use mc_data::item::Item;
use serde_json::Value;

use crate::serve::Ctx;
use crate::Res;

/// Raw (every-gate-on) block behavior — `beichen_world::blocks::classify`
/// is private to the world crate now, so tools classify through
/// `BlockBehaviors::vanilla()`. Built once (a `LazyLock`).
fn raw_kind(block: Block) -> Kind {
    static TABLE: std::sync::LazyLock<beichen_world::blocks::BlockBehaviors> =
        std::sync::LazyLock::new(beichen_world::blocks::BlockBehaviors::vanilla);
    TABLE.kind(block)
}

const FEATURES: &[&str] = &[
    "fluids",
    "fire",
    "random_ticks",
    "scheduled_ticks",
    "lighting",
    "weather",
    "day_cycle",
    "world_border",
    "item_entities",
    "experience_orbs",
    "projectiles",
    "explosions",
    "falling_blocks",
    "menus",
    "enchanting",
    "brewing",
    "furnaces",
    "mobs",
    "mob_ai",
    "natural_spawning",
    "spawners",
    "villagers",
    "raids",
    "vehicles",
    "worldgen",
    "nether",
    "end",
    "portals",
    "plugins",
    "redstone",
    "core",
];

const PLAIN_BLOCK: &str = "net.minecraft.world.level.block.Block";
const PLAIN_ITEM: &str = "net.minecraft.world.item.Item";
const PLAIN_BLOCK_ITEM: &str = "net.minecraft.world.item.BlockItem";

#[derive(Clone, Debug, Default)]
struct Entry {
    status: Option<String>,
    vanilla_behavior: Option<bool>,
    feature: Option<String>,
    rust: Option<Vec<String>>,
    note: Option<String>,
}

pub fn coverage(args: &[String]) -> Res<i32> {
    let ctx = Ctx::new()?;
    match args.first().map(String::as_str) {
        Some("sync") => sync(&ctx),
        Some("seed") => seed(&ctx),
        Some("report") => {
            let required_uhc = args.iter().any(|a| a == "--required=uhc")
                || args.windows(2).any(|w| w[0] == "--required" && w[1] == "uhc");
            report(&ctx, required_uhc)
        }
        Some(other) => Err(format!(
            "coverage {other}? use sync|seed|report [--required uhc]"
        )),
        None => Err("coverage needs sync|seed|report".into()),
    }
}

fn coverage_dir(ctx: &Ctx) -> PathBuf {
    ctx.root.join("coverage")
}

fn kind_file(kind: &str) -> &'static str {
    match kind {
        "block" => "blocks.toml",
        "item" => "items.toml",
        "entity" => "entities.toml",
        other => panic!("unknown coverage kind {other}"),
    }
}

fn kind_path(ctx: &Ctx, kind: &str) -> PathBuf {
    coverage_dir(ctx).join(kind_file(kind))
}

fn sync(ctx: &Ctx) -> Res<i32> {
    fs::create_dir_all(coverage_dir(ctx)).map_err(|e| e.to_string())?;
    let block_classes = load_classes(ctx, "blocks.json", "blocks")?;
    let item_classes = load_classes(ctx, "items.json", "items")?;
    let entity_class_by_id = load_classes(ctx, "entities.json", "entities")?;

    let menu_ids = parse_menu_block_ids(ctx)?;
    let mut n_new = 0;

    n_new += sync_kind(ctx, "block", registry_block_ids(), |id| {
        let class = block_classes
            .get(id)
            .map(String::as_str)
            .unwrap_or(PLAIN_BLOCK);
        let kind = Block::from_name(id).map(raw_kind).unwrap_or(Kind::Plain);
        let menu = menu_ids.contains(id);
        let feature = block_feature(id, class, kind, menu).to_string();
        Entry {
            vanilla_behavior: Some(vanilla_behavior_class(class)),
            feature: Some(feature),
            ..Entry::default()
        }
    })?;

    n_new += sync_kind(ctx, "item", registry_item_ids(), |id| {
        let class = item_classes
            .get(id)
            .map(String::as_str)
            .unwrap_or(PLAIN_ITEM);
        Entry {
            vanilla_behavior: Some(vanilla_behavior_class(class)),
            feature: Some(item_feature_guess(id, class).to_string()),
            ..Entry::default()
        }
    })?;

    n_new += sync_kind(ctx, "entity", registry_entity_ids(), |id| {
        let class = entity_class_by_id
            .get(id)
            .cloned()
            .unwrap_or_else(|| "net.minecraft.world.entity.Entity".into());
        Entry {
            vanilla_behavior: Some(true),
            feature: Some(entity_feature(id, &class).to_string()),
            ..Entry::default()
        }
    })?;

    println!("coverage sync: appended {n_new} new entries (existing untouched)");
    Ok(0)
}

fn sync_kind(
    ctx: &Ctx,
    kind: &str,
    ids: Vec<String>,
    mut make: impl FnMut(&str) -> Entry,
) -> Res<usize> {
    let path = kind_path(ctx, kind);
    let mut map = load_file(&path, kind)?;
    let mut n_new = 0;
    for id in &ids {
        if !map.contains_key(id) {
            map.insert(id.clone(), make(id));
            n_new += 1;
        }
    }
    write_file(&path, kind, &ids, &map)?;
    Ok(n_new)
}

fn seed(ctx: &Ctx) -> Res<i32> {
    let menu_ids = parse_menu_block_ids(ctx)?;
    let bucket_ids = parse_quoted_minecraft_ids(
        &ctx.root.join("crates/beichen-gameplay-world/src/buckets.rs"),
        Some("fn is_bucket_item"),
    )?;
    let throw_ids = parse_quoted_minecraft_ids(
        &ctx.root.join("crates/beichen-combat/src/projectiles.rs"),
        Some("fn throwable_for"),
    )?;
    let mut use_item_ids = parse_quoted_minecraft_ids(
        &ctx.root.join("crates/beichen-gameplay-world/src/items.rs"),
        Some("pub fn use_item"),
    )?;
    use_item_ids.extend(bucket_ids.iter().cloned());
    use_item_ids.extend(throw_ids.iter().cloned());

    let entity_ported = parse_entity_kind_names(ctx)?;
    let block_classes = load_classes(ctx, "blocks.json", "blocks")?;
    let item_classes = load_classes(ctx, "items.json", "items")?;
    let entity_classes = load_classes(ctx, "entities.json", "entities")?;

    let mut seeded = 0;

    // Blocks first so item block-item seeding can see ported blocks.
    {
        let path = kind_path(ctx, "block");
        let ids = registry_block_ids();
        let mut map = load_file(&path, "block")?;
        for id in &ids {
            let e = map.entry(id.clone()).or_default();
            if e.status.is_some() {
                continue;
            }
            let class = block_classes
                .get(id)
                .map(String::as_str)
                .unwrap_or(PLAIN_BLOCK);
            fill_vanilla_behavior(e, class);
            let kind = Block::from_name(id)
                .map(raw_kind)
                .unwrap_or(Kind::Plain);
            let menu = menu_ids.contains(id);
            let redstone = is_redstone_block(id);
            let fluid_or_fire = matches!(kind, Kind::Liquid | Kind::Fire)
                || matches!(id.as_str(), "minecraft:water" | "minecraft:lava" | "minecraft:fire" | "minecraft:soul_fire");
            let ported = !redstone && (kind != Kind::Plain || menu || fluid_or_fire);
            e.feature.get_or_insert_with(|| {
                let f = block_feature(id, class, kind, menu);
                assert!(FEATURES.contains(&f), "unknown feature {f}");
                f.to_string()
            });
            if ported {
                e.status = Some("ported".into());
                let mut rust = rust_for_kind(kind);
                if menu {
                    push_unique(&mut rust, "crates/beichen-gameplay-world/src/blocks.rs");
                }
                e.rust = Some(rust);
            } else {
                e.status = Some("inert".into());
                if redstone {
                    e.note.get_or_insert_with(|| "inert by decision".into());
                }
            }
            seeded += 1;
        }
        write_file(&path, "block", &ids, &map)?;
    }

    let ported_blocks: HashSet<String> = {
        let map = load_file(&kind_path(ctx, "block"), "block")?;
        map.iter()
            .filter(|(_, e)| e.status.as_deref() == Some("ported"))
            .map(|(k, _)| k.clone())
            .collect()
    };
    let ported_block_items: HashSet<String> = (0..Block::count())
        .filter_map(|i| {
            let b = Block(i as u16);
            if ported_blocks.contains(b.name()) {
                b.record().item.map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();

    {
        let path = kind_path(ctx, "item");
        let ids = registry_item_ids();
        let mut map = load_file(&path, "item")?;
        for id in &ids {
            let e = map.entry(id.clone()).or_default();
            if e.status.is_some() {
                continue;
            }
            let class = item_classes
                .get(id)
                .map(String::as_str)
                .unwrap_or(PLAIN_ITEM);
            fill_vanilla_behavior(e, class);
            let snbt = Item::from_name(id)
                .and_then(|it| it.components_snbt())
                .unwrap_or("");
            let consumable = snbt.contains("\"minecraft:food\":") || snbt.contains("\"minecraft:consumable\":");
            let armor_tool_weapon = item_is_armor_tool_weapon(snbt);
            let dispatch = use_item_ids.contains(id);
            let of_ported_block = ported_block_items.contains(id);
            let ported = dispatch || consumable || armor_tool_weapon || of_ported_block;
            e.feature
                .get_or_insert_with(|| item_feature(id, class, snbt, of_ported_block).to_string());
            if ported {
                e.status = Some("ported".into());
                e.rust = Some(rust_for_item(
                    id,
                    dispatch,
                    consumable,
                    armor_tool_weapon,
                    of_ported_block,
                    &bucket_ids,
                    &throw_ids,
                ));
            } else {
                e.status = Some("inert".into());
            }
            seeded += 1;
        }
        write_file(&path, "item", &ids, &map)?;
    }

    {
        let path = kind_path(ctx, "entity");
        let ids = registry_entity_ids();
        let mut map = load_file(&path, "entity")?;
        for id in &ids {
            let e = map.entry(id.clone()).or_default();
            if e.status.is_some() {
                continue;
            }
            let class = entity_classes
                .get(id)
                .cloned()
                .unwrap_or_else(|| "net.minecraft.world.entity.Entity".into());
            fill_vanilla_behavior(e, &class);
            let ported = entity_ported.contains(id) || id == "minecraft:player";
            e.feature
                .get_or_insert_with(|| entity_feature(id, &class).to_string());
            if ported {
                e.status = Some("ported".into());
                e.rust = Some(rust_for_entity(id));
            } else {
                e.status = Some("inert".into());
            }
            seeded += 1;
        }
        write_file(&path, "entity", &ids, &map)?;
    }

    println!("coverage seed: filled status on {seeded} entries");
    Ok(0)
}

/// Per-file tallies. `accepted` entries count neither as ported nor missing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Counts {
    total: usize,
    ported: usize,
    accepted: usize,
    inert: usize,
    missing: usize,
    no_status: usize,
    missing_by_feature: BTreeMap<String, usize>,
}

fn counts(map: &BTreeMap<String, Entry>) -> Counts {
    let mut c = Counts {
        total: map.len(),
        ..Counts::default()
    };
    for e in map.values() {
        match e.status.as_deref() {
            Some("ported") => c.ported += 1,
            Some("accepted") => c.accepted += 1,
            Some("inert") => {
                c.inert += 1;
                if e.vanilla_behavior == Some(true) {
                    c.missing += 1;
                    let feat = e.feature.as_deref().unwrap_or("?");
                    *c.missing_by_feature.entry(feat.to_string()).or_default() += 1;
                }
            }
            _ => c.no_status += 1,
        }
    }
    c
}

/// `status = "accepted"` is a decision record: it must say why.
fn validate_entry(kind: &str, id: &str, e: &Entry) -> Res<()> {
    if e.status.as_deref() != Some("accepted") {
        return Ok(());
    }
    match e.note.as_deref() {
        Some(n) if !n.trim().is_empty() => Ok(()),
        _ => Err(format!(
            "coverage {kind} {id:?}: status = \"accepted\" requires a non-empty note"
        )),
    }
}

fn report(ctx: &Ctx, required_uhc: bool) -> Res<i32> {
    for kind in ["block", "item", "entity"] {
        let label = match kind {
            "block" => "blocks",
            "item" => "items",
            "entity" => "entities",
            _ => kind,
        };
        let map = load_file(&kind_path(ctx, kind), kind)?;
        let c = counts(&map);
        println!(
            "{label}: {} total, {} ported, {} accepted, {} inert, {} missing, {} unseeded",
            c.total, c.ported, c.accepted, c.inert, c.missing, c.no_status
        );
        if !c.missing_by_feature.is_empty() {
            println!("  missing per feature:");
            for (f, n) in &c.missing_by_feature {
                println!("    {f}: {n}");
            }
        }
    }
    if required_uhc {
        let required = required_uhc_entities(ctx)?;
        let map = load_file(&kind_path(ctx, "entity"), "entity")?;
        let mut still = Vec::new();
        for id in &required {
            let inert = map
                .get(id)
                .and_then(|e| e.status.as_deref())
                .map(|s| s != "ported")
                .unwrap_or(true);
            if inert {
                still.push(id.clone());
            }
        }
        println!(
            "required uhc entities: {} total, {} still inert",
            required.len(),
            still.len()
        );
        for id in &still {
            println!("  {id}");
        }
    }
    Ok(0)
}

fn fill_vanilla_behavior(e: &mut Entry, class: &str) {
    if e.vanilla_behavior.is_none() {
        e.vanilla_behavior = Some(vanilla_behavior_class(class));
    }
}

fn vanilla_behavior_class(class: &str) -> bool {
    class != PLAIN_BLOCK && class != PLAIN_ITEM && class != PLAIN_BLOCK_ITEM
}

fn registry_block_ids() -> Vec<String> {
    (0..Block::count())
        .map(|i| Block(i as u16).name().to_string())
        .collect()
}
fn registry_item_ids() -> Vec<String> {
    (0..Item::count())
        .map(|i| Item(i as u16).name().to_string())
        .collect()
}
fn registry_entity_ids() -> Vec<String> {
    (0..EntityType::count())
        .map(|i| EntityType(i as u16).name().to_string())
        .collect()
}

fn load_classes(ctx: &Ctx, file: &str, array: &str) -> Res<HashMap<String, String>> {
    let path = ctx.root.join("crates/data/assets").join(file);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
    let mut out = HashMap::new();
    let arr = v[array]
        .as_array()
        .ok_or_else(|| format!("{file}: missing {array}"))?;
    for row in arr {
        if let (Some(name), Some(class)) = (row["name"].as_str(), row["class"].as_str()) {
            out.insert(name.to_string(), class.to_string());
        }
    }
    Ok(out)
}

fn parse_menu_block_ids(ctx: &Ctx) -> Res<HashSet<String>> {
    let path = ctx.root.join("crates/beichen-gameplay-world/src/blocks.rs");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let start = text
        .find("fn try_open_block_menu")
        .ok_or("try_open_block_menu not found")?;
    let body = &text[start..];
    let end = body[1..]
        .find("\nfn ")
        .map(|i| i + 1)
        .unwrap_or(body.len());
    Ok(parse_minecraft_ids_in(&body[..end]))
}

fn parse_entity_kind_names(ctx: &Ctx) -> Res<HashSet<String>> {
    let path = ctx.root.join("crates/beichen-player/src/entity/store.rs");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let start = text
        .find("fn type_name")
        .ok_or("EntityKind::type_name not found")?;
    let body = &text[start..];
    let end = body[1..]
        .find("\n    pub fn ")
        .map(|i| i + 1)
        .unwrap_or(body.len());
    Ok(parse_minecraft_ids_in(&body[..end]))
}

fn parse_quoted_minecraft_ids(path: &Path, after: Option<&str>) -> Res<HashSet<String>> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let slice = if let Some(marker) = after {
        let start = text.find(marker).ok_or_else(|| {
            format!("{}: {marker} not found", path.display())
        })?;
        let body = &text[start..];
        let end = body[1..]
            .find("\npub fn ")
            .or_else(|| body[1..].find("\nfn "))
            .map(|i| i + 1)
            .unwrap_or(body.len());
        &body[..end]
    } else {
        &text
    };
    Ok(parse_minecraft_ids_in(slice))
}

fn parse_minecraft_ids_in(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut rest = text;
    while let Some(p) = rest.find("minecraft:") {
        let s = &rest[p..];
        let end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '/'))
            .unwrap_or(s.len());
        let id = &s[..end];
        if id.starts_with("minecraft:") && id.len() > "minecraft:".len() {
            out.insert(id.to_string());
        }
        rest = &s[id.len().max(1)..];
    }
    out
}

fn is_redstone_block(id: &str) -> bool {
    matches!(
        id,
        "minecraft:redstone_wire"
            | "minecraft:repeater"
            | "minecraft:comparator"
            | "minecraft:piston"
            | "minecraft:sticky_piston"
            | "minecraft:piston_head"
            | "minecraft:moving_piston"
            | "minecraft:observer"
            | "minecraft:hopper"
            | "minecraft:dropper"
            | "minecraft:dispenser"
            | "minecraft:lever"
            | "minecraft:tripwire"
            | "minecraft:tripwire_hook"
            | "minecraft:daylight_detector"
            | "minecraft:target"
            | "minecraft:sculk_sensor"
            | "minecraft:calibrated_sculk_sensor"
            | "minecraft:sculk_shrieker"
            | "minecraft:note_block"
            | "minecraft:powered_rail"
            | "minecraft:detector_rail"
            | "minecraft:activator_rail"
            | "minecraft:redstone_torch"
            | "minecraft:redstone_wall_torch"
    ) || id.ends_with("_button")
        || id.ends_with("_pressure_plate")
}

fn block_feature(id: &str, class: &str, kind: Kind, menu: bool) -> &'static str {
    if is_redstone_block(id) {
        return "redstone";
    }
    if matches!(id, "minecraft:enchanting_table") {
        return "enchanting";
    }
    if matches!(
        id,
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
    ) {
        return "furnaces";
    }
    if id == "minecraft:brewing_stand" {
        return "brewing";
    }
    if matches!(id, "minecraft:spawner" | "minecraft:trial_spawner") {
        return "spawners";
    }
    if class.contains("NetherPortal")
        || class.contains("EndPortal")
        || class.contains("EndGateway")
    {
        return "portals";
    }
    if menu {
        return "menus";
    }
    match kind {
        Kind::Liquid => "fluids",
        Kind::Fire => "fire",
        Kind::Falling => "falling_blocks",
        Kind::Tnt => "explosions",
        Kind::Leaf | Kind::Soil => "random_ticks",
        Kind::Rail => "vehicles",
        _ => "core",
    }
}

fn item_feature_guess(id: &str, class: &str) -> &'static str {
    if class.contains("Bucket") || id.ends_with("_bucket") || id == "minecraft:bucket" {
        return "fluids";
    }
    if class.contains("Boat") || class.contains("Minecart") {
        return "vehicles";
    }
    if class.contains("Potion") || id.contains("potion") || id == "minecraft:brewing_stand" {
        return "brewing";
    }
    "core"
}

fn item_feature(id: &str, class: &str, snbt: &str, of_ported_block: bool) -> &'static str {
    if of_ported_block {
        if is_redstone_block(id) {
            return "redstone";
        }
        if let Some(b) = Block::from_name(id) {
            let kind = raw_kind(b);
            return block_feature(id, "", kind, false);
        }
    }
    if snbt.contains("\"minecraft:potion_contents\":") || id.contains("potion") {
        return "brewing";
    }
    if matches!(
        id,
        "minecraft:bow"
            | "minecraft:crossbow"
            | "minecraft:trident"
            | "minecraft:snowball"
            | "minecraft:egg"
            | "minecraft:ender_pearl"
            | "minecraft:experience_bottle"
            | "minecraft:wind_charge"
            | "minecraft:firework_rocket"
            | "minecraft:arrow"
            | "minecraft:spectral_arrow"
            | "minecraft:tipped_arrow"
    ) {
        return "projectiles";
    }
    item_feature_guess(id, class)
}

fn item_is_armor_tool_weapon(snbt: &str) -> bool {
    if snbt.contains("\"minecraft:equippable\":")
        || snbt.contains("\"minecraft:weapon\":")
        || snbt.contains("\"minecraft:tool\":")
        || snbt.contains("\"minecraft:blocks_attacks\":")
    {
        return true;
    }
    // Default component dump always has `"minecraft:attribute_modifiers":[]`.
    // Anything else in that list is a real modifier (armor/tools/weapons).
    if let Some(i) = snbt.find("\"minecraft:attribute_modifiers\":") {
        let rest = &snbt[i + "\"minecraft:attribute_modifiers\":".len()..];
        let rest = rest.trim_start();
        return !rest.starts_with("[]");
    }
    false
}

fn entity_feature(id: &str, class: &str) -> &'static str {
    let p = class.replace('.', "/").replace('\\', "/");
    match id {
        "minecraft:item" => "item_entities",
        "minecraft:experience_orb" => "experience_orbs",
        "minecraft:tnt" => "explosions",
        "minecraft:falling_block" => "falling_blocks",
        "minecraft:player" => "core",
        "minecraft:villager" | "minecraft:wandering_trader" | "minecraft:zombie_villager" => {
            "villagers"
        }
        _ if p.contains("/vehicle/")
            || id.contains("_boat")
            || id.ends_with("_raft")
            || id.contains("minecart") =>
        {
            "vehicles"
        }
        _ if p.contains("/projectile/")
            || matches!(
                id,
                "minecraft:arrow"
                    | "minecraft:spectral_arrow"
                    | "minecraft:trident"
                    | "minecraft:snowball"
                    | "minecraft:egg"
                    | "minecraft:ender_pearl"
                    | "minecraft:splash_potion"
                    | "minecraft:lingering_potion"
                    | "minecraft:experience_bottle"
                    | "minecraft:wind_charge"
                    | "minecraft:firework_rocket"
                    | "minecraft:area_effect_cloud"
            ) =>
        {
            "projectiles"
        }
        _ if p.contains("/animal/")
            || p.contains("/monster/")
            || p.contains("/npc/")
            || p.contains("/boss/")
            || p.contains("/ambient/") =>
        {
            "mobs"
        }
        _ => "core",
    }
}

fn rust_for_kind(kind: Kind) -> Vec<String> {
    let mut v = vec!["crates/beichen-world/src/blocks/mod.rs".to_string()];
    let extra = match kind {
        Kind::Liquid => Some("crates/beichen-world/src/fluid.rs"),
        Kind::Fire => Some("crates/beichen-world/src/fire.rs"),
        Kind::Falling => Some("crates/beichen-world/src/blocks/falling.rs"),
        Kind::Brushable => Some("crates/beichen-world/src/brushable.rs"),
        Kind::Leaf => Some("crates/beichen-world/src/blocks/leaves.rs"),
        Kind::Soil => Some("crates/beichen-world/src/blocks/grow.rs"),
        Kind::Fence | Kind::Wall | Kind::Bars | Kind::FenceGate => {
            Some("crates/beichen-world/src/blocks/connect.rs")
        }
        Kind::FaceAttached
        | Kind::Ladder
        | Kind::Torch
        | Kind::HangOrSit
        | Kind::Cluster
        | Kind::Rod => Some("crates/beichen-world/src/blocks/attach.rs"),
        Kind::Stair
        | Kind::Slab
        | Kind::Door
        | Kind::Trapdoor
        | Kind::Axis
        | Kind::FacingOpposite
        | Kind::FacingNearestOpposite
        | Kind::FacingPlayer => Some("crates/beichen-world/src/blocks/dir.rs"),
        Kind::Tnt
        | Kind::Scaffold
        | Kind::Snow
        | Kind::Cobweb
        | Kind::Rail
        | Kind::Rot16
        | Kind::BelowSturdy => Some("crates/beichen-world/src/blocks/misc.rs"),
        // The ceiling-attached survival (`canSurvive`/`updateShape`) lives in
        // `blocks/mod.rs` itself, so the base entry already names its owner.
        Kind::CeilingAttached => None,
        // The hardening checks (`touchLiquid`/`shouldSolidify`) are in
        // `misc.rs`; the fall itself is the shared `falling.rs` path.
        Kind::ConcretePowder => Some("crates/beichen-world/src/blocks/misc.rs"),
        Kind::NetherPortal => Some("crates/beichen-world/src/portal/shape.rs"),
        Kind::Speleothem => Some("crates/beichen-world/src/blocks/dripstone.rs"),
        Kind::RedstoneWire => Some("crates/beichen-world/src/blocks/redstone_wire.rs"),
        Kind::Plain => None,
    };
    if let Some(p) = extra {
        v.push(p.to_string());
    }
    v
}

fn rust_for_item(
    id: &str,
    dispatch: bool,
    consumable: bool,
    armor_tool_weapon: bool,
    of_ported_block: bool,
    buckets: &HashSet<String>,
    throws: &HashSet<String>,
) -> Vec<String> {
    let mut v = Vec::new();
    if buckets.contains(id) {
        push_unique(&mut v, "crates/beichen-gameplay-world/src/buckets.rs");
    }
    if throws.contains(id)
        || matches!(
            id,
            "minecraft:bow" | "minecraft:crossbow" | "minecraft:trident"
        )
    {
        push_unique(&mut v, "crates/beichen-combat/src/projectiles.rs");
    }
    if dispatch || consumable {
        push_unique(&mut v, "crates/beichen-gameplay-world/src/items.rs");
    }
    if armor_tool_weapon {
        push_unique(&mut v, "crates/beichen-combat/src/combat.rs");
        push_unique(&mut v, "crates/beichen-gameplay-world/src/items.rs");
    }
    if of_ported_block {
        push_unique(&mut v, "crates/beichen-world/src/blocks/mod.rs");
    }
    if v.is_empty() {
        v.push("crates/beichen-gameplay-world/src/items.rs".into());
    }
    v
}

fn rust_for_entity(id: &str) -> Vec<String> {
    let mut v = vec!["crates/beichen-player/src/entity/store.rs".to_string()];
    if id == "minecraft:player" {
        return vec!["crates/beichen-player/src/lib.rs".into()];
    }
    match id {
        "minecraft:item"
        | "minecraft:experience_orb"
        | "minecraft:tnt"
        | "minecraft:falling_block"
        | "minecraft:tnt_minecart"
        | "minecraft:area_effect_cloud"
        | "minecraft:firework_rocket" => {
            push_unique(&mut v, "crates/beichen-mobs/src/entities.rs");
        }
        _ => {
            push_unique(&mut v, "crates/beichen-combat/src/projectiles.rs");
        }
    }
    v
}

fn push_unique(v: &mut Vec<String>, p: &str) {
    if !v.iter().any(|x| x == p) {
        v.push(p.to_string());
    }
}

fn required_uhc_entities(ctx: &Ctx) -> Res<Vec<String>> {
    let mut ids = HashSet::new();
    collect_spawn_types(
        &ctx.root
            .join(".vanilla/generated/data/minecraft/worldgen/biome"),
        &mut ids,
    )?;
    collect_spawn_types(
        &ctx.root
            .join(".vanilla/generated/data/minecraft/worldgen/structure"),
        &mut ids,
    )?;
    if let Some(uhc) = uhc_src(ctx) {
        collect_uhc_entity_types(&uhc, &mut ids)?;
    } else {
        eprintln!("coverage report: plugins/uhc/src not found; biome+structure only");
    }
    let known: HashSet<String> = registry_entity_ids().into_iter().collect();
    let mut out: Vec<String> = ids.into_iter().filter(|id| known.contains(id)).collect();
    out.sort();
    Ok(out)
}

fn uhc_src(ctx: &Ctx) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BEICHEN_UHC_SRC") {
        let path = PathBuf::from(p);
        if path.is_dir() {
            return Some(path);
        }
    }
    let local = ctx.root.join("plugins/uhc/src");
    if local.is_dir() {
        Some(local)
    } else {
        None
    }
}

fn collect_spawn_types(dir: &Path, out: &mut HashSet<String>) -> Res<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let rd = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for ent in rd {
        let ent = ent.map_err(|e| e.to_string())?;
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        walk_spawns(&v, out);
    }
    Ok(())
}

fn walk_spawns(v: &Value, out: &mut HashSet<String>) {
    match v {
        Value::Object(map) => {
            if let (Some(Value::String(ty)), true) = (
                map.get("type"),
                map.contains_key("weight") || map.contains_key("minCount") || map.contains_key("maxCount"),
            ) {
                if ty.starts_with("minecraft:") {
                    out.insert(ty.clone());
                }
            }
            for child in map.values() {
                walk_spawns(child, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                walk_spawns(child, out);
            }
        }
        _ => {}
    }
}

fn collect_uhc_entity_types(dir: &Path, out: &mut HashSet<String>) -> Res<()> {
    visit_java(dir, &mut |text| {
        let mut rest = text;
        while let Some(p) = rest.find("EntityType.") {
            let s = &rest[p + "EntityType.".len()..];
            let name: String = s
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || *c == '_' || c.is_ascii_digit())
                .collect();
            if !name.is_empty() {
                if let Some(id) = bukkit_entity_to_id(&name) {
                    out.insert(id);
                }
            }
            rest = &s[name.len().max(1)..];
        }
    })
}

fn visit_java(dir: &Path, f: &mut impl FnMut(&str)) -> Res<()> {
    let rd = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for ent in rd {
        let ent = ent.map_err(|e| e.to_string())?;
        let path = ent.path();
        if path.is_dir() {
            visit_java(&path, f)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("java") {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            f(&text);
        }
    }
    Ok(())
}

fn bukkit_entity_to_id(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "mushroom_cow" => "mooshroom",
        "snowman" => "snow_golem",
        "fishing_hook" => "fishing_bobber",
        "thrown_exp_bottle" => "experience_bottle",
        "primed_tnt" => "tnt",
        "dropped_item" => "item",
        "ender_crystal" => "end_crystal",
        "ender_dragon" => "ender_dragon",
        "splash_potion" => "splash_potion",
        "lingering_potion" => "lingering_potion",
        _ => &lower,
    };
    Some(format!("minecraft:{mapped}"))
}

fn load_file(path: &Path, kind: &str) -> Res<BTreeMap<String, Entry>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: toml::Value = text
        .parse()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = BTreeMap::new();
    let Some(table) = v.get(kind).and_then(|x| x.as_table()) else {
        return Ok(out);
    };
    for (id, row) in table {
        let Some(row) = row.as_table() else { continue };
        let e = entry_from_toml(row);
        validate_entry(kind, id, &e)?;
        out.insert(id.clone(), e);
    }
    Ok(out)
}

fn entry_from_toml(row: &toml::map::Map<String, toml::Value>) -> Entry {
    Entry {
        status: row.get("status").and_then(|v| v.as_str()).map(str::to_string),
        vanilla_behavior: row.get("vanilla_behavior").and_then(|v| v.as_bool()),
        feature: row.get("feature").and_then(|v| v.as_str()).map(str::to_string),
        rust: row.get("rust").and_then(|v| v.as_array()).map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        }),
        note: row.get("note").and_then(|v| v.as_str()).map(str::to_string),
    }
}

fn write_file(
    path: &Path,
    kind: &str,
    registry_order: &[String],
    map: &BTreeMap<String, Entry>,
) -> Res<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut s = String::new();
    s.push_str("# Generated by `cargo xtask coverage`. `sync` appends missing ids without\n");
    s.push_str("# a status line; `seed` fills status only when absent. Never drop entries.\n\n");
    let mut seen = HashSet::new();
    for id in registry_order {
        if let Some(e) = map.get(id) {
            write_entry(&mut s, kind, id, e);
            seen.insert(id);
        }
    }
    for (id, e) in map {
        if !seen.contains(id) {
            write_entry(&mut s, kind, id, e);
        }
    }
    fs::write(path, s).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

fn write_entry(s: &mut String, kind: &str, id: &str, e: &Entry) {
    s.push_str(&format!("[{kind}.{id:?}]\n"));
    if let Some(st) = &e.status {
        s.push_str(&format!("status = {st:?}\n"));
    }
    if let Some(vb) = e.vanilla_behavior {
        s.push_str(&format!("vanilla_behavior = {vb}\n"));
    }
    if let Some(f) = &e.feature {
        s.push_str(&format!("feature = {f:?}\n"));
    }
    if let Some(rust) = &e.rust {
        if !rust.is_empty() {
            let inner: Vec<String> = rust.iter().map(|p| format!("{p:?}")).collect();
            s.push_str(&format!("rust = [{}]\n", inner.join(", ")));
        }
    }
    if let Some(n) = &e.note {
        s.push_str(&format!("note = {n:?}\n"));
    }
    s.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        status: Option<&str>,
        vanilla_behavior: Option<bool>,
        note: Option<&str>,
    ) -> Entry {
        Entry {
            status: status.map(str::to_string),
            vanilla_behavior,
            feature: Some("core".into()),
            rust: None,
            note: note.map(str::to_string),
        }
    }

    #[test]
    fn accepted_without_note_rejected() {
        for note in [None, Some(""), Some("   ")] {
            let e = entry(Some("accepted"), Some(true), note);
            let err = validate_entry("item", "minecraft:x", &e)
                .expect_err("accepted without a non-empty note must fail");
            assert!(err.contains("minecraft:x"), "error must name the entry: {err}");
            assert!(err.contains("accepted"), "error must name the status: {err}");
            assert!(err.contains("note"), "error must name the missing note: {err}");
        }
        let ok = entry(
            Some("accepted"),
            Some(true),
            Some("technical/creative-only; outside the survival bar"),
        );
        validate_entry("item", "minecraft:x", &ok).expect("accepted with a note is valid");
        let plain = entry(Some("inert"), Some(true), None);
        validate_entry("item", "minecraft:x", &plain).expect("non-accepted entries need no note");
    }

    #[test]
    fn accepted_without_note_rejected_on_load() {
        let path = std::env::temp_dir().join(format!(
            "beichen-coverage-test-{}-accepted.toml",
            std::process::id()
        ));
        fs::write(
            &path,
            "[item.\"minecraft:x\"]\nstatus = \"accepted\"\nvanilla_behavior = true\n",
        )
        .unwrap();
        let err = load_file(&path, "item").expect_err("load must reject accepted without note");
        fs::remove_file(&path).ok();
        assert!(err.contains("minecraft:x"), "error must name the entry: {err}");
    }

    #[test]
    fn accepted_excluded_from_missing() {
        let mut map = BTreeMap::new();
        map.insert("minecraft:ported".to_string(), entry(Some("ported"), Some(true), None));
        map.insert("minecraft:inert".to_string(), entry(Some("inert"), Some(true), None));
        map.insert(
            "minecraft:plain".to_string(),
            entry(Some("inert"), Some(false), None),
        );
        map.insert(
            "minecraft:accepted".to_string(),
            entry(
                Some("accepted"),
                Some(true),
                Some("technical/creative-only; outside the survival bar"),
            ),
        );
        let c = counts(&map);
        assert_eq!(c.total, 4);
        assert_eq!(c.ported, 1);
        assert_eq!(c.accepted, 1);
        assert_eq!(c.inert, 2);
        assert_eq!(c.missing, 1, "accepted counts neither ported nor missing");
        assert_eq!(c.no_status, 0);
    }
}
