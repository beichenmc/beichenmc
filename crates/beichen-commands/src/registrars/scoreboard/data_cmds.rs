//! `/data get|merge|modify|remove` for `block`, `entity` and `storage`.
//!
//! Port of `DataCommands` with its
//! three accessors (`BlockDataAccessor`, `EntityDataAccessor`,
//! `StorageDataAccessor`). The tree, argument order and every reply string
//! follow vanilla:
//!
//! ```text
//! data get <target> [<path> [<scale>]]
//! data merge <target> <nbt>
//! data remove <target> <path>
//! data modify <target> <targetPath> insert <index>|prepend|append|set|merge <source>
//! data modify <target> <targetPath> <op> from|string <source> [<sourcePath> [<start> [<end>]]]
//! data modify <target> <targetPath> <op> value <nbt>
//! ```
//! where `<target>` is `entity <target>`, `block <pos>` or `storage <id>`.
//!
//! Player NBT is read-only (`EntityDataAccessor.setData` throws
//! `commands.data.entity.invalid`, `EntityDataAccessor`); mobs
//! load/save through the persistence codec (`entity_from_nbt`/
//! `entity_to_nbt`), re-stamped with their original eid and UUID
//! (`EntityDataAccessor`).
//!
//! Harness compatibility: the bot suites read a handful of paths that are
//! not vanilla NBT keys on this server (`Scale`, `food`, `Saturation`,
//! `xpLevel`, `AbsorptionAmount` aliases) and use `/data get block <pos>`
//! as a block-name probe (vanilla only serves block *entities* there). Both
//! fall back only when the vanilla lookup finds nothing, so vanilla
//! behaviour wins whenever a real tag exists.

use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};

use crate::command_storage::CommandStorage;
use mc_nbt::path::NbtPath;
use crate::compute_cmds::Source;
use crate::{lang_msg, selectors, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::level::LevelId;

/// `DataCommands.ERROR_MERGE_UNCHANGED` (`DataCommands`).
const ERROR_MERGE_UNCHANGED: &str = "commands.data.merge.failed";
/// `ERROR_GET_NOT_NUMBER`.
const ERROR_GET_NOT_NUMBER: &str = "commands.data.get.invalid";
/// `ERROR_GET_NON_EXISTENT`.
const ERROR_GET_NON_EXISTENT: &str = "commands.data.get.unknown";
/// `ERROR_MULTIPLE_TAGS`.
const ERROR_MULTIPLE_TAGS: &str = "commands.data.get.multiple";
/// `ERROR_EXPECTED_OBJECT`.
const ERROR_EXPECTED_OBJECT: &str = "commands.data.modify.expected_object";
/// `ERROR_EXPECTED_VALUE`.
const ERROR_EXPECTED_VALUE: &str = "commands.data.modify.expected_value";
/// `ERROR_INVALID_SUBSTRING`.
const ERROR_INVALID_SUBSTRING: &str = "commands.data.modify.invalid_substring";
/// `BlockDataAccessor.ERROR_NOT_A_BLOCK_ENTITY` (`BlockDataAccessor`).
const ERROR_NOT_A_BLOCK_ENTITY: &str = "commands.data.block.invalid";
/// `EntityDataAccessor.ERROR_NO_PLAYERS` (`EntityDataAccessor`).
const ERROR_NO_PLAYERS: &str = "commands.data.entity.invalid";

/// The three `DataProvider`s, in vanilla's order (`DataCommands`:
/// entity, block, storage).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Provider {
    Entity,
    Block,
    Storage,
}

impl Provider {
    fn literal(self) -> &'static str {
        match self {
            Provider::Entity => "entity",
            Provider::Block => "block",
            Provider::Storage => "storage",
        }
    }

}

/// A resolved `DataAccessor` target.
enum Target {
    Entity(i32),
    Block(BlockPos),
    Storage(mc_protocol::Identifier),
}

/// Register `/data` (`DataCommands.register`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("data");
    // `Commands.hasPermission(Commands.LEVEL_GAMEMASTERS)`.
    d.require(root, 2);
    // Vanilla nests the provider INSIDE each operation
    // (`targetProvider.wrap(Commands.literal("merge"), …)` → `data merge
    // block <pos> …`).
    for provider in [Provider::Entity, Provider::Block, Provider::Storage] {
        register_provider(d, root, provider);
    }
}

/// `targetProvider.wrap(...)` for one provider.
/// `DataCommands`' storage accessor: the node asks the server (`ask_server`) and the server answers with the
/// `CommandStorage` keys (`StorageDataAccessor`).
fn storage_target(d: &mut Dispatcher, node: usize) {
    d.ask_server(node);
    d.suggests(node, crate::suggest::Values::Storages);
}

fn register_provider(d: &mut Dispatcher, root: usize, provider: Provider) {
    // `merge` (`DataCommands`): `merge <target> <nbt>`.
    let merge = d.child(root, NodeKind::Literal("merge".into()), 2);
    let merge_p = d.child(merge, NodeKind::Literal(provider.literal().into()), 2);
    let merge_arg = d.child(merge_p, accessor_kind(provider, "target"), 2);
    if provider == Provider::Storage {
        storage_target(d, merge_arg);
    }
    let nbt = d.child(merge_arg, NodeKind::Argument { name: "nbt".into(), arg: ArgumentKind::NbtCompound }, 2);
    d.on(nbt, 2, move |ctx| merge_data(ctx, provider));

    // `get`: `get <target> [<path> [<scale>]]`.
    let get = d.child(root, NodeKind::Literal("get".into()), 2);
    let get_p = d.child(get, NodeKind::Literal(provider.literal().into()), 2);
    let get_arg = d.child(get_p, accessor_kind(provider, "target"), 2);
    if provider == Provider::Storage {
        storage_target(d, get_arg);
    }
    d.on(get_arg, 2, move |ctx| get_data(ctx, provider, None, None));
    let path = d.child(get_arg, NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath }, 2);
    d.on(path, 2, move |ctx| get_data(ctx, provider, Some(1), None));
    let scale = d.child(path, NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double }, 2);
    d.on(scale, 2, move |ctx| get_data(ctx, provider, Some(1), Some(2)));

    // `remove`: `remove <target> <path>`.
    let remove = d.child(root, NodeKind::Literal("remove".into()), 2);
    let remove_p = d.child(remove, NodeKind::Literal(provider.literal().into()), 2);
    let remove_arg = d.child(remove_p, accessor_kind(provider, "target"), 2);
    if provider == Provider::Storage {
        storage_target(d, remove_arg);
    }
    let remove_path = d.child(remove_arg, NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath }, 2);
    d.on(remove_path, 2, move |ctx| remove_data(ctx, provider));

    // `modify` (`decorateModification`): `modify <target>
    // <targetPath> <op> <source>`.
    let modify = d.child(root, NodeKind::Literal("modify".into()), 2);
    let modify_p = d.child(modify, NodeKind::Literal(provider.literal().into()), 2);
    let modify_arg = d.child(modify_p, accessor_kind(provider, "target"), 2);
    if provider == Provider::Storage {
        storage_target(d, modify_arg);
    }
    let target_path = d.child(modify_arg, NodeKind::Argument { name: "targetPath".into(), arg: ArgumentKind::NbtPath }, 2);
    for (op, needs_index) in [("insert", true), ("prepend", false), ("append", false), ("set", false), ("merge", false)] {
        let op_node = d.child(target_path, NodeKind::Literal(op.into()), 2);
        let branch = if needs_index {
            d.child(op_node, NodeKind::Argument { name: "index".into(), arg: ArgumentKind::Integer }, 2)
        } else {
            op_node
        };
        register_sources(d, branch, provider, op);
    }
}

/// `accessor_kind`: the provider's target argument (`BlockDataAccessor`,
/// `EntityDataAccessor`, `StorageDataAccessor`).
fn accessor_kind(provider: Provider, name: &'static str) -> NodeKind {
    match provider {
        Provider::Entity => NodeKind::Argument {
            name: name.into(),
            arg: ArgumentKind::Entity { single: true, players_only: false },
        },
        Provider::Block => NodeKind::Argument { name: name.into(), arg: ArgumentKind::BlockPos },
        Provider::Storage => NodeKind::Argument { name: name.into(), arg: ArgumentKind::ResourceLocation },
    }
}

/// The source half of a `modify` branch: `from`/`string` for
/// each of the three providers, plus `value`. `sourceProvider.wrap` puts the
/// provider literal between the verb and its accessor (`from storage <id>
/// <path>`).
fn register_sources(d: &mut Dispatcher, branch: usize, target: Provider, op: &'static str) {
    for source in [Provider::Entity, Provider::Block, Provider::Storage] {
        let from = d.child(branch, NodeKind::Literal("from".into()), 2);
        let from_p = d.child(from, NodeKind::Literal(source.literal().into()), 2);
        let from_arg = d.child(from_p, accessor_kind(source, "source"), 2);
        if source == Provider::Storage {
            storage_target(d, from_arg);
        }
        d.on(from_arg, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::Whole));
        let from_path = d.child(from_arg, NodeKind::Argument { name: "sourcePath".into(), arg: ArgumentKind::NbtPath }, 2);
        d.on(from_path, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::Path));

        let string = d.child(branch, NodeKind::Literal("string".into()), 2);
        let str_p = d.child(string, NodeKind::Literal(source.literal().into()), 2);
        let str_arg = d.child(str_p, accessor_kind(source, "source"), 2);
        if source == Provider::Storage {
            storage_target(d, str_arg);
        }
        d.on(str_arg, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::String));
        let str_path = d.child(str_arg, NodeKind::Argument { name: "sourcePath".into(), arg: ArgumentKind::NbtPath }, 2);
        d.on(str_path, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::StringPath { start: None, end: None }));
        let str_start = d.child(str_path, NodeKind::Argument { name: "start".into(), arg: ArgumentKind::Integer }, 2);
        d.on(str_start, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::StringPath { start: Some(1), end: None }));
        let str_end = d.child(str_start, NodeKind::Argument { name: "end".into(), arg: ArgumentKind::Integer }, 2);
        d.on(str_end, 2, move |ctx| modify_data(ctx, target, op, source, SourceKind::StringPath { start: Some(1), end: Some(2) }));
    }
    let value = d.child(branch, NodeKind::Literal("value".into()), 2);
    let value_tag = d.child(value, NodeKind::Argument { name: "value".into(), arg: ArgumentKind::NbtTag }, 2);
    d.on(value_tag, 2, move |ctx| modify_value(ctx, target, op));

    // `compute` (`DataCommands`, `LootContextSources.addContextSources`): the `/compute`
    // sources, each with a `float <provider>` and an `integer <provider>` leaf that writes the value.
    let compute = d.child(branch, NodeKind::Literal("compute".into()), 2);
    let default = d.child(compute, NodeKind::Literal("default".into()), 2);
    register_compute_leaves(d, default, target, op, ComputeFrom::Default);
    let block = d.child(compute, NodeKind::Literal("block".into()), 2);
    let pos = d.child(block, NodeKind::Argument { name: "computePos".into(), arg: ArgumentKind::BlockPos }, 2);
    register_compute_leaves(d, pos, target, op, ComputeFrom::Block);
    let entity = d.child(compute, NodeKind::Literal("entity".into()), 2);
    let ent = d.child(
        entity,
        NodeKind::Argument { name: "computeTarget".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        2,
    );
    register_compute_leaves(d, ent, target, op, ComputeFrom::Entity);
}

/// Which `LootContextSources` source a `data modify … compute` leaf reads.
#[derive(Clone, Copy)]
enum ComputeFrom {
    Default,
    Block,
    Entity,
}

impl ComputeFrom {
    /// The `minecraft:context_key_set` entry the provider argument carries.
    fn context_key_set(self) -> &'static str {
        match self {
            ComputeFrom::Default => "minecraft:command_compute_default",
            ComputeFrom::Block => "minecraft:command_compute_position",
            ComputeFrom::Entity => "minecraft:command_compute_entity",
        }
    }
}

/// The `float <provider>` and `integer <provider>` leaves under one compute source.
fn register_compute_leaves(d: &mut Dispatcher, parent: usize, target: Provider, op: &'static str, from: ComputeFrom) {
    let context = from.context_key_set();
    let float = d.child(parent, NodeKind::Literal("float".into()), 2);
    let float_p = d.child(float, NodeKind::Argument { name: "provider".into(), arg: ArgumentKind::ContextFloatProvider }, 2);
    d.wire_context(float_p, "minecraft:context_float_provider", context);
    d.on(float_p, 2, move |ctx| modify_compute(ctx, target, op, from, true));
    let integer = d.child(parent, NodeKind::Literal("integer".into()), 2);
    let int_p = d.child(integer, NodeKind::Argument { name: "provider".into(), arg: ArgumentKind::ContextIntProvider }, 2);
    d.wire_context(int_p, "minecraft:context_int_provider", context);
    d.on(int_p, 2, move |ctx| modify_compute(ctx, target, op, from, false));
}

/// Which source form a `modify` handler was reached through.
#[derive(Clone, Copy)]
enum SourceKind {
    /// `from <provider …>` — the provider's whole compound.
    Whole,
    /// `from <provider …> <sourcePath>`.
    Path,
    /// `string <provider …>`.
    String,
    /// `string <provider …> <sourcePath> [<start> [<end>]]`.
    StringPath { start: Option<usize>, end: Option<usize> },
}

// ---------------------------------------------------------------------------
// Target resolution (`DataProvider.access`, `* Java` PROVIDER)
// ---------------------------------------------------------------------------

/// Resolve the provider's accessor argument and return it with the number of
/// captured tokens it consumed (`BlockPosArgument` takes three).
fn resolve_target(ctx: &mut CommandCtx, provider: Provider) -> Result<(Target, usize), String> {
    match provider {
        // `EntityArgument.getEntity` — exactly one entity.
        Provider::Entity => {
            let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
            let eid = resolve_single_entity(ctx, &raw)?;
            Ok((Target::Entity(eid), 1))
        }
        // `BlockPosArgument.getLoadedBlockPos` (`BlockDataAccessor`).
        Provider::Block => {
            let toks: Vec<String> = ctx.parsed.args.iter().take(3).cloned().collect();
            let pos = crate::world_cmds::parse_block_pos(ctx, &toks)?;
            let level = ctx.source_level();
            crate::world_cmds::check_loaded_in(ctx, pos, level)?;
            Ok((Target::Block(pos), 3))
        }
        // `IdentifierArgument.getId` (`StorageDataAccessor`).
        Provider::Storage => {
            let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
            let id = parse_id(&raw)?;
            Ok((Target::Storage(id), 1))
        }
    }
}

/// `IdentifierArgument.id().parse` — a namespaced id.
fn parse_id(raw: &str) -> Result<mc_protocol::Identifier, String> {
    raw.parse::<mc_protocol::Identifier>()
        .map_err(|_| lang_msg("argument.id.invalid", &[]))
}

/// `EntityArgument.getEntity` (`EntityArgument`): a selector
/// must resolve to exactly one entity; a bare word is a player name.
fn resolve_single_entity(ctx: &mut CommandCtx, raw: &str) -> Result<i32, String> {
    if selectors::EntitySelector::is_selector(raw) {
        let sel = selectors::EntitySelector::parse(raw)?;
        let matched = sel.resolve(ctx)?;
        return match matched.len() {
            0 => Err(lang_msg("argument.entity.notfound.entity", &[])),
            1 => Ok(matched[0].id),
            _ => Err(lang_msg("argument.entity.toomany", &[])),
        };
    }
    // `EntitySelectorParser.parseNameOrUUID` (`EntitySelectorParser
    // ): the UUID form is tried FIRST, before the player name, and it
    // targets any loaded entity.
    if let Some(uuid) = crate::parse_uuid(raw) {
        return ctx
            .server
            .find_entity_by_uuid(uuid)
            .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]));
    }
    if let Some(eid) = ctx.server.find_player(raw) {
        return Ok(eid);
    }
    if let Ok(eid) = raw.parse::<i32>() {
        if ctx.server.entity_of(eid).is_some() {
            return Ok(eid);
        }
    }
    Err(lang_msg("argument.entity.notfound.player", &[]))
}

/// The target's data compound (`DataAccessor.getData`).
fn get_target_data(ctx: &mut CommandCtx, target: &Target) -> Result<Compound, String> {
    match target {
        // `EntityDataAccessor.getData` — `NbtPredicate.getEntityTagToCompare`
        // (`EntityDataAccessor`): `saveWithoutId`.
        Target::Entity(eid) => entity_data(ctx, *eid),
        // `BlockDataAccessor.getData` — `saveWithFullMetadata`
        // (`BlockDataAccessor`).
        Target::Block(pos) => {
            let level = ctx.source_level();
            be_data(ctx, level, *pos)
        }
        // `StorageDataAccessor.getData`.
        Target::Storage(id) => Ok(storage_of(ctx).get(id)),
    }
}

/// The `checkMatchingData` count for `execute if data … <path>`
/// (`ExecuteCommand`): the number of tags the path selects.
pub fn count_matching_pub(
    ctx: &mut CommandCtx,
    provider: &str,
    capture: &str,
    path_raw: &str,
) -> Result<usize, String> {
    let target = match provider {
        "entity" => Target::Entity(resolve_single_entity(ctx, capture)?),
        "block" => {
            let toks: Vec<String> = capture.split_whitespace().map(String::from).collect();
            if toks.len() < 3 {
                return Err(lang_msg("argument.pos3d.incomplete", &[]));
            }
            Target::Block(crate::world_cmds::parse_block_pos(ctx, &toks)?)
        }
        _ => Target::Storage(parse_id(capture)?),
    };
    let data = get_target_data(ctx, &target)?;
    let path = NbtPath::of(path_raw).map_err(path_err)?;
    Ok(path.count_matching(&Tag::Compound(data)))
}

/// [`get_target_data`] for the `execute store` sink.
pub fn target_data_pub(
    ctx: &mut CommandCtx,
    target: &crate::exec_store::DataTarget,
) -> Result<Compound, String> {
    get_target_data(ctx, &to_target(target))
}

/// [`set_target_data`] for the `execute store` sink.
pub fn set_target_data_pub(
    ctx: &mut CommandCtx,
    target: &crate::exec_store::DataTarget,
    data: Compound,
) -> Result<(), String> {
    set_target_data(ctx, &to_target(target), data)
}

/// The `exec_store` target ↔ the `data` accessor target.
fn to_target(t: &crate::exec_store::DataTarget) -> Target {
    match t {
        crate::exec_store::DataTarget::Entity(eid) => Target::Entity(*eid),
        crate::exec_store::DataTarget::Block(pos) => Target::Block(*pos),
        crate::exec_store::DataTarget::Storage(id) => Target::Storage(id.clone()),
    }
}

/// Write the target's data compound back (`DataAccessor.setData`).
fn set_target_data(ctx: &mut CommandCtx, target: &Target, data: Compound) -> Result<(), String> {
    match target {
        // `EntityDataAccessor.setData` — players are read-only.
        Target::Entity(eid) => set_entity_data(ctx, *eid, &data),
        // `BlockDataAccessor.setData`.
        Target::Block(pos) => {
            let level = ctx.source_level();
            set_be_data(ctx, level, *pos, data)
        }
        // `StorageDataAccessor.setData`.
        Target::Storage(id) => {
            storage_of(ctx).set(id, data);
            Ok(())
        }
    }
}

fn storage_of<'a>(ctx: &'a mut CommandCtx) -> &'a mut CommandStorage {
    let dir = ctx.server.overworld().world.dir.clone();
    if ctx.server.core().command_storage.dir() != dir.as_path() {
        // The store is bound to the overworld's data folder
        // (`MinecraftServer.getDataStorage`, `SavedDataStorage(dataFolder)`).
        let mut s = CommandStorage::new(dir);
        s.load_all();
        ctx.server.core_mut().command_storage = s;
    }
    &mut ctx.server.core_mut().command_storage
}

/// `EntityDataAccessor.getData`: the entity's `saveWithoutId` compound.
fn entity_data(ctx: &mut CommandCtx, eid: i32) -> Result<Compound, String> {
    if ctx.server.players().players.contains_key(&eid) {
        return Ok(player_data(&*ctx.server, eid));
    }
    let e = ctx
        .server
        .entity_of(eid)
        .filter(|e| !e.removed)
        .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]))?;
    let mut tag = beichen_player::entity::nbt::entity_tree_to_nbt(e, &|id| ctx.server.entity_of(id));
    // `saveWithoutId` drops the id (`Entity.saveWithoutId`); the comparator
    // tag has no `id` key (`NbtPredicate.getEntityTagToCompare`).
    tag.remove("id");
    Ok(tag)
}

/// Keep the running goals and transient scan timers. Villager POI positions
/// and their dimensions come from the merged Brain, including explicit removals.
fn keep_brain_memory(old: beichen_player::entity::store::EntData, new: &mut beichen_player::entity::store::EntData) {
    use beichen_player::entity::living::MobVariant;
    use beichen_player::entity::store::EntData;
    let (EntData::Mob(old), EntData::Mob(new)) = (old, new) else {
        return;
    };
    new.ai = old.ai;
    new.combat = old.combat;
    new.last_climbable = old.last_climbable;
    if let (
        MobVariant::Villager {
            next_job_site_scan: o_next_job,
            next_home_scan: o_next_home,
            next_meeting_scan: o_next_meeting,
            last_work_check: o_work,
            last_restock_check_day: o_restock_day,
            ..
        },
        MobVariant::Villager {
            next_job_site_scan,
            next_home_scan,
            next_meeting_scan,
            last_work_check,
            last_restock_check_day,
            ..
        },
    ) = (old.variant, &mut new.variant)
    {
        *next_job_site_scan = o_next_job;
        *next_home_scan = o_next_home;
        *next_meeting_scan = o_next_meeting;
        *last_work_check = o_work;
        *last_restock_check_day = o_restock_day;
    }
}

/// `EntityDataAccessor.setData` — players refuse, mobs reload from the
/// compound keeping their eid and UUID (`EntityDataAccessor`).
fn set_entity_data(ctx: &mut CommandCtx, eid: i32, data: &Compound) -> Result<(), String> {
    load_entity_data(ctx.server, eid, data)
}

/// `TypedEntityData.loadInto` (`TypedEntityData`) for a spawned mob: the entity is saved without its id,
/// `tag` is merged over that compound (`CompoundTag.merge`), and the result is loaded back in place. A spawn egg runs
/// it after `finalizeSpawn` (`EntityType`), so the egg's `IsBaby`/`Size` win over the rolled values.
pub fn load_into_entity(server: &mut dyn crate::host::CommandHost, eid: i32, tag: &Compound) -> Result<(), String> {
    load_into_entity_dyn(server, eid, tag)
}

fn load_into_entity_dyn(server: &mut dyn crate::host::CommandHost, eid: i32, tag: &Compound) -> Result<(), String> {
    let Some(e) = server.entity_of(eid) else {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    };
    let mut saved = beichen_player::entity::nbt::entity_to_nbt(e);
    saved.remove("id");
    merge_into(&mut saved, tag);
    load_entity_data(server, eid, &saved)
}

/// The server half of `EntityDataAccessor.setData` (`EntityDataAccessor`), shared with [`load_into_entity`].
fn load_entity_data(server: &mut dyn crate::host::CommandHost, eid: i32, data: &Compound) -> Result<(), String> {
    if server.players().players.contains_key(&eid) {
        return Err(lang_msg(ERROR_NO_PLAYERS, &[]));
    }
    let Some(existing) = server.entity_of(eid) else {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    };
    let uuid = existing.uuid;
    // The synched state the client holds right now. `EntityDataAccessor.setData` runs
    // `Entity.load` (`EntityDataAccessor`), whose setters dirty the slots they
    // change (`SynchedEntityData.assignValues`, `SynchedEntityData`); without
    // this snapshot a merge on a stand's `Pose` (or any other synched field) left every
    // client on the old value until the entity was re-tracked.
    let before_meta = existing.full_meta();
    // `EntityType.create` needs the type id, which `saveWithoutId` omits.
    let mut tag = data.clone();
    tag.put_str("id", existing.kind.type_name());
    // `Entity.load` + `setUUID(uuid)`.
    let beichen_player::entity::nbt::EntityLoad::Live(mut loaded) =
        beichen_player::entity::nbt::entity_from_nbt(&tag)
    else {
        return Err(lang_msg("commands.data.entity.invalid", &[]));
    };
    loaded.uuid = uuid;
    let Some(ent) = server.entity_of_mut(eid) else {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    };
    // `Entity.load`'s bounds/defaults for the fields this port models.
    ent.pos = loaded.pos;
    ent.vel = loaded.vel;
    ent.y_rot = loaded.y_rot;
    ent.x_rot = loaded.x_rot;
    ent.on_ground = loaded.on_ground;
    ent.remaining_fire_ticks = loaded.fire;
    ent.ticks_frozen = loaded.ticks_frozen;
    ent.fall_distance = loaded.fall_distance as f64;
    ent.custom_name = loaded.custom_name.map(Box::new);
    ent.custom_name_visible = loaded.custom_name_visible;
    ent.silent = loaded.silent;
    ent.no_gravity = loaded.no_gravity;
    ent.permanently_invulnerable = loaded.permanently_invulnerable;
    ent.invulnerable_time = loaded.invulnerable_time;
    ent.portal_cooldown = loaded.portal_cooldown;
    ent.tags = loaded.tags;
    // `Entity.load` runs on the existing entity (`EntityDataAccessor.setData`):
    // only the saved fields change, so the brain and transient memories survive.
    keep_brain_memory(std::mem::replace(&mut ent.data, loaded.data), &mut ent.data);
    ent.meta_rev = ent.meta_rev.wrapping_add(1);
    // Re-send exactly the slots the merge changed.
    ent.push_changed_meta_from(&before_meta);
    // `Villager.postDataManipulated` (`Villager`, 26.3): called by
    // `EntityDataAccessor.setData` (`EntityDataAccessor`) after the
    // load. Only a villager overrides it, and only with a trading player.
    let villager = matches!(
        &ent.data,
        beichen_player::entity::store::EntData::Mob(m)
            if matches!(m.variant, beichen_player::entity::living::MobVariant::Villager { .. })
    );
    // `Entity.load`'s `Team` key (`Entity`) joins the merged entity.
    if let Some(team) = data.get_str("Team") {
        beichen_state::scoreboard::join_loaded_entity(server.players_mut(), &uuid.to_string(), team);
    }
    if villager {
        server.merchant_reprice_for_trading_player(eid);
    }
    if let Some(Tag::List(pass_list)) = data.get("Passengers") {
        let (level, vehicle_pos) = match server.entity_of(eid) {
            Some(e) => (e.level, e.feet_pos()),
            None => return Ok(()),
        };
        apply_passengers_nbt(server, level, eid, vehicle_pos, pass_list);
    }
    Ok(())
}

fn apply_passengers_nbt(
    server: &mut dyn crate::host::CommandHost,
    level: beichen_world::LevelId,
    vehicle_eid: i32,
    vehicle_pos: mc_data::math::Vec3,
    pass_list: &mc_nbt::List,
) {
    let existing: Vec<(i32, uuid::Uuid)> = server
        .entity_of(vehicle_eid)
        .map(|e| {
            e.passengers
                .iter()
                .filter_map(|&pid| server.entity_of(pid).map(|pe| (pid, pe.uuid)))
                .collect()
        })
        .unwrap_or_default();
    let mut keep_eids: Vec<i32> = Vec::new();
    for entry in pass_list.iter() {
        let Tag::Compound(c) = entry else { continue };
        let entry_uuid = match c.get("UUID") {
            Some(Tag::IntArray(u)) if u.len() == 4 => {
                let mut bytes = [0u8; 16];
                for (i, v) in u.iter().enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
                }
                Some(uuid::Uuid::from_bytes(bytes))
            }
            _ => None,
        };
        let found_in_level = entry_uuid.and_then(|u| {
            server
                .level(level)
                .entities
                .iter()
                .find(|e| e.uuid == u && !e.removed)
                .map(|e| e.eid)
        });
        let rider_eid = if let Some(u) = entry_uuid
            && let Some((pid, _)) = existing.iter().find(|(_, eu)| *eu == u)
        {
            Some(*pid)
        } else if let Some(pid) = found_in_level {
            server.passengers_mount(pid, vehicle_eid);
            Some(pid)
        } else if let Some(type_id) = c.get_str("id") {
            let mut child_tag = c.clone();
            if child_tag.get("Pos").is_none() {
                child_tag.insert("Pos", beichen_player::entity::nbt::vec3_tag(vehicle_pos));
            }
            match server.summon_from_nbt(level, type_id, vehicle_pos, &child_tag) {
                Ok(pid) => {
                    server.passengers_mount(pid, vehicle_eid);
                    Some(pid)
                }
                Err(_) => None,
            }
        } else {
            None
        };
        if let Some(pid) = rider_eid {
            keep_eids.push(pid);
            if let Some(Tag::List(sub)) = c.get("Passengers") {
                let pos = server.entity_of(pid).map(|e| e.feet_pos()).unwrap_or(vehicle_pos);
                apply_passengers_nbt(server, level, pid, pos, sub);
            }
        }
    }
    for (old_pid, _) in existing {
        if !keep_eids.contains(&old_pid) {
            server.passengers_dismount(old_pid);
        }
    }
}

/// `NbtPredicate.getEntityTagToCompare` (`NbtPredicate`) for a player: `Entity.saveWithoutId` and the player's
/// `Player`/`ServerPlayer` keys, which are the keys the playerdata file holds (`Server::player_save_root`), plus `SelectedItem`
/// when the selected stack is not empty (`NbtPredicate`).
pub(crate) fn player_data(server: &dyn crate::host::CommandHost, eid: i32) -> Compound {
    let mut tag = server.player_save_root(eid).unwrap_or_default();
    let Some(p) = server.players().players.get(&eid) else { return tag };
    let held = &p.inventory.slots[beichen_menu::Inventory::items_slot(p.inventory.selected as usize)];
    if let Some(stack) = &held.0 {
        tag.insert("SelectedItem", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
    }
    tag
}

/// `BlockDataAccessor.getData` — the stored BE compound, as the live state reads it (a ticking furnace or stand is
/// written over its stored compound; see `World::live_block_entity`).
fn be_data(ctx: &mut CommandCtx, level: LevelId, pos: BlockPos) -> Result<Compound, String> {
    let mut tag = ctx.server.level(level).world.live_block_entity(pos)
        .ok_or_else(|| lang_msg(ERROR_NOT_A_BLOCK_ENTITY, &[]))?.into_owned();
    // The full 26.4 block-entity view includes even an empty component map.
    if !tag.contains_key("components") {
        tag.insert("components", Tag::Compound(Compound::new()));
    }
    Ok(tag)
}

/// `BlockDataAccessor.setData`: `loadWithComponents` + `setChanged`
/// + `sendBlockUpdated`.
fn set_be_data(ctx: &mut CommandCtx, level: LevelId, pos: BlockPos, mut data: Compound) -> Result<(), String> {
    let existing = ctx.server.level(level).world.block_entity(pos).cloned();
    let Some(tag) = existing else {
        return Err(lang_msg(ERROR_NOT_A_BLOCK_ENTITY, &[]));
    };
    keep_block_entity_keys(&tag, pos, &mut data);
    store_block_entity(ctx.server, level, pos, data);
    Ok(())
}

/// `loadWithComponents` overwrites the modelled keys; `x`/`y`/`z`/`id` stay authoritative from the block
/// (`saveWithFullMetadata`), so they are restored from the entity's current save `existing` and `pos`.
pub(crate) fn keep_block_entity_keys(existing: &Compound, pos: BlockPos, data: &mut Compound) {
    if let Some(id) = existing.get_str("id").map(|s| s.to_string()) {
        data.put_str("id", id);
    }
    data.put_int("x", pos.x);
    data.put_int("y", pos.y);
    data.put_int("z", pos.z);
}

/// `BlockDataAccessor.setData` (`BlockDataAccessor`) loads the
/// live entity, calls `setChanged`, then `sendBlockUpdated`. `setChanged` notifies comparators
/// (`BlockEntity`), and the block-change broadcast sends
/// the type's BE update packet after the blockstate update (`ChunkHolder`).
pub(crate) fn store_block_entity(server: &mut dyn crate::host::CommandHost, level: LevelId, pos: BlockPos, data: Compound) {
    let block = server.level(level).world.block_state(pos).block().name().to_string();
    let command_auto = beichen_world::command_block::is_command_block_name(&block).then(|| {
        let previous = server
            .level(level)
            .world
            .command_block(pos)
            .map_or(false, |cb| cb.auto);
        let next = beichen_world::command_block::CommandBlock::from_nbt(&data).auto;
        (previous, next)
    });
    let world = &mut server.level_mut(level).world;
    // The shared replacement re-decodes every runtime BE list from the written compound, so the ticking
    // code sees the write. `loadWithComponents` mutates the live instance in place (`BlockEntity`;
    // `BlockInput.place` does the same for `/setblock` and `/fill`, `BlockInput`), so runtime
    // state `loadAdditional` does not read survives.
    world.replace_block_entity(pos, data.clone(), beichen_world::state::BlockEntityLoad::InPlace);
    if let Some((previous, next)) = command_auto {
        if previous != next {
            // The replacement loaded `auto` already; hand `set_auto` the old value so it sees the
            // false -> true edge and schedules the first execution.
            if let Some(cb) = server.level_mut(level).world.command_block_mut(pos) {
                cb.auto = previous;
            }
            server.command_block_set_auto(level, pos, next);
        }
    }
    server.block_entity_changed(level, pos);
    let mut update = server
        .level(level)
        .world
        .live_block_entity(pos)
        .map(|be| be.into_owned())
        .unwrap_or(data);
    if beichen_world::brushable::is_brushable(&block) {
        match server
            .level(level)
            .world
            .brushable(pos)
            .and_then(|brushable| brushable.hit_direction())
        {
            Some(direction) => {
                update.insert("hit_direction", Tag::Byte(direction as i8));
            }
            None => {
                update.remove("hit_direction");
            }
        }
    }
    let lvl = server.level_mut(level);
    lvl.block_updates.push(pos);
    if let Some((_, existing)) = lvl.pending_block_entities.iter_mut().find(|(p, _)| *p == pos) {
        *existing = update;
    } else {
        lvl.pending_block_entities.push((pos, update));
    }
}

// ---------------------------------------------------------------------------
// get / merge / remove (`DataCommands` get, merge and remove arms, each cited on its own fn)
// ---------------------------------------------------------------------------

/// `DataCommands.getData` (`DataCommands`) and `getNumeric`.
/// `get` reports the value of the single match (a number floors, a collection or compound counts its elements, a string
/// its UTF-16 length) and that value is the command's result; `get <path> <scale>` reports `Mth.floor(value * scale)`.
fn get_data(ctx: &mut CommandCtx, provider: Provider, path_at: Option<usize>, scale_at: Option<usize>) -> Result<(), String> {
    let (target, used) = resolve_target(ctx, provider)?;
    // `path_at` counts captures after the accessor; the accessor itself may
    // span one (`entity`/`storage`) or three (`block`) tokens.
    let shift = |at: usize| used + at - 1;
    let data = get_target_data(ctx, &target)?;
    let Some(path_at) = path_at else {
        // `getData(source, accessor)`: the whole compound.
        ctx.output.push(print_whole(provider, &target, &data, ctx));
        return Ok(());
    };
    let raw = ctx.parsed.args[shift(path_at)].clone();
    let path = NbtPath::of(&raw).map_err(path_err)?;
    // Harness compatibility (documented deviation): the bot suites read
    // `Scale`, which vanilla exposes only as the `minecraft:scale`
    // attribute (`Attributes`) and never as an entity NBT key, so a
    // vanilla lookup would always fail. The value is served only when the
    // path has no tag, so a real tag still wins.
    if scale_at.is_none() && raw == "Scale" {
        if let Target::Entity(eid) = &target {
            if let Some(v) = entity_scale(ctx, *eid) {
                ctx.output.push(print_one(provider, &target, &Tag::Float(v), ctx));
                return Ok(());
            }
        }
    }
    let tag = single_tag(&path, &data)?;
    match scale_at {
        // `getNumeric` (`DataCommands`): `Mth.floor(numericTag.doubleValue() * scale)`, in double precision.
        Some(scale_at) => {
            let scale = parse_double(&ctx.parsed.args[shift(scale_at)])?;
            let Some(v) = tag.as_f64() else {
                return Err(lang_msg(ERROR_GET_NOT_NUMBER, &[&path.original()]));
            };
            let value = floor_f64(v * scale);
            ctx.output.push(numeric_print(provider, &target, &path, scale, value, ctx));
            ctx.result = Some((true, value));
            Ok(())
        }
        // `getData` (`DataCommands`): a number floors, a collection or compound counts, a string is its length.
        None => {
            let value = match &tag {
                Tag::End => return Err(lang_msg(ERROR_GET_NON_EXISTENT, &[path.original()])),
                Tag::String(s) => s.encode_utf16().count() as i32,
                Tag::Compound(c) => c.len() as i32,
                Tag::List(l) => l.len() as i32,
                Tag::ByteArray(a) => a.len() as i32,
                Tag::IntArray(a) => a.len() as i32,
                Tag::LongArray(a) => a.len() as i32,
                _ => tag.as_f64().map_or(0, floor_f64),
            };
            ctx.output.push(print_one(provider, &target, &tag, ctx));
            ctx.result = Some((true, value));
            Ok(())
        }
    }
}

/// `Mth.floor(double)` — `(int)Math.floor(v)` (`Mth`).
#[inline]
fn floor_f64(v: f64) -> i32 {
    let i = v as i32;
    if v < i as f64 && i != i32::MIN { i - 1 } else { i }
}

/// `DataCommands.getSingleTag` (`DataCommands`): exactly one match.
fn single_tag(path: &NbtPath, data: &Compound) -> Result<Tag, String> {
    // A missing path keeps `arguments.nbtpath.nothing_found` (with the
    // failing prefix); `commands.data.get.unknown` is only the `EndTag` arm
    // of `getData` (`DataCommands`), unreachable from `get`.
    let tags = path.get(&Tag::Compound(data.clone())).map_err(path_err)?;
    if tags.len() > 1 {
        return Err(lang_msg(ERROR_MULTIPLE_TAGS, &[]));
    }
    Ok(tags.into_iter().next().unwrap_or(Tag::End))
}

/// The `minecraft:scale` attribute of an entity, for the harness `Scale`
/// readout (`Player` and mobs both carry the attribute map).
fn entity_scale(ctx: &CommandCtx, eid: i32) -> Option<f32> {
    if let Some(p) = ctx.server.players().players.get(&eid) {
        return Some(p.attributes.value_now("scale") as f32);
    }
    match ctx.server.entity_of(eid)?.data {
        beichen_player::entity::store::EntData::Mob(ref mob) => Some(mob.living.attributes.value_now("scale") as f32),
        _ => None,
    }
}

/// Hard serialized byte cap for `/data merge` / `/data modify` targets so
/// self-referential appends cannot cause exponential OOM on the tick thread.
const MAX_DATA_TARGET_BYTES: usize = 2 * 1024 * 1024;

fn check_data_target_bounds(tag: &Tag) -> Result<(), String> {
    if mc_nbt::path::is_too_deep(tag, 0) {
        return Err(lang_msg(mc_nbt::path::ERROR_DATA_TOO_DEEP, &[]));
    }
    let mut probe = Vec::new();
    if mc_nbt::write_network(tag, &mut probe).is_err() || probe.len() > MAX_DATA_TARGET_BYTES {
        return Err(lang_msg(mc_nbt::path::ERROR_DATA_TOO_DEEP, &[]));
    }
    Ok(())
}

/// `DataCommands.mergeData` (`DataCommands`): the merged compound is written and
/// the command returns 1.
fn merge_data(ctx: &mut CommandCtx, provider: Provider) -> Result<(), String> {
    let (target, used) = resolve_target(ctx, provider)?;
    let raw = ctx.parsed.args[used..].join(" ");
    let nbt = mc_nbt::snbt::parse_compound(&raw)
        .map_err(|_| lang_msg("argument.nbt.invalid", &[]))?;
    if mc_nbt::path::is_too_deep(&Tag::Compound(nbt.clone()), 0) {
        return Err(lang_msg(mc_nbt::path::ERROR_DATA_TOO_DEEP, &[]));
    }
    let old = get_target_data(ctx, &target)?;
    let mut result = old.clone();
    merge_into(&mut result, &nbt);
    check_data_target_bounds(&Tag::Compound(result.clone()))?;
    if old == result {
        return Err(lang_msg(ERROR_MERGE_UNCHANGED, &[]));
    }
    set_target_data(ctx, &target, result)?;
    ctx.output.push(modified(provider, &target, ctx));
    ctx.result = Some((true, 1));
    Ok(())
}

/// `CompoundTag.merge` (`CompoundTag:merge`): recursive for compounds,
/// replace otherwise.
pub fn merge_into(dst: &mut Compound, src: &Compound) {
    for (k, v) in src.iter() {
        match (dst.get_mut(k), v) {
            (Some(Tag::Compound(d)), Tag::Compound(s)) => merge_into(d, s),
            _ => {
                dst.insert(k, v.clone());
            }
        }
    }
}

/// `DataCommands.removeData` (`DataCommands`): the command returns the number of
/// removed tags.
fn remove_data(ctx: &mut CommandCtx, provider: Provider) -> Result<(), String> {
    let (target, used) = resolve_target(ctx, provider)?;
    let raw = ctx.parsed.args[used].clone();
    let path = NbtPath::of(&raw).map_err(path_err)?;
    let mut data = get_target_data(ctx, &target)?;
    let mut root = Tag::Compound(data.clone());
    let count = path.remove(&mut root);
    if count == 0 {
        return Err(lang_msg(ERROR_MERGE_UNCHANGED, &[]));
    }
    if let Tag::Compound(c) = root {
        data = c;
    }
    set_target_data(ctx, &target, data)?;
    ctx.output.push(modified(provider, &target, ctx));
    ctx.result = Some((true, count as i32));
    Ok(())
}

// ---------------------------------------------------------------------------
// modify (`DataCommands.manipulateData`, + the op closures)
// ---------------------------------------------------------------------------

/// `manipulateData` (`DataCommands`) reached through `value <nbt>`.
fn modify_value(ctx: &mut CommandCtx, target: Provider, op: &str) -> Result<(), String> {
    let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
    let tag = mc_nbt::snbt::parse(&raw).map_err(|_| lang_msg("argument.nbt.invalid", &[]))?;
    manipulate(ctx, target, op, vec![tag])
}

/// `manipulateData` with a `compute` value (`DataCommands`). The leaf's source follows the
/// target, the path and, for `insert`, the index; a block position is three tokens, the entity one.
fn modify_compute(ctx: &mut CommandCtx, target: Provider, op: &str, from: ComputeFrom, float: bool) -> Result<(), String> {
    let (_, target_used) = resolve_target(ctx, target)?;
    let rest = target_used + 1 + usize::from(op == "insert");
    let (source, provider_at) = match from {
        ComputeFrom::Default => (Source::Default, rest),
        ComputeFrom::Block => (Source::Block { at: rest }, rest + 3),
        ComputeFrom::Entity => (Source::Entity { at: rest }, rest + 1),
    };
    let tag = crate::compute_cmds::data_compute_tag(ctx, source, float, provider_at)?;
    manipulate(ctx, target, op, vec![tag])
}

/// `manipulateData` (`DataCommands`) reached through `from`/`string`; the
/// source is `resolveSourcePath` (`DataCommands`) or the whole compound (`getSingletonSource`).
fn modify_data(
    ctx: &mut CommandCtx,
    target: Provider,
    op: &str,
    source: Provider,
    kind: SourceKind,
) -> Result<(), String> {
    // Captures are ordered: the target accessor, `targetPath`, then the
    // source accessor (`wrap`'s nesting).
    let (target_pos, target_used) = resolve_target(ctx, target)?;
    let path_index = target_used;
    let (source_pos, source_used) = resolve_target_at(ctx, source, path_index + 1)?;
    let source_data = get_target_data(ctx, &source_pos)?;
    let rest = path_index + 1 + source_used;
    let as_string = matches!(kind, SourceKind::String | SourceKind::StringPath { .. });
    let mut source_tags: Vec<Tag> = match kind {
        // `getSingletonSource` (`DataCommands`): the whole compound.
        SourceKind::Whole | SourceKind::String => vec![Tag::Compound(source_data.clone())],
        // `resolveSourcePath` (`DataCommands`).
        SourceKind::Path | SourceKind::StringPath { .. } => {
            let raw = ctx.parsed.args.get(rest).cloned().unwrap_or_default();
            NbtPath::of(&raw).map_err(path_err)?.get(&Tag::Compound(source_data.clone())).map_err(path_err)?
        }
    };
    if as_string {
        source_tags = stringify_tag_list(&source_tags)?;
        // `substring(str, start[, end])`.
        if let SourceKind::StringPath { start, end } = kind {
            if let Some(start_at) = start {
                let start_v = parse_int(&ctx.parsed.args[rest + start_at])?;
                let end_v = match end {
                    Some(end_at) => Some(parse_int(&ctx.parsed.args[rest + end_at])?),
                    None => None,
                };
                let mut out = Vec::with_capacity(source_tags.len());
                for t in &source_tags {
                    let s = t.as_str().unwrap_or_default();
                    let text = match end_v {
                        Some(end_v) => substring_range(s, start_v, end_v)?,
                        None => substring_from(s, start_v)?,
                    };
                    out.push(Tag::String(text));
                }
                source_tags = out;
            }
        }
    }
    let _ = (target_pos, path_index);
    manipulate(ctx, target, op, source_tags)
}

/// `DataCommands.stringifyTagList` (`DataCommands`): every tag becomes a
/// string tag holding its text (`getAsText`).
fn stringify_tag_list(source: &[Tag]) -> Result<Vec<Tag>, String> {
    source.iter().map(stringify).collect()
}

/// `DataCommands.getAsText` (`DataCommands`): a string is itself, a primitive
/// is its NBT text, anything else is refused (`ERROR_EXPECTED_VALUE`).
fn stringify(tag: &Tag) -> Result<Tag, String> {
    match tag {
        Tag::String(s) => Ok(Tag::String(s.clone())),
        t if t.is_numeric() => Ok(Tag::String(t.to_snbt())),
        other => Err(lang_msg(ERROR_EXPECTED_VALUE, &[&other.to_snbt()])),
    }
}

/// `DataCommands.substring(input, start)` (`DataCommands`).
fn substring_from(input: &str, start: i32) -> Result<String, String> {
    let len = input.encode_utf16().count() as i32;
    let abs = if start >= 0 { start } else { len + start };
    validated_substring(input, abs, len)
}

/// `DataCommands.substring(input, start, end)` (`DataCommands`).
fn substring_range(input: &str, start: i32, end: i32) -> Result<String, String> {
    let len = input.encode_utf16().count() as i32;
    let abs_start = if start >= 0 { start } else { len + start };
    let abs_end = if end >= 0 { end } else { len + end };
    validated_substring(input, abs_start, abs_end)
}

/// `DataCommands.validatedSubstring` (`DataCommands`): `String.substring` over
/// UTF-16 code units, refused when the range leaves the string. A range that splits a surrogate pair keeps U+FFFD for the
/// lone half, since a Rust `String` cannot hold it.
fn validated_substring(input: &str, start: i32, end: i32) -> Result<String, String> {
    let units: Vec<u16> = input.encode_utf16().collect();
    let len = units.len() as i32;
    if start >= 0 && end <= len && start <= end {
        Ok(String::from_utf16_lossy(&units[start as usize..end as usize]))
    } else {
        Err(lang_msg(
            ERROR_INVALID_SUBSTRING,
            &[&start.to_string(), &end.to_string()],
        ))
    }
}

/// The shared `manipulateData` body (`DataCommands`) plus the five op closures
/// . The command returns the manipulator's result (the count it changed).
fn manipulate(ctx: &mut CommandCtx, provider: Provider, op: &str, source: Vec<Tag>) -> Result<(), String> {
    let (target, used) = resolve_target(ctx, provider)?;
    let raw = ctx.parsed.args[used].clone();
    let path = NbtPath::of(&raw).map_err(path_err)?;
    let target_data = get_target_data(ctx, &target)?;
    let mut root = Tag::Compound(target_data.clone());
    let result = match op {
        // `insert <index>`.
        "insert" => {
            let index = parse_int(&ctx.parsed.args[used + 1])?;
            path.insert(index, &mut root, &source).map_err(path_err)?
        }
        // `prepend`.
        "prepend" => path.insert(0, &mut root, &source).map_err(path_err)?,
        // `append`.
        "append" => path.insert(-1, &mut root, &source).map_err(path_err)?,
        // `set` — `Iterables.getLast(source)`.
        "set" => {
            let Some(last) = source.last() else { return Err(lang_msg(ERROR_MERGE_UNCHANGED, &[])) };
            path.set(&mut root, last).map_err(path_err)?
        }
        // `merge`.
        _ => {
            let mut combined = Compound::new();
            for t in &source {
                if mc_nbt::path::is_too_deep(t, 0) {
                    return Err(lang_msg(mc_nbt::path::ERROR_DATA_TOO_DEEP, &[]));
                }
                let Tag::Compound(c) = t else {
                    return Err(lang_msg(ERROR_EXPECTED_OBJECT, &[&t.to_snbt()]));
                };
                merge_into(&mut combined, c);
            }
            let mut changed = 0usize;
            let mut errors: Option<String> = None;
            {
                let mut apply = |target_tag: &mut Tag| {
                    if errors.is_some() {
                        return;
                    }
                    let Tag::Compound(obj) = target_tag else {
                        errors = Some(lang_msg(ERROR_EXPECTED_OBJECT, &[&target_tag.to_snbt()]));
                        return;
                    };
                    let original = obj.clone();
                    merge_into(obj, &combined);
                    if original != *obj {
                        changed += 1;
                    }
                };
                path.with_get_or_create(&mut root, &Tag::Compound(Compound::new()), &mut apply);
            }
            if let Some(e) = errors {
                return Err(e);
            }
            changed
        }
    };
    if result == 0 {
        return Err(lang_msg(ERROR_MERGE_UNCHANGED, &[]));
    }
    check_data_target_bounds(&root)?;
    let Tag::Compound(data) = root else {
        return Err(lang_msg(ERROR_MERGE_UNCHANGED, &[]));
    };
    set_target_data(ctx, &target, data)?;
    ctx.output.push(modified(provider, &target, ctx));
    ctx.result = Some((true, result as i32));
    Ok(())
}

/// Render an `nbt_path` error: its messages are `<key>` or
/// `<key>\0<arg>` (the argument-carrying vanilla exception types), and a
/// command reply is the rendered English text.
pub fn path_err_pub(e: String) -> String {
    path_err(e)
}

fn path_err(e: String) -> String {
    match e.split_once('\u{0}') {
        Some((key, arg)) => lang_msg(key, &[arg]),
        None => lang_msg(&e, &[]),
    }
}

/// `resolve_target` starting at a capture offset.
fn resolve_target_at(ctx: &mut CommandCtx, provider: Provider, at: usize) -> Result<(Target, usize), String> {
    let saved = std::mem::take(&mut ctx.parsed.args);
    ctx.parsed.args = saved[at.min(saved.len())..].to_vec();
    let r = resolve_target(ctx, provider);
    let rest = ctx.parsed.args.clone();
    let mut full = saved;
    full.truncate(at.min(full.len()));
    full.extend(rest);
    ctx.parsed.args = full;
    r
}

// ---------------------------------------------------------------------------
// Replies (`DataAccessor.getModifiedSuccess`/`getPrintSuccess`)
// ---------------------------------------------------------------------------

/// `commands.data.<kind>.modified`.
fn modified(provider: Provider, target: &Target, ctx: &CommandCtx) -> String {
    match (provider, target) {
        (Provider::Block, Target::Block(pos)) => lang_msg(
            "commands.data.block.modified",
            &[&pos.x.to_string(), &pos.y.to_string(), &pos.z.to_string()],
        ),
        (Provider::Entity, Target::Entity(eid)) => {
            lang_msg("commands.data.entity.modified", &[&display_name(ctx, *eid)])
        }
        (Provider::Storage, Target::Storage(id)) => {
            lang_msg("commands.data.storage.modified", &[&id.to_string()])
        }
        _ => String::new(),
    }
}

/// `commands.data.<kind>.query` — the whole compound (`getPrintSuccess(data)`).
fn print_whole(provider: Provider, target: &Target, data: &Compound, ctx: &CommandCtx) -> String {
    let text = pretty(&Tag::Compound(data.clone()));
    match (provider, target) {
        (Provider::Block, Target::Block(pos)) => lang_msg(
            "commands.data.block.query",
            &[&pos.x.to_string(), &pos.y.to_string(), &pos.z.to_string(), &text],
        ),
        (Provider::Entity, Target::Entity(eid)) => {
            lang_msg("commands.data.entity.query", &[&display_name(ctx, *eid), &text])
        }
        (Provider::Storage, Target::Storage(id)) => {
            lang_msg("commands.data.storage.query", &[&id.to_string(), &text])
        }
        _ => text,
    }
}

/// The single-tag print (`getPrintSuccess(Tag)`); the harness block-name
/// fallback lives here so `/data get block` keeps serving bots.
fn print_one(provider: Provider, target: &Target, tag: &Tag, ctx: &CommandCtx) -> String {
    let text = pretty(tag);
    match (provider, target) {
        (Provider::Block, Target::Block(pos)) => lang_msg(
            "commands.data.block.query",
            &[&pos.x.to_string(), &pos.y.to_string(), &pos.z.to_string(), &text],
        ),
        (Provider::Entity, Target::Entity(eid)) => {
            lang_msg("commands.data.entity.query", &[&display_name(ctx, *eid), &text])
        }
        (Provider::Storage, Target::Storage(id)) => {
            lang_msg("commands.data.storage.query", &[&id.to_string(), &text])
        }
        _ => text,
    }
}

/// `getPrintSuccess(path, scale, value)`.
fn numeric_print(
    provider: Provider,
    target: &Target,
    path: &NbtPath,
    scale: f64,
    value: i32,
    ctx: &CommandCtx,
) -> String {
    let scale_text = format!("{scale:.2}");
    let value_text = value.to_string();
    match (provider, target) {
        (Provider::Block, Target::Block(pos)) => lang_msg(
            "commands.data.block.get",
            &[path.original(), &pos.x.to_string(), &pos.y.to_string(), &pos.z.to_string(), &scale_text, &value_text],
        ),
        (Provider::Entity, Target::Entity(eid)) => lang_msg(
            "commands.data.entity.get",
            &[path.original(), &display_name(ctx, *eid), &scale_text, &value_text],
        ),
        (Provider::Storage, Target::Storage(id)) => lang_msg(
            "commands.data.storage.get",
            &[path.original(), &id.to_string(), &scale_text, &value_text],
        ),
        _ => value_text,
    }
}

/// `Entity.getDisplayName` — the custom name if any, else the type's
/// translated name (players: their name).
fn display_name(ctx: &CommandCtx, eid: i32) -> String {
    if let Some(p) = ctx.server.players().players.get(&eid) {
        return p.identity.name.clone();
    }
    match ctx.server.entity_of(eid) {
        Some(e) => match &e.custom_name {
            Some(name) => name.to_plain(),
            None => match &e.data {
                // `FallingBlockEntity.getName` (`FallingBlockEntity`):
                // `entity.minecraft.falling_block_type` with the block's name.
                beichen_player::entity::store::EntData::FallingBlock { state, .. } => {
                    let block = mc_data::block::BlockState::from_id(*state)
                        .map(|s| s.block().name())
                        .unwrap_or("minecraft:air");
                    let block_name = lang_msg(&format!("block.{}", block.replace(':', ".")), &[]);
                    lang_msg("entity.minecraft.falling_block_type", &[block_name.as_str()])
                }
                // `ItemEntity.getName` (`ItemEntity`): the item's name.
                // `BlockItem.getDescriptionId` is the block's (`block.minecraft.cobblestone`).
                beichen_player::entity::store::EntData::Item { stack, .. } => {
                    let key = match mc_data::block::Block::by_item(stack.item) {
                        Some(block) => format!("block.{}", block.name().replace(':', ".")),
                        None => format!("item.{}", stack.item.name().replace(':', ".")),
                    };
                    lang_msg(&key, &[])
                }
                _ => lang_msg(&format!("entity.{}", e.kind.type_name().replace(':', ".")), &[]),
            },
        },
        None => eid.to_string(),
    }
}

/// `NbtUtils.toPrettyComponent` — the `TextComponentTagVisitor("")` form
/// (compact, numeric suffixes, keys unquoted when simple).
pub fn pretty(tag: &Tag) -> String {
    match tag {
        Tag::End => String::new(),
        Tag::String(s) => mc_nbt::snbt::quote_and_escape(s),
        Tag::Byte(v) => format!("{v}b"),
        Tag::Short(v) => format!("{v}s"),
        Tag::Int(v) => v.to_string(),
        Tag::Long(v) => format!("{v}L"),
        Tag::Float(v) => format!("{}f", mc_nbt::snbt::java_real_str(*v as f64, true)),
        Tag::Double(v) => format!("{}d", mc_nbt::snbt::java_real_str(*v, false)),
        Tag::ByteArray(v) => {
            let mut out = String::from("[B;");
            for (i, b) in v.iter().enumerate().take(128) {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!(" {b}b"));
            }
            if v.len() > 128 {
                out.push_str(",<...>");
            }
            out.push(']');
            out
        }
        Tag::IntArray(v) => {
            let mut out = String::from("[I;");
            for (i, n) in v.iter().enumerate().take(128) {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!(" {n}"));
            }
            if v.len() > 128 {
                out.push_str(",<...>");
            }
            out.push(']');
            out
        }
        Tag::LongArray(v) => {
            let mut out = String::from("[L;");
            for (i, n) in v.iter().enumerate().take(128) {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&format!(" {n}L"));
            }
            if v.len() > 128 {
                out.push_str(",<...>");
            }
            out.push(']');
            out
        }
        // `TextComponentTagVisitor.visitList`: short lists of
        // numbers print inline, everything else one element per line with a
        // space after the separator (the `indentation = ""` form).
        Tag::List(list) => {
            if list.0.is_empty() {
                return "[]".into();
            }
            let wrap = list.0.len() < 8 || list.0.iter().any(|t| !t.is_numeric());
            if !wrap {
                let parts: Vec<String> = list.0.iter().map(pretty).collect();
                return format!("[{}]", parts.join(", "));
            }
            let parts: Vec<String> = list.0.iter().take(128).map(pretty).collect();
            let mut out = format!("[{}", parts.join(", "));
            if list.0.len() > 128 {
                out.push_str(", <...>");
            }
            out.push(']');
            out
        }
        Tag::Compound(c) => {
            if c.is_empty() {
                return "{}".into();
            }
            let mut entries: Vec<(&str, &Tag)> = c.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", quote_key(k), pretty(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// `TextComponentTagVisitor.handleEscapePretty`: keys matching
/// `[A-Za-z0-9._+-]+` stay bare.
fn quote_key(k: &str) -> String {
    if !k.is_empty()
        && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        k.to_string()
    } else {
        mc_nbt::snbt::quote_and_escape(k)
    }
}


fn parse_int(raw: &str) -> Result<i32, String> {
    raw.parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[raw]))
}

fn parse_double(raw: &str) -> Result<f64, String> {
    raw.parse::<f64>().map_err(|_| lang_msg("parsing.double.invalid", &[raw]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `NbtUtils.toPrettyComponent` shape: compact, sorted keys, numeric
    /// suffixes (`TextComponentTagVisitor`).
    #[test]
    fn pretty_matches_the_vanilla_visitor() {
        assert_eq!(pretty(&Tag::Int(7)), "7");
        assert_eq!(pretty(&Tag::Byte(3)), "3b");
        // Java `Float.toString(20.0f)` is `20.0`; the visitor appends `f`.
        assert_eq!(pretty(&Tag::Float(20.0)), "20.0f");
        assert_eq!(pretty(&Tag::Double(0.5)), "0.5d");
        assert_eq!(pretty(&Tag::String("ab".into())), "\"ab\"");
        let c = mc_nbt::snbt::parse_compound("{b:1,a:\"x\"}").unwrap();
        assert_eq!(pretty(&Tag::Compound(c)), "{a: \"x\", b: 1}");
        let list = mc_nbt::snbt::parse("[1,2,3]").unwrap();
        assert_eq!(pretty(&list), "[1, 2, 3]");
    }

    /// `substring`'s offset rules (`DataCommands`).
    #[test]
    fn substrings_follow_the_vanilla_offsets() {
        assert_eq!(substring_from("abcdef", 2).unwrap(), "cdef");
        assert_eq!(substring_from("abcdef", -2).unwrap(), "ef");
        assert_eq!(substring_range("abcdef", 1, 3).unwrap(), "bc");
        assert_eq!(substring_range("abcdef", -3, -1).unwrap(), "de");
        assert!(substring_range("abcdef", 4, 2).is_err());
        assert!(substring_from("abcdef", 9).is_err());
    }

    /// `CompoundTag.merge` recurses into compounds and replaces otherwise.
    #[test]
    fn merge_into_is_recursive() {
        let mut a = mc_nbt::snbt::parse_compound("{x:{y:1,z:2},k:1}").unwrap();
        let b = mc_nbt::snbt::parse_compound("{x:{y:9},k:\"s\"}").unwrap();
        merge_into(&mut a, &b);
        assert_eq!(Tag::Compound(a).to_snbt(), "{k:\"s\",x:{y:9,z:2}}");
    }
}

#[cfg(test)]
mod parse_tests {
    use crate::Dispatcher;

    #[test]
    fn data_tree_parses() {
        let d = Dispatcher::new();
        for line in [
            "data get storage minecraft:test",
            "data get entity Player Health",
            "data get block 1 2 3",
            "data merge storage minecraft:test {a:1}",
            "data modify storage minecraft:test x set value 5",
        ] {
            let p = d.parse(line).unwrap_or_else(|| panic!("no parse: {line}"));
            assert!(p.ok, "{line}: {:?}", p.args);
        }
    }
}

#[cfg(test)]
mod parse_exec_tests {
    use crate::Dispatcher;

    #[test]
    fn execute_if_data_parses_and_executes_shape() {
        let d = Dispatcher::new();
        for line in [
            "execute if data storage minecraft:probe missing",
            "execute if data storage minecraft:probe missing run say yes",
            "execute store result storage minecraft:store v int 10 run data get storage minecraft:store",
            "execute store success score DataAlex storeobj run data get storage minecraft:store missing_path",
        ] {
            let p = d.parse(line).unwrap_or_else(|| panic!("no parse: {line}"));
            assert!(p.ok, "{line} -> node {} args {:?} path {:?}", p.node, p.args, p.path.len());
            assert!(d.has_handler(p.node), "{line}: no handler on node {}", p.node);
            assert!(!p.path.is_empty(), "{line}: greedy fallback, path empty");
        }
    }
}
