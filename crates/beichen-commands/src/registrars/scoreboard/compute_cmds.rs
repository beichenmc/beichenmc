//! `/compute` (`ComputeCommand`) and its `LootContextSources` sources
//! (`LootContextSources`): `default`, `block <computePos>`, `entity <computeTarget>`.
//! `float` / `integer` evaluate a `minecraft:context_float_provider` / `context_int_provider`
//! over the source's loot context.

use mc_data::block::BlockState;
use mc_loot::{context_float_value, context_int_value, EntityInfo, LootContext, NumberProvider, ENTITY_SAVE_NBT};
use mc_protocol::item::DataComponent;
use mc_protocol::text::Text;
use mc_protocol::Identifier;

use crate::selectors::EntitySelector;
use crate::world_cmds::{check_loaded, parse_block_pos};
use crate::{float_at, java_float, lang_msg, player_arg, player_cmds::send_feedback, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `ComputeCommand` `requires(Commands.hasPermission(Commands.LEVEL_GAMEMASTERS))`.
const OP: u8 = 2;

/// Which `LootContextSources` source a leaf was registered under. `at` is the argument index of the
/// source's accessor (`/compute` starts at 0; `data modify … compute` follows its own path arguments).
#[derive(Clone, Copy)]
pub(crate) enum Source {
    /// `COMMAND_COMPUTE_DEFAULT` (LootContextSources): `THIS_ENTITY` and `ORIGIN` only.
    Default,
    /// `block <computePos>` (LootContextSources): `BLOCK_STATE`, optional `BLOCK_ENTITY`.
    Block { at: usize },
    /// `entity <computeTarget>` (LootContextSources): `TARGET_ENTITY`.
    Entity { at: usize },
}

impl Source {
    /// The `minecraft:context_key_set` entry the provider argument carries.
    fn context_key_set(self) -> &'static str {
        match self {
            Source::Default => "minecraft:command_compute_default",
            Source::Block { .. } => "minecraft:command_compute_position",
            Source::Entity { .. } => "minecraft:command_compute_entity",
        }
    }
}

/// A `float` / `integer` leaf: its source and the argument index of its provider.
#[derive(Clone, Copy)]
struct Leaf {
    source: Source,
    base: usize,
}

pub fn register(d: &mut Dispatcher) {
    let compute = d.literal("compute");
    d.require(compute, OP);

    let default = d.child(compute, NodeKind::Literal("default".into()), OP);
    register_leaves(d, default, Leaf { source: Source::Default, base: 0 });

    let block = d.child(compute, NodeKind::Literal("block".into()), OP);
    let pos = d.child(block, arg("computePos", ArgumentKind::BlockPos), OP);
    // A block position takes three tokens, so the provider follows at index 3.
    register_leaves(d, pos, Leaf { source: Source::Block { at: 0 }, base: 3 });

    let entity = d.child(compute, NodeKind::Literal("entity".into()), OP);
    let target = d.child(
        entity,
        arg("computeTarget", ArgumentKind::Entity { single: true, players_only: false }),
        OP,
    );
    register_leaves(d, target, Leaf { source: Source::Entity { at: 0 }, base: 1 });
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

/// `float <provider> [scale]` and `integer <provider>` under one source
/// (`ComputeCommand` `addContextSources` / `computeAsFloat` / `computeAsInt`).
fn register_leaves(d: &mut Dispatcher, parent: usize, leaf: Leaf) {
    let context = leaf.source.context_key_set();
    let float = d.child(parent, NodeKind::Literal("float".into()), OP);
    let provider = d.child(float, arg("provider", ArgumentKind::ContextFloatProvider), OP);
    d.wire_context(provider, "minecraft:context_float_provider", context);
    d.on(provider, OP, move |ctx| compute_float(ctx, leaf, None));
    // `FloatArgumentType.floatArg()` is unbounded, and the default scale is 1.0F.
    let scale = d.child(provider, arg("scale", ArgumentKind::Float), OP);
    d.on(scale, OP, move |ctx| compute_float(ctx, leaf, Some(leaf.base + 1)));

    let integer = d.child(parent, NodeKind::Literal("integer".into()), OP);
    let provider = d.child(integer, arg("provider", ArgumentKind::ContextIntProvider), OP);
    d.wire_context(provider, "minecraft:context_int_provider", context);
    d.on(provider, OP, move |ctx| compute_int(ctx, leaf));
}

/// `ComputeCommand.computeAsFloat` (ComputeCommand): `getFloatUnsafe`, the finite check,
/// then `Mth.floor(original * scale)`.
fn compute_float(ctx: &mut CommandCtx, leaf: Leaf, scale_at: Option<usize>) -> Result<(), String> {
    let scale = match scale_at {
        Some(at) => float_at(ctx, at, f32::MIN)?,
        None => 1.0,
    };
    let (named, provider) = provider_arg(ctx, leaf.base, true)?;
    let parts = parts_for(ctx, leaf.source)?;
    let mut rng = ctx.server.game_rng();
    let original = context_float_value(&provider, &parts.context(), &mut rng);
    if !original.is_finite() {
        return Err(invalid_value(named.as_deref(), &java_special(original)));
    }
    let result = (original * scale).floor() as i32;
    ctx.result = Some((true, result));
    // `result == original` prints the exact form; otherwise the rounded form.
    if result as f32 == original {
        print_exact(ctx, named.as_deref(), result);
    } else {
        print_rounded(ctx, named.as_deref(), original, result);
    }
    Ok(())
}

/// `ComputeCommand.computeAsInt`: `getIntUnsafe`, always the exact form.
///
/// Vanilla's int providers can throw `ArithmeticException` (`ContextIntProvider.floatToIntSafe`,
/// `longToIntSafe`) for non-finite or out-of-range values. `mc_loot` evaluates to `i32` without
/// that failure mode, so this path has no invalid-value branch.
fn compute_int(ctx: &mut CommandCtx, leaf: Leaf) -> Result<(), String> {
    let (named, provider) = provider_arg(ctx, leaf.base, false)?;
    let parts = parts_for(ctx, leaf.source)?;
    let mut rng = ctx.server.game_rng();
    let result = context_int_value(&provider, &parts.context(), &mut rng);
    ctx.result = Some((true, result));
    print_exact(ctx, named.as_deref(), result);
    Ok(())
}

/// `data modify … compute` (`DataCommands`): the same `LootContextSources` leaf as `/compute`,
/// evaluated to a `FloatTag` or an `IntTag` with no scale and no feedback. `provider_at` is the argument
/// index of the provider; `source` carries the accessor's index.
pub(crate) fn data_compute_tag(
    ctx: &mut CommandCtx,
    source: Source,
    float: bool,
    provider_at: usize,
) -> Result<mc_nbt::Tag, String> {
    let (_, provider) = provider_arg(ctx, provider_at, float)?;
    let parts = parts_for(ctx, source)?;
    let mut rng = ctx.server.game_rng();
    if float {
        Ok(mc_nbt::Tag::Float(context_float_value(&provider, &parts.context(), &mut rng)))
    } else {
        Ok(mc_nbt::Tag::Int(context_int_value(&provider, &parts.context(), &mut rng)))
    }
}

/// The owned pieces of a `/compute` loot context, borrowed into a [`LootContext`] by
/// [`Parts::context`]. `ContextDecorator.createParams` (LootContextSources) adds
/// `THIS_ENTITY` and `ORIGIN` for every source.
struct Parts {
    this_info: Option<EntityInfo<'static>>,
    target_info: Option<EntityInfo<'static>>,
    block_state: Option<BlockState>,
    block_entity: Option<Box<dyn Fn(&str) -> Option<DataComponent>>>,
    origin: [f64; 3],
}

impl Parts {
    fn context(&self) -> LootContext<'_> {
        LootContext {
            block_state: self.block_state,
            this_entity: self.this_info.as_ref(),
            target_entity: self.target_info.as_ref(),
            origin: Some(self.origin),
            block_entity_components: self.block_entity.as_deref(),
            ..Default::default()
        }
    }
}

fn parts_for(ctx: &CommandCtx, source: Source) -> Result<Parts, String> {
    let (x, y, z) = ctx.source_position();
    let origin = [x, y, z];
    let this_info = ctx.source_entity().and_then(|eid| ctx.server.any_entity_info(eid));
    let mut target_info = None;
    let mut block_state = None;
    let mut block_entity: Option<Box<dyn Fn(&str) -> Option<DataComponent>>> = None;
    match source {
        Source::Default => {}
        Source::Block { at } => {
            // `BlockPosArgument.getLoadedBlockPos` (the position is the three tokens at `at`).
            let pos = parse_block_pos(ctx, &ctx.parsed.args[at..at + 3])?;
            check_loaded(ctx, pos)?;
            let level = ctx.source_level();
            let state = ctx.server.get_block(level, pos);
            let world = &ctx.server.level(level).world;
            let comps = beichen_world::update::block_entity_components(world, pos, state);
            // `level.getBlockEntity(pos)` → `BLOCK_ENTITY`, optional.
            if let Some(be) = world.live_block_entity(pos).map(|be| be.into_owned()) {
                block_entity = Some(Box::new(move |name: &str| {
                    if name == ENTITY_SAVE_NBT {
                        return Some(DataComponent::Nbt(mc_nbt::Tag::Compound(be.clone())));
                    }
                    comps.iter().find(|(n, _)| n.as_str() == name).map(|(_, c)| c.clone())
                }));
            }
            block_state = Some(state);
        }
        Source::Entity { at } => {
            // `EntityArgument.getEntity` (single target).
            let eid = one_entity(ctx, &ctx.parsed.args[at])?;
            target_info = Some(
                ctx.server.any_entity_info(eid)
                    .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]))?,
            );
        }
    }
    Ok(Parts { this_info, target_info, block_state, block_entity, origin })
}

/// `EntityArgument.getEntity`: one entity from a selector, else the bare argument as
/// `EntitySelectorParser.parseNameOrUUID` reads it: a UUID first, which names any
/// loaded entity (`NO_ENTITIES_FOUND` when none carries it), and only then a player name.
pub(crate) fn one_entity(ctx: &CommandCtx, raw: &str) -> Result<i32, String> {
    if EntitySelector::is_selector(raw) {
        let ids: Vec<i32> = EntitySelector::parse(raw)?.resolve(ctx)?.iter().map(|e| e.id).collect();
        return match ids.as_slice() {
            [] => Err(lang_msg("argument.entity.notfound.entity", &[])),
            [one] => Ok(*one),
            _ => Err(lang_msg("argument.entity.toomany", &[])),
        };
    }
    if let Some(uuid) = crate::parse_uuid(raw) {
        return ctx
            .server
            .find_entity_by_uuid(uuid)
            .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]));
    }
    player_arg(ctx, raw).ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))
}

/// `ResourceOrIdArgument.floatProvider` / `intProvider` (ResourceOrIdArgument).
/// An Identifier-shaped token is a registry id and takes precedence over SNBT. The registry
/// lookup is `ResourceOrIdArgument.ReferenceResult`. Anything else is an inline SNBT value.
/// Returns the registry id (`Some`) for `named` output, or `None` for inline values.
fn provider_arg(ctx: &CommandCtx, at: usize, float: bool) -> Result<(Option<String>, NumberProvider), String> {
    let raw = ctx.parsed.args[at].as_str();
    let registry = if float { "minecraft:context_float_provider" } else { "minecraft:context_int_provider" };
    if raw.parse::<Identifier>().is_ok() {
        let full = if raw.contains(':') { raw.to_string() } else { format!("minecraft:{raw}") };
        let json = mc_loot::context_provider_json(float, &full)
            .ok_or_else(|| lang_msg("argument.resource_or_id.no_such_element", &[&full, registry]))?;
        let provider = mc_loot::parse_context_provider(&json).map_err(failed_to_parse)?;
        return Ok((Some(full), provider));
    }
    let tag = mc_nbt::snbt::parse(raw).map_err(failed_to_parse)?;
    let provider = mc_loot::parse_context_provider(&mc_nbt::nbt_to_json(&tag)).map_err(failed_to_parse)?;
    Ok((None, provider))
}

fn failed_to_parse(e: impl std::fmt::Display) -> String {
    lang_msg("argument.resource_or_id.failed_to_parse", &[&e.to_string()])
}

/// `printExactOutput` (ComputeCommand).
fn print_exact(ctx: &mut CommandCtx, named: Option<&str>, result: i32) {
    let text = match named {
        Some(id) => Text::translatable_with(
            "command.compute.result.named.exact",
            vec![Text::literal(id), Text::literal(result.to_string())],
        ),
        None => Text::translatable_with("command.compute.result.unnamed.exact", vec![Text::literal(result.to_string())]),
    };
    send_feedback(ctx, text);
}

/// `printRoundedOutput` (ComputeCommand): the original value and the floored result.
fn print_rounded(ctx: &mut CommandCtx, named: Option<&str>, original: f32, result: i32) {
    let original = java_float(original);
    let result = result.to_string();
    let text = match named {
        Some(id) => Text::translatable_with(
            "command.compute.result.named.rounded",
            vec![Text::literal(id), Text::literal(original), Text::literal(result)],
        ),
        None => Text::translatable_with(
            "command.compute.result.unnamed.rounded",
            vec![Text::literal(original), Text::literal(result)],
        ),
    };
    send_feedback(ctx, text);
}

/// `printInvalidOutput` error path (thrown as a `CommandSyntaxException` in vanilla).
fn invalid_value(named: Option<&str>, value: &str) -> String {
    match named {
        Some(id) => lang_msg("command.compute.result.named.invalid", &[id, value]),
        None => lang_msg("command.compute.result.unnamed.invalid", &[value]),
    }
}

/// `Float.toString` for a non-finite value: `NaN`, `Infinity`, or `-Infinity`.
fn java_special(value: f32) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value > 0.0 {
        "Infinity".into()
    } else {
        "-Infinity".into()
    }
}
