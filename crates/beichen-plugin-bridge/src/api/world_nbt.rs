//! Host implementation of `beichenmc:world-nbt@0.1.0` — generic, capability-gated
//! block-entity NBT, biome painting, entity NBT spawn/merge/lookup, passengers,
//! markers, block ticking, block-change acks, and movement-check bypass.
//!
//! Requires `[world-nbt] allow = true` in the plugin manifest.

use std::collections::HashSet;

use beichen_plugin_host::biome_blocks::beichenmc::biome_blocks::biome_blocks as bb;
use beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt as wn;
use beichen_world::state::BlockEntityLoad;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, Tag};

use beichen_player::conn::ConnExt;

use super::super::ctx::{ServerCtx, uuid_by_any};
use super::level_id_for;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

const MAX_BE_BATCH: usize = 4_096;
const MAX_BIOME_BATCH: usize = 65_536;
const MAX_TICK_BATCH: usize = 8_192;

fn decode_compound_any(bytes: &[u8]) -> Option<Compound> {
    if bytes.is_empty() {
        return None;
    }
    // Try named binary NBT first (`NbtIo.write` format: tag=10, u16 name_len, name, payload),
    // falling back to MC 1.20.2+ nameless network NBT (`read_network`).
    if let Ok((_, c)) = mc_nbt::binary::read_named(bytes) {
        return Some(c);
    }
    let mut slice = bytes;
    if let Ok(Tag::Compound(c)) = mc_nbt::binary::read_network(&mut slice) {
        return Some(c);
    }
    None
}

fn encode_named_compound(tag: &Compound) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    mc_nbt::binary::write_named("", tag, &mut out).ok()?;
    Some(out)
}

fn encode_network_compound(tag: &Compound) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    mc_nbt::binary::write_network(&Tag::Compound(tag.clone()), &mut out).ok()?;
    Some(out)
}

fn check_cap(ctx: &mut ServerCtx) -> bool {
    if ctx.state.world_nbt {
        return true;
    }
    if !ctx.state.world_nbt_warned {
        ctx.state.world_nbt_warned = true;
        tracing::warn!(
            "[{}] world-nbt call refused: manifest needs [world-nbt] allow = true",
            ctx.plugin
        );
    }
    false
}

fn resend_biomes_for_chunks(
    server: &dyn beichen_state::hooks::HostOps,
    level: beichen_state::level::LevelId,
    chunks: &[ChunkPos],
) {
    if chunks.is_empty() {
        return;
    }
    let payloads: Vec<mc_protocol::packets::play_clientbound_world::ChunkBiomeData> = chunks
        .iter()
        .filter_map(|cp| {
            server.level(level).world.biome_payload(*cp).map(|buffer| {
                mc_protocol::packets::play_clientbound_world::ChunkBiomeData {
                    x: cp.x,
                    z: cp.z,
                    buffer,
                }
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
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        if chunks.iter().any(|cp| p.is_chunk_tracked(*cp)) {
            p.conn.send_shared(
                mc_protocol::packets::play_clientbound_world::ChunksBiomes::ID,
                body.clone(),
            );
        }
    }
}

impl wn::Host for ServerCtx {
    fn get_block_entities(
        &mut self,
        world: String,
        positions: Vec<wn::BlockPos>,
    ) -> R<Vec<Option<Vec<u8>>>> {
        if !check_cap(self) {
            return Ok(vec![None; positions.len()]);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(vec![None; positions.len()]);
        };
        let mut out = Vec::with_capacity(positions.len().min(MAX_BE_BATCH));
        for p in positions.into_iter().take(MAX_BE_BATCH) {
            let bp = BlockPos::new(p.x, p.y, p.z);
            let bytes = api
                .server
                .level(level)
                .world
                .live_block_entity(bp)
                .and_then(|c| encode_named_compound(c.as_ref()));
            out.push(bytes);
        }
        Ok(out)
    }

    fn get_section_block_entities(
        &mut self,
        world: String,
        sx: i32,
        sy: i32,
        sz: i32,
    ) -> R<Vec<(wn::BlockPos, Vec<u8>)>> {
        if !check_cap(self) {
            return Ok(Vec::new());
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        let cp = ChunkPos::new(sx, sz);
        let positions: Vec<BlockPos> = match api.server.level(level).world.chunk(cp) {
            Some(loaded) => loaded
                .chunk
                .block_entity_positions()
                .into_iter()
                .filter(|bp| (bp.y >> 4) == sy)
                .collect(),
            None => return Ok(Vec::new()),
        };
        let mut out = Vec::with_capacity(positions.len());
        for bp in positions {
            if let Some(c) = api.server.level(level).world.live_block_entity(bp)
                && let Some(bytes) = encode_named_compound(c.as_ref())
            {
                out.push((
                    wn::BlockPos {
                        x: bp.x,
                        y: bp.y,
                        z: bp.z,
                    },
                    bytes,
                ));
            }
        }
        Ok(out)
    }

    fn set_block_entities(
        &mut self,
        world: String,
        entries: Vec<(wn::BlockPos, Vec<u8>)>,
    ) -> R<u32> {
        if !check_cap(self) {
            return Ok(0);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        let mut written = 0u32;
        for (p, raw) in entries.into_iter().take(MAX_BE_BATCH) {
            let bp = BlockPos::new(p.x, p.y, p.z);
            let cp = ChunkPos::new(bp.x >> 4, bp.z >> 4);
            if api.server.level(level).world.chunk(cp).is_none() {
                continue;
            }
            let Some(mut tag) = decode_compound_any(&raw) else {
                continue;
            };
            // Ensure `x`, `y`, `z`, and `id` match the live block at `bp` so Vanilla & clients accept it.
            let state = api.server.level(level).world.block_state(bp);
            let Some(be_type) = state.block().block_entity_type() else {
                continue;
            };
            tag.insert("id", Tag::String(be_type.to_string()));
            tag.insert("x", Tag::Int(bp.x));
            tag.insert("y", Tag::Int(bp.y));
            tag.insert("z", Tag::Int(bp.z));
            api.server.level_mut(level).world.replace_block_entity(
                bp,
                tag.clone(),
                BlockEntityLoad::Fresh,
            );
            api.server.broadcast_block_entity( level, bp, tag);
            written += 1;
        }
        Ok(written)
    }

    fn set_biomes(&mut self, world: String, entries: Vec<(wn::BlockPos, String)>) -> R<u32> {
        if !check_cap(self) {
            return Ok(0);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        let mut changed = 0u32;
        let mut dirty_chunks: HashSet<ChunkPos> = HashSet::new();
        for (qpos, biome_name) in entries.into_iter().take(MAX_BIOME_BATCH) {
            let ns = if biome_name.contains(':') {
                biome_name
            } else {
                format!("minecraft:{biome_name}")
            };
            let Some(bid) = mc_data::synced::biome_id(&ns) else {
                continue;
            };
            // Frozen WIT contract passes quart coordinates `(qx, qy, qz)`; paint the
            // full 4×4×4 block cube in MC 26.4's 16×16×16 biome container.
            if api
                .server
                .level_mut(level)
                .world
                .set_biome_quart(qpos.x, qpos.y, qpos.z, bid)
            {
                changed += 1;
                dirty_chunks.insert(ChunkPos::new(qpos.x >> 2, qpos.z >> 2));
            }
        }
        if !dirty_chunks.is_empty() {
            let list: Vec<ChunkPos> = dirty_chunks.into_iter().collect();
            resend_biomes_for_chunks(api.server, level, &list);
        }
        Ok(changed)
    }

    fn get_entity_nbt(&mut self, world: String, uuid_str: String) -> R<Option<Vec<u8>>> {
        if !check_cap(self) {
            return Ok(None);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let Ok(uuid) = uuid::Uuid::parse_str(&uuid_str) else {
            return Ok(None);
        };
        let Some(eid) = api.server.find_entity_by_uuid(uuid) else {
            return Ok(None);
        };
        if api.server.players().players.contains_key(&eid) {
            return Ok(None);
        }
        let Some(ent) = api.server.entity_of(eid) else {
            return Ok(None);
        };
        if ent.level != level {
            return Ok(None);
        }
        let tag = beichen_player::entity::nbt::entity_tree_to_nbt(ent, &|id| {
            api.server.entity_of(id)
        });
        Ok(encode_network_compound(&tag))
    }

    fn spawn_entity_nbt(
        &mut self,
        world: String,
        uuid_str: String,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        copy_from: Option<String>,
        nbt: Vec<u8>,
    ) -> R<Option<i32>> {
        if !check_cap(self) {
            return Ok(None);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let Ok(req_uuid) = uuid::Uuid::parse_str(&uuid_str) else {
            return Ok(None);
        };
        if api.server.find_entity_by_uuid(req_uuid).is_some() {
            return Ok(None);
        }
        let Some((pos, yaw, pitch)) = super::plugin_location(Vec3::new(x, y, z), yaw, pitch) else {
            return Ok(None);
        };
        let mut tag = if let Some(src_uuid_str) = copy_from
            && let Ok(src_uuid) = uuid::Uuid::parse_str(&src_uuid_str)
            && let Some(src_eid) = api.server.find_entity_by_uuid(src_uuid)
            && !api.server.players().players.contains_key(&src_eid)
            && let Some(src_ent) = api.server.entity_of(src_eid)
            && src_ent.level == level
        {
            let mut cloned = beichen_player::entity::nbt::entity_to_nbt(src_ent);
            cloned.remove("UUID");
            cloned.remove("Passengers");
            cloned.remove("Pos");
            cloned.remove("Rotation");
            cloned
        } else {
            Compound::new()
        };
        if let Some(overlay) = decode_compound_any(&nbt) {
            merge_compound_into(&mut tag, &overlay);
        }
        let Some(id_str) = tag.get_str("id").map(str::to_string) else {
            return Ok(None);
        };
        let norm = if id_str.contains(':') {
            id_str
        } else {
            format!("minecraft:{id_str}")
        };
        if norm == "minecraft:player" {
            return Ok(None);
        }
        // Stamp requested UUID and rotation into NBT before summoning.
        let bytes = req_uuid.as_bytes();
        let ints = vec![
            i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            i32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        ];
        tag.insert("UUID", Tag::IntArray(ints));
        if !tag.contains_key("Rotation") {
            tag.insert(
                "Rotation",
                Tag::List(mc_nbt::List::from_vec(vec![
                    Tag::Float(yaw),
                    Tag::Float(pitch),
                ])),
            );
        }
        match api.server.summon_entity_from_nbt(level, &norm, pos, &tag) {
            Ok(eid) => {
                if let Some(ent) = api.server.entity_of_mut(eid) {
                    ent.uuid = req_uuid;
                    ent.y_rot = yaw;
                    ent.x_rot = pitch;
                }
                api.server.players_mut().tracker.mark_dirty(eid);
                Ok(Some(eid))
            }
            Err(_) => Ok(None),
        }
    }

    fn merge_entity_nbt(
        &mut self,
        world: String,
        uuid_str: String,
        has_move: bool,
        rel_flags: u8,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        nbt: Vec<u8>,
    ) -> R<bool> {
        if !check_cap(self) {
            return Ok(false);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let Ok(uuid) = uuid::Uuid::parse_str(&uuid_str) else {
            return Ok(false);
        };
        let Some(eid) = api.server.find_entity_by_uuid(uuid) else {
            return Ok(false);
        };
        if api.server.players().players.contains_key(&eid) {
            return Ok(false);
        }
        let Some((cur_level, cur_pos, cur_vel, cur_yaw, cur_pitch)) = api
            .server
            .entity_of(eid)
            .map(|e| (e.level, e.pos, e.vel, e.y_rot, e.x_rot))
        else {
            return Ok(false);
        };
        if cur_level != level {
            return Ok(false);
        }

        // Apply NBT merge first (if non-empty) so explicit `has_move` position wins cleanly.
        if !nbt.is_empty()
            && let Some(mut merge_tag) = decode_compound_any(&nbt)
        {
            merge_tag.remove("UUID");
            merge_tag.remove("Dimension");
            merge_tag.remove("id");
            if !merge_tag.is_empty() {
                let _ = api.server.load_nbt_into_entity(eid, &merge_tag);
            }
        }

        if has_move {
            let nx = if (rel_flags & 0x01) != 0 { cur_pos.x + x } else { x };
            let ny = if (rel_flags & 0x02) != 0 { cur_pos.y + y } else { y };
            let nz = if (rel_flags & 0x04) != 0 { cur_pos.z + z } else { z };
            let nyaw = if (rel_flags & 0x08) != 0 { cur_yaw + yaw } else { yaw };
            let npitch = if (rel_flags & 0x10) != 0 { cur_pitch + pitch } else { pitch };
            if let Some((pos, nyaw, npitch)) =
                super::plugin_location(Vec3::new(nx, ny, nz), nyaw, npitch)
            {
                let _ = api.server.move_entity_across(
                    eid,
                    level,
                    level,
                    pos,
                    cur_vel,
                    Some((nyaw, npitch)),
                    false,
                    None,
                    false,
                );
                api.server.players_mut().tracker.mark_dirty(eid);
            }
        }
        Ok(true)
    }

    fn set_entity_passengers(
        &mut self,
        world: String,
        vehicle_uuid: String,
        op: u8,
        passenger_uuids: Vec<String>,
    ) -> R<bool> {
        if !check_cap(self) {
            return Ok(false);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let Ok(v_uuid) = uuid::Uuid::parse_str(&vehicle_uuid) else {
            return Ok(false);
        };
        let Some(vehicle_eid) = api.server.find_entity_by_uuid(v_uuid) else {
            return Ok(false);
        };
        if api.server.players().players.contains_key(&vehicle_eid) {
            return Ok(false);
        }
        if api.server.entity_of(vehicle_eid).is_none_or(|e| e.level != level) {
            return Ok(false);
        }
        match op {
            1 => {
                api.server.passenger_op(beichen_state::hooks::PassengerOp::EjectPassengers { vehicle: vehicle_eid });
                Ok(true)
            }
            2 => {
                for pu in passenger_uuids {
                    let Ok(p_uuid) = uuid::Uuid::parse_str(&pu) else { continue };
                    let Some(p_eid) = api.server.find_entity_by_uuid(p_uuid) else { continue };
                    if p_eid == vehicle_eid || api.server.players().players.contains_key(&p_eid) {
                        continue;
                    }
                    if api.server.entity_of(p_eid).is_none_or(|e| e.level != level) {
                        continue;
                    }
                    let _ = api.server.passenger_op(beichen_state::hooks::PassengerOp::RemountForced {
                        passenger: p_eid,
                        vehicle: vehicle_eid,
                    });
                }
                Ok(true)
            }
            3 => {
                for pu in passenger_uuids {
                    let Ok(p_uuid) = uuid::Uuid::parse_str(&pu) else { continue };
                    let Some(p_eid) = api.server.find_entity_by_uuid(p_uuid) else { continue };
                    if api.server.vehicle_of(p_eid) == Some(vehicle_eid) {
                        api.server.passenger_op(beichen_state::hooks::PassengerOp::Dismount { entity: p_eid });
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn delete_entity_by_uuid(&mut self, world: String, uuid_str: String) -> R<bool> {
        if !check_cap(self) {
            return Ok(false);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let Ok(uuid) = uuid::Uuid::parse_str(&uuid_str) else {
            return Ok(false);
        };
        let Some(eid) = api.server.find_entity_by_uuid(uuid) else {
            return Ok(false);
        };
        if api.server.players().players.contains_key(&eid) {
            return Ok(false);
        }
        if api.server.entity_of(eid).is_none_or(|e| e.level != level) {
            return Ok(false);
        }
        api.server.remove_entity_with_cause(
            eid,
            beichen_player::entity::store::RemovalCause::Plugin,
        );
        Ok(true)
    }

    fn list_markers(&mut self, world: String) -> R<Vec<wn::EntityNbtInfo>> {
        if !check_cap(self) {
            return Ok(Vec::new());
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for ent in api.server.level(level).entities.iter() {
            if ent.removed || ent.kind.type_name() != "minecraft:marker" {
                continue;
            }
            let tag = beichen_player::entity::nbt::entity_to_nbt(ent);
            let nbt = encode_network_compound(&tag).unwrap_or_default();
            out.push(wn::EntityNbtInfo {
                uuid: ent.uuid.to_string(),
                kind: ent.kind.type_name().to_string(),
                x: ent.pos.x,
                y: ent.pos.y,
                z: ent.pos.z,
                nbt,
            });
        }
        Ok(out)
    }

    fn tick_blocks(&mut self, world: String, positions: Vec<wn::BlockPos>) -> R<u32> {
        if !check_cap(self) {
            return Ok(0);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        let mut ticked = 0u32;
        for p in positions.into_iter().take(MAX_TICK_BATCH) {
            let bp = BlockPos::new(p.x, p.y, p.z);
            let state = api.server.get_block(level, bp);
            if state.0 == 0 {
                continue;
            }
            api.server.update_neighbours_on_block_set(level, bp, state);
            ticked += 1;
        }
        Ok(ticked)
    }

    fn ack_block_changes(&mut self, player: String, sequence: i32) -> R<()> {
        if !check_cap(self) || sequence < 0 {
            return Ok(());
        }
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        if let Some(&eid) = api.server.players().player_uuid_index.get(&uuid) {
            api.server.ack_block_changes_up_to( eid, sequence);
        }
        Ok(())
    }

    fn set_movement_bypass(&mut self, player: String, bypass: bool) -> R<()> {
        if !check_cap(self) {
            return Ok(());
        }
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player)
            .or_else(|| uuid::Uuid::parse_str(&player).ok())
        else {
            return Ok(());
        };
        if bypass {
            api.server.players_mut().movement_bypass_players.insert(uuid);
        } else {
            api.server.players_mut().movement_bypass_players.remove(&uuid);
        }
        Ok(())
    }
}

impl bb::Host for ServerCtx {
    fn set_biome_blocks(
        &mut self,
        world: String,
        entries: Vec<(bb::BlockPos, String)>,
    ) -> R<u32> {
        beichen_plugin_host::stats::name_host_call("biome_blocks.set_biome_blocks");
        if !check_cap(self) {
            return Ok(0);
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        let mut changed = 0u32;
        let mut dirty_chunks: HashSet<ChunkPos> = HashSet::new();
        for (pos, biome_name) in entries.into_iter().take(MAX_BIOME_BATCH) {
            let ns = if biome_name.contains(':') {
                biome_name
            } else {
                format!("minecraft:{biome_name}")
            };
            let Some(bid) = mc_data::synced::biome_id(&ns) else {
                continue;
            };
            if api
                .server
                .level_mut(level)
                .world
                .set_biome(BlockPos::new(pos.x, pos.y, pos.z), bid)
            {
                changed += 1;
                dirty_chunks.insert(ChunkPos::new(pos.x >> 4, pos.z >> 4));
            }
        }
        if !dirty_chunks.is_empty() {
            let list: Vec<ChunkPos> = dirty_chunks.into_iter().collect();
            resend_biomes_for_chunks(api.server, level, &list);
        }
        Ok(changed)
    }
}

/// Recursive NBT compound merge (`CompoundTag.merge` semantics).
fn merge_compound_into(dst: &mut Compound, src: &Compound) {
    for (k, v) in src.iter() {
        if let Tag::Compound(src_c) = v
            && let Some(Tag::Compound(dst_c)) = dst.get_mut(k)
        {
            merge_compound_into(dst_c, src_c);
            continue;
        }
        dst.insert(k, v.clone());
    }
}
