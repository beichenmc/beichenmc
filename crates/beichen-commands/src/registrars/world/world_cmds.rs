//! `/setblock` and `/fill` — vanilla `SetBlockCommand`/`FillCommand`
//! subset (SetBlockCommand, FillCommand):
//! - `~`-relative + absolute coords (floored doubles), source position =
//!   player pos or `Vec3.ZERO` for console/RCON
//!   (`MinecraftServer.createCommandSourceStack` — console `~` is 0,0,0)
//! - block state syntax `name[prop=v,…]` (`BlockStateParser` subset —
//!   missing properties take defaults via `state_from_name_and_props`)
//! - setblock modes: replace (default) / destroy / keep
//! - fill modes: replace (default) / destroy / keep / hollow / outline,
//!   `GameRules.MAX_BLOCK_MODIFICATIONS` = 32768 limit
//! - writes use flags `UPDATE_CLIENTS|UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS`
//!   (vanilla `block.place(level, pos, 2 | 256)` non-strict), then
//!   `updateNeighboursOnBlockSet` per position after the fill loop.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use mc_protocol::text::Text;
use crate::host::ChunkLoadFailed;
use beichen_world::update::flags;

/// `Coordinates.getBlockPos` — one coordinate token: `~[offset]` relative
/// to `base`, else absolute double; result floored to int.
fn parse_coord(tok: &str, base: f64) -> Result<i32, String> {
    let v = match tok.strip_prefix('~') {
        Some(off) => {
            let o = if off.is_empty() {
                0.0
            } else {
                off.parse::<f64>()
                    .map_err(|_| format!("Invalid coordinate '{tok}'"))?
            };
            base + o
        }
        None => tok
            .parse::<f64>()
            .map_err(|_| format!("Invalid coordinate '{tok}'"))?,
    };
    if !v.is_finite() {
        return Err(format!("Invalid coordinate '{tok}'"));
    }
    Ok(v.floor() as i32)
}

pub(crate) fn parse_block_pos(ctx: &CommandCtx, args: &[String]) -> Result<BlockPos, String> {
    // Source position: executor feet (scaled by any `/execute in` level
    // change), or (0,0,0) for console/RCON (`CommandSourceStack` default).
    // `BlockPosArgument.getBlockPos` is `Coordinates.getBlockPos` = `BlockPos.containing(getPosition(source))`;
    // a local `^` triple starts at the source's anchor point (`LocalCoordinates.getPosition`,
    // `LocalCoordinates`).
    if args[0].starts_with('^') {
        let toks = [args[0].as_str(), args[1].as_str(), args[2].as_str()];
        let (x, y, z) = crate::resolve_vec3(&toks, ctx.anchor_position(), ctx.source_rotation(), false)?;
        return Ok(BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32));
    }
    let (x, y, z) = ctx.source_position();
    Ok(BlockPos::new(
        parse_coord(&args[0], x)?,
        parse_coord(&args[1], y)?,
        parse_coord(&args[2], z)?,
    ))
}

/// `BlockPosArgument.getLoadedBlockPos(context, level, name)` — the same
/// coordinates but resolved against another level's source position: vanilla
/// keeps one `CommandSourceStack` and swaps its level for the dimensions it
/// takes as arguments (`CloneCommands` reads the position through
/// `getLoadedBlockPos(c, level, …)`, which floors the *source's* coordinates
/// — the relative base is always the command source's position).
pub(crate) fn parse_block_pos_at(
    ctx: &CommandCtx,
    args: &[String],
    _level: beichen_state::level::LevelId,
) -> Result<BlockPos, String> {
    parse_block_pos(ctx, args)
}

pub use beichen_state::block_state_parse::{
    BlockInput, parse_block_input, parse_block_state,
};

/// `BlockPosArgument.getLoadedBlockPos` (`BlockPosArgument`):
/// the position's chunk must be resident (vanilla `LevelReader.hasChunkAt` — residency, never a load),
/// or `argument.pos.unloaded` is thrown before the out-of-world check. A loaded position outside the
/// build height or the ±30,000,000 horizontal bounds is `argument.pos.outofworld`
/// (`Level.isInWorldBounds` = `isInsideBuildHeight && isInWorldBoundsHorizontal`, `Level`).
pub(crate) fn check_loaded(ctx: &CommandCtx, pos: BlockPos) -> Result<(), String> {
    check_loaded_in(ctx, pos, ctx.source_level())
}

/// [`check_loaded`] on a named level (`BlockPosArgument.getLoadedBlockPos(context, level, name)`).
pub(crate) fn check_loaded_in(ctx: &CommandCtx, pos: BlockPos, level: beichen_state::level::LevelId) -> Result<(), String> {
    let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    if ctx.server.level(level).world.chunk(cp).is_none() {
        return Err(crate::lang_msg("argument.pos.unloaded", &[]));
    }
    let spec = &ctx.server.level(level).spec;
    // `getMaxY()` is inclusive (`LevelHeightAccessor`); `spec.max_y` is the exclusive ceiling.
    if pos.y < spec.min_y
        || pos.y > spec.max_y - 1
        || pos.x < -30_000_000
        || pos.z < -30_000_000
        || pos.x >= 30_000_000
        || pos.z >= 30_000_000
    {
        return Err(crate::lang_msg("argument.pos.outofworld", &[]));
    }
    Ok(())
}

/// The chunk columns a `[min,max]` rectangle spans: used to preload every chunk a command writes through,
/// mirroring the blocking `getChunk` of vanilla's block reads.
pub(crate) fn chunks_in_span(min: BlockPos, max: BlockPos) -> Vec<ChunkPos> {
    let (cx0, cz0) = (min.x >> 4, min.z >> 4);
    let (cx1, cz1) = (max.x >> 4, max.z >> 4);
    let mut out = Vec::new();
    for x in cx0..=cx1 {
        for z in cz0..=cz1 {
            out.push(ChunkPos::new(x, z));
        }
    }
    out
}

/// The reply to a command whose chunk did not load (`ChunkLoadFailed`). Vanilla has no such message, since its
/// `getChunk` cannot fail; this one is ours and says the command changed nothing.
pub(crate) fn chunk_load_failure(e: ChunkLoadFailed) -> String {
    format!("Chunk [{}, {}] did not load within {:?}; nothing was changed.", e.pos.x, e.pos.z, e.budget)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FillMode {
    Replace,
    Destroy,
    Keep,
    Hollow,
    Outline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SetMode {
    Replace,
    Destroy,
    Keep,
}

/// Register `setblock`/`fill` against the dispatcher (called once from
/// `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    // /setblock <pos> <block> [destroy|keep|replace]
    let sb = d.literal("setblock");
    d.require(sb, 2); // SetBlockCommand
    let sb_pos = d.child(
        sb,
        NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos },
        2,
    );
    let sb_block = d.child(
        sb_pos,
        NodeKind::Argument { name: "block".into(), arg: ArgumentKind::BlockState },
        2,
    );
    d.on(sb_block, 2, |ctx| setblock(ctx, SetMode::Replace, false));
    for (name, mode) in [
        ("replace", SetMode::Replace),
        ("destroy", SetMode::Destroy),
        ("keep", SetMode::Keep),
    ] {
        let n = d.child(sb_block, NodeKind::Literal(name.into()), 2);
        d.on(n, 2, move |ctx| setblock(ctx, mode, false));
    }
    // `strict` (SetBlockCommand): no neighbour update after the write.
    let sb_strict = d.child(sb_block, NodeKind::Literal("strict".into()), 2);
    d.on(sb_strict, 2, |ctx| setblock(ctx, SetMode::Replace, true));

    // /fill <from> <to> <block> [destroy|hollow|keep|outline|replace [<filter> [destroy|hollow|outline|strict]]|strict]
    // (FillCommand): `replace` takes the optional filter, and the filter takes the mode
    // literals; `keep` takes no filter.
    let fl = d.literal("fill");
    d.require(fl, 2); // FillCommand
    let fl_from = d.child(
        fl,
        NodeKind::Argument { name: "from".into(), arg: ArgumentKind::BlockPos },
        2,
    );
    let fl_to = d.child(
        fl_from,
        NodeKind::Argument { name: "to".into(), arg: ArgumentKind::BlockPos },
        2,
    );
    let fl_block = d.child(
        fl_to,
        NodeKind::Argument { name: "block".into(), arg: ArgumentKind::BlockState },
        2,
    );
    d.on(fl_block, 2, |ctx| fill(ctx, FillMode::Replace, false));
    for (name, mode) in [
        ("replace", FillMode::Replace),
        ("destroy", FillMode::Destroy),
        ("keep", FillMode::Keep),
        ("hollow", FillMode::Hollow),
        ("outline", FillMode::Outline),
    ] {
        let n = d.child(fl_block, NodeKind::Literal(name.into()), 2);
        d.on(n, 2, move |ctx| fill(ctx, mode, false));
        if mode == FillMode::Replace {
            let filt = d.child(
                n,
                NodeKind::Argument { name: "filter".into(), arg: ArgumentKind::BlockPredicate },
                2,
            );
            d.on(filt, 2, |ctx| fill_with_filter(ctx, FillMode::Replace, false));
            for (mode_name, filter_mode) in
                [("destroy", FillMode::Destroy), ("hollow", FillMode::Hollow), ("outline", FillMode::Outline)]
            {
                let m = d.child(filt, NodeKind::Literal(mode_name.into()), 2);
                d.on(m, 2, move |ctx| fill_with_filter(ctx, filter_mode, false));
            }
            let s = d.child(filt, NodeKind::Literal("strict".into()), 2);
            d.on(s, 2, |ctx| fill_with_filter(ctx, FillMode::Replace, true));
        }
    }
    let fl_strict = d.child(fl_block, NodeKind::Literal("strict".into()), 2);
    d.on(fl_strict, 2, |ctx| fill(ctx, FillMode::Replace, true));
    // /forceload add|remove <from> [<to>] · /forceload remove all ·
    // /forceload query [<pos>] — vanilla `ForceLoadCommand`
    // (ForceLoadCommand). Column positions are two bare integer
    // block coordinates each (`ColumnPosArgument`); chunks resolve with
    // `SectionPos.blockToSectionCoord` (`>> 4`).
    let fcl = d.literal("forceload");
    d.require(fcl, 2); // ForceLoadCommand
    let fcl_add = d.child(fcl, NodeKind::Literal("add".into()), 2);
    let fcl_rem = d.child(fcl, NodeKind::Literal("remove".into()), 2);
    let fcl_qry = d.child(fcl, NodeKind::Literal("query".into()), 2);
    let add_from = d.child(fcl_add, NodeKind::Argument { name: "from".into(), arg: ArgumentKind::ColumnPos }, 2);
    d.on(add_from, 2, |ctx| change_force_load(ctx, true, false));
    let add_to = d.child(add_from, NodeKind::Argument { name: "to".into(), arg: ArgumentKind::ColumnPos }, 2);
    d.on(add_to, 2, |ctx| change_force_load(ctx, true, true));
    let rem_from = d.child(fcl_rem, NodeKind::Argument { name: "from".into(), arg: ArgumentKind::ColumnPos }, 2);
    d.on(rem_from, 2, |ctx| change_force_load(ctx, false, false));
    let rem_to = d.child(rem_from, NodeKind::Argument { name: "to".into(), arg: ArgumentKind::ColumnPos }, 2);
    d.on(rem_to, 2, |ctx| change_force_load(ctx, false, true));
    let rem_all = d.child(fcl_rem, NodeKind::Literal("all".into()), 2);
    d.on(rem_all, 2, force_load_remove_all);
    d.on(fcl_qry, 2, |ctx| {
        // `listForceLoad` (ForceLoadCommand): sorts chunks by signed 64-bit
        // `ChunkPos.asLong(x, z)` (`LongSet.stream().sorted()`) and emits
        // `commands.forceload.added.none` / `.list.single` / `.list.multiple`.
        let level = ctx.source_level();
        let dim = dim_name(ctx, level);
        let mut chunks: Vec<ChunkPos> = ctx
            .server
            .level(level)
            .world
            .force_loaded
            .iter()
            .copied()
            .collect();
        chunks.sort_unstable_by_key(|&cp| {
            ((cp.x as u32 as u64) | ((cp.z as u32 as u64) << 32)) as i64
        });
        let count = chunks.len();
        let msg = match count {
            0 => Text::translatable_with("commands.forceload.added.none", vec![Text::literal(dim)]),
            1 => Text::translatable_with(
                "commands.forceload.list.single",
                vec![
                    Text::literal(dim),
                    Text::literal(format!("[{}, {}]", chunks[0].x, chunks[0].z)),
                ],
            ),
            _ => {
                let joined = chunks
                    .iter()
                    .map(|cp| format!("[{}, {}]", cp.x, cp.z))
                    .collect::<Vec<_>>()
                    .join(", ");
                Text::translatable_with(
                    "commands.forceload.list.multiple",
                    vec![
                        Text::literal(count.to_string()),
                        Text::literal(dim),
                        Text::literal(joined),
                    ],
                )
            }
        };
        player_cmds::send_feedback(ctx, msg);
        ctx.result = Some((true, count as i32));
        Ok(())
    });
    let qry_pos = d.child(fcl_qry, NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::ColumnPos }, 2);
    d.on(qry_pos, 2, |ctx| {
        // `queryForceLoad` (ForceLoadCommand).
        let (x, z) = column_pos(ctx, 0)?;
        let cp = ChunkPos::new(x >> 4, z >> 4);
        let level = ctx.source_level();
        let dim = dim_name(ctx, level);
        let coords = format!("[{}, {}]", cp.x, cp.z);
        if ctx.server.level(level).world.force_loaded.contains(&cp) {
            player_cmds::send_feedback(
                ctx,
                Text::translatable_with(
                    "commands.forceload.query.success",
                    vec![Text::literal(coords), Text::literal(dim)],
                ),
            );
            ctx.result = Some((true, 1));
            Ok(())
        } else {
            Err(lang_msg("commands.forceload.query.failure", &[&coords, &dim]))
        }
    });
}

fn column_pos(ctx: &CommandCtx, idx: usize) -> Result<(i32, i32), String> {
    let x = ctx.parsed.args[idx].as_str();
    let z = ctx.parsed.args[idx + 1].as_str();
    if x.starts_with('^') {
        let (x, _, z) = crate::resolve_vec3(&[x, "^", z], ctx.anchor_position(), ctx.source_rotation(), false)?;
        return Ok((x.floor() as i32, z.floor() as i32));
    }
    let (base_x, _, base_z) = ctx.source_position();
    Ok((parse_coord(x, base_x)?, parse_coord(z, base_z)?))
}

fn dim_name(ctx: &CommandCtx, level: beichen_state::level::LevelId) -> String {
    let d = &ctx.server.level(level).dimension;
    format!("{}:{}", d.namespace, d.path)
}

/// `ForceLoadCommand.changeForceLoad` (ForceLoadCommand): normalize the
/// column range, reject >256 chunks (`ERROR_TOO_MANY_CHUNKS`), flip the forced
/// flag on the source level and load the newly forced chunks before the reply: vanilla's
/// `ServerLevel.setChunkForced` ends in `getChunk` for a freshly forced chunk
/// (`ServerLevel`), so the next command of the tick finds it resident. Each chunk is tracked with
/// whether it changed; the reply is `RESPONSE_ADD` / `RESPONSE_REMOVE` through
/// `sendFeedback(source, true, …)`.
fn change_force_load(ctx: &mut CommandCtx, add: bool, has_to: bool) -> Result<(), String> {
    let (x0, z0) = column_pos(ctx, 0)?;
    let (x1, z1) = if has_to { column_pos(ctx, 2)? } else { (x0, z0) };
    let (min_x, max_x) = (x0.min(x1), x0.max(x1));
    let (min_z, max_z) = (z0.min(z1), z0.max(z1));
    // `BlockPosArgument.ERROR_OUT_OF_WORLD` (ForceLoadCommand).
    if min_x < -30_000_000 || min_z < -30_000_000 || max_x >= 30_000_000 || max_z >= 30_000_000 {
        return Err(lang_msg("argument.pos.outofworld", &[]));
    }
    let (cx0, cz0) = (min_x >> 4, min_z >> 4);
    let (cx1, cz1) = (max_x >> 4, max_z >> 4);
    let count = (cx1 - cx0 + 1) as i64 * (cz1 - cz0 + 1) as i64;
    if count > 256 {
        return Err(lang_msg("commands.forceload.toobig", &["256", &count.to_string()]));
    }
    let level = ctx.source_level();
    let dim = dim_name(ctx, level);
    let mut response = ResponseTracker::new();
    let mut newly_forced = Vec::new();
    {
        let world = &mut ctx.server.level_mut(level).world;
        for x in cx0..=cx1 {
            for z in cz0..=cz1 {
                let cp = ChunkPos::new(x, z);
                let changed = if add { world.force_loaded.insert(cp) } else { world.force_loaded.remove(&cp) };
                if changed && add {
                    newly_forced.push(cp);
                }
                response.track(cp, i32::from(changed));
            }
        }
    }
    // Claim each newly forced chunk as ticking, not ring support: one may
    // already be resident (or in flight) as halo ring support for a
    // neighbour loaded moments earlier in this same rectangle, and the
    // blocking load below short-circuits on residency without claiming it.
    {
        let world = &mut ctx.server.level_mut(level).world;
        for &cp in &newly_forced {
            world.request_load(cp);
        }
    }
    // `ServerLevel.setChunkForced` ends in `getChunk` (`ServerLevel`). Vanilla's `getChunk` cannot
    // fail, so it has no message for a chunk that does not finish loading: the command fails and undoes its own
    // flag changes, so the force set matches the reply.
    if let Err(e) = ctx.server.load_chunks_for_command(level, &newly_forced) {
        for cp in &newly_forced {
            ctx.server.level_mut(level).world.force_loaded.remove(cp);
        }
        return Err(chunk_load_failure(e));
    }
    // `ERROR_ALL_ADDED` / `ERROR_NONE_REMOVED`: the zero-count error of `messages(onZero, …)`.
    let verb = if add { "added" } else { "removed" };
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg(&format!("commands.forceload.{verb}.failure"), &[]));
    }
    let min = format!("[{cx0}, {cz0}]");
    let max = format!("[{cx1}, {cz1}]");
    let message = response.dispatch(
        ElementType::NonZero,
        |cp, _| {
            Text::translatable_with(
                &format!("commands.forceload.{verb}.single"),
                vec![Text::literal(format!("[{}, {}]", cp.x, cp.z)), Text::literal(dim.clone())],
            )
        },
        |n, _| {
            Text::translatable_with(
                &format!("commands.forceload.{verb}.multiple"),
                vec![
                    Text::literal(n.to_string()),
                    Text::literal(dim.clone()),
                    Text::literal(min.clone()),
                    Text::literal(max.clone()),
                ],
            )
        },
    );
    // `sendFeedback` returns the tracked total (`ForceLoadCommand`): the changed chunks.
    ctx.result = Some((true, response.total_value()));
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// The update flags `setblock` and `fill` write with: `block.place(level, pos, 2 | (strict ? 816 : 256))`
/// (`SetBlockCommand`, `FillCommand`). `strict` adds `816` = `UPDATE_KNOWN_SHAPE` (no shape cascade)
/// `| UPDATE_SUPPRESS_DROPS | UPDATE_SKIP_ON_PLACE`; both forms skip the block-entity side effects (`256`).
fn place_flags(strict: bool) -> u32 {
    let base = flags::UPDATE_CLIENTS | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS;
    if strict {
        base | flags::UPDATE_KNOWN_SHAPE | flags::UPDATE_SUPPRESS_DROPS | flags::UPDATE_SKIP_ON_PLACE
    } else {
        base
    }
}

/// `BlockInput.place` state choice (BlockInput): a non-strict place runs `Block.updateFromNeighbourShapes`
/// on the input state first (Block), so the placed block sees its neighbours: a fence connects to the
/// fence beside it, a waterlogged slab starts its water tick. Bit 16 (strict) skips it. An air result keeps the input
/// state. The shaped state then takes the input's defined properties (`overwriteWithDefinedProperties`,
/// BlockInput).
fn placed_state(server: &mut dyn crate::host::CommandHost, level: beichen_state::level::LevelId, pos: BlockPos, input: &BlockInput, strict: bool) -> BlockState {
    if strict {
        return input.state;
    }
    let shaped = server.update_from_neighbour_shapes(level, pos, input.state);
    if shaped.is_air() {
        return input.state;
    }
    input.props.iter().fold(shaped, |state, name| match input.state.property(name) {
        Some(value) => state.with_property(name, value).unwrap_or(state),
        None => state,
    })
}

/// `BlockInput.place` (BlockInput) at `pos` on `level`: write the state with `place_flags`, then load the
/// input's block-entity tag. Returns `affected`: the state changed, or the saved block-entity data did.
fn place_block_input(server: &mut dyn crate::host::CommandHost, level: beichen_state::level::LevelId, pos: BlockPos, input: &BlockInput, strict: bool) -> bool {
    let state = placed_state(server, level, pos, input, strict);
    let mut affected = server.set_block(level, pos, state, place_flags(strict)).is_some();
    if let Some(tag) = &input.nbt {
        affected |= merge_block_entity(server, level, pos, tag);
    }
    affected
}

/// `BlockInput.place`'s block-entity step (BlockInput): `loadWithComponents` of the input tag over the
/// entity's current save (the fresh one just after the write), with `x`/`y`/`z`/`id` kept from the block. Returns
/// `!after.equals(before)`; a changed save is stored and dirties the block (`setChanged`, `blockChanged`).
fn merge_block_entity(server: &mut dyn crate::host::CommandHost, level: beichen_state::level::LevelId, pos: BlockPos, tag: &mc_nbt::Compound) -> bool {
    let Some(before) = server.level(level).world.live_block_entity(pos).map(|be| be.into_owned()) else {
        return false;
    };
    let mut merged = before.clone();
    crate::data_cmds::merge_into(&mut merged, tag);
    crate::data_cmds::keep_block_entity_keys(&before, pos, &mut merged);
    if merged == before {
        return false;
    }
    crate::data_cmds::store_block_entity(server, level, pos, merged);
    true
}

/// `SetBlockCommand.setBlock` (SetBlockCommand), `strict=false`. A refused write, or a `keep`
/// position that is not air (the `filter` at SetBlockCommand, `isEmptyBlock`), is `commands.setblock.failed`
/// (`ERROR_FAILED`, SetBlockCommand). A debug level (`level.isDebug()`) cannot occur: this port has no debug worlds.
fn setblock(ctx: &mut CommandCtx, mode: SetMode, strict: bool) -> Result<(), String> {
    let pos = parse_block_pos(ctx, &ctx.parsed.args[0..3])?;
    let input = parse_block_input(&ctx.parsed.args[3], true).map_err(|e| e.message())?;
    check_loaded(ctx, pos)?;

    // Predicate (keep): position must be air (`b.getLevel().isEmptyBlock`).
    let level = ctx.source_level();
    if mode == SetMode::Keep && !ctx.server.get_block(level, pos).is_air() {
        return Err(lang_msg("commands.setblock.failed", &[]));
    }
    if mode == SetMode::Destroy {
        ctx.server.destroy_block(level, pos, true, ctx.player);
    }
    // `placeNeeded` — for DESTROY: skip the write only when the target is
    // air and the destroy already left air.
    let place_needed = mode != SetMode::Destroy
        || !input.state.is_air()
        || !ctx.server.get_block(level, pos).is_air();
    let old = ctx.server.get_block(level, pos);
    // `block.place(level, pos, 2 | …)` (SetBlockCommand): a refused place is `commands.setblock.failed`.
    if place_needed && !place_block_input(ctx.server, level, pos, &input, strict) {
        return Err(lang_msg("commands.setblock.failed", &[]));
    }
    if !strict {
        ctx.server.update_neighbours_on_block_set(level, pos, old);
    }
    // `commands.setblock.success` (SetBlockCommand) with `sendSuccess(…, true)`, returning 1.
    let (x, y, z) = (pos.x.to_string(), pos.y.to_string(), pos.z.to_string());
    player_cmds::send_success(ctx, Text::literal(lang_msg("commands.setblock.success", &[&x, &y, &z])));
    ctx.result = Some((true, 1));
    Ok(())
}

/// `/fill … replace <filter>` (FillCommand): the `BlockPredicateArgument.blockPredicate(context)`
/// arm. Only the cells the predicate matches are written (or kept).
fn fill_with_filter(ctx: &mut CommandCtx, mode: FillMode, strict: bool) -> Result<(), String> {
    let filter = ctx.parsed.args[7].clone();
    let pred = crate::clone_cmds::parse_block_predicate(&filter)?;
    fill_cells(ctx, mode, Some(&pred), strict)
}

fn fill(ctx: &mut CommandCtx, mode: FillMode, strict: bool) -> Result<(), String> {
    fill_cells(ctx, mode, None, strict)
}

/// `FillCommand.fillBlocks` (FillCommand), non-`strict`. Iteration order matches
/// `BlockPos.betweenClosed` (x innermost, then y, then z).
fn fill_cells(
    ctx: &mut CommandCtx,
    mode: FillMode,
    filter: Option<&crate::clone_cmds::BlockPred>,
    strict: bool,
) -> Result<(), String> {
    let a = parse_block_pos(ctx, &ctx.parsed.args[0..3])?;
    let b = parse_block_pos(ctx, &ctx.parsed.args[3..6])?;
    let input = parse_block_input(&ctx.parsed.args[6], true).map_err(|e| e.message())?;
    let (min, max) = (
        BlockPos::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)),
        BlockPos::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z)),
    );
    check_loaded(ctx, a)?;
    check_loaded(ctx, b)?;
    let span = |lo: i32, hi: i32| i64::from(hi) - i64::from(lo) + 1;
    let area = span(min.x, max.x)
        .saturating_mul(span(min.y, max.y))
        .saturating_mul(span(min.z, max.z));
    // `GameRules.MAX_BLOCK_MODIFICATIONS` (FillCommand).
    let limit =
        beichen_world::gamerules::get_int(&ctx.server.core().gamerules, "max_block_modifications");
    if area > limit {
        return Err(format!(
            "The number of blocks in the area ({area}) is too large (max {limit})"
        ));
    }
    // Vanilla's fill never re-checks a chunk: `fillBlocks` iterates every cell through `level.getBlockState`/
    // `place` (`FillCommand`), each a blocking `getChunk` on a cold chunk (`Level`), so a
    // cold interior chunk is generated on the command's tick and written. Only the corner chunks were proven
    // loaded, so the interior is primed here — after the area refusal, which vanilla throws before any cell read.
    let lvl = ctx.source_level();
    ctx.server.load_chunks_for_command(lvl, &chunks_in_span(min, max)).map_err(chunk_load_failure)?;

    // `Mode.filter`'s HOLLOW_CORE target: a bare `Blocks.AIR` input.
    let air = BlockInput { state: BlockState::AIR, props: Vec::new(), nbt: None };
    let mut updates: Vec<(BlockPos, BlockState)> = Vec::new();
    let mut count = 0i64;
    let base_level = ctx.source_level();
    for z in min.z..=max.z {
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                let pos = BlockPos::new(x, y, z);
                let level = base_level;
                // `keep` predicate = `isEmptyBlock`.
                if mode == FillMode::Keep && !ctx.server.get_block(level, pos).is_air() {
                    continue;
                }
                // The `[replace|keep] <filter>` arm: only cells matching the
                // predicate are touched (`BlockPredicate.test`).
                if let Some(pred) = filter {
                    if !pred.matches(ctx.server, level, pos) {
                        continue;
                    }
                }
                let old = ctx.server.get_block(level, pos);
                let mut affected = false;
                if mode == FillMode::Destroy {
                    // `Mode.DESTROY.affector` → `level.destroyBlock(p, true)`.
                    affected = ctx.server.destroy_block(level, pos, true, ctx.player);
                }
                // `Mode.filter`: OUTLINE/HOLLOW replace interior with
                // nothing/AIR (`HOLLOW_CORE`), edges keep `block`.
                let interior = x != min.x
                    && x != max.x
                    && y != min.y
                    && y != max.y
                    && z != min.z
                    && z != max.z;
                let target: Option<&BlockInput> = match mode {
                    FillMode::Outline if interior => None,
                    FillMode::Hollow if interior => Some(&air),
                    _ => Some(&input),
                };
                match target {
                    None => {
                        if affected {
                            count += 1;
                        }
                    }
                    // `block.place` (FillCommand): a placed cell counts, and outside `strict` queues its
                    // neighbour update (FillCommand), whether the state or only the block entity changed.
                    Some(block) => {
                        if place_block_input(ctx.server, level, pos, block, strict) {
                            if !strict {
                                updates.push((pos, old));
                            }
                            count += 1;
                        } else if affected {
                            count += 1;
                        }
                    }
                }
            }
        }
    }
    // Non-strict tail: `level.updateNeighboursOnBlockSet(pos, oldState)` for every written position, in write
    // order (`FillCommand`); `strict` writes skip it.
    if !strict {
        for (pos, old) in updates {
            ctx.server.update_neighbours_on_block_set(base_level, pos, old);
        }
    }
    if count == 0 {
        return Err("No blocks were filled".into());
    }
    ctx.result = Some((true, count.min(i32::MAX as i64) as i32));
    ctx.output.push(format!("Successfully filled {count} block(s)"));
    Ok(())
}

/// `ExecuteCommand.checkRegions` (ExecuteCommand): the box between `start` and `end` is compared with
/// the same-sized box from `destination`. A source cell counts when its block state equals the destination cell's
/// and, when the source holds a block entity, the destination holds one of the same type with the same custom data
/// (`saveCustomOnly`, which leaves out the position and the type id). `masked` (`skip_air`) passes over air sources
/// and counts nothing for them. `None` when a cell fails; `Some(count)` otherwise. A box over 32768 cells is
/// `commands.execute.blocks.toobig` (ExecuteCommand).
pub(crate) fn if_blocks_count(
    ctx: &mut CommandCtx,
    level: beichen_state::level::LevelId,
    start: BlockPos,
    end: BlockPos,
    dest: BlockPos,
    skip_air: bool,
) -> Result<Option<usize>, String> {
    let min = BlockPos::new(start.x.min(end.x), start.y.min(end.y), start.z.min(end.z));
    let max = BlockPos::new(start.x.max(end.x), start.y.max(end.y), start.z.max(end.z));
    let span = |lo: i32, hi: i32| i64::from(hi) - i64::from(lo) + 1;
    let area = span(min.x, max.x)
        .saturating_mul(span(min.y, max.y))
        .saturating_mul(span(min.z, max.z));
    if area > 32768 {
        return Err(lang_msg("commands.execute.blocks.toobig", &["32768", &area.to_string()]));
    }
    // `BoundingBox.fromCorners(destPos, destPos.offset(from.getLength()))`: the same extent from `dest`, so the
    // offset from each source cell to its destination is `dest - min` (ExecuteCommand).
    let (ox, oy, oz) = (dest.x.wrapping_sub(min.x), dest.y.wrapping_sub(min.y), dest.z.wrapping_sub(min.z));
    let custom = |c: &mc_nbt::Compound| {
        let mut out = c.clone();
        for key in ["id", "x", "y", "z"] {
            out.remove(key);
        }
        out
    };
    // Only the three typed positions were proven loaded (`BlockPosArgument.getLoadedBlockPos`). Every other cell is
    // read through `level.getBlockState`/`getBlockEntity`, a blocking `getChunk(.., FULL, true)` that loads or
    // generates the chunk (`Level`), so a cold chunk reads as its real terrain, never as air. The load
    // happens at the cell that needs it, as in vanilla: a `masked` air source never reads its destination, and the
    // first differing cell ends the walk before the chunks past it are touched.
    let mut read_chunks: rustc_hash::FxHashSet<ChunkPos> = rustc_hash::FxHashSet::default();
    let mut count = 0usize;
    for z in min.z..=max.z {
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                let src = BlockPos::new(x, y, z);
                let to = BlockPos::new(x.wrapping_add(ox), y.wrapping_add(oy), z.wrapping_add(oz));
                read_chunk(ctx, level, src, &mut read_chunks)?;
                let src_state = ctx.server.level(level).world.block_state(src);
                if skip_air && src_state.block().name() == "minecraft:air" {
                    continue;
                }
                read_chunk(ctx, level, to, &mut read_chunks)?;
                let world = &ctx.server.level(level).world;
                if src_state != world.block_state(to) {
                    return Ok(None);
                }
                if let Some(src_be) = world.live_block_entity(src) {
                    let Some(dst_be) = world.live_block_entity(to) else { return Ok(None) };
                    if src_be.get("id") != dst_be.get("id") || custom(&src_be) != custom(&dst_be) {
                        return Ok(None);
                    }
                }
                count += 1;
            }
        }
    }
    Ok(Some(count))
}

/// The blocking `getChunk` behind one `level.getBlockState(pos)` (`Level`): the chunk of `pos` is
/// loaded (or generated) once, then read. A chunk that does not load within the command guard fails the command.
fn read_chunk(
    ctx: &mut CommandCtx,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    read_chunks: &mut rustc_hash::FxHashSet<ChunkPos>,
) -> Result<(), String> {
    let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    if read_chunks.insert(chunk) {
        ctx.server.load_chunk_for_command(level, chunk).map_err(chunk_load_failure)?;
    }
    Ok(())
}

/// `ForceLoadCommand.removeAll` (ForceLoadCommand): every chunk the source's level forces is
/// unforced, then `commands.forceload.removed.all` ("Unmarked all force loaded chunks in <dimension>") goes
/// out with `sendSuccess(…, true)`. The command returns 0.
fn force_load_remove_all(ctx: &mut CommandCtx) -> Result<(), String> {
    let level = ctx.source_level();
    let dim = dim_name(ctx, level);
    let world = &mut ctx.server.level_mut(level).world;
    let cps: Vec<ChunkPos> = world.force_loaded.iter().copied().collect();
    for cp in cps {
        world.force_loaded.remove(&cp);
    }
    player_cmds::send_success(ctx, mc_protocol::text::Text::literal(lang_msg("commands.forceload.removed.all", &[&dim])));
    ctx.result = Some((true, 0));
    Ok(())
}
