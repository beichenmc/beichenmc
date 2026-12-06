//! `/fillbiome` — vanilla `FillBiomeCommand`.
//!
//! `fillbiome <from> <to> <biome> [replace <filter>]` — the box is quantized
//! to the 4×4×4 biome cells (`QuartPos`), every cell inside the
//! quantized box whose current biome passes the filter becomes the target
//! biome, and the touched chunks get one `ClientboundChunksBiomesPacket`
//! (`ChunkMap.resendBiomesForChunks`).

use beichen_player::conn::ConnExt;
use mc_data::math::{BlockPos, ChunkPos};

use crate::{lang_msg, player_cmds, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`FillBiomeCommand`).
const OP: u8 = 2;

/// `FillBiomeCommand.quantize(int)` (FillBiomeCommand): `QuartPos.toBlock(QuartPos.fromBlock(c))`,
/// the floor to the 4-block biome grid. The `BlockPos` form is applied per axis by the caller.
fn quantize(c: i32) -> i32 {
    (c >> 2) << 2
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/fillbiome` (`FillBiomeCommand.register`, `FillBiomeCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("fillbiome");
    d.require(root, OP); // FillBiomeCommand
    let from = d.child(root, arg("from", ArgumentKind::BlockPos), OP);
    let to = d.child(from, arg("to", ArgumentKind::BlockPos), OP);
    let biome = d.child(to, arg("biome", ArgumentKind::Resource { registry: "minecraft:worldgen/biome" }), OP);
    d.on(biome, OP, |ctx| fill(ctx, None));
    let replace = d.child(biome, literal("replace"), OP);
    let filter = d.child(
        replace,
        arg("filter", ArgumentKind::ResourceOrTag { registry: "minecraft:worldgen/biome" }),
        OP,
    );
    d.on(filter, OP, |ctx| fill(ctx, Some(())));
}

/// `ResourceArgument.getResource(…, Registries.BIOME)` — the biome id of a
/// `minecraft:worldgen/biome` entry name (`ResourceArgument`).
fn biome_id(name: &str) -> Option<u16> {
    let ns = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    mc_data::synced::biome_id(&ns)
}

/// `ResourceOrTagArgument.getResourceOrTag` — the accepted id set: one biome
/// or every member of a `#tag`.
pub(crate) fn biome_filter(raw: &str) -> Result<Vec<u16>, String> {
    if let Some(tag) = raw.strip_prefix('#') {
        let tag = tag.strip_prefix("minecraft:").unwrap_or(tag);
        let ids = mc_data::tags::get("minecraft:worldgen/biome", tag)
            .ok_or_else(|| lang_msg("argument.resource_tag.not_found", &[tag, "minecraft:worldgen/biome"]))?;
        return Ok(ids.iter().filter_map(|&id| u16::try_from(id).ok()).collect());
    }
    let id = biome_id(raw)
        .ok_or_else(|| lang_msg("argument.resource.not_found", &[raw, "minecraft:worldgen/biome"]))?;
    Ok(vec![id])
}

/// `FillBiomeCommand.fill` (`FillBiomeCommand`).
fn fill(ctx: &mut CommandCtx, filtered: Option<()>) -> Result<(), String> {
    let a = ctx.parsed.args.clone();
    // Capture order: `from`, `to`, `biome`, optional `filter`.
    let level = ctx.source_level();
    let from_raw = world_cmds::parse_block_pos_at(ctx, &a[0..3], level)?;
    let to_raw = world_cmds::parse_block_pos_at(ctx, &a[3..6], level)?;
    // `BlockPosArgument.getLoadedBlockPos` on both corners
    // (`FillBiomeCommand`).
    world_cmds::check_loaded_in(ctx, from_raw, level)?;
    world_cmds::check_loaded_in(ctx, to_raw, level)?;
    let target = biome_id(&a[6])
        .ok_or_else(|| lang_msg("argument.resource.not_found", &[&a[6], "minecraft:worldgen/biome"]))?;
    let allowed: Option<Vec<u16>> = match filtered {
        Some(()) => Some(biome_filter(&a[7])?),
        None => None,
    };

    let from = BlockPos::new(quantize(from_raw.x), quantize(from_raw.y), quantize(from_raw.z));
    let to = BlockPos::new(quantize(to_raw.x), quantize(to_raw.y), quantize(to_raw.z));
    let min = BlockPos::new(from.x.min(to.x), from.y.min(to.y), from.z.min(to.z));
    let max = BlockPos::new(from.x.max(to.x), from.y.max(to.y), from.z.max(to.z));
    let span = |lo: i32, hi: i32| (hi - lo + 1) as i64;
    let volume = span(min.x, max.x) * span(min.y, max.y) * span(min.z, max.z);
    // `commands.fillbiome.toobig` (`FillBiomeCommand`).
    let limit = beichen_world::gamerules::get_int(&ctx.server.core().gamerules, "max_block_modifications");
    if volume > limit {
        return Err(lang_msg(
            "commands.fillbiome.toobig",
            &[&limit.to_string(), &volume.to_string()],
        ));
    }

    // `level.getChunk(chunkX, chunkZ, ChunkStatus.FULL, false)` for every
    // chunk of the box; a missing one is `argument.pos.unloaded`
    // (`FillBiomeCommand`).
    let (cx0, cx1) = (min.x >> 4, max.x >> 4);
    let (cz0, cz1) = (min.z >> 4, max.z >> 4);
    let mut chunks: Vec<ChunkPos> = Vec::new();
    for cz in cz0..=cz1 {
        for cx in cx0..=cx1 {
            let cp = ChunkPos::new(cx, cz);
            if ctx.server.level(level).world.chunk(cp).is_none() {
                return Err(lang_msg("argument.pos.unloaded", &[]));
            }
            chunks.push(cp);
        }
    }

    // `makeResolver` (`FillBiomeCommand`): only cells inside the quantized box whose current biome passes
    // the filter are replaced, and a cell counts only when its biome differs from the target. A chunk
    // joins the changed set on its first counted cell; `fillBiomesFromNoise` is then followed by `markUnsaved` for a
    // changed chunk and `iterator.remove()` for an unchanged one.
    let mut changed = 0i64;
    let mut changed_chunks: std::collections::HashSet<ChunkPos> = std::collections::HashSet::new();
    for y in (min.y..=max.y).step_by(4) {
        for z in (min.z..=max.z).step_by(4) {
            for x in (min.x..=max.x).step_by(4) {
                let pos = BlockPos::new(x, y, z);
                let Some(current) = ctx.server.level(level).world.biome_at(pos) else { continue };
                if let Some(allowed) = &allowed {
                    if !allowed.contains(&current) {
                        continue;
                    }
                }
                if current != target {
                    ctx.server.level_mut(level).world.set_biome(pos, target);
                    changed += 1;
                    changed_chunks.insert(ChunkPos::new(x >> 4, z >> 4));
                }
            }
        }
    }

    // `if (finalChangedCount > 0)` (`FillBiomeCommand`): nothing changed is `ERROR_NO_BIOMES_SET`,
    // with no resend and no success line.
    if changed == 0 {
        return Err(lang_msg("commands.fillbiome.no_changes", &[]));
    }

    // `level.getChunkSource().chunkMap.resendBiomesForChunks(chunks)` over the changed chunks only.
    chunks.retain(|cp| changed_chunks.contains(cp));
    resend_biomes(ctx, level, &chunks);

    // `sendSuccess(message, true)` (`FillBiomeCommand`) with the count line, and the command
    // returns `finalChangedCount`. One line: `send_success` already queues the console reply.
    player_cmds::send_success(
        ctx,
        mc_protocol::text::Text::translatable_with(
            "commands.fillbiome.success.count",
            vec![
                mc_protocol::text::Text::literal(changed.to_string()),
                mc_protocol::text::Text::literal(min.x.to_string()),
                mc_protocol::text::Text::literal(min.y.to_string()),
                mc_protocol::text::Text::literal(min.z.to_string()),
                mc_protocol::text::Text::literal(max.x.to_string()),
                mc_protocol::text::Text::literal(max.y.to_string()),
                mc_protocol::text::Text::literal(max.z.to_string()),
            ],
        ),
    );
    ctx.result = Some((true, changed as i32));
    Ok(())
}

/// `ChunkMap.resendBiomesForChunks` (`ChunkMap`, `ClientboundChunksBiomes.
/// Packet.forChunks`): one packet listing every changed chunk to the players
/// tracking each of them.
fn resend_biomes(ctx: &mut CommandCtx, level: beichen_state::level::LevelId, chunks: &[ChunkPos]) {
    if chunks.is_empty() {
        return;
    }
    let payloads: Vec<mc_protocol::packets::play_clientbound_world::ChunkBiomeData> = chunks
        .iter()
        .filter_map(|cp| {
            ctx.server
                .level(level)
                .world
                .biome_payload(*cp)
                .map(|buffer| mc_protocol::packets::play_clientbound_world::ChunkBiomeData {
                    x: cp.x,
                    z: cp.z,
                    buffer,
                })
        })
        .collect();
    if payloads.is_empty() {
        return;
    }
    let packet = mc_protocol::packets::play_clientbound_world::ChunksBiomes { chunks: payloads };
    let mut body = Vec::new();
    mc_protocol::Encode::encode(&packet, &mut body);
    let body = bytes::Bytes::from(body);
    let watched: Vec<ChunkPos> = chunks.to_vec();
    let mut seen: Vec<i32> = Vec::new();
    for p in ctx.server.players().players.values() {
        if p.level != level {
            continue;
        }
        if watched.iter().any(|cp| p.is_chunk_tracked(*cp)) && !seen.contains(&p.eid) {
            seen.push(p.eid);
            p.conn.send_shared(
                mc_protocol::packets::play_clientbound_world::ChunksBiomes::ID,
                body.clone(),
            );
        }
    }
}

