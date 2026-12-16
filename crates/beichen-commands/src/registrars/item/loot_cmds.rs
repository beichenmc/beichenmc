//! `/loot` — vanilla `LootCommand`.
//!
//! The tree is `loot <target> … <source>`: every target form takes a loot
//! source after it (`LootCommand.addTargets`, LootCommand), and
//! each source sets the drop consumer that receives the rolled stacks:
//!
//! - targets: `replace entity <entities> <slot> [<count>]`,
//!   `replace block <targetPos> <slot> [<count>]`, `insert <targetPos>`,
//!   `give <players>`, `spawn <targetPos>`;
//! - sources: `fish <loot_table> <pos> [<tool>|mainhand|offhand]`,
//!   `loot <loot_table>`, `kill <target>`, `mine <pos> [<tool>|mainhand|offhand]`.
//!
//! Captures reach the handler in tree order, and every leaf is registered
//! with its own [`Shape`], so the argument layout is fixed per handler. A
//! selector or item is one capture; `BlockPos`/`Vec3` are three.

use mc_data::math::{BlockPos, Vec3};
use mc_loot::{DamageSourceInfo, EntityInfo, LootContext, LootTables, EMPTY_STACK};
use mc_protocol::item::ItemStack;
use mc_protocol::text::Text;

use crate::item_cmds::{self, BlockContainer};
use crate::{lang_msg, player_cmds, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::level::LevelId;
use crate::host::CommandHost;

/// `Commands.LEVEL_GAMEMASTERS` (`LootCommand`).
const OP: u8 = 2;

/// The slot ids `item_cmds::player_slot` answers for a player (`SlotRanges`/`Player.getSlot`):
/// inventory, equipment, ender chest and the menu slots.
const PLAYER_SLOT_RANGES: [(i32, i32); 4] = [(0, 35), (98, 103), (200, 226), (499, 503)];
/// The ids `set_entity_slot` answers for a non-player: equipment and the villager's `mob.inventory.*` slots.
const MOB_SLOT_RANGES: [(i32, i32); 2] = [(98, 106), (300, 307)];

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// The loot source (`LootCommand.register`'s `fish`/`loot`/`kill`/`mine`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// `fish <loot_table> <pos> [tool]` — `LootCommand.dropFishingLoot`.
    Fish,
    /// `loot <loot_table>` — `LootCommand.dropChestLoot`.
    Chest,
    /// `kill <target>` — `LootCommand.dropKillLoot`.
    Kill,
    /// `mine <pos> [tool]` — `LootCommand.dropBlockLoot`.
    Mine,
}

/// The optional tool slot after a fish/mine position: an item stack (one
/// capture), or the source's `mainhand`/`offhand` literal (no capture).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    None,
    Item,
    MainHand,
    OffHand,
}

/// The drop consumer (`LootCommand.addTargets`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    /// `replace entity <entities> <slot> [<count>]` — `entityReplace`.
    ReplaceEntity { count: bool },
    /// `replace block <targetPos> <slot> [<count>]` — `blockReplace`.
    ReplaceBlock { count: bool },
    /// `insert <targetPos>` — `blockDistribute`.
    Insert,
    /// `give <players>` — `playerGive`.
    Give,
    /// `spawn <targetPos>` — `dropInWorld`.
    Spawn,
}

/// One registered `/loot` leaf: which source and tool form precede which
/// target form. `base` is the capture index where the target begins.
#[derive(Clone, Copy, Debug)]
struct Shape {
    source: Source,
    tool: Tool,
    target: Target,
}

/// Captures the drop target consumes, which precede the source in the
/// command (`loot <target> <source>`, LootCommand.addTargets): `spawn` and
/// `insert` a `BlockPos`/`Vec3` (3), `give` one selector (1), `replace` a
/// selector and slot (2) or a block position and slot (4), plus the count.
fn target_len(target: Target) -> usize {
    match target {
        Target::Spawn | Target::Insert => 3,
        Target::Give => 1,
        Target::ReplaceEntity { count } => 2 + usize::from(count),
        Target::ReplaceBlock { count } => 4 + usize::from(count),
    }
}

/// Register `/loot` (`LootCommand.register`, LootCommand).
///
/// Vanilla attaches the five target forms (`addTargets`) and then each loot
/// source below their last argument; the tree is built the same way here.
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("loot");
    d.require(root, OP);

    // replace entity <entities> <slot> [<count>]
    let replace = d.child(root, literal("replace"), OP);
    let entity = d.child(replace, literal("entity"), OP);
    let entities = d.child(entity, arg("entities", ArgumentKind::Entity { single: false, players_only: false }), OP);
    let slot = d.child(entities, arg("slot", ArgumentKind::ItemSlot), OP);
    attach_sources(d, slot, Target::ReplaceEntity { count: false });
    let count = d.child(slot, arg("count", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
    attach_sources(d, count, Target::ReplaceEntity { count: true });

    // replace block <targetPos> <slot> [<count>]
    let block = d.child(replace, literal("block"), OP);
    let pos = d.child(block, arg("targetPos", ArgumentKind::BlockPos), OP);
    let slot = d.child(pos, arg("slot", ArgumentKind::ItemSlot), OP);
    attach_sources(d, slot, Target::ReplaceBlock { count: false });
    let count = d.child(slot, arg("count", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
    attach_sources(d, count, Target::ReplaceBlock { count: true });

    // insert <targetPos>
    let insert = d.child(root, literal("insert"), OP);
    let pos = d.child(insert, arg("targetPos", ArgumentKind::BlockPos), OP);
    attach_sources(d, pos, Target::Insert);

    // give <players>
    let give = d.child(root, literal("give"), OP);
    let players = d.child(give, arg("players", ArgumentKind::Entity { single: false, players_only: true }), OP);
    attach_sources(d, players, Target::Give);

    // spawn <targetPos>
    let spawn = d.child(root, literal("spawn"), OP);
    let pos = d.child(spawn, arg("targetPos", ArgumentKind::Vec3), OP);
    attach_sources(d, pos, Target::Spawn);
}

/// Attach the four loot sources below a target's last argument.
fn attach_sources(d: &mut Dispatcher, parent: usize, target: Target) {
    // fish <loot_table> <pos> [<tool>|mainhand|offhand]
    let fish = d.child(parent, literal("fish"), OP);
    let table = d.child(fish, arg("loot_table", ArgumentKind::LootTable), OP);
    d.wire_context(table, "minecraft:loot_table", "minecraft:fishing");
    let pos = d.child(table, arg("pos", ArgumentKind::BlockPos), OP);
    leaf(d, pos, Shape { source: Source::Fish, tool: Tool::None, target });
    let tool = d.child(pos, arg("tool", ArgumentKind::Item), OP);
    leaf(d, tool, Shape { source: Source::Fish, tool: Tool::Item, target });
    let main = d.child(pos, literal("mainhand"), OP);
    leaf(d, main, Shape { source: Source::Fish, tool: Tool::MainHand, target });
    let off = d.child(pos, literal("offhand"), OP);
    leaf(d, off, Shape { source: Source::Fish, tool: Tool::OffHand, target });

    // loot <loot_table>
    let chest = d.child(parent, literal("loot"), OP);
    let table = d.child(chest, arg("loot_table", ArgumentKind::LootTable), OP);
    d.wire_context(table, "minecraft:loot_table", "minecraft:chest");
    leaf(d, table, Shape { source: Source::Chest, tool: Tool::None, target });

    // kill <target>
    let kill = d.child(parent, literal("kill"), OP);
    let victim = d.child(kill, arg("target", ArgumentKind::Entity { single: true, players_only: false }), OP);
    leaf(d, victim, Shape { source: Source::Kill, tool: Tool::None, target });

    // mine <pos> [<tool>|mainhand|offhand]
    let mine = d.child(parent, literal("mine"), OP);
    let pos = d.child(mine, arg("pos", ArgumentKind::BlockPos), OP);
    leaf(d, pos, Shape { source: Source::Mine, tool: Tool::None, target });
    let tool = d.child(pos, arg("tool", ArgumentKind::Item), OP);
    leaf(d, tool, Shape { source: Source::Mine, tool: Tool::Item, target });
    let main = d.child(pos, literal("mainhand"), OP);
    leaf(d, main, Shape { source: Source::Mine, tool: Tool::MainHand, target });
    let off = d.child(pos, literal("offhand"), OP);
    leaf(d, off, Shape { source: Source::Mine, tool: Tool::OffHand, target });
}

/// Make `node` executable with `shape`.
fn leaf(d: &mut Dispatcher, node: usize, shape: Shape) {
    d.on(node, OP, move |ctx| run(ctx, shape));
}

/// `LootCommand.DropConsumer` results (`usedItems`): the stacks the target accepted.
fn run(ctx: &mut CommandCtx, shape: Shape) -> Result<(), String> {
    let level = ctx.source_level();
    let a = ctx.parsed.args.clone();
    let t = target_len(shape.target);

    // ---- source: roll the table (LootCommand) ----------------
    let (drops, table_id) = roll(ctx, shape, t, &a[t..], level)?;

    // ---- target: deliver (LootCommand) ----------------------
    let used = deliver(ctx, shape, &a[..t], level, &drops)?;

    // ---- reply (LootCommand.callback, LootCommand) ----------
    let line = reply(&used, table_id.as_deref());
    player_cmds::send_feedback(ctx, Text::literal(line));
    Ok(())
}

/// Evaluate the source: resolve its arguments, then the loot table.
/// Returns the drops and the loot table id quoted by the callback
/// (`kill`/`mine` only, LootCommand).
fn roll(ctx: &mut CommandCtx, shape: Shape, t: usize, a: &[String], level: LevelId) -> Result<(Vec<ItemStack>, Option<String>), String> {
    let tables = ctx.server.core().loot_tables.clone();
    let enchantments = ctx.server.core().enchantments.clone();
    let origin_src = ctx.source_position();
    let this_entity_info = ctx.player.and_then(|eid| ctx.server.player_entity_info(eid));
    let source_eid = ctx.source_entity();

    // The tool/hand stack (`ItemArgument.createItemStack(1)` or
    // `getSourceHandItem`, LootCommand).
    let tool_stack = match shape.tool {
        Tool::None => EMPTY_STACK,
        Tool::Item => item_cmds::item_arg(ctx, t + tool_index(shape), 1)?,
        Tool::MainHand => hand_item(ctx, 0)?,
        Tool::OffHand => hand_item(ctx, 1)?,
    };

    match shape.source {
        // `drop` (`LootCommand`) on the chest parameter set
        // (`dropChestLoot`): `LootTable.getRandomItems` with the table's named sequence.
        Source::Chest => {
            let table_raw = a[0].clone();
            let resolved = resolve_table_or_inline(&tables, &table_raw)?;
            let info = this_entity_info.as_ref();
            let sequence = resolved.random_sequence();
            let bundle_fn = ctx.server.loot_bundle_set_contents_fn();
            let raining = ctx.server.core().weather_rain;
            let thundering = ctx.server.core().weather_thunder;
            let day_time = ctx.server.level(level).world.level_dat.time_of_day;
            let mut stream = ctx.server.take_loot_stream(level, sequence.as_deref());
            let score_holder = source_eid.and_then(|e| score_holder_name(ctx.server, e));
            let score_fn = |target: mc_loot::EntityTarget, obj: &str| {
                match target {
                    mc_loot::EntityTarget::This => score_holder
                        .as_deref()
                        .and_then(|h| ctx.server.players().scoreboard.score(h, obj))
                        .map(|s| s.value),
                    _ => None,
                }
            };
            let lc = LootContext {
                item_modifiers: Some(&ctx.server.core().item_modifiers),
                predicates: Some(&ctx.server.core().predicates),
                bundle_set_contents: Some(&bundle_fn),
                this_entity: info,
                origin: Some(origin_src_array(origin_src)),
                raining: Some(raining),
                thundering: Some(thundering),
                day_time: Some(day_time),
                entity_score: Some(&score_fn),
                ..Default::default()
            };
            let drops = mc_loot::eval_table_with_tables_and_enchantments(
                resolved.table(),
                &lc,
                Some(&tables),
                &enchantments,
                &mut stream.rng(),
            );
            ctx.server.put_loot_stream(level, stream);
            Ok((drops, None))
        }
        // `dropFishingLoot` (`LootCommand`): the fishing parameter set (`ORIGIN`
        // at the centre of the position, the tool, the optional `this` entity), then `drop` below.
        Source::Fish => {
            let table_raw = a[0].clone();
            let resolved = resolve_table_or_inline(&tables, &table_raw)?;
            let pos = fish_pos(ctx, a, level)?;
            let info = this_entity_info.as_ref();
            let sequence = resolved.random_sequence();
            let bundle_fn = ctx.server.loot_bundle_set_contents_fn();
            let raining = ctx.server.core().weather_rain;
            let thundering = ctx.server.core().weather_thunder;
            let day_time = ctx.server.level(level).world.level_dat.time_of_day;
            let mut stream = ctx.server.take_loot_stream(level, sequence.as_deref());
            let score_holder = source_eid.and_then(|e| score_holder_name(ctx.server, e));
            let score_fn = |target: mc_loot::EntityTarget, obj: &str| {
                match target {
                    mc_loot::EntityTarget::This => score_holder
                        .as_deref()
                        .and_then(|h| ctx.server.players().scoreboard.score(h, obj))
                        .map(|s| s.value),
                    _ => None,
                }
            };
            let lc = LootContext {
                item_modifiers: Some(&ctx.server.core().item_modifiers),
                predicates: Some(&ctx.server.core().predicates),
                bundle_set_contents: Some(&bundle_fn),
                origin: Some(center_array(pos)),
                tool: Some(&tool_stack),
                this_entity: info,
                raining: Some(raining),
                thundering: Some(thundering),
                day_time: Some(day_time),
                entity_score: Some(&score_fn),
                ..Default::default()
            };
            let drops = mc_loot::eval_table_with_tables_and_enchantments(
                resolved.table(),
                &lc,
                Some(&tables),
                &enchantments,
                &mut stream.rng(),
            );
            ctx.server.put_loot_stream(level, stream);
            Ok((drops, None))
        }
        Source::Kill => {
            let victim = crate::resolve_entity(ctx, &a[0])?;
            roll_kill(ctx, victim, this_entity_info, origin_src, &tables, &enchantments)
        }
        Source::Mine => {
            let pos = mine_pos(ctx, a, level)?;
            roll_mine(ctx, pos, level, this_entity_info, &tool_stack, &tables, &enchantments)
        }
    }
}

/// `LootCommand.dropKillLoot` (LootCommand): the victim's own
/// loot table, rolled with the victim as `this`, the command source as the
/// killer, and the magic damage source.
fn roll_kill(
    ctx: &mut CommandCtx,
    victim: i32,
    killer_info: Option<EntityInfo<'static>>,
    origin: (f64, f64, f64),
    tables: &LootTables,
    enchantments: &mc_rules::enchant::Enchantments,
) -> Result<(Vec<ItemStack>, Option<String>), String> {
    let type_name = entity_type_name(ctx.server, victim);
    let table_name = mc_data::entity::EntityType::from_name(&type_name)
        .and_then(|t| t.record().loot_table)
        .map(str::to_string)
        .ok_or_else(|| {
            let name = crate::entity_display_name(ctx.server, victim).to_plain();
            lang_msg("commands.drop.no_loot_table.entity", &[&name])
        })?;
    let table = tables
        .get(&table_name)
        .ok_or_else(|| lang_msg("argument.resource_or_id.no_such_element", &[&table_name, "minecraft:loot_table"]))?;

    // `THIS_ENTITY` is the victim's view (`Entity`): the sheep colour and
    // shearing gate the `entities/sheep` dispatch (`sheep.json`).
    let colour = mob_sheep_colour(ctx.server, victim);
    let components = move |name: &str| -> Option<serde_json::Value> {
        match (name, colour) {
            ("minecraft:sheep/color", Some(c)) => Some(serde_json::Value::String(dye_name(c).to_string())),
            _ => None,
        }
    };
    let victim_info = victim_info(ctx.server, victim, &components);
    let damage = DamageSourceInfo {
        damage_type: Some("minecraft:magic"),
        direct_entity: None,
        source_entity: None,
        is_direct: true,
    };
    let killer = killer_info.as_ref();
    let killer_eid = ctx.source_entity();
    let level = ctx.source_level();
    let sequence = tables.named_random_sequence(&table_name);
    let raining = ctx.server.core().weather_rain;
    let thundering = ctx.server.core().weather_thunder;
    let day_time = ctx.server.level(level).world.level_dat.time_of_day;
    let victim_holder = score_holder_name(ctx.server, victim);
    let killer_holder = killer_eid.and_then(|k| score_holder_name(ctx.server, k));
    let mut stream = ctx.server.take_loot_stream(level, sequence.as_deref());
    let server = &*ctx.server;
    let loot_parts = move |role: mc_loot::EntityRole, name: &str| -> Option<mc_protocol::item::DataComponent> {
        match role {
            mc_loot::EntityRole::This => loot_component(server, victim, name),
            mc_loot::EntityRole::Killer => killer_eid.and_then(|k| loot_component(server, k, name)),
            mc_loot::EntityRole::KillerPlayer | mc_loot::EntityRole::DirectKiller => None,
        }
    };
    let score_fn = |target: mc_loot::EntityTarget, obj: &str| {
        let holder = match target {
            mc_loot::EntityTarget::This => victim_holder.as_deref(),
            mc_loot::EntityTarget::Attacker
            | mc_loot::EntityTarget::DirectAttacker
            | mc_loot::EntityTarget::AttackingPlayer => killer_holder.as_deref(),
            _ => None,
        };
        holder.and_then(|h| server.players().scoreboard.score(h, obj)).map(|s| s.value)
    };
    let lc = LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        entity_components: Some(&loot_parts),
        this_entity: victim_info.as_ref(),
        attacker: killer,
        direct_attacker: killer,
        attacking_player: killer.filter(|k| k.type_name == Some("minecraft:player")),
        damage_source: Some(&damage),
        origin: Some([origin.0, origin.1, origin.2]),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        entity_score: Some(&score_fn),
        ..Default::default()
    };
    let drops = mc_loot::eval_table_with_tables_and_enchantments(
        table,
        &lc,
        Some(tables),
        enchantments,
        &mut stream.rng(),
    );
    ctx.server.put_loot_stream(level, stream);
    Ok((drops, Some(table_name)))
}

/// `LootCommand.dropBlockLoot` (LootCommand): `Block.getDrops`
/// over the block's own table. No harvest gate: the tool is a loot parameter
/// only, so a bare hand still rolls `survives_explosion` (stone → cobblestone).
fn roll_mine(
    ctx: &mut CommandCtx,
    pos: BlockPos,
    level: LevelId,
    this_info: Option<EntityInfo<'static>>,
    tool: &ItemStack,
    tables: &LootTables,
    enchantments: &mc_rules::enchant::Enchantments,
) -> Result<(Vec<ItemStack>, Option<String>), String> {
    let state = ctx.server.get_block(level, pos);
    let path = mc_loot::block_path(state);
    let table_name = format!("minecraft:blocks/{path}");
    let table = tables.get(&table_name).ok_or_else(|| {
        let name = block_display_name(state.block().name());
        lang_msg("commands.drop.no_loot_table.block", &[&name])
    })?;

    let comps = beichen_world::update::block_entity_components(&ctx.server.level(level).world, pos, state);
    let save_be = ctx.server.level(level).world.live_block_entity(pos).map(|be| be.into_owned());
    let getter = move |name: &str| -> Option<mc_protocol::item::DataComponent> {
        if name == mc_loot::ENTITY_SAVE_NBT {
            return save_be.clone().map(|be| mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(be)));
        }
        comps.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
    };
    let sherds = beichen_world::update::sherd_stacks(&ctx.server.level(level).world, pos, state);
    let dynamic = move |name: &str, out: &mut Vec<ItemStack>| {
        if name == "minecraft:sherds" {
            out.extend(sherds.iter().cloned());
        }
    };
    let sequence = tables.named_random_sequence(&table_name);
    let raining = ctx.server.core().weather_rain;
    let thundering = ctx.server.core().weather_thunder;
    let day_time = ctx.server.level(level).world.level_dat.time_of_day;
    let source_holder = ctx.source_entity().and_then(|e| score_holder_name(ctx.server, e));
    let mut stream = ctx.server.take_loot_stream(level, sequence.as_deref());
    let score_fn = |target: mc_loot::EntityTarget, obj: &str| match target {
        mc_loot::EntityTarget::This => source_holder
            .as_deref()
            .and_then(|h| ctx.server.players().scoreboard.score(h, obj))
            .map(|s| s.value),
        _ => None,
    };
    let lc = LootContext {
        item_modifiers: Some(&ctx.server.core().item_modifiers),
        predicates: Some(&ctx.server.core().predicates),
        block_state: Some(state),
        tool: Some(tool),
        this_entity: this_info.as_ref(),
        origin: Some(center_array(pos)),
        block_entity_components: Some(&getter),
        dynamic_drop: Some(&dynamic),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        entity_score: Some(&score_fn),
        ..Default::default()
    };
    let drops = mc_loot::eval_table_with_tables_and_enchantments(
        table,
        &lc,
        Some(tables),
        enchantments,
        &mut stream.rng(),
    );
    ctx.server.put_loot_stream(level, stream);
    Ok((drops, Some(table_name)))
}

enum ResolvedTable<'a> {
    Ref(&'a mc_loot::LootTable),
    Inline(mc_loot::LootTable),
}

impl<'a> ResolvedTable<'a> {
    fn table(&self) -> &mc_loot::LootTable {
        match self {
            Self::Ref(t) => t,
            Self::Inline(t) => t,
        }
    }

    fn random_sequence(&self) -> Option<String> {
        self.table().random_sequence.clone()
    }
}

/// Resolve a `minecraft:loot_table` argument: either a registry identifier
/// (defaulting bare paths to `minecraft:<path>`) or an inline JSON/SNBT table
/// `{pools: [...]}` (`ResourceOrIdArgument.LootTableArgument`).
fn resolve_table_or_inline<'a>(
    tables: &'a LootTables,
    raw: &str,
) -> Result<ResolvedTable<'a>, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let json = match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let compound = mc_nbt::snbt::parse_compound(trimmed)
                    .map_err(|e| lang_msg("argument.resource_or_id.failed_to_parse", &[&e.to_string()]))?;
                mc_nbt::json::nbt_to_json(&mc_nbt::Tag::Compound(compound))
            }
        };
        let parsed = mc_loot::parse_table(&json)
            .map_err(|e| lang_msg("argument.resource_or_id.failed_to_parse", &[&e.to_string()]))?;
        return Ok(ResolvedTable::Inline(parsed));
    }
    let id = if trimmed.contains(':') {
        trimmed.to_string()
    } else {
        format!("minecraft:{trimmed}")
    };
    tables
        .get(&id)
        .map(ResolvedTable::Ref)
        .ok_or_else(|| lang_msg("argument.resource_or_id.no_such_element", &[&id, "minecraft:loot_table"]))
}

fn score_holder_name(server: &dyn CommandHost, eid: i32) -> Option<String> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.identity.name.clone());
    }
    server.entity_of(eid).map(|e| e.uuid.to_string())
}

/// `BlockPosArgument.getLoadedBlockPos` for the fish position (`a[1..4]`).
fn fish_pos(ctx: &CommandCtx, a: &[String], level: LevelId) -> Result<BlockPos, String> {
    let pos = world_cmds::parse_block_pos_at(ctx, &a[1..4], level)?;
    world_cmds::check_loaded_in(ctx, pos, level)?;
    Ok(pos)
}

/// `BlockPosArgument.getLoadedBlockPos` for the mine position (`a[0..3]`).
fn mine_pos(ctx: &CommandCtx, a: &[String], level: LevelId) -> Result<BlockPos, String> {
    let pos = world_cmds::parse_block_pos_at(ctx, &a[0..3], level)?;
    world_cmds::check_loaded_in(ctx, pos, level)?;
    Ok(pos)
}

/// The capture index of the fish/mine tool item.
fn tool_index(shape: Shape) -> usize {
    match shape.source {
        Source::Fish => 4,
        Source::Mine => 3,
        Source::Chest | Source::Kill => 0,
    }
}

/// `LootCommand.getSourceHandItem` (`LootCommand`): the source's `getItemBySlot`
/// for the hand slot. Only a player source is read here (its inventory's selected hotbar slot and offhand); a living mob's
/// equipment is not modelled.
fn hand_item(ctx: &CommandCtx, slot: u8) -> Result<ItemStack, String> {
    let eid = ctx.player.ok_or_else(|| lang_msg("permissions.requires.entity", &[]))?;
    let p = ctx
        .server
        .players().players
        .get(&eid)
        .ok_or_else(|| lang_msg("permissions.requires.entity", &[]))?;
    // `LivingEntity.getItemBySlot(MAINHAND|OFFHAND)`: hotbar selection / slot 45.
    let flat = if slot == 0 { 36 + p.inventory.selected as usize } else { 45 };
    Ok(p.inventory.slots[flat].0.clone().unwrap_or_else(|| ItemStack {
        item: mc_data::item::Item::AIR,
        count: 0,
        patch: Default::default(),
    }))
}

/// `Entity.getType()`'s registry name (`minecraft:player` for a player).
fn entity_type_name(server: &dyn CommandHost, eid: i32) -> String {
    if server.players().players.contains_key(&eid) {
        return "minecraft:player".to_string();
    }
    server.entity_of(eid).map(|e| e.kind.type_name().to_string()).unwrap_or_default()
}

/// `SheepEntity.getColor()` for a store mob (`None` for anything else).
fn mob_sheep_colour(server: &dyn CommandHost, eid: i32) -> Option<u8> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(mob)) => match mob.variant {
            beichen_player::entity::living::MobVariant::Sheep { color, .. } => Some(color),
            _ => None,
        },
        _ => None,
    }
}

/// `EntityInfo` for the victim (`LootContext` `this`): type, living, position,
/// sheared and the components the tables gate on.
fn victim_info<'a>(
    server: &dyn CommandHost,
    eid: i32,
    components: &'a dyn Fn(&str) -> Option<serde_json::Value>,
) -> Option<EntityInfo<'a>> {
    if server.players().players.contains_key(&eid) {
        let base = server.player_entity_info(eid)?;
        return Some(EntityInfo { components: Some(components), ..base });
    }
    let base = server.any_entity_info(eid)?;
    Some(EntityInfo { components: Some(components), ..base })
}

/// `DyeColor.getId()` → registry name (`sheep/color` component codec).
fn dye_name(id: u8) -> &'static str {
    const NAMES: [&str; 16] = [
        "white",
        "orange",
        "magenta",
        "light_blue",
        "yellow",
        "lime",
        "pink",
        "gray",
        "light_gray",
        "cyan",
        "purple",
        "blue",
        "brown",
        "green",
        "red",
        "black",
    ];
    NAMES[(id & 15) as usize]
}

/// `LootCommand.callback` (LootCommand).
fn reply(used: &[ItemStack], table: Option<&str>) -> String {
    if used.len() == 1 {
        let stack = &used[0];
        let name = item_cmds::item_display_name(stack).to_plain();
        return match table {
            Some(t) => lang_msg(
                "commands.drop.success.single_with_table",
                &[&stack.count.to_string(), &name, t],
            ),
            None => lang_msg("commands.drop.success.single", &[&stack.count.to_string(), &name]),
        };
    }
    match table {
        Some(t) => lang_msg("commands.drop.success.multiple_with_table", &[&used.len().to_string(), t]),
        None => lang_msg("commands.drop.success.multiple", &[&used.len().to_string()]),
    }
}

/// `block.<id>` display name (`Block.getName()`, the translatable descriptor).
fn block_display_name(name: &str) -> String {
    Text::translatable(format!("block.{}", name.replacen(':', ".", 1))).to_plain()
}

fn origin_src_array(p: (f64, f64, f64)) -> [f64; 3] {
    [p.0, p.1, p.2]
}

fn center_array(p: impl Into<CentreOf>) -> [f64; 3] {
    let c = p.into().0;
    [c.x, c.y, c.z]
}

/// `Vec3.atCenterOf(pos)`.
struct CentreOf(Vec3);

impl From<BlockPos> for CentreOf {
    fn from(p: BlockPos) -> Self {
        CentreOf(Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5))
    }
}

impl From<(f64, f64, f64)> for CentreOf {
    fn from(p: (f64, f64, f64)) -> Self {
        CentreOf(Vec3::new(p.0, p.1, p.2))
    }
}

/// Deliver `drops` to the target (LootCommand). Returns the
/// `usedItems` list the reply counts.
fn deliver(ctx: &mut CommandCtx, shape: Shape, tgt: &[String], level: LevelId, drops: &[ItemStack]) -> Result<Vec<ItemStack>, String> {
    let mut used: Vec<ItemStack> = Vec::new();
    match shape.target {
        Target::Spawn => {
            let (x, y, z) = crate::vec3_at(ctx, 0, true)?;
            for drop in drops {
                drop_in_world(ctx.server, level, Vec3::new(x, y, z), drop.clone());
                used.push(drop.clone());
            }
        }
        // `playerGive` (`LootCommand`): each drop goes to each player's inventory in
        // turn, and a drop counts as used when `Inventory.add` took any of it.
        Target::Give => {
            let players = crate::resolve_entity_list(ctx, &tgt[0])?;
            let players: Vec<i32> = players.into_iter().filter(|e| ctx.server.players().players.contains_key(e)).collect();
            for drop in drops {
                for &pid in &players {
                    let Some(p) = ctx.server.players_mut().players.get_mut(&pid) else { continue };
                    // `Inventory.add(copy)` returns whether anything went in.
                    let before = drop.count;
                    let left = p.inventory.add(drop.clone()).map_or(0, |l| l.count);
                    if left < before {
                        used.push(drop.clone());
                    }
                }
            }
            for &pid in &players {
                ctx.server.broadcast_current_menu(pid);
            }
        }
        // `blockDistribute` (`LootCommand`): each drop is offered to the container
        // in order, and a drop the container took is used.
        Target::Insert => {
            let pos = pos_at_tokens(ctx, tgt, level)?;
            let kind = container_or_err(ctx, pos, level)?;
            // `blockDistribute` only touches the container through `distributeToContainer`'s `getItem`
            // (LootCommand), so an empty drop list leaves a pending table alone.
            if !drops.is_empty() {
                item_cmds::roll_container_loot(ctx.server, level, pos, kind);
            }
            let mut slots = item_cmds::read_container(ctx.server, level, pos, kind);
            for drop in drops {
                let mut stack = drop.clone();
                let mut changed = vec![false; kind.size()];
                if distribute(kind, &mut slots, &mut stack, &mut changed) {
                    used.push(drop.clone());
                    // Vanilla grows the stacks in place and then calls `container.setChanged()` once for the
                    // drop (LootCommand), so the write is quiet and the notification follows.
                    item_cmds::write_container(ctx.server, level, pos, kind, &slots, &changed, false);
                    item_cmds::notify_container(ctx.server, level, pos, kind);
                }
            }
        }
        Target::ReplaceEntity { count } => {
            let targets = crate::resolve_entity_list(ctx, &tgt[0])?;
            let start = item_cmds::slot_id(&tgt[1])?;
            let n = if count { parse_count(&tgt[2])? } else { drops.len() as i32 };
            for eid in targets {
                // `setSlots` (`LootCommand`) asks `Entity.getSlot(start + i)` for every `i < count`;
                // a slot the entity does not have returns null and writes nothing. Walk only the id ranges this
                // port's `getSlot` can answer for each entity kind, so an op-supplied `i32::MAX` cannot spin the
                // tick thread through two billion null lookups.
                let vehicle_range;
                let ranges: &[(i32, i32)] = if ctx.server.players().players.contains_key(&eid) {
                    &PLAYER_SLOT_RANGES
                } else if let Some(items) = item_cmds::vehicle_items(&*ctx.server, eid) {
                    vehicle_range = [(0, items.len() as i32 - 1)];
                    if n > 0 && start < items.len() as i32 && i64::from(start) + i64::from(n) > 0 {
                        ctx.server.unpack_vehicle_loot_table(eid);
                    }
                    &vehicle_range
                } else {
                    &MOB_SLOT_RANGES
                };
                for &(lo, hi) in ranges {
                    let first = (lo as i64 - start as i64).max(0);
                    let last = (hi as i64 - start as i64).min(n as i64 - 1);
                    for i in first..=last {
                        let item = drops.get(i as usize).cloned().unwrap_or_else(|| EMPTY_STACK);
                        if set_entity_slot(ctx.server, eid, start + i as i32, &item) {
                            used.push(item);
                        }
                    }
                }
                if ctx.server.players().players.contains_key(&eid) {
                    item_cmds::broadcast_menu_changes(ctx.server, eid);
                }
            }
        }
        Target::ReplaceBlock { count } => {
            let pos = pos_at_tokens(ctx, tgt, level)?;
            let start = item_cmds::slot_id(&tgt[3])?;
            let kind = container_or_err(ctx, pos, level)?;
            let size = kind.size() as i32;
            if start < 0 || start >= size {
                return Err(item_cmds::no_such_slot(start, false));
            }
            let n = if count { parse_count(&tgt[4])? } else { drops.len() as i32 };
            // `blockReplace` reads only through `canPlaceItem`/`setItem` (LootCommand); with no
            // slot selected a pending table is left alone.
            if n > 0 {
                item_cmds::roll_container_loot(ctx.server, level, pos, kind);
            }
            let mut slots = item_cmds::read_container(ctx.server, level, pos, kind);
            let mut changed = vec![false; kind.size()];
            for i in 0..n {
                let slot = start + i;
                // `Container.setItem` past the end would throw in vanilla; stop here.
                if slot >= size {
                    break;
                }
                let item = drops.get(i as usize).cloned().unwrap_or_else(|| EMPTY_STACK);
                if can_place(kind, &slots, slot as usize, &item) {
                    slots[slot as usize] = item.clone();
                    changed[slot as usize] = true;
                    used.push(item);
                }
            }
            // One `setChanged` per accepted slot, as `blockReplace`'s `setItem` calls do.
            item_cmds::write_container(ctx.server, level, pos, kind, &slots, &changed, true);
        }
    }
    Ok(used)
}

fn parse_count(raw: &str) -> Result<i32, String> {
    raw.parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[raw]))
}

/// `BlockPosArgument.getLoadedBlockPos` for the target position in `tgt[0..3]`.
fn pos_at_tokens(ctx: &CommandCtx, tgt: &[String], level: LevelId) -> Result<BlockPos, String> {
    let pos = world_cmds::parse_block_pos_at(ctx, &tgt[0..3], level)?;
    world_cmds::check_loaded_in(ctx, pos, level)?;
    Ok(pos)
}

/// `ItemCommands.getContainer` (`ERROR_TARGET_NOT_A_CONTAINER`).
fn container_or_err(ctx: &CommandCtx, pos: BlockPos, level: LevelId) -> Result<BlockContainer, String> {
    item_cmds::block_container(ctx.server, level, pos).ok_or_else(|| item_cmds::not_a_container(pos, false))
}

/// `Container.canPlaceItem(slot, stack)` (Furnace: AbstractFurnaceBlockEntity;
/// brewing stand: BrewingStandBlockEntity; others: default `true`).
fn can_place(kind: BlockContainer, slots: &[ItemStack], slot: usize, stack: &ItemStack) -> bool {
    match kind {
        BlockContainer::Furnace => {
            if slot == 2 {
                return false;
            }
            if slot != 1 {
                return true;
            }
            let fuel = slots[1].clone();
            beichen_menu::cooking::fuel_values().is_fuel(stack)
                || (stack.item.name() == "minecraft:bucket" && fuel.item.name() != "minecraft:bucket")
        }
        BlockContainer::Brewing => {
            if slot == 3 {
                return beichen_menu::brewing::VANILLA.is_ingredient(stack);
            }
            if slot == 4 {
                return beichen_menu::brewing::fuel_may_place_item(stack);
            }
            let name = stack.item.name();
            (name == "minecraft:potion"
                || name == "minecraft:splash_potion"
                || name == "minecraft:lingering_potion"
                || name == "minecraft:glass_bottle")
                && slots[slot].is_empty()
        }
        BlockContainer::Chest | BlockContainer::Barrel | BlockContainer::Shulker | BlockContainer::Items(_) => true,
        // `ListBackedContainer.canPlaceItem` (`ListBackedContainer`): `acceptsItemType` (a shelf takes
        // anything) and an empty slot or one below the incoming stack's own cap
        // (`Container.getMaxStackSize(ItemStack)`, `Container`), so a full shelf slot refuses.
        BlockContainer::Shelf => slots[slot].is_empty() || slots[slot].count < beichen_world::list_container::stack_max_stack_size(stack),
        // `ContainerSingleItem` keeps `Container.canPlaceItem`'s default (any stack, one slot).
        BlockContainer::Pot => true,
        // `ChiseledBookShelfBlockEntity`'s `acceptsItemType` (`#minecraft:bookshelf_books`) with its
        // one-book cap (`getMaxStackSize`), and `JukeboxBlockEntity.canPlaceItem`:
        // a playable record into the empty slot.
        BlockContainer::Bookshelf => slots[slot].is_empty() && mc_data::tags::item_contains("bookshelf_books", stack.item.0),
        BlockContainer::Jukebox => slots[slot].is_empty() && beichen_world::jukebox::song_of_item(stack.item).is_some(),
    }
}

/// `LootCommand.distributeToContainer` (`LootCommand`): fill the accepting slots that
/// hold the same item (`canMergeItems`), or set the first empty accepting slot and stop. A slot that can merge counts as
/// changed even when it takes nothing, as vanilla's `changed = true` does. `changed[slot]` records every slot this
/// drop wrote, which is what `/loot insert block` hands to the `setItem` pass. Returns whether anything changed.
fn distribute(kind: BlockContainer, slots: &mut [ItemStack], stack: &mut ItemStack, changed: &mut [bool]) -> bool {
    let mut any = false;
    for slot in 0..slots.len() {
        if stack.is_empty() {
            break;
        }
        if !can_place(kind, slots, slot, stack) {
            continue;
        }
        if slots[slot].is_empty() {
            slots[slot] = stack.clone();
            stack.count = 0;
            changed[slot] = true;
            return true;
        }
        if can_merge(&slots[slot], stack) {
            let space = beichen_menu::max_stack_size(&slots[slot]) - slots[slot].count;
            let moved = space.min(stack.count);
            stack.count -= moved;
            slots[slot].count += moved;
            changed[slot] = true;
            any = true;
        }
    }
    any
}

/// `LootCommand.canMergeItems` (`LootCommand`).
fn can_merge(a: &ItemStack, b: &ItemStack) -> bool {
    a.count <= beichen_menu::max_stack_size(a) && beichen_menu::same_item_same_components(a, b)
}

/// `ItemEntity` through `Entity.getSlot` (LootCommand.setSlots,
/// LootCommand): players use their inventory/equipment slots,
/// mobs their equipment (`LivingEntity.getEquipmentSlot`,
/// LivingEntity), and container vehicles their inventory after loot unpacking.
pub(crate) fn set_entity_slot(server: &mut dyn CommandHost, eid: i32, slot: i32, item: &ItemStack) -> bool {
    if server.players().players.contains_key(&eid) {
        return item_cmds::entity_slot_set(server, eid, slot, item);
    }
    if (0..54).contains(&slot) {
        use beichen_player::entity::store::EntData;
        let items = match server.entity_of_mut(eid).map(|e| &mut e.data) {
            Some(EntData::Minecart(cart)) => &mut cart.items,
            Some(EntData::Boat(boat)) => &mut boat.items,
            _ => return false,
        };
        let Some(dest) = items.get_mut(slot as usize) else { return false };
        dest.clone_from(item);
        return true;
    }
    // `AbstractVillager.getSlot` (`AbstractVillager`): slots
    // 300-307 write through `SimpleContainer.setItem`, which accepts any
    // stack and clamps it to `limitSize(getMaxStackSize(stack))` — no
    // equipment-type gate (`mob.inventory.N`, `SlotRanges`).
    if (300..308).contains(&slot) {
        let idx = (slot - 300) as usize;
        let Some(beichen_player::entity::store::EntData::Mob(mob)) =
            server.entity_of_mut(eid).map(|e| &mut e.data)
        else {
            return false;
        };
        return match &mut mob.variant {
            beichen_player::entity::living::MobVariant::Villager { inventory, .. }
            | beichen_player::entity::living::MobVariant::WanderingTrader { inventory, .. } => {
                use beichen_world::list_container::ListBackedContainer as _;
                inventory.set_item(idx, item.clone());
                true
            }
            _ => false,
        };
    }
    let index = match slot {
        98 => 0,  // MAINHAND
        99 => 1,  // OFFHAND
        100 => 2, // FEET
        101 => 3, // LEGS
        102 => 4, // CHEST
        103 => 5, // HEAD
        105 => 6, // BODY
        106 => 7, // SADDLE
        _ => return false,
    };
    // `createEquipmentSlotAccess`: only head and hands take any stack; the
    // rest need `getEquipmentSlotForItem(stack) == slot`.
    let restrictive = !matches!(index, 0 | 1 | 5);
    if restrictive && !item.is_empty() {
        let wanted = match index {
            2 => mc_protocol::item::EquipmentSlot::Feet,
            3 => mc_protocol::item::EquipmentSlot::Legs,
            4 => mc_protocol::item::EquipmentSlot::Chest,
            6 => mc_protocol::item::EquipmentSlot::Body,
            _ => mc_protocol::item::EquipmentSlot::Saddle,
        };
        let have = beichen_menu::equippable_slot_of(item).unwrap_or(mc_protocol::item::EquipmentSlot::MainHand);
        if have != wanted {
            return false;
        }
    }
    let Some(beichen_player::entity::store::EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) else {
        return false;
    };
    mob.living.equipment[index] = item.clone();
    server.broadcast_mob_equipment(eid);
    true
}

/// `dropInWorld` (LootCommand): `new ItemEntity(level, x, y, z,
/// stack)` then `setDefaultPickUpDelay()`. The constructor's motion comes
/// from the item's own stream, after its yaw roll (ItemEntity).
fn drop_in_world(server: &mut dyn CommandHost, level: LevelId, pos: Vec3, stack: ItemStack) {
    if stack.is_empty() {
        return;
    }
    server.spawn_dropped_item(level, pos, stack);
}

/// The component `copy_name`/`copy_custom_data` read from entity `eid` (`EntityComponentSource`): a mob's
/// custom name and its save NBT (`Entity.saveWithoutId`, without `id`). Players answer nothing: this port
/// models neither their save NBT nor a profile source for loot.
fn loot_component(server: &dyn CommandHost, eid: i32, name: &str) -> Option<mc_protocol::item::DataComponent> {
    use mc_protocol::item::DataComponent;
    if server.players().players.contains_key(&eid) {
        return None;
    }
    let entity = server.entity_of(eid)?;
    if name == "minecraft:custom_name" {
        return entity.custom_name.clone().map(|text| DataComponent::Component(text));
    }
    if name == mc_loot::ENTITY_SAVE_NBT {
        let mut save = beichen_player::entity::nbt::entity_to_nbt(entity);
        save.remove("id");
        return Some(DataComponent::Nbt(mc_nbt::Tag::Compound(save)));
    }
    None
}
