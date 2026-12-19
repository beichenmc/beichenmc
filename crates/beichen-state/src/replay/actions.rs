//! Record accepted gameplay transitions, not client requests or sampled pose guesses.
use crate::ServerState;
use beichen_replay::{MatchRecorder, ReplayEvent};
use mc_data::math::BlockPos;
use serde::Serialize;

fn player_action(
    server: &mut ServerState,
    eid: i32,
    mut emit: impl FnMut(&mut MatchRecorder, u32, u16, u8, &beichen_player::Player),
) {
    if server.services.replay.runs.is_empty() { return; }
    let Some(player) = server.players.players.get(&eid) else { return };
    for run in server.services.replay.runs.values_mut() {
        if !run.v8 { continue; }
        let Some(dim) = run.dim_for_level(player.level) else { continue };
        let Some(slot) = run.recorder.slot_of(player.identity.uuid.as_bytes()) else { continue };
        let tick = run.recorder.rel_tick(server.core.tick_count);
        emit(&mut run.recorder, tick, slot, dim, player);
    }
}

fn marker(tick: u32, kind: &str, data: impl Serialize, rec: &mut MatchRecorder) {
    if let Ok(label) = serde_json::to_string(&data) {
        rec.push_marker(tick, kind.into(), label);
    }
}

pub fn swing(server: &mut ServerState, eid: i32, hand: u8) {
    player_action(server, eid, |rec, tick, slot, _, _| {
        rec.push_event(ReplayEvent::Swing { tick, slot, offhand: hand == 1 });
    });
}

#[derive(Serialize)]
struct BlockAction<'a> {
    slot: u16, dim: u8, x: i32, y: i32, z: i32,
    state: u16, stage: i32, face: i32, hand: u8, item: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<&'a str>,
}

pub enum BlockActionKind<'a> {
    Start { stage: i32, face: i32 },
    Progress(i32),
    Abort,
    Break,
    Place { face: i32, hand: u8, sound: &'a str },
    Bucket { hand: u8, sound: &'a str },
}

pub fn block(server: &mut ServerState, eid: i32, pos: BlockPos, state: u16, action: BlockActionKind<'_>) {
    use BlockActionKind::*;
    player_action(server, eid, |rec, tick, slot, dim, p| {
        let (kind, stage, face, hand, sound) = match action {
            Start { stage, face } => ("v8.dig", stage, face, 0, None),
            Progress(stage) => ("v8.progress", stage, p.destroy_direction, 0, None),
            Abort => ("v8.abort", -1, p.destroy_direction, 0, None),
            Break => ("v8.break", -1, p.destroy_direction, 0, None),
            Place { face, hand, sound } => ("v8.place", -1, face, hand, Some(sound)),
            Bucket { hand, sound } => ("v8.bucket", -1, -1, hand, Some(sound)),
        };
        let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
        let item = p.inventory.slots.get(flat).and_then(|s| s.0.as_ref()).map_or(0, |s| s.item.0);
        marker(tick, kind, BlockAction {
            slot, dim, x: pos.x - rec.offset_x, y: pos.y, z: pos.z - rec.offset_z,
            state, stage, face, hand, item, sound,
        }, rec);
    });
}

#[derive(Serialize)]
struct Use { slot: u16, dim: u8, hand: u8, item: u16, remaining: i32 }

pub fn item(server: &mut ServerState, eid: i32, kind: &'static str) {
    player_action(server, eid, |rec, tick, slot, dim, p| {
        let Some(stack) = &p.use_item_stack else { return };
        marker(tick, kind, Use {
            slot, dim, item: stack.item.0, hand: p.use_item_hand, remaining: p.use_item_remaining,
        }, rec);
    });
}

#[derive(Serialize)]
struct Bite<'a> {
    slot: u16, dim: u8, x: f64, y: f64, z: f64,
    sound: &'a str, volume: f32, pitch: f32, particles: i32,
}

pub fn bite(server: &mut ServerState, eid: i32, sound: &str, volume: f32, pitch: f32, particles: i32) {
    player_action(server, eid, |rec, tick, slot, dim, p| {
        let (s, c) = (p.y_rot as f64).to_radians().sin_cos();
        marker(tick, "v8.bite", Bite {
            slot, dim, x: p.pos.x - rec.offset_x as f64 - s * 0.4,
            y: p.pos.y + beichen_player::pose_eye_height(p.pose) - 0.2,
            z: p.pos.z - rec.offset_z as f64 + c * 0.4,
            sound: if sound.starts_with("minecraft:") && sound.len() <= 128 { sound } else { "" },
            volume, pitch, particles,
        }, rec);
    });
}

#[derive(Serialize)]
struct Hit { slot: u16, dim: u8, x: f64, y: f64, z: f64, crit: bool, blocked: bool }

pub fn hit(server: &mut ServerState, eid: i32, crit: bool, blocked: bool) {
    player_action(server, eid, |rec, tick, slot, dim, p| {
        marker(tick, "v8.hit", Hit {
            slot, dim, x: p.pos.x - rec.offset_x as f64,
            y: p.pos.y + beichen_player::pose_eye_height(p.pose) * 0.7,
            z: p.pos.z - rec.offset_z as f64, crit, blocked,
        }, rec);
    });
}

#[derive(Serialize)]
struct Projectile {
    slot: Option<u16>, dim: u8, x: f64, y: f64, z: f64,
    id: i32, projectile: &'static str, target: Option<i32>, block: Option<[i32; 3]>,
}

pub fn projectile(server: &mut ServerState, id: i32, launch: bool, target: Option<i32>, block: Option<BlockPos>) {
    if server.services.replay.runs.is_empty() { return; }
    let Some(entity) = server.entity_of(id) else { return };
    let pos = entity.pos;
    let projectile = entity.kind.type_name();
    let level = server.entity_level(id);
    let owner = entity.owner.and_then(|eid| server.players.players.get(&eid)).map(|p| *p.identity.uuid.as_bytes());
    let kind = if launch { "v8.launch" } else { "v8.impact" };
    for run in server.services.replay.runs.values_mut() {
        if !run.v8 { continue; }
        let Some(binding) = run.levels.iter().find(|b| b.level_id == level) else { continue };
        if !binding.region.contains(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32) { continue; }
        let dim = binding.dim;
        let rec = &mut run.recorder;
        let slot = owner.as_ref().and_then(|uuid| rec.slot_of(uuid));
        if owner.is_some() && slot.is_none() { continue; }
        marker(rec.rel_tick(server.core.tick_count), kind, Projectile {
            slot, dim, x: pos.x - rec.offset_x as f64, y: pos.y, z: pos.z - rec.offset_z as f64,
            id, projectile, target, block: block.map(|p| [p.x - rec.offset_x, p.y, p.z - rec.offset_z]),
        }, rec);
    }
}
