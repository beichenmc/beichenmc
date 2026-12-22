#[allow(unused_imports)]
use bytes::Bytes;
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
#[allow(unused_imports)]
use mc_nbt::{Compound, Tag};
#[allow(unused_imports)]
use mc_protocol::item::{DataComponent, ItemStack, Slot};
#[allow(unused_imports)]
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
#[allow(unused_imports)]
use mc_protocol::packets::play_clientbound_world as wp;
#[allow(unused_imports)]
use mc_protocol::{Encode, Identifier};
#[allow(unused_imports)]
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot};
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput, HurtResult};
#[allow(unused_imports)]
use mc_rules::durability;
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant::Rand;
#[allow(unused_imports)]
use mc_rules::food::{self, FoodData, FoodTickAction, FoodTickCtx};

#[allow(unused_imports)]
use beichen_player::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::store::EntData;
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::gamerules;

#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::CombatOps as _;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// Respawn position resolution — `ServerPlayer.findRespawnPositionAndUseSpawnBlock`
// ---------------------------------------------------------------------------

/// `TeleportTransition` shape of the respawn resolution
/// (`ServerPlayer.findRespawnPositionAndUseSpawnBlock`,
/// `ServerPlayer`).
pub struct RespawnTransition {
    /// `respawnLevel` — the config's dimension level, else the overworld
    /// (default/missing paths).
    pub level: beichen_state::level::LevelId,
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    /// `TeleportTransition.missingRespawnBlock` — the config existed but its
    /// spawn block is unusable; `pos` is the level's shared spawn.
    pub missing_respawn_block: bool,
}

/// `(level, pos)` of the player's respawn config when its dimension is
/// loaded — portal code pre-gates the chunk on this before resolving
/// (`find_respawn_position_and_use_spawn_block` would read a cold chunk as
/// empty air).
pub fn respawn_config_location(
    server: &ServerState,
    eid: i32,
) -> Option<(beichen_state::level::LevelId, BlockPos)> {
    let cfg = server.players().players.get(&eid)?.respawn_point.as_ref()?;
    let level = server.level_by_dimension(&cfg.dimension)?;
    Some((level, cfg.pos))
}

/// `ServerPlayer.findRespawnPositionAndUseSpawnBlock`
/// (`ServerPlayer`): resolve the player's respawn config into
/// a transition. `consume_spawn_block` mirrors `!keepAllPlayerData` — a
/// respawn-anchor charge is spent only when the inventory is not kept
/// (`PlayerList`).
pub fn find_respawn_position_and_use_spawn_block(
    server: &mut ServerState,
    eid: i32,
    consume_spawn_block: bool,
) -> RespawnTransition {
    let config = server.players().players.get(&eid).and_then(|p| p.respawn_point.clone());
    // `RespawnConfig.getDimensionOrDefault` (`ServerPlayer`):
    // the config's dimension, else the overworld.
    let dimension = match &config {
        Some(c) => c.dimension.clone(),
        None => "minecraft:overworld".to_string(),
    };
    let Some(level) = server.level_by_dimension(&dimension) else {
        // `server.getLevel(...) == null` → `createDefault`.
        return default_respawn_transition(server);
    };
    let Some(config) = config else {
        return default_respawn_transition(server);
    };
    // Async-IO stand-in for vanilla's synchronous `getBlockState` load: a
    // cold spawn chunk cannot be read this tick — kick the load and use the
    // shared spawn (the next respawn retries with the chunk resident).
    let cp = ChunkPos::new(config.pos.x >> 4, config.pos.z >> 4);
    if server.level(level).world.chunk(cp).is_none() {
        server.level_mut(level).world.request_load(cp);
        return default_respawn_transition(server);
    }
    match find_respawn_and_use_spawn_block(server, level, &config, consume_spawn_block) {
        Some((pos, yaw, pitch)) => RespawnTransition {
            level,
            pos,
            yaw,
            pitch,
            missing_respawn_block: false,
        },
        // `TeleportTransition.missingRespawnBlock` (`ServerPlayer`).
        None => RespawnTransition { missing_respawn_block: true, ..default_respawn_transition(server) },
    }
}

/// `findRespawnAndUseSpawnBlock` (`ServerPlayer`): the
/// spawn-block half. `Some((pos, yaw, pitch))` when a stand-up position was
/// found; `None` = missing respawn block.
pub(super) fn find_respawn_and_use_spawn_block(
    server: &mut ServerState,
    level: beichen_state::level::LevelId,
    cfg: &beichen_player::RespawnConfig,
    consume_spawn_block: bool,
) -> Option<(Vec3, f32, f32)> {
    let state = server.level(level).world.block_state(cfg.pos);
    let name = state.block().name();
    if name == "minecraft:respawn_anchor" {
        let charge = beichen_world::blocks::prop(state, "charges")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        // `forced || charge > 0`, and `RespawnAnchorBlock.canSetSpawn(level)`
        // (`RespawnAnchorBlock` — the dimension's
        // `respawn_anchor_works` attribute).
        if (cfg.forced || charge > 0) && server.level(level).spec.respawn_anchor_works {
            let stand_up = respawn_anchor_stand_up_position(server, level, cfg.pos);
            if !cfg.forced && consume_spawn_block && stand_up.is_some() {
                // `level.setBlock(pos, charge - 1, 3)` (`ServerPlayer`).
                let next = beichen_world::blocks::set(state, "charges", &(charge - 1).to_string());
                server.set_block(
                    level,
                    cfg.pos,
                    next,
                    beichen_world::update::flags::UPDATE_NEIGHBORS
                        | beichen_world::update::flags::UPDATE_CLIENTS,
                );
            }
            return stand_up.map(|p| (p, look_at_yaw(p, cfg.pos), 0.0));
        }
    }
    if is_bed(state) {
        // `block instanceof AbstractBedBlock && getBedRule(level, pos).canSetSpawn(level)`
        // (`ServerPlayer`): the clicked block's own rule, straw beds included.
        if server.bed_can_set_spawn(level, state) {
            let facing = beichen_world::blocks::prop(state, "facing")
                .and_then(beichen_world::blocks::dir::from_name)
                .unwrap_or(beichen_world::blocks::dir::NORTH);
            if let Some(pos) = bed_stand_up_position(server, level, cfg.pos, facing, cfg.angle, PLAYER_DISMOUNT) {
                return Some((pos, look_at_yaw(pos, cfg.pos), 0.0));
            }
        }
    }
    if !cfg.forced {
        return None;
    }
    // Forced fallback (`ServerPlayer`): respawn on top of the
    // block when both it and the block above are free.
    let top = server.level(level).world.block_state(BlockPos::new(cfg.pos.x, cfg.pos.y + 1, cfg.pos.z));
    if is_possible_to_respawn_in_this(state) && is_possible_to_respawn_in_this(top) {
        return Some((up_from_bottom_center(cfg.pos, 0.1), cfg.angle, cfg.pitch));
    }
    None
}

/// Request and resolve the same column, including when a moving border has
/// left the original spawn chunk behind. The player stands at a block center.
fn shared_respawn_target(server: &ServerState) -> Vec3 {
    fn center(block: i32, min: f64, max: f64) -> f64 {
        let first = (min - 0.5).ceil() + 0.5;
        let last = (max - 0.5).ceil() - 0.5;
        if first > last {
            return (min + max) * 0.5;
        }
        (block as f64 + 0.5).clamp(first, last)
    }
    let spawn = server.spawn_block();
    let bounds = server.overworld().border.bounds();
    Vec3::new(
        center(spawn.x, bounds.min_x, bounds.max_x),
        spawn.y as f64,
        center(spawn.z, bounds.min_z, bounds.max_z),
    )
}

/// `TeleportTransition.createDefault`/`missingRespawnBlock` position: the
/// respawn dimension's shared spawn (`ServerLevel.getRespawnData`), adjusted
/// for the player (`Entity.adjustSpawnLocation` — the first motion-blocking
/// height, `top_solid + 1`). Yaw and pitch are the world spawn's `RespawnData`
/// angles, stored in `LevelDat::spawn_yaw` / `spawn_pitch`.
pub(super) fn default_respawn_transition(server: &ServerState) -> RespawnTransition {
    let level = beichen_state::level::LevelId::OVERWORLD;
    let spawn = shared_respawn_target(server);
    // `top_solid` reads a non-resident column as the build ceiling (y=320 → 321 mid-air, a fatal fall). Vanilla
    // loads the chunk, so a column that is still cold (the respawn wait timed out) keeps the spawn's own Y, as
    // the first join does (`Server::join_player`, bug sheet row 4).
    // `top_solid_opt` returns `MOTION_BLOCKING_NO_LEAVES` `getFirstAvailable`
    // (already the first air block above the solid surface — matching `Server::join_player`).
    let y = match server.level(level).world.top_solid_opt(spawn.x.floor() as i32, spawn.z.floor() as i32) {
        Some(first_air) => first_air,
        None => spawn.y as i32,
    };
    RespawnTransition {
        level,
        pos: Vec3::new(spawn.x, y.max(-60) as f64, spawn.z),
        yaw: server.overworld().world.level_dat.spawn_yaw,
        pitch: server.overworld().world.level_dat.spawn_pitch,
        missing_respawn_block: false,
    }
}

/// `Vec3.atBottomCenterOf(pos)` — `(x + 0.5, y, z + 0.5)`.
pub(super) fn up_from_bottom_center(pos: BlockPos, y_offset: f64) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + y_offset, pos.z as f64 + 0.5)
}

/// `ServerPlayer.RespawnPosAngle.of`/`calculateLookAtYaw`
/// (`ServerPlayer`): the yaw that faces the spawn block.
pub fn look_at_yaw(position: Vec3, look_at: BlockPos) -> f32 {
    let dx = look_at.x as f64 + 0.5 - position.x;
    let dy = look_at.y as f64 - position.y;
    let dz = look_at.z as f64 + 0.5 - position.z;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let (lx, lz) = (dx / len, dz / len);
    wrap_degrees(((mc_rules::mth::atan2(lz, lx) * 57.2957763671875) - 90.0) as f32)
}

/// `Mth.wrapDegrees(float)` (`Mth`).
pub(super) fn wrap_degrees(angle: f32) -> f32 {
    let mut a = angle % 360.0;
    if a >= 180.0 {
        a -= 360.0;
    }
    if a < -180.0 {
        a += 360.0;
    }
    a
}

/// `RespawnAnchorBlock.findStandUpPosition` (RespawnAnchorBlock):
/// `RESPAWN_HORIZONTAL_OFFSETS`, then each offset one below, then one above,
/// then `(0, 1, 0)`; dangerous placements skipped first, then allowed.
pub(super) fn respawn_anchor_stand_up_position(
    server: &ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) -> Option<Vec3> {
    // `RespawnAnchorBlock.RESPAWN_HORIZONTAL_OFFSETS`.
    const HORIZONTAL: [(i32, i32, i32); 8] = [
        (0, 0, -1),
        (-1, 0, 0),
        (0, 0, 1),
        (1, 0, 0),
        (-1, 0, -1),
        (1, 0, -1),
        (-1, 0, 1),
        (1, 0, 1),
    ];
    let world = &server.level(level).world;
    for check_dangerous in [true, false] {
        // `RESPAWN_OFFSETS` = horizontal, then the same offsets one below,
        // then one above, then `(0, 1, 0)` (RespawnAnchorBlock).
        for (dx, dy, dz) in HORIZONTAL
            .iter()
            .copied()
            .chain(HORIZONTAL.iter().map(|(x, y, z)| (*x, y - 1, *z)))
            .chain(HORIZONTAL.iter().map(|(x, y, z)| (*x, y + 1, *z)))
            .chain(std::iter::once((0, 1, 0)))
        {
            let p = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            if let Some(v) = find_safe_dismount_location(world, p, check_dangerous, PLAYER_DISMOUNT) {
                return Some(v);
            }
        }
    }
    None
}

/// `BedBlock.isBunkBed` (BedBlock).
pub(super) fn is_bed(state: mc_data::block::BlockState) -> bool {
    state.block().name().ends_with("_bed")
}

/// `BedBlock.findStandUpPosition` (BedBlock) + the bunk-bed
/// variant. `forward` = the bed's `facing`, `yaw` = the body's yaw,
/// `ty` = the body's dismount box (`player` for a respawn, a villager's box for a
/// wake-up). Returns the feet position.
pub fn bed_stand_up_position(
    server: &ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    forward: u8,
    yaw: f32,
    ty: DismountType,
) -> Option<Vec3> {
    use beichen_world::blocks::dir;
    let right = dir::clockwise(forward);
    // `Direction right = forward.getClockWise(); side = right.isFacingAngle(yaw) ? right.getOpposite() : right`.
    let side = if dir_is_facing_angle(right, yaw) { dir::opposite(right) } else { right };
    let world = &server.level(level).world;
    let (fx, _, fz) = dir::step(forward);
    let (sx, _, sz) = dir::step(side);
    // `bedSurroundStandUpOffsets` (BedBlock).
    let surround: [(i32, i32); 10] = [
        (sx, sz),
        (sx - fx, sz - fz),
        (sx - fx * 2, sz - fz * 2),
        (-fx * 2, -fz * 2),
        (-sx - fx * 2, -sz - fz * 2),
        (-sx - fx, -sz - fz),
        (-sx, -sz),
        (-sx + fx, -sz + fz),
        (fx, fz),
        (sx + fx, sz + fz),
    ];
    // `bedAboveStandUpOffsets` (BedBlock).
    let above: [(i32, i32); 2] = [(0, 0), (-fx, -fz)];
    // `isBunkBed` — a bed directly below takes the surround/below/above
    // search order (BedBlock).
    if is_bed(world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))) {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        if let Some(p) = find_stand_up_at_offset(world, pos, &surround, true, ty) {
            return Some(p);
        }
        if let Some(p) = find_stand_up_at_offset(world, below, &surround, true, ty) {
            return Some(p);
        }
        if let Some(p) = find_stand_up_at_offset(world, pos, &above, true, ty) {
            return Some(p);
        }
        if let Some(p) = find_stand_up_at_offset(world, pos, &surround, false, ty) {
            return Some(p);
        }
        return find_stand_up_at_offset(world, below, &surround, false, ty)
            .or_else(|| find_stand_up_at_offset(world, pos, &above, false, ty));
    }
    // `bedStandUpOffsets` = surround + above (BedBlock).
    let offsets: Vec<(i32, i32)> = surround.iter().chain(above.iter()).copied().collect();
    find_stand_up_at_offset(world, pos, &offsets, true, ty)
        .or_else(|| find_stand_up_at_offset(world, pos, &offsets, false, ty))
}

/// `Block.findStandUpPositionAtOffset` (BedBlock): the y of
/// every candidate is the bed's y.
pub(super) fn find_stand_up_at_offset(
    world: &beichen_world::World,
    pos: BlockPos,
    offsets: &[(i32, i32)],
    check_dangerous: bool,
    ty: DismountType,
) -> Option<Vec3> {
    for &(dx, dz) in offsets {
        let p = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
        if let Some(v) = find_safe_dismount_location(world, p, check_dangerous, ty) {
            return Some(v);
        }
    }
    None
}

/// `Direction.isFacingAngle` (`Direction`) — the ray at `yaw`
/// points into the direction's horizontal normal.
pub(super) fn dir_is_facing_angle(dir: u8, yaw: f32) -> bool {
    let radians = yaw * 0.017453292;
    let dx = -mc_rules::mth::sin(f64::from(radians));
    let dz = mc_rules::mth::cos(f64::from(radians));
    let (nx, _, nz) = beichen_world::blocks::dir::step(dir);
    nx as f32 * dx + nz as f32 * dz > 0.0
}

/// The entity box `DismountHelper.findSafeDismountLocation` tests
/// (`type.getDimensions().makeBoundingBox(position)`) and whether the type is
/// `EntityType.PLAYER`. Only players also refuse `INVALID_SPAWN_INSIDE`
/// (`DismountHelper`).
#[derive(Clone, Copy, Debug)]
pub struct DismountType {
    /// `EntityDimensions.width`.
    pub width: f64,
    /// `EntityDimensions.height`.
    pub height: f64,
    /// `type == EntityTypes.PLAYER`.
    pub player: bool,
}

/// `EntityType.PLAYER` dismount box (0.6 × 1.8).
pub const PLAYER_DISMOUNT: DismountType = DismountType { width: 0.6, height: 1.8, player: true };

/// `DismountHelper.findSafeDismountLocation(type, level, pos, checkDangerous)`
/// (`DismountHelper`). The world-border half of the check is skipped
/// (the port's border is always the default 30M bounds here).
pub(super) fn find_safe_dismount_location(
    world: &beichen_world::World,
    pos: BlockPos,
    check_dangerous: bool,
    ty: DismountType,
) -> Option<Vec3> {
    let state = world.block_state(pos);
    if check_dangerous && player_is_block_dangerous(state) {
        return None;
    }
    let floor_height = block_floor_height(world, pos);
    // `DismountHelper.isBlockFloorValid`: `!Double.isInfinite(h) && h < 1.0`.
    if floor_height.is_infinite() || floor_height >= 1.0 {
        return None;
    }
    if check_dangerous
        && floor_height <= 0.0
        && player_is_block_dangerous(world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z)))
    {
        return None;
    }
    let position = up_from_bottom_center(pos, floor_height);
    let aabb = dismount_box(position, ty);
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    if mc_physics::box_collides(aabb, &getter, &[], None) {
        return None;
    }
    // `DismountHelper`: only `EntityType.PLAYER` is refused inside or
    // above `INVALID_SPAWN_INSIDE` (`EntityType`).
    let above = world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z));
    if ty.player
        && (state.block().is_in_tag("minecraft:invalid_spawn_inside")
            || above.block().is_in_tag("minecraft:invalid_spawn_inside"))
    {
        return None;
    }
    Some(position)
}

/// `EntityDimensions.makeBoundingBox(position)` for a dismount type.
pub(super) fn dismount_box(position: Vec3, ty: DismountType) -> Aabb {
    let half = ty.width / 2.0;
    Aabb::new(position.x - half, position.y, position.z - half, position.x + half, position.y + ty.height, position.z + half)
}

/// `CollisionGetter.getBlockFloorHeight(shape, belowShape)`
/// (`CollisionGetter`) over `nonClimbableShape`
/// (`DismountHelper`): the climb-shape (or an open trapdoor) is
/// not a floor.
pub(super) fn block_floor_height(world: &beichen_world::World, pos: BlockPos) -> f64 {
    let shape = non_climbable_shape(world, pos);
    if !shape.is_empty() {
        return shape.iter().map(|b| b.max_y).fold(f64::NEG_INFINITY, f64::max);
    }
    let below = non_climbable_shape(world, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let below_floor = below.iter().map(|b| b.max_y).fold(f64::NEG_INFINITY, f64::max);
    if below_floor >= 1.0 { below_floor - 1.0 } else { f64::NEG_INFINITY }
}

/// `DismountHelper.nonClimbableShape` (`DismountHelper`):
/// `CLIMBABLE` blocks and open trapdoors contribute no floor.
pub(super) fn non_climbable_shape(
    world: &beichen_world::World,
    pos: BlockPos,
) -> &'static [mc_data::math::Aabb] {
    use beichen_world::blocks::prop;
    let state = world.block_state(pos);
    let climbable = state.block().is_in_tag("minecraft:climbable");
    let open_trapdoor = state.block().name().ends_with("trapdoor")
        && prop(state, "open") == Some("true");
    if !climbable && !open_trapdoor {
        state.collision_shape()
    } else {
        &[]
    }
}

/// `EntityType.PLAYER.isBlockDangerous` (`EntityType`) —
/// players are not fire-immune, so `NodeEvaluator.isBurningBlock`
/// (`NodeEvaluator`) plus the four hazard blocks.
pub(super) fn player_is_block_dangerous(state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    let burning = state.block().is_in_tag("minecraft:fire")
        || matches!(name, "minecraft:lava" | "minecraft:magma_block" | "minecraft:lava_cauldron")
        || (name.ends_with("campfire")
            && beichen_world::blocks::prop(state, "lit") == Some("true"));
    burning
        || matches!(
            name,
            "minecraft:wither_rose"
                | "minecraft:sweet_berry_bush"
                | "minecraft:cactus"
                | "minecraft:powder_snow"
        )
}

/// `Block.isPossibleToRespawnInThis` (`Block`) with the
/// banner/pressure-plate/sign overrides (`AbstractBannerBlock`,
/// `BasePressurePlateBlock`, `SignBlock`).
pub(super) fn is_possible_to_respawn_in_this(state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    if name.ends_with("banner") || name.ends_with("sign") || name.ends_with("pressure_plate") {
        return true;
    }
    let phys = state.physics();
    !phys.solid && !phys.liquid
}

/// `client_command` action 0 (`PERFORM_RESPAWN`) — vanilla
/// `PlayerList.respawn` (`PlayerList`): reset state, send
/// `respawn` + `player_position` + `set_health` + abilities.
/// We keep `keep_inventory` handling in `die` already; respawn just
/// reinitializes vitals + teleports to spawn.
pub fn handle_respawn_packet(server: &mut ServerState, eid: i32) {
    // `handleClientCommand` PERFORM_RESPAWN's FIRST check
    // (`ServerGamePacketListenerImpl`): the player who just
    // watched the end credits (`wonGame`) respawns with `keepAllPlayerData`
    // — `dataToKeep` 1 (`PlayerList`), a fresh `ServerPlayer`'s
    // `portalCooldown` 0 (`createCommonSpawnInfo`, `ServerPlayer`)
    // — and the END→OVERWORLD `CHANGED_DIMENSION` trigger fires
    // . Vanilla checks `wonGame` BEFORE the `health > 0` gate
    //  — the credits-watcher is alive, so ordering this arm after
    // the alive gate drops the request entirely. The death hooks
    // (`on_respawn`, the duel restore) are for the KILLED arm and stay out;
    // the tracker resync at the tail applies to both (`PlayerList`
    // removes and re-pairs either way).
    if server.players().players.get(&eid).is_some_and(|p| p.won_game) {
        respawn_with(server, eid, true);
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.won_game = false;
        }
        server.adv_dimension_changed(
            eid,
            &Identifier::vanilla("the_end"),
            &Identifier::vanilla("overworld"),
        );
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
            tr.tick_count = 0;
            tr.needs_sync = true;
        }
        return;
    }

    // `handleClientCommand` PERFORM_RESPAWN (`ServerGamePacketListenerImpl
    //  Java`): `if (this.player.getHealth() > 0.0F) { return; }` —
    // an alive player's request is ignored before ANY side effect, the
    // GameMode `on_respawn` hook included: a stray respawn must never run
    // the mode's respawn shape (Meetups `Spectate` used to flip alive
    // survivors into spectators) nor the duel-loser restore.
    if !server.players().players.get(&eid).is_some_and(|p| p.dead) {
        return;
    }
    respawn_killed(server, eid);
}

/// A death respawn, from the client's `PERFORM_RESPAWN`, the immediate-respawn
/// compatibility branch, or a plugin's `Player::respawn`: one `PlayerRespawnEvent`
/// dispatch and one `PlayerList.respawn`, never a raw `respawn_with`.
///
/// Vanilla's `immediate_respawn` only clears the login packet's death-screen bit
/// (`PlayerList`,
/// `GameRules`); the client still sends
/// `PERFORM_RESPAWN`, whose killed arm runs the same `PlayerList.respawn`
/// (`ServerGamePacketListenerImpl`).
/// Bukkit's `PlayerRespawnEvent` belongs to that respawn, so the port's
/// immediate compatibility branch and `Player.spigot().respawn()` must dispatch
/// `GameMode::on_respawn` here too. False, changing nothing, for an alive or
/// absent player (`ServerGamePacketListenerImpl`).
pub fn respawn_killed(server: &mut ServerState, eid: i32) -> bool {
    if !server.players().players.get(&eid).is_some_and(|p| p.dead) {
        return false;
    }
    // Vanilla's `findRespawnPositionAndUseSpawnBlock` loads the bed/anchor chunk synchronously; here the loads are
    // requested and the respawn waits (the dead-player tick retries) before ANY side effect, so the mode's
    // `on_respawn` hook runs once, at the real respawn.
    if !respawn_chunks_ready(server, eid) {
        return false;
    }
    // `GameMode::on_respawn` decides the respawn shape — Meetups routes
    // dead players to spectator at the death spot (`respawn()` itself
    // still runs: it clears `dead`, restores vitals, dismisses the death
    // screen; the spectate position lands via the teleport below).
    let mut choice = beichen_state::hooks::RespawnChoice::Default;
    if server.listens(beichen_state::hooks::EventKind::Respawn) {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            choice = g.on_respawn(server.as_host_ops_mut(), eid);
        }
        let _ = server.swap_game_slot(g);
    }
    respawn(server, eid);
    // Duel-loser stash restore (gap 4): `duel_respawn_back` runs AFTER
    // `respawn()` cleared vitals — it restores inventory + spectator state
    // for pending losers; non-losers are untouched.
    if server.listens(beichen_state::hooks::EventKind::DuelRespawn) {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.duel_respawn_hook(server.as_host_ops_mut(), eid);
        }
        let _ = server.swap_game_slot(g);
    }
    if let beichen_state::hooks::RespawnChoice::Spectate(pos) = choice {
        // Only a real respawn reaches here: the gate at the top rejected
        // alive requests and `respawn()` just cleared `dead`.
        server.set_gamemode(eid, beichen_player::GAMEMODE_SPECTATOR);
        let lvl = server.player_level(eid);
        server.teleport_player(eid, lvl, pos, 0.0, 0.0);
    }
    // `PlayerList.respawn` — viewers get `remove_entities` then a fresh
    // add + tracked-entity sync (ServerEntity re-adds its own metadata,
    // position, effects). Force the next `entity_sync_tick` to emit the
    // full resync so a despawned-then-respawned entity doesn't leave the
    // client's stale 'dead/red' snapshot (seen_by was cleared on remove).
    // `needs_sync` stays clear: a fresh `ServerEntity` starts with `needsSync` false (`ServerEntity`,
    // `Entity`), so its first pass sends no `set_entity_motion` for the new player's delta. `tick_count = 0`
    // makes the pass due.
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.tick_count = 0;
    }
    true
}
/// Ticks a death respawn waits for its target chunks before it gives up and resolves with what is resident
/// (the shared spawn at its own Y; [`default_respawn_transition`]).
pub(super) const RESPAWN_CHUNK_WAIT_TICKS: u16 = 100;

/// Whether the chunks [`find_respawn_position_and_use_spawn_block`] reads are resident: the respawn config's
/// (bed / anchor block) and the shared spawn's (the fallback, and the Y source for the default transition).
/// Vanilla loads them synchronously inside `ServerPlayer.findRespawnPositionAndUseSpawnBlock`
/// (`ServerPlayer`, `getBlockState`/`getHeight` on the level); a cold chunk here would read as
/// empty air, so a death outside the bed's view distance (its chunk unloads 200 ticks after the last viewer
/// leaves) ignored the bed. Requests the missing loads and counts the wait; after
/// [`RESPAWN_CHUNK_WAIT_TICKS`] the respawn proceeds anyway so a chunk that cannot load never strands the player.
pub(super) fn respawn_chunks_ready(server: &mut ServerState, eid: i32) -> bool {
    let mut needed: Vec<(beichen_state::level::LevelId, ChunkPos)> = Vec::with_capacity(2);
    if let Some((level, pos)) = respawn_config_location(server, eid) {
        needed.push((level, ChunkPos::new(pos.x >> 4, pos.z >> 4)));
    }
    let spawn = shared_respawn_target(server);
    let column = ChunkPos::new((spawn.x.floor() as i32) >> 4, (spawn.z.floor() as i32) >> 4);
    needed.push((beichen_state::level::LevelId::OVERWORLD, column));
    let mut ready = true;
    for (level, cp) in needed {
        if server.level(level).world.chunk(cp).is_none() {
            server.level_mut(level).world.request_load(cp);
            ready = false;
        }
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return true };
    if ready {
        p.respawn_chunk_wait = None;
        return true;
    }
    let waited = p.respawn_chunk_wait.unwrap_or(0);
    if waited >= RESPAWN_CHUNK_WAIT_TICKS {
        p.respawn_chunk_wait = None;
        return true;
    }
    p.respawn_chunk_wait = Some(waited + 1);
    false
}

pub fn respawn(server: &mut ServerState, eid: i32) {
    respawn_with(server, eid, false)
}

/// `PlayerList.respawn(player, keepAllPlayerData, removalReason)`
/// (`PlayerList`).
///
/// `keepAllPlayerData` is the ONLY input to the packet's `dataToKeep` byte:
///
/// ```java
/// byte dataToKeep = (byte)(keepAllPlayerData ? 1 : 0);
/// player.connection.send(new ClientboundRespawnPacket(player.createCommonSpawnInfo(playerLevel), dataToKeep));
/// ```
///
/// and the two callers are `handleClientCommand(PERFORM_RESPAWN)`
/// (`ServerGamePacketListenerImpl`): `true` only for the
/// end-credits return (`wonGame`, `RemovalReason.CHANGED_DIMENSION`), `false`
/// for a death respawn (`RemovalReason.KILLED`). So an ordinary death sends
/// **0** — `copyMetadata` is not a keep-inventory signal (that gamerule is
/// applied separately, by `restoreFrom`/the inventory restore).
///
/// This port used to derive the byte from the `keep_inventory` gamerule and
/// send 3, which the `death`/`respawn` packet_diff scenarios reported as a
/// `copyMetadata` DIFF against the oracle.
pub fn respawn_with(server: &mut ServerState, eid: i32, keep_all_player_data: bool) {
    let data_to_keep: u8 = u8::from(keep_all_player_data);
    // Split borrows: vitals reset needs `&mut Player`, but spawn lookup
    // and packet sends need `&Server`/`&Player.conn` — stage everything.
    // server-global: `level.dat` (hardcore flag) lives on the overworld —
    // `World.open_at(load_level_dat=false)` gives sub-dimensions a default.
    let hardcore = server.core().config.hardcore || server.overworld().world.level_dat.hardcore;
    // `PlayerList.respawn` (`PlayerList`) →
    // `findRespawnPositionAndUseSpawnBlock(!keepAllPlayerData, DO_NOTHING)`:
    // the respawn config's dimension level and its resolved spawn-block
    // stand-up position (or the shared spawn when the config is missing or
    // its block is unusable — `missingRespawnBlock`).
    // `handleClientCommand(PERFORM_RESPAWN)` (`ServerGamePacketListenerImpl
    //  Java`): an alive player's request is ignored — the same
    // gate `handle_respawn_packet`'s entry takes; this one also covers
    // direct `respawn()` callers (the spawn-block lookup can consume an
    // anchor charge; a cross-level respawn detaches the player). The
    // end-credits return (`wonGame`) is the one alive case that respawns
    // .
    if !server.players().players.get(&eid).is_some_and(|p| p.dead || p.won_game) {
        return;
    }
    let respawn_config = server.players().players.get(&eid).and_then(|p| p.respawn_point.clone());
    // `PlayerList.respawn` passes `consumeSpawnBlock = !keepAllPlayerData`
    // (`PlayerList`) — a death respawn spends the respawn anchor's
    // charge even under `keep_inventory`; the end-credits return does not
    // (this port passed `!keep_inventory`, which both spared the charge on a
    // keep-inventory death and would have spent it on a credits return).
    let transition = find_respawn_position_and_use_spawn_block(server, eid, !keep_all_player_data);
    let target_level = transition.level;
    let pos = transition.pos;
    let (yr, xr) = (transition.yaw, transition.pitch);
    let from_level = server.player_level(eid);
    let cross = from_level != target_level;
    // `PlayerList.respawn` → `removePlayerImmediately(player, KILLED)` (`PlayerList`) removes the dead
    // player from its old level: `LivingEntity.remove` runs the effects' `onMobRemoved` there, at the death spot,
    // before the new player exists — and only for `KILLED`/`DISCARDED`
    // (`LivingEntity`), so the CHANGED_DIMENSION credits return does not.
    server.drop_respawning_players_leashes(eid);
    if !keep_all_player_data {
        trigger_on_death_mob_effects(server, eid);
    }
    // `Player.remove` (`Player`) runs inside `removePlayerImmediately` (`PlayerList`): the cursor and
    // 2x2 grid go through `InventoryMenu.removed` (dropped, the player is dead), and an open menu closes server-side
    // (`doCloseContainer` → `removed` → `stopOpen`, so a chest's lid event and opener count drop, `ServerPlayer`).
    // No `ContainerClose` packet goes out: the new player object starts with the inventory menu, and the client resets its
    // screen on `Respawn`.
    server.remove_player_menus(eid);
    if cross {
        // `serverPlayer.level().removePlayerImmediately(player, …)` runs
        // BEFORE the new player is added to the destination level.
        server.detach_player_from_level(eid);
    }
    let keep_inv = gamerules::get_bool(&server.core().gamerules, gamerules::rules::KEEP_INVENTORY);
    // Vanilla copies permanent modifiers only on the credits return. Paper
    // and Purpur preserve them on death too, independently of keepInventory.
    let keep_permanent = keep_all_player_data || server.core().knobs.base != beichen_paper::KnobBase::Vanilla;
    let hardcore_spectate;
    let (pos, gamemode) = {
        server.mob_ai_players_changed();
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        p.dead = false;
        // `PlayerList.respawn` → `restoreFrom` (`ServerPlayer`): the fresh player keeps its inventory,
        // experience and score only under `keepAllPlayerData`, `keepInventory`, or for a spectator
        // (`transferInventoryXpAndScore`); otherwise they start at zero.
        if !(keep_all_player_data || keep_inv || p.gamemode == beichen_player::GAMEMODE_SPECTATOR) {
            p.xp_level = 0;
            p.xp_progress = 0.0;
            p.xp_total = 0;
            p.score = 0;
        }
        // A respawn is a new `ServerPlayer` in vanilla: its location-dependent
        // enchantments and their attribute modifiers start over.
        p.active_location.clear();
        p.last_block_pos = None;
        // `PlayerList.respawn`: `if (!respawnInfo.missingRespawnBlock())
        // player.copyRespawnPosition(serverPlayer)` — the fresh player object
        // starts without a config, so a missing block drops it (the next
        // death falls back to the shared spawn).
        if transition.missing_respawn_block {
            p.respawn_point = None;
        }
        // `restartClientLoadTimerAfterRespawn`
        // (`ServerGamePacketListenerImpl`, called from
        // `handleClientCommand` PERFORM_RESPAWN /).
        p.waiting_for_respawn = false;
        p.client_load_timeout = 60;
        for inst in p.attributes.instances_mut() {
            inst.strip_respawn_modifiers(keep_permanent);
        }
        // `PlayerList.respawn` (`PlayerList`) builds a NEW `ServerPlayer`
        // and `restoreFrom` → `AttributeMap.assignBaseValues` (`AttributeMap`)
        // walks every instance the OLD map holds: each one is created on the new map and
        // `replaceFrom` → `setDirty` (`AttributeInstance`), so the WHOLE
        // materialized set is in `attributesToSync` and goes out with the next
        // `sendDirtyEntityData` (`ServerEntity`) — nothing rides the respawn
        // packet itself. Marking them here is what reproduces that packet.
        p.attributes.mark_respawn_dirty();
        // `restoreFrom` (`ServerPlayer`): `keepAllPlayerData`
        // keeps the player's health, food and effects (`setHealth(old)`, the
        // old `foodData`, every `MobEffectInstance` re-added) — the
        // end-credits return lands with its vitals intact. A death respawn
        // restores them to full.
        if !keep_all_player_data {
            // Health restores AFTER the strip so `max_health` is read from the
            // fresh map (`ServerPlayer.restoreFrom` order: `assignBaseValues`
            // then `setHealth(getMaxHealth())`).
            p.health = p.attributes.value("max_health") as f32;
            p.absorption = 0.0;
            p.food = 20;
            p.saturation = 5.0;
            p.food_data = FoodData::default();
            p.exhaustion = 0.0;
            p.effects.clear();
        }
        // `PlayerList.respawn` builds a new `ServerPlayer`, so `Entity.tickCount`
        // restarts at 0 (drives the infinite-effect and tickRegeneration cadence).
        p.tick_count = 0;
        p.damage_cooldown_time = 0;
        p.last_hurt = 0.0;
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
        p.air_supply = 300;
        p.drowning_ticks = 0;
        p.fire_ticks = 0;
        p.meta_dirty = true;
        p.pose = beichen_player::pose::STANDING;
        p.shared_flag_bits = 0;
        p.input_shift = false;
        p.input_sprint = false;
        p.input_jump = false;
        // `PlayerList.respawn` builds a NEW `ServerPlayer` and
        // `ServerPlayer.restoreFrom` never copies `portalCooldown`
        // (`ServerPlayer`) — it stays the new object's 0,
        // which is also the `portal_cooldown` the respawn packet carries
        // (`createCommonSpawnInfo`, `ServerPlayer`). `portalProcess`
        // is copied only under `keepAllPlayerData` (`ServerPlayer`).
        p.portal_cooldown = 0;
        if !keep_all_player_data {
            p.portal_process = None;
        }
        // A fresh `ServerPlayer` starts every synched accessor at its
        // `defineSynchedData` default, so `DATA_LIVING_ENTITY_FLAGS` is 0
        // again (`LivingEntity`); the dead body's off-hand-use bit
        // (all `stopUsingItem` leaves) does not carry over. The
        // client's entity is re-created by the respawn packet, so its copy of
        // the byte is the default too: reset the shadow beside it and the
        // flush sends nothing (`getNonDefaultValues` has no entry to send).
        p.living_flags = 0;
        p.meta_shadow.living_flags = 0;
        // `PlayerList.respawn` builds a new `ServerPlayer`, whose `updateOptions` dirties the skin-part and
        // main-hand entries again; the client's copy is gone, so the owner needs them resent.
        p.queue_client_model_options();
        // `Entity.remove(Reason.CHANGED_DIMENSION)` dismounts
        // (`Entity`): the respawned player leaves a vehicle
        // and drops its camera back to itself (`PlayerList.respawn`'s
        // `setCamera` is implicit in the fresh object).
        p.camera = None;
        // `isHardcore` is checked only on the death arm of `handleClientCommand`
        // (`ServerGamePacketListenerImpl`) — the end-credits
        // return keeps the player's gamemode.
        // The switch itself goes through `ServerState::set_gamemode` after the
        // respawn packets (player-info broadcast, hook, spectator edges); the
        // Respawn packet below already carries the spectator mode.
        hardcore_spectate = hardcore
            && !keep_all_player_data
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR;
        // `player.setServerLevel(level)` — the respawn player object is
        // created in the destination level (`PlayerList.respawn`).
        p.level = target_level;
        p.pos = pos;
        p.delta = Vec3::default();
        p.on_ground = false;
        (
            pos,
            if hardcore_spectate { beichen_player::GAMEMODE_SPECTATOR } else { p.gamemode },
        )
    };
    // Even same-level respawn removes the old player and appends the replacement
    // (`PlayerList`).
    server.level_mut(from_level).player_order.shift_remove(&eid);
    server.level_mut(target_level).player_order.insert(eid);
    server.passenger_detach(eid);
    // `ClientboundRespawnPacket` — `dataToKeep` bits:
    //   bit0 KEEP_ATTRIBUTE_MODIFIERS, bit1 KEEP_ENTITY_DATA
    //   (vanilla `PlayerList.respawn` (`PlayerList`) passes `keepAllPlayerData ? 1 : 0`,
    //    `keepAllPlayerData` = `keepInventory || !conquerEnd` — we use
    //    `keep_inventory` for the same effect).
    // Clear the chunk sender and bind it to `target_level` BEFORE sending `Respawn`
    // so no stale pre-respawn chunk from another dimension can be streamed after it.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.chunk_sender.clear_for_dimension_change(target_level.0);
    }
    {
        let p = server.players().players.get(&eid).unwrap();
        let conn = p.conn.clone();
        conn.send(wp::Respawn::ID, &wp::Respawn {
            common: wp::CommonPlayerSpawnInfo {
                dimension_type: server.level(target_level).dimension_type,
                dimension: server.level(target_level).dimension.clone(),
                game_type: wp::GameType(gamemode),
                previous_game_type: if hardcore_spectate {
                    Some(p.gamemode).map(wp::GameType)
                } else {
                    p.previous_gamemode.map(wp::GameType)
                },
                is_flat: target_level == beichen_state::level::LevelId::OVERWORLD
                    && server.core().config.is_flat_world(),
                // `ClientboundRespawnPacket`'s `CommonPlayerSpawnInfo` carries
                // `Player.lastDeathLocation` (`Player`): the client's
                // death screen and recovery compass read it.
                last_death_location: server
                    .players().players
                    .get(&eid)
                    .and_then(|p| p.last_death_location.clone()),
                portal_cooldown: 0,
                // `CommonPlayerSpawnInfo.sea_level` = the destination
                // `ChunkGenerator.getSeaLevel()` (`noise_settings/<dim>.json`
                // `sea_level`: overworld 63, nether 32, end 0) — the death
                // respawn may land in another dimension.
                sea_level: server.level(target_level).spec.sea_level,
            },
            data_to_keep,
        });
    }
    let tick_count = server.core().tick_count;
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.update_abilities();
        // `set_carried_item`, effects cleared → client clears on respawn
        // packet. Sync xp/inventory; `sync_health` follows `flush_attribute_sync`
        // below so non-default `max_health` reaches the client before `SetHealth`.
        p.sync_xp();
        p.sync_inventory();
        // `player_position` teleport ack — the client must confirm. The
        // rotation is the transition's (`respawnInfo.yRot()/xRot()`,
        // `PlayerList`), not the config spawn angles.
        p.awaiting_teleport += 1;
        p.awaiting_pos = Some(pos);
        p.awaiting_teleport_time = tick_count;
        p.y_rot = yr;
        p.x_rot = xr;
        let tid = p.awaiting_teleport;
        p.conn.send(wp::PlayerPosition::ID, &wp::PlayerPosition {
            teleport_id: tid,
            change: wp::PositionMoveRotation {
                pos,
                delta: Vec3::default(),
                y_rot: yr,
                x_rot: xr,
            },
            relatives: wp::Relatives(0),
        });
    }
    server.ac_on_player_teleport(eid, pos);
    // `PlayerList.respawn` (`PlayerList`): the abilities packet carries the
    // new mode's flags; the shared-flags bit 5 reflects the respawned mode, so a hardcore
    // spectator respawns invisible to the trackers and a survival respawn is visible.
    //
    // NO attribute reconcile here: the new `ServerPlayer` holds the old map's BASES and
    // nothing else (`restoreFrom` → `assignBaseValues`; `mark_respawn_dirty` above put
    // that state in the dirty set), and the inventory's equipment modifiers come back on
    // the NEXT tick, when the fresh entity's first `collectEquipmentChanges` sees the
    // kept stacks (`LivingEntity` →). Reconciling here re-applied them
    // inside the respawn tick and merged the two packs vanilla sends — measured against
    // the 26.3 oracle (2026-11-16), which ships the stripped set first and the re-applied
    // armour modifiers one tick later. `last_equipment` starts empty on the new player, so
    // the detection pass has to see empty here too.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.last_equipment = std::array::from_fn(|_| Slot(None));
        p.equipment_changed = [false; 6];
    }
    // Ship the stripped map NOW, in the respawn tick: vanilla's new `ServerPlayer` entries
    // are drained by that tick's `sendChanges` (`ServerEntity`), i.e. BEFORE
    // the first `collectEquipmentChanges` of the kept inventory marks the equipment
    // modifiers — measured on the 26.3 oracle (2026-11-16), which sends the stripped set
    // and then, one pass later, the re-applied armour modifiers as a second packet. Leaving
    // both to the next tick merged them into one packet the oracle never sends.
    flush_attribute_sync(server, eid);
    if let Some(p) = server.players().players.get(&eid) {
        p.sync_health();
    }
    update_invisibility_status(server, eid);
    // `this.sendActivePlayerEffects(player)` (`PlayerList`): a
    // `keepAllPlayerData` respawn carried the old player's effect list
    // (`restoreFrom` re-adds every `MobEffectInstance`, `ServerPlayer`),
    // so the client is told them again; the death arm cleared `p.effects`
    // above and this loop sends nothing.
    if keep_all_player_data {
        if let Some(p) = server.players().players.get(&eid) {
            let effects: Vec<_> = p
                .effects
                .values()
                .map(|instance| wp::UpdateMobEffect {
                    effect: instance.effect as i32,
                    entity_id: eid,
                    amplifier: instance.amplifier,
                    duration_ticks: instance.duration,
                    ambient: instance.ambient,
                    visible: instance.visible,
                    show_icon: instance.show_icon,
                    blend: false,
                })
                .collect();
            let conn = p.conn.clone();
            for pkt in effects {
                conn.send(wp::UpdateMobEffect::ID, &pkt);
            }
        }
    }
    // `player.sendPostEffects()` (`PlayerList`) runs on every
    // respawn, death or credits.
    crate::post_effects::send(server, eid);
    // `level.addRespawnedPlayer(player)` + `this.sendLevelInfo(player, level)`
    // (`PlayerList`) run for EVERY respawn, same level included:
    // the respawned `ServerPlayer` is a new object with an empty
    // `ChunkTrackingView`, so `ChunkMap` sends the whole view again, and
    // `sendLevelInfo` carries the `LEVEL_CHUNKS_LOAD_START` sentinel the
    // client's respawn loading screen waits for. Gating both on a dimension
    // change left a same-level respawn on "Loading terrain…" forever
    // (staging playtest 2026-10-24).
    {
        let center = {
            let p = server.players().players.get(&eid).expect("respawned player");
            p.chunk_pos()
        };
        server.attach_player_to_level(eid, target_level, center);
        // `PlayerList.respawn` ends with `sendPlayerPermissionLevel(player)`
        // (`PlayerList`) — the respawned player is a NEW ServerPlayer, so
        // the client is told its permission level again (`EntityEvent`
        // 24..=28). Without it the client keeps whatever it had before the death,
        // and the `pvpdeath` packet_diff row read the oracle's second
        // `entity_status 24` as missing on ours.
        server.send_permission_level(eid);
        server.send_level_info(eid, target_level, yr, xr);
    }
    if hardcore_spectate {
        // Hardcore death arm: full `changeGameModeForPlayer` path so other
        // clients get `PlayerInfoUpdate(UpdateGameMode)`, the
        // `on_gamemode_change` hook fires and the spectator edges run.
        server.set_gamemode(eid, beichen_player::GAMEMODE_SPECTATOR);
    }
    // `TeleportTransition.missingRespawnBlock` → the
    // `NO_RESPAWN_BLOCK_AVAILABLE` game event (`ServerPlayer.teleport`,
    // `ServerPlayer`; `PlayerList.respawn`).
    if transition.missing_respawn_block {
        if let Some(p) = server.players().players.get(&eid) {
            p.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 0, param: 0.0 });
        }
    }
    // `PlayerList.respawn` (`PlayerList`): only on a
    // `!keepAllPlayerData` respawn — the death arm — a respawn config that
    // points at a respawn anchor plays `block.respawn_anchor.deplete` (the
    // charge was just spent); `keep_inventory` does not spare it.
    if !keep_all_player_data && !transition.missing_respawn_block {
        if let Some(cfg) = &respawn_config {
            let anchor_level = server.level_by_dimension(&cfg.dimension);
            let is_anchor = anchor_level.is_some_and(|l| {
                server.level(l).world.block_state(cfg.pos).block().name()
                    == "minecraft:respawn_anchor"
            });
            if is_anchor {
                if let Some(p) = server.players().players.get(&eid) {
                    let posv = Vec3::new(cfg.pos.x as f64, cfg.pos.y as f64, cfg.pos.z as f64);
                    let mut body = Vec::with_capacity(32);
                    wp::Sound {
                        sound: mc_protocol::item::SoundEvent::named(
                            "minecraft:block.respawn_anchor.deplete",
                        ),
                        source: 4,
                        x: (posv.x * 8.0) as i32,
                        y: (posv.y * 8.0) as i32,
                        z: (posv.z * 8.0) as i32,
                        volume: 1.0,
                        pitch: 1.0,
                        seed: server.next_sound_seed(),
                    }
                    .encode(&mut body);
                    p.conn.send_shared(wp::Sound::ID, Bytes::from(body));
                }
            }
        }
    }
    // Paper `PlayerList.respawn` → `sendAllPlayerInfo(serverPlayer)`
    // (`PlayerList` #20, added right after `player.setHealth`):
    // full attribute resend + held slot + reduced-debug entity event +
    // `IMMEDIATE_RESPAWN` game event. Vanilla respawn sends none of these
    // (`PlayerList`) — Paper-only, gated on the base knob.
    if server.core().knobs.base != beichen_paper::KnobBase::Vanilla {
        send_all_player_info(server, eid);
    }
    // `PlayerList.respawn` parity (`PlayerList` +
    // `ChunkMap.removeEntity`/`addEntity`, ChunkMap): viewers
    // get `remove_entities(eid)` for the corpse, then a fresh `add_entity` +
    // full metadata on the next `entity_sync_tick`. Without the remove the
    // client keeps rendering the corpse in the dying/red client-side state
    // (`deathTime`) — the jittering red corpse / post-round red tint.
    // (P5 `wt/graves` adds `tick_count=0` + `needs_sync` in
    // `handle_respawn_packet` — kept separate so both merge.)
    {
        // `pos` is Copy — captured above from the vitals-reset block.
        let spawn = pos;
        let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) else { return };
        // `TrackedEntity.broadcastRemoved` — `ClientboundRemoveEntitiesPacket`
        // to every current viewer, then drop the pairing set so the next
        // `entity_sync_tick` re-pairs from scratch (fresh `ServerEntity` =
        // reset position codec + full `sendPairingData`).
        let viewers: Vec<i32> = tr.seen_by.iter().copied().collect();
        tr.seen_by.clear();
        // Fresh `ServerEntity` state: position codec re-based at the respawn
        // position (else the first `sendChanges` emits a bogus cross-map
        // delta), rotation/motion baselines reset, teleport-sync forced so
        // the re-pair carries exact position + complete metadata.
        tr.codec.set_base(spawn);
        tr.last_sent_y_rot = 0;
        tr.last_sent_x_rot = 0;
        tr.last_sent_y_head_rot = 0;
        tr.last_sent_movement = Vec3::default();
        tr.teleport_delay = 401;
        // A fresh `ServerEntity` has `needsSync` false (`ServerEntity`): its movement branch
        // (`ServerEntity`) does not compare the new player's delta against the zero baseline. `sync_position`
        // forces the pass alone.
        tr.needs_sync = false;
        tr.sync_position = true;
        if !viewers.is_empty() {
            let mut body = Vec::with_capacity(8);
            wp::RemoveEntities { entity_ids: vec![eid] }.encode(&mut body);
            let bytes = Bytes::from(body);
            for cid in viewers {
                if let Some(p) = server.players().players.get(&cid) {
                    p.conn.send_shared(wp::RemoveEntities::ID, bytes.clone());
                }
            }
        }
    }
    // Re-pair the respawned player on the next `entity_sync_tick` (fresh
    // `add_entity` + full metadata, since `seen_by` was cleared above).
    server.players_mut().tracker.mark_dirty(eid);
}

/// `EntityPotionEffectEvent` gate — `LivingEntity` fires it from
/// `addEffect` (`LivingEntity`, `Action.ADDED`/`CHANGED`),
/// `removeEffect` (`Action.REMOVED`), `removeAllEffects`
/// (`LivingEntity`, `Action.CLEARED`) and the `tickEffects` expiry
/// branch (`Action.EXPIRATION`). Returning `false` cancels the write.
/// Masked on [`EventKind::PotionEffect`].
pub(super) fn potion_effect_gate(
    server: &mut ServerState,
    eid: i32,
    action: beichen_state::hooks::PotionEffectAction,
    instance: Option<&mut mc_rules::effects::MobEffectInstance>,
) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::PotionEffect) {
        return true;
    }
    let mut g = server.take_game_slot();
    let allow = g
        .as_mut()
        .map(|g| g.on_potion_effect(server.as_host_ops_mut(), eid, action, instance))
        .unwrap_or(true);
    let _ = server.swap_game_slot(g);
    allow
}

/// `LivingEntity.addEffect` (`LivingEntity`) — insert/update,
/// `onEffectStarted` (absorption), attribute modifiers, packet.
pub fn apply_effect(server: &mut ServerState, eid: i32, mut instance: MobEffectInstance) -> bool {
    let is_absorption = instance.effect_data().name == "minecraft:absorption";
    // `ServerPlayer.onEffectAdded`: a levitation effect start
    // snapshots the position + tick count for `LEVITATION`.
    let is_levitation = instance.effect_data().name == "minecraft:levitation";
    let amp = instance.amplifier;
    let tick_count = server.core().tick_count as i32;
    // `EntityPotionEffectEvent` — ADDED when the effect was not active,
    // CHANGED when the instance is being overwritten.
    let action = if server
        .players().players
        .get(&eid)
        .map(|p| p.effects.contains_key(&instance.effect))
        .unwrap_or(false)
    {
        beichen_state::hooks::PotionEffectAction::Changed
    } else {
        beichen_state::hooks::PotionEffectAction::Added
    };
    if !potion_effect_gate(server, eid, action, Some(&mut instance)) {
        return false;
    }
    let bytes = encode_update_mob_effect(eid, &instance, matches!(action, beichen_state::hooks::PotionEffectAction::Added));
    let changed = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
        let updated = effects::add_effect(&mut p.effects, instance, true);
        // `newEffect.onEffectStarted(this)` (`LivingEntity`) runs for every accepted add, whether or not
        // `update` changed the map: a golden apple over a stronger absorption still refills it.
        if is_absorption {
            p.absorption = effects::absorption_on_effect_started(p.absorption, amp);
            p.meta_dirty = true;
            p.sync_meta_absorption();
        }
        if updated && is_levitation && action == beichen_state::hooks::PotionEffectAction::Added {
            p.levitation_start_pos = Some(p.pos);
            p.levitation_start_time = tick_count;
        }
        updated
    };
    if !changed {
        return false;
    }
    // `ServerPlayer.onEffectAdded`/`onEffectUpdated` send the packet to the
    // subject's own connection only (`ServerPlayer`);
    // `LivingEntity` additionally relays it to a vehicle's PASSENGERS
    // (`sendEffectToPassengers`, `LivingEntity`) — not to the
    // tracker's `seen_by` set. The old broadcast put a `set_entity_effect`
    // on every observer's wire where vanilla sends none.
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send_shared(wp::UpdateMobEffect::ID, bytes);
    }
    refresh_attributes(server, eid);
    // `updateDirtyEffects` right after the add (`LivingEntity`).
    update_invisibility_status(server, eid);
    // `ServerPlayer.onEffectAdded`/`onEffectUpdated` (`ServerPlayer`).
    server.adv_effects_changed(eid);
    true
}

/// `LivingEntity.removeEffect` — remove + `remove_mob_effect` packet +
/// attribute refresh. Returns true when it existed.
///
/// `EntityPotionEffectEvent(Action.REMOVED)` gates it; see
/// [`remove_effect_actioned`] for the expiry path.
pub fn remove_effect(server: &mut ServerState, eid: i32, effect_id: u16) -> bool {
    remove_effect_actioned(server, eid, effect_id, beichen_state::hooks::PotionEffectAction::Removed)
}

/// [`remove_effect`] with an explicit `EntityPotionEffectEvent` action
/// (`Action.EXPIRATION` from the `tickEffects` branch).
pub fn remove_effect_actioned(
    server: &mut ServerState,
    eid: i32,
    effect_id: u16,
    action: beichen_state::hooks::PotionEffectAction,
) -> bool {
    // Masked: no instance clone, no hook — just the presence check.
    if server.listens(beichen_state::hooks::EventKind::PotionEffect) {
        let inst = server
            .players().players
            .get(&eid)
            .and_then(|p| p.effects.get(&effect_id))
            .cloned();
        let Some(mut inst) = inst else { return false };
        if !potion_effect_gate(server, eid, action, Some(&mut inst)) {
            return false;
        }
    } else if server
        .players().players
        .get(&eid)
        .map(|p| !p.effects.contains_key(&effect_id))
        .unwrap_or(true)
    {
        return false;
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
    if p.effects.remove(&effect_id).is_none() {
        return false;
    }
    // `ServerPlayer.onEffectsRemoved`: removing levitation
    // clears the tracked start.
    if effect_id == self::effect_id("minecraft:levitation") {
        p.levitation_start_pos = None;
    }
    let mut body = Vec::with_capacity(8);
    wp::RemoveMobEffect { entity_id: eid, effect: effect_id as i32 }.encode(&mut body);
    // `ServerPlayer.onEffectsRemoved` sends the packet to the subject only
    // (`ServerPlayer`); the vehicle-PASSENGER relay is
    // `LivingEntity`. Trackers must not get it.
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send_shared(wp::RemoveMobEffect::ID, Bytes::from(body));
    }
    refresh_attributes(server, eid);
    // `updateEffectVisibility` → `updateDirtyEffects` (`LivingEntity`):
    // the invisibility/glowing flags and the effect particles are recomputed
    // when the set changes, not only on the next tick — `/effect clear` and a
    // milk drink must drop bit 5 before the tracker's next pass.
    update_invisibility_status(server, eid);
    // `ServerPlayer.onEffectsRemoved` (`ServerPlayer`).
    server.adv_effects_changed(eid);
    true
}

/// `effect clear` — remove every effect (`removeAllEffects`,
/// `LivingEntity`). Each instance is gated with
/// `EntityPotionEffectEvent(Action.CLEARED)`; cancelled entries stay.
pub fn clear_effects(server: &mut ServerState, eid: i32) -> bool {
    let ids: Vec<u16> = server
        .players().players
        .get(&eid)
        .map(|p| p.effects.keys().copied().collect())
        .unwrap_or_default();
    if ids.is_empty() {
        return false;
    }
    let mut any = false;
    for id in ids {
        if remove_effect_actioned(server, eid, id, beichen_state::hooks::PotionEffectAction::Cleared) {
            any = true;
        }
    }
    any
}

/// Reconcile the player's LIVE `AttributeMap` with the transient modifier set its
/// state implies — the port's `LivingEntity.updateAttributes` plus every source
/// vanilla mutates attributes from: equipment (`LivingEntity.collectEquipmentChanges`
/// → `ItemAttributeModifiers`), effect modifiers, `setSprinting`, the location
/// enchantment effects, and `ServerPlayer.updatePlayerAttributes`' creative ranges.
///
/// Vanilla keeps ONE `AttributeMap` per entity and adds/removes modifiers in place,
/// and that map is the single source of the two sets a client is fed from:
/// `getSyncableAttributes` for pairing (`ServerEntity.sendPairingData`,
/// `ServerEntity`) and `getAttributesToSync` for the per-tick dirty pack
/// (`ServerEntity.sendDirtyEntityData`, `ServerEntity`). The port used to
/// rebuild a fresh map on every call and diff it by VALUE, which loses which
/// attributes the entity HOLDS (so pairing had to guess a fixed list) and turns the
/// dirty set into a value guess instead of `AttributeInstance.setDirty`. Reconciling
/// the live map is what makes one rule decide both.
pub(super) fn reconcile_attributes(server: &mut ServerState, eid: i32, changed: &[EquipmentSlot]) {
    // The transient set depends only on the equipped stacks, the sprint and creative flags, the effects
    // and the location effects. Every swing reconciles twice, so a call whose inputs are unchanged (and
    // no slot was just changed) reuses the set the last derivation stored on the player.
    let mut forced: Vec<(&'static str, String)> = Vec::new();
    let reuse = changed.is_empty()
        && server
            .players().players
            .get(&eid)
            .is_some_and(|p| p.attr_inputs.as_deref().is_some_and(|c| attribute_inputs_match(c, p, &server.core().enchantments)));
    if !reuse {
        let Some(inputs) = derive_attribute_inputs(server, eid, changed, &mut forced) else { return };
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        p.attr_inputs = Some(Box::new(inputs));
    }
    // Spigot attribute caps (`Attributes` #0-#2) and the Purpur
    // `clamp-attributes` switch (`RangedAttribute`) are map settings, not
    // per-call values: they are re-stamped on the map that lives on.
    let limits = (server.core().knobs.base != beichen_paper::KnobBase::Vanilla).then(|| {
        mc_rules::attributes::AttributeLimits {
            attack_damage: server.core().knobs.spigot.attack_damage,
            max_absorption: server.core().knobs.spigot.max_absorption,
            max_health: server.core().knobs.spigot.max_health,
            movement_speed: server.core().knobs.spigot.movement_speed,
        }
    });
    let clamp = !(server.core().knobs.base == beichen_paper::KnobBase::Purpur
        && !server.core().knobs.purpur.clamp_attributes);

    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let Some(inputs) = p.attr_inputs.as_deref() else { return };
    let desired = &inputs.desired;
    // Fast read-only verification when inputs matched and no slot changed:
    // if limits, clamp, tick-path materialization, and all transient modifiers already match,
    // skip `instances_mut()` (avoiding dirtying `pending_sync_mask` and cloning modifiers on every melee hit).
    let want_limits = limits.unwrap_or(mc_rules::attributes::AttributeLimits::VANILLA);
    if reuse
        && p.attributes.limits == want_limits
        && p.attributes.is_all_materialized(TICK_PATH_ATTR_MASK)
        && p.attributes.instances().iter().all(|inst| inst.clamp() == clamp)
    {
        let mut up_to_date = true;
        for inst in p.attributes.instances() {
            if inst.modifiers_with_permanence().any(|(m, perm)| {
                !perm && !desired.iter().any(|(def, want)| def.name == inst.def.name && want.id == m.id)
            }) {
                up_to_date = false;
                break;
            }
        }
        if up_to_date {
            for &(def, ref want) in desired.iter() {
                let matched = p.attributes.get(def.name).is_some_and(|inst| {
                    inst.modifiers_with_permanence().any(|(m, perm)| {
                        !perm && m.id == want.id && m.amount.to_bits() == want.amount.to_bits() && m.operation == want.operation
                    })
                });
                if !matched {
                    up_to_date = false;
                    break;
                }
            }
        }
        if up_to_date {
            return;
        }
    }
    if let Some(limits) = limits {
        p.attributes.set_limits(limits);
    }
    // Purpur `clamp-attributes` (`RangedAttribute`): skip sanitize
    // only when the Purpur base turns the flag off. Vanilla/Paper always clamp.
    for inst in p.attributes.instances_mut() {
        inst.set_clamp(clamp);
    }
    // Remove the transient modifiers this state no longer implies (vanilla's
    // `removeModifier` calls on the equipment / effect / sprint transitions), then
    // add-or-update the rest (`addTransientModifier` / `addOrUpdateTransientModifier`).
    // Both halves mark dirty only on a real change (`AttributeInstance.setDirty`), so
    // a reconcile that changes nothing sends nothing. Permanent modifiers
    // (`/attribute … modifier add`, the plugin API) are never touched here.
    for inst in p.attributes.instances_mut() {
        let stale: Vec<String> = inst
            .modifiers_with_permanence()
            .filter(|(m, permanent)| {
                !permanent
                    && !desired
                        .iter()
                        .any(|(def, want)| def.name == inst.def.name && want.id == m.id)
            })
            .map(|(m, _)| m.id.clone())
            .collect();
        for id in stale {
            inst.remove_modifier(&id);
        }
    }
    for &(def, ref modifier) in desired.iter() {
        let inst = p.attributes.ensure(def);
        if forced.iter().any(|(name, id)| *name == def.name && *id == modifier.id) {
            // `instance.removeModifier(modifier.id()); instance.addTransientModifier(modifier);`
            // (`LivingEntity`): the removal marks the instance dirty even when the
            // re-added value is the same, so the changed item's attributes reach the client.
            inst.remove_modifier(&modifier.id);
        }
        inst.add_or_update_transient_modifier(modifier.clone());
    }
    materialize_tick_path_attributes(&mut p.attributes);
}

/// The equipped stacks the transient set derives from, in `AttributeInputs::equipped` order: head,
/// chest, legs, feet and offhand (flat slots 5, 6, 7, 8, 45), then the selected hotbar stack (mainhand).
pub(super) fn equipped_stacks(p: &beichen_player::Player) -> [Option<&ItemStack>; 6] {
    let s = &p.inventory.slots;
    [
        s[5].0.as_ref(),
        s[6].0.as_ref(),
        s[7].0.as_ref(),
        s[8].0.as_ref(),
        s[45].0.as_ref(),
        s.get(36 + p.inventory.selected.max(0) as usize).and_then(|slot| slot.0.as_ref()),
    ]
}

/// Whether `p` still holds the inputs `c` was derived from, and `registry` is the enchantment registry `c` was derived from:
/// `/reload` replaces the registry, and the enchantment attribute modifiers it implies must be re-derived.
pub(super) fn attribute_inputs_match(
    c: &beichen_player::AttributeInputs,
    p: &beichen_player::Player,
    registry: &std::sync::Arc<mc_rules::enchant::Enchantments>,
) -> bool {
    std::sync::Arc::ptr_eq(&c.enchantments, registry)
        && c.sprinting == (p.shared_flag_bits & beichen_player::shared_flags::SPRINTING != 0)
        && c.creative == (p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        && equipped_stacks(p).iter().zip(&c.equipped).all(|(now, was)| *now == was.as_ref())
        && p.effects.values().eq(c.effects.iter())
        && p.active_location == c.active_location
}

/// The inputs [`reconcile_attributes`] reads, and the transient modifier set they imply in
/// application order. `forced` receives the entries of each changed, unbroken slot: vanilla
/// re-applies those whatever their value (`LivingEntity.collectEquipmentChanges`).
pub(super) fn derive_attribute_inputs(
    server: &ServerState,
    eid: i32,
    changed: &[EquipmentSlot],
    forced: &mut Vec<(&'static str, String)>,
) -> Option<beichen_player::AttributeInputs> {
    let p = server.players().players.get(&eid)?;
    let equipped: [Option<ItemStack>; 6] = equipped_stacks(p).map(|s| s.cloned());
    let sprinting = p.shared_flag_bits & beichen_player::shared_flags::SPRINTING != 0;
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let effects: Vec<MobEffectInstance> = p.effects.values().cloned().collect();
    let active_location = p.active_location.clone();

    // The whole transient set the current state implies, in application order.
    let mut desired: Vec<(&'static attributes::AttributeDef, attributes::AttributeModifier)> = Vec::new();
    // `LivingEntity.setSprinting` (`LivingEntity`) puts
    // `SPEED_MODIFIER_SPRINTING` on `minecraft:movement_speed` as a TRANSIENT modifier.
    if sprinting {
        let def = attributes::by_name("movement_speed").expect("movement_speed");
        desired.push((def, sprint_speed_modifier()));
    }
    // (`LivingEntity.collectEquipmentChanges` → `ItemAttributeModifiers`). The entries of a
    // CHANGED slot are forced (see the apply loop in `reconcile_attributes`).
    let pairs = [
        (EquipmentSlot::Head, &equipped[0]),
        (EquipmentSlot::Chest, &equipped[1]),
        (EquipmentSlot::Legs, &equipped[2]),
        (EquipmentSlot::Feet, &equipped[3]),
        (EquipmentSlot::Offhand, &equipped[4]),
        (EquipmentSlot::Mainhand, &equipped[5]),
    ];
    for (slot, stack) in pairs {
        if let Some(s) = stack {
            let mods = stack_attribute_modifiers(s);
            let entries = attributes::item_modifiers_for_slot(&mods, slot);
            // `LivingEntity.collectEquipmentChanges` (`LivingEntity`): a changed, unbroken
            // stack re-applies its modifiers (`removeModifier` + `addTransientModifier`) whatever their value.
            let force_slot = changed.contains(&slot) && !is_broken(s);
            if force_slot {
                forced.extend(entries.iter().map(|(def, m)| (def.name, m.id.clone())));
            }
            desired.extend(entries);
            // `ItemStack.forEachModifier(slot, …)` (`ItemStack`)
            // runs `EnchantmentHelper.forEachModifier` after the item's own
            // `ATTRIBUTE_MODIFIERS` (`EnchantmentHelper`), so an
            // enchantment's `minecraft:attributes` entries land in the same
            // map. Without this pass Sweeping Edge's
            // `sweeping_damage_ratio` never reached the attacker's attributes
            // and every sweep dealt the bare `1 + 0 * baseDamage`.
            let enchant_mods = stack_enchant_attribute_modifiers(server, s, slot);
            for m in &enchant_mods {
                let Some(def) = attributes::by_name(&m.attribute) else { continue };
                if force_slot {
                    forced.push((def.name, m.id.clone()));
                }
                desired.push((
                    def,
                    attributes::AttributeModifier {
                        id: m.id.clone(),
                        amount: m.amount,
                        operation: m.operation,
                    },
                ));
            }
        }
    }
    // Active effects → attribute modifiers (`MobEffect` definitions carry
    // `(attribute, modifier_id, amount_per_level, op)` entries).
    for inst in &effects {
        for (attr, id, amount, op) in inst.effect_data().modifiers_for(inst.amplifier) {
            let Some(def) = attributes::by_name(attr) else { continue };
            desired.push((
                def,
                attributes::AttributeModifier {
                    id: id.to_string(),
                    amount,
                    operation: effects::to_rules_op(op),
                },
            ));
        }
    }
    // `EnchantmentHelper.runLocationChangedEffects` attribute modifiers that are still
    // active (`EnchantmentAttributeEffect.onChangedBlock` → `addTransientAttributeModifiers`,
    // `LivingEntity`).
    for active in &active_location {
        for m in &active.attributes {
            let Some(def) = attributes::by_name(&m.attribute) else { continue };
            desired.push((
                def,
                attributes::AttributeModifier {
                    id: m.id.clone(),
                    amount: m.amount,
                    operation: m.operation,
                },
            ));
        }
    }
    // `ServerPlayer.updatePlayerAttributes` (`ServerPlayer`):
    // while the player is creative the block/entity interaction ranges each
    // carry a TRANSIENT creative-mode modifier (+0.5 / +2.0), and absent again
    // the moment the mode leaves creative (the same per-tick add/remove).
    if creative {
        for (attr, id, amount) in [
            ("block_interaction_range", "minecraft:creative_mode_block_range", 0.5f64),
            ("entity_interaction_range", "minecraft:creative_mode_entity_range", 2.0f64),
        ] {
            let def = attributes::by_name(attr).expect("interaction range attribute");
            desired.push((
                def,
                attributes::AttributeModifier {
                    id: id.to_string(),
                    amount,
                    operation: attributes::ModifierOp::AddValue,
                },
            ));
        }
    }
    Some(beichen_player::AttributeInputs {
        equipped,
        sprinting,
        creative,
        effects,
        active_location,
        enchantments: std::sync::Arc::clone(&server.core().enchantments),
        desired,
    })
}

/// `ServerPlayer.updatePlayerAttributes` (`ServerPlayer`) and
/// `Player.onUpdateAbilities` (`Player`) read their attributes through
/// `getAttribute`, and `AttributeMap.getInstance` is what puts an instance into the
/// map (`AttributeMap`). Those reads are why a pairing packet for a fresh
/// player carries exactly `block_interaction_range`, `entity_interaction_range` and
/// `movement_speed`, and both run EVERY tick in vanilla — so the port materializes
/// them wherever the attribute set is derived (the reconcile) and once per player tick
/// ([`tick_player_attributes`]). `waypoint_transmit_range` is materialized as well and
/// never reaches a client: `Attributes` does not set it syncable.
const TICK_PATH_ATTR_MASK: u64 = (1u64 << attributes::BLOCK_INTERACTION_RANGE.index)
    | (1u64 << attributes::ENTITY_INTERACTION_RANGE.index)
    | (1u64 << attributes::WAYPOINT_TRANSMIT_RANGE.index)
    | (1u64 << attributes::MOVEMENT_SPEED.index);

pub(super) fn materialize_tick_path_attributes(map: &mut AttributeMap) {
    if map.is_all_materialized(TICK_PATH_ATTR_MASK) {
        return;
    }
    for def in [
        &attributes::BLOCK_INTERACTION_RANGE,
        &attributes::ENTITY_INTERACTION_RANGE,
        &attributes::WAYPOINT_TRANSMIT_RANGE,
        &attributes::MOVEMENT_SPEED,
    ] {
        map.materialize_of(def);
    }
}

/// The per-tick half of the materialization: `ServerPlayer.tick` reaches
/// `updatePlayerAttributes` on every tick (`ServerPlayer`), so the four
/// instances above exist for any player that has ticked at all, before any gameplay
/// event touched an attribute. `Server::player_tick` calls this just before
/// [`flush_attribute_sync`].
pub fn tick_player_attributes(server: &mut ServerState, eid: i32) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    materialize_tick_path_attributes(&mut p.attributes);
}

/// Flat inventory index of each equipment stack, in `last_equipment` order (main hand, offhand,
/// feet, legs, chest, head). The main hand is the selected hotbar slot; the other five are the
/// `InventoryMenu` slots 45, 8, 7, 6, 5 (`SLOT_IDS` HEAD..FEET). The diff and the viewer flush
/// both read this table, so they name the same slots.
pub fn equipment_flat_indices(inv: &beichen_player::Inventory) -> [usize; 6] {
    [inv.selected_flat(), 45, 8, 7, 6, 5]
}

/// `LivingEntity.detectEquipmentUpdates` (LivingEntity, called from `tick()` at
///  inside the server-side block) → `collectEquipmentChanges` for a player: the six
/// equipment stacks against the copy the last tick saw. A changed slot is OR-ed into
/// `equipment_changed` and `equipment_dirty` is set, so the next flush sends only those slots to
/// the trackers (`handleEquipmentChanges` sends `changedItems`, LivingEntity →
/// `sendToTrackingPlayers`). Returns the changed slots (empty when none) and keeps the copy current.
/// Cost per player per tick: the six-slot compare.
pub fn collect_equipment_changes(server: &mut ServerState, eid: i32) -> Vec<EquipmentSlot> {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return Vec::new() };
    let s = &p.inventory.slots;
    let flats = equipment_flat_indices(&p.inventory);
    let now = flats.map(|i| &s[i]);
    let slots = [
        EquipmentSlot::Mainhand,
        EquipmentSlot::Offhand,
        EquipmentSlot::Feet,
        EquipmentSlot::Legs,
        EquipmentSlot::Chest,
        EquipmentSlot::Head,
    ];
    let mut changed = Vec::new();
    let mut sounds = Vec::new();
    for (i, (slot, (stack, last))) in slots.into_iter().zip(now.iter().zip(p.last_equipment.iter())).enumerate() {
        if **stack != *last {
            changed.push(slot);
            p.equipment_changed[i] = true;
            // `LivingEntity.onEquipItem`
            // (`LivingEntity`):
            // counts alone and in-place durability damage (`doHurtEquipment`)
            // do not play an equip sound; use the new stack's component.
            if let Some(current) = stack.0.as_ref()
                && last.0.as_ref().is_none_or(|old| !beichen_menu::same_item_same_components_ignoring_damage(old, current))
                && beichen_menu::equippable_slot_of(current).is_some_and(|target| target.to_id() == [0, 5, 1, 2, 3, 4][i])
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && let Some(sound) = beichen_menu::equippable_equip_sound(current)
            {
                sounds.push(sound);
            }
        }
    }
    if changed.is_empty() {
        return changed;
    }
    p.last_equipment = now.map(|stack| stack.clone());
    p.equipment_dirty = true;
    let pos = p.pos;
    for sound in sounds {
        server.broadcast_actor_sound(server.player_level(eid), &sound, pos, SoundSource::Players, 1.0, 1.0, Some(eid));
    }
    changed
}

/// The side effects of a changed equipment set, shared by the player tick and
/// `detect_equipment_updates`: the location-based effects of the changed slots
/// (`enchant_effects::run_location_on_equipment`) and the `EQUIP`/`UNEQUIP` game events.
pub fn apply_equipment_changes(server: &mut ServerState, eid: i32, changed: &[EquipmentSlot]) {
    crate::enchant_effects::run_location_on_equipment(server, eid, changed);
    emit_equip_game_events(server, eid, changed);
}

/// The `EQUIP`/`UNEQUIP` half of `LivingEntity.onEquipItem`
/// (`LivingEntity`): vanilla fires it for a changed stack when
/// `doesEmitEquipEvent(slot)`, which `Player` narrows to the humanoid armour
/// slots (`Player`), and posts
/// `gameEvent(equippable != null ? EQUIP : UNEQUIP)` — the entity
/// itself as the source, at its own position (`Entity`).
///
pub fn emit_equip_game_events(server: &mut ServerState, eid: i32, changed: &[EquipmentSlot]) {
    use beichen_world::game_event::{GameEvent, GameEventCtx};
    let Some(p) = server.players().players.get(&eid) else { return };
    // `!this.level().isClientSide() && !this.isSpectator()`.
    if p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        return;
    }
    let (pos, level) = (p.pos, p.level);
    let mut events = Vec::new();
    for slot in changed {
        // `Player.doesEmitEquipEvent` — humanoid armour only.
        let flat = match slot {
            EquipmentSlot::Feet => 8,
            EquipmentSlot::Legs => 7,
            EquipmentSlot::Chest => 6,
            EquipmentSlot::Head => 5,
            _ => continue,
        };
        let stack = match p.inventory.slots[flat].0.as_ref() {
            Some(stack) => stack,
            None => {
                events.push(GameEvent::UNEQUIP);
                continue;
            }
        };
        events.push(if beichen_menu::equippable_slot_of(stack).is_some() {
            GameEvent::EQUIP
        } else {
            GameEvent::UNEQUIP
        });
    }
    for event in events {
        server.emit_game_event(
            level,
            event,
            pos,
            GameEventCtx::of_source(Some(eid)),
        );
    }
}

/// `Entity.getSoundSource()` for a player is `SoundSource.PLAYERS` = 7
/// (`Player`), and `Level.playSound(null, …)` broadcasts to every
/// player in range INCLUDING the source. Used by the environment sounds vanilla
/// plays through `playSound(null, …)` (`Entity.lavaHurt`, `Entity`)
/// — unlike `makeSound`, which excludes the entity itself.
pub(super) fn hurt_sound_at(server: &mut ServerState, eid: i32, sound: &str, volume: f32, pitch: f32) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let pos = p.pos;
    server.broadcast_actor_sound(server.player_level(eid), sound, pos, SoundSource::Players, volume, pitch, Some(eid));
}

/// `LivingEntity.SPEED_MODIFIER_SPRINTING` (`LivingEntity`):
/// `minecraft:sprinting`, +30% `ADD_MULTIPLIED_TOTAL` on
/// `minecraft:movement_speed`. The client's FOV reads the attribute, so this
/// modifier IS the sprint FOV: adding/removing it is what starts and stops it.
pub fn sprint_speed_modifier() -> attributes::AttributeModifier {
    attributes::AttributeModifier {
        id: "minecraft:sprinting".to_string(),
        amount: 0.30000001192092896,
        operation: attributes::ModifierOp::AddMultipliedTotal,
    }
}

/// `LivingEntity.setSprinting` (`LivingEntity`): set the shared
/// sprint flag, then remove `SPEED_MODIFIER_SPRINTING` and re-add it only when
/// sprinting. Idempotent — vanilla's `removeModifier` is a no-op when absent
/// and `addTransientModifier` throws when present, so the remove-first order is
/// what makes a repeat call safe.
///
/// Every sprint stop in the port must go through here (not just clear the flag
/// bits): a cleared flag with the modifier left on the attribute is exactly the
/// stuck-FOV bug — the client keeps the +30% movement_speed it was last told
/// about.
pub fn set_sprinting(server: &mut ServerState, eid: i32, sprinting: bool) {
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if sprinting {
            p.shared_flag_bits |= beichen_player::shared_flags::SPRINTING;
        } else {
            p.shared_flag_bits &= !beichen_player::shared_flags::SPRINTING;
        }
        p.input_sprint = sprinting;
        p.meta_dirty = true;
    }
    // The attribute write, then the sync. `refresh_attributes` re-derives the
    // map from scratch (equipment, effects, the sprint modifier) and sends ONE
    // `update_attributes` carrying `minecraft:movement_speed` with the
    // modifier added or gone — to the player and to its trackers
    // (`ServerEntity.sendDirtyEntityData`, `ServerEntity`; the
    // dirty set is `getAttributesToSync()`).
    refresh_attributes(server, eid);
}

/// Derive the attribute set the player's state implies and let the map record what
/// changed — the port's `LivingEntity.updateAttributes` hook, shared by every
/// attribute-relevant event (effect add/remove, equipment change, sprint, gamemode,
/// `/attribute`). The SEND is [`flush_attribute_sync`]'s job, once per tick, because
/// vanilla packs `getAttributesToSync` into one packet per `sendDirtyEntityData` pass
/// (`ServerEntity`).
pub fn refresh_attributes(server: &mut ServerState, eid: i32) {
    refresh_attributes_changed(server, eid, &[]);
}

/// [`refresh_attributes`] after `changed` equipment slots were collected this tick
/// (`collect_equipment_changes`): the changed slots' item and enchantment modifiers are
/// re-applied even when their values are unchanged, as `collectEquipmentChanges` does.
pub fn refresh_attributes_changed(server: &mut ServerState, eid: i32, changed: &[EquipmentSlot]) {
    reconcile_attributes(server, eid, changed);
    // `LivingEntity.onAttributeUpdated` (`LivingEntity`) runs on the
    // `onAttributeModified` edge itself: a LOWERED `max_health` clamps `health` into
    // `[0, max]`, a lowered `max_absorption` clamps `absorptionAmount` (the Absorption
    // effect's `onRemoved` → `clampAbsorption`, `AbsorptionMobEffect`, lands
    // here when its transient modifier leaves the map). The dirty bits ARE that edge,
    // so they drive the clamp instead of a value diff.
    let (max_health_dirty, max_absorption_dirty) = match server.players().players.get(&eid) {
        Some(p) if !p.attributes.has_pending_sync() => return,
        Some(p) => (
            p.attributes.get("max_health").is_some_and(|i| i.is_pending_sync()),
            p.attributes.get("max_absorption").is_some_and(|i| i.is_pending_sync()),
        ),
        None => return,
    };
    if !max_health_dirty && !max_absorption_dirty {
        return;
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if max_health_dirty {
        let max_h = (p.attributes.value_of_now(&attributes::MAX_HEALTH) as f32).max(0.0);
        if p.health > max_h {
            p.health = max_h;
            p.meta_dirty = true;
            p.sync_health();
        }
    }
    if max_absorption_dirty {
        let max_a = (p.attributes.value_of_now(&attributes::MAX_ABSORPTION) as f32).max(0.0);
        if p.absorption > max_a {
            p.absorption = max_a;
            p.sync_meta_absorption();
        }
    }
}

/// `ServerEntity.sendDirtyEntityData`'s attribute half (`ServerEntity`),
/// run once per player tick from `Server::player_tick`: drain the map's dirty set
/// (`getAttributesToSync` + `attributes.clear()`) into ONE `UpdateAttributes` to the
/// player and its trackers (`sendToTrackingPlayersAndSelf`). Two mutations inside a
/// tick ride the same packet, like vanilla; nothing pending is one vector scan and no
/// allocation.
pub fn flush_attribute_sync(server: &mut ServerState, eid: i32) {
    let pending = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        p.attributes.take_pending_sync()
    };
    if pending.is_empty() {
        return;
    }
    let Some(p) = server.players().players.get(&eid) else { return };
    // Snapshot the CURRENT instance of each drained name: an attribute whose
    // modifier was added and removed inside the tick still ships once with its final
    // state, exactly like vanilla reading the live `AttributeInstance` at send time.
    let mut changed: Vec<wp::AttributeSnapshot> = pending
        .iter()
        .filter_map(|name| p.attributes.get(name))
        .map(attribute_snapshot)
        .collect();
    if changed.is_empty() {
        return;
    }
    // Map order (`ClientboundUpdateAttributesPacket` walks the set in map order).
    changed.sort_by_key(|a| a.attribute);
    send_update_attributes(server, eid, changed);
}

/// `ServerEntity.sendDirtyEntityData`'s attribute half for a store MOB
/// (`ServerEntity`): drain the mob's `attributesToSync` and send it to the
/// mob's viewers (`sendToTrackingPlayers`, — a mob is never its own viewer).
///
/// `Server::entity_sync_tick` calls this for every tracked entity, where vanilla ends
/// `sendChanges`, so a mob's attribute pack leaves at the same point in the tick as a
/// player's `flush_attribute_sync`; the equipment path
/// (`mobs::mob_equipment_attributes`) and the plugin API also call it directly to ship
/// their change inside the same tick. Nothing pending is one scan of the map and no
/// allocation, the same contract as the player path.
pub fn sync_mob_attributes(server: &mut ServerState, eid: i32) {
    let pending = {
        // Players own their flush (`flush_attribute_sync`, self + trackers).
        if server.players().players.contains_key(&eid) {
            return;
        }
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        mob.living.attributes.take_pending_sync()
    };
    if pending.is_empty() {
        return;
    }
    let snapshots: Vec<wp::AttributeSnapshot> = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let mut snaps: Vec<wp::AttributeSnapshot> = pending
            .iter()
            .filter_map(|name| mob.living.attributes.get(name))
            .map(attribute_snapshot)
            .collect();
        // Map order (`ClientboundUpdateAttributesPacket` walks the set in map order).
        snaps.sort_by_key(|a| a.attribute);
        snaps
    };
    if snapshots.is_empty() {
        return;
    }
    // `sendToTrackingPlayers` — the mob's viewers.
    let mut body = Vec::with_capacity(64);
    wp::UpdateAttributes { entity_id: eid, attributes: snapshots }.encode(&mut body);
    let body = Bytes::from(body);
    let Some(tr) = server.players().tracker.tracked.get(&eid) else { return };
    for &cid in &tr.seen_by {
        if let Some(o) = server.players().players.get(&cid) {
            o.conn.send_shared(wp::UpdateAttributes::ID, body.clone());
        }
    }
}

/// Paper `PlayerList.sendAllPlayerInfo`'s attribute half (`PlayerList` #20):
/// the WHOLE syncable set instead of the dirty one, so a `ServerPlayer` whose map did
/// not change still refreshes the client. It reads the same source as the pairing list
/// (`getSyncableAttributes`, `AttributeMap`) — one rule for every list of
/// attributes a client is given.
pub fn send_all_attributes(server: &mut ServerState, eid: i32) {
    reconcile_attributes(server, eid, &[]);
    let attrs: Vec<wp::AttributeSnapshot> = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        let attrs: Vec<wp::AttributeSnapshot> =
            p.attributes.syncable_instances().map(attribute_snapshot).collect();
        // The full send carries every syncable instance, so nothing stays pending —
        // `getAttributesToSync` is drained by every send (`ServerEntity`).
        p.attributes.clear_pending_sync();
        attrs
    };
    send_update_attributes(server, eid, attrs);
}

/// Encode + fan out `ClientboundUpdateAttributesPacket` to the player itself
/// (`sendAllPlayerInfo` → `player.connection.send`) and to its trackers
/// (vanilla `sendToTrackingPlayersAndSelf`, ServerEntity).
/// Self is sent first so the join path works before the tracker entry exists.
pub(super) fn send_update_attributes(server: &ServerState, eid: i32, attrs: Vec<wp::AttributeSnapshot>) {
    let mut body = Vec::with_capacity(64);
    wp::UpdateAttributes { entity_id: eid, attributes: attrs }.encode(&mut body);
    let body = Bytes::from(body);
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send_shared(wp::UpdateAttributes::ID, body.clone());
    }
    if let Some(tr) = server.players().tracker.tracked.get(&eid) {
        for &cid in &tr.seen_by {
            if cid == eid {
                continue;
            }
            if let Some(o) = server.players().players.get(&cid) {
                o.conn.send_shared(wp::UpdateAttributes::ID, body.clone());
            }
        }
    }
}

/// Paper `Player.detectEquipmentUpdates()` (`Player` — "Force
/// update attributes"; called from `ServerGamePacketListenerImpl`
/// #45/#71/#75 when `GlobalConfiguration.unsupportedSettings
/// .updateEquipmentOnPlayerActions` is on): collect equipment changes
/// (`collect_equipment_changes`), apply their side effects (`apply_equipment_changes`), and
/// refresh the attribute set (`refresh_attributes` → `UpdateAttributes` for changed attributes).
/// The changed slots reach viewers as `SetEquipment` on the next player tick. Callers apply the
/// knob gate.
pub fn detect_equipment_updates(server: &mut ServerState, eid: i32) {
    let changed = collect_equipment_changes(server, eid);
    if !changed.is_empty() {
        apply_equipment_changes(server, eid, &changed);
    }
    refresh_attributes_changed(server, eid, &changed);
}

/// `LivingEntity.isBroken` (`ItemStack`): a damageable stack at or past its max damage.
pub(super) fn is_broken(stack: &ItemStack) -> bool {
    beichen_menu::is_damageable(stack) && beichen_menu::damage(stack) >= beichen_menu::max_damage(stack)
}

/// CraftBukkit `sendAllPlayerInfo` tail (`PlayerList` #20):
/// `ClientboundEntityEventPacket(player, 22 | 23)` — 22 when
/// `reduced_debug_info` is on, else 23 (`GameRules.REDUCED_DEBUG_INFO`).
/// `reduced_debug_info` is not part of `beichen_world::gamerules::RULES`
/// yet, so the accessor returns the vanilla default (false → 23); the rule
/// name is wired now so adding it later needs no change here.
pub fn reduced_debug_info_event_id(server: &ServerState) -> u8 {
    if beichen_world::gamerules::get_bool(&server.core().gamerules, "reduced_debug_info") {
        mc_data::entity_event::REDUCED_DEBUG_INFO
    } else {
        mc_data::entity_event::FULL_DEBUG_INFO
    }
}

/// Paper `PlayerList.sendAllPlayerInfo` (`PlayerList` #20,
/// `PlayerList`): full attribute set + `ClientboundSetHeldSlot`
/// + the CraftBukkit tail (reduced-debug entity event 22/23 and the
/// `IMMEDIATE_RESPAWN` game event, `ClientboundGameEventPacket`).
/// Vanilla's `sendAllPlayerInfo` sends only the inventory-menu full state +
/// `SetHeldSlot` (`PlayerList`); everything here is Paper-only,
/// so callers gate on `KnobBase != Vanilla`.
pub fn send_all_player_info(server: &mut ServerState, eid: i32) {
    send_all_attributes(server, eid);
    let (held, conn) = match server.players().players.get(&eid) {
        Some(p) => (p.inventory.selected, p.conn.clone()),
        None => return,
    };
    // `ClientboundSetHeldSlotPacket` (`PlayerList`).
    conn.send(wp::SetHeldSlot::ID, &wp::SetHeldSlot { slot: held });
    conn.send(wp::EntityEvent::ID, &wp::EntityEvent {
        entity_id: eid,
        event_id: reduced_debug_info_event_id(server),
    });
    // `ClientboundGameEventPacket.IMMEDIATE_RESPAWN` = `new Type(11)`
    // (`ClientboundGameEventPacket`); param = `immediate_respawn`
    // gamerule (`GameRules`, default false → 0.0).
    conn.send(wp::GameEvent::ID, &wp::GameEvent {
        event: 11,
        param: if beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::IMMEDIATE_RESPAWN,
        ) {
            1.0
        } else {
            0.0
        },
    });
}

/// Wire `AttributeSnapshot` for one instance. Modifier ids parse like vanilla
/// `Identifier.parse` (a bare id defaults to `minecraft:`; an already
/// namespaced id stays as is). An id that isn't a valid identifier is a server
/// bug: it is dropped with a warning instead of sent, because the client
/// rejects the whole `update_attributes` packet on one bad identifier.
/// `ServerEntity.sendPairingData`'s attribute branch (`ServerEntity`):
/// `AttributeMap.getSyncableAttributes` (`AttributeMap`) — the SYNCABLE
/// instances the entity holds, not the whole registry. Which instances those are is
/// the map's own bookkeeping (`AttributeInstance::is_materialized`, the port's stand-in
/// for vanilla's `computeIfAbsent` map membership), so this reads exactly the list
/// `send_all_attributes` and the per-tick dirty pack are built from.
///
/// Measured against the 26.3 oracle (dedicated oracle, 2026-10-31 and again
/// 2026-11-16): every pairing `entity_update_attributes` for a fresh player carries
/// exactly THREE properties — bases 4.5, 3.0 and 0.1, the registry defaults of
/// `block_interaction_range`, `entity_interaction_range` and `movement_speed`. Those
/// are the instances the tick path materializes: `ServerPlayer.updatePlayerAttributes`
/// reads the two interaction ranges through `getAttribute`
/// (`ServerPlayer`) and `Player.onUpdateAbilities` reads `movement_speed`
/// (`Player`). The port's dense map shipped all 30 syncable entries until the
/// materialization flag existed.
pub fn pairing_attribute_snapshot(
    map: &attributes::AttributeMap,
) -> Vec<wp::AttributeSnapshot> {
    let mut out: Vec<wp::AttributeSnapshot> = map.syncable_instances().map(attribute_snapshot).collect();
    // Registry order, as `ClientboundUpdateAttributesPacket` walks the map.
    out.sort_by_key(|a| a.attribute);
    out
}

pub fn attribute_snapshot(inst: &attributes::AttributeInstance) -> wp::AttributeSnapshot {
    let modifiers = inst
        .modifiers()
        .filter_map(|m| match m.id.parse::<Identifier>() {
            Ok(id) => Some(wp::AttributeModifier {
                id,
                amount: m.amount,
                operation: match m.operation {
                    attributes::ModifierOp::AddValue => 0,
                    attributes::ModifierOp::AddMultipliedBase => 1,
                    attributes::ModifierOp::AddMultipliedTotal => 2,
                },
            }),
            Err(_) => {
                tracing::warn!("attribute {}: dropping modifier with invalid id {:?}", inst.def.name, m.id);
                None
            }
        })
        .collect();
    wp::AttributeSnapshot {
        attribute: mc_data::registry::protocol_id("minecraft:attribute", inst.def.name).unwrap_or(0),
        base: inst.base_value(),
        modifiers,
    }
}

