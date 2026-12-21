//! Host-side dispatcher invoked by native addons via [`HostHandle::call`].

use core::ffi::c_void;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use beichen_menu::recipes::{Ingredient, Recipe, ResultSpec};
use beichen_native_abi::*;
use beichen_player::conn::ConnExt;
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use beichen_player::{PermSnapshot, Player};
use beichen_state::hooks::{HostOps, MenuSyncOp, PassengerOp, PluginCommandSpec};
use beichen_state::level::LevelId;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::{ItemStack, Slot};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_protocol::{Decode, Encode};
use mc_rules::effects::{MobEffect, MobEffectInstance};
use mc_rules::explosion::BlockInteraction;
use uuid::Uuid;

use crate::{AddonHostState, ScopedHostCtx, addon_gui_owner};

/// FFI entry point for [`HostHandle::call`]. Catches panics so Rust unwinds never cross C ABI.
pub(crate) unsafe extern "C" fn host_call_trampoline(
    host_ctx: *mut c_void,
    op: u32,
    req_ptr: *const u8,
    req_len: usize,
    resp_cb: Option<WriteBytesFn>,
    resp_ctx: *mut c_void,
) -> i32 {
    if host_ctx.is_null() {
        return STATUS_ERR;
    }
    let req = if req_ptr.is_null() || req_len == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `req_ptr..req_ptr+req_len` is valid for this call.
        unsafe { std::slice::from_raw_parts(req_ptr, req_len) }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ScopedHostCtx` is valid on the tick thread for this synchronous callback.
        let scoped = unsafe { &mut *(host_ctx as *mut ScopedHostCtx) };
        let server = unsafe { scoped.server.as_mut() };
        let state = unsafe { &mut *scoped.state };
        handle_op(server, state, op, req, resp_cb, resp_ctx)
    }));
    match result {
        Ok(Ok(())) => STATUS_OK,
        Ok(Err(rc)) => rc,
        Err(_) => {
            tracing::error!("panic caught inside beichen-native-host dispatch (op={op})");
            STATUS_ERR
        }
    }
}

fn handle_op(
    server: &mut dyn HostOps,
    state: &mut AddonHostState,
    op: u32,
    req: &[u8],
    resp_cb: Option<WriteBytesFn>,
    resp_ctx: *mut c_void,
) -> Result<(), i32> {
    match op {
        HOST_OP_SEND_RAW_PACKET_BIN => {
            if req.len() < 8 {
                return Err(STATUS_ERR);
            }
            let eid = i32::from_le_bytes([req[0], req[1], req[2], req[3]]);
            let packet_id = i32::from_le_bytes([req[4], req[5], req[6], req[7]]);
            let body = Bytes::copy_from_slice(&req[8..]);
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send_shared(packet_id, body);
                Ok(())
            } else {
                Err(STATUS_ERR)
            }
        }
        HOST_OP_BROADCAST_RAW_PACKET_BIN => {
            if req.len() < 6 {
                return Err(STATUS_ERR);
            }
            let wlen = u16::from_le_bytes([req[0], req[1]]) as usize;
            if req.len() < 2 + wlen + 4 {
                return Err(STATUS_ERR);
            }
            let world = std::str::from_utf8(&req[2..2 + wlen]).map_err(|_| STATUS_ERR)?;
            let pid_off = 2 + wlen;
            let packet_id = i32::from_le_bytes([
                req[pid_off],
                req[pid_off + 1],
                req[pid_off + 2],
                req[pid_off + 3],
            ]);
            let body = Bytes::copy_from_slice(&req[pid_off + 4..]);
            if world.is_empty() {
                server.broadcast_raw(packet_id, body);
            } else if let Some(lvl) = resolve_level(server, world) {
                server.broadcast_to_level(lvl, packet_id, body);
            }
            Ok(())
        }
        HOST_OP_GET_BLOCK_STATE_ID_BIN | HOST_OP_GET_BLOCK_STATE_ID_IF_LOADED_BIN => {
            if req.len() < 14 {
                return Err(STATUS_ERR);
            }
            let wlen = u16::from_le_bytes([req[0], req[1]]) as usize;
            if req.len() < 2 + wlen + 12 {
                return Err(STATUS_ERR);
            }
            let world = std::str::from_utf8(&req[2..2 + wlen]).map_err(|_| STATUS_ERR)?;
            let o = 2 + wlen;
            let x = i32::from_le_bytes([req[o], req[o + 1], req[o + 2], req[o + 3]]);
            let y = i32::from_le_bytes([req[o + 4], req[o + 5], req[o + 6], req[o + 7]]);
            let z = i32::from_le_bytes([req[o + 8], req[o + 9], req[o + 10], req[o + 11]]);
            let id = resolve_level(server, world)
                .and_then(|lvl| {
                    let cp = ChunkPos::new(x >> 4, z >> 4);
                    // Never synchronously block the tick thread on chunk generation/IO;
                    // plugins that explicitly want chunk loading must use `RequestChunk`.
                    let w = &server.level(lvl).world;
                    if w.is_loaded(cp) {
                        Some(w.block_state(BlockPos::new(x, y, z)).0 as u32)
                    } else {
                        None
                    }
                })
                .unwrap_or(u32::MAX);
            // FT7: emit 4-byte stack buffer directly (zero heap Vec allocation).
            let out = id.to_le_bytes();
            unsafe { emit_bytes(resp_cb, resp_ctx, &out) };
            Ok(())
        }
        HOST_OP_SET_BLOCK_STATE_ID_BIN => {
            if req.len() < 19 {
                return Err(STATUS_ERR);
            }
            let wlen = u16::from_le_bytes([req[0], req[1]]) as usize;
            if req.len() < 2 + wlen + 17 {
                return Err(STATUS_ERR);
            }
            let world = std::str::from_utf8(&req[2..2 + wlen]).map_err(|_| STATUS_ERR)?;
            let o = 2 + wlen;
            let x = i32::from_le_bytes([req[o], req[o + 1], req[o + 2], req[o + 3]]);
            let y = i32::from_le_bytes([req[o + 4], req[o + 5], req[o + 6], req[o + 7]]);
            let z = i32::from_le_bytes([req[o + 8], req[o + 9], req[o + 10], req[o + 11]]);
            let state_id = u32::from_le_bytes([req[o + 12], req[o + 13], req[o + 14], req[o + 15]]);
            let flags = req[o + 16];
            let ok = resolve_level(server, world)
                .and_then(|lvl| BlockState::from_id(state_id as u16).map(|st| (lvl, st)))
                .map(|(lvl, st)| {
                    let pos = BlockPos::new(x, y, z);
                    let old = server.level(lvl).world.block_state(pos);
                    let changed = server.level_mut(lvl).world.set_block(pos, st);
                    if changed {
                        server.forget_replaced_container_counters(lvl);
                        server.queue_block_update(lvl, pos);
                        if (flags & 1) != 0 {
                            server.update_neighbours_on_block_set(lvl, pos, old);
                        }
                    }
                    changed
                })
                .unwrap_or(false);
            // FT7: emit 1-byte stack buffer directly (zero heap Vec allocation).
            let out = [u8::from(ok)];
            unsafe { emit_bytes(resp_cb, resp_ctx, &out) };
            Ok(())
        }
        HOST_OP_JSON => {
            let parsed: HostRequest = match serde_json::from_slice(req) {
                Ok(r) => r,
                Err(e) => {
                    let resp = HostResponse::Err {
                        message: format!("invalid json request: {e}"),
                    };
                    let bytes = serde_json::to_vec(&resp).unwrap_or_default();
                    if !bytes.is_empty() {
                        unsafe { emit_bytes(resp_cb, resp_ctx, &bytes) };
                    }
                    return Ok(());
                }
            };
            let resp = dispatch_json(server, state, parsed);
            let bytes = serde_json::to_vec(&resp).unwrap_or_default();
            if !bytes.is_empty() {
                unsafe { emit_bytes(resp_cb, resp_ctx, &bytes) };
            }
            Ok(())
        }
        _ => Err(STATUS_UNSUPPORTED),
    }
}

pub(crate) fn resolve_level(server: &dyn HostOps, world: &str) -> Option<LevelId> {
    if let Some(id) = server.level_by_dimension(world) {
        return Some(id);
    }
    let lower = world.to_ascii_lowercase();
    match lower.as_str() {
        "world" | "overworld" | "minecraft:overworld" => return Some(LevelId::OVERWORLD),
        "world_nether" | "the_nether" | "nether" | "minecraft:the_nether" => {
            return server.level_by_dimension("minecraft:the_nether");
        }
        "world_the_end" | "the_end" | "end" | "minecraft:the_end" => {
            return server.level_by_dimension("minecraft:the_end");
        }
        _ => {}
    }
    // Match custom level keys by bare path (`minecraft:<name>` or exact suffix).
    let prefixed = if lower.contains(':') {
        lower.clone()
    } else {
        format!("minecraft:{lower}")
    };
    if let Some(id) = server.level_by_dimension(&prefixed) {
        return Some(id);
    }
    for (idx, lvl) in server.worlds().levels.iter().enumerate() {
        let flat_name = format!("{}_{}", lvl.dimension.namespace, lvl.dimension.path);
        if lvl.dimension_name.eq_ignore_ascii_case(&lower)
            || lvl.dimension.path.eq_ignore_ascii_case(&lower)
            || flat_name.eq_ignore_ascii_case(&lower)
        {
            return Some(LevelId(idx as u8));
        }
    }
    None
}

pub(crate) fn normalize_dimension_type(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "normal" | "overworld" | "minecraft:overworld" => "minecraft:overworld".to_string(),
        "overworld_caves" | "minecraft:overworld_caves" => "minecraft:overworld_caves".to_string(),
        "nether" | "the_nether" | "minecraft:the_nether" => "minecraft:the_nether".to_string(),
        "end" | "the_end" | "minecraft:the_end" => "minecraft:the_end".to_string(),
        other if other.contains(':') => other.to_string(),
        other => format!("minecraft:{other}"),
    }
}

pub(crate) fn dimension_type_name(type_id: i32) -> String {
    if let Some(reg) = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:dimension_type")
        && let Some(&name) = reg.entries.get(type_id as usize)
    {
        return name.to_string();
    }
    match type_id {
        1 => "minecraft:overworld_caves".to_string(),
        2 => "minecraft:the_end".to_string(),
        3 => "minecraft:the_nether".to_string(),
        _ => "minecraft:overworld".to_string(),
    }
}

pub(crate) fn canonical_gamerule_name(raw: &str) -> String {
    let bare = beichen_world::gamerules::unnamespace(raw.trim());
    if beichen_world::gamerules::is_rule(bare) {
        return bare.to_string();
    }
    match bare.to_ascii_lowercase().as_str() {
        "pvp" => "pvp".to_string(),
        "keepinventory" => "keep_inventory".to_string(),
        "naturalregeneration" => "natural_health_regeneration".to_string(),
        "dodaylightcycle" => "advance_time".to_string(),
        "doweathercycle" => "advance_weather".to_string(),
        "domobspawning" => "spawn_mobs".to_string(),
        "doinsomnia" => "spawn_phantoms".to_string(),
        "dopatrolspawning" => "spawn_patrols".to_string(),
        "dotraderspawning" => "spawn_wandering_traders".to_string(),
        "dowardenspawning" => "spawn_wardens".to_string(),
        "falldamage" => "fall_damage".to_string(),
        "firedamage" => "fire_damage".to_string(),
        "drowningdamage" => "drowning_damage".to_string(),
        "freezedamage" => "freeze_damage".to_string(),
        "showdeathmessages" => "show_death_messages".to_string(),
        "doimmediaterespawn" => "immediate_respawn".to_string(),
        "tntexplodes" => "tnt_explodes".to_string(),
        "tntexplosiondropdecay" => "tnt_explosion_drop_decay".to_string(),
        "blockexplosiondropdecay" => "block_explosion_drop_decay".to_string(),
        "mobexplosiondropdecay" => "mob_explosion_drop_decay".to_string(),
        "mobgriefing" => "mob_griefing".to_string(),
        "universalanger" => "universal_anger".to_string(),
        "forgivedeadplayers" => "forgive_dead_players".to_string(),
        "projectilescanbreakblocks" => "projectiles_can_break_blocks".to_string(),
        "watersourceconversion" => "water_source_conversion".to_string(),
        "lavasourceconversion" => "lava_source_conversion".to_string(),
        "maxentitycramming" => "max_entity_cramming".to_string(),
        "randomtickspeed" => "random_tick_speed".to_string(),
        "snowaccumulationheight" => "max_snow_accumulation_height".to_string(),
        "maxcommandchainlength" => "max_command_sequence_length".to_string(),
        "locatorbar" => "locator_bar".to_string(),
        "dotiledrops" => "block_drops".to_string(),
        "domobloot" => "mob_drops".to_string(),
        "doentitydrops" => "entity_drops".to_string(),
        "announceadvancements" => "show_advancement_messages".to_string(),
        "playerssleepingpercentage" => "players_sleeping_percentage".to_string(),
        "commandmodificationblocklimit" => "max_block_modifications".to_string(),
        "spectatorsgeneratechunks" => "spectators_generate_chunks".to_string(),
        "sendcommandfeedback" => "send_command_feedback".to_string(),
        "reduceddebuginfo" => "reduced_debug_info".to_string(),
        "logadmincommands" => "log_admin_commands".to_string(),
        "commandblockoutput" => "command_block_output".to_string(),
        "spawnerblockswork" => "spawner_blocks_work".to_string(),
        "commandblockswork" => "command_blocks_work".to_string(),
        _ => bare.to_string(),
    }
}

pub(crate) fn parse_pose_id(raw: &str) -> Option<i32> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standing" => Some(0),
        "fall_flying" | "gliding" => Some(1),
        "sleeping" => Some(2),
        "swimming" => Some(3),
        "spin_attack" => Some(4),
        "crouching" | "sneaking" => Some(5),
        "long_jumping" => Some(6),
        "dying" => Some(7),
        "sitting" => Some(10),
        _ => None,
    }
}

pub(crate) fn level_short_name(server: &dyn HostOps, level: LevelId) -> String {
    let dim = &server.level(level).dimension_name;
    match dim.as_str() {
        "minecraft:overworld" => "world".to_string(),
        "minecraft:the_nether" => "world_nether".to_string(),
        "minecraft:the_end" => "world_the_end".to_string(),
        other => other
            .strip_prefix("minecraft:")
            .unwrap_or(other)
            .to_string(),
    }
}

pub(crate) fn json_text(json: &str) -> Text {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => Text::from_nbt(&mc_nbt::json_to_nbt(&v)).unwrap_or_else(|_| Text::literal(json)),
        Err(_) => Text::literal(json),
    }
}

pub(crate) fn text_to_json(text: &Text) -> String {
    serde_json::to_string(&mc_nbt::nbt_to_json(&text.to_nbt())).unwrap_or_default()
}

pub(crate) fn stack_to_b64(stack: Option<&ItemStack>) -> String {
    let Some(st) = stack.filter(|s| s.count > 0 && s.item != Item::AIR) else {
        return String::new();
    };
    let mut buf = Vec::with_capacity(32);
    st.encode(&mut buf);
    B64.encode(&buf)
}

pub(crate) fn stack_from_b64(b64: &str) -> Option<ItemStack> {
    if b64.is_empty() {
        return None;
    }
    let bytes = B64.decode(b64).ok()?;
    if bytes.is_empty() {
        return None;
    }
    ItemStack::decode(&mut &bytes[..])
        .ok()
        .filter(|s| s.count > 0 && s.item != Item::AIR)
}

pub(crate) fn block_state_string(state: BlockState) -> String {
    let mut out = state.block().name().to_string();
    let default = state.block().default_state();
    if state.0 != default.0 {
        let mut open = false;
        for (key, value) in &state.properties() {
            if default.property(key) == Some(*value) {
                continue;
            }
            out.push(if open { ',' } else { '[' });
            open = true;
            out.push_str(key);
            out.push('=');
            out.push_str(value);
        }
        if open {
            out.push(']');
        }
    }
    out
}

pub(crate) fn parse_block_state_str(s: &str) -> Option<BlockState> {
    let (name, props) = match s.split_once('[') {
        Some((n, rest)) => {
            let rest = rest.strip_suffix(']')?;
            let mut props: Vec<(&str, &str)> = Vec::new();
            if !rest.is_empty() {
                for kv in rest.split(',') {
                    let (k, v) = kv.split_once('=')?;
                    props.push((k, v));
                }
            }
            (n, props)
        }
        None => (s, Vec::new()),
    };
    let full = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    mc_data::block::state_from_name_and_props(&full, &props)
}

pub(crate) fn player_to_dto(server: &dyn HostOps, p: &Player) -> PlayerDto {
    let world = level_short_name(server, p.level);
    let max_health = p
        .attributes
        .get("max_health")
        .map(|i| i.value_now())
        .unwrap_or(20.0);
    let allow_flight = p
        .may_fly
        .unwrap_or(matches!(p.gamemode, 1 | 3));
    let invulnerable = matches!(p.gamemode, 1 | 3);
    PlayerDto {
        eid: p.eid,
        uuid: p.identity.uuid.to_string(),
        name: p.identity.name.clone(),
        world,
        x: p.pos.x,
        y: p.pos.y,
        z: p.pos.z,
        yaw: p.y_rot,
        pitch: p.x_rot,
        vx: p.delta.x,
        vy: p.delta.y,
        vz: p.delta.z,
        on_ground: p.on_ground,
        gamemode: p.gamemode,
        health: p.health,
        max_health,
        absorption: p.absorption,
        food: p.food,
        saturation: p.saturation,
        xp_level: p.xp_level,
        xp_progress: p.xp_progress,
        fire_ticks: p.fire_ticks,
        fall_distance: p.fall_distance,
        sneaking: (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0,
        sprinting: (p.shared_flag_bits & beichen_player::shared_flags::SPRINTING) != 0,
        allow_flight,
        flying: p.is_flying,
        fly_speed: p.fly_speed,
        invulnerable,
        dead: p.dead,
        held_slot: p.inventory.selected,
        op_level: p.op_level,
        ping_ms: p.keepalive.latency.max(0),
        brand: p.brand.clone(),
        locale: Some(p.locale.clone()),
        protocol_version: p.effective_client_protocol_version(),
        remote_ip: Some(p.identity.address.ip().to_string()),
        remote_port: p.identity.address.port(),
        hostname: p
            .handshake
            .host
            .split('\0')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        properties: p
            .identity
            .properties
            .iter()
            .map(|pr| ProfilePropertyDto {
                name: pr.name.clone(),
                value: pr.value.clone(),
                signature: pr.signature.clone(),
            })
            .collect(),
    }
}

pub(crate) fn player_to_tick_dto(server: &dyn HostOps, p: &Player) -> PlayerTickDto {
    let world = level_short_name(server, p.level);
    let max_health = p
        .attributes
        .get("max_health")
        .map(|i| i.value_now())
        .unwrap_or(20.0);
    let allow_flight = p.may_fly.unwrap_or(matches!(p.gamemode, 1 | 3));
    let invulnerable = matches!(p.gamemode, 1 | 3);
    PlayerTickDto {
        eid: p.eid,
        world,
        x: p.pos.x,
        y: p.pos.y,
        z: p.pos.z,
        yaw: p.y_rot,
        pitch: p.x_rot,
        vx: p.delta.x,
        vy: p.delta.y,
        vz: p.delta.z,
        on_ground: p.on_ground,
        gamemode: p.gamemode,
        health: p.health,
        max_health,
        absorption: p.absorption,
        food: p.food,
        saturation: p.saturation,
        xp_level: p.xp_level,
        xp_progress: p.xp_progress,
        fire_ticks: p.fire_ticks,
        fall_distance: p.fall_distance,
        sneaking: (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0,
        sprinting: (p.shared_flag_bits & beichen_player::shared_flags::SPRINTING) != 0,
        allow_flight,
        flying: p.is_flying,
        fly_speed: p.fly_speed,
        invulnerable,
        dead: p.dead,
        held_slot: p.inventory.selected,
        op_level: p.op_level,
        ping_ms: p.keepalive.latency.max(0),
    }
}

pub(crate) fn entity_to_dto(server: &dyn HostOps, level: LevelId, e: &NonPlayerEntity) -> EntityDto {
    let world = level_short_name(server, level);
    let kind = e.kind.type_name().to_string();
    let feet = e.feet_pos();
    let (health, max_health, no_ai) = match &e.data {
        EntData::Mob(m) => (
            Some(m.living.health),
            Some(
                m.living
                    .attributes
                    .get("max_health")
                    .map(|i| i.value_now())
                    .unwrap_or(20.0),
            ),
            m.no_ai,
        ),
        EntData::Dragon(d) => (Some(d.health), Some(200.0), false),
        _ => (None, None, false),
    };
    let item_stack_b64 = match &e.data {
        EntData::Item { stack, .. } => Some(stack_to_b64(Some(stack))),
        _ => None,
    };
    EntityDto {
        eid: e.eid,
        uuid: e.uuid.to_string(),
        kind,
        world,
        x: feet.x,
        y: feet.y,
        z: feet.z,
        yaw: e.y_rot,
        pitch: e.x_rot,
        vx: e.vel.x,
        vy: e.vel.y,
        vz: e.vel.z,
        health,
        max_health,
        custom_name_json: e.custom_name.as_deref().map(text_to_json),
        custom_name_visible: e.custom_name_visible,
        invulnerable: e.is_invulnerable(),
        no_gravity: e.no_gravity,
        no_ai,
        silent: e.silent,
        glowing: e.glowing,
        vehicle: server.vehicle_of(e.eid),
        passengers: e.passengers.clone(),
        item_stack_b64,
    }
}

fn world_to_dto(server: &dyn HostOps, id: LevelId) -> WorldDto {
    let lvl = server.level(id);
    let b = &lvl.border;
    let spawn = server.core().config.spawn.clone();
    WorldDto {
        id: lvl.dimension_name.clone(),
        name: level_short_name(server, id),
        dimension_type: dimension_type_name(lvl.dimension_type),
        seed: server.core().config.level_seed.unwrap_or(0),
        min_y: lvl.spec.min_y,
        max_y: lvl.spec.max_y,
        spawn: BlockPosDto {
            x: spawn.x as i32,
            y: spawn.y as i32,
            z: spawn.z as i32,
        },
        time: lvl.world.level_dat.time_of_day,
        storm: server.core().weather_rain,
        thunder: server.core().weather_thunder,
        difficulty: server.core().config.difficulty.clone(),
        border: WorldBorderDto {
            center_x: b.center_x,
            center_z: b.center_z,
            size: b.size,
            damage_amount: b.damage_per_block,
            damage_buffer: b.safe_zone,
            warning_distance: b.warn_blocks,
            warning_time_ticks: b.warn_ticks,
        },
    }
}

fn find_player_by_uuid(server: &dyn HostOps, uuid_str: &str) -> Option<i32> {
    let u = Uuid::parse_str(uuid_str).ok()?;
    server.players().player_uuid_index.get(&u).copied()
}

fn effect_by_name(name: &str) -> Option<u16> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    MobEffect::from_name(short).map(|e| e.id)
}

fn effect_name(id: u16) -> String {
    MobEffect::from_id(id)
        .map(|e| format!("minecraft:{}", e.name))
        .unwrap_or_else(|| format!("minecraft:effect_{id}"))
}

fn decode_compound_network(bytes: &[u8]) -> Option<mc_nbt::Compound> {
    let mut slice = bytes;
    match mc_nbt::read_network(&mut slice).ok()? {
        mc_nbt::Tag::Compound(c) => Some(c),
        _ => None,
    }
}

fn encode_compound_network(tag: &mc_nbt::Compound) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = mc_nbt::write_network(&mc_nbt::Tag::Compound(tag.clone()), &mut buf);
    buf
}

fn biome_temperature(name: &str) -> f64 {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    match n {
        "desert" | "badlands" | "wooded_badlands" | "eroded_badlands" | "nether_wastes"
        | "soul_sand_valley" | "crimson_forest" | "warped_forest" | "basalt_deltas" => 1.6,
        "jungle" | "bamboo_jungle" | "sparse_jungle" | "mangrove_swamp" => 0.95,
        "savanna" | "savanna_plateau" | "windswept_savanna" => 1.0,
        "warm_ocean" | "lukewarm_ocean" | "swamp" | "deep_lukewarm_ocean" => 0.8,
        "snowy_plains" | "ice_spikes" | "snowy_taiga" | "snowy_beach" | "snowy_slopes"
        | "frozen_peaks" | "jagged_peaks" | "grove" | "frozen_ocean" | "deep_frozen_ocean"
        | "frozen_river" | "cold_ocean" | "deep_cold_ocean" => 0.0,
        "taiga"
        | "old_growth_spruce_taiga"
        | "old_growth_pine_taiga"
        | "windswept_hills"
        | "windswept_gravelly_hills"
        | "windswept_forest"
        | "stony_peaks" => 0.25,
        _ => 0.6,
    }
}

fn dispatch_json(
    server: &mut dyn HostOps,
    state: &mut AddonHostState,
    req: HostRequest,
) -> HostResponse {
    match req {
        // --- Server & Commands ---
        HostRequest::Log { level, message } => {
            match level.to_ascii_lowercase().as_str() {
                "error" => tracing::error!(addon = %state.name, "{message}"),
                "warn" | "warning" => tracing::warn!(addon = %state.name, "{message}"),
                "debug" => tracing::debug!(addon = %state.name, "{message}"),
                "trace" => tracing::trace!(addon = %state.name, "{message}"),
                _ => tracing::info!(addon = %state.name, "{message}"),
            }
            HostResponse::Ok
        }
        HostRequest::GetServerInfo => {
            let core = server.core();
            HostResponse::ServerInfo {
                info: ServerInfoDto {
                    minecraft_version: mc_data::GAME_VERSION.to_string(),
                    protocol_version: mc_data::PROTOCOL_VERSION,
                    brand: core.config.brand.clone(),
                    max_players: core.config.max_players,
                    tps: core.stats.tps,
                    tick: core.tick_count,
                    online_mode: core.config.online_mode,
                    hardcore: core.config.hardcore,
                    allow_nether: core.config.allow_nether,
                    default_gamemode: core.config.gamemode.clone(),
                    difficulty: core.config.difficulty.clone(),
                    world_dir: core.config.world_dir.display().to_string(),
                    plugins_dir: core
                        .config
                        .plugins_dir
                        .clone()
                        .unwrap_or_else(|| std::path::PathBuf::from("plugins"))
                        .display()
                        .to_string(),
                    server_root: core.config.server_root.display().to_string(),
                },
            }
        }
        HostRequest::RunCommand { sender_eid, line } => {
            let output = server.run_command(sender_eid, &line);
            HostResponse::CommandOut { output }
        }
        HostRequest::RegisterCommand { spec } => {
            let mut names = vec![spec.name.clone()];
            names.extend(spec.aliases.clone());
            for name in names {
                let lower = name.to_ascii_lowercase();
                if lower.is_empty() {
                    continue;
                }
                let pspec = PluginCommandSpec {
                    name: lower.clone(),
                    op: spec.op_level,
                    replaces_builtin: spec.replaces_builtin,
                    tree: Vec::new(),
                    literals: Vec::new(),
                    subs: Vec::new(),
                };
                server.register_plugin_command(&pspec);
                server.add_plugin_command(lower.clone());
                if !state.registered_commands.contains(&lower) {
                    state.registered_commands.push(lower);
                }
            }
            HostResponse::Ok
        }
        HostRequest::BroadcastCommandTrees => {
            server.broadcast_command_trees();
            HostResponse::Ok
        }
        HostRequest::SendChat {
            target_eid,
            json_text: jt,
        } => {
            let text = json_text(&jt);
            if let Some(eid) = target_eid {
                if let Some(p) = server.players().players.get(&eid) {
                    p.conn.send(
                        cbui::SystemChat::ID,
                        &cbui::SystemChat {
                            content: text,
                            overlay: false,
                        },
                    );
                }
            } else {
                server.broadcast_system_chat(text);
            }
            HostResponse::Ok
        }
        HostRequest::SendPluginMessage {
            target_eid,
            channel,
            data_b64,
        } => {
            let Ok(data) = B64.decode(&data_b64) else {
                return HostResponse::Err {
                    message: "invalid base64 payload".into(),
                };
            };
            if let Some(p) = server.players().players.get(&target_eid) {
                let id = channel
                    .parse::<mc_protocol::Identifier>()
                    .unwrap_or_else(|_| mc_protocol::Identifier::new("minecraft", "brand"));
                p.conn.send(
                    mc_data::packets::play::clientbound::CUSTOM_PAYLOAD,
                    &cbui::CustomPayload {
                        channel: id,
                        payload: Bytes::from(data),
                    },
                );
            }
            HostResponse::Ok
        }
        HostRequest::PlaySound {
            world,
            target_eid,
            sound,
            category,
            pos,
            volume,
            pitch,
        } => {
            let src = match category.to_ascii_lowercase().as_str() {
                "music" => 1,
                "record" | "records" => 2,
                "weather" => 3,
                "block" | "blocks" => 4,
                "hostile" => 5,
                "neutral" => 6,
                "player" | "players" => 7,
                "ambient" => 8,
                "voice" => 9,
                _ => 0,
            };
            let sound_id = sound
                .parse::<mc_protocol::Identifier>()
                .unwrap_or_else(|_| mc_protocol::Identifier::new("minecraft", &sound));
            let sound_event = mc_protocol::item::SoundEvent::Direct {
                name: sound_id,
                fixed_range: None,
            };
            let seed = server.rand_u64() as i64;
            if let Some(eid) = target_eid {
                if let Some(p) = server.players().players.get(&eid) {
                    let pt = pos.unwrap_or(Vec3Dto {
                        x: p.pos.x,
                        y: p.pos.y,
                        z: p.pos.z,
                    });
                    p.conn.send(
                        wp::Sound::ID,
                        &wp::Sound {
                            sound: sound_event,
                            source: src,
                            x: (pt.x * 8.0) as i32,
                            y: (pt.y * 8.0) as i32,
                            z: (pt.z * 8.0) as i32,
                            volume,
                            pitch,
                            seed,
                        },
                    );
                }
            } else if let Some(lvl) = resolve_level(server, &world)
                && let Some(pt) = pos
            {
                let mut body = Vec::new();
                wp::Sound {
                    sound: sound_event,
                    source: src,
                    x: (pt.x * 8.0) as i32,
                    y: (pt.y * 8.0) as i32,
                    z: (pt.z * 8.0) as i32,
                    volume,
                    pitch,
                    seed,
                }
                .encode(&mut body);
                server.broadcast_to_level(lvl, wp::Sound::ID, Bytes::from(body));
            }
            HostResponse::Ok
        }
        HostRequest::RequestStop => {
            server.request_stop();
            HostResponse::Ok
        }

        // --- Permissions ---
        HostRequest::HasPermission { uuid, node } => {
            let val = find_player_by_uuid(server, &uuid)
                .and_then(|eid| server.players().players.get(&eid))
                .map(|p| {
                    if let Some(v) = p.perms.as_ref().and_then(|pm| pm.has(&node)) {
                        v
                    } else {
                        p.op_level >= 1
                    }
                })
                .unwrap_or(false);
            HostResponse::Bool { value: val }
        }
        HostRequest::ExplicitPermission { uuid, node } => {
            let val = find_player_by_uuid(server, &uuid)
                .and_then(|eid| server.players().players.get(&eid))
                .and_then(|p| p.perms.as_ref().and_then(|pm| pm.has(&node)));
            HostResponse::OptBool { value: val }
        }
        HostRequest::GetRankInfo { uuid } => {
            if let Some(p) = find_player_by_uuid(server, &uuid)
                .and_then(|eid| server.players().players.get(&eid))
            {
                HostResponse::RankInfo {
                    primary_group: p.perms.as_ref().map(|pm| pm.primary_group.clone()),
                    prefix: p.perms.as_ref().and_then(|pm| pm.prefix.clone()),
                    suffix: p.perms.as_ref().and_then(|pm| pm.suffix.clone()),
                    op_level: p.op_level,
                }
            } else {
                HostResponse::RankInfo {
                    primary_group: None,
                    prefix: None,
                    suffix: None,
                    op_level: 0,
                }
            }
        }
        HostRequest::SetPlayerPerms { uuid, snapshot } => {
            let Ok(u) = Uuid::parse_str(&uuid) else {
                return HostResponse::Bool { value: false };
            };
            let snap = snapshot.map(|s| {
                PermSnapshot::new(
                    s.nodes.into_iter().map(|n| (n.node, n.value)),
                    s.primary_group,
                    s.prefix,
                    s.suffix,
                    s.weight,
                )
            });
            HostResponse::Bool {
                value: server.set_player_perms(u, snap),
            }
        }

        // --- Players ---
        HostRequest::OnlinePlayers => {
            let mut players: Vec<PlayerDto> = server
                .players()
                .players
                .values()
                .map(|p| player_to_dto(server, p))
                .collect();
            players.sort_by_key(|p| p.eid);
            HostResponse::Players { players }
        }
        HostRequest::OnlinePlayerDeltas => {
            let mut changed = Vec::new();
            let players_map = &server.players().players;
            state
                .last_tick_states
                .retain(|eid, _| players_map.contains_key(eid));
            for p in players_map.values() {
                let snap = player_to_tick_dto(server, p);
                let is_dirty = state
                    .last_tick_states
                    .get(&p.eid)
                    .is_none_or(|prev| prev != &snap);
                if is_dirty {
                    state.last_tick_states.insert(p.eid, snap.clone());
                    changed.push(snap);
                }
            }
            HostResponse::PlayerDeltas { players: changed }
        }
        HostRequest::GetPlayer { eid, uuid, name } => {
            let resolved = eid
                .or_else(|| uuid.as_deref().and_then(|u| find_player_by_uuid(server, u)))
                .or_else(|| name.as_deref().and_then(|n| server.find_player(n)));
            let player = resolved
                .and_then(|id| server.players().players.get(&id))
                .map(|p| player_to_dto(server, p));
            HostResponse::OptPlayer { player }
        }
        HostRequest::GetOfflinePlayer { name, uuid } => {
            if let Some(n) = name.as_deref() {
                if let Some(eid) = server.find_player(n)
                    && let Some(p) = server.players().players.get(&eid)
                {
                    return HostResponse::OfflinePlayer {
                        uuid: Some(p.identity.uuid.to_string()),
                        name: Some(p.identity.name.clone()),
                        played_before: true,
                    };
                }
                if let Some((u, canonical)) = server.core().usercache.get_by_name(n) {
                    return HostResponse::OfflinePlayer {
                        uuid: Some(u.to_string()),
                        name: Some(canonical),
                        played_before: true,
                    };
                }
                let offline_u = Uuid::new_v3(&Uuid::NAMESPACE_DNS, format!("OfflinePlayer:{n}").as_bytes());
                return HostResponse::OfflinePlayer {
                    uuid: Some(offline_u.to_string()),
                    name: Some(n.to_string()),
                    played_before: false,
                };
            }
            if let Some(u_str) = uuid.as_deref()
                && let Ok(u) = Uuid::parse_str(u_str)
            {
                if let Some(&eid) = server.players().player_uuid_index.get(&u)
                    && let Some(p) = server.players().players.get(&eid)
                {
                    return HostResponse::OfflinePlayer {
                        uuid: Some(u.to_string()),
                        name: Some(p.identity.name.clone()),
                        played_before: true,
                    };
                }
                let nm = server.core().usercache.get_by_uuid(u).map(|(_, name)| name);
                return HostResponse::OfflinePlayer {
                    uuid: Some(u.to_string()),
                    name: nm.clone(),
                    played_before: nm.is_some(),
                };
            }
            HostResponse::OfflinePlayer {
                uuid: None,
                name: None,
                played_before: false,
            }
        }
        HostRequest::TeleportPlayer { eid, to } => {
            let level = resolve_level(server, &to.world)
                .unwrap_or_else(|| server.player_level(eid));
            server.teleport_player(eid, level, Vec3::new(to.x, to.y, to.z), to.yaw, to.pitch);
            HostResponse::Bool { value: true }
        }
        HostRequest::SetPlayerVelocity { eid, velocity } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.delta = Vec3::new(velocity.x, velocity.y, velocity.z);
                p.expected_dist = p.delta;
                p.hurt_marked = true;
                p.velocity_sync = true;
            }
            HostResponse::Ok
        }
        HostRequest::SetGameMode { eid, mode } => {
            server.set_gamemode(eid, mode);
            HostResponse::Ok
        }
        HostRequest::SetHealth { eid, health } => {
            let kill = if let Some(p) = server.players_mut().players.get_mut(&eid) {
                let max = p
                    .attributes
                    .get("max_health")
                    .map(|i| i.value_now() as f32)
                    .unwrap_or(20.0);
                p.health = health.clamp(0.0, max);
                p.meta_dirty = true;
                p.health <= 0.0
            } else {
                false
            };
            if kill {
                server.kill_player_generic(eid);
            }
            HostResponse::Ok
        }
        HostRequest::SetMaxHealth { eid, max_health } => {
            if max_health.is_finite() && max_health > 0.0 {
                set_player_attribute(server, eid, "max_health", max_health);
            }
            HostResponse::Ok
        }
        HostRequest::SetAbsorption { eid, amount } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.absorption = amount.max(0.0);
                p.meta_dirty = true;
            }
            HostResponse::Ok
        }
        HostRequest::SetFood {
            eid,
            food,
            saturation,
        } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.food = food.clamp(0, 20);
                p.saturation = saturation.clamp(0.0, p.food as f32);
                p.food_data.food_level = p.food;
                p.food_data.saturation_level = p.saturation;
                p.sync_health();
            }
            HostResponse::Ok
        }
        HostRequest::SetXp {
            eid,
            level,
            progress,
        } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.xp_level = level.max(0);
                if let Some(pr) = progress {
                    p.xp_progress = pr.clamp(0.0, 1.0);
                }
                p.sync_xp();
            }
            HostResponse::Ok
        }
        HostRequest::SetFireTicks { eid, ticks } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.fire_ticks = ticks;
                p.meta_dirty = true;
            }
            HostResponse::Ok
        }
        HostRequest::SetFallDistance { eid, distance } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.fall_distance = distance.max(0.0);
            }
            HostResponse::Ok
        }
        HostRequest::SetFlight {
            eid,
            allow,
            flying,
            fly_speed,
        } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.may_fly = Some(allow);
                p.is_flying = allow && flying;
                if let Some(sp) = fly_speed {
                    p.fly_speed = sp;
                }
                p.update_abilities();
            }
            HostResponse::Ok
        }
        HostRequest::SetForcedPose { eid, pose } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                let forced = pose.as_deref().and_then(parse_pose_id);
                let sneaking = (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0;
                p.forced_pose = forced;
                p.pose = forced.unwrap_or(if sneaking && !p.is_flying {
                    beichen_player::pose::CROUCHING
                } else {
                    beichen_player::pose::STANDING
                });
                p.meta_dirty = true;
            }
            HostResponse::Ok
        }
        HostRequest::SetInvulnerable { eid, invulnerable } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                let allow = p.may_fly.unwrap_or(matches!(p.gamemode, 1 | 3));
                p.conn.send(
                    wp::PlayerAbilities::ID,
                    &wp::PlayerAbilities {
                        invulnerable,
                        flying: p.is_flying,
                        can_fly: allow,
                        instabuild: p.gamemode == 1,
                        flying_speed: p.fly_speed,
                        walking_speed: 0.1,
                    },
                );
            }
            HostResponse::Ok
        }
        HostRequest::AddPotionEffect { eid, effect } => {
            let short = effect.effect.strip_prefix("minecraft:").unwrap_or(&effect.effect);
            let Some(def) = MobEffect::from_name(short) else {
                return HostResponse::Bool { value: false };
            };
            let mut inst = MobEffectInstance::new(def, effect.duration_ticks);
            inst.amplifier = effect.amplifier.max(0);
            inst.ambient = effect.ambient;
            inst.visible = effect.show_particles;
            inst.show_icon = effect.show_icon;
            server.apply_player_effect(eid, inst);
            HostResponse::Bool { value: true }
        }
        HostRequest::RemovePotionEffect { eid, effect } => {
            let ok = effect_by_name(&effect)
                .is_some_and(|id| server.remove_player_effect(eid, id));
            HostResponse::Bool { value: ok }
        }
        HostRequest::ClearPotionEffects { eid } => {
            server.clear_player_effects(eid);
            HostResponse::Ok
        }
        HostRequest::GetPotionEffects { eid } => {
            let effects = server
                .players()
                .players
                .get(&eid)
                .map(|p| {
                    p.effects
                        .values()
                        .map(|e| PotionEffectDto {
                            effect: effect_name(e.effect),
                            amplifier: e.amplifier,
                            duration_ticks: e.duration,
                            ambient: e.ambient,
                            show_particles: e.visible,
                            show_icon: e.show_icon,
                        })
                        .collect()
                })
                .unwrap_or_default();
            HostResponse::PotionEffects { effects }
        }
        HostRequest::SetAttribute {
            eid,
            attribute,
            base_value,
        } => {
            set_player_attribute(server, eid, &attribute, base_value);
            HostResponse::Ok
        }
        HostRequest::GetAttribute { eid, attribute } => {
            let short = attribute.strip_prefix("minecraft:").unwrap_or(&attribute);
            let value = server.players().players.get(&eid).and_then(|p| {
                p.attributes
                    .instances()
                    .iter()
                    .find(|i| i.def.name == short || i.def.name.ends_with(short))
                    .map(|i| i.value_now())
            });
            HostResponse::OptFloat { value }
        }
        HostRequest::DamagePlayer { eid, amount } => {
            server.hurt_player_generic(eid, amount);
            HostResponse::Ok
        }
        HostRequest::RespawnPlayer { eid } => HostResponse::Bool {
            value: server.respawn_killed_player(eid),
        },
        HostRequest::KickPlayer { eid, reason_json } => {
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.disconnect_text(json_text(&reason_json));
            }
            HostResponse::Ok
        }
        HostRequest::TransferPlayer { eid, host, port } => {
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::Transfer::ID,
                    &cbui::Transfer {
                        host,
                        port: port as i32,
                        properties: Vec::new(),
                    },
                );
            }
            HostResponse::Ok
        }
        HostRequest::SendActionBar { eid, json_text: jt } => {
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::SetActionBarText::ID,
                    &cbui::SetActionBarText {
                        text: json_text(&jt),
                    },
                );
            }
            HostResponse::Ok
        }
        HostRequest::SendTitle {
            eid,
            title_json,
            subtitle_json,
            fade_in,
            stay,
            fade_out,
        } => {
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::SetTitlesAnimation::ID,
                    &cbui::SetTitlesAnimation {
                        fade_in,
                        stay,
                        fade_out,
                    },
                );
                if let Some(t) = title_json {
                    p.conn.send(
                        cbui::SetTitleText::ID,
                        &cbui::SetTitleText {
                            text: json_text(&t),
                        },
                    );
                }
                if let Some(st) = subtitle_json {
                    p.conn.send(
                        cbui::SetSubtitleText::ID,
                        &cbui::SetSubtitleText {
                            text: json_text(&st),
                        },
                    );
                }
            }
            HostResponse::Ok
        }
        HostRequest::SendTabList {
            eid,
            header_json,
            footer_json,
        } => {
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::TabList::ID,
                    &cbui::TabList {
                        header: json_text(&header_json),
                        footer: json_text(&footer_json),
                    },
                );
            }
            HostResponse::Ok
        }
        HostRequest::SetTabListName { eid, name_json } => {
            let text = name_json.as_deref().map(json_text);
            server.set_tablist_name(eid, text.as_ref());
            HostResponse::Ok
        }
        HostRequest::HideEntity {
            viewer_eid,
            target_eid,
        } => {
            if let Some(p) = server.players_mut().players.get_mut(&viewer_eid) {
                p.hidden_entities.insert(target_eid);
            }
            if server.players().players.contains_key(&target_eid) {
                server.set_tab_hidden(viewer_eid, target_eid, true);
            }
            let threshold = server.play_threshold();
            server.reeval_entity_viewers(target_eid, threshold);
            HostResponse::Ok
        }
        HostRequest::ShowEntity {
            viewer_eid,
            target_eid,
        } => {
            if let Some(p) = server.players_mut().players.get_mut(&viewer_eid) {
                p.hidden_entities.remove(&target_eid);
            }
            if server.players().players.contains_key(&target_eid) {
                server.set_tab_hidden(viewer_eid, target_eid, false);
            }
            let threshold = server.play_threshold();
            server.reeval_entity_viewers(target_eid, threshold);
            HostResponse::Ok
        }
        HostRequest::PushResourcePack {
            eid,
            id,
            url,
            hash,
            required,
            prompt_json,
        } => {
            let Ok(pack_uuid) = Uuid::parse_str(&id) else {
                return HostResponse::Bool { value: false };
            };
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::ResourcePackPush::ID,
                    &cbui::ResourcePackPush {
                        id: pack_uuid,
                        url,
                        hash,
                        required,
                        prompt: prompt_json.as_deref().map(json_text),
                    },
                );
                return HostResponse::Bool { value: true };
            }
            HostResponse::Bool { value: false }
        }
        HostRequest::PopResourcePack { eid, id } => {
            let pack_uuid = id.as_deref().and_then(|s| Uuid::parse_str(s).ok());
            if let Some(p) = server.players().players.get(&eid) {
                p.conn.send(
                    cbui::ResourcePackPop::ID,
                    &cbui::ResourcePackPop { id: pack_uuid },
                );
            }
            HostResponse::Ok
        }
        HostRequest::SendBlockChange { eid, pos, state: st_str } => {
            if let Some(st) = parse_block_state_str(&st_str)
                && let Some(p) = server.players().players.get(&eid)
            {
                p.conn.send(
                    wp::BlockUpdate::ID,
                    &wp::BlockUpdate {
                        pos: BlockPos::new(pos.x, pos.y, pos.z),
                        state: st,
                    },
                );
                return HostResponse::Bool { value: true };
            }
            HostResponse::Bool { value: false }
        }
        HostRequest::SetItemCooldown { eid, group, ticks } => {
            server.add_item_cooldown(eid, group, ticks);
            HostResponse::Ok
        }
        HostRequest::GetItemCooldown { eid, group } => {
            let now = server.core().tick_count as i32;
            let rem = server
                .players()
                .players
                .get(&eid)
                .and_then(|p| p.item_cooldowns.get(&group))
                .map(|&end| (end - now).max(0))
                .unwrap_or(0);
            HostResponse::Int { value: rem as i64 }
        }
        HostRequest::SwingHand { eid, .. } => {
            server.swing_main_hand(eid);
            HostResponse::Ok
        }
        HostRequest::SetSpectatorTarget { eid, target_eid } => {
            let cam = target_eid.unwrap_or(eid);
            if let Some(p) = server.players().players.get(&eid) {
                p.conn
                    .send(wp::SetCamera::ID, &wp::SetCamera { camera_id: cam });
            }
            HostResponse::Ok
        }
        HostRequest::SetRespawnLocation {
            eid,
            world,
            pos,
            forced,
        } => {
            let dim = resolve_level(server, &world)
                .map(|l| server.level(l).dimension.clone())
                .unwrap_or_else(|| mc_protocol::Identifier::new("minecraft", "overworld"));
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.respawn_point = Some(beichen_player::RespawnConfig {
                    dimension: dim.to_string(),
                    pos: BlockPos::new(pos.x, pos.y, pos.z),
                    angle: 0.0,
                    pitch: 0.0,
                    forced,
                });
            }
            HostResponse::Ok
        }

        // --- Inventories & Custom GUIs ---
        HostRequest::GetInventoryContents { eid } => {
            let values = server
                .players()
                .players
                .get(&eid)
                .map(|p| {
                    p.inventory
                        .slots
                        .iter()
                        .map(|s| stack_to_b64(s.0.as_ref()))
                        .collect()
                })
                .unwrap_or_default();
            HostResponse::BytesListB64 { values }
        }
        HostRequest::SetInventorySlot {
            eid,
            slot,
            stack_b64,
        } => {
            let stack = stack_from_b64(&stack_b64);
            let mut changed = false;
            let mut has_open = false;
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                let idx = slot as usize;
                let next = Slot(stack);
                if idx < p.inventory.slots.len() && p.inventory.slots[idx] != next {
                    p.inventory.slots[idx] = next;
                    p.inventory.dirty.insert(idx);
                    p.equipment_dirty = true;
                    changed = true;
                }
                has_open = p.open_menu.is_some();
            }
            if changed {
                server.menu_sync(eid, MenuSyncOp::BroadcastInventory);
                if has_open {
                    server.menu_sync(eid, MenuSyncOp::BroadcastOpenMenu);
                }
            }
            HostResponse::Ok
        }
        HostRequest::SetInventoryContents { eid, slots_b64 } => {
            let mut changed = false;
            let mut has_open = false;
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                for (i, s) in p.inventory.slots.iter_mut().enumerate() {
                    let next = Slot(slots_b64.get(i).and_then(|b| stack_from_b64(b)));
                    if *s != next {
                        *s = next;
                        p.inventory.dirty.insert(i);
                        p.equipment_dirty = true;
                        changed = true;
                    }
                }
                has_open = p.open_menu.is_some();
            }
            if changed {
                server.menu_sync(eid, MenuSyncOp::BroadcastInventory);
                if has_open {
                    server.menu_sync(eid, MenuSyncOp::BroadcastOpenMenu);
                }
            }
            HostResponse::Ok
        }
        HostRequest::GetHeldSlot { eid } => {
            let slot = server
                .players()
                .players
                .get(&eid)
                .map(|p| p.inventory.selected)
                .unwrap_or(0);
            HostResponse::Int { value: slot as i64 }
        }
        HostRequest::SetHeldSlot { eid, slot } => {
            let clamped = slot.clamp(0, 8);
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.inventory.selected = clamped;
                p.equipment_dirty = true;
                p.conn.send(
                    wp::SetHeldSlot::ID,
                    &wp::SetHeldSlot { slot: clamped },
                );
            }
            HostResponse::Ok
        }
        HostRequest::GetCursorStack { eid } => {
            let val = server
                .players()
                .players
                .get(&eid)
                .map(|p| stack_to_b64(p.inventory.carried.0.as_ref()))
                .unwrap_or_default();
            HostResponse::BytesB64 { value: val }
        }
        HostRequest::SetCursorStack { eid, stack_b64 } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.inventory.carried = Slot(stack_from_b64(&stack_b64));
            }
            server.menu_sync(eid, MenuSyncOp::BroadcastCurrentMenu);
            HostResponse::Ok
        }
        HostRequest::GetEnderChest { eid } => {
            let values = server
                .players()
                .players
                .get(&eid)
                .map(|p| {
                    p.ender_items
                        .iter()
                        .map(|s| stack_to_b64(s.0.as_ref()))
                        .collect()
                })
                .unwrap_or_default();
            HostResponse::BytesListB64 { values }
        }
        HostRequest::SetEnderChest { eid, slots_b64 } => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                for (i, s) in p.ender_items.iter_mut().enumerate() {
                    *s = Slot(slots_b64.get(i).and_then(|b| stack_from_b64(b)));
                }
            }
            server.menu_sync(eid, MenuSyncOp::BroadcastCurrentMenu);
            HostResponse::Ok
        }
        HostRequest::GiveItem { eid, stack_b64 } => {
            let Some(st) = stack_from_b64(&stack_b64) else {
                return HostResponse::OptBytesB64 { value: None };
            };
            let leftover = server
                .players_mut()
                .players
                .get_mut(&eid)
                .and_then(|p| p.inventory.add(st));
            server.menu_sync(eid, MenuSyncOp::BroadcastInventory);
            HostResponse::OptBytesB64 {
                value: leftover.as_ref().map(|s| stack_to_b64(Some(s))),
            }
        }
        HostRequest::OpenGui {
            eid,
            title_json,
            rows,
            free,
            items,
        } => {
            let rows = rows.clamp(1, 6);
            let parsed_items: Vec<(i32, ItemStack)> = items
                .iter()
                .filter_map(|it| stack_from_b64(&it.stack_b64).map(|s| (it.slot, s)))
                .collect();
            server.menu_sync(eid, MenuSyncOp::CloseOpenMenuForReplace);
            server.menu_sync(eid, MenuSyncOp::ReturnCursorToInventory);
            let menu_type = mc_data::registry::protocol_id(
                "minecraft:menu",
                &format!("minecraft:generic_9x{rows}"),
            )
            .unwrap_or(rows - 1);
            let opened = if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.container_counter = (p.container_counter % 100) + 1;
                let id = p.container_counter;
                let menu = if free {
                    beichen_menu::menus::free_gui_menu(id, rows, &parsed_items, &[])
                } else {
                    beichen_menu::menus::gui_menu(id, rows, &parsed_items)
                };
                p.open_menu = Some(menu);
                p.conn.send(
                    wp::OpenScreen::ID,
                    &wp::OpenScreen {
                        container_id: id,
                        menu_type,
                        title: json_text(&title_json),
                    },
                );
                Some(id)
            } else {
                None
            };
            if let Some(cid) = opened {
                server
                    .plugin_guis_mut()
                    .open(eid, cid, addon_gui_owner(&state.name));
                server.menu_sync(eid, MenuSyncOp::BroadcastOpenMenuFull);
                HostResponse::Int { value: cid as i64 }
            } else {
                HostResponse::Err {
                    message: "player offline".into(),
                }
            }
        }
        HostRequest::SetOpenGuiSlot {
            eid,
            slot,
            stack_b64,
        } => {
            let stack = stack_from_b64(&stack_b64);
            let mut updated = false;
            if let Some(p) = server.players_mut().players.get_mut(&eid)
                && let Some(menu) = p.open_menu.as_mut()
                && (slot as usize) < menu.locals.len()
            {
                menu.locals[slot as usize] = Slot(stack);
                updated = true;
            }
            if updated {
                server.menu_sync(eid, MenuSyncOp::BroadcastOpenMenu);
            }
            HostResponse::Bool { value: updated }
        }
        HostRequest::CloseInventory { eid } => {
            server.menu_sync(eid, MenuSyncOp::CloseOpenMenuForReplace);
            HostResponse::Ok
        }

        // --- Worlds & Blocks ---
        HostRequest::ListWorlds => {
            let worlds = (0..server.worlds().levels.len())
                .map(|i| world_to_dto(server, LevelId(i as u8)))
                .collect();
            HostResponse::Worlds { worlds }
        }
        HostRequest::GetWorldInfo { world } => HostResponse::OptWorld {
            world: resolve_level(server, &world).map(|id| world_to_dto(server, id)),
        },
        HostRequest::GetBlock { world, pos } => {
            let text = resolve_level(server, &world)
                .map(|lvl| {
                    let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                    let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                    if !server.level(lvl).world.chunks.contains_key(&cp) {
                        server.ensure_chunk_loaded(lvl, cp);
                    }
                    let w = &server.level(lvl).world;
                    if w.chunks.contains_key(&cp) {
                        block_state_string(w.block_state(bpos))
                    } else {
                        String::new()
                    }
                })
                .unwrap_or_default();
            HostResponse::Text { value: text }
        }
        HostRequest::SetBlock {
            world,
            pos,
            state: st_str,
            physics,
        } => {
            let ok = resolve_level(server, &world)
                .and_then(|lvl| parse_block_state_str(&st_str).map(|st| (lvl, st)))
                .map(|(lvl, st)| {
                    let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                    let old = server.level(lvl).world.block_state(bpos);
                    let changed = server.level_mut(lvl).world.set_block(bpos, st);
                    if changed {
                        server.forget_replaced_container_counters(lvl);
                        server.queue_block_update(lvl, bpos);
                        if physics {
                            server.update_neighbours_on_block_set(lvl, bpos, old);
                        }
                    }
                    changed
                })
                .unwrap_or(false);
            HostResponse::Bool { value: ok }
        }
        HostRequest::SetBlocksBatch {
            world,
            changes,
            physics,
        } => {
            let Some(lvl) = resolve_level(server, &world) else {
                return HostResponse::Int { value: 0 };
            };
            let mut applied = 0i64;
            for (pos, st_str) in changes {
                if let Some(st) = parse_block_state_str(&st_str) {
                    let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                    let old = server.level(lvl).world.block_state(bpos);
                    if server.level_mut(lvl).world.set_block(bpos, st) {
                        applied += 1;
                        server.forget_replaced_container_counters(lvl);
                        server.queue_block_update(lvl, bpos);
                        if physics {
                            server.update_neighbours_on_block_set(lvl, bpos, old);
                        }
                    }
                }
            }
            HostResponse::Int { value: applied }
        }
        HostRequest::HighestBlockY {
            world,
            x,
            z,
            heightmap,
        } => {
            let y = resolve_level(server, &world)
                .and_then(|lvl| {
                    let cp = ChunkPos::new(x >> 4, z >> 4);
                    // Non-blocking: never stall the tick thread on 60s synchronous chunk generation.
                    let w = &server.level(lvl).world;
                    let lc = w.chunks.get(&cp)?;
                    let lx = (x & 15) as usize;
                    let lz = (z & 15) as usize;
                    let hm_idx = match heightmap.to_ascii_lowercase().as_str() {
                        "world_surface" | "world_surface_wg" => 0,
                        "ocean_floor" | "ocean_floor_wg" => 1,
                        "motion_blocking" => 2,
                        "motion_blocking_no_leaves" => 3,
                        _ => 2,
                    };
                    let top_avail = lc.chunk.heightmaps[hm_idx].first_available(lx, lz);
                    let min_y = w.range.min_y;
                    if top_avail > min_y {
                        return Some((top_avail - 1) as i64);
                    }
                    Some((min_y - 1) as i64)
                })
                .unwrap_or(-65);
            HostResponse::Int { value: y }
        }
        HostRequest::BiomeAt { world, pos } => {
            let name = resolve_level(server, &world)
                .and_then(|lvl| {
                    let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                    server.level(lvl).world.biome_at(bpos).and_then(mc_world::biome_name)
                })
                .unwrap_or("minecraft:plains")
                .to_string();
            HostResponse::Text { value: name }
        }
        HostRequest::GetTemperature { world, pos } => {
            let temp = resolve_level(server, &world)
                .map(|lvl| {
                    let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                    let name = server
                        .level(lvl)
                        .world
                        .biome_at(bpos)
                        .and_then(mc_world::biome_name)
                        .unwrap_or("minecraft:plains");
                    biome_temperature(name)
                })
                .unwrap_or(0.6);
            HostResponse::Float { value: temp }
        }
        HostRequest::IsChunkLoaded { world, cx, cz } => {
            let loaded = resolve_level(server, &world).is_some_and(|lvl| {
                server
                    .level(lvl)
                    .world
                    .chunks
                    .contains_key(&ChunkPos::new(cx, cz))
            });
            HostResponse::Bool { value: loaded }
        }
        HostRequest::RequestChunk { world, cx, cz } => {
            if let Some(lvl) = resolve_level(server, &world) {
                let cpos = ChunkPos::new(cx, cz);
                let w = &mut server.level_mut(lvl).world;
                w.force_loaded_mode.insert(cpos);
                w.request_load(cpos);
                state.pinned_chunks.insert((lvl, cpos));
            }
            HostResponse::Ok
        }
        HostRequest::ReleaseChunk { world, cx, cz } => {
            if let Some(lvl) = resolve_level(server, &world) {
                let cpos = ChunkPos::new(cx, cz);
                server.level_mut(lvl).world.force_loaded_mode.remove(&cpos);
                state.pinned_chunks.remove(&(lvl, cpos));
            }
            HostResponse::Ok
        }
        HostRequest::SetWorldBorder { world, border } => {
            if let Some(lvl) = resolve_level(server, &world) {
                let pkt = {
                    let b = &mut server.level_mut(lvl).border;
                    b.set_center(border.center_x, border.center_z);
                    b.set_size(border.size);
                    b.damage_per_block = border.damage_amount;
                    b.safe_zone = border.damage_buffer;
                    b.warn_blocks = border.warning_distance;
                    b.warn_ticks = border.warning_time_ticks;
                    b.initialize_packet()
                };
                let mut body = Vec::new();
                pkt.encode(&mut body);
                server.broadcast_to_level(lvl, cbui::InitializeBorder::ID, Bytes::from(body));
                server.sync_border_collision(lvl);
            }
            HostResponse::Ok
        }
        HostRequest::MoveWorldBorder {
            world,
            target_size,
            seconds,
            damage_buffer,
        } => {
            if let Some(lvl) = resolve_level(server, &world) {
                let lerp_ticks = (seconds.max(0) as u64).saturating_mul(20).min(i32::MAX as u64);
                let (lerp_pkt, size_pkt) = {
                    let b = &mut server.level_mut(lvl).border;
                    b.move_size(target_size, lerp_ticks);
                    b.safe_zone = damage_buffer;
                    (b.lerp_packet(), b.size_packet())
                };
                if lerp_ticks > 0 {
                    let mut body = Vec::new();
                    lerp_pkt.encode(&mut body);
                    server.broadcast_to_level(lvl, cbui::SetBorderLerpSize::ID, Bytes::from(body));
                } else {
                    let mut body = Vec::new();
                    size_pkt.encode(&mut body);
                    server.broadcast_to_level(lvl, cbui::SetBorderSize::ID, Bytes::from(body));
                }
                server.sync_border_collision(lvl);
            }
            HostResponse::Ok
        }
        HostRequest::GetWorldBorder { world } => {
            let b = resolve_level(server, &world)
                .map(|lvl| server.level(lvl).border.clone())
                .unwrap_or_default();
            HostResponse::WorldBorder {
                border: WorldBorderDto {
                    center_x: b.center_x,
                    center_z: b.center_z,
                    size: b.size,
                    damage_amount: b.damage_per_block,
                    damage_buffer: b.safe_zone,
                    warning_distance: b.warn_blocks,
                    warning_time_ticks: b.warn_ticks,
                },
            }
        }
        HostRequest::SetGameRule {
            world: _,
            name,
            value,
        } => {
            let bare = beichen_world::gamerules::unnamespace(name.trim());
            let (canon, val_str) = if bare.eq_ignore_ascii_case("disableRaids") {
                let lower_val = value.trim().to_ascii_lowercase();
                let inverted = match lower_val.as_str() {
                    "true" => "false",
                    "false" => "true",
                    other => other,
                };
                ("raids".to_string(), inverted.to_string())
            } else {
                (canonical_gamerule_name(&name), value)
            };
            if beichen_gameplay_world::gamerule_sync::set_gamerule(server, &canon, &val_str)
                .is_none()
            {
                return HostResponse::Err {
                    message: format!("unknown or invalid gamerule `{name}` = `{val_str}`"),
                };
            }
            HostResponse::Ok
        }
        HostRequest::GetGameRule { world: _, name } => {
            let bare = beichen_world::gamerules::unnamespace(name.trim());
            if bare.eq_ignore_ascii_case("disableRaids") {
                let raids = beichen_world::gamerules::get_bool(
                    &server.core().gamerules,
                    "raids",
                );
                return HostResponse::OptText {
                    value: Some((!raids).to_string()),
                };
            }
            let canon = canonical_gamerule_name(&name);
            let val = if beichen_world::gamerules::is_rule(&canon) {
                Some(beichen_world::gamerules::display(
                    &server.core().gamerules,
                    &canon,
                ))
            } else {
                server.core().gamerules.get(&canon).map(|v| v.to_string())
            };
            HostResponse::OptText { value: val }
        }
        HostRequest::SetTime { world, time } => {
            if let Some(lvl) = resolve_level(server, &world) {
                server.level_mut(lvl).world.level_dat.time_of_day = time;
            }
            HostResponse::Ok
        }
        HostRequest::SetWeather {
            world: _,
            storm,
            thunder,
            duration_ticks: _,
        } => {
            server.core_mut().weather_rain = storm;
            server.core_mut().weather_thunder = thunder;
            HostResponse::Ok
        }
        HostRequest::SetDifficulty {
            world: _,
            difficulty,
        } => {
            server.core_mut().config.difficulty = difficulty.to_ascii_lowercase();
            HostResponse::Ok
        }
        HostRequest::SetSpawnLocation { world: _, pos, yaw } => {
            let sp = &mut server.core_mut().config.spawn;
            sp.x = pos.x as f64 + 0.5;
            sp.y = pos.y as f64;
            sp.z = pos.z as f64 + 0.5;
            let _ = yaw;
            HostResponse::Ok
        }
        HostRequest::CreateLevel {
            key,
            dimension_type,
            void_world,
        } => {
            if let Some(existing) = resolve_level(server, &key) {
                return HostResponse::OptWorld {
                    world: Some(world_to_dto(server, existing)),
                };
            }
            let full_key = if key.contains(':') {
                key.clone()
            } else {
                format!("minecraft:{key}")
            };
            let full_dim_type = normalize_dimension_type(&dimension_type);
            let gen_spec = if void_world {
                None
            } else {
                let spec = beichen_world::dimension::DimensionSpec::for_dimension_type(&full_dim_type)
                    .unwrap_or_else(|| {
                        beichen_world::dimension::DimensionSpec::for_dimension(&full_dim_type)
                    });
                let seed = server.overworld().world.level_dat.seed;
                Some(beichen_world::chunkgen::GenerateSpec {
                    old_chunks: None,
                    seed,
                    threads: beichen_world::chunkgen::GenerateSpec::default_threads(),
                    preset: beichen_state::level::preset_for(
                        &full_dim_type
                            .parse()
                            .unwrap_or_else(|_| mc_protocol::Identifier::new("minecraft", "overworld")),
                    ),
                    level_min_y: spec.min_y,
                    level_height: spec.max_y - spec.min_y,
                    data: Some(server.overworld().worldgen_data.clone()),
                    deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
                    cache_budget_bytes: beichen_world::chunkgen::DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
                    spill_dir: None,
                    flat: None,
                    worldgen_config: server.overworld().world.worldgen_config,
                })
            };
            let created = server.add_level_typed(&full_key, &full_dim_type, gen_spec);
            HostResponse::OptWorld {
                world: created.map(|id| world_to_dto(server, id)),
            }
        }
        HostRequest::UnloadLevel { world } => {
            let ok = resolve_level(server, &world)
                .is_some_and(|id| server.remove_level(id));
            HostResponse::Bool { value: ok }
        }
        HostRequest::BreakBlockNaturally {
            world,
            pos,
            tool_b64,
        } => {
            let tool = tool_b64.as_deref().and_then(stack_from_b64);
            let ok = resolve_level(server, &world).is_some_and(|lvl| {
                server.break_block_naturally(lvl, BlockPos::new(pos.x, pos.y, pos.z), tool.as_ref())
            });
            HostResponse::Bool { value: ok }
        }
        HostRequest::SpawnExplosion {
            world,
            pos,
            radius,
            fire: _,
            break_blocks,
        } => {
            if let Some(lvl) = resolve_level(server, &world) {
                let interaction = if break_blocks {
                    BlockInteraction::Destroy
                } else {
                    BlockInteraction::Keep
                };
                server.explode_at(
                    lvl,
                    Vec3::new(pos.x, pos.y, pos.z),
                    radius,
                    "minecraft:explosion",
                    interaction,
                );
            }
            HostResponse::Ok
        }
        HostRequest::LevelEvent {
            world,
            event_id,
            pos,
            data,
        } => {
            if let Some(lvl) = resolve_level(server, &world) {
                server.broadcast_level_event(
                    lvl,
                    event_id,
                    BlockPos::new(pos.x, pos.y, pos.z),
                    data,
                );
            }
            HostResponse::Ok
        }
        HostRequest::SetBlockEntityNbt {
            world,
            pos,
            nbt_b64,
        } => {
            let Ok(bytes) = B64.decode(&nbt_b64) else {
                return HostResponse::Bool { value: false };
            };
            let Some(tag) = decode_compound_network(&bytes) else {
                return HostResponse::Bool { value: false };
            };
            if let Some(lvl) = resolve_level(server, &world) {
                let bpos = BlockPos::new(pos.x, pos.y, pos.z);
                server.level_mut(lvl).world.set_block_entity(bpos, tag.clone());
                if let Some((entity_type, upd)) = server.block_entity_update(lvl, bpos, &tag) {
                    let mut body = Vec::new();
                    wp::BlockEntityData {
                        pos: bpos,
                        entity_type,
                        tag: upd,
                    }
                    .encode(&mut body);
                    server.broadcast_to_level(lvl, wp::BlockEntityData::ID, Bytes::from(body));
                }
                return HostResponse::Bool { value: true };
            }
            HostResponse::Bool { value: false }
        }
        HostRequest::GetBlockEntityNbt { world, pos } => {
            let val = resolve_level(server, &world)
                .and_then(|lvl| {
                    server
                        .level(lvl)
                        .world
                        .block_entity(BlockPos::new(pos.x, pos.y, pos.z))
                })
                .map(|tag| B64.encode(encode_compound_network(tag)));
            HostResponse::OptBytesB64 { value: val }
        }

        // --- Entities ---
        HostRequest::ListEntities { world, kind } => {
            let Some(lvl) = resolve_level(server, &world) else {
                return HostResponse::Entities { entities: Vec::new() };
            };
            let entities = server
                .level(lvl)
                .entities
                .iter()
                .filter(|e| !e.removed)
                .filter(|e| {
                    kind.as_deref()
                        .is_none_or(|k| e.kind.type_name().eq_ignore_ascii_case(k))
                })
                .map(|e| entity_to_dto(server, lvl, e))
                .collect();
            HostResponse::Entities { entities }
        }
        HostRequest::GetEntity { eid } => {
            for (idx, lvl) in server.worlds().levels.iter().enumerate() {
                if let Some(e) = lvl.entities.get(eid).filter(|e| !e.removed) {
                    return HostResponse::OptEntity {
                        entity: Some(entity_to_dto(server, LevelId(idx as u8), e)),
                    };
                }
            }
            HostResponse::OptEntity { entity: None }
        }
        HostRequest::SummonEntity {
            world,
            kind,
            pos,
            nbt_b64,
        } => {
            let Some(lvl) = resolve_level(server, &world) else {
                return HostResponse::OptEid { eid: None };
            };
            let full_kind = if kind.contains(':') {
                kind
            } else {
                format!("minecraft:{kind}")
            };
            let vpos = Vec3::new(pos.x, pos.y, pos.z);
            let eid = if let Some(b64) = nbt_b64
                && let Ok(bytes) = B64.decode(&b64)
                && let Some(tag) = decode_compound_network(&bytes)
            {
                server.summon_entity_from_nbt(lvl, &full_kind, vpos, &tag).ok()
            } else {
                server
                    .summon_mob_with_reason(lvl, &full_kind, vpos, "custom")
                    .or_else(|| {
                        server
                            .summon_entity_from_nbt(lvl, &full_kind, vpos, &mc_nbt::Compound::new())
                            .ok()
                    })
            };
            HostResponse::OptEid { eid }
        }
        HostRequest::SpawnItem {
            world,
            pos,
            stack_b64,
            pickup_delay,
        } => {
            let eid = resolve_level(server, &world)
                .and_then(|lvl| stack_from_b64(&stack_b64).map(|st| (lvl, st)))
                .and_then(|(lvl, st)| {
                    server.spawn_item_ctor(lvl, Vec3::new(pos.x, pos.y, pos.z), pickup_delay, st)
                });
            HostResponse::OptEid { eid }
        }
        HostRequest::SpawnXpOrb { world, pos, xp } => {
            let eid = resolve_level(server, &world)
                .map(|lvl| server.spawn_experience_orb(lvl, Vec3::new(pos.x, pos.y, pos.z), xp));
            HostResponse::OptEid { eid }
        }
        HostRequest::RemoveEntity { eid } => {
            server.remove_entity(eid);
            HostResponse::Ok
        }
        HostRequest::TeleportEntity { eid, to } => {
            let Some(dest_lvl) = resolve_level(server, &to.world) else {
                return HostResponse::Bool { value: false };
            };
            let src_lvl = server
                .worlds()
                .levels
                .iter()
                .enumerate()
                .find_map(|(i, l)| l.entities.get(eid).filter(|e| !e.removed).map(|_| LevelId(i as u8)));
            let Some(from_lvl) = src_lvl else {
                return HostResponse::Bool { value: false };
            };
            let ok = server.move_entity_across(
                eid,
                from_lvl,
                dest_lvl,
                Vec3::new(to.x, to.y, to.z),
                Vec3::ZERO,
                Some((to.yaw, to.pitch)),
                false,
                None,
                false,
            );
            HostResponse::Bool { value: ok }
        }
        HostRequest::SetEntityVelocity { eid, velocity } => {
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(velocity.x, velocity.y, velocity.z);
            }
            HostResponse::Ok
        }
        HostRequest::SetEntityHealth { eid, health } => {
            if let Some(e) = server.entity_of_mut(eid) {
                let updated = match &mut e.data {
                    EntData::Mob(m) => {
                        let max = m.living.max_health();
                        m.living.health = health.clamp(0.0, max);
                        Some(m.living.health)
                    }
                    EntData::Dragon(d) => {
                        d.health = health.clamp(0.0, 200.0);
                        Some(d.health)
                    }
                    _ => None,
                };
                if let Some(h) = updated {
                    e.push_meta(EntityDataItem::new(9, EntityDataValue::Float(h)));
                }
            }
            HostResponse::Ok
        }
        HostRequest::SetEntityCustomName {
            eid,
            name_json,
            visible,
        } => {
            if let Some(e) = server.entity_of_mut(eid) {
                let text = name_json.as_deref().map(json_text);
                e.custom_name = text.clone().map(Box::new);
                e.push_meta(EntityDataItem::new(
                    2,
                    EntityDataValue::OptionalComponent(text.map(Box::new)),
                ));
                if let Some(v) = visible {
                    e.custom_name_visible = v;
                    e.push_meta(EntityDataItem::new(3, EntityDataValue::Boolean(v)));
                }
            }
            HostResponse::Ok
        }
        HostRequest::SetEntityFlags {
            eid,
            invulnerable,
            gravity,
            ai,
            silent,
            glowing,
            collidable,
            pose,
        } => {
            if let Some(e) = server.entity_of_mut(eid) {
                if let Some(v) = invulnerable {
                    e.permanently_invulnerable = v;
                }
                if let Some(v) = gravity {
                    e.no_gravity = !v;
                    e.push_meta(EntityDataItem::new(5, EntityDataValue::Boolean(!v)));
                }
                if let Some(v) = silent {
                    e.silent = v;
                    e.push_meta(EntityDataItem::new(4, EntityDataValue::Boolean(v)));
                }
                if let Some(v) = glowing {
                    e.glowing = v;
                }
                if let Some(v) = ai
                    && let EntData::Mob(m) = &mut e.data
                {
                    m.no_ai = !v;
                    let flags = m.mob_flags_byte();
                    e.push_meta(EntityDataItem::new(15, EntityDataValue::Byte(flags)));
                }
                if let Some(v) = collidable {
                    e.collidable = v;
                }
                if let Some(p_str) = pose.as_deref()
                    && let Some(p) = parse_pose_id(p_str)
                {
                    e.push_meta(EntityDataItem::new(6, EntityDataValue::Pose(p)));
                }
            }
            HostResponse::Ok
        }
        HostRequest::GetEntityEquipment { eid, slot } => {
            let idx = equipment_slot_idx(&slot);
            let b64 = server.entity_of(eid).and_then(|e| match (&e.data, idx) {
                (EntData::Mob(m), Some(i)) if i < m.living.equipment.len() => {
                    let st = &m.living.equipment[i];
                    if st.is_empty() {
                        None
                    } else {
                        Some(stack_to_b64(Some(st)))
                    }
                }
                (EntData::ArmorStand { equipment, .. }, Some(i)) if i < equipment.len() => {
                    let st = &equipment[i];
                    if st.is_empty() {
                        None
                    } else {
                        Some(stack_to_b64(Some(st)))
                    }
                }
                _ => None,
            });
            HostResponse::OptBytesB64 { value: b64 }
        }
        HostRequest::SetEntityEquipment {
            eid,
            slot,
            stack_b64,
            drop_chance,
        } => {
            let mut updated = None;
            if let Some(idx) = equipment_slot_idx(&slot)
                && let Some(e) = server.entity_of_mut(eid)
            {
                let stack = stack_from_b64(&stack_b64)
                    .unwrap_or_else(beichen_player::entity::living::empty_stack);
                match &mut e.data {
                    EntData::Mob(m) if idx < m.living.equipment.len() => {
                        m.living.equipment[idx] = stack.clone();
                        if idx < m.living.drop_chances.len() {
                            m.living.drop_chances[idx] =
                                mc_rules::mth::clamp_finite(drop_chance, 0.0, f32::MAX);
                        }
                        updated = Some((idx, stack));
                    }
                    EntData::ArmorStand { equipment, .. } if idx < equipment.len() => {
                        equipment[idx] = stack.clone();
                        updated = Some((idx, stack));
                    }
                    _ => {}
                }
            }
            if let Some((idx, stack)) = updated {
                if let Some(proto_slot) = equipment_slot_proto(idx) {
                    let mut body = Vec::new();
                    wp::SetEquipment {
                        entity: eid,
                        slots: vec![wp::EquipmentEntry {
                            slot: proto_slot,
                            stack: mc_protocol::item::Slot(if stack.is_empty() {
                                None
                            } else {
                                Some(stack)
                            }),
                        }],
                    }
                    .encode(&mut body);
                    server.send_entity_packet_to_trackers(
                        eid,
                        wp::SetEquipment::ID,
                        Bytes::from(body),
                        false,
                    );
                }
            }
            HostResponse::Ok
        }
        HostRequest::MountEntity {
            passenger_eid,
            vehicle_eid,
        } => {
            // Clear boarding cooldown for explicit addon mount requests so
            // back-to-back sit/ride calls succeed immediately.
            if let Some(p) = server.players_mut().players.get_mut(&passenger_eid) {
                p.boarding_cooldown = 0;
            }
            let ok = if server.players().players.contains_key(&vehicle_eid) {
                server.passenger_op(PassengerOp::MountOnPlayer {
                    passenger: passenger_eid,
                    vehicle: vehicle_eid,
                })
            } else {
                server.passenger_op(PassengerOp::Mount {
                    passenger: passenger_eid,
                    vehicle: vehicle_eid,
                }) || (server.entity_of(vehicle_eid).is_some()
                    && server.passenger_op(PassengerOp::RemountForced {
                        passenger: passenger_eid,
                        vehicle: vehicle_eid,
                    }))
            };
            HostResponse::Bool { value: ok }
        }
        HostRequest::DismountEntity { eid } => {
            server.passenger_op(PassengerOp::Dismount { entity: eid });
            HostResponse::Ok
        }
        HostRequest::SetMobTarget {
            mob_eid,
            target_eid,
        } => HostResponse::Bool {
            value: server.set_mob_target_player(mob_eid, target_eid),
        },
        HostRequest::MobMoveTo {
            mob_eid,
            target_eid,
            speed,
        } => HostResponse::Bool {
            value: server.mob_nav_move_to(mob_eid, target_eid, speed),
        },
        HostRequest::TameEntity { mob_eid, owner_eid } => {
            let owner_uuid = server
                .players()
                .players
                .get(&owner_eid)
                .map(|p| p.identity.uuid);
            let ok = if let (Some(u), Some(e)) = (owner_uuid, server.entity_of_mut(mob_eid))
                && let EntData::Mob(m) = &mut e.data
            {
                match &mut m.variant {
                    MobVariant::Wolf { tame, owner, .. }
                    | MobVariant::Cat { tame, owner, .. } => {
                        *tame = true;
                        *owner = Some(u);
                        true
                    }
                    _ => false,
                }
            } else {
                false
            };
            HostResponse::Bool { value: ok }
        }
        HostRequest::AddEntityEffect { eid, effect } => {
            let short = effect.effect.strip_prefix("minecraft:").unwrap_or(&effect.effect);
            let ok = if let (Some(def), Some(e)) =
                (MobEffect::from_name(short), server.entity_of_mut(eid))
                && let EntData::Mob(m) = &mut e.data
            {
                let mut inst = MobEffectInstance::new(def, effect.duration_ticks);
                inst.amplifier = effect.amplifier.max(0);
                inst.ambient = effect.ambient;
                inst.visible = effect.show_particles;
                inst.show_icon = effect.show_icon;
                m.living.effects.insert(def.id, inst);
                true
            } else {
                false
            };
            HostResponse::Bool { value: ok }
        }
        HostRequest::GetEntityNbt { eid } => {
            let b64 = server.entity_of(eid).map(|e| {
                let tag = beichen_player::entity::nbt::entity_to_nbt(e);
                B64.encode(encode_compound_network(&tag))
            });
            HostResponse::OptBytesB64 { value: b64 }
        }
        HostRequest::MergeEntityNbt { eid, nbt_b64 } => {
            let ok = B64
                .decode(&nbt_b64)
                .ok()
                .and_then(|b| decode_compound_network(&b))
                .is_some_and(|tag| server.load_nbt_into_entity(eid, &tag));
            HostResponse::Bool { value: ok }
        }

        // --- Recipes & Loot ---
        HostRequest::AddShapedRecipe {
            id,
            width,
            height,
            ingredients,
            result_b64,
        } => {
            let Some(result_stack) = stack_from_b64(&result_b64) else {
                return HostResponse::Bool { value: false };
            };
            let ing: Vec<Option<Ingredient>> = ingredients
                .into_iter()
                .map(|g| {
                    let items: Vec<Item> = g
                        .items
                        .iter()
                        .filter_map(|n| Item::from_name(n))
                        .collect();
                    if items.is_empty() {
                        None
                    } else {
                        Some(Ingredient::Items(items))
                    }
                })
                .collect();
            let ingredient_count = ing.iter().filter(|x| x.is_some()).count();
            let recipe = Recipe::Shaped {
                id: id.clone(),
                width,
                height,
                ingredients: ing,
                ingredient_count,
                symmetrical: false,
                result: ResultSpec {
                    item: result_stack.item,
                    count: result_stack.count,
                    patch: result_stack.patch,
                },
            };
            beichen_menu::recipes::remove_recipe(&id);
            state.custom_recipes.retain(|r| r != &id);
            beichen_menu::recipes::add_recipe(recipe);
            state.custom_recipes.push(id);
            HostResponse::Bool { value: true }
        }
        HostRequest::AddShapelessRecipe {
            id,
            ingredients,
            result_b64,
        } => {
            let Some(result_stack) = stack_from_b64(&result_b64) else {
                return HostResponse::Bool { value: false };
            };
            let ing: Vec<Ingredient> = ingredients
                .into_iter()
                .filter_map(|g| {
                    let items: Vec<Item> = g
                        .items
                        .iter()
                        .filter_map(|n| Item::from_name(n))
                        .collect();
                    (!items.is_empty()).then_some(Ingredient::Items(items))
                })
                .collect();
            let recipe = Recipe::Shapeless {
                id: id.clone(),
                ingredients: ing,
                result: ResultSpec {
                    item: result_stack.item,
                    count: result_stack.count,
                    patch: result_stack.patch,
                },
            };
            beichen_menu::recipes::remove_recipe(&id);
            state.custom_recipes.retain(|r| r != &id);
            beichen_menu::recipes::add_recipe(recipe);
            state.custom_recipes.push(id);
            HostResponse::Bool { value: true }
        }
        HostRequest::RemoveRecipe { id } => {
            beichen_menu::recipes::remove_recipe(&id);
            state.custom_recipes.retain(|r| r != &id);
            HostResponse::Ok
        }
        HostRequest::DisableVanillaRecipe { id } => {
            // P2-16: capture display ids BEFORE hiding so online clients drop stale recipe-book entries.
            let display_ids: Vec<i32> = beichen_menu::recipebook::displays_for_vanilla_unfiltered(&id)
                .into_iter()
                .map(|d| d.display.id)
                .collect();
            beichen_menu::recipes::disable_vanilla(&id);
            state.disabled_vanilla_recipes.insert(id.clone());
            if !display_ids.is_empty() {
                let pkt = cbui::RecipeBookRemove {
                    recipes: display_ids,
                };
                for p in server.players().players.values() {
                    if server
                        .players()
                        .advancements
                        .recipes_of(p.identity.uuid)
                        .is_some_and(|set| set.contains(&id))
                    {
                        p.conn.send(cbui::RecipeBookRemove::ID, &pkt);
                    }
                }
            }
            HostResponse::Ok
        }
        HostRequest::EnableVanillaRecipe { id } => {
            beichen_menu::recipes::enable_vanilla(&id);
            state.disabled_vanilla_recipes.remove(&id);
            let entries: Vec<cbui::RecipeBookAddEntry> =
                beichen_menu::recipebook::displays_for_recipe(&id)
                    .into_iter()
                    .map(|info| cbui::RecipeBookAddEntry::new(info.display, false, false))
                    .collect();
            if !entries.is_empty() {
                let pkt = cbui::RecipeBookAdd {
                    entries,
                    replace: false,
                };
                for p in server.players().players.values() {
                    if server
                        .players()
                        .advancements
                        .recipes_of(p.identity.uuid)
                        .is_some_and(|set| set.contains(&id))
                    {
                        p.conn.send(cbui::RecipeBookAdd::ID, &pkt);
                    }
                }
            }
            HostResponse::Ok
        }
        HostRequest::RollLootTable {
            table,
            origin,
            subject_eid,
        } => {
            let stacks = if let Some(eid) = subject_eid
                && let Some(p) = server.players().players.get(&eid)
            {
                let uuid = p.identity.uuid;
                server
                    .roll_loot_table_for(&table, [origin.x, origin.y, origin.z], uuid)
                    .unwrap_or_default()
            } else {
                server.eval_loot_table(&table, None, None, false, Some([origin.x, origin.y, origin.z]))
            };
            HostResponse::BytesListB64 {
                values: stacks.iter().map(|s| stack_to_b64(Some(s))).collect(),
            }
        }
    }
}

fn set_player_attribute(server: &mut dyn HostOps, eid: i32, attribute: &str, value: f64) {
    if !value.is_finite() {
        return;
    }
    let short = attribute.strip_prefix("minecraft:").unwrap_or(attribute);
    let snap = server.players_mut().players.get_mut(&eid).and_then(|p| {
        p.attributes
            .instances_mut()
            .iter_mut()
            .find(|i| i.def.name == short || i.def.name.ends_with(short))
            .map(|inst| {
                inst.set_base_value(value);
                beichen_state::hooks::attribute_snapshot(inst)
            })
    });
    if let Some(s) = snap {
        let mut body = Vec::new();
        wp::UpdateAttributes {
            entity_id: eid,
            attributes: vec![s],
        }
        .encode(&mut body);
        server.send_entity_packet_to_trackers(eid, wp::UpdateAttributes::ID, Bytes::from(body), true);
    }
}

fn equipment_slot_idx(slot: &str) -> Option<usize> {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND,
        SLOT_SADDLE,
    };
    Some(match slot.to_ascii_lowercase().as_str() {
        "mainhand" | "hand" => SLOT_MAINHAND,
        "offhand" => SLOT_OFFHAND,
        "feet" | "boots" => SLOT_FEET,
        "legs" | "leggings" => SLOT_LEGS,
        "chest" | "chestplate" => SLOT_CHEST,
        "head" | "helmet" => SLOT_HEAD,
        "body" => SLOT_BODY,
        "saddle" => SLOT_SADDLE,
        _ => return None,
    })
}

fn equipment_slot_proto(idx: usize) -> Option<mc_protocol::item::EquipmentSlot> {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND,
        SLOT_SADDLE,
    };
    use mc_protocol::item::EquipmentSlot;
    Some(match idx {
        SLOT_MAINHAND => EquipmentSlot::MainHand,
        SLOT_OFFHAND => EquipmentSlot::OffHand,
        SLOT_FEET => EquipmentSlot::Feet,
        SLOT_LEGS => EquipmentSlot::Legs,
        SLOT_CHEST => EquipmentSlot::Chest,
        SLOT_HEAD => EquipmentSlot::Head,
        SLOT_BODY => EquipmentSlot::Body,
        SLOT_SADDLE => EquipmentSlot::Saddle,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::EquipmentSlot;

    #[test]
    fn equipment_slot_idx_and_proto_cover_all_eight_slots() {
        let cases = [
            ("mainhand", EquipmentSlot::MainHand),
            ("offhand", EquipmentSlot::OffHand),
            ("feet", EquipmentSlot::Feet),
            ("legs", EquipmentSlot::Legs),
            ("chest", EquipmentSlot::Chest),
            ("head", EquipmentSlot::Head),
            ("body", EquipmentSlot::Body),
            ("saddle", EquipmentSlot::Saddle),
        ];
        for (name, expected) in cases {
            let idx = equipment_slot_idx(name).expect("known equipment slot");
            assert_eq!(equipment_slot_proto(idx), Some(expected), "slot {name}");
        }
        assert_eq!(equipment_slot_idx("unknown"), None);
    }
}
