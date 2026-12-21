//! `/datapack enable|disable|list` (`server/commands/DataPackCommand`).
//!
//! Vanilla keeps the selected packs in the `PackRepository` (persisted in
//! `level.dat`'s `DataPacks`); `/datapack enable` inserts one and reloads the
//! resources, `/datapack disable` removes one and reloads
//! (`DataPackCommand`). The port's packs are the profile's
//! `[world] datapacks` list plus `<world>/datapacks/*`; this module keeps the
//! selection in `<world>/data/minecraft/datapacks.json` (`{"Enabled":[…]}`,
//! vanilla's `DataPacks` field names) so a `/datapack` choice survives a
//! restart, and `reload_functions` reads it.
//!
//! The port has no `PackRepository`: a pack's id is its directory name, and
//! `enable`/`disable` rewrite the selection and then run the same `/reload`
//! path the function library, predicates and enchantment overlay use.

use std::path::{Path, PathBuf};

use mc_protocol::text::Text;

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS`.
const GAMEMASTERS: u8 = 2;
/// `DataPackCommand.create` requires `LEVEL_OWNERS`.
const OWNERS: u8 = 4;

/// `<world>/data/minecraft/datapacks.json` — vanilla's `DataPacks` field.
const STATE_FILE: &str = "data/minecraft/datapacks.json";

/// The persisted selection: the enabled pack ids in pack order.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct DatapackSelection {
    /// `DataPacks.enabled` — directory names, in pack order.
    pub enabled: Vec<String>,
}

impl DatapackSelection {
    /// Read the world's selection; a missing file means "the profile list
    /// only" (an empty selection, so `defaults` applies — see [`resolve`]).
    pub fn load(world_dir: &Path) -> Self {
        let path = world_dir.join(STATE_FILE);
        let Ok(bytes) = std::fs::read(&path) else { return Self::default() };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            tracing::warn!("datapacks.json: unreadable, ignoring the saved selection");
            return Self::default();
        };
        let arrays = ["Enabled", "enabled"];
        for key in arrays {
            if let Some(list) = json.get(key).and_then(|v| v.as_array()) {
                let mut seen = rustc_hash::FxHashSet::default();
                let mut enabled = Vec::with_capacity(list.len());
                for item in list {
                    if let Some(s) = item.as_str() {
                        let norm = s.strip_prefix("file/").unwrap_or(s).to_string();
                        if seen.insert(norm.clone()) {
                            enabled.push(norm);
                        }
                    }
                }
                return Self { enabled };
            }
        }
        Self::default()
    }

    /// Write the selection (vanilla `LevelStorageSource` writes `DataPacks`).
    pub fn save(&self, world_dir: &Path) {
        let path = world_dir.join(STATE_FILE);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::json!({ "Enabled": self.enabled, "Disabled": [] });
        match serde_json::to_vec_pretty(&json) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&path, bytes) {
                    tracing::warn!("datapacks.json: write {} failed: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("datapacks.json: encode failed: {e}"),
        }
    }

    /// Whether `selection` was ever written (an unwritten world follows the
    /// profile list only).
    pub fn exists(world_dir: &Path) -> bool {
        world_dir.join(STATE_FILE).is_file()
    }
}

/// Every pack the world can load: `<world>/datapacks/*` (either a directory
/// with `pack.mcmeta` or a `.zip` archive with root `pack.mcmeta`), as
/// `(id, path)` sorted by id.
pub fn available_packs(world_dir: &Path) -> Vec<(String, PathBuf)> {
    mc_data::pack::discover_packs_in(&world_dir.join("datapacks"))
}

/// Split-resolve datapacks into `(strict_profile_packs, lenient_world_packs)`,
/// deduplicating canonical paths across both lists while preserving order.
pub fn resolve_split(
    world_dir: &Path,
    profile_packs: &[String],
    selection: &DatapackSelection,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut seen: rustc_hash::FxHashSet<PathBuf> = rustc_hash::FxHashSet::default();
    let mut profile_out: Vec<PathBuf> = Vec::new();
    let mut push_unique = |target: &mut Vec<PathBuf>, p: PathBuf| {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            target.push(p);
        }
    };
    for raw in profile_packs {
        let path = PathBuf::from(raw);
        let expanded = mc_data::pack::expand_pack_arg(&path);
        if expanded.is_empty() {
            push_unique(&mut profile_out, path);
        } else {
            for p in expanded {
                push_unique(&mut profile_out, p);
            }
        }
    }
    let mut world_out: Vec<PathBuf> = Vec::new();
    let available = available_packs(world_dir);
    if DatapackSelection::exists(world_dir) {
        for id in &selection.enabled {
            let norm = id.strip_prefix("file/").unwrap_or(id.as_str());
            if let Some((_, path)) = available.iter().find(|(name, _)| name == norm) {
                push_unique(&mut world_out, path.clone());
            }
        }
    } else {
        // No saved selection: every world pack stays on (the pre-`/datapack`
        // behaviour).
        for (_, path) in available {
            push_unique(&mut world_out, path);
        }
    }
    (profile_out, world_out)
}

/// The pack paths (directories or `.zip` archives) the resource loaders read:
/// the profile's `[world] datapacks` (always on, in list order; a folder of
/// packs expands to its sorted child packs) followed by the enabled
/// `<world>/datapacks/*` in selection order, deduplicated.
pub fn resolve(world_dir: &Path, profile_packs: &[String], selection: &DatapackSelection) -> Vec<PathBuf> {
    let (mut profile_out, world_out) = resolve_split(world_dir, profile_packs, selection);
    profile_out.extend(world_out);
    profile_out
}

/// `/datapack` (`DataPackCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("datapack");
    d.require(root, GAMEMASTERS);
    // `list [available|enabled]`.
    let list = d.child(root, NodeKind::Literal("list".into()), GAMEMASTERS);
    d.on(list, GAMEMASTERS, |ctx| list_packs(ctx, None));
    let list_available = d.child(list, NodeKind::Literal("available".into()), GAMEMASTERS);
    d.on(list_available, GAMEMASTERS, |ctx| list_packs(ctx, Some(false)));
    let list_enabled = d.child(list, NodeKind::Literal("enabled".into()), GAMEMASTERS);
    d.on(list_enabled, GAMEMASTERS, |ctx| list_packs(ctx, Some(true)));
    // `enable <name> [first|last|before <existing>|after <existing>]`
    // . The bare/`first`/`last` forms are the ones the port's
    // flat pack list can express in order; `before`/`after` insert by id.
    let enable = d.child(root, NodeKind::Literal("enable".into()), GAMEMASTERS);
    let name = d.child(
        enable,
        NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Phrase },
        GAMEMASTERS,
    );
    d.ask_server(name);
    d.suggests(name, crate::suggest::Values::Datapacks { enabled: false });
    d.on(name, GAMEMASTERS, |ctx| enable_pack(ctx, Insert::Last, None));
    let first = d.child(name, NodeKind::Literal("first".into()), GAMEMASTERS);
    d.on(first, GAMEMASTERS, |ctx| enable_pack(ctx, Insert::First, None));
    let last = d.child(name, NodeKind::Literal("last".into()), GAMEMASTERS);
    d.on(last, GAMEMASTERS, |ctx| enable_pack(ctx, Insert::Last, None));
    for (lit, insert) in [("before", Insert::Before), ("after", Insert::After)] {
        let pos = d.child(name, NodeKind::Literal(lit.into()), GAMEMASTERS);
        let existing = d.child(
            pos,
            NodeKind::Argument { name: "existing".into(), arg: ArgumentKind::Phrase },
            GAMEMASTERS,
        );
        d.ask_server(existing);
        d.suggests(existing, crate::suggest::Values::Datapacks { enabled: true });
        d.on(existing, GAMEMASTERS, move |ctx| {
            let anchor = name_arg(&ctx.parsed.args[1]);
            enable_pack(ctx, insert, Some(anchor))
        });
    }
    // `disable <name>`.
    let disable = d.child(root, NodeKind::Literal("disable".into()), GAMEMASTERS);
    let disable_name = d.child(
        disable,
        NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Phrase },
        GAMEMASTERS,
    );
    d.ask_server(disable_name);
    d.suggests(disable_name, crate::suggest::Values::Datapacks { enabled: true });
    d.on(disable_name, GAMEMASTERS, disable_pack);
    // `create <id> <description>`.
    let create = d.child(root, NodeKind::Literal("create".into()), OWNERS);
    // `DataPackCommand.create` requires `LEVEL_OWNERS` where the root requires gamemasters: the node is the
    // one vanilla writes `.requires(...)` on (`Commands.COMMAND_NODE_INSPECTOR.isRestricted`).
    d.restrict(create);
    let create_id = d.child(
        create,
        NodeKind::Argument { name: "id".into(), arg: ArgumentKind::Phrase },
        OWNERS,
    );
    let create_desc = d.child(
        create_id,
        NodeKind::Argument { name: "description".into(), arg: ArgumentKind::Component },
        OWNERS,
    );
    d.on(create_desc, OWNERS, create_pack);
}

/// Where `enable` inserts the pack (`DataPackCommand.Inserter`).
#[derive(Clone, Copy)]
enum Insert {
    First,
    Last,
    Before,
    After,
}

/// `DataPackCommand.getPack` (`DataPackCommand`): the named pack must exist, and it
/// must be disabled to be enabled or enabled to be disabled. The feature checks (`ERROR_CANNOT_DISABLE_FEATURE`,
/// `ERROR_PACK_FEATURES_NOT_ENABLED`) have nothing to test here: this port has no feature packs.
fn get_pack(available: &[(String, PathBuf)], selection: &DatapackSelection, name: &str, enabling: bool) -> Result<String, String> {
    let normalized = name.strip_prefix("file/").unwrap_or(name);
    let Some((id, _)) = available
        .iter()
        .find(|(id, _)| id.as_str() == name || id.as_str() == normalized)
    else {
        return Err(lang_msg("commands.datapack.unknown", &[name]));
    };
    let enabled = selection.enabled.contains(id);
    if enabling && enabled {
        return Err(lang_msg("commands.datapack.enable.failed", &[id.as_str()]));
    }
    if !enabling && !enabled {
        return Err(lang_msg("commands.datapack.disable.failed", &[id.as_str()]));
    }
    Ok(id.clone())
}

/// `DataPackCommand.enablePack` (`DataPackCommand`): the inserter places the pack
/// (`first`, `last`, or next to an enabled `before`/`after` anchor, itself checked by `getPack`), then the command returns the
/// enabled count.
fn enable_pack(ctx: &mut CommandCtx, insert: Insert, anchor: Option<String>) -> Result<(), String> {
    let world_dir = ctx.server.core().config.world_dir.clone();
    let profile_packs = ctx.server.core().profile.world.datapacks.clone();
    let name = name_arg(&ctx.parsed.args[0]);
    let available = available_packs(&world_dir);
    let mut selection = current_selection(&world_dir, &profile_packs, &available);
    let id = get_pack(&available, &selection, &name, true)?;
    match insert {
        Insert::First => selection.enabled.insert(0, id.clone()),
        Insert::Last => selection.enabled.push(id.clone()),
        Insert::Before | Insert::After => {
            let Some(anchor) = anchor else { return Ok(()) };
            let anchor = get_pack(&available, &selection, &anchor, false)?;
            let Some(idx) = selection.enabled.iter().position(|e| *e == anchor) else {
                return Err(lang_msg("commands.datapack.disable.failed", &[&anchor]));
            };
            let at = if matches!(insert, Insert::Before) { idx } else { idx + 1 };
            selection.enabled.insert(at, id.clone());
        }
    }
    selection.save(&world_dir);
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.datapack.modify.enable", &[&id])),
    );
    reload_with_ctx(ctx)?;
    ctx.result = Some((true, selection.enabled.len() as i32));
    Ok(())
}

/// `DataPackCommand.disablePack` (`DataPackCommand`): the pack leaves the selection,
/// and the command returns the enabled count that remains.
fn disable_pack(ctx: &mut CommandCtx) -> Result<(), String> {
    let world_dir = ctx.server.core().config.world_dir.clone();
    let profile_packs = ctx.server.core().profile.world.datapacks.clone();
    let name = name_arg(&ctx.parsed.args[0]);
    let available = available_packs(&world_dir);
    let mut selection = current_selection(&world_dir, &profile_packs, &available);
    let id = get_pack(&available, &selection, &name, false)?;
    selection.enabled.retain(|e| *e != id);
    selection.save(&world_dir);
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.datapack.modify.disable", &[&id])),
    );
    reload_with_ctx(ctx)?;
    ctx.result = Some((true, selection.enabled.len() as i32));
    Ok(())
}

/// `DataPackCommand.list*`: `available` = every pack not enabled,
/// `enabled` = the selection, `list` = both.
fn list_packs(ctx: &mut CommandCtx, which: Option<bool>) -> Result<(), String> {
    let world_dir = ctx.server.core().config.world_dir.clone();
    let profile_packs = ctx.server.core().profile.world.datapacks.clone();
    let available = available_packs(&world_dir);
    let selection = current_selection(&world_dir, &profile_packs, &available);
    let mut count = 0i32;
    let show_available = |ctx: &mut CommandCtx, count: &mut i32| {
        let unselected: Vec<&str> = available
            .iter()
            .map(|(id, _)| id.as_str())
            .filter(|id| !selection.enabled.iter().any(|e| e == id))
            .collect();
        if unselected.is_empty() {
            player_cmds::send_feedback(
                ctx,
                Text::literal(lang_msg("commands.datapack.list.available.none", &[])),
            );
        } else {
            let list = unselected.join(", ");
            let line = lang_msg(
                "commands.datapack.list.available.success",
                &[&unselected.len().to_string(), &list],
            );
            player_cmds::send_feedback(ctx, Text::literal(line));
        }
        *count += unselected.len() as i32;
    };
    let show_enabled = |ctx: &mut CommandCtx, count: &mut i32| {
        let active: Vec<&str> = selection
            .enabled
            .iter()
            .map(String::as_str)
            .filter(|id| match available.iter().find(|(k, _)| k == id) {
                Some((_, path)) => mc_data::pack::PackSource::open(path).is_ok(),
                None => true,
            })
            .collect();
        if active.is_empty() {
            player_cmds::send_feedback(
                ctx,
                Text::literal(lang_msg("commands.datapack.list.enabled.none", &[])),
            );
        } else {
            let list = active.join(", ");
            let line = lang_msg(
                "commands.datapack.list.enabled.success",
                &[&active.len().to_string(), &list],
            );
            player_cmds::send_feedback(ctx, Text::literal(line));
        }
        *count += active.len() as i32;
    };
    match which {
        Some(false) => show_available(ctx, &mut count),
        Some(true) => show_enabled(ctx, &mut count),
        None => {
            show_enabled(ctx, &mut count);
            show_available(ctx, &mut count);
        }
    }
    ctx.result = Some((true, count));
    Ok(())
}

/// `DataPackCommand.createPack`: a `<world>/datapacks/<id>`
/// directory with `pack.mcmeta` and an empty `data/`.
fn create_pack(ctx: &mut CommandCtx) -> Result<(), String> {
    let world_dir = ctx.server.core().config.world_dir.clone();
    let id = name_arg(&ctx.parsed.args[0]);
    // `FileUtil.isValidPathSegment`: no separators, not `.`/`..`.
    if id.is_empty() || id.contains(['/', '\\', ':']) || id == "." || id == ".." {
        return Err(lang_msg("commands.datapack.create.invalid_name", &[&id]));
    }
    let dir = world_dir.join("datapacks").join(&id);
    if dir.exists() {
        return Err(lang_msg("commands.datapack.create.already_exists", &[&id]));
    }
    // P2-06: if no selection file existed yet, persist the pre-existing
    // enabled world packs first so the newly created pack starts disabled
    // until explicitly enabled with `/datapack enable`.
    if !DatapackSelection::exists(&world_dir) {
        let existing = DatapackSelection {
            enabled: available_packs(&world_dir).into_iter().map(|(k, _)| k).collect(),
        };
        existing.save(&world_dir);
    }
    let meta = serde_json::json!({
        "pack": {
            "min_format": 1,
            "max_format": 200,
            "description": ctx.parsed.args.get(1).cloned().unwrap_or_default()
        }
    });
    let write = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join("data"))?;
        std::fs::write(dir.join("pack.mcmeta"), serde_json::to_vec_pretty(&meta).unwrap_or_default())
    })();
    if let Err(e) = write {
        tracing::warn!("datapack create {} failed: {e}", dir.display());
        return Err(lang_msg("commands.datapack.create.io_failure", &[]));
    }
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.datapack.create.success", &[&id])),
    );
    ctx.result = Some((true, 1));
    Ok(())
}

/// Current enabled pack ids for tab completion and `/datapack list`.
pub fn current_selection_for_world(world_dir: &Path) -> DatapackSelection {
    let available = available_packs(world_dir);
    current_selection(world_dir, &[], &available)
}

/// The current selection: the saved file (pruned to currently available packs
/// and deduplicated), or — before one is written — every world pack enabled
/// (the pre-`/datapack` behaviour).
fn current_selection(world_dir: &Path, _profile: &[String], available: &[(String, PathBuf)]) -> DatapackSelection {
    if DatapackSelection::exists(world_dir) {
        let loaded = DatapackSelection::load(world_dir);
        let mut seen = rustc_hash::FxHashSet::default();
        let enabled = loaded
            .enabled
            .into_iter()
            .filter(|id| available.iter().any(|(a, _)| a == id) && seen.insert(id.clone()))
            .collect();
        DatapackSelection { enabled }
    } else {
        DatapackSelection { enabled: available.iter().map(|(id, _)| id.clone()).collect() }
    }
}

/// `ReloadCommand.reloadPacks`: rebuild every resource the packs
/// feed (`/reload`'s function, predicate and enchantment loaders).
fn reload_with_ctx(ctx: &mut CommandCtx) -> Result<(), String> {
    let Some(tree) = ctx.dispatcher else {
        return Err(crate::UNKNOWN_COMMAND.into());
    };
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.reload.success", &[])),
    );
    ctx.server.reload_functions(tree);
    Ok(())
}

/// `StringArgumentType.getString` strips the quoting Brigadier would remove.
fn name_arg(raw: &str) -> String {
    if raw.starts_with(['"', '\'']) && raw.len() >= 2 && raw.as_bytes().first() == raw.as_bytes().last() {
        let mut chars = raw[1..raw.len() - 1].chars();
        let mut name = String::new();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(escaped) = chars.next() {
                    name.push(escaped);
                }
            } else {
                name.push(c);
            }
        }
        name
    } else {
        raw.to_string()
    }
}
