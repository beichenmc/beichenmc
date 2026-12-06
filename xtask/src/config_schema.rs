//! `cargo xtask config-schema [--reference <dir>]` — rebuild
//! `crates/paper/assets/schema.json` from the captured reference configs.
//!
//! The schema is a flat JSON array, one entry per config leaf:
//! `{"section": S, "path": [seg, …], "type": T, "default": <json>}` where S is
//! one of `bukkit`, `spigot`, `paper-global`, `paper-world`, `purpur` (the
//! files `bukkit.yml`, `spigot.yml`, `paper-global.yml`,
//! `paper-world-defaults.yml`, `purpur.yml`), `path` is the list of YAML key
//! segments (keys may contain dots, so segments are never joined), and T is
//! `bool`, `int`, `float`, `string`, `list` or `map`. A `map` entry is a
//! mapping whose keys are data — registry ids, numbers, mob or item names —
//! stored as a single leaf with the whole mapping as its default (see
//! `DATA_KEYED` plus the `:`/all-numeric heuristic in `data_keyed`). Mappings
//! whose keys are config options are walked recursively. `_version` and
//! `config-version` at a file's top level are skipped; `server.properties`
//! is not part of the schema (it is keyed separately).
//!
//! `--reference <dir>` names the directory holding the five files; without it
//! the single subdirectory of `crates/paper/reference/` is used.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};
use serde_yaml::Value as Yaml;

use crate::Res;

/// Reference file for each section, in the order `schema.json` keeps.
const SECTIONS: [(&str, &str); 5] = [
    ("bukkit", "bukkit.yml"),
    ("spigot", "spigot.yml"),
    ("paper-global", "paper-global.yml"),
    ("paper-world", "paper-world-defaults.yml"),
    ("purpur", "purpur.yml"),
];

/// Top-level keys that version the file itself, not a knob.
const SKIP_KEYS: [&str; 2] = ["_version", "config-version"];

const REFERENCE_ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/paper/reference");
const SCHEMA_JSON: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../crates/paper/assets/schema.json"
);

/// Mappings whose keys are data and are stored as one `map` leaf with the
/// whole mapping as default, instead of one entry per key. Paths are segment
/// lists — keys may contain dots, so they are never joined. The `:`
/// (registry id) and all-numeric heuristics in `data_keyed` cover
/// `paper-global.anticheat.obfuscation.items.model-overrides`,
/// `paper-global.packet-limiter.overrides`,
/// `purpur.settings.blast-resistance-overrides` and
/// `purpur.settings.block-fall-multipliers`; the list below names the
/// name-keyed maps the heuristics cannot see.
const DATA_KEYED: &[(&str, &[&str])] = &[
    // bukkit.yml
    ("bukkit", &["spawn-limits"]),
    // spigot.yml
    ("spigot", &["settings", "attribute"]),
    ("spigot", &["world-settings", "default", "growth"]),
    // paper-global.yml
    (
        "paper-global",
        &["anticheat", "obfuscation", "items", "model-overrides"],
    ),
    ("paper-global", &["packet-limiter", "overrides"]),
    // paper-world-defaults.yml
    ("paper-world", &["chunks", "entity-per-chunk-save-limit"]),
    (
        "paper-world",
        &["entities", "behavior", "door-breaking-difficulty"],
    ),
    (
        "paper-world",
        &["entities", "behavior", "mobs-can-always-pick-up-loot"],
    ),
    (
        "paper-world",
        &["entities", "mob-effects", "immune-to-wither-effect"],
    ),
    (
        "paper-world",
        &["entities", "spawning", "alt-item-despawn-rate", "items"],
    ),
    ("paper-world", &["entities", "spawning", "despawn-ranges"]),
    ("paper-world", &["entities", "spawning", "despawn-time"]),
    ("paper-world", &["entities", "spawning", "spawn-limits"]),
    ("paper-world", &["entities", "spawning", "ticks-per-spawn"]),
    ("paper-world", &["tick-rates", "behavior"]),
    ("paper-world", &["tick-rates", "sensor"]),
    ("paper-world", &["max-growth-height"]),
    // purpur.yml
    ("purpur", &["settings", "blocks"]),
    ("purpur", &["settings", "blast-resistance-overrides"]),
    ("purpur", &["settings", "block-fall-multipliers"]),
    ("purpur", &["world-settings", "default", "blocks"]),
    ("purpur", &["world-settings", "default", "tools"]),
    ("purpur", &["world-settings", "default", "mobs"]),
    (
        "purpur",
        &["world-settings", "default", "gameplay-mechanics", "item"],
    ),
    (
        "purpur",
        &[
            "world-settings",
            "default",
            "gameplay-mechanics",
            "projectile-offset",
        ],
    ),
    (
        "purpur",
        &[
            "world-settings",
            "default",
            "gameplay-mechanics",
            "projectile-damage",
        ],
    ),
    (
        "purpur",
        &[
            "world-settings",
            "default",
            "gameplay-mechanics",
            "minecart",
            "controllable",
            "block-speed",
        ],
    ),
];

/// The single subdirectory of `crates/paper/reference/`, when `--reference`
/// is not passed.
fn default_reference() -> Res<PathBuf> {
    let root = Path::new(REFERENCE_ROOT);
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    match dirs.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(format!(
            "{}: expected exactly one reference directory, found {}; pass --reference <dir>",
            root.display(),
            dirs.len()
        )),
    }
}

/// A mapping key as a path segment. YAML keys are almost always strings;
/// numeric and boolean keys get their scalar spelling.
fn yaml_key(v: &Yaml) -> String {
    match v {
        Yaml::String(s) => s.clone(),
        Yaml::Bool(b) => b.to_string(),
        Yaml::Number(n) => n.to_string(),
        other => serde_yaml::to_string(other)
            .map(|s| s.trim_end().to_string())
            .unwrap_or_default(),
    }
}

/// A YAML value as the JSON `default` of a schema entry.
fn yaml_to_json(v: &Yaml) -> Json {
    match v {
        Yaml::Null => Json::Null,
        Yaml::Bool(b) => Json::from(*b),
        Yaml::Number(n) => {
            if let Some(i) = n.as_i64() {
                Json::from(i)
            } else if let Some(u) = n.as_u64() {
                Json::from(u)
            } else {
                Json::from(n.as_f64().unwrap_or_default())
            }
        }
        Yaml::String(s) => Json::from(s.clone()),
        Yaml::Sequence(seq) => Json::Array(seq.iter().map(yaml_to_json).collect()),
        Yaml::Mapping(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(yaml_key(k), yaml_to_json(v));
            }
            Json::Object(out)
        }
        Yaml::Tagged(t) => yaml_to_json(&t.value),
    }
}

/// Whether `m` is a data-keyed mapping (`map` leaf): the explicit
/// `DATA_KEYED` list, or any key that is a registry id (`:`) or a number.
fn data_keyed(section: &str, path: &[String], m: &serde_yaml::Mapping) -> bool {
    if DATA_KEYED
        .iter()
        .any(|(s, p)| *s == section && path.iter().map(String::as_str).eq(p.iter().copied()))
    {
        return true;
    }
    m.keys().any(|k| {
        let s = yaml_key(k);
        s.contains(':') || s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok()
    })
}

fn leaf(section: &'static str, path: Vec<String>, kind: &str, v: &Yaml, out: &mut Vec<Json>) {
    out.push(serde_json::json!({
        "section": section,
        "path": path,
        "type": kind,
        "default": yaml_to_json(v),
    }));
}

/// Append one schema entry per leaf under `v`.
fn walk(section: &'static str, path: Vec<String>, v: &Yaml, out: &mut Vec<Json>) {
    match v {
        Yaml::Mapping(m) if !m.is_empty() && !data_keyed(section, &path, m) => {
            for (k, child) in m {
                let mut p = path.clone();
                p.push(yaml_key(k));
                walk(section, p, child, out);
            }
        }
        Yaml::Mapping(_) => leaf(section, path, "map", v, out),
        Yaml::Sequence(_) => leaf(section, path, "list", v, out),
        Yaml::Bool(_) => leaf(section, path, "bool", v, out),
        Yaml::Number(n) => leaf(
            section,
            path,
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            },
            v,
            out,
        ),
        Yaml::Tagged(t) => walk(section, path, &t.value, out),
        // String and Null.
        _ => leaf(section, path, "string", v, out),
    }
}

/// `cargo xtask config-schema [--reference <dir>]`
pub fn config_schema(args: &[String]) -> Res<i32> {
    let mut reference: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--reference" => {
                i += 1;
                let dir = args.get(i).ok_or("--reference needs a directory")?;
                reference = Some(PathBuf::from(dir));
            }
            other => return Err(format!("unknown config-schema argument {other}")),
        }
        i += 1;
    }
    let dir = match reference {
        Some(d) => d,
        None => default_reference()?,
    };

    let mut entries: Vec<Json> = Vec::new();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for (section, file) in SECTIONS {
        let path = dir.join(file);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc: Yaml =
            serde_yaml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let Yaml::Mapping(root) = &doc else {
            return Err(format!("{}: top level is not a mapping", path.display()));
        };
        let before = entries.len();
        for (k, v) in root {
            let key = yaml_key(k);
            if SKIP_KEYS.contains(&key.as_str()) {
                continue;
            }
            walk(section, vec![key], v, &mut entries);
        }
        counts.push((section, entries.len() - before));
    }

    let out_path = Path::new(SCHEMA_JSON);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut text = serde_json::to_string_pretty(&Json::Array(entries))
        .map_err(|e| format!("schema.json: {e}"))?;
    text.push('\n');
    fs::write(out_path, text).map_err(|e| format!("{}: {e}", out_path.display()))?;

    for (section, n) in &counts {
        println!("{section}: {n}");
    }
    println!("total: {}", counts.iter().map(|c| c.1).sum::<usize>());
    println!("wrote {}", out_path.display());
    Ok(0)
}
