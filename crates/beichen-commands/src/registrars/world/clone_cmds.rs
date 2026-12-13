//! `/clone` — vanilla `CloneCommands`.
//!
//! - `clone <begin> <end> <destination> [replace|masked|filtered <filter>]
//!   [force|move|normal] [strict]`
//! - `clone from <sourceDimension> <begin> <end> <destination> …`
//! - `clone from <sourceDimension> <begin> <end> to <targetDimension> <destination> …`
//!
//! The gather iterates `for z { for y { for x } }` like the corner walk of
//! `CloneCommands`, splitting the copies into solid /
//! block-entity / non-full blocks so the destination receives them in
//! vanilla's order: a `BARRIER` pre-pass in reverse order, the
//! solids + block entities + remainder, then the block-entity payload, then a
//! second `setBlock` of each block-entity state. `move` clears the source
//! afterwards (barrier, then air). The scheduled block ticks of the source
//! area are copied with their relative trigger ticks
//! (`LevelTicks.copyAreaFrom`, `LevelTicks`).

use mc_data::block::{self, BlockState};
use mc_data::math::BlockPos;

use crate::{lang_msg, player_cmds, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`CloneCommands`).
const OP: u8 = 2;

/// The `512|256|32|16` side-effect mask the command ORs onto its update
/// flags (`CloneCommands`: `2 | (strict ? 816 : 0)`).
const SKIP_ALL: u32 = 816;

/// `CloneCommands.Mode` (`CloneCommands`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Force,
    Move,
    Normal,
}

impl Mode {
    /// `Mode.canOverlap` — FORCE and MOVE may write over their own source.
    fn can_overlap(self) -> bool {
        self != Mode::Normal
    }
}

/// `CloneCommands.CloneBlockInfo` (`CloneCommands`): one gathered
/// copy — the destination, the state, the source block entity's data and the
/// state the destination held before the clone.
struct CloneBlockInfo {
    pos: BlockPos,
    state: BlockState,
    block_entity: Option<mc_nbt::Compound>,
    previous_state_at_destination: BlockState,
}

/// A parsed `BlockPredicateArgument` predicate (`BlockPredicateArgument`):
/// an exact block + property set, or a block tag with vague properties; both
/// may carry an NBT test against the block entity.
pub(crate) struct BlockPred {
    /// `None` = the `#tag` form.
    block: Option<mc_data::block::Block>,
    tag: Option<String>,
    props: Vec<(String, String)>,
    nbt: Option<mc_nbt::Compound>,
}

impl BlockPred {
    /// `BlockPredicateArgument.BlockPredicate.test` /
    /// `TagPredicate.test` (`BlockPredicateArgument`).
    pub(crate) fn matches(
        &self,
        server: &dyn crate::host::CommandHost,
        level: beichen_state::level::LevelId,
        pos: BlockPos,
    ) -> bool {
        let state = server.get_block(level, pos);
        if let Some(block) = self.block {
            if state.block() != block {
                return false;
            }
        }
        if let Some(tag) = &self.tag {
            if !state.block().is_in_tag(tag) {
                return false;
            }
        }
        for (k, v) in &self.props {
            // `TagPredicate`: an unknown property or an unknown value fails
            // (`BlockPredicateArgument`); the exact form already
            // parsed the property through `BlockStateParser`.
            if state.property(k) != Some(v.as_str()) {
                return false;
            }
        }
        match &self.nbt {
            None => true,
            Some(want) => match server.level(level).world.live_block_entity(pos) {
                Some(be) => nbt_contains(want, &be),
                None => false,
            },
        }
    }
}

/// `NbtUtils.compareNbt(expected, actual, partialListMatches = true)`
/// (`NbtUtils`).
fn nbt_contains(want: &mc_nbt::Compound, have: &mc_nbt::Compound) -> bool {
    want.iter().all(|(k, v)| match have.get(k) {
        Some(actual) => nbt_tag_contains(v, actual),
        None => false,
    })
}

fn nbt_tag_contains(want: &mc_nbt::Tag, have: &mc_nbt::Tag) -> bool {
    if want.id() != have.id() {
        return false;
    }
    match (want, have) {
        (mc_nbt::Tag::Compound(w), mc_nbt::Tag::Compound(h)) => nbt_contains(w, h),
        (mc_nbt::Tag::List(w), mc_nbt::Tag::List(h)) => {
            if w.0.is_empty() {
                return h.0.is_empty();
            }
            w.0.iter().all(|t| h.0.iter().any(|v| nbt_tag_contains(t, v)))
        }
        _ => want == have,
    }
}

/// `BlockPredicateArgument.parse` (`BlockPredicateArgument`):
/// `[#]name[k=v,…]{snbt}`.
pub(crate) fn parse_block_predicate(raw: &str) -> Result<BlockPred, String> {
    let (head, nbt) = match raw.find('{') {
        Some(i) if raw.ends_with('}') => {
            let tag = mc_nbt::snbt::parse(&raw[i..])
                .map_err(|e| lang_msg("argument.nbt.invalid", &[&raw[i..], &e.to_string()]))?;
            match tag {
                mc_nbt::Tag::Compound(c) => (&raw[..i], Some(c)),
                _ => {
                    return Err(lang_msg(
                        "argument.nbt.invalid",
                        &[&raw[i..], "expected a compound"],
                    ))
                }
            }
        }
        _ => (raw, None),
    };
    let (name, props_raw) = match head.split_once('[') {
        Some((n, rest)) => {
            let rest = rest
                .strip_suffix(']')
                .ok_or_else(|| format!("Unclosed property list in '{raw}'"))?;
            (n, rest)
        }
        None => (head, ""),
    };
    let mut props = Vec::new();
    if !props_raw.is_empty() {
        for kv in props_raw.split(',') {
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| format!("Bad property '{kv}' in '{raw}'"))?;
            props.push((k.to_string(), v.to_string()));
        }
    }
    if let Some(tag) = name.strip_prefix('#') {
        let tag = tag.strip_prefix("minecraft:").unwrap_or(tag);
        if mc_data::tags::get("minecraft:block", tag).is_none() {
            return Err(format!("Unknown block tag '#{tag}'"));
        }
        return Ok(BlockPred { block: None, tag: Some(tag.to_string()), props, nbt });
    }
    let owned;
    let name = if name.contains(':') {
        name
    } else {
        owned = format!("minecraft:{name}");
        &owned
    };
    let block = mc_data::block::Block::from_name(name).ok_or_else(|| format!("Unknown block '{raw}'"))?;
    Ok(BlockPred { block: Some(block), tag: None, props, nbt })
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// The gather predicate a leaf runs with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pred {
    /// `b -> true`.
    All,
    /// `FILTER_AIR` — `!b.getState().isAir()` (`CloneCommands`).
    Air,
    /// `filtered` — the argument's predicate.
    Filter,
}

/// Which level each of the position arguments resolves in
/// (`CloneCommands.beginEndDestinationAndModeSuffix`,
/// `CloneCommands`).
#[derive(Clone, Copy)]
struct Form {
    /// `from <sourceDimension>` present.
    from: bool,
    /// `to <targetDimension>` present.
    to: bool,
}

/// `CloneCommands.modeSuffix` (`CloneCommands`): the node itself
/// (NORMAL + `pred`), then `replace|masked|filtered <filter>` each with
/// `force|move|normal`.
fn mode_suffix(d: &mut Dispatcher, parent: usize, form: Form, strict: bool) {
    d.on(parent, OP, move |ctx| clone(ctx, form, Pred::All, Mode::Normal, strict));
    mode_children(d, parent, form, strict, "replace", Pred::All);
    mode_children(d, parent, form, strict, "masked", Pred::Air);
    // `filtered <filter>` — the predicate argument carries the modes.
    let filtered = d.child(parent, literal("filtered"), OP);
    let filter = d.child(filtered, arg("filter", ArgumentKind::BlockPredicate), OP);
    d.on(filter, OP, move |ctx| clone(ctx, form, Pred::Filter, Mode::Normal, strict));
    for (name, mode) in [("force", Mode::Force), ("move", Mode::Move), ("normal", Mode::Normal)] {
        let n = d.child(filter, literal(name), OP);
        d.on(n, OP, move |ctx| clone(ctx, form, Pred::Filter, mode, strict));
    }
}

/// `wrapWithCloneMode` (`CloneCommands`): the mode word under one
/// of `replace|masked|filtered`.
fn mode_children(d: &mut Dispatcher, parent: usize, form: Form, strict: bool, name: &str, pred: Pred) {
    let node = d.child(parent, literal(name), OP);
    d.on(node, OP, move |ctx| clone(ctx, form, pred, Mode::Normal, strict));
    for (word, mode) in [("force", Mode::Force), ("move", Mode::Move), ("normal", Mode::Normal)] {
        let n = d.child(node, literal(word), OP);
        d.on(n, OP, move |ctx| clone(ctx, form, pred, mode, strict));
    }
}

/// Register `/clone` (`CloneCommands.register`, `CloneCommands`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("clone");
    d.require(root, OP); // CloneCommands
    begin_end_and_mode(d, root, Form { from: false, to: false });
    // `clone from <sourceDimension> …`
    let from = d.child(root, literal("from"), OP);
    let src_dim = d.child(from, arg("sourceDimension", ArgumentKind::Dimension), OP);
    begin_end_and_mode(d, src_dim, Form { from: true, to: false });
}

/// `beginEndDestinationAndModeSuffix` (`CloneCommands`) and `destinationAndStrictSuffix` (`CloneCommands`):
/// `begin end` then `(destination [strict] | to <targetDimension> destination [strict])`.
fn begin_end_and_mode(d: &mut Dispatcher, parent: usize, form: Form) {
    let begin = d.child(parent, arg("begin", ArgumentKind::BlockPos), OP);
    let end = d.child(begin, arg("end", ArgumentKind::BlockPos), OP);
    let dest = d.child(end, arg("destination", ArgumentKind::BlockPos), OP);
    mode_suffix(d, dest, form, false);
    let strict = d.child(dest, literal("strict"), OP);
    mode_suffix(d, strict, form, true);
    let to = d.child(end, literal("to"), OP);
    let tgt_dim = d.child(to, arg("targetDimension", ArgumentKind::Dimension), OP);
    let dest2 = d.child(tgt_dim, arg("destination", ArgumentKind::BlockPos), OP);
    let form_to = Form { from: form.from, to: true };
    mode_suffix(d, dest2, form_to, false);
    let strict2 = d.child(dest2, literal("strict"), OP);
    mode_suffix(d, strict2, form_to, true);
}

/// `CloneCommands.clone` (`CloneCommands`).
fn clone(ctx: &mut CommandCtx, form: Form, pred: Pred, mode: Mode, strict: bool) -> Result<(), String> {
    let a = ctx.parsed.args.clone();
    // Capture order follows the tree: optional `sourceDimension`, `begin`,
    // `end`, optional `targetDimension`, `destination`, optional `filter`.
    let mut i = 0usize;
    let src_level = if form.from {
        let dim = a[i].clone();
        i += 1;
        resolve_dimension(ctx, &dim)?
    } else {
        ctx.source_level()
    };
    let begin = world_cmds::parse_block_pos_at(ctx, &a[i..i + 3], src_level)?;
    i += 3;
    let end = world_cmds::parse_block_pos_at(ctx, &a[i..i + 3], src_level)?;
    i += 3;
    let dst_level = if form.to {
        let dim = a[i].clone();
        i += 1;
        resolve_dimension(ctx, &dim)?
    } else {
        src_level
    };
    let destination = world_cmds::parse_block_pos_at(ctx, &a[i..i + 3], dst_level)?;
    i += 3;
    let filter: Option<BlockPred> = if pred == Pred::Filter {
        Some(parse_block_predicate(&a[i])?)
    } else {
        None
    };

    // `BoundingBox.fromCorners` (`BoundingBox`).
    let from = (
        BlockPos::new(begin.x.min(end.x), begin.y.min(end.y), begin.z.min(end.z)),
        BlockPos::new(begin.x.max(end.x), begin.y.max(end.y), begin.z.max(end.z)),
    );
    // `destPos.offset(from.getLength())` (`CloneCommands`);
    // `getLength()` is `max - min` (`BoundingBox`).
    let len = (from.1.x - from.0.x, from.1.y - from.0.y, from.1.z - from.0.z);
    let dest = (
        destination,
        BlockPos::new(destination.x + len.0, destination.y + len.1, destination.z + len.2),
    );
    // `BlockPosArgument.getLoadedBlockPos` on the three typed arguments, in argument order
    // (`CloneCommands`, evaluated as `clone(...)`'s arguments before the body runs): residency,
    // then the out-of-world check (`BlockPosArgument`). These run before the overlap and area checks.
    world_cmds::check_loaded_in(ctx, begin, src_level)?;
    world_cmds::check_loaded_in(ctx, end, src_level)?;
    world_cmds::check_loaded_in(ctx, destination, dst_level)?;
    if !mode.can_overlap() && src_level == dst_level && intersects(from, dest) {
        return Err(lang_msg("commands.clone.overlap", &[]));
    }

    let span = |lo: i32, hi: i32| i64::from(hi) - i64::from(lo) + 1;
    let area = span(from.0.x, from.1.x)
        .saturating_mul(span(from.0.y, from.1.y))
        .saturating_mul(span(from.0.z, from.1.z));
    let limit = beichen_world::gamerules::get_int(&ctx.server.core().gamerules, "max_block_modifications");
    if area > limit {
        return Err(lang_msg(
            "commands.clone.toobig",
            &[&limit.to_string(), &area.to_string()],
        ));
    }

    // `CloneCommands.clone` (`CloneCommands`): `fromDimension.hasChunksAt(startPos, endPos) ||
    // toDimension.hasChunksAt(destPos, destEndPos)` — EVERY chunk column the span covers must be resident
    // (`LevelReader`), on the TYPED positions: a backwards-typed span
    // iterates no columns and passes, as in vanilla. Residency only; the message is the same as the position check.
    if !has_chunks_at(ctx, begin, end, src_level) || !has_chunks_at(ctx, destination, dest.1, dst_level) {
        return Err(lang_msg("argument.pos.unloaded", &[]));
    }
    // The copy loop never re-checks a chunk either: every cell goes through `getBlockState`/`setBlock`,
    // each a blocking `getChunk` on a cold chunk (`Level`). A
    // backwards-typed span passed the check above without one, so the interior is generated here, on the
    // command's tick, as vanilla's cell reads would.
    // A span chunk that does not load fails the clone before anything is written: both spans load first.
    let src_chunks = world_cmds::chunks_in_span(from.0, from.1);
    let dst_chunks = world_cmds::chunks_in_span(dest.0, dest.1);
    ctx.server.load_chunks_for_command(src_level, &src_chunks).map_err(world_cmds::chunk_load_failure)?;
    ctx.server.load_chunks_for_command(dst_level, &dst_chunks).map_err(world_cmds::chunk_load_failure)?;

    let mut solid: Vec<CloneBlockInfo> = Vec::new();
    let mut block_entities: Vec<CloneBlockInfo> = Vec::new();
    let mut other: Vec<CloneBlockInfo> = Vec::new();
    let mut clear: std::collections::VecDeque<BlockPos> = std::collections::VecDeque::new();
    let offset = (dest.0.x - from.0.x, dest.0.y - from.0.y, dest.0.z - from.0.z);

    for z in from.0.z..=from.1.z {
        for y in from.0.y..=from.1.y {
            for x in from.0.x..=from.1.x {
                let source_pos = BlockPos::new(x, y, z);
                let state = ctx.server.get_block(src_level, source_pos);
                let keep = match pred {
                    Pred::All => true,
                    Pred::Air => !state.is_air(),
                    Pred::Filter => filter
                        .as_ref()
                        .is_some_and(|f| f.matches(ctx.server, src_level, source_pos)),
                };
                if !keep {
                    continue;
                }
                let destination_pos = BlockPos::new(x + offset.0, y + offset.1, z + offset.2);
                let previous = ctx.server.get_block(dst_level, destination_pos);
                match ctx.server.level(src_level).world.live_block_entity(source_pos).map(|be| be.into_owned()) {
                    Some(be) => {
                        block_entities.push(CloneBlockInfo {
                            pos: destination_pos,
                            state,
                            block_entity: Some(be),
                            previous_state_at_destination: previous,
                        });
                        clear.push_back(source_pos);
                    }
                    None if !state.physics().solid_render
                        && !state.physics().is_collision_shape_full_block =>
                    {
                        other.push(CloneBlockInfo {
                            pos: destination_pos,
                            state,
                            block_entity: None,
                            previous_state_at_destination: previous,
                        });
                        clear.push_front(source_pos);
                    }
                    None => {
                        solid.push(CloneBlockInfo {
                            pos: destination_pos,
                            state,
                            block_entity: None,
                            previous_state_at_destination: previous,
                        });
                        clear.push_back(source_pos);
                    }
                }
            }
        }
    }

    let default_flags = 2 | if strict { SKIP_ALL } else { 0 };
    let barrier = block::Block::from_name("minecraft:barrier").map(|b| b.default_state());
    if mode == Mode::Move {
        if let Some(barrier) = barrier {
            for pos in clear.iter().copied() {
                ctx.server.set_block(src_level, pos, barrier, default_flags | SKIP_ALL);
            }
        }
        // `standardUpdateFlags = strict ? defaultUpdateFlags : 3`
        // (`CloneCommands`).
        let standard = if strict { default_flags } else { 3 };
        for pos in clear.iter().copied() {
            ctx.server.set_block(src_level, pos, BlockState::AIR, standard);
        }
    }

    let mut infos: Vec<CloneBlockInfo> = Vec::new();
    infos.append(&mut solid);
    // `blockInfoList` order (`CloneCommands`): solid, then the
    // block entities, then the non-full remainder. The block-entity pass
    // below indexes that slice — `append` drains the source vec.
    let be_start = infos.len();
    infos.append(&mut block_entities);
    let be_end = infos.len();
    infos.append(&mut other);
    let reverse: Vec<usize> = (0..infos.len()).rev().collect();

    if let Some(barrier) = barrier {
        for &k in &reverse {
            ctx.server
                .set_block(dst_level, infos[k].pos, barrier, default_flags | SKIP_ALL);
        }
    }
    let mut count = 0i64;
    for info in &infos {
        if ctx.server.set_block(dst_level, info.pos, info.state, default_flags).is_some() {
            count += 1;
        }
    }

    // `blockEntitiesList` pass (`CloneCommands`):
    // `loadCustomOnly` + `setComponents` + `setChanged`, then the state write
    // again so the block entity is re-created on the planted state.
    if be_end > be_start {
        for info in &infos[be_start..be_end] {
            let Some(source_be) = &info.block_entity else { continue };
            // Our stored compound is the full record (`saveWithFullMetadata`
            // shape), so re-stamp the destination coordinates instead of the
            // dropped `id`/`SaveMetadata` half of `saveCustomOnly`
            // (`BlockEntity`).
            let mut be = source_be.clone();
            be.insert("x", mc_nbt::Tag::Int(info.pos.x));
            be.insert("y", mc_nbt::Tag::Int(info.pos.y));
            be.insert("z", mc_nbt::Tag::Int(info.pos.z));
            if be.get_str("id").is_none() {
                if let Some(id) = info.state.block().block_entity_type() {
                    be.insert("id", mc_nbt::Tag::String(id.to_string()));
                }
            }
            // `CloneCommands`: the destination gets a barrier, then the block, and the copied
            // tag loads into that NEW block entity (`loadCustomOnly`), so the replacement is a fresh load
            // that re-registers every runtime block-entity list, before the block write.
            let world = &mut ctx.server.level_mut(dst_level).world;
            world.replace_block_entity(info.pos, be.clone(), beichen_world::state::BlockEntityLoad::Fresh);
            ctx.server.set_block(dst_level, info.pos, info.state, default_flags);
        }
    }

    // Non-strict tail: `updateNeighboursOnBlockSet` per copied position in
    // reverse order (`CloneCommands`).
    if !strict {
        for &k in &reverse {
            let info = &infos[k];
            ctx.server.update_neighbours_on_block_set(
                dst_level,
                info.pos,
                info.previous_state_at_destination,
            );
        }
    }

    // `toDimension.getBlockTicks().copyAreaFrom(fromDimension.getBlockTicks(), from, offset)`
    // (`CloneCommands`). An unpromoted source chunk keeps its ticks in `chunk.block_ticks`
    // (`LevelChunkTicks`' saved half); they are part of the source queue and must be copied too.
    let mut snapshot = ctx
        .server
        .level(src_level)
        .world_ticks
        .blocks
        .ticks_in_area(from.0, from.1);
    let mut dormant_sub = 0i64;
    for cp in &src_chunks {
        let Some(lc) = ctx.server.level(src_level).world.chunk(*cp) else { continue };
        for tick in &lc.chunk.block_ticks {
            let p = tick.pos;
            if p.x < from.0.x || p.x > from.1.x || p.y < from.0.y || p.y > from.1.y || p.z < from.0.z || p.z > from.1.z {
                continue;
            }
            let Some(block) = block::Block::from_name(&tick.name) else { continue };
            let now = ctx.server.level(src_level).world_ticks.game_time();
            let sub = dormant_sub;
            dormant_sub += 1;
            snapshot.push((p, block, now.wrapping_add(tick.delay as i64), tick.priority, sub));
        }
    }
    if !snapshot.is_empty() {
        let now = ctx.server.level(dst_level).world_ticks.game_time();
        let level = &mut ctx.server.level_mut(dst_level);
        let world = &level.world;
        let blocks = &mut level.world_ticks.blocks;
        blocks.add_copied_ticks(snapshot, offset, now, |pos, block| {
            world.has_saved_block_tick(pos, block)
        });
    }

    if count == 0 {
        return Err(lang_msg("commands.clone.failed", &[]));
    }
    // `sendSuccess(..., true)` and `return count` (`CloneCommands`). The console reply is
    // `send_success`'s own line — queuing it again would print it twice.
    player_cmds::send_success(
        ctx,
        mc_protocol::text::Text::translatable_with(
            "commands.clone.success",
            vec![mc_protocol::text::Text::literal(count.to_string())],
        ),
    );
    ctx.result = Some((true, count as i32));
    Ok(())
}

/// `DimensionArgument.getDimension` (`DimensionArgument`).
fn resolve_dimension(ctx: &CommandCtx, dim: &str) -> Result<beichen_state::level::LevelId, String> {
    let id: mc_protocol::Identifier = dim
        .parse()
        .map_err(|_| lang_msg("argument.dimension.invalid", &[dim]))?;
    ctx.server
        .worlds().levels
        .iter()
        .find(|l| l.dimension == id)
        .map(|l| l.id)
        .ok_or_else(|| lang_msg("argument.dimension.invalid", &[dim]))
}

/// `LevelReader.hasChunksAt(pos0, pos1)` (`LevelReader`) on the TYPED
/// positions: first the Y span must overlap the build height (`y1 >= minY && y0 <= maxY` — note vanilla uses
/// the typed ends, not the normalized ones), then every chunk column `blockToSectionCoord` covers must be
/// resident. `hasChunk` is a residency test, never a load. A backwards-typed horizontal span iterates no
/// columns and passes, exactly like vanilla's `for (chunkX = x0 >> 4; chunkX <= x1 >> 4; …)`.
fn has_chunks_at(ctx: &CommandCtx, pos0: BlockPos, pos1: BlockPos, level: beichen_state::level::LevelId) -> bool {
    let spec = &ctx.server.level(level).spec;
    // `getMaxY()` is inclusive; `spec.max_y` is the exclusive ceiling.
    if pos1.y < spec.min_y || pos0.y > spec.max_y - 1 {
        return false;
    }
    let world = &ctx.server.level(level).world;
    for cx in (pos0.x >> 4)..=(pos1.x >> 4) {
        for cz in (pos0.z >> 4)..=(pos1.z >> 4) {
            if world.chunk(mc_data::math::ChunkPos::new(cx, cz)).is_none() {
                return false;
            }
        }
    }
    true
}

/// `BoundingBox.intersects` (`BoundingBox`).
fn intersects(a: (BlockPos, BlockPos), b: (BlockPos, BlockPos)) -> bool {
    a.1.x >= b.0.x
        && a.0.x <= b.1.x
        && a.1.z >= b.0.z
        && a.0.z <= b.1.z
        && a.1.y >= b.0.y
        && a.0.y <= b.1.y
}
