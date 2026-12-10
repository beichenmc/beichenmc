//! Sleeping in a bed.
//!
//! - [`start_sleep_in_bed`]: `ServerPlayer.startSleepInBed`
//!   (`ServerPlayer`) → `Player.startSleepInBed`
//!   (`Player`) → `LivingEntity.startSleeping`
//!   (`LivingEntity`).
//! - [`stop_sleep_in_bed`] / [`stop_sleeping`]: `ServerPlayer.stopSleepInBed`
//!   (`ServerPlayer`) → `Player.stopSleepInBed`
//!   (`Player`) → `LivingEntity.stopSleeping`
//!   (`LivingEntity`).
//! - [`sleep_tick`]: `Player.tick`'s sleep counter and BED_RULE gate
//!   (`Player`) and `LivingEntity.tick`'s bed-exists check
//!   (`LivingEntity`).
//! - [`SleepStatus`] + [`update_sleeping_player_list`]: the per-level sleeper
//!   count (`SleepStatus`, `ServerLevel`) and the action-bar
//!   count (`ServerLevel.announceSleepStatus`, `ServerLevel`).
//! - [`set_respawn_position`]: `ServerPlayer.setRespawnPosition`
//!   (`ServerPlayer`), shared with the respawn-anchor path.
//! - [`set_bed_occupied`]: the `BedBlock.OCCUPIED` write both sleep paths use
//!   (`LivingEntity`; the villager sleep AI calls
//!   it too).

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_world::blocks::dir;
use beichen_world::environment::{BedGate, BedRuleSpec};
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::packets::play_clientbound_ui::{SetActionBarText, SystemChat};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_combat::health;
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_player::{meta, pose, RespawnConfig, GAMEMODE_CREATIVE, GAMEMODE_SPECTATOR};
use beichen_state::misc_state::SoundSource;

/// `Player.BedSleepingProblem` (`Player`). `message` is the
/// overlay key shown to the refused sleeper; `None` is `OTHER_PROBLEM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BedSleepingProblem {
    pub message: Option<&'static str>,
}

impl BedSleepingProblem {
    pub const TOO_FAR_AWAY: Self = Self { message: Some("block.minecraft.bed.too_far_away") };
    pub const OBSTRUCTED: Self = Self { message: Some("block.minecraft.bed.obstructed") };
    pub const NOT_SAFE: Self = Self { message: Some("block.minecraft.bed.not_safe") };
    pub const OTHER_PROBLEM: Self = Self { message: None };
}

/// `AbstractBedBlock.getBedRule` (`AbstractBedBlock`): a straw bed resolves
/// `STRAW_BED_RULE` (`StrawBedBlock.getBedEnvironmentAttribute`,
/// `StrawBedBlock`), every other bed `BED_RULE` (`BedBlock`).
pub fn bed_rule_of(server: &beichen_state::ServerState, level: LevelId, state: BlockState) -> BedRuleSpec {
    let spec = &server.level(level).spec;
    if is_straw_bed(state) {
        spec.straw_bed_rule
    } else {
        spec.bed_rule
    }
}

/// `StrawBedBlock` (`StrawBedBlock`), the only bed that is not `BedBlock`.
pub fn is_straw_bed(state: BlockState) -> bool {
    state.block().name().ends_with("straw_bed")
}

/// `BedRule.canSetSpawn(level)` of the bed block at `state`
/// (`ServerPlayer.setRespawnPosition` caller, `ServerPlayer`).
pub fn bed_can_set_spawn(server: &beichen_state::ServerState, level: LevelId, state: BlockState) -> bool {
    gate_open(bed_rule_of(server, level, state).can_set_spawn, server, level)
}

fn gate_open(gate: BedGate, server: &beichen_state::ServerState, level: LevelId) -> bool {
    match gate {
        BedGate::Always => true,
        BedGate::Never => false,
        // `Rule.WHEN_DARK` → `level.isDarkOutside()` (`Level`):
        // `!hasFixedTime && skyDarken >= 4`.
        BedGate::WhenDark => {
            let lvl = server.level(level);
            !lvl.spec.has_fixed_time && lvl.world.sky_darken() >= 4
        }
    }
}

/// `ServerPlayer.startSleepInBed(pos)` (`ServerPlayer`).
/// `pos` is the clicked bed half; the caller has already resolved it to the
/// head (`BedBlock.useWithoutItem`, `BedBlock`). On refusal the
/// returned problem carries the overlay key the caller sends.
pub fn start_sleep_in_bed(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) -> Result<(), BedSleepingProblem> {
    let Some(p) = server.players().players.get(&eid) else {
        return Err(BedSleepingProblem::OTHER_PROBLEM);
    };
    // `!this.isSleeping() && this.isAlive()` (`ServerPlayer`);
    // `isAlive` = `!isRemoved() && health > 0` and `dead` is `isDeadOrDying`.
    let alive = !p.dead && p.health > 0.0;
    if p.sleeping_pos.is_some() || !alive {
        return Err(BedSleepingProblem::OTHER_PROBLEM);
    }
    let level = p.level;
    let feet = p.pos;
    let creative = p.gamemode == GAMEMODE_CREATIVE;
    let yaw = p.y_rot;
    let facing = bed_facing(server, level, pos);
    // `getBedRule(level, pos)` of the clicked block (`ServerPlayer`).
    let rule = bed_rule_of(server, level, server.level(level).world.block_state(pos));
    let can_sleep = gate_open(rule.can_sleep, server, level);
    let can_set_spawn = gate_open(rule.can_set_spawn, server, level);
    // `bedInRange` (`ServerPlayer`).
    if !bed_in_range(feet, pos, facing) {
        return Err(BedSleepingProblem::TOO_FAR_AWAY);
    }
    // `bedBlocked` (`ServerPlayer`).
    if bed_blocked(server, level, pos, facing) {
        return Err(BedSleepingProblem::OBSTRUCTED);
    }
    // `setRespawnPosition(RespawnConfig(RespawnData.of(dim, pos, yRot, xRot),
    // false), true)` (`ServerPlayer`).
    if can_set_spawn {
        let cfg = RespawnConfig {
            pos,
            dimension: server.level(level).dimension.to_string(),
            angle: yaw,
            pitch: 0.0,
            forced: false,
        };
        set_respawn_position(server, eid, cfg, true);
    }
    if !can_sleep {
        return Err(BedSleepingProblem { message: rule.error_message });
    }
    // `if (!this.isCreative())` monster sweep (`ServerPlayer`).
    if !creative && monster_keeps_awake(server, level, pos, eid) {
        return Err(BedSleepingProblem::NOT_SAFE);
    }
    // `super.startSleepInBed(pos)` → `Player.startSleepInBed` (`Player`):
    // `LivingEntity.startSleeping` returns false on an empty `getSleepHeight`
    // (`LivingEntity`), which is `OTHER_PROBLEM`.
    let Some(height) = sleep_height(server, level, pos) else {
        return Err(BedSleepingProblem::OTHER_PROBLEM);
    };
    start_sleeping(server, eid, pos, height);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.sleep_timer = 0;
        // `ServerPlayer.startSleeping` → `resetStat(TIME_SINCE_REST)`
        // (`ServerPlayer`). The phantom spawner is the `TIME_SINCE_REST`
        // reader (`PhantomSpawner`).
        p.stats.reset_on_sleep();
    }
    // `this.awardStat(bedBlock.getSleptInBedStatType())` inside `ifRight`
    // (`ServerPlayer`).
    let slept_stat = slept_in_bed_stat(server.level(level).world.block_state(pos));
    crate::statistics::award(server, eid, slept_stat);
    // `if (canSetSpawn) CriteriaTriggers.SLEPT_IN_BED.trigger(this)` inside `ifRight`
    // (`ServerPlayer`).
    if can_set_spawn {
        on_slept_in_bed(server, eid);
    }
    // `if (!this.level().canSleepThroughNights()) sendOverlayMessage("sleep.not_possible")`
    // (`ServerPlayer`).
    if !can_sleep_through_nights(server) {
        send_overlay(server, eid, Text::translatable("sleep.not_possible".to_string()));
    }
    // `this.level().updateSleepingPlayerList()` (`ServerPlayer`).
    update_sleeping_player_list(server, level);
    Ok(())
}

/// `CriteriaTriggers.SLEPT_IN_BED.trigger(this)` (`ServerPlayer`).
pub fn on_slept_in_bed(server: &mut beichen_state::ServerState, eid: i32) {
    crate::advancements::slept_in_bed(server, eid);
}

/// `ServerPlayer.setRespawnPosition(config, showMessage)`
/// (`ServerPlayer`): with `show_message`, a config at a new
/// position sends `block.minecraft.set_spawn` (`SPAWN_SET_MESSAGE`,
/// `ServerPlayer`); the config is then stored.
pub fn set_respawn_position(server: &mut beichen_state::ServerState, eid: i32, cfg: RespawnConfig, show_message: bool) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    // `respawnConfig.isSamePosition(this.respawnConfig)` —
    // equal `GlobalPos` (dimension + block position).
    let same = p
        .respawn_point
        .as_ref()
        .is_some_and(|old| old.pos == cfg.pos && old.dimension == cfg.dimension);
    if show_message && !same {
        p.conn.send(
            SystemChat::ID,
            &SystemChat {
                content: Text::translatable("block.minecraft.set_spawn".to_string()),
                overlay: false,
            },
        );
    }
    p.respawn_point = Some(cfg);
}

/// `LivingEntity.startSleeping` (`LivingEntity`) for a player:
/// leave any vehicle, mark a bed half occupied,
/// pose `SLEEPING`, `setPosToBed` (`LivingEntity`, feet at
/// `bed.y + sleepHeight + 0.125`), zero the velocity and publish the sleeping position (`SLEEPING_POS`).
fn start_sleeping(server: &mut beichen_state::ServerState, eid: i32, bed: BlockPos, sleep_height: f64) {
    crate::passengers::dismount(server, eid);
    let Some(level) = server.players().players.get(&eid).map(|p| p.level) else { return };
    if is_bed(server.level(level).world.block_state(bed)) {
        set_bed_occupied(server, level, bed, true);
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.pose = pose::SLEEPING;
    p.meta_dirty = true;
    p.pos = Vec3::new(bed.x as f64 + 0.5, bed.y as f64 + sleep_height + 0.125, bed.z as f64 + 0.5);
    p.delta = Vec3::ZERO;
    p.sleeping_pos = Some(bed);
    p.meta_queue.push(EntityDataItem::new(
        meta::SLEEPING_POS,
        EntityDataValue::OptionalBlockPos(Some(bed)),
    ));
    server.mob_ai_players_changed();
}

/// `ServerPlayer.stopSleepInBed(forcefulWakeUp, updateLevelList)`
/// (`ServerPlayer`): the LEAVE_BED animation to tracking players
/// and self, `LivingEntity.stopSleeping` (the bed and the body), then
/// `Player.stopSleepInBed` (`Player`), then
/// `connection.teleport` to the stood-up body.
pub fn stop_sleep_in_bed(server: &mut beichen_state::ServerState, eid: i32, forceful_wake_up: bool, update_level_list: bool) {
    let Some((level, sleeping)) = server.players().players.get(&eid).map(|p| (p.level, p.sleeping_pos.is_some())) else {
        return;
    };
    if sleeping {
        // `ClientboundAnimatePacket(this, WAKE_UP)` — 26.3's action 0 is
        // `WAKE_UP` (`ClientboundAnimatePacket`; 26.2 used 2), sent to
        // tracking players and self.
        let mut body = Vec::with_capacity(8);
        mc_protocol::Encode::encode(&wp::Animate { id: eid, action: wp::Animate::WAKE_UP }, &mut body);
        server.broadcast_to_trackers(eid, wp::Animate::ID, Bytes::from(body), true);
    }
    stand_up_from_bed(server, eid);
    if update_level_list {
        update_sleeping_player_list(server, level);
    }
    // `this.sleepCounter = forcefulWakeUp ? 0 : 100` (`Player`).
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.sleep_timer = if forceful_wake_up { 0 } else { 100 };
    }
    // `this.connection.teleport(getX(), getY(), getZ(), getYRot(), getXRot())`
    // (`ServerPlayer`).
    if let Some((pos, y_rot, x_rot)) = server.players().players.get(&eid).map(|p| (p.pos, p.y_rot, p.x_rot)) {
        server.send_connection_teleport(eid, pos, y_rot, x_rot);
    }
}

/// `Player.stopSleeping()` → `stopSleepInBed(true, true)` (`Player`).
pub fn stop_sleeping(server: &mut beichen_state::ServerState, eid: i32) {
    stop_sleep_in_bed(server, eid, true, true);
}

/// `LivingEntity.stopSleeping` (`LivingEntity`) for a player.
/// A bed that is still a bed and whose chunk is loaded is released: its
/// `OCCUPIED` clears, and the body goes to `BedBlock.findStandUpPosition` for
/// its own dismount box (`BedBlock`), else to `above.y + 0.1`.
/// The body then turns to face the bed. The pose returns to STANDING and the
/// sleeping position clears in every case.
fn stand_up_from_bed(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, bed, yaw)) = server.players().players.get(&eid).map(|p| (p.level, p.sleeping_pos, p.y_rot)) else {
        return;
    };
    if let Some(bed) = bed {
        // `.filter(this.level()::hasChunkAt)` (LivingEntity).
        let loaded = server.level(level).world.chunk(ChunkPos::new(bed.x >> 4, bed.z >> 4)).is_some();
        if loaded && is_bed(server.level(level).world.block_state(bed)) {
            let facing = bed_facing(server, level, bed);
            set_bed_occupied(server, level, bed, false);
            // `onStopSleeping` → `destroyOnLeave` (`AbstractBedBlock`); only the
            // straw bed sets it (`StrawBedBlock`, `BedBlock` empty).
            let left = server.level(level).world.block_state(bed);
            if is_straw_bed(left) && bed_rule_of(server, level, left).destroy_on_leave {
                destroy_straw_bed(server, level, bed);
            }
            // `BedBlock.findStandUpPosition(type, level, bed, facing, getYRot())`
            // (LivingEntity); the fallback is `above` + 0.1.
            let stand = health::bed_stand_up_position(server, level, bed, facing, yaw, health::PLAYER_DISMOUNT)
                .unwrap_or_else(|| Vec3::new(bed.x as f64 + 0.5, bed.y as f64 + 1.1, bed.z as f64 + 0.5));
            // `lookDirection = atBottomCenterOf(bed).subtract(standUp).normalize()`
            // and `yaw = wrapDegrees(atan2 * 57.2957763671875 - 90)`.
            let new_yaw = health::look_at_yaw(stand, bed);
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                // `setPos(standUp)` — a player's position is its feet.
                p.pos = stand;
                p.y_rot = new_yaw;
                p.x_rot = 0.0;
                server.mob_ai_players_changed();
            }
        }
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        // `setPose(Pose.STANDING)` and `clearSleepingPos()` (`LivingEntity`).
        p.pose = pose::STANDING;
        p.meta_dirty = true;
        p.sleeping_pos = None;
        p.meta_queue.push(EntityDataItem::new(meta::SLEEPING_POS, EntityDataValue::OptionalBlockPos(None)));
    }
}

/// `Player.tick`'s sleep counter and BED_RULE gate (`Player`),
/// then `LivingEntity.tick`'s wake-up when the bed is gone or the player cannot
/// interact with the level (`LivingEntity`: a broken bed wakes
/// the sleeper on the next tick). Runs for every player every tick; the common
/// not-sleeping case is two field reads.
pub fn sleep_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((sleeping, timer, level, bed)) = server
        .players().players
        .get(&eid)
        .map(|p| (p.sleeping_pos.is_some(), p.sleep_timer, p.level, p.sleeping_pos))
    else {
        return;
    };
    if !sleeping {
        if timer > 0 {
            // The 110-tick wind-down after leaving the bed (`Player`).
            let next = if timer + 1 >= 110 { 0 } else { timer + 1 };
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.sleep_timer = next;
            }
        }
        return;
    }
    // `this.sleepCounter++; if (> 100) = 100` (`Player`).
    let timer = (timer + 1).min(100);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.sleep_timer = timer;
    }
    // `Player.tick` (`Player`): a bed block at the sleeper's cell whose
    // `getBedRule(level, pos).canSleep(level)` is false → `stopSleepInBed(false, true)`.
    // The port checks the bed cell (the head); vanilla checks the feet cell.
    let refuses = bed.is_some_and(|b| {
        let state = server.level(level).world.block_state(b);
        is_bed(state) && !gate_open(bed_rule_of(server, level, state).can_sleep, server, level)
    });
    if refuses {
        stop_sleep_in_bed(server, eid, false, true);
        return;
    }
    // `!canInteractWithLevel() || !checkBedExists()` → `stopSleeping()`
    // (`LivingEntity`).
    let can_interact = server
        .players().players
        .get(&eid)
        .is_some_and(|p| !p.dead && p.health > 0.0 && p.gamemode != GAMEMODE_SPECTATOR);
    let bed_exists = bed.is_some_and(|b| is_bed(server.level(level).world.block_state(b)));
    if !can_interact || !bed_exists {
        stop_sleeping(server, eid);
    }
}

/// The `BedBlock.OCCUPIED` write: `setBlock(pos, state.setValue(OCCUPIED,
/// occupied), 3)` (`LivingEntity`). A no-op when
/// the block is not a bed or already in that state. Shared by the player and
/// the villager sleep paths.
pub fn set_bed_occupied(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, occupied: bool) {
    let state = server.level(level).world.block_state(pos);
    if !is_bed(state) {
        return;
    }
    let want = if occupied { "true" } else { "false" };
    if beichen_world::blocks::prop(state, "occupied") == Some(want) {
        return;
    }
    let new_state = beichen_world::blocks::set(state, "occupied", want);
    server.set_block(level, pos, new_state, beichen_world::update::flags::UPDATE_ALL);
}

fn is_bed(state: BlockState) -> bool {
    state.block().name().ends_with("_bed")
}

/// `AbstractBedBlock.getSleepHeight` (`AbstractBedBlock`): the max Y of
/// the laid-on state's shape, `None` when `pos` is not a bed. A straw head lays
/// on its foot and is empty without one (`StrawBedBlock`).
pub fn sleep_height(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<f64> {
    let world = &server.level(level).world;
    let state = world.block_state(pos);
    if !is_bed(state) {
        return None;
    }
    let laid_on = if is_straw_bed(state) && beichen_world::blocks::prop(state, "part") == Some("head") {
        let (ox, _, oz) = dir::step(dir::opposite(bed_facing(server, level, pos)));
        let foot = world.block_state(BlockPos::new(pos.x + ox, pos.y, pos.z + oz));
        if !is_straw_bed(foot) || beichen_world::blocks::prop(foot, "part") != Some("foot") {
            return None;
        }
        foot
    } else {
        state
    };
    laid_on.collision_shape().iter().map(|aabb| aabb.max_y).reduce(f64::max)
}

/// `StrawBedBlock.destroyBed` (`StrawBedBlock`): the break sound at
/// `pos`, then `setBlockAndUpdate(pos, AIR)`; the foot follows through
/// `AbstractBedBlock.updateShape` (`AbstractBedBlock`).
pub fn destroy_straw_bed(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    crate::entities::broadcast_sound(server, level, "minecraft:block.straw_bed.break_leave", center, SoundSource::Blocks, 1.0, 1.0);
    let facing = bed_facing(server, level, pos);
    server.set_block(level, pos, BlockState::AIR, beichen_world::update::flags::UPDATE_ALL);
    // `updateShape` of the foot: its neighbour (the head) is now air, so it
    // becomes air too. The Rust port has no bed shape update, so it is cleared here.
    let (ox, _, oz) = dir::step(dir::opposite(facing));
    let foot_pos = BlockPos::new(pos.x + ox, pos.y, pos.z + oz);
    let foot = server.level(level).world.block_state(foot_pos);
    if is_straw_bed(foot) && beichen_world::blocks::prop(foot, "part") == Some("foot") {
        server.set_block(level, foot_pos, BlockState::AIR, beichen_world::update::flags::UPDATE_ALL);
    }
}

/// `AbstractBedBlock.getSleptInBedStatType` (`AbstractBedBlock`):
/// `StrawBedBlock` → `SLEEP_IN_STRAW_BED` (`StrawBedBlock`), else
/// `SLEEP_IN_BED`.
fn slept_in_bed_stat(state: BlockState) -> &'static str {
    if state.block().name().ends_with("straw_bed") {
        beichen_world::stats::SLEEP_IN_STRAW_BED
    } else {
        beichen_world::stats::SLEEP_IN_BED
    }
}

/// `BedBlock.FACING` of the bed half at `pos` (north when the state has none).
fn bed_facing(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> u8 {
    let state = server.level(level).world.block_state(pos);
    beichen_world::blocks::prop(state, "facing")
        .and_then(dir::from_name)
        .unwrap_or(dir::NORTH)
}

/// `ServerPlayer.isReachableBedBlock` (`ServerPlayer`): the
/// feet are within 3 blocks horizontally and 2 vertically of the bed's bottom
/// centre.
fn reachable_bed_block(feet: Vec3, bed: BlockPos) -> bool {
    let (cx, cy, cz) = (bed.x as f64 + 0.5, bed.y as f64, bed.z as f64 + 0.5);
    (feet.x - cx).abs() <= 3.0 && (feet.y - cy).abs() <= 2.0 && (feet.z - cz).abs() <= 3.0
}

/// `ServerPlayer.bedInRange` (`ServerPlayer`).
fn bed_in_range(feet: Vec3, pos: BlockPos, facing: u8) -> bool {
    let (ox, _, oz) = dir::step(dir::opposite(facing));
    reachable_bed_block(feet, pos) || reachable_bed_block(feet, BlockPos::new(pos.x + ox, pos.y, pos.z + oz))
}

/// `ServerPlayer.bedBlocked` (`ServerPlayer`) with
/// `Player.freeAt` (`Player`): the cell above the head and the
/// cell above the foot must not suffocate.
fn bed_blocked(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let (ox, _, oz) = dir::step(dir::opposite(facing));
    let above_foot = BlockPos::new(above.x + ox, above.y, above.z + oz);
    !free_at(server, level, above) || !free_at(server, level, above_foot)
}

fn free_at(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    !server.level(level).world.block_state(pos).physics().is_suffocating
}

/// The monster sweep of `ServerPlayer.startSleepInBed` (`ServerPlayer:
/// 1212-1224`): any `Monster` whose bounding box intersects the 16 × 10 × 16
/// box around the bed and whose `isPreventingPlayerRest` holds for `sleeper`.
/// Runs only on bed use, never per tick.
fn monster_keeps_awake(server: &beichen_state::ServerState, level: LevelId, bed: BlockPos, sleeper: i32) -> bool {
    let lvl = server.level(level);
    let (cx, cy, cz) = (bed.x as f64 + 0.5, bed.y as f64, bed.z as f64 + 0.5);
    let (bx0, by0, bz0) = (cx - 8.0, cy - 5.0, cz - 8.0);
    let (bx1, by1, bz1) = (cx + 8.0, cy + 5.0, cz + 8.0);
    lvl.entities.iter().any(|e| {
        if e.removed {
            return false;
        }
        let EntData::Mob(mob) = &e.data else { return false };
        if !mc_data::entity::is_monster(mob.type_name()) {
            return false;
        }
        // Mob positions are the body centre (see `villagers::snap_to_bed`).
        let (w, h) = mob.dims();
        let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
        // `AABB.intersects` (strict) against the search box.
        let hit = e.pos.x + hw > bx0
            && e.pos.x - hw < bx1
            && e.pos.y + hh > by0
            && e.pos.y - hh < by1
            && e.pos.z + hw > bz0
            && e.pos.z - hw < bz1;
        hit && prevents_player_rest(&mob.variant, sleeper)
    })
}

/// `Monster.isPreventingPlayerRest` (`Monster`): true for every
/// monster except a `ZombifiedPiglin` angry at the sleeper
/// (`ZombifiedPiglin` → `NeutralMob.isAngryAt`,
/// `NeutralMob`: the persistent anger target matches).
fn prevents_player_rest(variant: &MobVariant, sleeper: i32) -> bool {
    match variant {
        MobVariant::ZombifiedPiglin { anger_target, .. } => *anger_target == Some(sleeper),
        _ => true,
    }
}

/// `SleepStatus` (`server/players/SleepStatus`): one level's active and
/// sleeping player counts. The counts are refreshed only when a sleeper or a
/// player's membership changes (`ServerLevel.updateSleepingPlayerList`), never
/// per tick.
pub use beichen_state::misc_state::SleepStatus;

/// `ServerLevel.canSleepThroughNights()` (`ServerLevel`).
pub fn can_sleep_through_nights(server: &beichen_state::ServerState) -> bool {
    sleep_percentage(server) <= 100
}

/// The `players_sleeping_percentage` gamerule (`GameRules`).
pub fn sleep_percentage(server: &beichen_state::ServerState) -> i32 {
    beichen_world::gamerules::get_int(
        &server.core().gamerules,
        beichen_world::gamerules::rules::PLAYERS_SLEEPING_PERCENTAGE,
    ) as i32
}

/// `ServerLevel.updateSleepingPlayerList` (`ServerLevel`): retally
/// the level's active (non-spectator) and sleeping players, and when the count
/// changed announce it. Called on bed use, wake-up, and a player joining,
/// leaving or changing level — the same points vanilla calls it.
pub fn update_sleeping_player_list(server: &mut beichen_state::ServerState, level: LevelId) {
    let (mut active, mut sleeping, mut any) = (0, 0, false);
    for p in server.players().players.values().filter(|p| p.level == level) {
        any = true;
        if p.gamemode != GAMEMODE_SPECTATOR {
            active += 1;
            if p.sleeping_pos.is_some() {
                sleeping += 1;
            }
        }
    }
    if !any {
        return;
    }
    if server.level_mut(level).sleep_status.update(active, sleeping) {
        announce_sleep_status(server, level);
    }
}

/// `ServerLevel.announceSleepStatus` (`ServerLevel`): while the
/// rule can be satisfied, every player in the level gets the action bar —
/// `sleep.skipping_night` once enough sleepers, else the count against the
/// needed number (`sleep.players_sleeping`).
fn announce_sleep_status(server: &mut beichen_state::ServerState, level: LevelId) {
    if !can_sleep_through_nights(server) {
        return;
    }
    let percentage = sleep_percentage(server);
    let status = server.level(level).sleep_status;
    let text = if status.are_enough_sleeping(percentage) {
        Text::translatable("sleep.skipping_night".to_string())
    } else {
        Text::translatable_with(
            "sleep.players_sleeping",
            vec![
                Text::literal(status.amount_sleeping().to_string()),
                Text::literal(status.sleepers_needed(percentage).to_string()),
            ],
        )
    };
    use mc_protocol::Encode as _;
    let mut buf = Vec::new();
    SetActionBarText { text }.encode(&mut buf);
    let body = bytes::Bytes::from(buf);
    for p in server.players().players.values().filter(|p| p.level == level) {
        p.conn.send_shared(SetActionBarText::ID, body.clone());
    }
}

/// `player.sendOverlayMessage` — `ClientboundSetActionBarTextPacket`.
fn send_overlay(server: &beichen_state::ServerState, eid: i32, text: Text) {
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send(SetActionBarText::ID, &SetActionBarText { text });
    }
}

/// `ServerLevel.tick`'s sleep block (`ServerLevel`), run once per
/// level before the day clock advances. When `areEnoughSleeping` and
/// `areEnoughDeepSleeping` (a sleeper asleep for 100 ticks, `SleepStatus:
/// 16-19`) both hold, the overworld clock moves to the wake-up marker when
/// `advance_time` is set (`ServerClockManager.moveToTimeMarker`,
/// `ServerLevel`), every sleeper in the level wakes
/// (`wakeUpAllPlayers`, `ServerLevel`), and rain clears when
/// `advance_weather` is set (`ServerLevel`).
///
/// Cost per tick: one gamerule read and two integer compares per level, and the
/// player walk only once the cheap count test has passed.
pub fn night_skip_tick(server: &mut beichen_state::ServerState) {
    let percentage = sleep_percentage(server);
    for i in 0..server.worlds().levels.len() {
        let level = server.worlds().levels[i].id;
        let status = server.worlds().levels[i].sleep_status;
        if status.amount_sleeping() == 0
            || !status.are_enough_sleeping(percentage)
            || !are_enough_deep_sleeping(server, level, percentage)
        {
            continue;
        }
        // `dimensionType().defaultClock()` — only the overworld has a day clock.
        let overworld = level == LevelId::OVERWORLD;
        if overworld && beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::ADVANCE_TIME) {
            let lvl = server.level_mut(LevelId::OVERWORLD);
            lvl.world.level_dat.time_of_day = wake_up_time(lvl.world.level_dat.time_of_day);
        }
        wake_up_all_players(server, level);
        if overworld
            && beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::ADVANCE_WEATHER)
            && server.core().weather_rain
        {
            reset_weather_cycle(server);
        }
    }
}

/// `SleepStatus.areEnoughDeepSleeping` (`SleepStatus`): the level's
/// players asleep for at least 100 ticks (`Player.isSleepingLongEnough`) reach
/// the needed count.
fn are_enough_deep_sleeping(server: &beichen_state::ServerState, level: LevelId, percentage: i32) -> bool {
    let needed = server.level(level).sleep_status.sleepers_needed(percentage);
    let deep = server
        .players().players
        .values()
        .filter(|p| p.level == level && p.sleeping_pos.is_some() && p.sleep_timer >= 100)
        .count() as i32;
    deep >= needed
}

/// The wake-up clock target: `ClockTimeMarker.resolveTimeToMoveTo` for marker
/// tick 0 of the 24000-tick overworld day (`Timelines`, period from
/// `OVERWORLD_DAY`). A marker at tick 0 resolves to the next day start, a full
/// day ahead when the clock already sits on it (`ClockTimeMarker`).
fn wake_up_time(total: i64) -> i64 {
    const PERIOD: i64 = 24000;
    let from = total.rem_euclid(PERIOD);
    total + (PERIOD - from)
}

/// `ServerLevel.wakeUpAllPlayers` (`ServerLevel`): the sleeper count
/// clears, then every sleeping player of the level stops sleeping without a
/// level-list update (`stopSleepInBed(false, false)`).
fn wake_up_all_players(server: &mut beichen_state::ServerState, level: LevelId) {
    server.level_mut(level).sleep_status.remove_all_sleepers();
    let sleepers: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| p.level == level && p.sleeping_pos.is_some())
        .map(|(eid, _)| *eid)
        .collect();
    for eid in sleepers {
        stop_sleep_in_bed(server, eid, false, false);
    }
}

/// `ServerLevel.resetWeatherCycle` (`ServerLevel`): the wake-up weather
/// reset clears `rainTime`, `raining`, `thunderTime` and `thundering` and draws nothing;
/// `clearWeatherTime` is left alone. Goes through the real `WeatherData` (`world::weather`),
/// then sends the same start/stop game events a natural change sends.
fn reset_weather_cycle(server: &mut beichen_state::ServerState) {
    let before_rain = server.core().weather_rain;
    let before_thunder = server.core().weather_thunder;
    beichen_world::weather::reset_weather_cycle(&mut server.overworld_mut().world.weather);
    server.core_mut().weather_rain = server.overworld().world.weather.raining;
    server.core_mut().weather_thunder = server.overworld().world.weather.thundering;
    if before_rain {
        broadcast_game_event(server, 2, 0.0);
    }
    if before_thunder {
        broadcast_game_event(server, 8, 0.0);
    }
}

/// `PlayerList.broadcastAll(new ClientboundSetTimePacket(...))`
/// (`ServerClockManager.modifyClock`, `ServerClockManager`;
/// `createFullSyncPacket`): the clock frame reaches every player in
/// every level, so the world age and the clocks stay consistent across
/// dimensions. One encode, N shared sends.
pub fn broadcast_set_time(server: &beichen_state::ServerState, clocks: Vec<wp::ClockUpdate>) {
    let pkt = wp::SetTime { game_time: server.world_age_wire(), clocks };
    let mut body = Vec::with_capacity(24);
    mc_protocol::Encode::encode(&pkt, &mut body);
    server.broadcast_raw(wp::SetTime::ID, Bytes::from(body));
}

/// `ClientboundGameEventPacket` to every player (`PlayerList.broadcastAll`).
pub fn broadcast_game_event(server: &beichen_state::ServerState, event: u8, param: f32) {
    let mut body = Vec::with_capacity(5);
    mc_protocol::Encode::encode(&wp::GameEvent { event, param }, &mut body);
    server.broadcast_raw(wp::GameEvent::ID, Bytes::from(body));
}
