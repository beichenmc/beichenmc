//! Datapack functions — `CommandFunction`/`MacroFunction`, the
//! `ServerFunctionLibrary` loader, `ServerFunctionManager` (`#load`/`#tick`),
//! and the `/function`, `/schedule`, `/return`, `/reload` commands.
//!
//! Vanilla sources:
//! - `CommandFunction`
//!   (`fromLines`: `\` line continuation, `#` comments, the `//` and `/`
//!   diagnostics, `$` macro lines, the 2,000,000-character line cap).
//! - `.../functions/StringTemplate` (segments + `$(var)` names).
//! - `.../functions/MacroFunction` (instantiation, argument
//!   stringification, `substituteAndParse`).
//! - `ServerFunctionLibrary`
//!   (`data/<ns>/function/**/*.mcfunction` via `FileToIdConverter`, plus the
//!   `data/<ns>/tags/function/*.json` tags via `TagLoader`).
//! - `ServerFunctionManager` (`tick` runs
//!   `#minecraft:load` once after (re)load, then `#minecraft:tick`).
//! - `{Function,Schedule,Return,Reload}Command`.
//! - `TimerQueue` — 26.2 keeps
//!   the queue as saved data (`data/minecraft/scheduled_events.dat`,
//!   `LevelDatToSavedDataFileFix`), migrated from the 26.1
//!   `level.dat` `ScheduledEvents` list
//!   (`LevelDatToSavedDataPreparationFix`).
//!
//! Execution model: vanilla runs function bodies through the
//! `ExecutionContext` command queue (frames, `/return` discarding the rest of
//! its frame, `max_command_sequence_length` cost accounting). This port runs
//! the same frame semantics directly (depth-first), charging the same cost per
//! function call (`CallFunction`) and per executed command
//! (`ExecuteCommand`); the quota comes from the
//! `max_command_sequence_length` gamerule (`Commands`).

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use mc_nbt::{Compound, Tag};
use mc_protocol::Identifier;

use crate::{
    data_cmds, lang_msg, player_cmds, time_at, world_cmds, ArgumentKind, CommandCtx,
    Dispatcher, ExecSource, NodeKind, Parsed,
};
use crate::exec_store::DataTarget;
use beichen_state::level::LevelId;
use crate::host::CommandHost;

/// `CommandFunction.checkCommandLineLength` (`CommandFunction`).

pub use beichen_state::functions::{
    CommandFunction, FnLine, FunctionLibrary, LOAD_TAG, ScheduledEvent, StringTemplate,
    TICK_TAG, TimerCallback, TimerQueue,
};

const MAX_DEPTH: u32 = 256;

pub fn load_library(packs: &[PathBuf], dispatcher: &Dispatcher) -> FunctionLibrary {
    FunctionLibrary::load_with_validator(packs, |line| {
        dispatcher.parse(line).map(|p| p.ok).unwrap_or(false)
    })
}

pub fn load_library_from_stack(
    stack: &mc_data::pack::PackStack,
    dispatcher: &Dispatcher,
) -> FunctionLibrary {
    FunctionLibrary::load_from_stack(stack, |line| {
        dispatcher.parse(line).map(|p| p.ok).unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// The `CommandSourceStack` a function body runs under.
#[derive(Clone, Debug)]
pub struct FnSource {
    pub name: String,
    /// `withEntity` — `None` for the game-loop sender.
    pub entity: Option<i32>,
    pub position: (f64, f64, f64),
    pub rotation: (f32, f32),
    pub level: LevelId,
    /// The `PermissionSet` level.
    pub op: u8,
    /// `withSuppressedOutput` (`CommandSourceStack`).
    pub silent: bool,
    /// `anchored <eyes|feet>` — the source's `EntityAnchor`, carried into the body (`CommandSourceStack.anchor`).
    pub anchor: Option<String>,
}

/// One command chain's shared budget: the `max_command_sequence_length` cost
/// (`ExecutionContext.commandQuota`), the nesting depth, and
/// whether the quota ran out.
pub(crate) struct Chain {
    left: Cell<i64>,
    depth: Cell<u32>,
    pub(crate) stopped: Cell<bool>,
    trace: RefCell<Option<FunctionTrace>>,
}

impl Chain {
    /// `ExecutionContext.incrementCost`.
    fn charge(&self) -> bool {
        if self.left.get() <= 0 {
            self.stopped.set(true);
            return false;
        }
        self.left.set(self.left.get() - 1);
        true
    }
}

thread_local! {
    /// `Commands.CURRENT_EXECUTION_CONTEXT` (`Commands`): a
    /// `/function` run from inside a body continues this chain.
    static CURRENT_CHAIN: RefCell<Option<Rc<Chain>>> = const { RefCell::new(None) };
}

/// The chain a call runs under (`Commands.executeCommandInContext`): a call
/// made while a chain is running shares its budget; the outermost holder
/// starts one and clears it on drop.
pub struct ChainScope {
    pub(crate) chain: Rc<Chain>,
    owner: bool,
}

impl ChainScope {
    pub fn enter(server: &dyn CommandHost) -> Self {
        CURRENT_CHAIN.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(chain) = slot.as_ref() {
                return ChainScope { chain: chain.clone(), owner: false };
            }
            // `Math.max(1, gameRules.get(MAX_COMMAND_SEQUENCE_LENGTH))` (`Commands`).
            let limit = beichen_world::gamerules::get_int(&server.core().gamerules, "max_command_sequence_length").max(1);
            let chain = Rc::new(Chain {
                left: Cell::new(limit),
                depth: Cell::new(0),
                stopped: Cell::new(false),
                trace: RefCell::new(None),
            });
            *slot = Some(chain.clone());
            ChainScope { chain, owner: true }
        })
    }
}

impl Drop for ChainScope {
    fn drop(&mut self) {
        if self.owner {
            CURRENT_CHAIN.with(|slot| *slot.borrow_mut() = None);
        }
    }
}

/// One dispatched line's outcome.
#[derive(Clone, Copy, Debug, Default)]
pub struct LineOutcome {
    /// The source callback's `(success, result)`; `None` when the line never
    /// reported (`CommandResultCallback.EMPTY`).
    pub result: Option<(bool, i32)>,
    /// A `/return` value — stops the enclosing function frame
    /// (`Frame.returnSuccess`/`returnFailure`).
    pub ret: Option<(bool, i32)>,
}

/// `MinecraftServer.createCommandSourceStack()` plus
/// `ServerFunctionManager.getGameLoopSender`: the overworld
/// spawn, no entity, `GAMEMASTER`, suppressed output.
pub fn game_loop_source(server: &dyn CommandHost) -> FnSource {
    let spawn = server.overworld().world.level_dat.spawn;
    FnSource {
        name: "Server".into(),
        entity: None,
        position: (f64::from(spawn.x), f64::from(spawn.y), f64::from(spawn.z)),
        rotation: (0.0, 0.0),
        level: LevelId::OVERWORLD,
        op: 2,
        silent: true,
        anchor: None,
    }
}

/// `ServerFunctionManager.tick`: `#minecraft:load` once after
/// a (re)load, then `#minecraft:tick` every tick. A world with no
/// datapack functions costs two emptiness reads (AGENTS rule 11).
pub fn functions_tick(server: &mut dyn CommandHost) {
    let server = server.as_command_host_mut();
    if !server.core().functions.load_pending && server.core().functions.ticking.is_empty() {
        return;
    }
    if server.core().functions.load_pending {
        server.core_mut().functions.load_pending = false;
        let ids = server.core().functions.tag(&Identifier::vanilla("load")).to_vec();
        run_function_ids(server, &ids, None);
    }
    if !server.core().functions.ticking.is_empty() {
        let ticking = server.core().functions.ticking.clone();
        run_function_ids(server, &ticking, None);
    }
}

/// `ServerLevel.tickTime` → `TimerQueue.tick` (`TimerQueue`): fire
/// every scheduled event due at the overworld's game time. A world with no
/// events costs one emptiness read.
pub fn scheduled_events_tick(server: &mut dyn CommandHost) {
    let server = server.as_command_host_mut();
    if server.core().scheduled_events.is_empty() {
        return;
    }
    let now = server.level(beichen_state::level::LevelId::OVERWORLD).world_ticks.game_time();
    for event in server.core_mut().scheduled_events.take_due(now) {
        match event.callback {
            TimerCallback::Function(id) => run_named_function(server, &id, None),
            TimerCallback::FunctionTag(id) => {
                let ids = server.core().functions.tag(&id).to_vec();
                run_function_ids(server, &ids, None);
            }
        }
    }
}

pub fn run_named_function(server: &mut dyn CommandHost, id: &Identifier, args: Option<&Compound>) {
    let server = server.as_command_host_mut();
    let Some(f) = server.core().functions.get(id) else { return };
    let src = game_loop_source(server);
    let scope = ChainScope::enter(server);
    let mut out = Vec::new();
    with_dispatcher(server, |d, s| {
        if let Err(e) = d.call_function(s, &f, args, &src, &scope.chain, &mut out) {
            tracing::error!("function {id}: {e}");
        }
    });
}

pub fn run_function_ids(server: &mut dyn CommandHost, ids: &[Identifier], args: Option<&Compound>) {
    let server = server.as_command_host_mut();
    if ids.is_empty() {
        return;
    }
    let src = game_loop_source(server);
    let scope = ChainScope::enter(server);
    let mut out = Vec::new();
    with_dispatcher(server, |d, s| {
        for id in ids {
            let Some(f) = s.core().functions.get(id) else { continue };
            if let Err(e) = d.call_function(s, &f, args, &src, &scope.chain, &mut out) {
                tracing::error!("function {id}: {e}");
            }
            if scope.chain.stopped.get() {
                break;
            }
        }
    });
}

thread_local! {
    static ACTIVE_DISPATCHER: std::cell::Cell<*const Dispatcher> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// Bind `d` as the active dispatcher for the dynamic extent of `f` so nested
/// function invocations (e.g. advancement reward functions or enchantment
/// `run_function` effects triggered during a command) reuse `d` while
/// `server.commands` is moved out.
pub fn with_active_dispatcher<R>(d: &Dispatcher, f: impl FnOnce() -> R) -> R {
    struct Guard(*const Dispatcher);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_DISPATCHER.with(|c| c.set(self.0));
        }
    }
    let prev = ACTIVE_DISPATCHER.with(|c| c.replace(d as *const Dispatcher));
    let _guard = Guard(prev);
    f()
}

/// Run `f` with the dispatcher active on this tick thread, if one is active.
///
/// `Server::run_command` and datapack function execution move the tree out of
/// `server.commands` while handlers run. A reentrant command issued by a plugin
/// inside one of those handlers must parse against that same live tree, not the
/// empty placeholder left in the server state. The active pointer is restored
/// by [`with_active_dispatcher`]'s guard before the tree it names can drop, so
/// the reference is valid for the duration of `f`.
pub fn with_current_dispatcher<R>(f: impl FnOnce(&Dispatcher) -> R) -> Option<R> {
    let active = ACTIVE_DISPATCHER.with(|c| c.get());
    if active.is_null() {
        return None;
    }
    // SAFETY: `active` is installed only by `with_active_dispatcher` for the
    // dynamic extent of a live dispatcher and is restored before that dispatcher
    // is moved or dropped. Nested activations form a stack on this thread.
    Some(f(unsafe { &*active }))
}

/// Run `f` with `self.commands` moved out (the `Server::run_command`
/// pattern: a handler cannot re-enter the tree `Server` still holds).
fn with_dispatcher<R>(server: &mut dyn CommandHost, f: impl FnOnce(&Dispatcher, &mut dyn CommandHost) -> R) -> R {
    if server.commands_mut().is_empty() {
        let active = ACTIVE_DISPATCHER.with(|c| c.get());
        if !active.is_null() {
            // SAFETY: `active` points to a live `Dispatcher` on the enclosing
            // `with_active_dispatcher` stack frame; its Drop guard pops it before
            // the dispatcher is moved or dropped.
            let d: &Dispatcher = unsafe { &*active };
            return f(d, server);
        }
    }
    let cmds = std::mem::replace(server.commands_mut(), Dispatcher::default());
    let r = with_active_dispatcher(&cmds, || f(&cmds, server));
    if server.commands_mut().is_empty() {
        *server.commands_mut() = cmds;
    } else {
        server.commands_mut().set_parse_registries_arc(cmds.parse_registries());
    }
    r
}

/// Rebuild every runtime datapack registry from the profile's datapack list
/// plus enabled `<world>/datapacks/*` (both directories and `.zip` archives),
/// opening the [`mc_data::pack::PackStack`] once and swapping registries
/// atomically onto `ServerCore`.
pub fn reload_functions(server: &mut dyn CommandHost, dispatcher: &Dispatcher) {
    let server = server.as_command_host_mut();
    let world_dir = server.core().config.world_dir.clone();
    let profile_packs = server.core().profile.world.datapacks.clone();
    let selection = crate::datapack_cmds::DatapackSelection::load(&world_dir);
    let (strict_profile, lenient_world) =
        crate::datapack_cmds::resolve_split(&world_dir, &profile_packs, &selection);
    let has_profile_packs = !strict_profile.is_empty();
    let stack = match mc_data::pack::PackStack::open_layered(&strict_profile, &lenient_world) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("reload: profile datapack error ({e}); falling back to lenient open");
            let mut all = strict_profile;
            all.extend(lenient_world);
            mc_data::pack::PackStack::open_lenient(&all)
        }
    };

    // P2-01 + P2-18: build & install active `Enchantments` and `enchantment_provider/`
    // overlays FIRST so loot tables parsed in this same reload resolve pack enchantments.
    let extra = crate::enchantment_packs::collect_enchantments_from_stack(&stack);
    let pack_ench_data: rustc_hash::FxHashMap<String, mc_nbt::Tag> =
        extra.iter().cloned().collect();
    let (enchantments, failed) = mc_rules::enchant::Enchantments::build(extra);
    for e in failed {
        tracing::error!("Failed to load enchantment {e}");
    }
    let enchantments = std::sync::Arc::new(enchantments);
    let ids = std::sync::Arc::new(enchantments.ids().to_vec());
    let pack_ench_arc = if pack_ench_data.is_empty() {
        None
    } else {
        Some(std::sync::Arc::new(pack_ench_data))
    };
    mc_rules::enchant::install_active_registry(if pack_ench_arc.is_some() {
        Some(enchantments.clone())
    } else {
        None
    });
    mc_loot::enchant_provider::install_overlay_from_stack(&stack);

    // P1-01: rebuild non-biome datapack tags BEFORE recipe/loot parsing so block/item/
    // enchantment tag checks during recipe & loot parsing see the reloaded tags.
    let tag_overlay = mc_data::tags::TagOverlay::load_from_stack(&stack, Some(enchantments.ids()))
        .map(std::sync::Arc::new);
    mc_data::tags::install_overlay(tag_overlay.clone());
    server.services().shared_net.set_tag_overlay(tag_overlay);

    // P1-09: rebuild datapack recipes (crafting, smithing, cooking, stonecutting, recipe book).
    beichen_menu::recipes::load_datapack_recipes_from_stack(&stack);

    let predicates = crate::predicate_library::PredicateLibrary::load_from_stack(&stack);
    let item_modifiers = crate::item_modifier_library::ItemModifierLibrary::load_from_stack(&stack);
    let loot_tables = std::sync::Arc::new(mc_loot::LootTables::load_from_stack(&stack));

    // Update the command parser's registry ids before parsing functions so
    // `/loot`, `/item modify`, and `execute if predicate` validate against the
    // newly reloaded registries.
    let mut parse = crate::ParseRegistries::load(&item_modifiers, &predicates, &loot_tables);
    if !stack.is_empty() {
        // A vanilla-only ID table cannot reject values from packs. Keep the
        // static tables and let the active registry handlers resolve the rest.
        parse.resources.retain(|&name, _| matches!(name,
            "minecraft:attribute" | "minecraft:entity_type" | "minecraft:mob_effect"
            | "minecraft:particle_type" | "minecraft:point_of_interest_type"));
    }
    let mut dialogs: std::collections::HashMap<String, mc_nbt::Compound> =
        std::collections::HashMap::new();
    let mut pack_synced: beichen_net::PackSyncedRegistries = rustc_hash::FxHashMap::default();
    if !stack.is_empty() {
        for reg in mc_data::synced::ALL.iter() {
            if matches!(
                reg.name,
                "minecraft:enchantment" | "minecraft:worldgen/biome" | "minecraft:dimension_type"
            ) {
                continue;
            }
            let dir = reg.name.strip_prefix("minecraft:").unwrap_or(reg.name);
            let collected = crate::enchantment_packs::collect_registry_json_from_stack(&stack, dir);
            if collected.is_empty() {
                continue;
            }
            if reg.name == "minecraft:dialog" {
                for (id, tag) in &collected {
                    if let mc_nbt::Tag::Compound(c) = tag {
                        dialogs.insert(id.clone(), c.clone());
                    }
                }
            }
            let mut ids: Vec<String> = reg.entries.iter().map(|s| (*s).to_string()).collect();
            let mut seen: rustc_hash::FxHashSet<String> = ids.iter().cloned().collect();
            let mut data: rustc_hash::FxHashMap<String, mc_nbt::Tag> =
                rustc_hash::FxHashMap::default();
            for (id, tag) in collected {
                if seen.insert(id.clone()) {
                    ids.push(id.clone());
                }
                data.insert(id, tag);
            }
            pack_synced.insert(
                reg.name.to_string(),
                beichen_net::PackSyncedRegistry { ids, data },
            );
        }
    }
    let pack_synced_arc = if pack_synced.is_empty() {
        None
    } else {
        Some(std::sync::Arc::new(pack_synced))
    };
    parse.dialogs.extend(dialogs.keys().cloned());
    dispatcher.set_parse_registries(parse);
    let library = load_library_from_stack(&stack, dispatcher);

    // P1-08: rebuild datapack advancement tree, string-keyed trigger tags
    // (`tags/recipe`, `tags/loot_table`, `tags/potion`), and remap loaded players.
    mc_advancements::triggers::set_trigger_tags(collect_trigger_tags(&stack));
    let adv_tree = beichen_state::advancements::load_tree_from_stack(&stack);
    server.players_mut().advancements.reload_tree(adv_tree);

    // P1-02: rebuild worldgen overlay (`RegistrySet` + `WorldgenData`) and republish
    // to `NetShared` + every loaded `Level` when worldgen packs are enabled/changed/disabled.
    let want_worldgen_overlay =
        has_profile_packs || mc_data::registry_set::RegistrySet::stack_has_worldgen(&stack);
    if want_worldgen_overlay {
        match beichen_world::chunkgen::load_datapacks_from_stack(&stack) {
            Ok(Some(rt)) => {
                server.services().shared_net.set_worldgen(rt.set.clone());
                mc_worldgen::feature::climate::set_active_climates(Some(std::sync::Arc::from(rt.data.climates())));
                let set_ref = rt.set.as_ref();
                for level in &mut server.worlds_mut().levels {
                    level.reload_worldgen(Some(rt.data.clone()), Some(set_ref));
                }
            }
            Ok(None) => {
                mc_world::clear_biome_names();
                mc_worldgen::feature::climate::set_active_climates(None);
                server.services().shared_net.clear_worldgen();
                for level in &mut server.worlds_mut().levels {
                    level.reload_worldgen(None, None);
                }
            }
            Err(e) => {
                tracing::error!("reload: failed to rebuild worldgen datapack overlay: {e}");
            }
        }
    } else if server.services().shared_net.worldgen().is_some() {
        mc_world::clear_biome_names();
        mc_worldgen::feature::climate::set_active_climates(None);
        server.services().shared_net.clear_worldgen();
        for level in &mut server.worlds_mut().levels {
            level.reload_worldgen(None, None);
        }
    }

    // Atomic swap onto `ServerCore` once all pack registries have built.
    let loot_overrides = loot_tables.override_count();
    server.core_mut().predicates = predicates;
    server.core_mut().item_modifiers = item_modifiers;
    server.core_mut().loot_tables = loot_tables;
    server.core_mut().dialogs = dialogs;
    server.core_mut().enchantments = enchantments;
    server
        .services()
        .shared_net
        .set_enchantment_sync(ids, pack_ench_arc);
    server
        .services()
        .shared_net
        .set_pack_synced_registries(pack_synced_arc);
    tracing::info!(
        "reload: {} pack(s), {} function(s), {} tag(s), {} loot_table override(s)",
        stack.packs().len(),
        library.functions.len(),
        library.tags.len(),
        loot_overrides,
    );
    server.core_mut().functions = library;
    server.after_datapack_reload();
}

/// Resolve string-keyed datapack tag layers (`tags/recipe`, `tags/loot_table`,
/// `tags/potion`) used by advancement triggers (`replace: true` and nested `#tag`
/// expansion with cycle protection).
fn collect_trigger_tags(
    stack: &mc_data::pack::PackStack,
) -> Option<mc_advancements::triggers::TriggerTagMap> {
    if stack.is_empty() {
        return None;
    }
    let mut out = mc_advancements::triggers::TriggerTagMap::default();
    for (layer, registry) in [
        ("tags/recipe", "minecraft:recipe"),
        ("tags/loot_table", "minecraft:loot_table"),
        ("tags/potion", "minecraft:potion"),
    ] {
        let layered =
            stack.collect_layered_lenient(layer, "json", mc_data::pack::MAX_ENTRY_BYTES);
        if layered.is_empty() {
            continue;
        }
        let mut raw: rustc_hash::FxHashMap<String, Vec<String>> = rustc_hash::FxHashMap::default();
        let mut keys: Vec<String> = layered.keys().cloned().collect();
        keys.sort();
        for key in keys {
            let Some(docs) = layered.get(&key) else {
                continue;
            };
            let mut entries = raw.remove(&key).unwrap_or_default();
            for bytes in docs {
                let Ok(text) = mc_data::pack::utf8_strip_bom(bytes.clone()) else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if v.get("replace").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                    entries.clear();
                }
                if let Some(arr) = v.get("values").and_then(serde_json::Value::as_array) {
                    for item in arr {
                        let s = match item {
                            serde_json::Value::String(s) => s.as_str(),
                            serde_json::Value::Object(m) => {
                                match m.get("id").and_then(serde_json::Value::as_str) {
                                    Some(id) => id,
                                    None => continue,
                                }
                            }
                            _ => continue,
                        };
                        entries.push(s.to_string());
                    }
                }
            }
            raw.insert(key, entries);
        }
        let mut resolved: rustc_hash::FxHashMap<String, rustc_hash::FxHashSet<String>> =
            rustc_hash::FxHashMap::default();
        for key in raw.keys() {
            let mut members = rustc_hash::FxHashSet::default();
            let mut seen_tags = rustc_hash::FxHashSet::default();
            let mut queue = std::collections::VecDeque::new();
            seen_tags.insert(key.clone());
            if let Some(list) = raw.get(key) {
                queue.extend(list.iter().cloned());
            }
            while let Some(tok) = queue.pop_front() {
                if let Some(r) = tok.strip_prefix('#') {
                    let full = if r.contains(':') {
                        r.to_string()
                    } else {
                        format!("minecraft:{r}")
                    };
                    if seen_tags.insert(full.clone())
                        && let Some(nested) = raw.get(&full)
                    {
                        queue.extend(nested.iter().cloned());
                    }
                } else {
                    let full = if tok.contains(':') {
                        tok
                    } else {
                        format!("minecraft:{tok}")
                    };
                    members.insert(full);
                }
            }
            resolved.insert(key.clone(), members);
        }
        out.insert(registry.to_string(), resolved);
    }
    (!out.is_empty()).then_some(out)
}

/// The datapack directories functions load from: the profile's
/// `[world] datapacks` (relative to the working directory) followed by
/// `<world>/datapacks/*` (pack order — later wins, `PackRepository`).
pub fn function_packs(server: &dyn CommandHost) -> Vec<PathBuf> {
    let server = server.as_command_host();
    // The profile's packs, then the world's `/datapack`-selected packs
    // (`DataPackCommand`); a world with no saved selection enables all of them.
    let world_dir = &server.core().config.world_dir;
    let selection = crate::datapack_cmds::DatapackSelection::load(world_dir);
    crate::datapack_cmds::resolve(world_dir, &server.core().profile.world.datapacks, &selection)
}

impl Dispatcher {
    /// `CallFunction.execute` (`CallFunction`): charge the call,
    /// instantiate the body (`MacroFunction.instantiate`), then run its lines in
    /// order against `server`. Returns `Some((success, value))` for the `/return`
    /// that ended the body (`ReturnCommand`: `returnSuccess` / `returnFailure`), and `None`
    /// when the body falls off its end (it reports nothing to the frame's callback) or the call
    /// is refused (depth or budget). What the lines print to their source is appended to `out`.
    pub(crate) fn call_function(
        &self,
        server: &mut dyn CommandHost,
        f: &CommandFunction,
        args: Option<&Compound>,
        src: &FnSource,
        chain: &Chain,
        out: &mut Vec<String>,
    ) -> Result<Option<(bool, i32)>, String> {
        if chain.depth.get() >= MAX_DEPTH || !chain.charge() {
            return Ok(None);
        }
        if let Some(trace) = chain.trace.borrow_mut().as_mut() {
            trace.record(chain.depth.get(), "[F]", &f.id);
        }
        chain.depth.set(chain.depth.get() + 1);
        let r = self.run_body(server, f, args, src, chain, out);
        chain.depth.set(chain.depth.get() - 1);
        r
    }

    fn run_body(
        &self,
        server: &mut dyn CommandHost,
        f: &CommandFunction,
        args: Option<&Compound>,
        src: &FnSource,
        chain: &Chain,
        out: &mut Vec<String>,
    ) -> Result<Option<(bool, i32)>, String> {
        // A failed instantiation is the `FunctionInstantiationException` the caller reports.
        let body = f.instantiate(args)?;
        // P1-07 (`MacroFunction.substituteAndParse`): parse ALL macro-substituted lines
        // upfront before executing line 0 so invalid substitutions fail atomically.
        let mut pre_parsed: Option<Vec<(String, Parsed)>> = None;
        if f.is_macro() {
            let mut parsed_lines = Vec::with_capacity(f.lines.len());
            for (i, line) in f.lines.iter().enumerate() {
                let text: &str = match line {
                    FnLine::Plain(s) => s.as_str(),
                    FnLine::Macro { .. } => body[i].as_str(),
                };
                match self.parse(text).filter(|p| p.ok) {
                    Some(p) => parsed_lines.push((text.to_string(), p)),
                    None => {
                        return Err(format!(
                            "Failed to parse command on line {}: {}",
                            i + 1,
                            self.parse_error(text)
                        ));
                    }
                }
            }
            pre_parsed = Some(parsed_lines);
        }
        if let Some(mut parsed_lines) = pre_parsed {
            for (text, parsed) in &mut parsed_lines {
                if chain.stopped.get() {
                    break;
                }
                if !chain.charge() {
                    break;
                }
                let player = src.entity.filter(|e| server.players().players.contains_key(e));
                chain.trace_command(text);
                let (result, ret) = self.run_parsed(server, player, src, text, parsed, out);
                chain.trace_result(ret.or(result));
                if let Some(ret) = ret {
                    return Ok(Some(ret));
                }
            }
        } else {
            for line in &f.lines {
                if chain.stopped.get() {
                    break;
                }
                let text: &str = match line {
                    FnLine::Plain(s) => s.as_str(),
                    FnLine::Macro { .. } => continue,
                };
                // `ExecuteCommand.execute` charges each command before it runs.
                if !chain.charge() {
                    break;
                }
                chain.trace_command(text);
                let outcome = self.run_line(server, src, text, out);
                chain.trace_result(outcome.ret.or(outcome.result));
                if let Some(ret) = outcome.ret {
                    return Ok(Some(ret));
                }
            }
        }
        // Falling off the end reports nothing: a body has no `FallthroughTask` of its own (only
        // `FunctionCommand` queues one, after all its functions, `FunctionCommand`).
        Ok(None)
    }

    /// Parse and dispatch one line under `src`. The outcome carries the
    /// command's `(success, result)` and any `/return` value it set; its output
    /// is appended to `out`, and a failure is reported to the source unless the
    /// source is silent (`CommandSourceStack.sendFailure`).
    pub fn run_line(&self, server: &mut dyn CommandHost, src: &FnSource, line: &str, out: &mut Vec<String>) -> LineOutcome {
        let Some(mut parsed) = self.cached_parse_line(line) else {
            if !src.silent {
                out.push(self.parse_error(line));
            }
            return LineOutcome { result: Some((false, 0)), ret: None };
        };
        let player = src.entity.filter(|e| server.players().players.contains_key(e));
        let (result, ret) = self.run_parsed(server, player, src, line, &mut parsed, out);
        LineOutcome { result, ret }
    }

    /// Dispatch `parsed` under `src`: the command's callback pair and the
    /// `/return` value it set. `return run <cmd>` returns the tail's own result
    /// (`ReturnCommand`).
    fn run_parsed(
        &self,
        server: &mut dyn CommandHost,
        player: Option<i32>,
        src: &FnSource,
        line: &str,
        parsed: &mut Parsed,
        out: &mut Vec<String>,
    ) -> (Option<(bool, i32)>, Option<(bool, i32)>) {
        let in_return_run = self.return_run.is_some_and(|rr| parsed.path.iter().any(|(i, _)| *i == rr));
        let routes_execute = self.execute_root.is_some_and(|e| parsed.path.iter().any(|(i, _)| *i == e));
        parsed.exec = Some(Box::new(src.exec_into()));
        let source_name = src.name.clone();
        let taken = std::mem::replace(
            parsed,
            Parsed {
                args: Vec::new(),
                spans: Vec::new(),
                node: 0,
                ok: false,
                source_level: None,
                path: Vec::new(),
                exec: None,
            },
        );
        let mut ctx = CommandCtx {
            server,
            player,
            source_name: &source_name,
            op_level: src.op,
            parsed: taken,
            output: Vec::new(),
            dispatcher: Some(self),
            result: None,
            ret: None,
            reports_nothing: false,
            silent: src.silent,
            // Brigadier's context suffix is computed from the input as typed.
            line: line.to_string(),
        };
        let outer_reached = crate::RETURN_REACHED.with(|r| r.replace(false));
        let r = self.dispatch(&mut ctx);
        let reached = crate::RETURN_REACHED.with(|r| r.replace(outer_reached));
        let mut result = ctx.result;
        let mut ret = ctx.ret;
        if !src.silent {
            out.append(&mut ctx.output);
        }
        let failed = r.is_err();
        if let Err(e) = r {
            result = Some((false, 0));
            if !src.silent {
                out.push(if e == crate::UNKNOWN_COMMAND { crate::unknown_command(line) } else { e });
            }
        }
        // A chain that emptied before its `return run` stage queues nothing there, so the function keeps running
        // (`ReturnCommand`): only a line that reached the stage ends it. A `return run` that does not go
        // through `execute` always reaches it.
        if in_return_run && (!routes_execute || reached) {
            ret = Some(if failed { (false, 0) } else { result.unwrap_or((true, 1)) });
        }
        (result, ret)
    }
}

impl FnSource {
    /// The `ExecSource` a line starts from: the source's entity, position,
    /// rotation and level (`CommandSourceStack` defaults).
    fn exec_into(&self) -> ExecSource {
        ExecSource {
            entity: self.entity,
            position: Some(self.position),
            rotation: Some(self.rotation),
            level: Some(self.level),
            anchor: self.anchor.clone(),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Command registration
// ---------------------------------------------------------------------------

/// `Commands.LEVEL_GAMEMASTERS`.
const GAMEMASTERS: u8 = 2;

pub fn register(d: &mut Dispatcher) {
    register_function(d);
    register_debug(d);
    register_return(d);
    register_schedule(d);
    register_reload(d);
}

/// Trace the real command chain, including nested functions and early returns.
/// Never hold the trace borrow across dispatch, which can reenter this chain.
struct FunctionTrace {
    file: BufWriter<std::fs::File>,
    commands: i32,
    failed: bool,
}

impl FunctionTrace {
    fn record(&mut self, depth: u32, kind: &str, value: &impl std::fmt::Display) {
        if !self.failed {
            self.failed = writeln!(self.file, "{:width$}{kind} {value}", "", width = depth as usize * 2).is_err();
        }
    }
}

impl Chain {
    fn trace_command(&self, text: &str) {
        if let Some(trace) = self.trace.borrow_mut().as_mut() {
            trace.commands += 1;
            trace.record(self.depth.get(), "[C]", &text);
        }
    }

    fn trace_result(&self, result: Option<(bool, i32)>) {
        if let Some(trace) = self.trace.borrow_mut().as_mut() {
            let (ok, value) = result.unwrap_or((true, 1));
            trace.record(self.depth.get(), if ok { "[R]" } else { "[E]" }, &value);
        }
    }
}

fn debug_file(ctx: &CommandCtx, prefix: &str) -> std::io::Result<(String, std::fs::File)> {
    let world = &ctx.server.core().config.world_dir;
    let dir = world.parent().unwrap_or(world).join("debug");
    std::fs::create_dir_all(&dir)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let name = format!("{prefix}-{}.txt", now.as_nanos());
    let file = std::fs::File::create_new(dir.join(&name))?;
    Ok((name, file))
}

fn register_debug(d: &mut Dispatcher) {
    const ADMIN: u8 = 3;
    let root = d.literal("debug");
    d.require(root, ADMIN);
    let start = d.child(root, NodeKind::Literal("start".into()), ADMIN);
    d.on(start, ADMIN, |ctx| {
        if !ctx.server.services_mut().tick_profile.start_debug() {
            return Err(lang_msg("commands.debug.alreadyRunning", &[]));
        }
        player_cmds::send_success(ctx, mc_protocol::text::Text::literal(lang_msg("commands.debug.started", &[])));
        ctx.result = Some((true, 0));
        Ok(())
    });
    let stop = d.child(root, NodeKind::Literal("stop".into()), ADMIN);
    d.on(stop, ADMIN, |ctx| {
        let (seconds, ticks, report) = ctx.server.services_mut().tick_profile.stop_debug()
            .ok_or_else(|| lang_msg("commands.debug.notRunning", &[]))?;
        let (_, mut file) = debug_file(ctx, "profile-results").map_err(|e| e.to_string())?;
        file.write_all(report.as_bytes()).map_err(|e| e.to_string())?;
        let tps = if seconds > 0.0 { ticks as f64 / seconds } else { 0.0 };
        let reply = lang_msg("commands.debug.stopped", &[
            &format!("{seconds:.2}"), &ticks.to_string(), &format!("{tps:.2}"),
        ]);
        player_cmds::send_success(ctx, mc_protocol::text::Text::literal(reply));
        ctx.result = Some((true, tps as i32));
        Ok(())
    });
    let function = d.child(root, NodeKind::Literal("function".into()), ADMIN);
    d.restrict(function);
    let name = d.child(function, NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Function }, ADMIN);
    d.ask_server(name);
    d.on(name, ADMIN, debug_function);
}

fn debug_function(ctx: &mut CommandCtx) -> Result<(), String> {
    let d = ctx.dispatcher.ok_or_else(|| crate::UNKNOWN_COMMAND.to_string())?;
    if d.return_run.is_some_and(|rr| ctx.parsed.path.iter().any(|(i, _)| *i == rr)) {
        return Err(lang_msg("commands.debug.function.noReturnRun", &[]));
    }
    let scope = ChainScope::enter(ctx.server);
    if scope.chain.depth.get() > 0 || scope.chain.trace.borrow().is_some() {
        return Err(lang_msg("commands.debug.function.noRecursion", &[]));
    }
    let name = parse_fn_name(&ctx.parsed.args[0])?;
    let ids = resolve_fn_ids(ctx.server, &name)?;
    if ids.is_empty() {
        return Err(lang_msg("commands.function.scheduled.no_functions", &[&name.display()]));
    }
    let src = sender_of(ctx);
    let failed = || lang_msg("commands.debug.function.traceFailed", &[]);
    let (filename, file) = debug_file(ctx, "debug-trace").map_err(|_| failed())?;
    scope.chain.trace.replace(Some(FunctionTrace { file: BufWriter::new(file), commands: 0, failed: false }));
    let result = ids.iter().try_for_each(|id| {
        let f = ctx.server.core().functions.get(id).ok_or_else(failed)?;
        d.call_function(ctx.server, &f, None, &src, &scope.chain, &mut ctx.output)
            .map(|_| ())
            .map_err(|e| lang_msg("commands.function.instantiationFailure", &[&id.to_string(), &e]))
    });
    let mut trace = scope.chain.trace.take().ok_or_else(failed)?;
    result?;
    if trace.failed || trace.file.flush().is_err() {
        return Err(failed());
    }
    let count = trace.commands.to_string();
    let reply = if ids.len() == 1 {
        lang_msg("commands.debug.function.success.single", &[&count, &ids[0].to_string(), &filename])
    } else {
        lang_msg("commands.debug.function.success.multiple", &[&count, &ids.len().to_string(), &filename])
    };
    player_cmds::send_success(ctx, mc_protocol::text::Text::literal(reply));
    ctx.result = Some((true, trace.commands));
    Ok(())
}

/// `/function` (`FunctionCommand`).
fn register_function(d: &mut Dispatcher) {
    let root = d.literal("function");
    d.require(root, GAMEMASTERS);
    let name = d.child(
        root,
        NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Function },
        GAMEMASTERS,
    );
    d.ask_server(name);
    d.on(name, GAMEMASTERS, |ctx| function_cmd(ctx, FunctionArgs::None));
    // `function <name> with <source> [<path>]`.
    let with = d.child(name, NodeKind::Literal("with".into()), GAMEMASTERS);
    for (lit, kind) in [
        (
            "entity",
            NodeKind::Argument {
                name: "source".into(),
                arg: ArgumentKind::Entity { single: true, players_only: false },
            },
        ),
        ("block", NodeKind::Argument { name: "source".into(), arg: ArgumentKind::BlockPos }),
        (
            "storage",
            NodeKind::Argument {
                name: "source".into(),
                arg: ArgumentKind::ResourceLocation,
            },
        ),
    ] {
        let p = d.child(with, NodeKind::Literal(lit.into()), GAMEMASTERS);
        let accessor = d.child(p, kind, GAMEMASTERS);
        if lit == "storage" {
            d.ask_server(accessor);
        }
        d.on(accessor, GAMEMASTERS, move |ctx| function_with_cmd(ctx, lit, false));
        let path = d.child(
            accessor,
            NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
            GAMEMASTERS,
        );
        d.on(path, GAMEMASTERS, move |ctx| function_with_cmd(ctx, lit, true));
    }
    // `function <name> <arguments: CompoundTag>`. Registered after
    // `with`: children match in insertion order, and the NBT child would
    // otherwise swallow `with <source> ...` as its argument.
    let args = d.child(
        name,
        NodeKind::Argument { name: "arguments".into(), arg: ArgumentKind::NbtCompound },
        GAMEMASTERS,
    );
    d.on(args, GAMEMASTERS, |ctx| function_cmd(ctx, FunctionArgs::Compound));
}

/// Which `/function` form ran.
#[derive(Clone, Copy)]
enum FunctionArgs {
    None,
    /// `function <name> <arguments>`
    Compound,
}

/// The `FunctionArgument.functions()` capture (`FunctionArgument`).
enum FnName {
    Function(Identifier),
    Tag(Identifier),
}

impl FnName {
    fn display(&self) -> String {
        match self {
            FnName::Function(id) => id.to_string(),
            FnName::Tag(id) => format!("#{id}"),
        }
    }
}

fn parse_fn_name(raw: &str) -> Result<FnName, String> {
    let raw = raw.trim();
    match raw.strip_prefix('#') {
        Some(tag) => Ok(FnName::Tag(
            tag.parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))?,
        )),
        None => Ok(FnName::Function(
            raw.parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))?,
        )),
    }
}

/// `FunctionArgument.create`: a function id resolves to
/// the one function (an unknown id is `arguments.function.unknown`); a tag
/// resolves to `getTag`, which is `getOrDefault(id, [])`.
fn resolve_fn_ids(server: &dyn CommandHost, name: &FnName) -> Result<Vec<Identifier>, String> {
    match name {
        FnName::Function(id) => {
            if !server.core().functions.has(id) {
                return Err(lang_msg("arguments.function.unknown", &[&id.to_string()]));
            }
            Ok(vec![id.clone()])
        }
        FnName::Tag(id) => Ok(server.core().functions.tag(id).to_vec()),
    }
}

/// The sender `/function` passes to the body:
/// `FunctionCommand.modifySenderForExecution` (`FunctionCommand`)
/// suppresses output and calls `withMaximumPermission(GAMEMASTERS)`.
/// `CommandSourceStack.withMaximumPermission` (`CommandSourceStack`)
/// unions the level sets, and `LevelBasedPermissionSet.union`
/// (`LevelBasedPermissionSet`) keeps the lower level.
/// `ServerFunctionManager.getGameLoopSender` (`ServerFunctionManager`)
/// likewise gives tag functions GAMEMASTER rather than the console's OWNER level.
fn sender_of(ctx: &CommandCtx) -> FnSource {
    FnSource {
        name: ctx.source_name.to_string(),
        entity: ctx.source_entity(),
        position: ctx.source_position(),
        rotation: ctx.source_rotation(),
        level: ctx.source_level(),
        op: ctx.op_level.min(GAMEMASTERS),
        silent: true,
        anchor: ctx.parsed.exec.as_ref().and_then(|e| e.anchor.clone()),
    }
}

/// `FunctionCommand.FunctionCustomExecutor.runGuarded`.
fn function_cmd(ctx: &mut CommandCtx, form: FunctionArgs) -> Result<(), String> {
    let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
    let name = parse_fn_name(&raw)?;
    let ids = resolve_fn_ids(ctx.server, &name)?;
    if ids.is_empty() {
        return Err(lang_msg(
            "commands.function.scheduled.no_functions",
            &[&name.display()],
        ));
    }
    let args = match form {
        FunctionArgs::None => None,
        FunctionArgs::Compound => {
            let raw = ctx.parsed.args.get(1).cloned().unwrap_or_default();
            Some(mc_nbt::snbt::parse_compound(&raw).map_err(|e| format!("invalid NBT: {e}"))?)
        }
    };
    run_function_from_source(ctx, &ids, args.as_ref())
}

/// The `with <source> [<path>]` form (`FunctionCommand.getArgumentTag`, `FunctionCommand`):
/// the tag is the single match of the path (`DataCommands.getSingleTag`, `DataCommands`), and it must be a compound.
fn function_with_cmd(ctx: &mut CommandCtx, provider: &str, with_path: bool) -> Result<(), String> {
    let mut idx = 1usize;
    let target = match provider {
        "entity" => {
            let raw = ctx.parsed.args.get(idx).cloned().unwrap_or_default();
            idx += 1;
            DataTarget::Entity(crate::resolve_entity(ctx, &raw)?)
        }
        "block" => {
            let toks: Vec<String> = ctx.parsed.args.iter().skip(idx).take(3).cloned().collect();
            idx += 3;
            let pos = world_cmds::parse_block_pos(ctx, &toks)?;
            let level = ctx.source_level();
            world_cmds::check_loaded_in(ctx, pos, level)?;
            DataTarget::Block(pos)
        }
        _ => {
            let raw = ctx.parsed.args.get(idx).cloned().unwrap_or_default();
            idx += 1;
            let id: Identifier = raw
                .parse()
                .map_err(|_| lang_msg("argument.id.invalid", &[]))?;
            DataTarget::Storage(id)
        }
    };
    let data = data_cmds::target_data_pub(ctx, &target)?;
    let tag = if with_path {
        let raw = ctx.parsed.args.get(idx).cloned().unwrap_or_default();
        let path = mc_nbt::path::NbtPath::of(&raw).map_err(data_cmds::path_err_pub)?;
        // `DataCommands.getSingleTag` (`DataCommands`).
        let matches = path
            .get(&Tag::Compound(data))
            .map_err(data_cmds::path_err_pub)?;
        match matches.len() {
            0 => return Err(lang_msg("commands.data.get.unknown", &[&raw])),
            1 => matches.into_iter().next().expect("single match"),
            _ => return Err(lang_msg("commands.data.get.multiple", &[])),
        }
    } else {
        Tag::Compound(data)
    };
    let compound = match tag {
        Tag::Compound(c) => c,
        other => {
            return Err(lang_msg(
                "commands.function.error.argument_not_compound",
                &[other.type_name()],
            ))
        }
    };
    let raw_name = ctx.parsed.args.first().cloned().unwrap_or_default();
    let name = parse_fn_name(&raw_name)?;
    let ids = resolve_fn_ids(ctx.server, &name)?;
    if ids.is_empty() {
        return Err(lang_msg(
            "commands.function.scheduled.no_functions",
            &[&name.display()],
        ));
    }
    run_function_from_source(ctx, &ids, Some(&compound))
}

impl Dispatcher {
    /// `execute if|unless function <name>` (`ExecuteIfFunctionCustomModifier`, `ExecuteCommand`;
    /// `scheduleFunctionConditionsAndTest`), for the source the chain has built so far.
    ///
    /// `None` when the name resolves to no function: nothing is queued, so no source passes and the chain stops
    /// . Otherwise the value of the first `/return` that runs, or 0 when no body returns: a `return` discards
    /// the isolated call's remaining queue (`CallFunction` shares the frame control, `ExecutionContext`), and a
    /// body that falls off its end reports nothing, so the isolated call's `FallthroughTask` reports `(false, 0)`
    /// (`FallthroughTask`). The functions run as `FunctionCommand.modifySenderForExecution`:
    /// suppressed output and at most the gamemaster permission level.
    pub(crate) fn execute_function_condition(
        &self,
        ctx: &mut CommandCtx,
        exec: &crate::ExecSource,
        raw: &str,
    ) -> Result<Option<i32>, String> {
        let name = parse_fn_name(raw)?;
        let ids = resolve_fn_ids(ctx.server, &name)?;
        if ids.is_empty() {
            return Ok(None);
        }
        let src = FnSource {
            name: ctx.source_name.to_string(),
            entity: exec.entity.or(ctx.player),
            position: exec.position.unwrap_or_else(|| ctx.source_position()),
            rotation: exec.rotation.unwrap_or_else(|| ctx.source_rotation()),
            level: exec.level.unwrap_or_else(|| ctx.source_level()),
            op: ctx.op_level.min(GAMEMASTERS),
            silent: true,
            anchor: exec.anchor.clone(),
        };
        // `function.instantiate` for every function before any runs.
        for id in &ids {
            if let Some(f) = ctx.server.core().functions.get(id) {
                f.instantiate(None).map_err(|e| lang_msg("commands.execute.function.instantiationFailure", &[&id.to_string(), &e]))?;
            }
        }
        let scope = ChainScope::enter(ctx.server);
        for id in &ids {
            let Some(f) = ctx.server.core().functions.get(id) else { continue };
            if let Some((_, value)) = self.call_function(ctx.server, &f, None, &src, &scope.chain, &mut ctx.output)? {
                return Ok(Some(value));
            }
            if scope.chain.stopped.get() {
                break;
            }
        }
        Ok(Some(0))
    }
}

/// `FunctionCommand.queueFunctions` driven from a command source:
/// announce the run (`commands.function.scheduled.single|multiple`), then run
/// every function under one chain with the execution sender. Each function
/// reports its frame value (its `/return`, or `(false, 0)` when it falls
/// through) as `commands.function.result` (`FunctionCommand`), which
/// `send_feedback` drops for a silent source.
fn run_function_from_source(
    ctx: &mut CommandCtx,
    ids: &[Identifier],
    args: Option<&Compound>,
) -> Result<(), String> {
    // `sender.sendSuccess(..., true)`: the announcement (`FunctionCommand`).
    let label = if ids.len() == 1 {
        lang_msg("commands.function.scheduled.single", &[&ids[0].to_string()])
    } else {
        let list = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
        lang_msg("commands.function.scheduled.multiple", &[&list])
    };
    player_cmds::send_success(ctx, mc_protocol::text::Text::literal(label));

    let src = sender_of(ctx);
    // The tree the running command came from (`CommandCtx::dispatcher`).
    let Some(d) = ctx.dispatcher else {
        return Err(crate::UNKNOWN_COMMAND.into());
    };
    let scope = ChainScope::enter(ctx.server);
    // `queueFunctionsAsReturn` (FunctionCommand) when the command is the tail of `return run`: every
    // function shares the parent frame (`returnParentFrame`), so an explicit `/return` ends the call (the frame's
    // queue is discarded, ExecutionContext).
    let return_mode = d.return_run.is_some_and(|rr| ctx.parsed.path.iter().any(|(i, _)| *i == rr));
    // The explicit `/return`s, in run order. A body that falls off its end reports nothing: a body has no terminal
    // entry (CommandFunction.fromLines, FunctionBuilder.build), so only `FallthroughTask` reports, and only the
    // isolated or return-run frame's own end does (FunctionCommand).
    let mut returned: Vec<(Identifier, (bool, i32))> = Vec::new();
    // `instantiateAndQueueFunctions` (`FunctionCommand`): each function is
    // instantiated with the arguments and queued as a call; a failed instantiation is
    // `commands.function.instantiationFailure` (`ERROR_FUNCTION_INSTANTATION_FAILURE`, `FunctionCommand`).
    for id in ids {
        let Some(f) = ctx.server.core().functions.get(id) else { continue };
        let frame = d
            .call_function(ctx.server, &f, args, &src, &scope.chain, &mut ctx.output)
            .map_err(|e| lang_msg("commands.function.instantiationFailure", &[&id.to_string(), &e]))?;
        if let Some(value) = frame {
            // `functionResultCollector` → `signalResult` at the moment of the return (FunctionCommand, 58-62).
            let line = lang_msg("commands.function.result", &[&id.to_string(), &value.1.to_string()]);
            player_cmds::send_feedback(ctx, mc_protocol::text::Text::literal(line));
            returned.push((id.clone(), value));
            if return_mode {
                break;
            }
        }
        if scope.chain.stopped.get() {
            break;
        }
    }
    // The value: return mode hands the parent the first return, or `(false, 0)` when every body fell through
    // (`FallthroughTask`, FallthroughTask). Otherwise one function reports its own return, and several
    // report the sum of their returns, only when at least one returned (`accumulator.anyResult`).
    ctx.result = if return_mode {
        Some(returned.first().map(|(_, v)| *v).unwrap_or((false, 0)))
    } else {
        // `queueFunctionsNoReturn` (`FunctionCommand`): one function reports its own
        // value; several report the sum of their values, and only once one of them has reported (`accumulator.anyResult`).
        match returned.as_slice() {
            [] => None,
            [(_, value)] => Some(*value),
            many => Some((true, many.iter().fold(0i32, |s, (_, (_, v))| s.wrapping_add(*v)))),
        }
    };
    // No explicit return in plain mode: no callback was invoked, so the command reported nothing (FunctionCommand).
    ctx.reports_nothing = !return_mode && returned.is_empty();
    Ok(())
}

/// `/return` (`ReturnCommand`).
fn register_return(d: &mut Dispatcher) {
    let root = d.literal("return");
    d.require(root, GAMEMASTERS);
    let value = d.child(
        root,
        NodeKind::Argument { name: "value".into(), arg: ArgumentKind::Integer },
        GAMEMASTERS,
    );
    d.on(value, GAMEMASTERS, |ctx| {
        let v: i32 = ctx.parsed.args.first().and_then(|s| s.parse().ok()).unwrap_or(0);
        // `frame.returnSuccess(value); frame.discard()`.
        ctx.ret = Some((true, v));
        ctx.result = Some((true, v));
        Ok(())
    });
    let fail = d.child(root, NodeKind::Literal("fail".into()), GAMEMASTERS);
    d.on(fail, GAMEMASTERS, |ctx| {
        // `frame.returnFailure(); frame.discard()`.
        ctx.ret = Some((false, 0));
        ctx.result = Some((false, 0));
        Ok(())
    });
    // `return run <command>` — `literal("run").forward(root, …, false)`
    // : the tail parses against the root tree and
    // `Dispatcher::dispatch` turns its result into this frame's return.
    let run = d.child(root, NodeKind::Literal("run".into()), GAMEMASTERS);
    d.nodes[run].redirect = Some(0);
    d.return_run = Some(run);
}

/// `/schedule` (`ScheduleCommand`).
fn register_schedule(d: &mut Dispatcher) {
    let root = d.literal("schedule");
    d.require(root, GAMEMASTERS);
    let function = d.child(root, NodeKind::Literal("function".into()), GAMEMASTERS);
    let name = d.child(
        function,
        NodeKind::Argument { name: "function".into(), arg: ArgumentKind::Function },
        GAMEMASTERS,
    );
    d.ask_server(name);
    let time = d.child(
        name,
        NodeKind::Argument { name: "time".into(), arg: ArgumentKind::Time { min: 0 } },
        GAMEMASTERS,
    );
    d.on(time, GAMEMASTERS, |ctx| schedule_cmd(ctx, true));
    let append = d.child(time, NodeKind::Literal("append".into()), GAMEMASTERS);
    d.on(append, GAMEMASTERS, |ctx| schedule_cmd(ctx, false));
    let replace = d.child(time, NodeKind::Literal("replace".into()), GAMEMASTERS);
    d.on(replace, GAMEMASTERS, |ctx| schedule_cmd(ctx, true));
    // `clear <function: IdentifierArgument.id()>` (`ScheduleCommand`). `remove`
    //  keys the queue and both messages by `id.toString()`, so the id is normalized
    // with `Identifier.parse` semantics before the lookup.
    let clear = d.child(root, NodeKind::Literal("clear".into()), GAMEMASTERS);
    let target = d.child(
        clear,
        NodeKind::Argument { name: "function".into(), arg: ArgumentKind::ScheduledEvent },
        GAMEMASTERS,
    );
    // `ScheduleCommand.SUGGEST_SCHEDULE` (`ScheduleCommand`): the queued event ids.
    d.ask_server(target);
    d.suggests(target, crate::suggest::Values::ScheduledEvents);
    d.on(target, GAMEMASTERS, schedule_remove);
}

/// `ScheduleCommand.remove` (ScheduleCommand): the queue drops every event keyed by the function id
/// (or `#tag` id for scheduled function tags), and `commands.schedule.cleared.failure` is the error
/// when none was queued. Otherwise `commands.schedule.cleared.success` (count, id) goes out with
/// `sendSuccess(…, true)` and the command returns the count removed.
fn schedule_remove(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
    let id = if let Some(tag_raw) = raw.strip_prefix('#') {
        format!("#{}", crate::attribute_cmds::normalize_id(tag_raw)?)
    } else {
        crate::attribute_cmds::normalize_id(&raw)?
    };
    let count = ctx.server.core_mut().scheduled_events.remove(&id);
    if count == 0 {
        return Err(lang_msg("commands.schedule.cleared.failure", &[&id]));
    }
    let line = lang_msg("commands.schedule.cleared.success", &[&count.to_string(), &id]);
    player_cmds::send_success(ctx, mc_protocol::text::Text::literal(line));
    ctx.result = Some((true, count as i32));
    Ok(())
}

/// `ScheduleCommand.schedule`.
fn schedule_cmd(ctx: &mut CommandCtx, replace: bool) -> Result<(), String> {
    let raw_name = ctx.parsed.args.first().cloned().unwrap_or_default();
    let time = time_at(ctx, 1)?;
    if time == 0 {
        return Err(lang_msg("commands.schedule.same_tick", &[]));
    }
    let level = ctx.source_level();
    let now = ctx.server.level(level).world_ticks.game_time();
    let tick_time = now.wrapping_add(i64::from(time));
    let name = parse_fn_name(&raw_name)?;
    let (callback, schedule_id, key) = match &name {
        FnName::Function(id) => {
            let Some(f) = ctx.server.core().functions.get(id) else {
                return Err(lang_msg("arguments.function.unknown", &[&id.to_string()]));
            };
            if f.is_macro() {
                return Err(lang_msg("commands.schedule.macro", &[]));
            }
            (
                TimerCallback::Function(id.clone()),
                id.to_string(),
                "commands.schedule.created.function",
            )
        }
        FnName::Tag(id) => (
            TimerCallback::FunctionTag(id.clone()),
            format!("#{id}"),
            "commands.schedule.created.tag",
        ),
    };
    if replace {
        ctx.server.core_mut().scheduled_events.remove(&schedule_id);
    }
    ctx.server
        .core_mut().scheduled_events
        .schedule(&schedule_id, tick_time, callback);
    let line = lang_msg(
        key,
        &[&name.display(), &time.to_string(), &tick_time.to_string()],
    );
    player_cmds::send_success(ctx, mc_protocol::text::Text::literal(line));
    ctx.result = Some((true, tick_time.rem_euclid(2_147_483_647) as i32));
    Ok(())
}

/// `/reload` (`ReloadCommand`). The port has no pack repository:
/// the profile's `[world] datapacks` list plus `<world>/datapacks/*` is
/// re-read, the function library rebuilt, and `#minecraft:load` runs on the
/// next tick (`ServerFunctionManager.replaceLibrary`).
fn register_reload(d: &mut Dispatcher) {
    let root = d.literal("reload");
    d.require(root, GAMEMASTERS);
    d.on(root, GAMEMASTERS, |ctx| {
        // `commands.reload.success` precedes the reload
        // (`ReloadCommand`).
        player_cmds::send_success(
            ctx,
            mc_protocol::text::Text::literal(lang_msg("commands.reload.success", &[])),
        );
        let Some(tree) = ctx.dispatcher else {
            return Err(crate::UNKNOWN_COMMAND.into());
        };
        ctx.server.reload_functions(tree);
        ctx.result = Some((true, 0));
        Ok(())
    });
}

/// `RunFunction.apply` (`effects/RunFunction`): run `id` as the
/// enchanted entity `target` standing at `position`, with the GAMEMASTER
/// permission and suppressed output (`withPermission`/`withSuppressedOutput`).
pub fn run_function_as_entity(
    server: &mut dyn CommandHost,
    id: &Identifier,
    target: i32,
    position: (f64, f64, f64),
    rotation: (f32, f32),
    level: LevelId,
) {
    let server = server.as_command_host_mut();
    let Some(f) = server.core().functions.get(id) else {
        // `RunFunction.apply` logs a missing function rather than throwing.
        tracing::error!("Enchantment run_function effect failed for non-existent function '{id}'");
        return;
    };
    let src = FnSource {
        name: "Server".into(),
        entity: Some(target),
        position,
        rotation,
        level,
        op: GAMEMASTERS,
        silent: true,
        anchor: None,
    };
    let scope = ChainScope::enter(server);
    let mut out = Vec::new();
    with_dispatcher(server, |d, s| {
        if let Err(e) = d.call_function(s, &f, None, &src, &scope.chain, &mut out) {
            tracing::error!("function {id}: {e}");
        }
    });
}
